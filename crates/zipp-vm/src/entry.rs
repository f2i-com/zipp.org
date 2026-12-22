//! Running a program from its file, as `node FILE` runs it.
//!
//! A `.js` file is a CommonJS script or an ES module, and Node decides which:
//! `.mjs` and `.cjs` say so, then the `"type"` of the nearest package.json,
//! and with neither the text itself (Node's syntax detection): a module when
//! it does not parse as a script and does as a module. The module loader
//! asks the same of the `.js` files a program imports ([`declared_format`],
//! `Vm::node_format`).
//!
//! The text is read and parsed once: the tree that decided is the one the
//! compiler or the loader goes on with.

use crate::front::ParseFailure;
use crate::lang::dialect::{self, JsText};
use crate::parse::ast::Program;
#[cfg(feature = "node")]
use crate::parse::ast::Stmt;
use crate::vm::{file_url, ModuleText, Vm};
use crate::{lang, Outcome};
use std::path::{Path, PathBuf};

/// The grammar and the kind of environment a file's code runs in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Format {
    /// A script: CommonJS under Node's globals.
    Script,
    /// An ES module.
    Module,
}

/// The format of the file at `path` when something other than its text says:
/// its extension, or its package. `module` is what the compiler of its
/// language said of it, if there was one.
pub(crate) fn declared_format(path: &Path, module: Option<bool>) -> Option<Format> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    match ext {
        "mjs" | "mts" => return Some(Format::Module),
        "cjs" | "cts" => return Some(Format::Script),
        _ => {}
    }
    let package = package_format(path);
    // TypeScript with imports in a CommonJS package is what tsc compiles to
    // CommonJS. Here it is the ES module it is written as.
    if package != Some(Format::Module) && (module.is_some() || lang::ts::is_dialect_path(path)) {
        return module.map(|m| if m { Format::Module } else { Format::Script });
    }
    package
}

/// What the nearest package.json above `path` says with its `"type"`.
#[cfg(feature = "node")]
fn package_format(path: &Path) -> Option<Format> {
    let path = crate::vm::strip_verbatim(&std::path::absolute(path).ok()?);
    let (_, package) = crate::vm::node::nearest_package(path.parent()?)?;
    match package.module_type.as_deref() {
        Some("module") => Some(Format::Module),
        Some("commonjs") => Some(Format::Script),
        _ => None,
    }
}

#[cfg(not(feature = "node"))]
fn package_format(_path: &Path) -> Option<Format> {
    None
}

/// Whether `ast`, parsed as a module, imports or exports: a script cannot.
#[cfg(feature = "node")]
pub(crate) fn has_module_syntax(ast: &Program) -> bool {
    ast.body.iter().any(|s| matches!(s, Stmt::Import(_) | Stmt::Export(_)))
}

/// Run the program in the file at `path` as `node path` does: a script, or an
/// ES module linked by the module loader. A TypeScript or `.jsx` file is
/// compiled first, by the core when it is built with TypeScript, else by the
/// host ([`lang::set_dialect_compiler`]).
///
/// For a host that exits as soon as the program has ended, such as the `zipp`
/// command (see [`crate::run_then_exit`]). Scripts use its code cache.
pub fn run_file_as_node(path: &Path) -> Result<Outcome, String> {
    let text = read(path)?;
    let format = if crate::front::pure_script_goal() {
        Some(Format::Script)
    } else {
        declared_format(path, text.module)
    };
    run(path, &absolute(path).to_string_lossy(), folder(path), text, format)
}

/// Run `js`, the JavaScript a compiler made of the file at `path`, as
/// [`run_file_as_node`] runs a file: its last line may be a source map (see
/// `lang/dialect.rs`), and the files it imports are read as theirs are.
pub fn run_compiled_file(path: &Path, js: String) -> Result<Outcome, String> {
    let text = JsText::lowered(js);
    let format = declared_format(path, text.module);
    run(path, &absolute(path).to_string_lossy(), folder(path), text, format)
}

