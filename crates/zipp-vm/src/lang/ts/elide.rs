//! Import and export elision, at the end of a module.
//!
//! tsc drops an import binding the module only uses as a type, and the whole
//! import when that leaves it binding nothing; it drops `export { T }` of a
//! name that is only a type. Both matter at run time, not just for tidiness:
//! `import { Props } from "./types"` would ask `./types` for an export that
//! does not exist once its `interface Props` is erased, and linking fails.
//!
//! A type never reaches the syntax tree, so "used as a value" is "referred to
//! by the tree". The parser counts references to import bindings as it reads
//! them (`Parser::ts_note_ref`), which settles every module whose imports
//! come before the code that uses them; one with an import after other
//! statements has its references counted from the finished tree instead.

use super::name_key;
use crate::parse::ast::*;
use crate::parse::parser::Parser;
use crate::parse::visit::{self, Node};

impl<'s> Parser<'s> {
    /// Elide `body`'s type-only imports and exports. Runs where the module's
    /// `export { x }` names would be checked against its bindings, and takes
    /// that check's place.
    pub(crate) fn ts_finish_program(&mut self, body: &mut Vec<Stmt>) {
        if self.goal != Goal::Module {
            return;
        }
        // `export { T }` of a name the module binds nothing to: in TypeScript
        // that checks, it is a type (an interface, an alias, an `import type`)
        // or an ambient declaration, none of which exist at run time.
        let pending = std::mem::take(&mut self.pending_export_locals);
        if pending.iter().any(|(n, _)| !self.scopes.module_binds(n)) {
            for s in body.iter_mut() {
                let Stmt::Export(e) = s else { continue };
                let ExportDecl::Named {
                    specifiers,
                    source: None,
                    ..
                } = &mut **e
                else {
                    continue;
                };
                if specifiers.is_empty() {
                    continue;
                }
                specifiers.retain(|sp| match &sp.local {
                    ModuleExportName::Ident(n) => self.scopes.module_binds(n),
                    ModuleExportName::Str(_) => true,
                });
                if specifiers.is_empty() {
                    *s = Stmt::Empty;
                }
            }
        }
        // An import whose name a local value declaration took is a type.
        let clashes = std::mem::take(&mut self.scopes.import_clashes);
        for name in &clashes {
            for s in body.iter_mut() {
                let Stmt::Import(d) = s else { continue };
                if d.specifiers.is_empty() {
                    continue;
                }
                d.specifiers.retain(|sp| match sp {
                    ImportSpecifier::Default(n) | ImportSpecifier::Namespace(n) => n != name,
                    ImportSpecifier::Named { local, .. } => local != name,
                });
                if d.specifiers.is_empty() {
                    *s = Stmt::Empty;
                }
            }
        }
        if self.ts_state.imports.is_empty() {
            return;
        }
        let all = std::mem::take(&mut self.ts_state.imports);
        let mut used = std::mem::take(&mut self.ts_state.used_imports);
        if self.ts_state.late_import {
            count_references(body, &all, &mut used);
        }
        for s in body.iter_mut() {
            let Stmt::Import(d) = s else { continue };
            if d.specifiers.is_empty() {
                continue;
            }
            d.specifiers.retain(|sp| {
                let local = match sp {
                    ImportSpecifier::Default(n) | ImportSpecifier::Namespace(n) => n,
                    ImportSpecifier::Named { local, .. } => local,
                };
                let key = name_key(local);
                !all.contains(&key) || used.contains(&key)
            });
            if d.specifiers.is_empty() {
                *s = Stmt::Empty;
            }
        }
        self.ts_bind_required(body);
    }

    /// `import x = require("m")` in a module, read as `import * as x from
    /// "m"`: `x` is what `require` gives, a CommonJS module's
    /// `module.exports` (which its namespace has under that name) and an
    /// ES module's namespace.
    fn ts_bind_required(&mut self, body: &mut Vec<Stmt>) {
        for local in std::mem::take(&mut self.ts_state.required) {
            let Some(at) = body.iter().position(|s| {
                matches!(s, Stmt::Import(d) if matches!(d.specifiers.as_slice(),
                    [ImportSpecifier::Namespace(n)] if *n == local))
            }) else {
                continue;
            };
            let ns: Name = format!("%{local}").into();
            if let Stmt::Import(d) = &mut body[at] {
                d.specifiers = vec![ImportSpecifier::Namespace(ns.clone())];
            }
            let ident = || Expr::Ident(ns.clone());
            let key = || super::lower::str_expr("module.exports");
            let value = Expr::Cond {
                test: Box::new(Expr::Binary { op: BinaryOp::In, left: Box::new(key()), right: Box::new(ident()) }),
                cons: Box::new(super::lower::computed(ident(), key())),
                alt: Box::new(ident()),
            };
            body.insert(at + 1, super::lower::var_stmt(VarKind::Const, &local, Some(value)));
        }
    }
}

/// Mark each import binding of `all` the tree refers to in `used`.
fn count_references(
    body: &[Stmt],
    all: &rustc_hash::FxHashSet<usize>,
    used: &mut rustc_hash::FxHashSet<usize>,
) {
    let mut mark = |n: &Name| {
        let key = name_key(n);
        if all.contains(&key) {
            used.insert(key);
        }
    };
    for s in body {
        if let Stmt::Export(e) = s {
            if let ExportDecl::Named {
                specifiers,
                source: None,
                ..
            } = &**e
            {
                for sp in specifiers {
                    if let ModuleExportName::Ident(n) = &sp.local {
                        mark(n);
                    }
                }
            }
        }
    }
    visit::stmts(body, visit::arg(&mut |node| {
        match node {
            Node::Expr(Expr::Ident(n)) => mark(n),
            Node::Target(Target::Ident { name, .. }) => mark(name),
            _ => {}
        }
        visit::Flow::Go
    }));
}
