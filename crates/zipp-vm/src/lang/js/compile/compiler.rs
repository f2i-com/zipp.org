// Split out of the former monolithic parent file by tools/split_rs.py.
// Pure code move: `use super::*` keeps the parent module's imports in
// scope, and items are widened to pub(crate) so the pieces still see
// each other. No logic changed.
#![allow(unused_imports)]
use super::*;

// The AST this compiles. Imported explicitly (rather than relying on the glob
// above) so the module qualifier is stable no matter how `mod.rs` spells its
// own import; an explicit `use` shadows a glob, so this cannot conflict.
use crate::parse::ast;
use crate::parse::token::StrVal;

fn checked_global_slot_index(len: usize) -> Option<u32> {
    let slot = u32::try_from(len).ok()?;
    (slot < u32::MAX).then_some(slot)
}

/// Default-on removal of unnecessary heap cells for arrow-body lexicals.
///
/// A block-bodied arrow used to pre-create a TDZ cell for every body-level
/// `let`/`const`/`class`, even when no nested callable could observe the binding.
/// A binding whose first possible reference is its own simple declaration does
/// not need that early cell: the declaration compiler enforces its initializer
/// TDZ directly, and all later uses can address a plain register. Captures,
/// direct eval, complex declarations and any earlier reference retain the cell.
/// Keeping the old lowering behind a same-binary switch makes the allocation/JIT
/// effect independently measurable.
#[inline]
fn arrow_lexical_unbox_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::{AtomicU8, Ordering};

    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    match ON.load(Ordering::Relaxed) {
        0 => false,
        1 => true,
        _ => {
            let on = crate::env_var_os("ZIPP_NO_ARROW_LEXICAL_UNBOX").is_none() as u8;
            ON.store(on, Ordering::Relaxed);
            on == 1
        }
    }
}

/// `ZIPP_NO_COPY_BOX=1` boxes every captured parameter at entry again,
/// instead of copying an unwritten one into each closure that captures it
/// (`capture::copy_box_names`).
#[inline(never)]
fn split_deferred_captures(
    params: &[String],
    params_ast: Option<&ast::Params>,
    body: &[ast::Stmt],
    captured: &mut HashSet<String>,
    box_later: bool,
    deferred_fns: &[(u32, u32)],
) -> (HashSet<String>, HashSet<String>) {
    if !box_later || captured.is_empty() {
        return (HashSet::default(), HashSet::default());
    }
    let late_boxed = capture::late_box_names(params_ast, body, captured);
    for n in &late_boxed {
        captured.remove(n);
    }
    let copy_boxed = if copy_box_enabled() {
        capture::copy_box_names(params, params_ast, body, captured, deferred_fns)
    } else {
        HashSet::default()
    };
    for n in &copy_boxed {
        captured.remove(n);
    }
    (late_boxed, copy_boxed)
}

#[inline]
pub(super) fn copy_box_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::{AtomicU8, Ordering};

    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    match ON.load(Ordering::Relaxed) {
        0 => false,
        1 => true,
        _ => {
            let on = crate::env_var_os("ZIPP_NO_COPY_BOX").is_none() as u8;
            ON.store(on, Ordering::Relaxed);
            on == 1
        }
    }
}

env_off_switch! {
    /// Allocate a separate copy of the same parameter cell for each sibling.
    fn shared_param_cell_enabled() = "ZIPP_NO_SHARED_PARAM_CELL"
}

env_off_switch! {
    /// Initialize every hoisted function cell before creating its closure.
    fn hoisted_cell_init_enabled() = "ZIPP_NO_HOISTED_CELL_INIT"
}

/// A captured declaration normally starts with an undefined cell and
/// installs its function later. If nothing has seen the cell, make it
/// directly from the function. No branch or call-site offsets exist yet.
fn fold_hoisted_cells(fc: &mut FnCompiler<'_>, params: usize, scratch: Reg, mut start: usize) {
    if fc.code.len() < start + 2
        || fc.code.len() > 128
        || !fc.cx.in_strict
        || fc.box_all_locals
        || fc.is_script
        || fc.spill_reg.is_some()
        || !fc.call_sites.is_empty()
        || !hoisted_cell_init_enabled()
        || !fc.code.iter().all(|i| matches!(i,
            Instr::MakeCell { .. } | Instr::MakeCellTdz { .. } | Instr::Move { .. }
            | Instr::MakeClosure { .. } | Instr::CellSet { .. }
        ))
    {
        return;
    }
    let mut end = fc.code.len();
    while end >= start + 2 {
        end -= 1;
        let Instr::CellSet { cell, src } = fc.code[end] else { continue };
        let Instr::MakeClosure { dst, func_id } = fc.code[end - 1] else { continue };
        // Only the scratch result of a declaration, never a parameter,
        // a persistent destination or a temporary copy of an upvalue.
        if dst != src || src < scratch || cell >= scratch || cell as usize <= params
            || !fc.cell_regs.contains(&cell) || fc.arguments_reg == Some(cell)
        {
            continue;
        }
        let mut init = None;
        let unseen = fc.code[..end].iter().enumerate().all(|(ip, op)| match *op {
            Instr::MakeCell { reg } if reg == cell => init.replace(ip).is_none(),
            Instr::MakeCell { .. } => true,
            Instr::MakeCellTdz { reg } => reg != cell,
            Instr::Move { dst, src } => dst != cell && src != cell,
            Instr::CellSet { cell: other, src } => other != cell && src != cell,
            // Includes the function being initialized: self-recursion and
            // a forward reference by an earlier sibling need the old cell.
            Instr::MakeClosure { dst, func_id } => dst != cell
                && fc.cx.functions[func_id as usize].upvalues.iter().all(|s| {
                    !matches!(*s, UpvalSource::ParentLocal(r) | UpvalSource::ParentLocalVal(r) if r == cell)
                }),
            _ => false,
        });
        if let Some(ip) = init.filter(|&ip| unseen && ip < start) {
            fc.code[end - 1] = Instr::MakeClosure { dst: cell, func_id };
            fc.code[end] = Instr::MakeCell { reg: cell };
            fc.code.remove(ip);
            start -= 1;
            end -= 1;
        }
    }
}

/// Several declarations hoisted together can need the same immutable
/// parameter alongside mutable cells. The mixed representation ordinarily
/// boxes its copy once per closure. Share one box for this activation only.
fn shared_param_cell(
    fc: &FnCompiler<'_>,
    params: &[String],
    body: &[ast::Stmt],
) -> Option<(String, Reg)> {
    // copy_box_names already excluded writes (including in nested functions),
    // shadowing and dynamic access. Require strict mode as well so a mapped
    // arguments object cannot alias the parameter.
    if fc.copy_boxed.is_empty()
        || !fc.cx.in_strict
        || fc.is_script
        || fc.box_all_locals
        || fc.spill_reg.is_some()
        || !fc.with_stack.is_empty()
        || !fc.inherited_with_shadows.is_empty()
        || !shared_param_cell_enabled()
        || body.iter().filter(|s| matches!(s, ast::Stmt::FnDecl(_))).nth(1).is_none()
    {
        return None;
    }
    let (index, name) = params.iter().enumerate().find(|(_, n)| fc.copy_boxed.contains(*n))?;
    let Binding::Local(src) = fc.resolve_existing(name)? else { return None };
    if src as usize != index + 1 || fc.const_regs.contains(&src) {
        return None;
    }
    let mut users = 0;
    for stmt in body {
        let ast::Stmt::FnDecl(f) = stmt else { continue };
        // Every destination must already be bound outside the scratch scope.
        if !matches!(
            fc.resolve_existing(f.name.as_deref()?),
            Some(Binding::Local(_) | Binding::LocalCell(_))
        ) {
            return None;
        }
        let free = capture::function_free_matching(f, |n| {
            n == name || matches!(fc.resolve_existing(n), Some(Binding::LocalCell(_)))
        });
        if free.contains(name) {
            // Do not turn a direct-value closure into a cell consumer.
            if !free.iter().any(|n| n != name) {
                return None;
            }
            users += 1;
        }
    }
    (users >= 2).then(|| (name.clone(), src))
}

#[inline(never)]
fn emit_body_stmts(
    fc: &mut FnCompiler<'_>,
    params: &[String],
    body: &[ast::Stmt],
    entry_fns: bool,
    has_top_using: bool,
    deferred_fns: &[(u32, u32)],
) -> R<()> {
    let mut defer_start = None;
    if entry_fns {
        let shared = if deferred_fns.is_empty() && !has_top_using && !params.is_empty() {
            shared_param_cell(fc, params, body)
        } else {
            None
        };
        if let Some((name, src)) = &shared {
            fc.push_scope();
            let reg = fc.alloc_reg();
            fc.emit(Instr::Move { dst: reg, src: *src });
            fc.emit(Instr::MakeCell { reg });
            fc.scopes.last_mut().unwrap().push((name.clone(), reg));
            fc.cell_regs.insert(reg);
        }
        let scratch = fc.next_reg;
        let start = fc.code.len();
        for (fi, s) in body.iter().enumerate() {
            if let ast::Stmt::FnDecl(f) = s {
                if f.name
                    .as_deref()
                    .is_some_and(|n| fc.inline_locals.contains_key(n))
                {
                    continue;
                }
                if !deferred_fns.iter().any(|&(df, _)| df == fi as u32) {
                    fc.func_decl(f)?;
                }
            }
        }
        if !params.is_empty() && deferred_fns.is_empty() && fc.next_reg == scratch {
            fold_hoisted_cells(fc, params.len(), scratch, start);
        }
        let defer = !params.is_empty() && deferred_fns.is_empty() && !has_top_using
            && fc.next_reg == scratch && defer::eligible(fc);
        // Keep parameter reads on the original register. A closure created
        // later still needs its shared cell, so reserve that slot anonymously.
        if shared.is_some() {
            fc.pop_scope();
            if defer {
                fc.alloc_reg();
            }
        }
        if defer {
            defer_start = Some((fc.code.len(), scratch));
        }
    }
    if has_top_using {
        // A function/generator/async/arrow body with a top-level `using`
        // disposes its resources on return/throw — same finally desugar as a block.
        fc.compile_using_block(body, entry_fns)?;
    } else {
        let mut empty_array = None;
        for (si, s) in body.iter().enumerate() {
            if !deferred_fns.is_empty() {
                for &(fi, at) in deferred_fns {
                    if at as usize == si {
                        if let ast::Stmt::FnDecl(f) = &body[fi as usize] {
                            fc.func_decl(f)?;
                        }
                    }
                }
            }
            if entry_fns && matches!(s, ast::Stmt::FnDecl(_)) {
                continue;
            }
            if !fc.inline_locals.is_empty() {
                if let ast::Stmt::VarDecl(d) = s {
                    if d.kind == ast::VarKind::Const
                        && d.decls.len() == 1
                        && matches!(&d.decls[0].id, ast::Pattern::Ident(id) if fc.inline_locals.contains_key(id.as_ref()))
                    {
                        continue;
                    }
                }
            }
            let ip = fc.code.len();
            let reg = fc.next_reg;
            fc.stmt(s)?;
            // A new top-level const has a permanent register. All later
            // argument and literal windows start above it.
            if fc.code.len() == ip + 1
                && matches!(fc.code[ip], Instr::NewArray { dst, argc: 0, .. } if dst == reg)
                && fc.const_regs.contains(&reg)
                && fc.scopes.last().is_some_and(|s| s.regs().any(|(_, r)| r == reg))
            {
                empty_array = Some((ip, reg));
            }
        }
        if let Some((ip, reg)) = empty_array {
            defer::empty_array(fc, ip, reg);
        }
    }
    if let Some((start, scratch)) = defer_start {
        defer::local_calls(fc, params.len(), start, scratch);
    }
    Ok(())
}

impl Compiler {
    /// Whether `name` names a binding of the eval's VARIABLE ENVIRONMENT — the
    /// calling function's own activation. Such a name is re-used by a top-level
    /// `var`/`function` declaration (EvalDeclarationInstantiation: the binding
    /// already exists, so the declaration is a no-op and the initializer assigns
    /// through it). A binding visible only through an ENCLOSING function is
    /// readable but is NOT the varEnv, so a declaration there shadows instead.
    pub(crate) fn eval_caller_var(&self, name: &str) -> bool {
        self.eval_caller_scope.iter().any(|n| n == name)
            && !self.eval_outer_scope.iter().any(|n| n == name)
    }