/// The JavaScript of the file at `path`.
fn read(path: &Path) -> Result<JsText, String> {
    let code = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read '{}': {e}", path.display()))?;
    if dialect::wanted(path) {
        dialect::compile(&absolute(path), &code)
    } else {
        Ok(JsText::plain(code))
    }
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The folder the file at `path` is in.
fn folder(path: &Path) -> Option<PathBuf> {
    path.parent().map(|p| if p.as_os_str().is_empty() { ".".into() } else { p.to_path_buf() })
}

/// Run `text`, the program at `path`; without a format it is a script when it
/// parses as one. A script is called `name` in its stacks, and its dynamic
/// imports resolve from `base_dir`; a module has its own path for both.
pub(crate) fn run(
    path: &Path,
    name: &str,
    base_dir: Option<PathBuf>,
    text: JsText,
    format: Option<Format>,
) -> Result<Outcome, String> {
    let format = format.or_else(|| lang::ts::is_module_dialect(path).then_some(Format::Module));
    let mut not_script = None;
    if format != Some(Format::Module) {
        match script(path, name, base_dir, &text)? {
            Ok(outcome) => return Ok(outcome),
            Err(failure) if format == Some(Format::Script) => return Err(located(failure, &text, name)),
            Err(failure) => not_script = Some(failure),
        }
    }
    match lang::ts::parse_module_file(path, &text.code) {
        Ok(ast) => run_module(path, text, ast, None, true),
        Err(module) => Err(match not_script {
            // Neither: a broken script, unless it is written as a module.
            Some(script) if !lang::ts::looks_like_module(&text.code) => {
                located(script, &text, name)
            }
            _ => located(module, &text, &file_url(&absolute(path))),
        }),
    }
}

/// The message of `failure` in `text` with its place in the file `name`.
fn located(failure: ParseFailure, text: &JsText, name: &str) -> String {
    match failure.pos {
        Some(pos) => {
            crate::compile::locate_message(&failure.message, &text.code, pos, Some(name), text.origin().as_ref())
        }
        None => failure.message,
    }
}

/// Run `text` as the script `name`, or give why it does not parse as one.
fn script(
    path: &Path,
    name: &str,
    base_dir: Option<PathBuf>,
    text: &JsText,
) -> Result<Result<Outcome, ParseFailure>, String> {
    #[cfg(not(any(target_arch = "wasm32", feature = "wasm-lite")))]
    if let Some(entry) = crate::code_cache::script(&text.code) {
        return crate::run_cached(path, name, base_dir, text, entry);
    }
    let ast = match lang::ts::parse_script_file_for_run(path, &text.code) {
        Ok(ast) => ast,
        Err(failure) => return Ok(Err(failure)),
    };
    if let Some(failure) = redeclared_binding(&ast) {
        return Ok(Err(failure));
    }
    let (program, lazy) = crate::compile_main_for_run(&ast, &text.code, text.origin())?;
    let outcome = crate::run_program(&program, lazy, base_dir, false, true, Some(name));
    // See `run_then_exit`: the process's exit reclaims all three.
    std::mem::forget(program);
    std::mem::forget(ast);
    Ok(Ok(outcome))
}

/// The error of a script that declares a CommonJS binding (`require`) again
/// with `let`, `const` or `class`, which the function a CommonJS file is does
/// not allow: such a file is an ES module, as Node decides it too.
#[cfg(feature = "node")]
pub(crate) fn redeclared_binding(ast: &Program) -> Option<ParseFailure> {
    if !crate::vm::node::enabled() {
        return None;
    }
    let mut names = Vec::new();
    for stmt in &ast.body {
        match stmt {
            Stmt::VarDecl(d) if d.kind.is_lexical() => {
                d.decls.iter().for_each(|d| crate::parse::stmt::collect_pattern_names(&d.id, &mut names));
            }
            Stmt::ClassDecl(class) => names.extend(class.name.clone()),
            _ => {}
        }
        if let Some(name) = names.drain(..).find(|n| crate::vm::node::CJS_BINDINGS.contains(&&**n)) {
            let message = format!("SyntaxError: Identifier '{name}' has already been declared");
            return Some(ParseFailure { message, pos: None });
        }
    }
    None
}

#[cfg(not(feature = "node"))]
pub(crate) fn redeclared_binding(_ast: &Program) -> Option<ParseFailure> {
    None
}

/// Run the ES module at `path`, already parsed, after the script `harness` in
/// its realm if there is one. Its imports link before it runs, and top-level
/// await (its own or an import's) suspends and finishes through the event
/// loop.
pub(crate) fn run_module(
    path: &Path,
    text: JsText,
    ast: Program,
    harness: Option<&str>,
    leave_heap: bool,
) -> Result<Outcome, String> {
    // The harness runs as a realm SCRIPT, so its vars become realm globals
    // every module can reference; the entry then loads through the module
    // loader, whose modules' declarations stay their own.
    let host_src = harness.unwrap_or_default();
    let host_ast = crate::front::parse_auto(host_src)?;
    let host = crate::compile::compile_main_program(&host_ast, host_src)?;
    let mut vm = Vm::new(&host);
    vm.set_module_base_dir(path.parent().map(Path::to_path_buf));
    let mut result = Ok(crate::value::Value::UNDEFINED);
    if harness.is_some() {
        result = vm.run();
    }
    let mut unhandled = true;
    if result.is_ok() {
        result = vm.run_module_entry(path, ModuleText { text, module: Some(ast) });
        unhandled = !matches!(&result, Err(e) if e.0.contains("top-level await is not supported"));
    }
    if unhandled {
        vm.report_unhandled_errors();
    }
    #[cfg(feature = "census")]
    vm.record_census();
    let outcome = Outcome {
        output: std::mem::take(&mut vm.output),
        errput: std::mem::take(&mut vm.errput),
        error: result.err().map(|thrown| thrown.0),
    };
    // Keep normal destruction for plugin state callbacks and heap diagnostics.
    #[cfg(feature = "plugin-host")]
    let leave_heap = leave_heap && vm.plugin_states.is_empty();
    if leave_heap && crate::env_var_os("ZIPP_GCSTATS").is_none() {
        std::mem::forget(vm);
        std::mem::forget(host);
    }
    Ok(outcome)
}

/// Run the module file at `path`, whatever its name and package say.
pub(crate) fn run_module_file(
    path: &Path,
    harness: Option<&str>,
    leave_heap: bool,
) -> Result<Outcome, String> {
    let text = read(path)?;
    let ast = lang::ts::parse_module_file(path, &text.code)
        .map_err(|f| located(f, &text, &file_url(&absolute(path))))?;
    if harness.is_some() {
        // A test's early error is reported before the harness runs.
        crate::compile::compile_module(&ast, &text.code)?;
    }
    run_module(path, text, ast, harness, leave_heap)
}
