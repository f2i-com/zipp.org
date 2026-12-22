//! The layer itself: see the module above.

use super::packages;
use crate::heap::{HeapObj, ObjMap, PropAttr};
use crate::value::Value;
use crate::vm::native::*;
use crate::vm::{Thrown, Vm};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Mutex;

// The layer's installer and lazy parts, ZLZ1-compressed at build time
// (~115 KB total in `.rdata` vs 386 KB raw) and decompressed on demand.
include!(concat!(env!("OUT_DIR"), "/node_parts.rs"));

fn decompress_part(name: &str) -> Option<String> {
    let (_, zbytes) = COMPRESSED_PARTS.iter().find(|(n, _)| *n == name)?;
    let raw = zipp_plugin_api::lz::decompress(zbytes).ok()?;
    String::from_utf8(raw).ok()
}

/// The paths of the built-ins the parts use, in the template literal.
const PRIMORDIALS: &str = include_str!("primordials.js");

/// The globals bootstrap.js defines, apart from CommonJS's own five.
const NODE_GLOBALS: [&str; 21] = [
    "AbortController", "AbortSignal", "Buffer", "CustomEvent", "DOMException", "Event", "EventTarget",
    "URL", "URLSearchParams", "atob", "btoa", "clearImmediate", "clearInterval", "clearTimeout",
    "global", "process", "queueMicrotask", "setImmediate", "setInterval", "setTimeout",
    "structuredClone",
];

/// What a CommonJS file has as parameters.
pub(crate) const CJS_BINDINGS: [&str; 5] = ["exports", "require", "module", "__filename", "__dirname"];

static ENABLED: AtomicBool = AtomicBool::new(false);
static LIVE: AtomicBool = AtomicBool::new(false);
static ARGV: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// `process.exitCode` at the end of the run, for the command's exit status.
static EXIT_CODE: AtomicI32 = AtomicI32::new(0);

/// Give programs this process runs Node's globals, with `argv` as
/// `process.argv` (the executable, the script, its arguments).
pub(crate) fn set_enabled(on: bool, argv: Vec<String>) {
    ENABLED.store(on, Ordering::Relaxed);
    if let Ok(mut a) = ARGV.lock() {
        *a = argv;
    }
}

/// Write what programs print as they print it, as `node` does, instead of
/// collecting it for the caller (the command's runs: a long-running
/// program's progress and a prompt before reading input must appear when
/// written; an embedder or a test reads the run's output afterwards).
pub(crate) fn set_live_output(on: bool) {
    LIVE.store(on, Ordering::Relaxed);
}

/// Whether programs this process runs get Node's globals.
pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// The exit status the program asked for (`process.exitCode`), 0 if none.
pub(crate) fn exit_code() -> i32 {
    EXIT_CODE.load(Ordering::Relaxed)
}

impl<'p> Vm<'p> {
    /// Define Node's globals, when the process asked for them, before the
    /// program's own declarations. A script also gets CommonJS's `require`,
    /// `module`, `exports`, `__filename` and `__dirname` for itself; a
    /// module does not, as in Node.
    pub(crate) fn install_node_runtime(&mut self, script: bool) -> Result<(), Thrown> {
        if !ENABLED.load(Ordering::Relaxed) || self.node_installed {
            return Ok(());
        }
        EXIT_CODE.store(0, Ordering::Relaxed);
        self.node_installed = true;
        // The bootstrap is JavaScript the JIT may compile: pin the register
        // file before it runs, as each entry pins it before native code can
        // hold a window pointer (`reserve_jit_regs`; the entry's own call is
        // then a no-op).
        #[cfg(jit_native)]
        self.reserve_jit_regs();
        if LIVE.load(Ordering::Relaxed) && self.console_sink.is_none() {
            self.console_sink = Some(Box::new(|stream, line| {
                use std::io::Write;
                // A closed pipe (`zipp app.ts | head`) ends output, not the run.
                let _ = match stream {
                    crate::vm::ConsoleStream::Stdout => writeln!(std::io::stdout().lock(), "{line}"),
                    crate::vm::ConsoleStream::Stderr => writeln!(std::io::stderr().lock(), "{line}"),
                };
            }));
        }
        let bootstrap = decompress_part("bootstrap")
            .ok_or_else(|| Thrown("Error: failed to decompress Node bootstrap".into()))?;
        let install = self.eval_cjs_module(&bootstrap, None)?;
        let host = self.node_host_object()?;
        self.node_host = host;
        let mut args = vec![host, Value::bool(script)];
        if script {
            self.node_outer = CJS_BINDINGS.iter().map(|&name| (name.into(), None)).collect();
            if let Some((vars, lexicals)) = self.node_names_of_main() {
                args.extend([self.alloc_str(vars), self.alloc_str(lexicals)]);
            }
        }
        self.call_value(install, Value::UNDEFINED, &args)?;
        Ok(())
    }

    /// The names of globals that the main script declares for itself, with
    /// `var` or `function` and otherwise, or `None`. They are the script's
    /// alone in Node, where it is a module; here a script's declarations are
    /// the realm's, and the files it loads would get the script's `process`
    /// or `Promise` by those names. They get the global (`node_outer_slots`).
    fn node_names_of_main(&mut self) -> Option<(String, String)> {
        let p = self.program;
        let declared = p.hoisted_globals.iter().chain(&p.decl_globals).map(|s| (s, false));
        let mut names = [String::new(), String::new()];
        let mut seen = rustc_hash::FxHashSet::default();
        for (&slot, lexical) in declared.chain(p.lexical_globals.iter().map(|s| (s, true))) {
            let Some(name) = p.global_names.get(slot as usize) else { continue };
            // No global's name is shorter, and most of a minified program's are.
            if name.len() < 3 {
                continue;
            }
            let own = CJS_BINDINGS.contains(&name.as_str());
            if !own && !NODE_GLOBALS.contains(&name.as_str()) && !self.builtin_globals.contains_key(name)
                || matches!(name.as_str(), "NaN" | "Infinity" | "undefined")
                || !seen.insert(slot)
            {
                continue;
            }
            if !names[lexical as usize].is_empty() {
                names[lexical as usize].push(' ');
            }
            names[lexical as usize].push_str(name);
            if !own {
                self.node_outer.push((name.as_str().into(), None));
            }
        }
        let [vars, lexicals] = names;
        (!seen.is_empty()).then_some((vars, lexicals))
    }