    pub(crate) fn new(source: &str) -> Compiler {
        let source: std::sync::Arc<str> = std::sync::Arc::from(source);
        Compiler {
            capture_memo: crate::capture::Session::new_with_source(source.clone()),
            dynamic_names: ast::DynamicNames::UNKNOWN,
            functions: Vec::new(),
            static_key_plan_sites: 0,
            static_key_plan_retained_bytes: 0,
            plan_budget: None,
            globals: Vec::new(),
            global_index: rustc_hash::FxHashMap::default(),
            classes: Vec::new(),
            class_names: Vec::new(),
            hoisted_globals: Vec::new(),
            hoisted_set: rustc_hash::FxHashSet::default(),
            source,
            source_index: std::cell::OnceCell::new(),
            origin: None,
            eval_mode: false,
            script_completion: false,
            eval_inherit_super: None,
            in_field_init: false,
            module_mode: false,
            main_goal: false,
            eval_locals: false,
            script_binds_globals: true,
            eval_inherit_super_obj: false,
            eval_caller_scope: Vec::new(),
            eval_outer_scope: Vec::new(),
            eval_catch_params: Vec::new(),
            eval_dynamic_names: rustc_hash::FxHashSet::default(),
            eval_fn_context: false,
            dyn_global_zone: false,
            force_strict: false,
            force_new_target_ok: false,
            in_strict: false,
            strict_expr_region: 0,
            new_target_ok: false,
            class_enclosing: Vec::new(),
            class_derived: false,
            compiling_ctor: false,
            private_names_stack: Vec::new(),
            heritage_classes: Vec::new(),
            static_init_element: None,
            eval_visible_privates: rustc_hash::FxHashSet::default(),
            in_derived_ctor: false,
            fn_ctor_no_self_name: false,
            const_globals: HashSet::default(),
            outer_consts: None,
            outer_const_globals: HashSet::default(),
            outer_lexicals: None,
            outer_lexical_globals: HashSet::default(),
            lexical_globals: HashSet::default(),
            decl_globals: HashSet::default(),
            module_exports: Vec::new(),
            module_reexports: Vec::new(),
            module_star_reexports: Vec::new(),
            module_ns_reexports: Vec::new(),
            module_imports: Vec::new(),
            with_name_counter: 0,
            pending_with_shadows: Vec::new(),
            obj_method_super: false,
            lazy_mode: super::lazy::lazy_mode(),
            lazy_jobs: std::collections::VecDeque::new(),
            lazy_seed: None,
            lazy_freeze: false,
            lazy_misses: Vec::new(),
            lazy_deferred: 0,
            lazy_scan: rustc_hash::FxHashMap::default(),
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            lazy_only_skipped: false,
        }
    }

    /// Global slots a module's top level DECLARES (var/let/const/function/class +
    /// the synthetic `*default*`) — remapped to per-module fresh slots by the
    /// loader. Meaningful only for module compiles; harmless (unused) for scripts.
    pub(crate) fn collect_module_decl_globals(&self) -> Vec<u32> {
        self.debug_assert_global_indexes();
        let mut v: Vec<u32> = self.decl_globals.iter().copied().collect();
        v.extend(self.lexical_globals.iter().copied());
        v.extend(self.const_globals.iter().copied());
        v.extend(self.hoisted_globals.iter().copied());
        if let Some(i) = self.existing_global_slot("*default*") {
            v.push(i as u32);
        }
        // An INLINE `export const x` / `export function f` is an
        // ExportNamedDeclaration, so the bare-declaration hoisting pre-passes above
        // never registered its slot. Add every exported LOCAL's slot directly so a
        // module's exports always get fresh per-module slots (isolation).
        for (_, local) in &self.module_exports {
            if let Some(i) = self.existing_global_slot(local) {
                v.push(i as u32);
            }
        }
        // Sorted for the same reason the emitted Program fields are: these come
        // from HashSets, and `RandomState` reseeds per INSTANCE, so the order
        // differs between two sets in one process, not merely between runs.
        crate::cold_sort::sort(&mut v);
        v
    }

    /// The program source by a function node's byte span, for
    /// `Function.prototype.toString`: a range of the one shared copy. Empty if
    /// the range is degenerate or not on a UTF-8 boundary (then `toString`
    /// uses the native-function fallback).
    pub(crate) fn src_slice(&self, start: u32, end: u32) -> SourceText {
        SourceText::slice(&self.source, start as usize, end as usize)
    }

    /// Give a function of an embedding preamble that records no call site one
    /// that holds no code, `start` being its node's offset: a stack then names
    /// its frames `zipp:preamble` (`FuncProto::is_plumbing`) as it names those
    /// of the preamble's functions that call something, rather than the
    /// script's.
    pub(crate) fn mark_preamble_fn(&self, proto: &mut FuncProto, start: u32) {
        use crate::bytecode::CallSite;
        let Some(origin) = &self.origin else { return };
        if origin.preamble && start < origin.guest.start && proto.call_sites.is_empty() {
            proto.call_sites = Box::new([CallSite { start: 0, end: 0, line: CallSite::PLUMBING, col: 0 }]);
        }
    }

    /// The `(line, column)` a call site at source byte offset `off` records
    /// (see `positions`): the source's own, or the host's under `origin`.
    pub(crate) fn line_col(&self, off: u32) -> (u32, u32) {
        let idx = self
            .source_index
            .get_or_init(|| super::positions::SourceIndex::new(&self.source));
        let (line, col) = idx.line_col(off);
        match &self.origin {
            Some(origin) => origin.place(idx, off, line, col),
            None => (line, col),
        }
    }

    /// Look up an already-reserved global without changing the deterministic
    /// slot-to-name vector. All name-to-slot reads go through the reverse index;
    /// the point assertion catches a stale/wrong map entry at its first use.
    pub(crate) fn existing_global_slot(&self, name: &str) -> Option<u32> {
        let slot = self.global_index.get(name).copied();
        #[cfg(debug_assertions)]
        if let Some(slot) = slot {
            debug_assert_eq!(
                self.globals.get(slot as usize).map(String::as_str),
                Some(name),
                "global_index slot disagrees with globals"
            );
        }
        slot
    }

    pub(crate) fn global_slot(&mut self, name: &str) -> u32 {
        if let Some(i) = self.existing_global_slot(name) {
            return i;
        }
        let i = checked_global_slot_index(self.globals.len())
            .expect("a program cannot contain more than u32::MAX globals");
        if self.outer_consts.as_ref().is_some_and(|names| names.contains(name)) {
            self.outer_const_globals.insert(i);
        }
        if self.outer_lexicals.as_ref().is_some_and(|names| names.contains(name)) {
            self.outer_lexical_globals.insert(i);
        }
        let owned = name.to_string();
        self.globals.push(owned.clone());
        let old = self.global_index.insert(owned, i);
        debug_assert!(old.is_none(), "global_index insertion replaced an entry");
        debug_assert_eq!(self.globals.len(), self.global_index.len());
        i
    }

    /// Append a top-level `var` slot exactly once while keeping its ordered
    /// replay vector and membership index in lockstep.
    fn record_hoisted_global(&mut self, slot: u32) {
        if self.hoisted_set.insert(slot) {
            self.hoisted_globals.push(slot);
        }
        debug_assert_eq!(self.hoisted_globals.len(), self.hoisted_set.len());
    }

    /// Full debug-only consistency check for the ordered compiler tables and
    /// their lookup indexes. This runs at compile/module boundaries, not per
    /// lookup, so debug builds retain linear rather than quadratic compilation.
    fn debug_assert_global_indexes(&self) {
        #[cfg(debug_assertions)]
        {
            debug_assert_eq!(self.globals.len(), self.global_index.len());
            for (slot, name) in self.globals.iter().enumerate() {
                debug_assert_eq!(
                    self.global_index.get(name).copied(),
                    Some(slot as u32),
                    "globals entry disagrees with global_index"
                );
            }
            debug_assert_eq!(self.hoisted_globals.len(), self.hoisted_set.len());
            let ordered_set: rustc_hash::FxHashSet<u32> =
                self.hoisted_globals.iter().copied().collect();
            debug_assert_eq!(
                ordered_set.len(),
                self.hoisted_globals.len(),
                "hoisted_globals contains a duplicate"
            );
            debug_assert_eq!(
                ordered_set, self.hoisted_set,
                "hoisted_globals disagrees with hoisted_set"
            );
        }
    }

    /// A program with neither identifier needs no per-function walk for
    /// these two questions. Closure capture itself is still analyzed.
    fn eval_and_arguments(&self, body: &[ast::Stmt], params: Option<&ast::Params>) -> (bool, bool) {
        let names = self.dynamic_names;
        if !names.eval && !names.arguments {
            return (false, false);
        }
        let [calls_eval, uses_arguments] =
            capture::stmts_refs_each(body, [capture::DIRECT_EVAL_CALL, "arguments"]);
        let eval = calls_eval
            || (names.eval
                && params.is_some_and(|p| capture::params_reference(capture::DIRECT_EVAL_CALL, p)));
        let arguments = uses_arguments
            || (names.arguments && params.is_some_and(|p| capture::params_reference("arguments", p)));
        (eval, arguments)
    }

    fn needs_arguments_cell(&self, body: &[ast::Stmt], params: Option<&ast::Params>, eval: bool) -> bool {
        // The string passed to eval can read arguments without an identifier
        // in this program's token stream.
        eval || (self.dynamic_names.arguments
            && (capture::nested_uses_arguments(body)
                || params.is_some_and(capture::params_nested_use_arguments)))
    }

    pub(crate) fn compile(&mut self, prog: &ast::Program) -> R<()> {
        self.dynamic_names = prog.dynamic_names;
        // Module code is always strict; a script is sloppy unless its directive
        // prologue says `"use strict"` (folded in by `compile_function_body`). A
        // direct eval from strict code forces strict for the whole eval program.
        // NOTE: `Program::strict` already ORs in the prologue, but this seeds only
        // the INHERITED strictness — the prologue is applied one level down, per
        // body, so `Goal::Module` (the old `source_type.is_module()`) is what is
        // read here and the field stays deliberately unused.
        self.in_strict = prog.goal == ast::Goal::Module || self.force_strict;
        // Reserve function id 0 for the top-level script body; fill it last so
        // nested function ids are stable as we discover them.
        self.functions.push(placeholder("<script>"));

        // Pass 1: hoist top-level function (and class) declaration names to globals.
        // Record their slots as non-configurable bindings (for `delete <name>`).
        // (A strict eval binds NOTHING globally — its declarations are locals.)
        let binds_globals = self.script_binds_globals;
        for s in prog.body.iter().filter(|_| binds_globals) {
            match s {
                ast::Stmt::FnDecl(f) => {
                    if let Some(id) = &f.name {
                        let slot = self.global_slot(id) as u32;
                        self.decl_globals.insert(slot);
                    }
                }
                ast::Stmt::ClassDecl(c) => {
                    if let Some(id) = &c.name {
                        let slot = self.global_slot(id) as u32;
                        self.decl_globals.insert(slot);
                    }
                }
                _ => {}
            }
        }
        // Also hoist every top-level `var` name (recursing through blocks/loops/
        // try/switch but not into nested functions). These slots are pre-set to
        // `undefined` at startup so `x; var x;` reads `undefined` rather than
        // throwing the never-declared ReferenceError.
        if self.script_binds_globals {
            let mut vars = rustc_hash::FxHashSet::default();
            for s in &prog.body {
                collect_hoisted_vars(s, &mut vars);
            }
            for name in sorted_name_vec(&vars) {
                // A name the CALLER binds is not a global var of the eval —
                // the declaration is a no-op and assignments write the cell.
                // A dynamic (EvalScope) name is never a global either.
                if self.eval_caller_var(&name) || self.eval_dynamic_names.contains(&name) {
                    continue;
                }
                let slot = self.global_slot(&name) as u32;
                self.record_hoisted_global(slot);
            }
        }

        // Compile the top-level body as function 0. The script binds its
        // `let`/`var`/function declarations to GLOBALS, but for-of/for-in loop
        // variables and catch params are true locals — so it still needs a
        // captured set, or a closure over such a local can't box it.
        let captured = capture::captured_locals(None, None, &prog.body);
        // A MODULE entry's top level is an async context (top-level `await`).
        let top_async = self.module_mode;
        let top = self.compile_function_body(
            None,
            None, // a script has no self-name binding
            &[],
            None,
            None,
            &prog.body,
            &prog.directives,
            true,
            false,     // top-level script is not a generator
            top_async, // a module top level is async (top-level await)
            captured,
            Vec::new(),
        )?;
        self.functions[0] = top;
        self.debug_assert_global_indexes();
        Ok(())
    }

