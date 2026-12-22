//! Compile-time inlining of private, non-escaping top-level local `function`
//! declarations inside strict function bodies. Experimental, native only.
//!
//! Real-world parsers and compilers (notably `css-what`'s `parseSelector`)
//! structure a hot outer function around a handful of small private nested
//! `function` declarations that mutate the outer function's locals and never
//! escape as first-class values. Compiling them as separate `FuncProto`s
//! forces every shared local into a heap cell (`MakeCell`), allocates a
//! closure per helper on every outer call (`MakeClosure`), and pays call +
//! cell-indirection overhead on every helper invocation.
//!
//! When a top-level `Stmt::FnDecl` inside a strict, non-script, non-async,
//! non-generator function body:
//! - has only simple identifier parameters, no `var`/`using`/`try`/`for-in`/
//!   `for-of`/`with`/`debugger`/labels/nested functions/arrows/classes/
//!   `this`/`super`/`new.target`/`arguments`/`eval`,
//! - is never referenced anywhere except as the direct callee of a
//!   non-optional, spread-free call (`h(...)`) inside the outer body or inside
//!   other inlined sibling helpers (never read as a value, never reassigned,
//!   never referenced by a non-inlined nested closure or parameter default),
//! - forms an acyclic call graph within a bounded statement expansion budget,
//! - does not write through a captured binding or contain a tagged template,
//! - has no lexical shadowing or TDZ conflicts with the outer body's inner
//!   blocks or sibling inlined helpers,
//!
//! we inline every call to it directly into the outer function's bytecode
//! inside a fresh lexical scope (`push_scope` / `pop_scope`), omit its
//! `MakeClosure` / hoisting slot, and recompute the outer function's captured
//! locals excluding the inlined helpers — keeping shared locals in plain
//! registers with zero closure or cell allocation.
//!
//! Opt in with `dev-switches` and `ZIPP_INLINE_LOCAL_HELPER=1`. Keep this
//! out of release builds until expansion accounts for JIT register pressure.

use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};

use super::*;
use crate::parse::ast::{
    self, Arg, ArrayElem, Arrow, ArrowBody, Expr, ForInit, ForTarget, Function, MemberProp,
    ObjectMember, Params, Pattern, PropKey, Stmt, Target, VarKind,
};
use crate::parse::visit::{self, Flow, Node};

env_on_switch! {
    fn enabled() = "ZIPP_INLINE_LOCAL_HELPER"
}

/// Maximum raw statement count of a single candidate helper body.
const MAX_HELPER_STMTS: usize = 64;
/// Maximum byte length of a skipped (`lazy_span`) candidate helper body to
/// parse on demand.
#[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
const MAX_LAZY_HELPER_BYTES: u32 = 8192;
/// Maximum transitively-expanded statements for one call to a helper.
const MAX_CALL_EXPANDED_STMTS: usize = 96;
/// Maximum total expanded statements added to an outer function across all
/// inlined call sites.
const MAX_TOTAL_EXPANDED_STMTS: usize = 420;
/// Maximum nesting depth of inline helper calls during emission (guards
/// against any unexpected cycle).
const MAX_INLINE_DEPTH: usize = 16;

/// One local helper function approved for compile-time inlining.
pub(crate) struct InlineLocalFn {
    pub(crate) params: Vec<String>,
    pub(crate) stmts: Vec<Stmt>,
}

/// Active inline-return target pushed onto `FnCompiler::inline_returns` while
/// compiling an inlined helper body.
pub(crate) struct InlineReturnCtx {
    pub(crate) ret_reg: Reg,
    pub(crate) exit_jumps: Vec<u32>,
}

/// Helper name → approved inline helper definition.
#[cfg(feature = "dev-switches")]
pub(crate) type Helpers = FxHashMap<String, Rc<InlineLocalFn>>;

/// `plan` approves nothing without `dev-switches`. A type that is always empty
/// says so to the compiler, which then drops the code behind every lookup.
#[cfg(not(feature = "dev-switches"))]
#[derive(Default)]
pub(crate) struct Helpers;

#[cfg(not(feature = "dev-switches"))]
impl Helpers {
    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        true
    }
    #[inline(always)]
    pub(crate) fn contains_key(&self, _name: &str) -> bool {
        false
    }
    #[inline(always)]
    pub(crate) fn get(&self, _name: &str) -> Option<&Rc<InlineLocalFn>> {
        None
    }
    #[inline(always)]
    fn insert(&mut self, _name: String, _helper: Rc<InlineLocalFn>) {}
}

/// Output of `plan` for one outer function body.
#[derive(Default)]
pub(crate) struct InlineLocalPlan {
    /// The approved helpers.
    pub(crate) helpers: Helpers,
    /// Indices into the outer `body` of inlined top-level `Stmt::FnDecl`s.
    pub(crate) fn_indices: FxHashSet<usize>,
    /// Names declared or assigned/updated inside inlined helpers, excluded
    /// from `capture::numeric_locals` (which does not walk into `FnDecl`s).
    pub(crate) num_exclude: Vec<String>,
}

impl InlineLocalPlan {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.helpers.is_empty()
    }
}

struct Candidate {
    stmt_idx: usize,
    name: String,
    is_const_fn: bool,
    params: Vec<String>,
    stmts: Vec<Stmt>,
    stmt_count: usize,
    /// Own free variable names (not bound by this candidate's params/locals).
    own_free: FxHashSet<String>,
    /// Names bound by this candidate's params and local declarations.
    own_bound: FxHashSet<String>,
    /// Names written (assigned/updated) inside this candidate.
    own_writes: FxHashSet<String>,
    /// Direct calls to other candidate names: callee_name → call count.
    callees: FxHashMap<String, usize>,
    /// Transitive free names (populated after topo sort).
    trans_free: FxHashSet<String>,
    /// Transitively expanded statement count per call.
    expanded_cost: usize,
    /// Longest call chain, including this helper.
    depth: usize,
}