    /// Before a file the program loads is linked, an ES module or not: slots
    /// for the globals among `names`, those it uses, that the main script has
    /// its own of (`node_names_of_main`). `node_outer_slot` then gives them.
    /// The main script's `require` and the rest are not defined in a module.
    pub(crate) fn node_outer_slots(&mut self, names: &[String], module: bool) -> Result<(), Thrown> {
        for i in 0..self.node_outer.len() {
            let (name, slot) = &self.node_outer[i];
            let own = CJS_BINDINGS.contains(&&**name);
            if slot.is_some() || own && !module || !names.iter().any(|n| **n == **name) {
                continue;
            }
            let name = name.to_string();
            let mut value = if own || NODE_GLOBALS.contains(&name.as_str()) {
                let outer = self.get_prop(self.node_host, "outer")?;
                let arg = self.alloc_str(name.clone());
                self.call_value(outer, Value::UNDEFINED, &[arg])?
            } else {
                self.builtin_globals.get(&name).map_or(Value::UNDEFINED, |&b| Value::heap(b))
            };
            if own {
                if !self.truthy(value) {
                    continue;
                }
                value = Value::UNINITIALIZED;
            }
            // Making the value may have loaded a file and come here itself.
            if self.node_outer[i].1.is_none() {
                let slot = self.alloc_global_pool_slot(value, "a loaded file's globals")?;
                self.node_outer[i].1 = Some(slot);
                if own {
                    self.pool_slot_names.insert(slot, crate::vm::PoolSlotName::Realm(name.into()));
                }
            }
        }
        Ok(())
    }

    /// The slot of the global `name` for a file the program loads, when the
    /// main script has a `name` of its own.
    pub(crate) fn node_outer_slot(&self, name: &str) -> Option<u32> {
        self.node_outer.iter().find(|(n, _)| **n == *name).and_then(|(_, slot)| *slot)
    }

    /// A module the loader reached that is not an ES module of a file: a
    /// builtin (`node:fs`), or a CommonJS file, evaluated now. Its namespace
    /// has `default` and `module.exports`, both its `module.exports`, and the
    /// names of its own enumerable properties then (Node finds them by
    /// reading the source; these are a superset). `None` for an ES module.
    pub(crate) fn node_import_special(&mut self, path: &std::path::Path) -> Result<Option<Value>, Thrown> {
        let Some(text) = path.to_str() else {
            return Ok(None);
        };
        let exports = if let Some(name) = text.strip_prefix("node:") {
            let f = self.node_cjs_fn("builtin")?;
            let name = self.alloc_str(name.to_string());
            self.call_value(f, Value::UNDEFINED, &[name])?
        } else {
            if self.known_module(path) || self.node_format(path)? != "commonjs" {
                return Ok(None);
            }
            // By the name `require` has for the file: one module either way.
            let f = self.node_cjs_fn("importCjs")?;
            let name = crate::vm::strip_verbatim(path);
            let name = self.alloc_str(name.to_string_lossy().into_owned());
            let exports = self.call_value(f, Value::UNDEFINED, &[name])?;
            // It turned out to be an ES module (`NODE_HOST_COMPILE_CJS`).
            if let Some(&ns) = self.module_cache.get(path) {
                return Ok(Some(ns));
            }
            exports
        };
        let keys_fn = self.node_cjs_fn("exportNames")?;
        let keys = self.call_value(keys_fn, Value::UNDEFINED, &[exports])?;
        let n = self.get_prop(keys, "length")?;
        let n = self.to_number_coerce(n)? as usize;
        let mut names: Vec<String> = vec!["default".into(), "module.exports".into()];
        for i in 0..n {
            let k = self.get_prop(keys, &i.to_string())?;
            let k = self.to_js_string(k)?;
            if k != "default" && k != "module.exports" {
                names.push(k);
            }
        }
        let mut entries = Vec::with_capacity(names.len());
        for n in names {
            let v = match n.as_str() {
                "default" | "module.exports" => exports,
                key => self.get_prop(exports, key)?,
            };
            let slot = self.alloc_module_shared_slot()?;
            self.globals[slot as usize] = v;
            self.bump_global_gen(slot);
            entries.push((n, slot));
        }
        let ns = self.alloc_empty_namespace();
        self.populate_module_namespace(ns, &entries);
        let ns = Value::heap(ns);
        self.module_cache.insert(path.to_path_buf(), ns);
        Ok(Some(ns))
    }