    /// Compile a function (or the script top-level when `is_script`).
    /// `params` are parameter names; `body` are its statements.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compile_function_body(
        &mut self,
        name: Option<&str>,
        self_name: Option<&str>,
        params: &[String],
        rest: Option<&str>,
        params_ast: Option<&ast::Params>,
        body: &[ast::Stmt],
        directives: &[ast::Directive],
        is_script: bool,
        is_generator: bool,
        is_async: bool,
        captured: HashSet<String>,
        enclosing: Vec<EnclosingFn>,
    ) -> R<FuncProto> {
        // B192: a MODULE's completion value is spec-unobservable (Module
        // Record Evaluate() resolves undefined; dynamic import resolves the
        // NAMESPACE), so tracking it bought nothing and planted a
        // `LoadUndefined` + per-statement `Move` into every module top-level
        // loop body — which alone demoted such loops off the INT register
        // tier (3× on the isolated nest). Eval scripts keep it: `eval()`'s
        // RESULT is the completion value.
        let eval_completion =
            is_script && (self.eval_mode || self.script_completion) && !self.module_mode;
        // A real function body leaves any enclosing field-initializer context
        // (the eval ROOT script keeps it: PerformEval's ContainsArguments check
        // spans the eval program's top level and its arrows).
        let saved_field_init = if is_script {
            self.in_field_init
        } else {
            std::mem::replace(&mut self.in_field_init, false)
        };
        // A (non-arrow) function body has its own `this` — leave any enclosing
        // derived-constructor TDZ context (arrows keep it).
        let saved_idc = std::mem::replace(&mut self.in_derived_ctor, false);
        // Strict if the enclosing scope is strict OR this body opens with a
        // `"use strict"` directive. Propagate it to `cx` for the duration of the
        // body so nested functions/arrows inherit it; restore the parent's after.
        let parent_strict = self.in_strict;
        let is_strict = parent_strict || has_use_strict(directives);
        // Strict-mode early errors on the FormalParameterList: a parameter may not
        // be named `eval`/`arguments`, and names may not repeat (a duplicate is a
        // SyntaxError in strict mode even for otherwise-simple parameter lists).
        if is_strict {
            if let Some(pa) = params_ast {
                let mut ordered = Vec::new();
                collect_param_names_ordered(pa, &mut ordered);
                let mut seen = HashSet::default();
                for nm in &ordered {
                    strict_name_err(true, nm)?;
                    if !seen.insert(nm.as_str()) {
                        return Err(format!(
                            "SyntaxError: duplicate parameter name '{nm}' not allowed in strict mode"
                        ));
                    }
                }
            }
        }
        // Early errors on a generator/async FormalParameterList: a generator's
        // parameters may not contain a YieldExpression and an async function's
        // may not contain an AwaitExpression (covers `function* g(x = yield)`
        // and the dynamic `GeneratorFunction('x = yield', '')` forms; the AST
        // records no [Yield]/[Await] parameter context, so the check lives here).
        // A parameter's DEFAULT is `Pattern::Assign`'s right side and the rest
        // parameter is the trailing `Pattern::Rest`, so one walk over `items`
        // covers what used to be three separate scans (initializer, pattern, rest).
        // NOTE: that relies on `pattern_has_yield_or_await` recursing through BOTH
        // of those variants — they are the two the old parameter shape kept outside
        // the pattern, so they are exactly what its port must not drop.
        check_params_yield_await(params_ast, is_generator, is_async)?;
        // `new.target` is allowed inside an ordinary function, not at script/eval
        // top level; nested arrows inherit this. Restored at the end. A DIRECT eval
        // from inside a function/method/field initializer forces it on for the eval
        // script top level (the eval inherits the caller's new.target validity).
        let parent_nt = self.new_target_ok;
        self.new_target_ok = !is_script || self.force_new_target_ok;
        // CreateDynamicFunction (`new Function` & kin): the wrapper's
        // "anonymous" name is a source-text artifact only — the created
        // function gets SetFunctionName("anonymous") but NO self-name binding
        // (its params/body are parsed and instantiated separately), so
        // `typeof anonymous` inside is "undefined" (constructor-binding.js).
        // Consume the one-shot flag on the FIRST function named "anonymous":
        // compilation is depth-first, so that is the wrapper itself, never a
        // same-named function nested in its parameter defaults or body.
        let self_name = if self_name == Some("anonymous") && self.fn_ctor_no_self_name {
            self.fn_ctor_no_self_name = false;
            None
        } else {
            self_name
        };
        // A body that CALLS `eval` (here or in a nested function) may
        // direct-eval: box EVERY param and function-scoped local so the eval
        // program can close over the caller scope (cells outlive the frame for
        // closures the eval creates). The scan must ALSO see a call through a
        // LOCALLY-bound `eval` (`var eval = f`) — still a direct eval when its
        // value is %eval% — which is why it is not a free-name scan. A body
        // that only mentions `eval` cannot direct-eval (`capture::
        // DIRECT_EVAL_CALL`).
        let mut captured = captured;
        // What a function's body references, asked once (a script's is not).
        let (body_refs_eval, body_refs_arguments) = if is_script {
            (false, false)
        } else {
            self.eval_and_arguments(body, params_ast)
        };
        let saved_dyn_zone = self.dyn_global_zone;
        if body_refs_eval {
            self.dyn_global_zone = true;
        }
        // A sloppy FUNCTION-context eval root: its `var`/function names live in
        // the caller activation's dynamic EvalScope, never in a realm global.
        // The zone must cover the functions the eval CREATES as well, not just
        // its own top level — `fc.box_all_locals` below is per-FnCompiler and
        // does not reach nested bodies, so
        //     function h(){ return eval("var w = 5; (function(){ return w; })"); }
        //     h()()          // ReferenceError: w is not defined
        // compiled the inner `w` to a plain LoadGlobal that never consults the
        // EvalScope (staging/sm/eval/exhaustive-fun-*, sm/regress/regress-554955-*).
        if is_script && self.eval_fn_context {
            self.dyn_global_zone = true;
        }
        if body_refs_eval {
            let mut all: Vec<String> = params.to_vec();
            if let Some(r) = rest {
                all.push(r.to_string());
            }
            all.extend(hoisted_var_names(body));
            // The named function expression's own name too: the eval program
            // must close over its (immutable) cell — `eval("fn = 1")` resolves
            // the funcEnv binding, not a fresh global.
            if let Some(sn) = self_name {
                all.push(sn.to_string());
            }
            captured.extend(all);
        }
        // Bindings only directly returned closures capture stay plain until
        // the `return` that makes one (`capture::late_box_names`).
        let box_later = !(is_script || is_generator || is_async || body_refs_eval || body_refs_arguments);
        let has_top_using = FnCompiler::block_has_using(body);
        let mut inline_plan = if box_later && is_strict && !has_top_using {
            inline_local::plan(self, self_name, params, rest, params_ast, body, is_strict)
        } else {
            inline_local::InlineLocalPlan::default()
        };
        if !inline_plan.is_empty() {
            let new_captured = capture::captured_locals_excluding(
                self_name,
                params_ast,
                body,
                &inline_plan.fn_indices,
            );
            let mut total_top_fns = 0usize;
            let mut all_top_fns_inlined = true;
            for (si, s) in body.iter().enumerate() {
                if matches!(s, ast::Stmt::FnDecl(_)) {
                    total_top_fns += 1;
                    if !inline_plan.fn_indices.contains(&si) {
                        all_top_fns_inlined = false;
                    }
                }
            }
            if new_captured.is_empty() || (total_top_fns > 0 && all_top_fns_inlined) {
                captured = new_captured;
            } else {
                inline_plan = inline_local::InlineLocalPlan::default();
            }
        }
        let defer_cap_ok = box_later && (inline_plan.is_empty() || captured.is_empty());
        let deferred_fns = if defer_cap_ok && copy_box_enabled() && !has_top_using {
            capture::deferred_fn_decls(params_ast, self_name, body, &captured)
        } else {
            Vec::new()
        };
        let (late_boxed, copy_boxed) = split_deferred_captures(
            params,
            params_ast,
            body,
            &mut captured,
            defer_cap_ok,
            &deferred_fns,
        );
        let mut fc = FnCompiler::new(self, params, rest, captured, enclosing);
        fc.late_boxed = late_boxed;
        fc.copy_boxed = copy_boxed;
        fc.inline_locals = inline_plan.helpers;
        if body_refs_eval {
            fc.box_all_locals = true;
        }
        // An eval root with DYNAMIC (EvalScope) names compiles its global
        // accesses through the Dyn ops (same gate as eval-containing callers).
        if is_script && !fc.cx.eval_dynamic_names.is_empty() {
            fc.box_all_locals = true;
        }
        // A SCRIPT whose program calls `eval`: box block-level lexicals
        // and record eval-site maps so a direct eval sees them (the script's
        // globals keep their fast paths — only true block locals are boxed).
        if is_script && fc.cx.dynamic_names.eval
            && capture::free_vars(&[], body).contains(capture::DIRECT_EVAL_CALL)
        {
            fc.script_eval_lexicals = true;
        }
        // A FUNCTION-context eval root compiles its global accesses through
        // the Dyn ops — the caller activation's EvalScope (from this or an
        // earlier eval) may bind any name.
        if is_script && fc.cx.eval_fn_context {
            fc.box_all_locals = true;
        }
        if !fc.box_all_locals && !fc.script_eval_lexicals && numeric_locals_enabled() {
            let mut excluded: Vec<&str> = params.iter().map(String::as_str).collect();
            excluded.extend(rest);
            excluded.extend(self_name);
            excluded.push("arguments");
            for n in &inline_plan.num_exclude {
                excluded.push(n.as_str());
            }
            fc.num_locals = capture::numeric_locals(&excluded, params_ast, body);
        }
        // The eval ROOT closes over the caller bindings: seed them as upvalues
        // (the runtime hands the cells to the manually-built eval closure).
        if is_script && !fc.cx.eval_caller_scope.is_empty() {
            let seed = fc.cx.eval_caller_scope.clone();
            let mut ups = fc.upvalues.borrow_mut();
            for n in &seed {
                ups.push((n.clone(), UpvalSource::ParentLocal(0), false));
            }
        }
        fc.cx.in_strict = is_strict;
        fc.is_script = is_script;
        fc.in_generator = is_generator;
        fc.in_async = is_async;
        // A direct eval from a class member: the top-level eval script carries
        // the caller's home class as the u32::MAX sentinel (arrows inherit it;
        // plain nested functions reset super_class as usual).
        if is_script {
            if let Some(ctx) = fc.cx.eval_inherit_super.clone() {
                fc.super_class = Some(u32::MAX);
                fc.super_static = ctx.static_ctx;
                // PerformEval keeps the caller's [[ThisBindingStatus]], so a
                // direct eval in a DERIVED constructor may call `super()` —
                // rejected outright while this flag defaulted to false.
                fc.derived_class = ctx.derived_ctor;
                // …and the eval SCRIPT itself runs with the caller's derived-ctor
                // `this`-TDZ state: `this` reads are checked, arrows it defines
                // inherit the context (compile_arrow_body reads this flag), and a
                // NESTED direct eval re-inherits it (`eval("eval('super()')")`).
                fc.in_derived_ctor = ctx.derived_ctor;
            }
        }
        // An object-literal concise method / accessor compiles with object-method
        // super (set transiently by the object-literal compiler just before this).
        fc.super_home_obj = std::mem::take(&mut fc.cx.obj_method_super);
        // Direct eval inside an object-literal method: `super.x` in the eval
        // resolves via the caller's runtime [[HomeObject]] (closure_home is
        // stamped on the eval script value). After the take above, which is
        // always false for an eval script.
        if is_script && fc.cx.eval_inherit_super_obj {
            fc.super_home_obj = true;
        }
        // eval completion-value accumulator: a low, never-reclaimed register
        // (allocated right after `this`/params, below every statement's
        // save/restore high-water) seeded to `undefined`.
        if eval_completion {
            let cr = fc.alloc_reg();
            fc.emit(Instr::LoadUndefined { dst: cr });
            fc.completion_reg = Some(cr);
            // A directive prologue is a string-literal expression statement whose
            // value is a completion value (`eval("'use strict'")` === "use
            // strict"). Directives run before the body, so seed the completion with
            // each (the last wins) — body expression statements then overwrite it.
            for d in directives {
                // A directive's literal may carry lone surrogates
                // (`eval("'\uD800'")` completes with the 1-unit string).
                let idx = add_str_val_const(&mut fc, &d.value);
                fc.emit(Instr::LoadConst { dst: cr, idx });
            }
        }
        if !is_script {
            fc.reserve_arguments(); // non-arrow functions bind `arguments`
                                    // A nested arrow that reads `arguments` captures THIS function's
                                    // arguments object lexically: materialize it (uses_arguments) and box
                                    // its register into a cell so the arrow grabs the live cell as an upvalue.
                                    // (No-op when a formal named `arguments` suppressed the binding — the
                                    // arrow then captures the PARAMETER like any other name.)
                                    //
                                    // A body (or parameter default) that may DIRECT-EVAL needs the same
                                    // treatment: `free_vars` cannot look inside the eval string, so
                                    // nothing else marks `arguments` as used, and an unboxed binding is
                                    // absent from the eval site map — `function(){ return eval("arguments") }`
                                    // threw ReferenceError. A closure in a PARAMETER default is created
                                    // before the body runs and captures the same object, which the
                                    // body-only scan never sees.
            if fc.cx.needs_arguments_cell(body, params_ast, body_refs_eval) {
                if let Some(r) = fc.arguments_reg {
                    fc.uses_arguments = true;
                    fc.emit(Instr::MakeCell { reg: r });
                    fc.cell_regs.insert(r);
                }
            }
        }
        // A named function expression binds its own name to itself inside the body
        // (`(function f(){ … f … })`). Reserve a register AFTER the params/rest/
        // arguments slots (so the call ABI's fixed param layout is untouched), load
        // the running function value into it (LoadCallee), and — if a nested closure
        // captures the name — box it into a cell like a captured parameter. Only set
        // up when the name is actually referenced and not shadowed by a param/local.
        if let Some(sn) = self_name {
            // A body containing a direct eval may reference the name only
            // inside the eval STRING (invisible to free_vars): bind it anyway
            // so the eval program can close over it.
            if capture::free_vars(params, body).contains(sn) || body_refs_eval {
                let r = fc.alloc_reg();
                fc.emit(Instr::LoadCallee { dst: r });
                if fc.captured.contains(sn) {
                    // The self-name binding is IMMUTABLE: the cell is tagged
                    // so a nested closure's / eval's write is a sloppy no-op
                    // or a strict TypeError (the body's own writes are
                    // intercepted at compile time in store_binding).
                    fc.emit(Instr::MakeCellFnName { reg: r });
                    fc.cell_regs.insert(r);
                }
                fc.self_name = Some((sn.to_string(), r));
            }
        }

        // Apply default parameter values (`function f(x = expr)`) before the body:
        // for each defaulted param, `if (x === undefined) x = expr`.
        if let Some(pa) = params_ast {
            fc.bind_params(pa)?;
        }
        // The body's copies of parameter-scope names belong to the call-time
        // prologue too, so they run before a generator suspends below.
        if !is_script || !fc.cx.script_binds_globals {
            fc.split_param_scope_vars(params_ast, body);
        }
        // A generator (sync OR async) runs its parameter prologue eagerly at call
        // time and is then created suspended here; mark the body entry.
        if is_generator {
            fc.emit(Instr::GenStart);
        }

        // Hoist function declarations in this body so calls resolve before the
        // textual definition. Top-level names become globals (the VM
        // materialises the function object at startup via `name_global`).
        // Nested names become locals, populated by a `MakeFunc` at the point
        // `func_decl` reaches them.
        // A LABELLED declaration (`L: function f(){}`) is a TopLevelVarScoped-
        // Declaration of the body too, so the label chain is unwrapped here as
        // well — otherwise the name had no binding and `func_decl` emitted
        // nothing at all.
        for s in body {
            if let Some(f) = labelled_fn_decl(s) {
                if let Some(id) = &f.name {
                    if matches!(s, ast::Stmt::FnDecl(_)) && fc.inline_locals.contains_key(id.as_ref()) {
                        continue;
                    }
                    if is_script && fc.cx.script_binds_globals {
                        fc.cx.global_slot(id);
                    } else {
                        fc.declare_local(id);
                    }
                }
            }
        }

        // Annex B B.3.3: in a SLOPPY (non-script) function body, a `function`
        // declared inside a block also gets a function-scoped `var` binding,
        // initialized to undefined here and assigned the function value when the
        // block declaration executes (see func_decl). Names that would be an early
        // error (a formal parameter, or a lexical `let`/`const`/`class` in scope —
        // top-level OR an enclosing block/for-head/catch param) are skipped, as is
        // a top-level function name (already var-scoped).
        if !fc.cx.in_strict
            && (!is_script || fc.cx.script_binds_globals)
            && body.iter().any(|s| has_b33_block_fn(s, false))
        {
            let mut blockers = rustc_hash::FxHashSet::default();
            // `protect`: params + lexical/class names a same-named block function
            // must NOT touch (B.3.3 skip). Existing FUNCTION names are blockers (no
            // NEW b33 var) but are NOT protected — a block function updates them.
            let mut protect = rustc_hash::FxHashSet::default();
            let mut parameter_bindings = fc.param_names.clone();
            if let Some(pa) = params_ast {
                parameter_bindings.extend(param_pattern_leaves(pa));
            }
            for p in &parameter_bindings {
                blockers.insert(p.clone());
                protect.insert(p.clone());
            }
            // B.3.3.1 and `arguments`: retain the block binding and outer sync,
            // but do not create or initialize a new outer var below.
            // The extension's outer guard is `paramNames does not contain F`, and
            // since ES2018 `paramNames` is never mutated to hold "arguments" — the
            // arguments object is appended to a SEPARATE `paramBindings` list — so
            // the guard does not fire and the extension is NOT skipped. Only the
            // inner step is suppressed (`... and F is not "arguments"`), which
            // creates the var binding; the SetMutableBinding performed when the
            // block declaration is evaluated sits outside that guard and always
            // runs. So the arguments OBJECT is overwritten by the block function:
            //   function f(){ { function arguments(){} } return typeof arguments }
            // is "function", not "object".
            //
            // Protecting the name as well (what this used to do) implemented the
            // ES2017 text, where step 22.f really did append "arguments" to
            // parameterNames. test262 still carries a V8-authored 2017 test,
            // annexB/language/function-code/block-decl-func-skip-arguments.js,
            // that encodes the removed wording — V8 fails it, and passing it was
            // mistaken here for being MORE conformant than V8. It is not.
            //
            // `arguments` as a genuine FORMAL PARAMETER is unaffected: the params
            // loop above puts it in both sets, which is correct, because then
            // paramNames really does contain it and the whole extension is skipped.
            collect_b33_body_blockers(body, &mut blockers, &mut protect);
            fc.protect_names = protect;
            let b33 = if is_script {
                let mut b33 = rustc_hash::FxHashSet::default();
                // SCRIPT level: an existing top-level FUNCTION name is NOT a
                // blocker — the block function UPDATES its global binding at
                // declaration evaluation (B.3.3.3 SetMutableBinding; the
                // binding already exists via name_global materialization).
                let mut script_blockers = blockers.clone();
                let mut fn_names = rustc_hash::FxHashSet::default();
                for s in body {
                    if let Some(f) = labelled_fn_decl(s) {
                        if let Some(id) = &f.name {
                            script_blockers.remove(&**id);
                            fn_names.insert(id.to_string());
                        }
                    }
                }
                for s in body {
                    collect_b33_block_fns(s, false, &script_blockers, &mut b33);
                }
                // Sorted: global_slot() below hands out slots in this order.
                for name in &sorted_name_vec(&b33) {
                    // CreateGlobalVarBinding(undefined) at instantiation —
                    // rides the hoisted-globals machinery (startup seed for
                    // main scripts; the own-prop step for global-varEnv
                    // evals). The function itself stays BLOCK-local;
                    // func_decl copies the value out when the declaration
                    // evaluates. An existing-function name keeps its binding.
                    // A sloppy fn-context eval binds these in the CALLER's
                    // EvalScope (or updates a caller binding) instead — no
                    // realm global is created.
                    if fc.cx.eval_dynamic_names.contains(name) || fc.cx.eval_caller_var(name) {
                        continue;
                    }
                    if !fn_names.contains(name) {
                        let slot = fc.cx.global_slot(name) as u32;
                        fc.cx.record_hoisted_global(slot);
                    }
                }
                b33
            } else {
                fc.declare_b33_local_fns(body, &blockers, true)
            };
            fc.b33_names = b33;
        }

        // Hoist top-level lexical (`let`/`const`) names into `lexical_globals` so an
        // assignment to one BEFORE its declaration runs (its TDZ) is a ReferenceError
        // even in sloppy mode — `for ([x] of [[]]) {} let x;`. Only DIRECT top-level
        // declarations bind to globals (block-scoped lexicals don't leak), so a
        // VariableDeclaration nested in a block is not registered.
        // MODULE import pre-pass: bindings created by `import` declarations
        // HOIST (exist before any statement runs), are immutable, and module-
        // scoped. `export … from` specifiers are recorded as SideEffect loads
        // so dependencies evaluate in SOURCE order.
        // (Modules reach here through TWO pipelines: compile_module for the
        // entry — module_mode — and compile_eval(is_module) from the engine's
        // loader — eval_mode with module-style globals.)
        // NOTE: the `with { … }` clause is a plain `Vec<ImportAttribute>` on the
        // declaration now, so `with_clause_type` is called with that list —
        // `with_clause_type(&[ast::ImportAttribute])` is the ported signature this
        // assumes (string_accum.rs owns it).
        if is_script && (fc.cx.module_mode || (fc.cx.eval_mode && !fc.cx.eval_locals)) {
            use crate::bytecode::{ImportEntry, ImportName};
            for s in body {
                match s {
                    ast::Stmt::Import(d) => {
                        // `import defer * as ns` binds the module's DEFERRED
                        // namespace; `import source x` binds the target's
                        // ModuleSource object; a bindingless phase form stays
                        // load-only.
                        if !matches!(d.phase, ast::ImportPhase::Evaluation) {
                            let defer_ns_local = if matches!(d.phase, ast::ImportPhase::Defer) {
                                d.specifiers.iter().find_map(|sp| match sp {
                                    ast::ImportSpecifier::Namespace(local) => {
                                        Some(local.to_string())
                                    }
                                    _ => None,
                                })
                            } else {
                                None
                            };
                            // `import source x from '…'` parses as phase Source
                            // with a default-shaped binding specifier.
                            let source_local = if matches!(d.phase, ast::ImportPhase::Source) {
                                d.specifiers.iter().find_map(|sp| match sp {
                                    ast::ImportSpecifier::Default(local) => Some(local.to_string()),
                                    _ => None,
                                })
                            } else {
                                None
                            };
                            if let Some(local) = source_local {
                                let slot = fc.cx.global_slot(&local) as u32;
                                fc.cx.decl_globals.insert(slot);
                                fc.cx.const_globals.insert(slot);
                                fc.cx.module_imports.push(ImportEntry {
                                    local_slot: slot,
                                    import: ImportName::Source,
                                    specifier: str_val_text(&d.source),
                                    mtype: with_clause_type(&d.attributes),
                                });
                            } else if let Some(local) = defer_ns_local {
                                let slot = fc.cx.global_slot(&local) as u32;
                                fc.cx.decl_globals.insert(slot);
                                fc.cx.const_globals.insert(slot);
                                fc.cx.module_imports.push(ImportEntry {
                                    local_slot: slot,
                                    import: ImportName::DeferNamespace,
                                    specifier: str_val_text(&d.source),
                                    mtype: with_clause_type(&d.attributes),
                                });
                            } else {
                                fc.cx.module_imports.push(ImportEntry {
                                    local_slot: u32::MAX,
                                    import: ImportName::LoadOnly,
                                    specifier: str_val_text(&d.source),
                                    mtype: with_clause_type(&d.attributes),
                                });
                            }
                            continue;
                        }
                        let spec = str_val_text(&d.source);
                        // `import "m"` (no specifier clause at all) and
                        // `import {} from "m"` both arrive as an empty list —
                        // the same SideEffect entry either way, as before.
                        if !d.specifiers.is_empty() {
                            for sp in &d.specifiers {
                                let (local, import) = match sp {
                                    ast::ImportSpecifier::Named { imported, local } => (
                                        local.to_string(),
                                        ImportName::Named(module_export_name(imported)),
                                    ),
                                    ast::ImportSpecifier::Default(local) => {
                                        (local.to_string(), ImportName::Default)
                                    }
                                    ast::ImportSpecifier::Namespace(local) => {
                                        (local.to_string(), ImportName::Namespace)
                                    }
                                };
                                let slot = fc.cx.global_slot(&local) as u32;
                                fc.cx.decl_globals.insert(slot);
                                fc.cx.const_globals.insert(slot);
                                fc.cx.module_imports.push(ImportEntry {
                                    local_slot: slot,
                                    import,
                                    specifier: spec.clone(),
                                    mtype: with_clause_type(&d.attributes),
                                });
                            }
                        } else {
                            fc.cx.module_imports.push(ImportEntry {
                                local_slot: u32::MAX,
                                import: ImportName::SideEffect,
                                specifier: spec.clone(),
                                mtype: with_clause_type(&d.attributes),
                            });
                        }
                    }
                    // The two export forms that name a SOURCE module are one
                    // statement variant now, so they share an arm; the order of
                    // pushes is still source order.
                    ast::Stmt::Export(e) => match &**e {
                        ast::ExportDecl::Named {
                            source: Some(srcspec),
                            attributes,
                            ..
                        } => {
                            fc.cx.module_imports.push(ImportEntry {
                                local_slot: u32::MAX,
                                import: ImportName::SideEffect,
                                specifier: str_val_text(srcspec),
                                mtype: with_clause_type(attributes),
                            });
                        }
                        ast::ExportDecl::All {
                            source, attributes, ..
                        } => {
                            fc.cx.module_imports.push(ImportEntry {
                                local_slot: u32::MAX,
                                import: ImportName::SideEffect,
                                specifier: str_val_text(source),
                                mtype: with_clause_type(attributes),
                            });
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
        if is_script && !fc.cx.eval_locals {
            // (An `export let x` / `export class C` wraps the declaration in an
            // ExportNamedDeclaration — same lexical binding, same TDZ.)
            for s in body {
                let (var_decl, class_decl) = match s {
                    ast::Stmt::VarDecl(d) => (Some(d), None),
                    ast::Stmt::ClassDecl(c) => (None, Some(&**c)),
                    ast::Stmt::Export(e) => match &**e {
                        ast::ExportDecl::Decl(d) => match &**d {
                            ast::Stmt::VarDecl(v) => (Some(v), None),
                            ast::Stmt::ClassDecl(c) => (None, Some(&**c)),
                            _ => (None, None),
                        },
                        _ => (None, None),
                    },
                    _ => (None, None),
                };
                if let Some(d) = var_decl {
                    if d.kind.is_lexical() {
                        for decl in &d.decls {
                            if let ast::Pattern::Ident(id) = &decl.id {
                                // GlobalDeclarationInstantiation step 5: a top-level
                                // lexical name colliding with a RESTRICTED global
                                // property (the non-configurable value properties
                                // undefined/NaN/Infinity) is a SyntaxError.
                                if matches!(&**id, "undefined" | "NaN" | "Infinity") {
                                    return Err(format!(
                                        "SyntaxError: lexical declaration of '{id}' collides with a restricted global property"
                                    ));
                                }
                                let slot = fc.cx.global_slot(id) as u32;
                                fc.cx.lexical_globals.insert(slot);
                            }
                        }
                    }
                }
                // A top-level CLASS declaration is a lexical binding with the
                // same TDZ (typeof C before it runs is a ReferenceError).
                if let Some(c) = class_decl {
                    if let Some(id) = &c.name {
                        let slot = fc.cx.global_slot(id) as u32;
                        fc.cx.lexical_globals.insert(slot);
                    }
                }
            }
        }
        // EVAL top level: lexical declarations live in the eval's own
        // (discarded-on-return) lexical environment, never the realm's globals
        // (spec PerformEval NewDeclarativeEnvironment). Pre-create a TDZ cell
        // for EVERY top-level lexical name — EvalDeclarationInstantiation
        // creates them uninitialized before the body runs, so
        // `typeof x; let x;` throws ReferenceError. The textual declaration
        // reuses the cell (entry_lexicals), ending the TDZ.
        if is_script && fc.cx.eval_locals {
            for (name, is_const) in capture::direct_lexicals(body) {
                fc.emit_entry_tdz_cell(name, is_const);
            }
        }

        // Pre-declare every captured function-scope `var` so a function or closure
        // that captures a sibling `var` declared LATER finds its (undefined) cell at
        // creation time rather than failing to resolve it (`var g=function(){return
        // v}; var v=5; g()` ⇒ 5). `var_decl` reuses the binding. The register window
        // starts undefined, so the boxed cell holds undefined until the assignment.
        // (Lexical `let`/`const` are NOT pre-created — they have a TDZ and are bound
        // at their textual declaration.)
        if !is_script || !fc.cx.script_binds_globals {
            let mut hv = rustc_hash::FxHashSet::default();
            for s in body {
                collect_hoisted_vars(s, &mut hv);
            }
        // A `var arguments` shares the binding's register and is written in
        // place, past `resolve`: the object stays, whatever reads it.
        if hv.contains("arguments") && fc.arguments_reg.is_some() {
            fc.uses_arguments = true;
        }
            // Pre-declare EVERY hoisted var at entry (not just captured ones):
            // (1) a `var` declared inside a BLOCK must occupy a register BELOW
            // the block scope's, or the block's pop reclaims register space
            // while the function-scoped binding still references it (a later
            // local then aliases it: `{ var x = 2 } var z = 3` clobbered x);
            // (2) the with-chain's static fallback must resolve a `var`
            // textually after the `with` (unscopables-with); (3) `for (var k
            // in …)` heads resolve the hoisted binding instead of minting one.
            // More declared names than the register file can hold: the plain
            // locals past `SPILL_KEEP_REGS` go to a spill vector made here.
            // (A `with` resolves names dynamically through registers; such a
            // function keeps the old limit.)
            if !fc.box_all_locals {
                let (declared, has_with) = declared_binding_count(body);
                if declared > super::scopes::SPILL_TRIGGER && !has_with {
                    fc.start_spill();
                }
            }
            for name in &sorted_name_vec(&hv) {
                if !fc.scopes[0].binds(name) {
                    if fc.spills(name) {
                        // The vector starts undefined, as a register does.
                        fc.declare_spill(name);
                    } else {
                        fc.declare_local(name); // boxes a cell if captured (undefined)
                    }
                }
            }
            // FunctionDeclarationInstantiation with parameter EXPRESSIONS (a
            // non-simple list, sloppy mode): the body gets a SEPARATE var-env
            // binding for a hoisted `var arguments`, initialized to the
            // parameter environment's arguments object — so `var arguments = 0`
            // does not clobber the `arguments` a parameter-default closure
            // captured, while bare `var arguments;` still STARTS as that same
            // object (arguments-parameter-shadowing.js). A simple parameter
            // list (or strict mode) uses one environment, where the names stay
            // shared — the skip in the loop above is then exactly right.
            if !is_strict && params_ast.is_some_and(|pa| !pa.simple) && hv.contains("arguments") {
                if let Some(areg) = fc.arguments_reg {
                    fc.uses_arguments = true;
                    let body_reg = fc.declare_local("arguments");
                    fc.copy_binding_reg(areg, body_reg);
                }
            }
        }

        // Pre-create cells for captured function-body-level lexical (`let`/`const`/
        // `class`) bindings so a function materialised at entry (a forward
        // reference) can capture them. Only DIRECT top-level lexicals are
        // function-body-scoped (block-nested ones are block-local), so this scans
        // the body's own statements, not recursively. The textual declaration
        // REUSES the cell (var_decl / class_decl). Besides captured/eval-visible
        // names, the three immutable global value spellings take this path so a
        // same-named local lexical shadows them from body entry and observes TDZ.
        if !is_script {
            fc.predeclare_body_lexicals(body);
        }

        // Materialise top-level function declarations at entry so a forward call or
        // reference (`f(); function f(){}`, `var g = f; function f(){}`) resolves to
        // the live function object rather than an undefined hoist slot. Sibling
        // functions, captured vars, and captured lexicals are all bound above, so
        // each function's captures resolve. They are skipped in the statement loop
        // below (a function declaration has no textual side effects). Script-level
        // functions are materialised at VM startup, so this applies to nested
        // function bodies only.
        // An EVAL program ALSO initializes its top-level function declarations at
        // entry (EvalDeclarationInstantiation step 15 runs functionsToInitialize
        // before the body): `eval('initial = f; function f(){}')` reads the
        // function, not the caller's prior var value.
        let entry_fns = !is_script || !fc.cx.script_binds_globals || fc.cx.eval_mode;
        emit_body_stmts(&mut fc, params, body, entry_fns, has_top_using, &deferred_fns)?;
        fc.cx.in_strict = parent_strict; // restore: nested compiles are done
        fc.cx.new_target_ok = parent_nt;
        // An eval script returns its accumulated completion value; everything else
        // returns undefined.
        if let Some(cr) = fc.completion_reg {
            fc.emit(Instr::Return { src: cr });
        } else {
            fc.emit(Instr::ReturnUndefined);
        }

        let upvalues: Vec<UpvalSource> = fc.upvalues.borrow().iter().map(|(_, s, _)| *s).collect();
        fc.cx.in_field_init = saved_field_init;
        fc.cx.in_derived_ctor = saved_idc;
        fc.cx.dyn_global_zone = saved_dyn_zone;
        fc.typeof_alias_finish();
        fc.check_regs()?;
        let call_sites = fc.take_call_sites();
        let ArgumentsUse { arguments_reg, args_count_only, rest_all } =
            fc.settle_arguments(params, is_strict || !params_ast.is_some_and(|p| p.simple), body);
        Ok(FuncProto {
            name: name.unwrap_or("<script>").to_string(),
            code: fc.code,
            reg_count: fc.max_reg,
            param_count: params.len() as u16,
            length: params_ast
                .map(expected_arg_count)
                .unwrap_or(params.len() as u16),
            rest_reg: fc.rest_reg,
            rest_all,
            arguments_reg,
            args_count_only,
            is_generator,
            is_async,
            non_constructable: false, // a plain function/expression IS constructable
            lexical_this: false,
            // A plain function is not a static class element, so this stays
            // false for every ordinary body — but a direct-eval ROOT inherits
            // the caller's static-ness above, and the super ops read it from
            // the PROTO, not from their operands. Hard-coding false here made
            // `eval("super.m()")` inside a static method walk the instance
            // chain (`super.m is not a function`).
            super_static: fc.super_static,
            is_strict,
            // IsSimpleParameterList is decided by the parser and carried on
            // `Params`, so it is read, not recomputed.
            simple_params: params_ast.map(|pa| pa.simple).unwrap_or(false),
            constants: fc.constants,
            string_constants: fc.string_constants,
            static_key_plans: fc.static_key_plans,
            bigint_consts: fc.bigint_consts,
            wtf8_consts: fc.wtf8_consts.into_boxed_slice(),
            name_global: None, // set by the caller for top-level declarations
            upvalues,
            val_capture_regs: fc.val_capture_regs.into_boxed_slice(),
            eval_sites: std::mem::take(&mut fc.eval_sites).into_boxed_slice(),
            eval_calls: std::mem::take(&mut fc.eval_calls).into_boxed_slice(),
            source: SourceText::default(), // set by the caller from the function node's span
            fused: Default::default(),
            call_sites,
        })
    }

    /// Compile a class method or constructor. Like `compile_function_body` but
    /// (a) it closes over `class_enclosing` (the function containing the class), so
    /// a free var resolves to an upvalue, not a global — empty at script level, and
    /// (b) it first emits instance-field initializers `this.field = expr` (only
    /// for the constructor; `fields` is empty for plain methods). `this` is reg 0.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compile_class_fn(
        &mut self,
        name: &str,
        params: &[String],
        rest: Option<&str>,
        params_ast: Option<&ast::Params>,
        fields: &[(String, Option<&ast::Expr>)],
        computed_inits: &[Option<&ast::Expr>],
        // `field_order`: source order of the two field lists — (0 = `fields`,
        // 1 = `computed_inits`) -> index. Empty when there are no instance fields.
        field_order: &[(u8, usize)],
        body: &[ast::Stmt],
        super_class: Option<u32>,
        super_static: bool,
        is_generator: bool,
        is_async: bool,
        dec: Option<&DecFieldPlan<'_>>,
    ) -> R<FuncProto> {
        check_params_yield_await(params_ast, is_generator, is_async)?;
        // A nested closure in the method body may capture the method's own
        // params/locals — they must be boxed. (Class methods don't close over an
        // enclosing function in this subset, so the enclosing chain stays empty.)
        debug_assert!(params_ast.is_some() || (params.is_empty() && rest.is_none()));
        let mut captured = capture::captured_locals(None, params_ast, body);
        let (cls_body_refs_eval, cls_body_refs_arguments) = self.eval_and_arguments(body, params_ast);
        let saved_dyn_zone_cls = self.dyn_global_zone;
        if cls_body_refs_eval {
            self.dyn_global_zone = true;
            captured.extend(params.iter().cloned());
            if let Some(r) = rest {
                captured.insert(r.to_string());
            }
            if let Some(pa) = params_ast {
                captured.extend(param_pattern_leaves(pa));
            }
            captured.extend(hoisted_var_names(body));
        }
        let cls_box_later = !(is_generator
            || is_async
            || cls_body_refs_eval
            || cls_body_refs_arguments
            || !fields.is_empty()
            || !computed_inits.is_empty());
        let (cls_late_boxed, cls_copy_boxed) = split_deferred_captures(
            params,
            params_ast,
            body,
            &mut captured,
            cls_box_later,
            &[],
        );
        // Class bodies are always strict, regardless of the enclosing scope.
        let parent_strict = self.in_strict;
        // A class method/ctor/field-init closes over the function that contains
        // the class (its enclosing chain, stashed by compile_class), so a free var
        // resolves to an upvalue (not a global). `MakeClass` builds the per-method
        // closures at runtime. Empty at script level → free vars stay globals.
        let enclosing = self.class_enclosing.clone();
        // `new.target` is allowed in a class method/ctor/field-init body.
        let parent_nt = self.new_target_ok;
        self.new_target_ok = true;
        let saved_field_init = std::mem::replace(&mut self.in_field_init, false);
        // Consumed flag: set by the ctor call site just before this call. Only a
        // DERIVED class's constructor body (and arrows inside it) checks the
        // this-TDZ on `this` reads / super-property references.
        let is_ctor = std::mem::replace(&mut self.compiling_ctor, false);
        let saved_idc = self.in_derived_ctor;
        self.in_derived_ctor = is_ctor && self.class_derived;
        let mut fc = FnCompiler::new(self, params, rest, captured, enclosing);
        fc.late_boxed = cls_late_boxed;
        fc.copy_boxed = cls_copy_boxed;
        if cls_body_refs_eval {
            fc.box_all_locals = true;
        }
        // Not where field initializers compile into the body: the walk sees
        // the body only.
        if !cls_body_refs_eval && fields.is_empty() && computed_inits.is_empty() && numeric_locals_enabled() {
            let mut excluded: Vec<&str> = params.iter().map(String::as_str).collect();
            excluded.extend(rest);
            excluded.push("arguments");
            fc.num_locals = capture::numeric_locals(&excluded, params_ast, body);
        }
        fc.in_derived_ctor = fc.cx.in_derived_ctor;
        fc.cx.in_strict = true;
        fc.super_class = super_class;
        fc.super_static = super_static;
        fc.derived_class = fc.cx.class_derived;
        fc.in_generator = is_generator;
        fc.in_async = is_async;
        fc.reserve_arguments(); // class methods/ctors bind `arguments`
                                // A nested arrow reading `arguments` captures this method's arguments
                                // object lexically — materialize + box it (see compile_function_body,
                                // whose direct-eval / parameter-default cases apply here identically).
        if fc.cx.needs_arguments_cell(body, params_ast, cls_body_refs_eval) {
            if let Some(r) = fc.arguments_reg {
                fc.uses_arguments = true;
                fc.emit(Instr::MakeCell { reg: r });
                fc.cell_regs.insert(r);
            }
        }
        // 10.2.2 [[Construct]] step 5: for a BASE class, InitializeInstanceElements
        // runs on `thisArgument` BEFORE OrdinaryCallEvaluateBody — so the field
        // initializers precede FunctionDeclarationInstantiation's parameter
        // defaults. zipp inlines the initializers into the constructor, so the
        // spec order is an EMISSION order here; emitting them after `bind_params`
        // made `class A { x = "h" + g1(); constructor(o = g2()){} }` throw 20
        // instead of 10 (staging/sm/fields/init-order.js).
        //
        // Guarded: this inlined form lets an initializer resolve a name to a
        // PARAMETER register (already wrong — per 15.7.10 a field initializer is
        // its own function and never sees the constructor's parameters), and
        // hoisting it above `bind_params` would read that register unbound. When
        // an initializer mentions a parameter name at all, keep the old order.
        let mut param_names: HashSet<String> = params.iter().cloned().collect();
        if let Some(r) = rest {
            param_names.insert(r.to_string());
        }
        if let Some(pa) = params_ast {
            param_names.extend(param_pattern_leaves(pa));
        }
        let fields_first = params_ast.is_some()
            && (!fields.is_empty() || !computed_inits.is_empty())
            && !fields
                .iter()
                .filter_map(|(_, e)| *e)
                .chain(computed_inits.iter().filter_map(|e| *e))
                .any(|e| {
                    capture::expr_refs_all(e)
                        .iter()
                        .any(|n| param_names.contains(n))
                });
        if !fields_first {
            if let Some(pa) = params_ast {
                fc.bind_params(pa)?;
            }
            // Before `GenStart`: the body copies are part of the prologue.
            fc.split_param_scope_vars(params_ast, body);
        }
        // A generator method (sync OR async) runs its parameter prologue eagerly at
        // call and is created suspended here (a constructor is never a generator, so
        // no field initializers precede the body for this case).
        if is_generator {
            fc.emit(Instr::GenStart);
        }
        // InitializeInstanceElements: `constructor.[[Initializers]]` — the
        // `addInitializer` callbacks of this class's decorated instance METHODS,
        // getters and setters — run with `this` = the new object at the HEAD of
        // instance element initialization, before any field. (A `@bound` method's
        // initializer must be able to run before a field initializer that reads
        // the bound method.) A decorated FIELD or ACCESSOR's callbacks are not in
        // this list: they run right after their own element, below.
        if let Some(d) = dec.filter(|d| d.run_inits) {
            fc.emit(Instr::DecInits {
                class_id: d.class_id,
                which: 0,
                elem: 0,
                recv: 0,
            });
        }
        // Instance field initializers in SOURCE order (`this.field = expr`, this =
        // reg 0). `arguments` is an early SyntaxError inside an initializer (and
        // in any direct eval / arrow it contains).
        for &(which, i) in field_order {
            let save = fc.next_reg;
            // A named field carries its own key; a computed one took its key at
            // class-definition time and is stored positionally on the class.
            let (fname, finit, dec_elem) = if which == 0 {
                let (n, e) = &fields[i];
                (
                    Some(n),
                    *e,
                    dec.and_then(|d| d.named.get(i).copied().flatten()),
                )
            } else {
                (
                    None,
                    computed_inits[i],
                    dec.and_then(|d| d.computed.get(i).copied().flatten()),
                )
            };
            let v = match finit {
                Some(e) => {
                    fc.cx.in_field_init = true;
                    let r = fc.expr(e);
                    fc.cx.in_field_init = false;
                    r?
                }
                None => {
                    let t = fc.temp();
                    fc.emit(Instr::LoadUndefined { dst: t });
                    t
                }
            };
            // NamedEvaluation for anonymous initializers (incl. "#field" names).
            if let Some(fname) = fname {
                if matches!(finit, Some(e) if is_anonymous_fn_def(e)) {
                    let kr = fc.temp();
                    // The key as a guest string VALUE (an escaped "@@…" name
                    // reads back as its text).
                    let idx =
                        fc.add_string_const(crate::vm::helpers_numeric::guest_key_text(fname));
                    fc.emit(Instr::LoadConst { dst: kr, idx });
                    fc.emit(Instr::SetFnNameFromKey {
                        func: v,
                        key: kr,
                        prefix: 0,
                    });
                }
            }
            // A decorated field's value passes through whatever initializers its
            // decorators returned before it is defined. `DecField` writes back
            // through its `val` operand, so the value is first copied into a
            // temp — `fc.expr` may have handed back a live LOCAL's register.
            let v = match dec_elem {
                Some(elem) => {
                    let t = fc.temp();
                    fc.emit(Instr::Move { dst: t, src: v });
                    fc.emit(Instr::DecField {
                        class_id: dec.unwrap().class_id,
                        elem,
                        val: t,
                        recv: 0,
                    });
                    t
                }
                None => v,
            };
            match fname {
                // DefineField (CreateDataPropertyOrThrow) for PUBLIC fields —
                // never a [[Set]] (an inherited setter must not run; a Proxy
                // receiver's defineProperty trap must). Private "#fields" keep
                // the plain store (private semantics bypass proxies entirely).
                Some(fname) => {
                    let name_idx = fc.string_name(fname);
                    if crate::vm::is_private_key(fname) {
                        fc.emit(Instr::SetProp {
                            obj: 0,
                            name: name_idx,
                            val: v,
                            strict: false,
                        });
                    } else {
                        fc.emit(Instr::DefineField {
                            obj: 0,
                            name: name_idx,
                            val: v,
                        });
                    }
                }
                None => fc.emit(Instr::FieldInit {
                    key_index: i as u16,
                    val: v,
                    class_id: fc.super_class.unwrap_or(u32::MAX),
                    named: finit.is_some_and(is_anonymous_fn_def),
                }),
            }
            // InitializeFieldOrAccessor runs the element's OWN extraInitializers
            // last, so a `@dec x` initializer observes `this.x` already set and
            // the NEXT field still absent.
            if let Some(elem) = dec_elem {
                fc.emit(Instr::DecInits {
                    class_id: dec.unwrap().class_id,
                    which: 3,
                    elem,
                    recv: 0,
                });
            }
            fc.set_next_reg(save);
        }
        // …and only now the parameter prologue, when the base-class field
        // initializers above had to precede it (see `fields_first`).
        if fields_first {
            if let Some(pa) = params_ast {
                fc.bind_params(pa)?;
            }
            fc.split_param_scope_vars(params_ast, body);
        }
        // Hoisted declarations must capture the method/constructor's own
        // bindings even when their textual declarations appear later.
        for local in hoisted_var_names(body) {
            if !fc.scopes[0].binds(&local) {
                fc.declare_local(&local);
            }
        }
        fc.predeclare_body_lexicals(body);
        for s in body {
            if let ast::Stmt::FnDecl(f) = s {
                if let Some(id) = &f.name {
                    fc.declare_local(id);
                }
            }
        }
        // A class method / constructor / accessor / `static {}` body is a
        // FunctionBody (resp. ClassStaticBlockBody) like any other, so a
        // TOP-LEVEL `using` in it must dispose on exit — the same finally
        // desugar `compile_function_body` applies. Without this the resource was
        // registered and never disposed, so `class C { static { using x = r; } }`
        // never ran r[Symbol.dispose]
        // (staging/explicit-resource-management/call-dispose-methods.js).
        // Hoisted function declarations are materialised at entry (see
        // `compile_function_body`).
        for s in body {
            if let ast::Stmt::FnDecl(f) = s {
                fc.func_decl(f)?;
            }
        }
        if FnCompiler::block_has_using(body) {
            fc.compile_using_block(body, true)?;
        } else {
            for s in body {
                if let ast::Stmt::FnDecl(_) = s {
                    continue;
                }
                fc.stmt(s)?;
            }
        }
        fc.cx.in_strict = parent_strict; // restore after the (strict) class body
        fc.cx.new_target_ok = parent_nt;
        fc.emit(Instr::ReturnUndefined);
        let upvalues: Vec<UpvalSource> = fc.upvalues.borrow().iter().map(|(_, s, _)| *s).collect();
        fc.cx.in_field_init = saved_field_init;
        fc.cx.in_derived_ctor = saved_idc;
        fc.cx.dyn_global_zone = saved_dyn_zone_cls;
        fc.typeof_alias_finish();
        fc.check_regs()?;
        let call_sites = fc.take_call_sites();
        let ArgumentsUse { arguments_reg, args_count_only, rest_all } =
            fc.settle_arguments(params, true, body);
        Ok(FuncProto {
            name: name.to_string(),
            code: fc.code,
            reg_count: fc.max_reg,
            param_count: params.len() as u16,
            length: params_ast
                .map(expected_arg_count)
                .unwrap_or(params.len() as u16),
            rest_reg: fc.rest_reg,
            rest_all,
            arguments_reg,
            args_count_only,
            is_generator,
            is_async,
            // A class method/getter/setter is non-constructable. The class
            // CONSTRUCTOR is also compiled here, but it is reached only via the
            // HeapObj::Class [[Construct]] path (never as a raw Func), so this flag
            // is never consulted for it — safe to set uniformly.
            non_constructable: true,
            lexical_this: false, // a concise method gets its own `this`, not lexical
            super_static,        // true for static methods/getters/setters/blocks
            is_strict: true,
            // Strict (class body), so never a mapped `arguments`; the leaf
            // inliners read it as "binds its arguments positionally".
            simple_params: params_ast.map(|pa| pa.simple).unwrap_or(false),
            constants: fc.constants,
            string_constants: fc.string_constants,
            static_key_plans: fc.static_key_plans,
            bigint_consts: fc.bigint_consts,
            wtf8_consts: fc.wtf8_consts.into_boxed_slice(),
            name_global: None,
            upvalues,
            val_capture_regs: fc.val_capture_regs.into_boxed_slice(),
            eval_sites: std::mem::take(&mut fc.eval_sites).into_boxed_slice(),
            eval_calls: std::mem::take(&mut fc.eval_calls).into_boxed_slice(),
            source: SourceText::default(), // class methods: caller may override from span
            fused: Default::default(),
            call_sites,
        })
    }

    /// Compile an arrow function body (expression- or block-bodied).
    pub(crate) fn compile_arrow_body(
        &mut self,
        params: &[String],
        rest: Option<&str>,
        a: &ast::Arrow,
        captured: HashSet<String>,
        enclosing: Vec<EnclosingFn>,
        super_class: Option<u32>,
        super_static: bool,
        super_home_obj: bool,
        enclosing_derived: bool,
        enclosing_in_derived_ctor: bool,
    ) -> R<FuncProto> {
        let parent_strict = self.in_strict;
        // Only a BLOCK body has a directive prologue: `x => "use strict"` is a
        // value, not a directive, and the expression form carries no directives.
        let is_strict = parent_strict
            || match &a.body {
                ast::ArrowBody::Block(b) => has_use_strict(&b.directives),
                ast::ArrowBody::Expr(_) => false,
            };
        // An arrow that calls `eval` (incl. in its parameter defaults)
        // boxes its locals and records DirectEval sites like a function.
        let mut captured = captured;
        let arrow_refs_eval = self.dynamic_names.eval
            && (capture::free_vars_arrow(&[], &a.body).contains(capture::DIRECT_EVAL_CALL)
                || capture::params_reference(capture::DIRECT_EVAL_CALL, &a.params));
        if arrow_refs_eval {
            let mut all: Vec<String> = params.to_vec();
            if let Some(r) = rest {
                all.push(r.to_string());
            }
            captured.extend(all);
        }
        let saved_dyn_zone_arrow = self.dyn_global_zone;
        if arrow_refs_eval {
            self.dyn_global_zone = true;
        }
        let arrow_box_later = !(a.is_async || arrow_refs_eval);
        let arrow_has_top_using = match &a.body {
            ast::ArrowBody::Block(b) => FnCompiler::block_has_using(&b.stmts),
            ast::ArrowBody::Expr(_) => false,
        };
        let mut arrow_inline_plan = match &a.body {
            ast::ArrowBody::Block(b) if arrow_box_later && is_strict && !arrow_has_top_using => {
                inline_local::plan(self, None, params, rest, Some(&a.params), &b.stmts, is_strict)
            }
            _ => inline_local::InlineLocalPlan::default(),
        };
        if !arrow_inline_plan.is_empty() {
            if let ast::ArrowBody::Block(b) = &a.body {
                let new_captured = capture::captured_locals_excluding(
                    None,
                    Some(&a.params),
                    &b.stmts,
                    &arrow_inline_plan.fn_indices,
                );
                let mut total_top_fns = 0usize;
                let mut all_top_fns_inlined = true;
                for (si, s) in b.stmts.iter().enumerate() {
                    if matches!(s, ast::Stmt::FnDecl(_)) {
                        total_top_fns += 1;
                        if !arrow_inline_plan.fn_indices.contains(&si) {
                            all_top_fns_inlined = false;
                        }
                    }
                }
                if new_captured.is_empty() || (total_top_fns > 0 && all_top_fns_inlined) {
                    captured = new_captured;
                } else {
                    arrow_inline_plan = inline_local::InlineLocalPlan::default();
                }
            }
        }
        let arrow_defer_ok = arrow_box_later && (arrow_inline_plan.is_empty() || captured.is_empty());
        let arrow_deferred_fns = match &a.body {
            ast::ArrowBody::Block(b)
                if arrow_defer_ok && copy_box_enabled() && !arrow_has_top_using =>
            {
                capture::deferred_fn_decls(Some(&a.params), None, &b.stmts, &captured)
            }
            _ => Vec::new(),
        };
        let (arrow_late_boxed, arrow_copy_boxed) = match &a.body {
            ast::ArrowBody::Block(b) => split_deferred_captures(
                params,
                Some(&a.params),
                &b.stmts,
                &mut captured,
                arrow_defer_ok,
                &arrow_deferred_fns,
            ),
            ast::ArrowBody::Expr(e) => {
                let cb = if arrow_box_later && copy_box_enabled() {
                    capture::copy_box_names_expr(params, Some(&a.params), e, &captured)
                } else {
                    HashSet::default()
                };
                for n in &cb {
                    captured.remove(n);
                }
                (HashSet::default(), cb)
            }
        };
        let mut fc = FnCompiler::new(self, params, rest, captured, enclosing);
        fc.late_boxed = arrow_late_boxed;
        fc.copy_boxed = arrow_copy_boxed;
        fc.inline_locals = arrow_inline_plan.helpers;
        if arrow_refs_eval {
            fc.box_all_locals = true;
        }
        if let (false, ast::ArrowBody::Block(b), true) = (arrow_refs_eval, &a.body, numeric_locals_enabled()) {
            let mut excluded: Vec<&str> = params.iter().map(String::as_str).collect();
            excluded.extend(rest);
            excluded.push("arguments");
            for n in &arrow_inline_plan.num_exclude {
                excluded.push(n.as_str());
            }
            fc.num_locals = capture::numeric_locals(&excluded, Some(&a.params), &b.stmts);
        }
        fc.cx.in_strict = is_strict;
        // An arrow has no `super` binding of its own: `super.x` / `super.m()` inside
        // it resolves LEXICALLY to the enclosing non-arrow method's home class. The
        // runtime resolves super via the home-class id + the lexical `this` (which
        // arrows already capture), so propagating the enclosing method's compile-time
        // home-class id is sufficient.
        fc.super_class = super_class;
        // An arrow inside an OBJECT method inherits its object-method super context, so
        // `super.x` in the arrow resolves via the runtime [[HomeObject]] (which the
        // arrow's MakeArrow copies from the enclosing method's closure).
        fc.super_home_obj = super_home_obj;
        // An arrow inherits the enclosing method's static-ness (so `super.x` in an
        // arrow inside a static method resolves against the parent CLASS).
        fc.super_static = super_static;
        // An arrow inherits the enclosing method's derived-ness (so `super(...)` in an
        // arrow inside a derived constructor is allowed). `cx.class_derived` still
        // reflects the enclosing class while its method bodies (and their arrows) compile;
        // the enclosing FnCompiler's own flag ALSO feeds in, so an arrow compiled inside
        // a direct-eval script (whose root inherited derived-ness from the caller, while
        // `cx.class_derived` is false) may still call `super()`.
        fc.derived_class = fc.cx.class_derived || enclosing_derived;
        // Same route for the `this`-TDZ check: the enclosing activation's
        // derived-ctor-ness (a direct eval inside a derived ctor sets it on the
        // eval root; plain nesting sees `cx.in_derived_ctor`).
        fc.in_derived_ctor = fc.cx.in_derived_ctor || enclosing_in_derived_ctor;
        fc.in_async = a.is_async;
        fc.bind_params(&a.params)?;
        match &a.body {
            // `x => expr`: the body is the single expression to return. (The old
            // shape was a one-statement FunctionBody, so this branch also carried a
            // `ReturnUndefined` fallback for a statement that was not an expression
            // statement — unrepresentable now, hence gone.)
            ast::ArrowBody::Expr(e) => {
                let r = fc.expr(e)?;
                fc.emit(Instr::Return { src: r });
            }
            ast::ArrowBody::Block(b) => {
                // Sloppy arrows also run FunctionDeclarationInstantiation's
                // Annex B pass. In particular, `arguments` here is an own var,
                // not the enclosing function's implicit arguments object.
                if !is_strict {
                    let mut blockers: HashSet<String> = fc.param_names.iter().cloned().collect();
                    blockers.extend(param_pattern_leaves(&a.params));
                    let mut protect = blockers.clone();
                    collect_b33_body_blockers(&b.stmts, &mut blockers, &mut protect);
                    fc.protect_names = protect;
                    fc.b33_names = fc.declare_b33_local_fns(&b.stmts, &blockers, false);
                }
                // hoist nested function declarations (same as a normal body)
                for s in &b.stmts {
                    if let ast::Stmt::FnDecl(f) = s {
                        if let Some(id) = &f.name {
                            if fc.inline_locals.contains_key(id.as_ref()) {
                                continue;
                            }
                            fc.declare_local(id);
                        }
                    }
                }
                // Pre-declare every hoisted var at entry (mirrors the
                // function-body pass — register accounting + with-fallback +
                // for-head resolution; see that pass's comment).
                {
                    let mut hv = rustc_hash::FxHashSet::default();
                    for s in &b.stmts {
                        collect_hoisted_vars(s, &mut hv);
                    }
                    for name in &sorted_name_vec(&hv) {
                        if !fc.scopes[0].binds(name) {
                            fc.declare_local(name);
                        }
                    }
                    fc.split_param_scope_vars(Some(&a.params), &b.stmts);
                }
                // Pre-create cells for body-level lexical (`let`/`const`/`class`)
                // bindings, exactly as a function body does — an arrow body is a
                // scope like any other, and a nested function declaration hoisted
                // above the declaration must be able to capture its cell.
                //
                // Without this the forward reference finds no binding and compiles
                // to a GLOBAL load, so it fails at runtime with "x is not defined"
                // (not the TDZ error, which is what a real forward-read reports).
                // Webpack wraps whole bundles in `(() => { "use strict"; … })()`, so
                // every `function f(){ …G… } … const G = …` pair in a bundle hit
                // this — it is why react-router could not resolve its own helpers.
                {
                    let (lex, early_cell) = capture::arrow_entry_lexicals(&b.stmts);
                    for (name, is_const) in lex {
                        if fc.inline_locals.contains_key(name) {
                            continue;
                        }
                        // Captures/direct eval need address-stable storage;
                        // forward references need the early TDZ binding. A
                        // simple declaration reached before any reference can
                        // use the ordinary register path. The ablation switch
                        // keeps the historical eager-cell lowering exactly.
                        let needs_cell = !arrow_lexical_unbox_enabled()
                            || fc.captured.contains(name)
                            || fc.box_all_locals
                            || early_cell.contains(name);
                        if needs_cell {
                            fc.emit_entry_tdz_cell(name, is_const);
                        }
                    }
                }
                // Function declarations are materialised at entry, as in a
                // function body: a reference textually above the declaration
                // (`const t = [g]; function g() {}`) already sees the function.
                let arrow_has_using = FnCompiler::block_has_using(&b.stmts);
                emit_body_stmts(&mut fc, &[], &b.stmts, true, arrow_has_using, &arrow_deferred_fns)?;
                fc.emit(Instr::ReturnUndefined);
            }
        }
        fc.cx.in_strict = parent_strict; // restore: nested compiles are done
        fc.cx.dyn_global_zone = saved_dyn_zone_arrow;
        let upvalues: Vec<UpvalSource> = fc.upvalues.borrow().iter().map(|(_, s, _)| *s).collect();
        fc.typeof_alias_finish();
        fc.check_regs()?;
        let call_sites = fc.take_call_sites();
        let ArgumentsUse { arguments_reg, args_count_only, rest_all } =
            fc.settle_arguments(params, true, &[]);
        Ok(FuncProto {
            name: "<arrow>".to_string(),
            code: fc.code,
            reg_count: fc.max_reg,
            param_count: params.len() as u16,
            length: expected_arg_count(&a.params),
            rest_reg: fc.rest_reg,
            rest_all,
            arguments_reg,
            args_count_only,
            is_generator: false,
            is_async: a.is_async,
            non_constructable: true, // arrow functions have no [[Construct]]
            lexical_this: true,      // arrows capture `this` lexically (see FuncProto)
            super_static,            // inherited from the enclosing method/block
            is_strict,
            // IsSimpleParameterList is syntax, independent of whether the
            // function has an own `arguments` binding (arrows do not). Keeping
            // every arrow false unnecessarily excluded ordinary `(a, b) => …`
            // from positional-parameter JIT paths; arguments_reg/lexical_this
            // already carry the two arrow-specific semantics separately.
            simple_params: a.params.simple,
            constants: fc.constants,
            string_constants: fc.string_constants,
            static_key_plans: fc.static_key_plans,
            bigint_consts: fc.bigint_consts,
            wtf8_consts: fc.wtf8_consts.into_boxed_slice(),
            name_global: None,
            upvalues,
            val_capture_regs: fc.val_capture_regs.into_boxed_slice(),
            eval_sites: std::mem::take(&mut fc.eval_sites).into_boxed_slice(),
            eval_calls: std::mem::take(&mut fc.eval_calls).into_boxed_slice(),
            source: SourceText::default(), // set by compile_arrow from the arrow's span
            fused: Default::default(),
            call_sites,
        })
    }
}

/// The literal TEXT a string value carries into the constant pool / the module
/// tables: well-formed text verbatim, and a value holding lone surrogates
/// re-spelled in the MARKER form (`\u{FFFD}XXXX` per code unit, `\u{FFFD}fffd`
/// for a literal U+FFFD).
///
/// The marker spelling is not decoration: `resolve_const` decodes it back to
/// WTF-8 at intern time, and it is exactly the text the parser used to hand over
/// for a literal it flagged `lone_surrogates` — so keeping it keeps the emitted
/// `string_constants` byte-identical.
fn str_val_text(s: &StrVal) -> String {
    match s {
        StrVal::Utf8(t) => t.clone(),
        StrVal::Utf16(units) => {
            let mut wtf8: Vec<u8> = Vec::with_capacity(units.len() * 3);
            for r in char::decode_utf16(units.iter().copied()) {
                let cp = match r {
                    Ok(c) => c as u32,
                    Err(e) => e.unpaired_surrogate() as u32,
                };
                crate::heap::wtf8_push_cp(&mut wtf8, cp);
            }
            crate::heap::encode_lone_surrogate_markers(&wtf8)
        }
    }
}

/// Intern a [`StrVal`] as a string CONSTANT, routing a lone-surrogate value
/// through the WTF-8-decoding slot — the same choice the parser's
/// `lone_surrogates` flag used to drive.
///
/// NOTE: the representation IS the flag. `StrVal::from_utf16` collapses to
/// `Utf8` only when every unit pairs up, and a literal is flagged precisely when
/// one does not, so `Utf16` ⇔ the old `lone_surrogates == true`.
fn add_str_val_const(fc: &mut FnCompiler<'_>, s: &StrVal) -> u32 {
    match s {
        StrVal::Utf8(t) => fc.add_string_const(t),
        StrVal::Utf16(_) => fc.add_string_const_wtf8(&str_val_text(s)),
    }
}

#[cfg(test)]
mod m1_tests {
    use super::{checked_global_slot_index, Compiler};
    use std::fmt::Write;
    use std::time::Instant;

    #[test]
    fn dynamic_names_track_cooked_identifiers_in_both_lexer_tables() {
        use crate::front::parse_module;
        let plain = parse_module("export const f = x => x + 'eval arguments';").unwrap();
        assert!(!plain.dynamic_names.eval && !plain.dynamic_names.arguments);
        assert!(!format!("{plain:?}").contains("dynamic_names"));
        let src = r#"function f() { return \u0065val("arguments[0]"); }"#;
        let names = parse_module(src).unwrap().dynamic_names;
        assert!(names.eval && !names.arguments);
        let mut many = src.to_string();
        for n in 0..32 {
            write!(many, "let x{n};").unwrap();
        }
        many.push_str(r"function g() { return () => arg\u{75}ments[0]; }");
        let names = parse_module(&many).unwrap().dynamic_names;
        assert!(names.eval && names.arguments);
        // Large sources also use the lexer's direct-mapped identifier cache.
        many.insert_str(0, &format!("/*{}*/", "x".repeat(16_384)));
        let names = parse_module(&many).unwrap().dynamic_names;
        assert!(names.eval && names.arguments);
    }

    #[test]
    fn dynamic_names_keep_unknown_and_skipped_bodies_conservative() {
        let names = Compiler::new("").dynamic_names;
        assert!(names.eval && names.arguments);
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        {
            let mut opts = crate::parse::parser::ParseOptions::script();
            opts.skip_fn_bodies = true;
            let ast = crate::parse::stmt::parse("function f(){ return 1; }", opts).unwrap();
            assert!(ast.dynamic_names.eval && ast.dynamic_names.arguments);
        }
    }

    #[cfg(feature = "typescript")]
    #[test]
    fn dynamic_names_keep_typescript_and_jsx_lowering_conservative() {
        use crate::parse::{parser::ParseOptions, stmt::parse};
        let mut ts = ParseOptions::module();
        ts.typescript = true;
        let mut jsx = ParseOptions::module();
        jsx.jsx = Some(Default::default());
        for (src, opts) in [("let x: number = 1;", ts), ("const x = <span/>;", jsx)] {
            let ast = parse(src, opts).unwrap();
            assert!(ast.dynamic_names.eval && ast.dynamic_names.arguments);
        }
    }

    #[test]
    fn dynamic_names_preserve_direct_eval_and_lexical_arguments() {
        for (src, expected) in [
            (r#"function f(a) { return \u0065val("arguments[0]"); } console.log(f(7));"#, "7"),
            (r#"function f(a, b = \u0065val("arguments[0]")) { return b; } console.log(f(12));"#, "12"),
            (r#"class A { f(a) { return eval("arguments[0]"); } } console.log(new A().f(8));"#, "8"),
            (r"function f(a, read = () => arg\u0075ments[0]) { return read(); } console.log(f(9));", "9"),
            (r#"const f = x => eval("x"); console.log(f(10));"#, "10"),
            (r#"{ let x = 11; console.log(eval("x")); }"#, "11"),
        ] {
            let outcome = crate::run(src).unwrap();
            assert_eq!(outcome.error, None, "{src}");
            assert_eq!(outcome.output, [expected], "{src}");
        }
    }

    #[test]
    fn global_index_does_not_wrap_at_the_u16_boundary() {
        let mut compiler = Compiler::new("");
        for slot in 0..=(u16::MAX as u32 + 1) {
            let name = format!("global_{slot}");
            assert_eq!(compiler.global_slot(&name), slot);
        }
        assert_eq!(compiler.existing_global_slot("global_65536"), Some(65_536));
        compiler.debug_assert_global_indexes();
    }

    #[test]
    fn global_count_rejects_the_unrepresentable_next_slot() {
        assert_eq!(checked_global_slot_index(u32::MAX as usize), None);
    }

    #[test]
    #[ignore = "explicit compiler-only scalability sweep"]
    fn generated_function_compile_sweep() {
        let mut ns_per_mb = Vec::new();
        for count in [3_000, 6_000, 12_000, 24_000] {
            let mut source = String::with_capacity(count * 36);
            for i in 0..count {
                writeln!(
                    source,
                    "function generated_{i}() {{ return generated_{}; }}",
                    i.saturating_sub(1)
                )
                .unwrap();
            }
            let ast = crate::front::parse_script(&source).expect("generated script parses");
            let bytes = source.len();
            let started = Instant::now();
            drop(
                crate::compile::compile_program(&ast, &source).expect("generated script compiles"),
            );
            let elapsed = started.elapsed();
            let rate = elapsed.as_nanos() as f64 * 1_000_000.0 / bytes as f64;
            ns_per_mb.push(rate);
            eprintln!(
                "functions={count} bytes={bytes} elapsed={elapsed:?} ns_per_mb={:.0}",
                rate
            );
        }
        assert!(
            ns_per_mb[3] / ns_per_mb[2] < 1.25,
            "compiler throughput degraded by {:.3}x from 12k to 24k functions",
            ns_per_mb[3] / ns_per_mb[2]
        );
    }
}

#[inline(never)]
fn collect_b33_body_blockers(
    body: &[ast::Stmt],
    blockers: &mut HashSet<String>,
    protect: &mut HashSet<String>,
) {
    for s in body {
        match s {
            ast::Stmt::VarDecl(d) if d.kind.is_lexical() => {
                for decl in &d.decls {
                    capture::collect_pattern_names(&decl.id, blockers);
                    capture::collect_pattern_names(&decl.id, protect);
                }
            }
            ast::Stmt::ClassDecl(c) => {
                if let Some(id) = &c.name {
                    blockers.insert(id.to_string());
                    protect.insert(id.to_string());
                }
            }
            _ => {
                if let Some(id) = labelled_fn_decl(s).and_then(|f| f.name.as_ref()) {
                    blockers.insert(id.to_string());
                }
            }
        }
    }
}

impl<'a> FnCompiler<'a> {
    #[inline(never)]
    fn declare_b33_local_fns(
        &mut self,
        body: &[ast::Stmt],
        blockers: &HashSet<String>,
        skip_arguments: bool,
    ) -> HashSet<String> {
        let mut b33 = HashSet::default();
        for s in body {
            collect_b33_block_fns(s, false, blockers, &mut b33);
        }
        // Sorted: declare_local() below allocates registers in this order.
        for name in &sorted_name_vec(&b33) {
            if skip_arguments && name == "arguments" && self.arguments_reg.is_some() {
                continue;
            }
            let reg = self.declare_local(name);
            if self.cell_regs.contains(&reg) {
                let t = self.temp();
                self.emit(Instr::LoadUndefined { dst: t });
                self.emit(Instr::CellSet { cell: reg, src: t });
                self.dec_next_reg(1);
            } else {
                self.emit(Instr::LoadUndefined { dst: reg });
            }
        }
        b33
    }

    #[inline(never)]
    fn emit_entry_tdz_cell(&mut self, name: &str, is_const: bool) {
        if !self.scopes[0].binds(name) {
            let r = self.alloc_reg();
            self.scopes[0].push((name.to_string(), r));
            self.emit(Instr::MakeCellTdz { reg: r });
            self.cell_regs.insert(r);
            self.entry_lexicals.insert(name.to_string());
            self.entry_tdz_cells.insert(r);
            if is_const {
                self.pre_const_cells.insert(r);
            }
        }
    }

    #[inline(never)]
    fn copy_binding_reg(&mut self, src: u16, dst: u16) {
        match (
            self.cell_regs.contains(&src),
            self.cell_regs.contains(&dst),
        ) {
            (false, false) => self.emit(Instr::Move { dst, src }),
            (false, true) => self.emit(Instr::CellSet { cell: dst, src }),
            (true, false) => self.emit(Instr::CellGet { dst, cell: src }),
            (true, true) => {
                let t = self.temp();
                self.emit(Instr::CellGet { dst: t, cell: src });
                self.emit(Instr::CellSet { cell: dst, src: t });
                self.dec_next_reg(1);
            }
        }
    }

    /// FunctionDeclarationInstantiation step 28: a parameter list with
    /// expressions gives the body a SEPARATE var environment, where a `var`
    /// (or top-level function) re-declaring a parameter is a new binding that
    /// starts as the parameter's value. Sharing the parameter's binding let the
    /// body's `var x = 2` rewrite what a default's closure reads
    /// (`function f(x = 1, g = () => x) { var x = 2; return g(); }` gave 2).
    /// Only a closure created in the parameter list can tell the two apart,
    /// so only the names such a closure references get the body binding;
    /// every other function keeps one binding per name. (`arguments` has its
    /// own split in `compile_function_body`; a direct eval keeps the shared
    /// binding its site map was built for.)
    #[inline(never)]
    fn split_param_scope_vars(&mut self, params_ast: Option<&ast::Params>, body: &[ast::Stmt]) {
        let Some(pa) = params_ast else {
            return;
        };
        if pa.simple || self.box_all_locals {
            return;
        }
        let seen = capture::params_closure_refs(pa);
        if seen.is_empty() {
            return;
        }
        let mut names = rustc_hash::FxHashSet::default();
        for s in body {
            collect_hoisted_vars(s, &mut names);
            if let ast::Stmt::FnDecl(f) = s {
                if let Some(n) = &f.name {
                    names.insert(n.to_string());
                }
            }
        }
        for name in &sorted_name_vec(&names) {
            if name == "arguments" || !seen.contains(name) {
                continue;
            }
            // A parameter: always a register, never spilled.
            let Some(preg) = self.scopes[0]
                .slot_of(name)
                .and_then(super::scopes::Slot::reg)
            else {
                continue;
            };
            let breg = self.declare_local(name);
            self.copy_binding_reg(preg, breg);
        }
    }

    /// Allocate function-body lexical cells before hoisted closures capture them.
    #[inline(never)]
    fn predeclare_body_lexicals(&mut self, body: &[ast::Stmt]) {
        // A lexical that earlier code of the body references can be reached in
        // its TDZ. Without a binding from entry, that reference resolved past it
        // (`q = 1; let q;` wrote, and `typeof c; let c;` read, an outer or
        // global binding instead of throwing), so it takes the same TDZ cell a
        // captured lexical does. Code without such a reference is unaffected.
        let forward = capture::lexical_forward_refs(body);
        for (name, is_const) in capture::direct_lexicals(body) {
            if self.inline_locals.contains_key(name) {
                continue;
            }
            if self.captured.contains(name)
                || self.box_all_locals
                || forward.contains(name)
                || matches!(name, "undefined" | "NaN" | "Infinity")
            {
                self.emit_entry_tdz_cell(name, is_const);
            }
        }
    }
}