#[derive(Clone, Copy)]
enum RawCand<'a> {
    FnDecl(&'a Function),
    ConstArrow(&'a Arrow),
    ConstFnExpr(&'a Function),
}

impl<'a> RawCand<'a> {
    #[inline]
    fn is_const_fn(self) -> bool {
        !matches!(self, RawCand::FnDecl(_))
    }

    #[inline]
    fn params(self) -> &'a Params {
        match self {
            RawCand::FnDecl(f) | RawCand::ConstFnExpr(f) => &f.params,
            RawCand::ConstArrow(a) => &a.params,
        }
    }

    fn free_matching(self, pred: impl Fn(&str) -> bool) -> Vec<String> {
        match self {
            RawCand::FnDecl(f) | RawCand::ConstFnExpr(f) => {
                capture::function_free_matching(f, pred)
            }
            RawCand::ConstArrow(a) => capture::arrow_free_matching(a, pred),
        }
    }
}

fn simple_ident_params(params: &Params) -> Option<Vec<String>> {
    if !params.simple {
        return None;
    }
    let mut out = Vec::with_capacity(params.items.len());
    for p in &params.items {
        let Pattern::Ident(pn) = p else {
            return None;
        };
        if &**pn == "eval" || &**pn == "arguments" {
            return None;
        }
        out.push(pn.to_string());
    }
    Some(out)
}

fn raw_candidate_stmt(s: &Stmt) -> Option<(&str, RawCand<'_>)> {
    match s {
        Stmt::FnDecl(f) => {
            let id = f.name.as_deref()?;
            if f.is_async || f.is_generator || !f.params.simple {
                return None;
            }
            Some((id, RawCand::FnDecl(f)))
        }
        Stmt::VarDecl(d) if d.kind == VarKind::Const && d.decls.len() == 1 => {
            let dd = &d.decls[0];
            let Pattern::Ident(id) = &dd.id else {
                return None;
            };
            match dd.init.as_ref()? {
                Expr::Arrow(a) if !a.is_async && a.params.simple => {
                    Some((id.as_ref(), RawCand::ConstArrow(a)))
                }
                Expr::Function(f)
                    if f.name.is_none()
                        && !f.is_async
                        && !f.is_generator
                        && f.params.simple =>
                {
                    Some((id.as_ref(), RawCand::ConstFnExpr(f)))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Analyze `body` of a strict, non-script, non-async, non-generator function
/// or block-bodied arrow with simple parameters and no `eval`/`arguments`/
/// top-`using`, and return the set of private non-escaping top-level
/// `Stmt::FnDecl` and `const f = (...) => ...` / `const f = function(...) {}`
/// helpers that can be safely inlined.
pub(crate) fn plan(
    cx: &Compiler,
    self_name: Option<&str>,
    params: &[String],
    rest: Option<&str>,
    params_ast: Option<&Params>,
    body: &[Stmt],
    is_strict: bool,
) -> InlineLocalPlan {
    if !cfg!(feature = "dev-switches") || !enabled() || !is_strict || rest.is_some() {
        return InlineLocalPlan::default();
    }
    if params_ast.is_some_and(|p| !p.simple) {
        return InlineLocalPlan::default();
    }
    if !body.iter().any(|s| raw_candidate_stmt(s).is_some()) {
        return InlineLocalPlan::default();
    }
    // Avoid spilling frames or huge bundler wrappers.
    let (decl_count, has_with) = declared_binding_count(body);
    if has_with || decl_count > 256 {
        return InlineLocalPlan::default();
    }

    // 1. Collect all outer top-level declarations to detect collisions and
    //    lexical TDZ positions.
    let mut top_binding_counts: FxHashMap<String, usize> = FxHashMap::default();
    let mut outer_top_lexicals: FxHashMap<String, usize> = FxHashMap::default();
    for p in params {
        *top_binding_counts.entry(p.clone()).or_insert(0) += 1;
    }
    if let Some(sn) = self_name {
        *top_binding_counts.entry(sn.to_string()).or_insert(0) += 1;
    }
    for (si, s) in body.iter().enumerate() {
        match s {
            Stmt::FnDecl(f) => {
                if let Some(id) = &f.name {
                    *top_binding_counts.entry(id.to_string()).or_insert(0) += 1;
                }
            }
            Stmt::Labeled { .. } => {
                if let Some(f) = labelled_fn_decl(s) {
                    if let Some(id) = &f.name {
                        *top_binding_counts.entry(id.to_string()).or_insert(0) += 1;
                    }
                }
            }
            Stmt::VarDecl(d) => {
                let mut names = FxHashSet::default();
                for dd in &d.decls {
                    capture::collect_pattern_names(&dd.id, &mut names);
                }
                for n in names {
                    if !matches!(d.kind, VarKind::Var) {
                        outer_top_lexicals.entry(n.clone()).or_insert(si);
                    }
                    *top_binding_counts.entry(n).or_insert(0) += 1;
                }
            }
            Stmt::ClassDecl(c) => {
                if let Some(id) = &c.name {
                    outer_top_lexicals.entry(id.to_string()).or_insert(si);
                    *top_binding_counts.entry(id.to_string()).or_insert(0) += 1;
                }
            }
            _ => {}
        }
    }
    // Also collect all hoisted `var` names anywhere in `body` so a `var h`
    // inside a block disqualifies a same-named helper.
    let mut hoisted_vars: FxHashSet<String> = FxHashSet::default();
    for s in body {
        collect_hoisted_vars(s, &mut hoisted_vars);
    }

    // Collect every binding declared in any non-top-level scope (inner blocks,
    // `for` heads, `catch` params, inner `function`/`class` decls) of `body`,
    // skipping top-level `Stmt::FnDecl`s (`Stmt::VarDecl` is already a no-op).
    // No free variable of an inlined helper (nor an inlined helper's own name)
    // may be shadowed by any inner scope.
    let mut outer_inner_bindings: FxHashSet<String> = FxHashSet::default();
    for s in body {
        if !matches!(s, Stmt::FnDecl(_)) {
            collect_inner_bindings_top_stmt(s, &mut outer_inner_bindings);
        }
    }

    // 2. Collect lightweight raw candidates BEFORE calling `parse_lazy_fn_body`,
    //    then pre-scan the outer body so escaping/uncalled helpers never pay
    //    lazy-body parsing overhead.
    let mut raw_cands: FxHashMap<String, (usize, RawCand<'_>)> = FxHashMap::default();
    for (si, s) in body.iter().enumerate() {
        let Some((name, kind)) = raw_candidate_stmt(s) else {
            continue;
        };
        if name == "eval" || name == "arguments" {
            continue;
        }
        if top_binding_counts.get(name).copied().unwrap_or(0) != 1 {
            continue;
        }
        if hoisted_vars.contains(name) || outer_inner_bindings.contains(name) {
            continue;
        }
        if simple_ident_params(kind.params()).is_none() {
            continue;
        }
        raw_cands.insert(name.to_string(), (si, kind));
    }
    if raw_cands.is_empty() {
        return InlineLocalPlan::default();
    }

    let raw_cand_names: FxHashSet<String> = raw_cands.keys().cloned().collect();
    let raw_cand_indices: FxHashSet<usize> = raw_cands.values().map(|&(si, _)| si).collect();

    // 3. Disqualify candidates referenced in parameter defaults or escaping
    //    in the outer body (including non-candidate nested closures/classes).
    let mut rejected: FxHashSet<String> = FxHashSet::default();
    if let Some(pa) = params_ast {
        for name in &raw_cand_names {
            if capture::params_reference(name, pa) {
                rejected.insert(name.clone());
            }
        }
    }

    let mut outer_calls: Vec<(usize, String)> = Vec::new();
    for (si, s) in body.iter().enumerate() {
        if raw_cand_indices.contains(&si) {
            continue;
        }
        scan_stmt_uses(
            s,
            &raw_cand_names,
            &mut rejected,
            &mut |callee| outer_calls.push((si, callee.to_string())),
            true,
        );
    }

    // Propagate rejections from already-rejected raw candidates to any sibling
    // candidates they reference (using `capture::*_free_matching`, which avoids
    // full AST parsing of lazy spans).
    let mut propagated_raw: FxHashSet<String> = FxHashSet::default();
    loop {
        let pending: Vec<String> = rejected
            .iter()
            .filter(|n| !propagated_raw.contains(*n) && raw_cands.contains_key(*n))
            .cloned()
            .collect();
        if pending.is_empty() {
            break;
        }
        for rname in pending {
            propagated_raw.insert(rname.clone());
            let (_, rkind) = raw_cands[&rname];
            for free_n in rkind.free_matching(|nm| raw_cand_names.contains(nm)) {
                rejected.insert(free_n);
            }
        }
    }

    // Fast bailout: if no surviving candidate is directly called from the outer
    // body, no candidate can be reached from outside — skip all lazy parsing!
    if !outer_calls.iter().any(|(_, callee)| !rejected.contains(callee)) {
        return InlineLocalPlan::default();
    }

    // Parse and validate only the surviving raw candidates. If any fails
    // `build_candidate`, reject it and propagate its free sibling refs.
    let mut candidates: FxHashMap<String, Candidate> = FxHashMap::default();
    for (name, &(si, kind)) in &raw_cands {
        if rejected.contains(name) {
            continue;
        }
        if let Some(cand) = build_candidate(cx, si, name, kind, is_strict) {
            candidates.insert(cand.name.clone(), cand);
        } else {
            rejected.insert(name.clone());
        }
    }
    loop {
        let pending: Vec<String> = rejected
            .iter()
            .filter(|n| !propagated_raw.contains(*n) && raw_cands.contains_key(*n))
            .cloned()
            .collect();
        if pending.is_empty() {
            break;
        }
        for rname in pending {
            propagated_raw.insert(rname.clone());
            let (_, rkind) = raw_cands[&rname];
            for free_n in rkind.free_matching(|nm| raw_cand_names.contains(nm)) {
                rejected.insert(free_n);
            }
        }
    }
    candidates.retain(|name, _| !rejected.contains(name));
    if candidates.is_empty() {
        return InlineLocalPlan::default();
    }

    // Scan each parsed candidate body for calls to sibling candidates and escapes.
    let cand_names: Vec<String> = candidates.keys().cloned().collect();
    let active_cand_names: FxHashSet<String> = candidates.keys().cloned().collect();
    for cname in &cand_names {
        let stmts = candidates[cname].stmts.clone();
        let mut callees: FxHashMap<String, usize> = FxHashMap::default();
        for s in &stmts {
            scan_stmt_uses(
                s,
                &active_cand_names,
                &mut rejected,
                &mut |callee| {
                    *callees.entry(callee.to_string()).or_insert(0) += 1;
                },
                false,
            );
        }
        if let Some(c) = candidates.get_mut(cname) {
            c.callees = callees;
        }
    }

    // Also reject any candidate that is never called anywhere (leaves dead
    // decls untouched or avoids unnecessary work) — wait: an uncalled local
    // helper that never escapes could actually be dead code, but keeping it
    // only if called at least once is safest and avoids touching unused decls.
    let mut called_anywhere: FxHashSet<String> = FxHashSet::default();
    for (_, callee) in &outer_calls {
        called_anywhere.insert(callee.clone());
    }
    for c in candidates.values() {
        for callee in c.callees.keys() {
            called_anywhere.insert(callee.clone());
        }
    }
    for cname in &cand_names {
        if !called_anywhere.contains(cname) {
            rejected.insert(cname.clone());
        }
    }

    // 4. Fixpoint pruning:
    //    Whenever candidate A is rejected, A will be compiled as a real nested
    //    closure — so any sibling candidate B referenced by A (i.e. in
    //    A.own_free) MUST also be rejected so A can still capture B!
    //    We also iteratively check:
    //    (a) acyclicity (Kahn's topological order),
    //    (b) transitive free variables & shadowing against outer inner blocks
    //        and against caller helpers' params/locals,
    //    (c) outer top-level lexical TDZ (no outer call at `si <= decl_idx`),
    //    (d) per-call and total statement expansion budgets.
    loop {
        // Propagate rejections along `A references B`.
        let mut changed = false;
        loop {
            let mut more = false;
            let cur_rejected: Vec<String> = rejected.iter().cloned().collect();
            for rname in &cur_rejected {
                if let Some(rc) = candidates.get(rname) {
                    for free_n in &rc.own_free {
                        if candidates.contains_key(free_n) && rejected.insert(free_n.clone()) {
                            more = true;
                        }
                    }
                }
            }
            if !more {
                break;
            }
        }

        let active: Vec<String> = candidates
            .keys()
            .filter(|k| !rejected.contains(*k))
            .cloned()
            .collect();
        if active.is_empty() {
            return InlineLocalPlan::default();
        }
        let active_set: FxHashSet<&str> = active.iter().map(String::as_str).collect();

        // (a) Cycle detection via reverse Kahn's topo sort (callees first).
        let mut out_deg: FxHashMap<&str, usize> = FxHashMap::default();
        let mut callers_of: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
        for &a in &active_set {
            let mut deg = 0usize;
            for callee in candidates[a].callees.keys() {
                if active_set.contains(callee.as_str()) {
                    deg += 1;
                    callers_of.entry(callee.as_str()).or_default().push(a);
                }
            }
            out_deg.insert(a, deg);
        }
        let mut queue: std::collections::VecDeque<&str> = out_deg
            .iter()
            .filter_map(|(&k, &d)| (d == 0).then_some(k))
            .collect();
        let mut topo: Vec<String> = Vec::with_capacity(active.len());
        while let Some(u) = queue.pop_front() {
            topo.push(u.to_string());
            if let Some(callers) = callers_of.get(u) {
                for &v in callers {
                    let d = out_deg.get_mut(v).unwrap();
                    *d -= 1;
                    if *d == 0 {
                        queue.push_back(v);
                    }
                }
            }
        }
        if topo.len() < active.len() {
            let in_topo: FxHashSet<&str> = topo.iter().map(String::as_str).collect();
            for a in &active {
                if !in_topo.contains(a.as_str()) && rejected.insert(a.clone()) {
                    changed = true;
                }
            }
            if changed {
                continue;
            }
        }

        // (b) Bottom-up transitive free vars, expanded cost, and shadowing check.
        let mut bad_this_round: Vec<String> = Vec::new();
        for name in &topo {
            let callees: Vec<(String, usize)> = candidates[name]
                .callees
                .iter()
                .filter(|(k, _)| active_set.contains(k.as_str()))
                .map(|(k, &cnt)| (k.clone(), cnt))
                .collect();
            let mut trans_free = candidates[name].own_free.clone();
            let mut expanded = candidates[name].stmt_count;
            let mut depth = 1;
            let mut shadow_bad = false;
            for (callee, cnt) in &callees {
                let cc = &candidates[callee];
                // Caller's own bindings must not shadow callee's name or
                // callee's transitive free variables.
                if candidates[name].own_bound.contains(callee)
                    || cc
                        .trans_free
                        .iter()
                        .any(|fv| candidates[name].own_bound.contains(fv))
                {
                    shadow_bad = true;
                }
                trans_free.extend(cc.trans_free.iter().cloned());
                expanded = expanded.saturating_add(cnt.saturating_mul(cc.expanded_cost));
                depth = depth.max(1 + cc.depth);
            }
            // No free variable (excluding active sibling helper names, which
            // are already checked against `outer_inner_bindings`) may be
            // shadowed by any inner block of the outer function.
            if trans_free
                .iter()
                .any(|fv| !active_set.contains(fv.as_str()) && outer_inner_bindings.contains(fv))
            {
                shadow_bad = true;
            }
            let c = candidates.get_mut(name).unwrap();
            c.trans_free = trans_free;
            c.expanded_cost = expanded;
            c.depth = depth;
            // Reject before removing declarations. The emitter cannot fall
            // back to a normal call at the depth limit once they are gone.
            if shadow_bad || expanded > MAX_CALL_EXPANDED_STMTS || depth > MAX_INLINE_DEPTH {
                bad_this_round.push(name.clone());
            }
        }
        if !bad_this_round.is_empty() {
            for b in bad_this_round {
                rejected.insert(b);
            }
            continue;
        }

        // (c) Outer top-level lexical TDZ check: any outer call at statement
        //     `si` to helper `h` must be strictly after `h`'s own declaration
        //     (if `h` is a `const` arrow/function) and after the declaration
        //     index of every outer top-level lexical in `h.trans_free`.
        let mut tdz_bad: Vec<String> = Vec::new();
        for (si, callee) in &outer_calls {
            if !active_set.contains(callee.as_str()) {
                continue;
            }
            let c = &candidates[callee];
            let violates_tdz = (c.is_const_fn && *si <= c.stmt_idx)
                || c.trans_free.iter().any(|fv| {
                    outer_top_lexicals
                        .get(fv)
                        .is_some_and(|&decl_si| *si <= decl_si)
                });
            if violates_tdz {
                tdz_bad.push(callee.clone());
            }
        }
        if !tdz_bad.is_empty() {
            for b in tdz_bad {
                rejected.insert(b);
            }
            continue;
        }

        // (d) Total expansion budget check across outer call sites.
        let mut outer_counts: FxHashMap<&str, usize> = FxHashMap::default();
        for (_, callee) in &outer_calls {
            if active_set.contains(callee.as_str()) {
                *outer_counts.entry(callee.as_str()).or_insert(0) += 1;
            }
        }
        let mut total_expanded = 0usize;
        let mut worst: Option<(&str, usize)> = None;
        for (&name, &cnt) in &outer_counts {
            let contrib = cnt.saturating_mul(candidates[name].expanded_cost);
            total_expanded = total_expanded.saturating_add(contrib);
            if worst.is_none_or(|(_, w)| contrib > w) {
                worst = Some((name, contrib));
            }
        }
        if total_expanded > MAX_TOTAL_EXPANDED_STMTS {
            if let Some((wname, _)) = worst {
                rejected.insert(wname.to_string());
                continue;
            }
            return InlineLocalPlan::default();
        }

        // Converged! Build the final plan.
        let mut plan = InlineLocalPlan::default();
        let mut num_exclude_set: FxHashSet<String> = FxHashSet::default();
        for name in active {
            let c = candidates.remove(&name).unwrap();
            plan.fn_indices.insert(c.stmt_idx);
            num_exclude_set.extend(c.own_bound);
            num_exclude_set.extend(c.own_writes);
            plan.helpers.insert(
                c.name,
                Rc::new(InlineLocalFn {
                    params: c.params,
                    stmts: c.stmts,
                }),
            );
        }
        plan.num_exclude = num_exclude_set.into_iter().collect();
        return plan;
    }
}

/// Build an eligible `Candidate` from a top-level `Stmt::FnDecl` or
/// single-declarator `const f = (...) => ...` / `const f = function(...) {}`,
/// parsing its `lazy_span` body on demand if the pre-parser skipped it.
fn build_candidate(
    cx: &Compiler,
    stmt_idx: usize,
    name: &str,
    kind: RawCand<'_>,
    is_strict: bool,
) -> Option<Candidate> {
    let params = simple_ident_params(kind.params())?;
    let stmts: Vec<Stmt> = match kind {
        RawCand::FnDecl(f) | RawCand::ConstFnExpr(f) => {
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            {
                match f.body.lazy_span() {
                    Some(span) => {
                        if span.1.saturating_sub(span.0) > MAX_LAZY_HELPER_BYTES {
                            return None;
                        }
                        crate::parse::stmt::parse_lazy_fn_body(
                            &cx.source,
                            span,
                            &f.params,
                            is_strict,
                            false,
                        )
                        .ok()?
                        .stmts
                    }
                    None => f.body.stmts.clone(),
                }
            }
            #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
            {
                let _ = (cx, is_strict);
                f.body.stmts.clone()
            }
        }
        RawCand::ConstArrow(a) => match &a.body {
            ArrowBody::Expr(e) => vec![Stmt::Return(Some((**e).clone()))],
            ArrowBody::Block(b) => {
                #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                {
                    match b.lazy_span() {
                        Some(span) => {
                            if span.1.saturating_sub(span.0) > MAX_LAZY_HELPER_BYTES {
                                return None;
                            }
                            crate::parse::stmt::parse_lazy_fn_body(
                                &cx.source,
                                span,
                                &a.params,
                                is_strict,
                                false,
                            )
                            .ok()?
                            .stmts
                        }
                        None => b.stmts.clone(),
                    }
                }
                #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
                {
                    let _ = (cx, is_strict);
                    b.stmts.clone()
                }
            }
        },
    };

    // Reject forward references to top-level `let`/`const` inside the helper
    // (preserving TDZ ReferenceErrors without needing entry TDZ cells).
    if !capture::lexical_forward_refs(&stmts).is_empty() {
        return None;
    }

    let mut stmt_count = 0usize;
    let mut own_bound: FxHashSet<String> = params.iter().cloned().collect();
    let mut own_writes: FxHashSet<String> = FxHashSet::default();
    if !validate_helper_stmts(&stmts, &mut stmt_count, &mut own_bound, &mut own_writes) {
        return None;
    }

    let own_free = capture::free_vars(&params, &stmts);
    // The caller can still be using the register of a previously evaluated
    // operand or method receiver. Preserve the closure and its cell when an
    // assignment in this helper can change such a binding.
    if !own_writes.is_disjoint(&own_free)
        || own_free.contains("eval")
        || own_free.contains("arguments")
        || own_free.contains(capture::DIRECT_EVAL_CALL)
    {
        return None;
    }

    Some(Candidate {
        stmt_idx,
        name: name.to_string(),
        is_const_fn: kind.is_const_fn(),
        params,
        stmts,
        stmt_count,
        own_free,
        own_bound,
        own_writes,
        callees: FxHashMap::default(),
        trans_free: FxHashSet::default(),
        expanded_cost: stmt_count,
        depth: 1,
    })
}

/// Verify that every statement and expression inside a candidate helper uses
/// only constructs safe for inline expansion into the enclosing function.
fn validate_helper_stmts(
    stmts: &[Stmt],
    stmt_count: &mut usize,
    own_bound: &mut FxHashSet<String>,
    own_writes: &mut FxHashSet<String>,
) -> bool {
    let mut ok = true;
    let mut check = |n: Node<'_>| -> Flow {
        match n {
            Node::Stmt(s) => {
                *stmt_count += 1;
                if *stmt_count > MAX_HELPER_STMTS {
                    ok = false;
                    return Flow::Stop;
                }
                match s {
                    Stmt::Block(_)
                    | Stmt::Empty
                    | Stmt::Expr(_)
                    | Stmt::If { .. }
                    | Stmt::While { .. }
                    | Stmt::DoWhile { .. }
                    | Stmt::Switch { .. }
                    | Stmt::Return(_)
                    | Stmt::Throw(_) => {}
                    Stmt::Break(None) | Stmt::Continue(None) => {}
                    Stmt::For { init, .. } => {
                        // The visitor walks a for initializer's expressions
                        // without visiting a VarDecl statement for its names.
                        if let Some(ForInit::Var(d)) = init.as_deref() {
                            if !matches!(d.kind, VarKind::Let | VarKind::Const) {
                                ok = false;
                                return Flow::Stop;
                            }
                            for dd in &d.decls {
                                capture::collect_pattern_names(&dd.id, own_bound);
                            }
                        }
                    }
                    Stmt::VarDecl(d) => {
                        if !matches!(d.kind, VarKind::Let | VarKind::Const) {
                            ok = false;
                            return Flow::Stop;
                        }
                        for dd in &d.decls {
                            capture::collect_pattern_names(&dd.id, own_bound);
                        }
                    }
                    // Disallow var, using, labeled break/continue, try/catch/
                    // finally, for-in/for-of, with, debugger, nested decls.
                    Stmt::Break(Some(_))
                    | Stmt::Continue(Some(_))
                    | Stmt::ForIn { .. }
                    | Stmt::ForOf { .. }
                    | Stmt::Try { .. }
                    | Stmt::Labeled { .. }
                    | Stmt::With { .. }
                    | Stmt::Debugger
                    | Stmt::FnDecl(_)
                    | Stmt::ClassDecl(_)
                    | Stmt::Import(_)
                    | Stmt::Export(_) => {
                        ok = false;
                        return Flow::Stop;
                    }
                }
            }
            Node::Expr(e) => match e {
                Expr::This
                | Expr::Super
                | Expr::NewTarget
                | Expr::ImportMeta
                | Expr::ImportCall { .. }
                | Expr::Yield { .. }
                | Expr::Await(_)
                | Expr::Arrow(_)
                | Expr::Function(_)
                | Expr::Class(_)
                // Each emitted copy would create a different template object
                // for the same source site.
                | Expr::TaggedTemplate { .. }
                | Expr::PrivateIn { .. } => {
                    ok = false;
                    return Flow::Stop;
                }
                Expr::Ident(id) if &**id == "arguments" || &**id == "eval" => {
                    ok = false;
                    return Flow::Stop;
                }
                Expr::Member(m) if matches!(m.prop, MemberProp::Private(_)) => {
                    ok = false;
                    return Flow::Stop;
                }
                Expr::Assign { target, .. } | Expr::Update { target, .. } => {
                    collect_target_ident_names(target, own_writes);
                }
                _ => {}
            },
            Node::Function(_) | Node::Arrow(_) | Node::Class(_) => {
                ok = false;
                return Flow::Stop;
            }
            _ => {}
        }
        Flow::Go
    };
    visit::stmts(stmts, visit::arg(&mut check));
    ok
}

fn collect_target_ident_names(t: &Target, out: &mut FxHashSet<String>) {
    match t {
        Target::Ident { name, .. } => {
            out.insert(name.to_string());
        }
        Target::Member(_) | Target::Call(_) => {}
        Target::Array(elems) => {
            for e in elems.iter().flatten() {
                collect_target_ident_names(&e.target, out);
            }
        }
        Target::Object { props, rest } => {
            for p in props {
                collect_target_ident_names(&p.target, out);
            }
            if let Some(r) = rest {
                collect_target_ident_names(r, out);
            }
        }
    }
}

/// Collect all binding names declared inside NON-top-level scopes of one
/// top-level outer statement (blocks, `for` heads, `catch` params, inner
/// `function`/`class` declarations), excluding nested function/arrow bodies
/// (whose own bindings do not shadow outer calls).
fn collect_inner_bindings_top_stmt(s: &Stmt, out: &mut FxHashSet<String>) {
    match s {
        Stmt::VarDecl(_) | Stmt::Empty | Stmt::Expr(_) | Stmt::Return(_) | Stmt::Throw(_)
        | Stmt::Break(_) | Stmt::Continue(_) | Stmt::Debugger | Stmt::FnDecl(_)
        | Stmt::ClassDecl(_) | Stmt::Import(_) | Stmt::Export(_) => {}
        Stmt::Block(body) => {
            for st in body {
                collect_inner_bindings_nested(st, out);
            }
        }
        Stmt::If { cons, alt, .. } => {
            collect_inner_bindings_nested(cons, out);
            if let Some(a) = alt {
                collect_inner_bindings_nested(a, out);
            }
        }
        Stmt::While { body, .. }
        | Stmt::DoWhile { body, .. }
        | Stmt::Labeled { body, .. }
        | Stmt::With { body, .. } => {
            collect_inner_bindings_nested(body, out);
        }
        Stmt::For { init, body, .. } => {
            if let Some(ForInit::Var(d)) = init.as_deref() {
                for dd in &d.decls {
                    capture::collect_pattern_names(&dd.id, out);
                }
            }
            collect_inner_bindings_nested(body, out);
        }
        Stmt::ForIn { left, body, .. } | Stmt::ForOf { left, body, .. } => {
            if let ForTarget::Var(d) = left {
                for dd in &d.decls {
                    capture::collect_pattern_names(&dd.id, out);
                }
            }
            collect_inner_bindings_nested(body, out);
        }
        Stmt::Switch { cases, .. } => {
            for c in cases {
                for st in &c.body {
                    collect_inner_bindings_nested(st, out);
                }
            }
        }
        Stmt::Try { block, handler, finalizer } => {
            for st in block {
                collect_inner_bindings_nested(st, out);
            }
            if let Some(h) = handler {
                if let Some(p) = &h.param {
                    capture::collect_pattern_names(p, out);
                }
                for st in &h.body {
                    collect_inner_bindings_nested(st, out);
                }
            }
            if let Some(fin) = finalizer {
                for st in fin {
                    collect_inner_bindings_nested(st, out);
                }
            }
        }
    }
}

fn collect_inner_bindings_nested(s: &Stmt, out: &mut FxHashSet<String>) {
    match s {
        Stmt::VarDecl(d) => {
            for dd in &d.decls {
                capture::collect_pattern_names(&dd.id, out);
            }
        }
        Stmt::FnDecl(f) => {
            if let Some(id) = &f.name {
                out.insert(id.to_string());
            }
        }
        Stmt::ClassDecl(c) => {
            if let Some(id) = &c.name {
                out.insert(id.to_string());
            }
        }
        _ => collect_inner_bindings_top_stmt(s, out),
    }
}

/// Walk `stmt` to record direct non-optional, spread-free calls to candidate
/// helpers and mark any escaping reference (or free reference from any nested
/// non-candidate `Function` / `Arrow` / `Class`) in `rejected`.
fn scan_stmt_uses(
    s: &Stmt,
    candidates: &FxHashSet<String>,
    rejected: &mut FxHashSet<String>,
    on_call: &mut impl FnMut(&str),
    allow_nested_closures: bool,
) {
    match s {
        Stmt::Block(body) => {
            for st in body {
                scan_stmt_uses(st, candidates, rejected, on_call, allow_nested_closures);
            }
        }
        Stmt::Empty | Stmt::Debugger | Stmt::Break(_) | Stmt::Continue(_) | Stmt::Import(_) => {}
        Stmt::Expr(e) | Stmt::Throw(e) => {
            scan_expr_uses(e, candidates, rejected, on_call, allow_nested_closures);
        }
        Stmt::Return(e) => {
            if let Some(e) = e {
                scan_expr_uses(e, candidates, rejected, on_call, allow_nested_closures);
            }
        }
        Stmt::If { test, cons, alt } => {
            scan_expr_uses(test, candidates, rejected, on_call, allow_nested_closures);
            scan_stmt_uses(cons, candidates, rejected, on_call, allow_nested_closures);
            if let Some(a) = alt {
                scan_stmt_uses(a, candidates, rejected, on_call, allow_nested_closures);
            }
        }
        Stmt::While { test, body } | Stmt::DoWhile { body, test } => {
            scan_expr_uses(test, candidates, rejected, on_call, allow_nested_closures);
            scan_stmt_uses(body, candidates, rejected, on_call, allow_nested_closures);
        }
        Stmt::For { init, test, update, body } => {
            if let Some(init) = init.as_deref() {
                match init {
                    ForInit::Var(d) => {
                        for dd in &d.decls {
                            scan_pattern_uses(&dd.id, candidates, rejected, on_call, allow_nested_closures);
                            if let Some(e) = &dd.init {
                                scan_expr_uses(e, candidates, rejected, on_call, allow_nested_closures);
                            }
                        }
                    }
                    ForInit::Expr(e) => {
                        scan_expr_uses(e, candidates, rejected, on_call, allow_nested_closures);
                    }
                }
            }
            if let Some(t) = test {
                scan_expr_uses(t, candidates, rejected, on_call, allow_nested_closures);
            }
            if let Some(u) = update {
                scan_expr_uses(u, candidates, rejected, on_call, allow_nested_closures);
            }
            scan_stmt_uses(body, candidates, rejected, on_call, allow_nested_closures);
        }
        Stmt::ForIn { left, right, body } | Stmt::ForOf { left, right, body, .. } => {
            match left {
                ForTarget::Var(d) => {
                    for dd in &d.decls {
                        scan_pattern_uses(&dd.id, candidates, rejected, on_call, allow_nested_closures);
                        if let Some(e) = &dd.init {
                            scan_expr_uses(e, candidates, rejected, on_call, allow_nested_closures);
                        }
                    }
                }
                ForTarget::Target(t) => {
                    scan_target_uses(t, candidates, rejected, on_call, allow_nested_closures);
                }
            }
            scan_expr_uses(right, candidates, rejected, on_call, allow_nested_closures);
            scan_stmt_uses(body, candidates, rejected, on_call, allow_nested_closures);
        }
        Stmt::Switch { disc, cases } => {
            scan_expr_uses(disc, candidates, rejected, on_call, allow_nested_closures);
            for c in cases {
                if let Some(t) = &c.test {
                    scan_expr_uses(t, candidates, rejected, on_call, allow_nested_closures);
                }
                for st in &c.body {
                    scan_stmt_uses(st, candidates, rejected, on_call, allow_nested_closures);
                }
            }
        }
        Stmt::Try { block, handler, finalizer } => {
            for st in block {
                scan_stmt_uses(st, candidates, rejected, on_call, allow_nested_closures);
            }
            if let Some(h) = handler {
                if let Some(p) = &h.param {
                    scan_pattern_uses(p, candidates, rejected, on_call, allow_nested_closures);
                }
                for st in &h.body {
                    scan_stmt_uses(st, candidates, rejected, on_call, allow_nested_closures);
                }
            }
            if let Some(fin) = finalizer {
                for st in fin {
                    scan_stmt_uses(st, candidates, rejected, on_call, allow_nested_closures);
                }
            }
        }
        Stmt::Labeled { body, .. } => {
            scan_stmt_uses(body, candidates, rejected, on_call, allow_nested_closures);
        }
        Stmt::With { object, body } => {
            scan_expr_uses(object, candidates, rejected, on_call, allow_nested_closures);
            scan_stmt_uses(body, candidates, rejected, on_call, allow_nested_closures);
        }
        Stmt::VarDecl(d) => {
            for dd in &d.decls {
                scan_pattern_uses(&dd.id, candidates, rejected, on_call, allow_nested_closures);
                if let Some(e) = &dd.init {
                    scan_expr_uses(e, candidates, rejected, on_call, allow_nested_closures);
                }
            }
        }
        Stmt::FnDecl(f) => {
            if allow_nested_closures {
                for n in capture::function_free_matching(f, |nm| candidates.contains(nm)) {
                    rejected.insert(n);
                }
            }
        }
        Stmt::ClassDecl(c) => {
            if allow_nested_closures {
                reject_class_refs(c, candidates, rejected);
            }
        }
        Stmt::Export(_) => {}
    }
}

fn scan_expr_uses(
    e: &Expr,
    candidates: &FxHashSet<String>,
    rejected: &mut FxHashSet<String>,
    on_call: &mut impl FnMut(&str),
    allow_nested_closures: bool,
) {
    match e {
        Expr::Ident(id) => {
            if candidates.contains(id.as_ref()) {
                rejected.insert(id.to_string());
            }
        }
        Expr::Call(c) => {
            let direct_cand = if !c.optional && !c.args.iter().any(|a| matches!(a, Arg::Spread(_)))
            {
                match &c.callee {
                    Expr::Ident(id) if candidates.contains(id.as_ref()) => Some(id.as_ref()),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(cname) = direct_cand {
                on_call(cname);
            } else {
                scan_expr_uses(&c.callee, candidates, rejected, on_call, allow_nested_closures);
            }
            for a in &c.args {
                match a {
                    Arg::Expr(x) | Arg::Spread(x) => {
                        scan_expr_uses(x, candidates, rejected, on_call, allow_nested_closures);
                    }
                }
            }
        }
        Expr::This
        | Expr::Super
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Num(_)
        | Expr::BigInt(_)
        | Expr::Str(_)
        | Expr::Regex { .. }
        | Expr::NewTarget
        | Expr::ImportMeta => {}
        Expr::Array(items, _) => {
            for el in items.iter().flatten() {
                match el {
                    ArrayElem::Expr(x) | ArrayElem::Spread(x) => {
                        scan_expr_uses(x, candidates, rejected, on_call, allow_nested_closures);
                    }
                }
            }
        }
        Expr::Object(members, _) => {
            for m in members {
                match m {
                    ObjectMember::Prop { key, value, init, .. } => {
                        if let PropKey::Computed(k) = key {
                            scan_expr_uses(k, candidates, rejected, on_call, allow_nested_closures);
                        }
                        scan_expr_uses(value, candidates, rejected, on_call, allow_nested_closures);
                        if let Some(i) = init {
                            scan_expr_uses(i, candidates, rejected, on_call, allow_nested_closures);
                        }
                    }
                    ObjectMember::Method { key, func }
                    | ObjectMember::Get { key, func }
                    | ObjectMember::Set { key, func } => {
                        if let PropKey::Computed(k) = key {
                            scan_expr_uses(k, candidates, rejected, on_call, allow_nested_closures);
                        }
                        if allow_nested_closures {
                            for n in capture::function_free_matching(func, |nm| {
                                candidates.contains(nm)
                            }) {
                                rejected.insert(n);
                            }
                        }
                    }
                    ObjectMember::Spread(x) => {
                        scan_expr_uses(x, candidates, rejected, on_call, allow_nested_closures);
                    }
                }
            }
        }
        Expr::Template(t) => {
            for x in &t.exprs {
                scan_expr_uses(x, candidates, rejected, on_call, allow_nested_closures);
            }
        }
        Expr::TaggedTemplate { tag, quasi } => {
            scan_expr_uses(tag, candidates, rejected, on_call, allow_nested_closures);
            for x in &quasi.exprs {
                scan_expr_uses(x, candidates, rejected, on_call, allow_nested_closures);
            }
        }
        Expr::Unary { arg, .. } | Expr::Await(arg) | Expr::Chain(arg) => {
            scan_expr_uses(arg, candidates, rejected, on_call, allow_nested_closures);
        }
        Expr::Update { target, .. } => {
            scan_target_uses(target, candidates, rejected, on_call, allow_nested_closures);
        }
        Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } => {
            scan_expr_uses(left, candidates, rejected, on_call, allow_nested_closures);
            scan_expr_uses(right, candidates, rejected, on_call, allow_nested_closures);
        }
        Expr::Assign { target, value, .. } => {
            scan_target_uses(target, candidates, rejected, on_call, allow_nested_closures);
            scan_expr_uses(value, candidates, rejected, on_call, allow_nested_closures);
        }
        Expr::Cond { test, cons, alt } => {
            scan_expr_uses(test, candidates, rejected, on_call, allow_nested_closures);
            scan_expr_uses(cons, candidates, rejected, on_call, allow_nested_closures);
            scan_expr_uses(alt, candidates, rejected, on_call, allow_nested_closures);
        }
        Expr::New { callee, args, .. } => {
            scan_expr_uses(callee, candidates, rejected, on_call, allow_nested_closures);
            for a in args {
                match a {
                    Arg::Expr(x) | Arg::Spread(x) => {
                        scan_expr_uses(x, candidates, rejected, on_call, allow_nested_closures);
                    }
                }
            }
        }
        Expr::Member(m) => {
            scan_expr_uses(&m.object, candidates, rejected, on_call, allow_nested_closures);
            if let MemberProp::Computed(k) = &m.prop {
                scan_expr_uses(k, candidates, rejected, on_call, allow_nested_closures);
            }
        }
        Expr::Seq(v) => {
            for x in v {
                scan_expr_uses(x, candidates, rejected, on_call, allow_nested_closures);
            }
        }
        Expr::Function(f) => {
            if allow_nested_closures {
                for n in capture::function_free_matching(f, |nm| candidates.contains(nm)) {
                    rejected.insert(n);
                }
            }
        }
        Expr::Arrow(a) => {
            if allow_nested_closures {
                for n in capture::arrow_free_matching(a, |nm| candidates.contains(nm)) {
                    rejected.insert(n);
                }
            }
        }
        Expr::Class(c) => {
            if allow_nested_closures {
                reject_class_refs(c, candidates, rejected);
            }
        }
        Expr::Yield { arg, .. } => {
            if let Some(a) = arg {
                scan_expr_uses(a, candidates, rejected, on_call, allow_nested_closures);
            }
        }
        Expr::PrivateIn { object, .. } => {
            scan_expr_uses(object, candidates, rejected, on_call, allow_nested_closures);
        }
        Expr::ImportCall { spec, options, .. } => {
            scan_expr_uses(spec, candidates, rejected, on_call, allow_nested_closures);
            if let Some(o) = options {
                scan_expr_uses(o, candidates, rejected, on_call, allow_nested_closures);
            }
        }
    }
}

fn scan_target_uses(
    t: &Target,
    candidates: &FxHashSet<String>,
    rejected: &mut FxHashSet<String>,
    on_call: &mut impl FnMut(&str),
    allow_nested_closures: bool,
) {
    match t {
        Target::Ident { name, .. } => {
            if candidates.contains(name.as_ref()) {
                rejected.insert(name.to_string());
            }
        }
        Target::Member(m) => {
            scan_expr_uses(&m.object, candidates, rejected, on_call, allow_nested_closures);
            if let MemberProp::Computed(k) = &m.prop {
                scan_expr_uses(k, candidates, rejected, on_call, allow_nested_closures);
            }
        }
        Target::Call(c) => {
            scan_expr_uses(&c.callee, candidates, rejected, on_call, allow_nested_closures);
            for a in &c.args {
                match a {
                    Arg::Expr(x) | Arg::Spread(x) => {
                        scan_expr_uses(x, candidates, rejected, on_call, allow_nested_closures);
                    }
                }
            }
        }
        Target::Array(elems) => {
            for e in elems.iter().flatten() {
                scan_target_uses(&e.target, candidates, rejected, on_call, allow_nested_closures);
                if let Some(d) = &e.default {
                    scan_expr_uses(d, candidates, rejected, on_call, allow_nested_closures);
                }
            }
        }
        Target::Object { props, rest } => {
            for p in props {
                if let PropKey::Computed(k) = &p.key {
                    scan_expr_uses(k, candidates, rejected, on_call, allow_nested_closures);
                }
                scan_target_uses(&p.target, candidates, rejected, on_call, allow_nested_closures);
                if let Some(d) = &p.default {
                    scan_expr_uses(d, candidates, rejected, on_call, allow_nested_closures);
                }
            }
            if let Some(r) = rest {
                scan_target_uses(r, candidates, rejected, on_call, allow_nested_closures);
            }
        }
    }
}

fn scan_pattern_uses(
    p: &Pattern,
    candidates: &FxHashSet<String>,
    rejected: &mut FxHashSet<String>,
    on_call: &mut impl FnMut(&str),
    allow_nested_closures: bool,
) {
    match p {
        Pattern::Ident(_) => {}
        Pattern::Rest(inner) => {
            scan_pattern_uses(inner, candidates, rejected, on_call, allow_nested_closures);
        }
        Pattern::Assign { left, right } => {
            scan_pattern_uses(left, candidates, rejected, on_call, allow_nested_closures);
            scan_expr_uses(right, candidates, rejected, on_call, allow_nested_closures);
        }
        Pattern::Array(elems) => {
            for e in elems.iter().flatten() {
                scan_pattern_uses(&e.pat, candidates, rejected, on_call, allow_nested_closures);
            }
        }
        Pattern::Object { props, rest } => {
            for prop in props {
                if let PropKey::Computed(k) = &prop.key {
                    scan_expr_uses(k, candidates, rejected, on_call, allow_nested_closures);
                }
                scan_pattern_uses(&prop.value, candidates, rejected, on_call, allow_nested_closures);
            }
            if let Some(r) = rest {
                scan_pattern_uses(r, candidates, rejected, on_call, allow_nested_closures);
            }
        }
    }
}

fn reject_class_refs(
    c: &ast::Class,
    candidates: &FxHashSet<String>,
    rejected: &mut FxHashSet<String>,
) {
    let mut walk = |n: Node<'_>| -> Flow {
        match n {
            Node::Function(f) => {
                for nm in capture::function_free_matching(f, |k| candidates.contains(k)) {
                    rejected.insert(nm);
                }
                Flow::Skip
            }
            Node::Arrow(a) => {
                for nm in capture::arrow_free_matching(a, |k| candidates.contains(k)) {
                    rejected.insert(nm);
                }
                Flow::Skip
            }
            Node::Expr(Expr::Ident(id)) => {
                if candidates.contains(id.as_ref()) {
                    rejected.insert(id.to_string());
                }
                Flow::Go
            }
            Node::Target(Target::Ident { name, .. }) => {
                if candidates.contains(name.as_ref()) {
                    rejected.insert(name.to_string());
                }
                Flow::Go
            }
            _ => Flow::Go,
        }
    };
    visit::class(c, visit::arg(&mut walk));
}

impl<'a> FnCompiler<'a> {
    /// Whether the statement being compiled belongs to an inlined helper.
    #[inline(always)]
    pub(crate) fn in_inline_helper(&self) -> bool {
        !self.inline_locals.is_empty() && !self.inline_returns.is_empty()
    }

    /// If `c` is a direct non-optional, spread-free call to an approved local
    /// helper in `self.inline_locals`, expand its body inline into `dst` and
    /// return `Ok(Some(dst))`.
    pub(crate) fn try_inline_local_call(
        &mut self,
        c: &ast::CallExpr,
        dst: Reg,
    ) -> R<Option<Reg>> {
        if c.optional
            || self.inline_returns.len() >= MAX_INLINE_DEPTH
            || c.args.iter().any(|a| matches!(a, Arg::Spread(_)))
        {
            return Ok(None);
        }
        let Expr::Ident(id) = &c.callee else {
            return Ok(None);
        };
        let Some(helper) = self.inline_locals.get(id.as_ref()).cloned() else {
            return Ok(None);
        };

        let save = self.next_reg;
        let save_bool = self.bool_regs;
        // 1. Evaluate all call arguments left-to-right in the caller's scope
        //    (including any extra arguments beyond `helper.params.len()` for
        //    side-effect fidelity), saving each parameter's value in a fresh
        //    register so later arguments cannot clobber earlier ones.
        let n_params = helper.params.len();
        let mut arg_regs = Vec::with_capacity(n_params);
        for (i, arg) in c.args.iter().enumerate() {
            let Arg::Expr(expr) = arg else {
                unreachable!("spread filtered above");
            };
            if i < n_params {
                let r = self.alloc_reg();
                let v = self.expr_into(expr, r)?;
                if v != r {
                    self.emit(Instr::Move { dst: r, src: v });
                }
                arg_regs.push(r);
            } else {
                let _ = self.expr_discarded(expr)?;
            }
        }

        // 2. Allocate a fresh return register outside the helper scope so
        //    `dst` (which may alias a live outer local) is never clobbered
        //    before the helper finishes.
        let ret_reg = self.alloc_reg();

        // Outer `var_decl` initializers (e.g. `const name = getName(1)`) place
        // their LHS name into `param_tdz` while compiling the RHS. Call
        // arguments above already ran with that TDZ active; inside the helper
        // body itself, `plan()` proved no free variable is an uninitialized
        // outer lexical or inner-block binding, so any match against
        // `param_tdz` would falsely hit the helper's own local of the same
        // name (`const [name] = match`). Save and restore `param_tdz` around
        // the helper's scope.
        let saved_param_tdz = std::mem::take(&mut self.param_tdz);
        self.typeof_alias.clear();
        self.push_scope();
        for (i, pname) in helper.params.iter().enumerate() {
            let preg = self.declare_local_no_box(pname);
            if let Some(&ar) = arg_regs.get(i) {
                self.emit(Instr::Move { dst: preg, src: ar });
            } else {
                self.emit(Instr::LoadUndefined { dst: preg });
            }
        }

        self.inline_returns.push(InlineReturnCtx {
            ret_reg,
            exit_jumps: Vec::new(),
        });

        let mut compile_res = Ok(());
        let len = helper.stmts.len();
        let mut fell_through = true;
        for (idx, st) in helper.stmts.iter().enumerate() {
            let is_last = idx + 1 == len;
            if is_last {
                match st {
                    Stmt::Return(arg) => {
                        match arg {
                            Some(e) => match self.expr_into(e, ret_reg) {
                                Ok(v) => {
                                    if v != ret_reg {
                                        self.emit(Instr::Move { dst: ret_reg, src: v });
                                    }
                                }
                                Err(e) => {
                                    compile_res = Err(e);
                                    break;
                                }
                            },
                            None => {
                                self.emit(Instr::LoadUndefined { dst: ret_reg });
                            }
                        }
                        fell_through = false;
                        break;
                    }
                    Stmt::Throw(_) => {
                        if let Err(e) = self.stmt(st) {
                            compile_res = Err(e);
                            break;
                        }
                        fell_through = false;
                        break;
                    }
                    _ => {}
                }
            }
            if let Err(e) = self.stmt(st) {
                compile_res = Err(e);
                break;
            }
        }
        if compile_res.is_ok() && fell_through {
            self.emit(Instr::LoadUndefined { dst: ret_reg });
        }

        let ctx = self.inline_returns.pop().unwrap();
        let end = self.here();
        for j in ctx.exit_jumps {
            self.patch_jump(j, end);
        }
        self.pop_scope();
        self.param_tdz = saved_param_tdz;
        self.typeof_alias.clear();
        compile_res?;

        if ret_reg != dst {
            self.emit(Instr::Move { dst, src: ret_reg });
        }
        let restore = if dst < BOOL_BASE {
            save.max(dst.saturating_add(1))
        } else {
            save
        };
        self.set_next_reg(restore);
        if dst < BOOL_BASE || dst >= RECV_BASE {
            self.bool_regs = save_bool;
        }
        Ok(Some(dst))
    }

    /// Lower `return [expr];` inside an active inlined local helper call.
    pub(crate) fn emit_inline_return(&mut self, argument: Option<&ast::Expr>) -> R<()> {
        let ret_reg = self
            .inline_returns
            .last()
            .expect("emit_inline_return called outside inline helper")
            .ret_reg;
        match argument {
            Some(arg) => {
                let v = self.expr_into(arg, ret_reg)?;
                if v != ret_reg {
                    self.emit(Instr::Move { dst: ret_reg, src: v });
                }
            }
            None => {
                self.emit(Instr::LoadUndefined { dst: ret_reg });
            }
        }
        let j = self.here();
        self.emit(Instr::Jump { target: 0 });
        self.inline_returns.last_mut().unwrap().exit_jumps.push(j);
        Ok(())
    }
}