    /// The format of the file at `path`, as Node decides it: what
    /// [`crate::entry::declared_format`] says, else (its syntax detection)
    /// whether the text is an ES module's. That text is kept for the load
    /// that follows.
    fn node_format(&mut self, path: &std::path::Path) -> Result<&'static str, Thrown> {
        use crate::entry::{self, Format};
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) {
            return Ok("json");
        }
        let name = |format| match format {
            Format::Module => "module",
            Format::Script => "commonjs",
        };
        if crate::lang::ts::is_dialect_path(path) {
            // The core's own TypeScript runs as modules.
            if !crate::lang::dialect::wanted(path) {
                return Ok("module");
            }
            let read = self.module_text(path)?;
            let format = entry::declared_format(path, read.text.module);
            self.keep_module_text(path, read);
            return Ok(format.map_or("module", name));
        }
        if let Some(format) = entry::declared_format(path, None) {
            return Ok(name(format));
        }
        let Ok(mut read) = self.module_text(path) else {
            // The load reports what is wrong with the file.
            return Ok("commonjs");
        };
        let code = &read.text.code;
        let mut format = Format::Script;
        if crate::lang::ts::looks_like_module(code) {
            // The words may be in a comment or a string.
            match crate::front::parse_module(code) {
                Ok(ast) if entry::has_module_syntax(&ast) || crate::front::parse_script(code).is_err() => {
                    format = Format::Module;
                    read.module = Some(ast);
                }
                Err(_) if crate::front::parse_script(code).is_err() => format = Format::Module,
                _ => {}
            }
        }
        self.keep_module_text(path, read);
        Ok(name(format))
    }

    /// The text of the CommonJS file at `path`; bytes that are not UTF-8 are
    /// replaced, as Node reads them.
    fn cjs_text(&mut self, path: &std::path::Path) -> Result<crate::vm::ModuleText, Thrown> {
        if crate::lang::dialect::wanted(path) || self.module_texts.contains_key(&crate::vm::strip_verbatim(path)) {
            return self.module_text(path);
        }
        let bytes = std::fs::read(path).map_err(|e| io_error(&e, "open", &path.to_string_lossy()))?;
        let code = String::from_utf8(bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
        Ok(crate::vm::ModuleText { text: crate::lang::dialect::JsText::plain(code), module: None })
    }

    /// A function of the CommonJS loader part (`cjs.js`), loaded once.
    fn node_cjs_fn(&mut self, name: &str) -> Result<Value, Thrown> {
        if !self.node_cjs.is_heap() {
            let src = decompress_part("cjs").unwrap_or_default();
            let make = self.eval_cjs_module(&src, None)?;
            let host = self.node_host;
            self.node_cjs = self.call_value(make, Value::UNDEFINED, &[host])?;
        }
        let cjs = self.node_cjs;
        if name == "self" {
            return Ok(cjs);
        }
        self.get_prop(cjs, name)
    }

    /// Bytes as a `Uint8Array` (the JavaScript side makes it a `Buffer`).
    fn node_bytes(&mut self, bytes: Vec<u8>) -> Result<Value, Thrown> {
        let buf = self.heap.alloc(HeapObj::ArrayBuffer {
            data: bytes.into(),
            detached: false,
        });
        if self.arraybuffer_proto != 0 {
            self.proto_of
                .insert(buf, Value::heap(self.arraybuffer_proto));
        }
        self.build_typed_array(1, &[Value::heap(buf)])
    }

    /// The file system operations `fs` is built on: `op` on `path`, `a` and
    /// `b` its operands.
    fn node_fs(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        let arg = |i: usize| args.get(i).copied().unwrap_or(Value::UNDEFINED);
        let op = self.to_js_string(arg(0))?;
        let path = self.to_js_string(arg(1))?;
        let p = std::path::Path::new(&path);
        Ok(match op.as_str() {
            "stat" | "lstat" => {
                let meta = if op == "lstat" {
                    std::fs::symlink_metadata(p)
                } else {
                    std::fs::metadata(p)
                };
                match meta {
                    Ok(m) => {
                        let mut map = ObjMap::new();
                        let kind = if m.is_dir() {
                            "dir"
                        } else if m.file_type().is_symlink() {
                            "link"
                        } else {
                            "file"
                        };
                        let kind = self.alloc_str(kind.to_string());
                        map.define("kind", kind, PropAttr::data());
                        map.define("size", Value::num(m.len() as f64), PropAttr::data());
                        let ms = |t: std::io::Result<std::time::SystemTime>| {
                            t.ok()
                                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
                        };
                        map.define("mtimeMs", Value::num(ms(m.modified())), PropAttr::data());
                        map.define("atimeMs", Value::num(ms(m.accessed())), PropAttr::data());
                        map.define("birthtimeMs", Value::num(ms(m.created())), PropAttr::data());
                        map.define(
                            "readonly",
                            Value::bool(m.permissions().readonly()),
                            PropAttr::data(),
                        );
                        self.alloc_object_current_realm(map)
                    }
                    Err(e) if self.truthy(arg(2)) => {
                        // `throwIfNoEntry: false`.
                        let _ = e;
                        Value::UNDEFINED
                    }
                    Err(e) => return Err(io_error(&e, &op, &path)),
                }
            }
            "readdir" => {
                let mut names: Vec<String> = std::fs::read_dir(p)
                    .map_err(|e| io_error(&e, "scandir", &path))?
                    .filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                crate::cold_sort::sort(&mut names);
                let items: Vec<Value> = names.into_iter().map(|n| self.alloc_str(n)).collect();
                self.alloc_array_current_realm(items)
            }
            "write" | "append" => {
                use std::io::Write;
                let data: Vec<u8> = match self.buffer_source_bytes(arg(2)) {
                    Ok(bytes) => bytes,
                    Err(_) => self.to_js_string(arg(2))?.into_bytes(),
                };
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .append(op == "append")
                    .truncate(op == "write")
                    .open(p)
                    .map_err(|e| io_error(&e, "open", &path))?;
                f.write_all(&data)
                    .map_err(|e| io_error(&e, "write", &path))?;
                Value::UNDEFINED
            }
            "mkdir" => {
                let r = if self.truthy(arg(2)) {
                    std::fs::create_dir_all(p)
                } else {
                    std::fs::create_dir(p)
                };
                r.map_err(|e| io_error(&e, "mkdir", &path))?;
                Value::UNDEFINED
            }
            "rm" => {
                let recursive = self.truthy(arg(2));
                let r = match std::fs::symlink_metadata(p) {
                    Ok(m) if m.is_dir() && recursive => std::fs::remove_dir_all(p),
                    Ok(m) if m.is_dir() => std::fs::remove_dir(p),
                    Ok(_) => std::fs::remove_file(p),
                    Err(e) if self.truthy(arg(3)) => {
                        // `force`: a missing path is no error.
                        let _ = e;
                        Ok(())
                    }
                    Err(e) => Err(e),
                };
                r.map_err(|e| io_error(&e, "rm", &path))?;
                Value::UNDEFINED
            }
            "rename" => {
                let to = self.to_js_string(arg(2))?;
                std::fs::rename(p, &to).map_err(|e| io_error(&e, "rename", &path))?;
                Value::UNDEFINED
            }
            "copy" => {
                let to = self.to_js_string(arg(2))?;
                std::fs::copy(p, &to).map_err(|e| io_error(&e, "copyfile", &path))?;
                Value::UNDEFINED
            }
            "realpath" => {
                let real = std::fs::canonicalize(p).map_err(|e| io_error(&e, "realpath", &path))?;
                self.alloc_str(crate::vm::strip_verbatim(&real).to_string_lossy().into_owned())
            }
            _ => return Err(Thrown(format!("Error: unsupported file operation {op}"))),
        })
    }

    /// The host functions the bootstrap is handed.
    fn node_host_object(&mut self) -> Result<Value, Thrown> {
        let mut m = ObjMap::new();
        let attr = PropAttr::data();
        for (name, id) in [
            ("write", NODE_HOST_WRITE),
            ("env", NODE_HOST_ENV),
            ("argv", NODE_HOST_ARGV),
            ("cwd", NODE_HOST_CWD),
            ("exit", NODE_HOST_EXIT),
            ("hrtime", NODE_HOST_HRTIME),
            ("isatty", NODE_HOST_ISATTY),
            ("onExit", NODE_HOST_ON_EXIT),
            ("onTicks", NODE_HOST_ON_TICKS),
            ("requestTicks", NODE_HOST_REQUEST_TICKS),
            ("load", NODE_HOST_LOAD),
            ("readFile", NODE_HOST_READ_FILE),
            ("resolve", NODE_HOST_RESOLVE),
            ("compileCjs", NODE_HOST_COMPILE_CJS),
            ("importEsm", NODE_HOST_IMPORT_ESM),
            ("format", NODE_HOST_FORMAT),
            ("fs", NODE_HOST_FS),
            ("cjs", NODE_HOST_CJS),
            ("inspect", NODE_HOST_INSPECT),
            ("readStdin", NODE_HOST_READ_STDIN),
            ("timer", NODE_HOST_TIMER),
            ("cloneFast", NODE_HOST_CLONE_FAST),
            ("cloneOp", NODE_HOST_CLONE_OP),
            ("bytes", NODE_HOST_BYTES),
            ("text", NODE_HOST_TEXT),
            ("atob", NODE_HOST_ATOB),
            ("btoa", NODE_HOST_BTOA),
        ] {
            let f = Value::heap(self.heap.alloc(HeapObj::Native(id)));
            m.define(name, f, attr);
        }
        let platform = self.alloc_str(
            match std::env::consts::OS {
                "windows" => "win32",
                "macos" => "darwin",
                other => other,
            }
            .to_string(),
        );
        m.define("platform", platform, attr);
        let arch = self.alloc_str(
            match std::env::consts::ARCH {
                "x86_64" => "x64",
                "aarch64" => "arm64",
                "x86" => "ia32",
                other => other,
            }
            .to_string(),
        );
        m.define("arch", arch, attr);
        m.define("pid", Value::num(std::process::id() as f64), attr);
        let exe = std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "zipp".into());
        let exe = self.alloc_str(exe);
        m.define("execPath", exe, attr);
        let version = self.alloc_str(env!("CARGO_PKG_VERSION").to_string());
        m.define("zippVersion", version, attr);
        let primordials = self.node_primordials()?;
        m.define("primordials", primordials, attr);
        Ok(self.alloc_object_current_realm(m))
    }

    /// The object of the built-ins that primordials.js lists, as the program
    /// has not touched them yet.
    fn node_primordials(&mut self) -> Result<Value, Thrown> {
        let mut m = ObjMap::new();
        let mut name = String::new();
        for path in PRIMORDIALS.split('`').nth(1).unwrap_or_default().split_ascii_whitespace() {
            let mut keys = path.split('.');
            let root = keys.next().unwrap_or_default();
            let mut value = match self.builtin_globals.get(root) {
                Some(&b) => Value::heap(b),
                None => self.get_prop(Value::heap(self.global_this), root)?,
            };
            name.clear();
            name.push_str(root);
            for key in keys {
                value = self.get_prop(value, key)?;
                name.push(key.as_bytes()[0].to_ascii_uppercase() as char);
                name.push_str(&key[1..]);
            }
            m.define(&name, value, PropAttr::data());
        }
        Ok(self.alloc_object_current_realm(m))
    }

    /// The host functions' bodies.
    pub(crate) fn node_host_native(&mut self, id: u16, args: &[Value]) -> Result<Value, Thrown> {
        let arg = |i: usize| args.get(i).copied().unwrap_or(Value::UNDEFINED);
        Ok(match id {
            NODE_HOST_WRITE => {
                // `process.stdout.write(text)`: whole lines go out as console
                // lines; a partial one waits for the rest of its line (or the
                // next `console.log`, which it begins).
                let to_stderr = self.to_number_coerce(arg(0))? == 2.0;
                let text = self.to_js_string(arg(1))?;
                self.node_write(&text, to_stderr);
                Value::bool(true)
            }
            NODE_HOST_ENV => {
                let mut m = ObjMap::new();
                for (k, v) in std::env::vars_os() {
                    let (Some(k), Some(v)) = (k.to_str(), v.to_str()) else {
                        continue;
                    };
                    let v = self.alloc_str(v.to_string());
                    m.define(k, v, PropAttr::data());
                }
                self.alloc_object_current_realm(m)
            }
            NODE_HOST_ARGV => {
                let argv = ARGV.lock().map(|a| a.clone()).unwrap_or_default();
                let items: Vec<Value> = argv.into_iter().map(|s| self.alloc_str(s)).collect();
                self.alloc_array_current_realm(items)
            }
            NODE_HOST_CWD => {
                let cwd = std::env::current_dir()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.alloc_str(cwd)
            }
            NODE_HOST_EXIT => {
                let code = self.to_number_coerce(arg(0))?;
                let code = if code.is_finite() { code as i32 } else { 0 };
                self.node_exit(code)
            }
            NODE_HOST_HRTIME => {
                // `[seconds, nanoseconds]` since a fixed point of this process.
                // A difference, which the wasm `Instant` has as well (it has no
                // `duration_since`); both saturate at zero.
                let d = crate::vm::clock::Instant::now() - node_epoch();
                let items = vec![
                    Value::num(d.as_secs() as f64),
                    Value::num(d.subsec_nanos() as f64),
                ];
                self.alloc_array_current_realm(items)
            }
            NODE_HOST_ISATTY => {
                use std::io::IsTerminal;
                let fd = self.to_number_coerce(arg(0))?;
                Value::bool(match fd as i64 {
                    0 => std::io::stdin().is_terminal(),
                    1 => std::io::stdout().is_terminal(),
                    2 => std::io::stderr().is_terminal(),
                    _ => false,
                })
            }
            NODE_HOST_ON_EXIT => {
                // The function the run's end calls (`process`'s `exit` event
                // and `exitCode`).
                self.node_exit_hook = arg(0);
                Value::UNDEFINED
            }
            NODE_HOST_ON_TICKS => {
                self.node_tick_hook = arg(0);
                Value::UNDEFINED
            }
            NODE_HOST_REQUEST_TICKS => {
                self.node_tick_pending = true;
                Value::UNDEFINED
            }
            NODE_HOST_TIMER => {
                // `timer(callback, op)` on the native timeout armed with
                // `callback`: 0 cancels it (`clearTimeout`), 1 refs it, 2
                // unrefs it (an unref'd timeout runs if the loop is still
                // going, but does not keep it going).
                let cb = arg(0);
                match self.to_number(arg(1))? as i32 {
                    0 => {
                        self.timer_queue.retain(|&(_, c)| c.bits() != cb.bits());
                        self.timer_unref.remove(&cb.bits());
                    }
                    1 => {
                        self.timer_unref.remove(&cb.bits());
                    }
                    _ => {
                        if self.timer_queue.iter().any(|&(_, c)| c.bits() == cb.bits()) {
                            self.timer_unref.insert(cb.bits());
                        }
                    }
                }
                Value::UNDEFINED
            }
            NODE_HOST_LOAD => {
                // A part of the layer, decompressed and compiled now.
                let name = self.to_js_string(arg(0))?;
                let Some(src) = decompress_part(&name) else {
                    return Err(Thrown(format!(
                        "Error: no such part of Node's globals: {name}"
                    )));
                };
                self.eval_cjs_module(&src, None)?
            }
            NODE_HOST_CJS => {
                // The CommonJS loader: one for the main script's `require`
                // and the module loader's imports of CommonJS files.
                self.node_cjs_fn("self")?
            }
            NODE_HOST_READ_STDIN => {
                // `readStdin(max)`: up to `max` bytes as they arrive (a
                // terminal hands over a line at a time), or all of it when
                // `max` is negative; null at the end of input.
                use std::io::Read;
                let max = self.to_number_coerce(arg(0))?;
                let mut stdin = std::io::stdin().lock();
                let mut bytes = Vec::new();
                if max < 0.0 {
                    stdin
                        .read_to_end(&mut bytes)
                        .map_err(|e| io_error(&e, "read", "<stdin>"))?;
                    let text = String::from_utf8(bytes)
                        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                    return Ok(self.alloc_str(text));
                }
                bytes.resize((max as usize).clamp(1, 1 << 20), 0);
                let n = stdin
                    .read(&mut bytes)
                    .map_err(|e| io_error(&e, "read", "<stdin>"))?;
                if n == 0 {
                    return Ok(Value::NULL);
                }
                bytes.truncate(n);
                // The bytes as read (a stream decodes them, keeping a
                // character split between two reads whole).
                if self.truthy(arg(1)) {
                    return self.node_bytes(bytes);
                }
                let text = String::from_utf8(bytes)
                    .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                self.alloc_str(text)
            }
            NODE_HOST_READ_FILE => {
                let path = self.to_js_string(arg(0))?;
                if self.truthy(arg(1)) {
                    let bytes = std::fs::read(&path).map_err(|e| io_error(&e, "open", &path))?;
                    let text = String::from_utf8(bytes)
                        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                    self.alloc_str(text)
                } else {
                    let bytes = std::fs::read(&path).map_err(|e| io_error(&e, "open", &path))?;
                    self.node_bytes(bytes)?
                }
            }
            NODE_HOST_RESOLVE => {
                // `require(spec)` from folder `dir`: the file, or null.
                let spec = self.to_js_string(arg(0))?;
                let dir = self.to_js_string(arg(1))?;
                let dir = std::path::Path::new(&dir);
                let found = if packages::is_bare(&spec) {
                    packages::resolve_package(&spec, dir, true)
                } else {
                    let p = dir.join(&spec);
                    packages::probe(&p).or_else(|| {
                        crate::lang::ts::resolve_candidates(&p)
                            .into_iter()
                            .find(|c| c.is_file())
                    })
                };
                match found.map(|p| self.canonicalize_cached_node_file(p)) {
                    Some(p) => {
                        let p = crate::vm::strip_verbatim(&p);
                        self.alloc_str(p.to_string_lossy().into_owned())
                    }
                    None => Value::NULL,
                }
            }
            NODE_HOST_COMPILE_CJS => {
                // A CommonJS file's text, inside Node's wrapper function. Null
                // when the file is an ES module after all: no package.json
                // says it is CommonJS, and it is a module's grammar alone
                // that reads it (Node's syntax detection).
                let file = self.to_js_string(arg(1))?;
                let path = std::path::Path::new(&file);
                let mut read = if arg(0).is_null() {
                    self.cjs_text(path)?
                } else {
                    let code = self.to_js_string(arg(0))?;
                    crate::vm::ModuleText { text: crate::lang::dialect::JsText::plain(code), module: None }
                };
                const OPEN: &str = "(function (exports, require, module, __filename, __dirname) {";
                let code = &read.text.code;
                let code = code.strip_prefix('\u{feff}').unwrap_or(code);
                let mut wrapped = String::with_capacity(OPEN.len() + code.len() + 3);
                wrapped.push_str(OPEN);
                match code.strip_prefix("#!") {
                    Some(rest) => wrapped.extend(["//", rest]),
                    None => wrapped.push_str(code),
                }
                let origin = crate::compile::SourceOrigin::wrapped(OPEN.len()..wrapped.len(), read.text.map.clone());
                wrapped.push_str("\n})");
                match self.eval_cjs_module(&wrapped, Some(origin)) {
                    Ok(f) => f,
                    Err(Thrown(msg)) if msg.starts_with("SyntaxError") => {
                        if crate::entry::declared_format(path, read.text.module).is_none() {
                            if let Ok(ast) = crate::front::parse_module(&read.text.code) {
                                read.module = Some(ast);
                                self.keep_module_text(path, read);
                                return Ok(Value::NULL);
                            }
                        }
                        // A syntax error names the file it is in.
                        return Err(Thrown(format!("{msg} (in {file})")));
                    }
                    Err(t) => return Err(t),
                }
            }
            NODE_HOST_IMPORT_ESM => {
                // `require(esm)`: the module's namespace.
                let path = self.to_js_string(arg(0))?;
                self.import_module(std::path::Path::new(&path), None)?
            }
            NODE_HOST_FORMAT => {
                let path = self.to_js_string(arg(0))?;
                let format = self.node_format(std::path::Path::new(&path))?;
                self.alloc_str(format.to_string())
            }
            NODE_HOST_FS => self.node_fs(args)?,
            NODE_HOST_INSPECT => {
                // `util.inspect`: `console.log`'s rendering of one value.
                let v = arg(0);
                let line = self.inspect_line(1, |_| v);
                self.alloc_str(line)
            }
            NODE_HOST_BYTES => self.node_encode(arg(0), arg(1))?,
            NODE_HOST_TEXT => self.node_decode(arg(0), arg(1), arg(2), arg(3))?,
            NODE_HOST_ATOB => self.node_atob(arg(0))?,
            NODE_HOST_BTOA => self.node_btoa(arg(0))?,
            NODE_HOST_CLONE_FAST => {
                // Fast native Rust path for `structuredClone(value)` over plain
                // objects, dense arrays, dates, and primitives (including cycles).
                // Returns `fallback` (`arg(1)`) on any exotic/accessor/symbol/error
                // value so `clone.js` handles spec-exact fallbacks and DataCloneError.
                self.node_structured_clone_fast(arg(0), arg(1))
            }
            NODE_HOST_CLONE_OP => {
                let op = self.to_js_string(arg(0))?;
                self.node_clone_op(&op, arg(1))
            }
            _ => Value::UNDEFINED,
        })
    }

    /// What `clone.js` cannot ask in JavaScript of an object `v`, whose tag and
    /// prototype a program can change:
    ///
    /// - `kind`: what it is, by its internal slots; "" for what has no clone;
    /// - `unbox`: the primitive a wrapper object holds;
    /// - `extent`: whether a view's length is "fixed", "tracking" its buffer's,
    ///   or "out" of the buffer's bounds;
    /// - `transferable`: whether an ArrayBuffer can be detached;
    /// - `share`: a new SharedArrayBuffer over the same memory.
    fn node_clone_op(&mut self, op: &str, v: Value) -> Value {
        if !v.is_heap() {
            return Value::UNDEFINED;
        }
        let idx = v.heap_index();
        let answer: &str = match op {
            "kind" => match self.heap.get(idx) {
                HeapObj::Object(_) if self.error_stacks.contains_key(&idx) => "Error",
                HeapObj::Object(_) if self.module_namespaces.contains_key(&idx) => "",
                HeapObj::Object(_) => "Object",
                HeapObj::Array(_) if self.arguments_objs.contains_key(&idx) => "Arguments",
                HeapObj::Array(_) => "Array",
                HeapObj::Boxed { .. } => "Boxed",
                HeapObj::Date(_) => "Date",
                HeapObj::RegExp(_) => "RegExp",
                HeapObj::Map { .. } => "Map",
                HeapObj::Set(_) => "Set",
                HeapObj::ArrayBuffer { .. } if self.shared_buffers.contains(&idx) => "SharedArrayBuffer",
                HeapObj::ArrayBuffer { .. } => "ArrayBuffer",
                HeapObj::DataView { .. } => "DataView",
                HeapObj::TypedArray { kind, .. } => crate::vm::native::TA_KINDS[*kind as usize].0,
                HeapObj::Proxy { .. } => "Proxy",
                _ => "",
            },
            "unbox" => {
                return match self.heap.get(idx) {
                    HeapObj::Boxed { value, .. } => *value,
                    _ => Value::UNDEFINED,
                }
            }
            "extent" => {
                let (len, tracking) = match self.heap.get(idx) {
                    HeapObj::DataView { buffer, byte_offset, byte_length, .. } => {
                        let bytes = match self.heap.get(*buffer) {
                            HeapObj::ArrayBuffer { data, detached: false } => Some(data.len()),
                            _ => None,
                        };
                        let len = bytes.and_then(|n| {
                            self.dv_effective_len_at(idx, *byte_offset, *byte_length, n)
                        });
                        (len, self.dv_tracking.contains(&idx))
                    }
                    _ => (self.ta_effective_len(idx), self.ta_tracking.contains(&idx)),
                };
                match len {
                    None => "out",
                    Some(_) if tracking => "tracking",
                    Some(_) => "fixed",
                }
            }
            "transferable" => {
                return Value::bool(match self.heap.get(idx) {
                    #[cfg(feature = "webassembly")]
                    HeapObj::ArrayBuffer { data: crate::heap::AbData::External(_), .. } => false,
                    HeapObj::ArrayBuffer { detached, .. } => {
                        !detached && !self.immutable_buffers.contains(&idx)
                    }
                    _ => false,
                })
            }
            "share" => {
                #[cfg(not(feature = "wasm-single-agent"))]
                if let HeapObj::ArrayBuffer { data: crate::heap::AbData::Shared(mem), .. } = self.heap.get(idx) {
                    let mem = std::sync::Arc::clone(mem);
                    return Value::heap(self.adopt_shared_buffer(mem));
                }
                return v;
            }
            _ => "",
        };
        self.alloc_str(answer.to_string())
    }

    /// Native Rust fast path for `structuredClone(value)` (no `options` / transfer
    /// list). Clones plain objects (preserving `StaticKeyPlan` & shape via
    /// `ready_take`/`ValSlab`), dense arrays, Maps, Sets, dates, strings,
    /// bigints, and primitives with cycle preservation; returns `fallback` on
    /// anything else.
    fn node_structured_clone_fast(&mut self, val: Value, fallback: Value) -> Value {
        if !val.is_heap() {
            return val;
        }
        if self.obj_proto == 0
            || self.arr_proto == 0
            || self.obj_proto_setup_ver == u32::MAX
            || self.heap.version_of(self.obj_proto) != self.obj_proto_setup_ver
            || !self.realm_global_objs.is_empty()
            || !self.obj_realm.is_empty()
            || self.heap.is_pretenuring()
            || self.heap.payload_accounting_enabled()
        {
            return fallback;
        }
        // Ensure `Array.prototype` has no custom `@@toStringTag` override.
        if let HeapObj::Object(m) = self.heap.get(self.arr_proto) {
            if m.pos("@@toStringTag").is_some() {
                return fallback;
            }
        }
        let _gc = self.gc_lock_guard();
        let mut seen: rustc_hash::FxHashMap<u32, Value> = rustc_hash::FxHashMap::default();
        self.node_clone_fast_rec(val, &mut seen, 0)
            .unwrap_or(fallback)
    }

    fn node_clone_fast_rec(
        &mut self,
        v: Value,
        seen: &mut rustc_hash::FxHashMap<u32, Value>,
        depth: u32,
    ) -> Option<Value> {
        if !v.is_heap() {
            return Some(v);
        }
        if depth > 256 {
            return None;
        }
        let idx = v.heap_index();
        match self.heap.get(idx) {
            HeapObj::Str(_) | HeapObj::Cons { .. } | HeapObj::BigInt(_) => return Some(v),
            _ => {}
        }
        if let Some(&prev) = seen.get(&idx) {
            return Some(prev);
        }
        if idx == self.obj_proto || idx == self.global_this || idx == self.arr_proto {
            return None;
        }
        if self.proto_of.raw_bits(idx) != 0 {
            return None;
        }
        match self.heap.get(idx) {
            HeapObj::Date(ms) => {
                if !self.arr_props.is_empty() && self.arr_props.has(idx) {
                    return None;
                }
                let ms = *ms;
                let dst = Value::heap(self.heap.alloc(HeapObj::Date(ms)));
                seen.insert(idx, dst);
                Some(dst)
            }
            // No two entries of the clone have the same key, so they are laid
            // down as they are cloned; a lookup makes the index when it needs
            // one. (No user code runs, so none sees the clone before that.)
            HeapObj::Map { .. } | HeapObj::Set(_) => {
                let is_map = matches!(self.heap.get(idx), HeapObj::Map { .. });
                let empty = if is_map {
                    HeapObj::Map { keys: Vec::new(), vals: Vec::new() }
                } else {
                    HeapObj::Set(Vec::new())
                };
                let dst_idx = self.heap.alloc(empty);
                seen.insert(idx, Value::heap(dst_idx));
                let (mut keys, mut vals) = (Vec::new(), Vec::new());
                let mut cursor = 0;
                while let Some((k, v)) = self.coll_next(idx, &mut cursor) {
                    keys.push(self.node_clone_fast_rec(k, seen, depth + 1)?);
                    if is_map {
                        vals.push(self.node_clone_fast_rec(v, seen, depth + 1)?);
                    }
                }
                self.heap.clear_leaf(dst_idx);
                match self.heap.get_mut(dst_idx) {
                    HeapObj::Map { keys: k, vals: v } => (*k, *v) = (keys, vals),
                    HeapObj::Set(items) => *items = keys,
                    _ => {}
                }
                Some(Value::heap(dst_idx))
            }
            HeapObj::Array(items) => {
                if (!self.arr_props.is_empty() && self.arr_props.has(idx))
                    || (!self.arguments_objs.is_empty() && self.arguments_objs.contains_key(&idx))
                {
                    return None;
                }
                let len = items.len();
                if items.iter().any(|x| x.is_hole()) {
                    return None;
                }
                let dst_val = if len == 0 {
                    self.alloc_array_current_realm(Vec::new())
                } else {
                    let mut out_vec = self.heap.take_arr_buf(len);
                    out_vec.resize(len, Value::UNDEFINED);
                    self.alloc_array_current_realm(out_vec)
                };
                let dst_idx = dst_val.heap_index();
                seen.insert(idx, dst_val);
                for k in 0..len {
                    let elem = match self.heap.get(idx) {
                        HeapObj::Array(a) => a[k],
                        _ => unreachable!(),
                    };
                    let cloned = if !elem.is_heap() {
                        elem
                    } else {
                        self.node_clone_fast_rec(elem, seen, depth + 1)?
                    };
                    if let HeapObj::Array(dst_a) = self.heap.get_mut(dst_idx) {
                        dst_a[k] = cloned;
                    }
                }
                Some(dst_val)
            }
            HeapObj::Object(_) => {
                if let Some((dst_idx, n)) = self.heap.clone_plain_shaped_object(idx) {
                    let dst_val = Value::heap(dst_idx);
                    seen.insert(idx, dst_val);
                    for k in 0..n {
                        let elem = match self.heap.get(dst_idx) {
                            HeapObj::Object(m) => m.val_at(k),
                            _ => unreachable!(),
                        };
                        if elem.is_heap()
                            && !matches!(
                                self.heap.get(elem.heap_index()),
                                HeapObj::Str(_) | HeapObj::Cons { .. } | HeapObj::BigInt(_)
                            )
                        {
                            let cloned = self.node_clone_fast_rec(elem, seen, depth + 1)?;
                            if let HeapObj::Object(m) = self.heap.get_mut(dst_idx) {
                                m.set_val_at(k, cloned);
                            }
                        }
                    }
                    return Some(dst_val);
                }
                // General plain object fallback (`DICT` / `PropKeys::Vec` / mixed
                // attrs / element keys) without accessors or hidden/symbol keys.
                let pairs: Vec<(String, Value)> = {
                    let HeapObj::Object(src) = self.heap.get(idx) else {
                        return None;
                    };
                    if src.class.is_some()
                        || src.is_ctor
                        || src.is_raw_json
                        || src.class_proto
                    {
                        return None;
                    }
                    for i in 0..src.slot_len() {
                        if src.is_hole(i) {
                            continue;
                        }
                        if crate::vm::helpers_numeric::is_hidden_key(src.key_at(i))
                            || src.attr_at(i).accessor
                        {
                            return None;
                        }
                    }
                    let order = crate::vm::helpers_numeric::spec_key_order_map(src);
                    let mut out = Vec::with_capacity(order.len());
                    for i in order {
                        if !src.is_hole(i) && src.attr_at(i).enumerable {
                            out.push((src.key_at(i).to_owned(), src.val_at(i)));
                        }
                    }
                    out
                };
                let dst_idx = self.heap.alloc(HeapObj::Object(Box::new(ObjMap::new())));
                let dst_val = Value::heap(dst_idx);
                seen.insert(idx, dst_val);
                for (k, v) in pairs {
                    let cloned = if !v.is_heap() {
                        v
                    } else {
                        self.node_clone_fast_rec(v, seen, depth + 1)?
                    };
                    if let HeapObj::Object(m) = self.heap.get_mut(dst_idx) {
                        m.define(&k, cloned, PropAttr::data());
                    }
                }
                self.heap.refresh_mirror(dst_idx);
                Some(dst_val)
            }
            _ => None,
        }
    }

    /// Run `process.nextTick`'s queue. A throw ends the program as an
    /// uncaught one does, after the job it ran in.
    pub(crate) fn node_run_ticks(&mut self) {
        self.node_tick_pending = false;
        let hook = self.node_tick_hook;
        if !self.is_callable(hook) {
            return;
        }
        if let Err(Thrown(msg)) = self.call_value(hook, Value::UNDEFINED, &[]) {
            let v = match self.pending_throw.take() {
                Some(v) => v,
                None => self.error_from_thrown(&msg),
            };
            if self.uncaught_timer_throw.is_none() {
                self.uncaught_timer_throw = Some(v);
            }
        }
    }

    /// Text written to a stream: complete lines become console lines, a
    /// trailing partial one is kept for what follows.
    fn node_write(&mut self, text: &str, to_stderr: bool) {
        // Written as it is, partial line and all: a prompt is on screen
        // before the read that waits for its answer.
        if LIVE.load(Ordering::Relaxed) && self.console_sink.is_some() {
            use std::io::Write;
            let _ = if to_stderr {
                let mut e = std::io::stderr().lock();
                e.write_all(text.as_bytes()).and_then(|_| e.flush())
            } else {
                let mut o = std::io::stdout().lock();
                o.write_all(text.as_bytes()).and_then(|_| o.flush())
            };
            return;
        }
        let i = to_stderr as usize;
        let mut buf = std::mem::take(&mut self.node_partial[i]);
        buf.push_str(text);
        let mut rest = buf.as_str();
        while let Some(n) = rest.find('\n') {
            let line = rest[..n]
                .strip_suffix('\r')
                .unwrap_or(&rest[..n])
                .to_string();
            self.push_console_line_raw(line, to_stderr);
            rest = &rest[n + 1..];
        }
        self.node_partial[i] = rest.to_string();
    }

    /// The partial lines `process.stdout.write` left, as lines of their own
    /// once nothing follows them.
    pub(crate) fn node_flush_partial(&mut self) {
        for i in 0..2 {
            let rest = std::mem::take(&mut self.node_partial[i]);
            if !rest.is_empty() {
                self.push_console_line_raw(rest, i == 1);
            }
        }
    }

    /// The end of the run: the program's `exit` listeners, and the status it
    /// asked for.
    pub(crate) fn node_run_ended(&mut self) {
        if !self.node_installed {
            return;
        }
        let hook = std::mem::replace(&mut self.node_exit_hook, Value::UNDEFINED);
        if self.is_callable(hook) {
            if let Ok(code) = self.call_value(hook, Value::UNDEFINED, &[]) {
                if let Ok(c) = self.to_number_coerce(code) {
                    if c.is_finite() {
                        EXIT_CODE.store(c as i32, Ordering::Relaxed);
                    }
                }
            }
        }
        self.node_flush_partial();
    }

    /// `process.exit(code)`: the output so far is written as the command
    /// would write it at the end, and the process ends.
    fn node_exit(&mut self, code: i32) -> ! {
        use std::io::Write;
        self.node_flush_partial();
        let mut out = std::io::stdout().lock();
        for line in std::mem::take(&mut self.output) {
            let _ = writeln!(out, "{line}");
        }
        let _ = out.flush();
        let mut err = std::io::stderr().lock();
        for line in std::mem::take(&mut self.errput) {
            let _ = writeln!(err, "{line}");
        }
        let _ = err.flush();
        std::process::exit(code)
    }
}

/// An I/O error as Node words it (`ENOENT: no such file or directory, open
/// 'x'`), its code first for the JavaScript side to read.
fn io_error(e: &std::io::Error, syscall: &str, path: &str) -> Thrown {
    use std::io::ErrorKind as K;
    let (code, what) = match e.kind() {
        K::NotFound => ("ENOENT", "no such file or directory"),
        K::PermissionDenied => ("EACCES", "permission denied"),
        K::AlreadyExists => ("EEXIST", "file already exists"),
        K::IsADirectory => ("EISDIR", "illegal operation on a directory"),
        K::NotADirectory => ("ENOTDIR", "not a directory"),
        K::DirectoryNotEmpty => ("ENOTEMPTY", "directory not empty"),
        _ => ("EIO", "i/o error"),
    };
    Thrown(format!("Error: {code}: {what}, {syscall} '{path}'"))
}

/// The process's clock origin for `process.hrtime`.
fn node_epoch() -> crate::vm::clock::Instant {
    static EPOCH: std::sync::OnceLock<crate::vm::clock::Instant> = std::sync::OnceLock::new();
    *EPOCH.get_or_init(crate::vm::clock::Instant::now)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the parts take from `host.primordials` is there: a name missing
    /// from primordials.js would be `undefined` in the part that asks for it.
    #[test]
    fn every_primordial_a_part_uses_is_listed() {
        let list = PRIMORDIALS.split('`').nth(1).unwrap();
        let mut names: Vec<String> = ["uncurryThis", "PromiseReject", "PromiseResolve"].map(String::from).into();
        for path in list.split_ascii_whitespace() {
            let mut keys = path.split('.');
            let mut name = keys.next().unwrap().to_string();
            keys.for_each(|k| name.extend([&k[..1].to_ascii_uppercase(), &k[1..]]));
            names.push(name);
        }
        let mut used = 0;
        for (part, _) in COMPRESSED_PARTS {
            let text = decompress_part(part).unwrap();
            let Some((head, _)) = text.split_once("} = host.primordials") else { continue };
            let taken = &head[head.rfind('{').unwrap() + 1..];
            // `Array: ArrayCtor` takes `Array`.
            let named = |n: &str| n.split(':').next().unwrap().trim().to_string();
            for name in taken.split(',').map(named).filter(|n| !n.is_empty()) {
                assert!(names.contains(&name), "{part} takes {name}");
                used += 1;
            }
        }
        assert!(used > 200, "{used}");
        // And each is a value the program could have replaced.
        let paths: Vec<&str> = list.split_ascii_whitespace().collect();
        let out = crate::run(&format!("console.log([{}].indexOf(undefined))", paths.join(", "))).unwrap();
        assert_eq!((out.error, out.output), (None, vec!["-1".to_string()]));
    }
}
