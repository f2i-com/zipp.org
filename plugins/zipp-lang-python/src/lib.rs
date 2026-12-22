//! Zero-VM-duplication Python 3.13 language plugin (`zipp_lang_python.dll` / `.so`).
//!
//! Links ZERO `zipp-vm` code! Compiles Python 3.13 (async/await, classes,
//! generators, bundled stdlib and Torch modules) to shared ZIPP bytecode.
//! Hosts with Python instruction support run guarded fast paths in the core
//! VM and JIT. Older and minimal hosts get standard instructions only.

#![allow(dead_code, unused_imports, unused_variables, unexpected_cfgs)]

use std::cell::Cell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU8;
use std::sync::OnceLock;

use zipp_plugin_api::abi::{
    ZippHostVtable, ZippHostWithFeatures, ZippOwnedBuf, ZippPluginKind, ZippPluginV1, ZippSlice, ZippStatus,
    ZIPP_PLUGIN_ABI_VERSION,
};

mod natives;
mod project;

#[cfg(feature = "precompile-runtime")]
#[path = "../../precompiled.rs"]
mod precompiled;

// ---- Shims so `crates/zipp-vm/src/lang/python/frontend/` compiles unchanged with ZERO `zipp-vm` ----

pub(crate) use zipp_bytecode::bytecode;
pub(crate) use zipp_bytecode::value;

pub(crate) type EnvSwitchCell = AtomicU8;

fn python_ops(host: *const ZippHostVtable) -> bool {
    // ACTIVE_HOST is scoped to a call from the plugin host (including lazy imports).
    unsafe { ZippHostWithFeatures::supports(host, ZippHostWithFeatures::PYTHON_OPS) }
}

#[macro_export]
macro_rules! env_off_switch {
    ($(#[$meta:meta])* fn $name:ident() = $env:literal) => {
        $(#[$meta])*
        #[inline]
        pub(super) fn $name() -> bool {
            static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            crate::ACTIVE_HOST.with(|host| crate::python_ops(host.get()))
                && *ENABLED.get_or_init(|| std::env::var_os($env).is_none())
        }
    };
}

pub(crate) use std::env::var_os as env_var_os;

pub(crate) mod vm {
    pub const STRING_CONST_BIT: u32 = zipp_bytecode::STRING_CONST_BIT;
    pub mod prof {
        #[derive(Clone, Copy)]
        pub enum Phase {
            PyFrontend,
        }
        pub struct Guard;
        #[inline(always)]
        pub fn enter(_: Phase) -> Guard {
            Guard
        }
    }
}

pub(crate) mod compile {
    pub use zipp_bytecode::bytecode::placeholder;
}

pub(crate) mod front {
    #[inline]
    pub fn pure_script_goal() -> bool {
        false
    }
}

pub(crate) mod cold_sort {
    #[inline]
    pub fn sort<T: Ord>(slice: &mut [T]) {
        slice.sort_unstable();
    }
}

pub(crate) mod python_packages {
    use std::sync::OnceLock;

    pub struct Installed {
        pub name: &'static str,
        pub runtime: Vec<&'static str>,
        pub modules: Vec<InstalledModule>,
    }
    pub struct InstalledModule {
        pub name: &'static str,
        pub source: &'static str,
        pub imports: &'static str,
    }

    struct PackedModule {
        name: &'static str,
        imports: &'static str,
        block: usize,
        start: usize,
        end: usize,
    }
    struct Block {
        start: usize,
        end: usize,
        text: OnceLock<String>,
    }

    static STDLIB_ZLZ1: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/py_stdlib.zlz1"));
    include!(concat!(env!("OUT_DIR"), "/stdlib_index.rs"));
    static STDLIB_PKG: OnceLock<Installed> = OnceLock::new();

    pub fn module_source(name: &str, fallback: &'static str) -> &'static str {
        let Some(m) = MODULES.iter().find(|m| m.name == name) else {
            return fallback;
        };
        let block = &BLOCKS[m.block];
        let text = block.text.get_or_init(|| {
            zipp_plugin_api::lz::decompress_str(&STDLIB_ZLZ1[block.start..block.end])
                .expect("invalid bundled Python module")
        });
        &text[m.start..m.end]
    }

    fn load_stdlib() -> &'static Installed {
        STDLIB_PKG.get_or_init(|| Installed {
            name: "stdlib",
            runtime: Vec::new(),
            modules: MODULES.iter().map(|m| InstalledModule {
                name: m.name,
                source: "", // Filled on demand by module_source.
                imports: m.imports,
            }).collect(),
        })
    }

    pub fn installed() -> (u64, Vec<&'static Installed>) {
        (1, vec![load_stdlib()])
    }
}

// The runtime's text is only for a build that compiles it at startup.
#[cfg(not(feature = "precompile-runtime"))]
static PY_RUNTIME_BASE_ZLZ1: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/py_runtime_base.zlz1"));
#[cfg(not(feature = "precompile-runtime"))]
static PY_RUNTIME_ENTRY_ZLZ1: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/py_runtime_entry.zlz1"));
#[cfg(not(feature = "precompile-runtime"))]
static PY_RUNTIME_TENSOR_ZLZ1: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/py_runtime_tensor.zlz1"));
#[cfg(not(feature = "precompile-runtime"))]
static PY_RUNTIME_BASE_TEXT: OnceLock<String> = OnceLock::new();
#[cfg(not(feature = "precompile-runtime"))]
static PY_RUNTIME_TORCH_TEXT: OnceLock<String> = OnceLock::new();

#[cfg(feature = "precompile-runtime")]
pub(crate) fn expand_runtime_marker(src: &str) -> &str {
    src
}

#[cfg(not(feature = "precompile-runtime"))]
pub(crate) fn expand_runtime_marker(src: &str) -> &str {
    if src.contains("/*ZIPP_PY_TORCH*/") {
        PY_RUNTIME_TORCH_TEXT
            .get_or_init(|| {
                let base = String::from_utf8(
                    zipp_plugin_api::lz::decompress(PY_RUNTIME_BASE_ZLZ1)
                        .expect("decompress py_runtime_base.zlz1"),
                )
                .unwrap();
                let tensor = String::from_utf8(
                    zipp_plugin_api::lz::decompress(PY_RUNTIME_TENSOR_ZLZ1)
                        .expect("decompress py_runtime_tensor.zlz1"),
                )
                .unwrap();
                let entry = String::from_utf8(
                    zipp_plugin_api::lz::decompress(PY_RUNTIME_ENTRY_ZLZ1)
                        .expect("decompress py_runtime_entry.zlz1"),
                )
                .unwrap();
                format!("{base}\n{tensor}\n\n\n{entry}")
            })
            .as_str()
    } else if src.contains("/*ZIPP_PY_BASE*/") {
        PY_RUNTIME_BASE_TEXT
            .get_or_init(|| {
                let base = String::from_utf8(
                    zipp_plugin_api::lz::decompress(PY_RUNTIME_BASE_ZLZ1)
                        .expect("decompress py_runtime_base.zlz1"),
                )
                .unwrap();
                let entry = String::from_utf8(
                    zipp_plugin_api::lz::decompress(PY_RUNTIME_ENTRY_ZLZ1)
                        .expect("decompress py_runtime_entry.zlz1"),
                )
                .unwrap();
                format!("{base}\n\n\n{entry}")
            })
            .as_str()
    } else {
        src
    }
}

thread_local! {
    static ACTIVE_HOST: Cell<*const ZippHostVtable> = const { Cell::new(std::ptr::null()) };
}

pub(crate) fn with_host<R>(host: *const ZippHostVtable, f: impl FnOnce() -> R) -> R {
    ACTIVE_HOST.with(|c| {
        let prev = c.replace(host);
        let res = f();
        c.set(prev);
        res
    })
}

fn empty_program() -> bytecode::Program {
    bytecode::Program {
        functions: bytecode::FuncTable::default(),
        global_count: 0,
        classes: Vec::new(),
        global_names: Vec::new(),
        hoisted_globals: Vec::new(),
        decl_globals: Vec::new(),
        lexical_globals: Vec::new(),
        const_globals: Vec::new(),
        eval_dynamic_names: Vec::new(),
        module_exports: Vec::new(),
        module_reexports: Vec::new(),
        module_star_reexports: Vec::new(),
        module_ns_reexports: Vec::new(),
        module_imports: Vec::new(),
        module_decl_globals: Vec::new(),
        python_natives: false,
        python_lazy: None,
        php_natives: false,
        php_ctx: None,
        rust_natives: false,
        rust_ctx: None,
    }
}

pub(crate) fn compile_only(source: &str, is_module: bool) -> Result<bytecode::Program, String> {
    if source.is_empty() {
        return Ok(empty_program());
    }
    #[cfg(feature = "precompile-runtime")]
    if !is_module && source.contains("/*ZIPP_PY_BASE*/") {
        // The one prebuilt runtime has torch's part as well.
        return precompiled::load();
    }
    let real_src = expand_runtime_marker(source);
    let host_ptr = ACTIVE_HOST.with(|c| c.get());
    if host_ptr.is_null() {
        return Err("zipp-lang-python: missing host vtable".to_owned());
    }
    let host = unsafe { &*host_ptr };
    let mut zbc = ZippOwnedBuf::empty();
    let mut err = ZippOwnedBuf::empty();
    let rc = (host.compile_js_to_zbc)(
        real_src.as_ptr(),
        real_src.len(),
        is_module as u8,
        &mut zbc,
        &mut err,
    );
    if rc != ZippStatus::Ok as i32 {
        return Err(err.to_string_and_free());
    }
    // The decoded program owns its data. Drop returns the buffer to the host.
    zipp_bytecode::codec::decode(zbc.as_bytes(), Some(real_src))
}

pub(crate) mod bytecode_codec {
    pub fn decode(bytes: &[u8], source: Option<&str>) -> Result<crate::bytecode::Program, String> {
        let src = source.map(crate::expand_runtime_marker);
        zipp_bytecode::codec::decode(bytes, src)
    }
    pub fn encode(prog: &crate::bytecode::Program, source: Option<&str>) -> Option<Vec<u8>> {
        let src = source.map(crate::expand_runtime_marker);
        zipp_bytecode::codec::encode(prog, src)
    }
    pub use zipp_bytecode::codec::{decode_functions, encode_functions};
}

pub(crate) mod code_cache {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    static CACHE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
    static CACHE_DIR_LEAK: Mutex<Vec<&'static Path>> = Mutex::new(Vec::new());

    pub fn set_dir(dir: Option<PathBuf>) {
        if let Ok(mut g) = CACHE_DIR.lock() {
            *g = dir;
        }
    }

    pub fn enabled() -> bool {
        CACHE_DIR.lock().ok().is_some_and(|g| g.is_some())
    }

    pub fn key(parts: &[&[u8]]) -> Option<(&'static Path, u64)> {
        let dir = CACHE_DIR.lock().ok()?.clone()?;
        let leaked: &'static Path = {
            let mut pool = CACHE_DIR_LEAK.lock().ok()?;
            if let Some(&p) = pool.iter().find(|&&p| p == dir.as_path()) {
                p
            } else {
                let b: &'static Path = Box::leak(dir.into_boxed_path());
                pool.push(b);
                b
            }
        };
        // The runtime is already embedded. Keep the disk cache for modules.
        #[cfg(feature = "precompile-runtime")]
        if parts.first().copied() == Some(b"runtime") {
            touch(leaked);
            return None;
        }
        let mut h = zipp_plugin_api::sha256::Sha256::new();
        h.update(b"zipp-plugin-py-zbc-v3:");
        h.update(&zipp_bytecode::codec::FORMAT.to_le_bytes());
        h.update(include_bytes!(concat!(env!("OUT_DIR"), "/code_key.bin")));
        for p in parts {
            h.update(p);
        }
        let digest = h.finalize();
        let k = u64::from_le_bytes(digest[..8].try_into().unwrap());
        Some((leaked, k))
    }

    pub fn touch(dir: &Path) {
        let _ = std::fs::create_dir_all(dir);
    }

    pub fn load(dir: &Path, name: &str, expected_key: u64) -> Option<Vec<u8>> {
        let bytes = std::fs::read(dir.join(name)).ok()?;
        if bytes.len() < 8 {
            return None;
        }
        let stored = u64::from_le_bytes(bytes[..8].try_into().ok()?);
        if stored != expected_key {
            return None;
        }
        Some(bytes[8..].to_vec())
    }

    pub fn store(dir: &Path, name: &str, key_val: u64, payload: &[u8]) {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&key_val.to_le_bytes());
        out.extend_from_slice(payload);
        let _ = std::fs::write(dir.join(name), &out);
    }
}

#[path = "../../../crates/zipp-vm/src/lang"]
pub(crate) mod lang {
    #[path = "python/frontend/mod.rs"]
    pub(crate) mod python_frontend;

    pub(crate) fn set_runtime_memo(enabled: bool) {
        python_frontend::set_runtime_memo(enabled);
    }
    pub(crate) fn set_runtime_cache(dir: Option<std::path::PathBuf>) {
        python_frontend::set_runtime_cache(dir);
    }
    pub(crate) fn compile_project<S: AsRef<str>>(
        entry: &str,
        entry_file: Option<&str>,
        modules: &[(String, S)],
        files: Vec<(String, crate::bytecode::PyFile)>,
        argv: &[String],
        hosted: bool,
    ) -> Result<crate::bytecode::Program, String> {
        python_frontend::compile_project(entry, entry_file, modules, files, argv, hosted)
    }
}

// ---- C-ABI v2 Plugin Descriptor ----

static PYTHON_PLUGIN: ZippPluginV1 = ZippPluginV1 {
    abi_version: ZIPP_PLUGIN_ABI_VERSION,
    struct_size: ZippPluginV1::STRUCT_SIZE,
    kind: ZippPluginKind::Language,
    id: ZippSlice::from_static_str("python"),
    display_name: ZippSlice::from_static_str("Python 3.13 (Shared ZIPP VM)"),
    version: ZippSlice::from_static_str(env!("CARGO_PKG_VERSION")),
    description: ZippSlice::from_static_str(
        "Zero-VM-duplication Python 3.13 frontend (78 stdlib + torch modules) on core VM + JIT",
    ),
    names_csv: ZippSlice::from_static_str("python,py,python3"),
    extensions_csv: ZippSlice::from_static_str("py,pyw"),
    shebang_match: Some(python_shebang),
    compile_to_zbc: Some(python_compile_to_zbc),
    compile_to_js: None,
    attach_vm: None,
    run_source: Some(python_run_source),
    run_cli: Some(python_run_cli),
};

#[no_mangle]
pub extern "C" fn zipp_plugin_entry(abi_version: u32) -> *const ZippPluginV1 {
    if abi_version != ZIPP_PLUGIN_ABI_VERSION {
        return std::ptr::null();
    }
    &PYTHON_PLUGIN
}

extern "C" fn python_shebang(cmd_ptr: *const u8, cmd_len: usize) -> u8 {
    let cmd = unsafe {
        if cmd_ptr.is_null() || cmd_len == 0 {
            ""
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(cmd_ptr, cmd_len)).unwrap_or("")
        }
    };
    let ok = cmd.strip_prefix("python").is_some_and(|s| {
        s.is_empty() || (s.starts_with('3') && s.chars().all(|c| c.is_ascii_digit() || c == '.'))
    });
    ok as u8
}

fn cache_dir() -> Option<PathBuf> {
    if let Ok(v) = std::env::var("ZIPP_CACHE_DIR") {
        return if v.is_empty() {
            None
        } else {
            Some(PathBuf::from(v))
        };
    }
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(|d| PathBuf::from(d).join("zipp").join("cache"))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache").join("zipp")))
}

fn compile_python_zbc_and_lazy(
    host: *const ZippHostVtable,
    src: &str,
    file: &str,
    argv: &[String],
    project: Option<&mut project::Project>,
) -> Result<(Vec<u8>, bytecode::PyLazy), String> {
    lang::set_runtime_memo(true);
    lang::set_runtime_cache(cache_dir());

    let mut modules = vec![("__main__".to_owned(), src.to_owned())];
    let mut files = Vec::new();
    project::load(file, &mut modules, &mut files, project)?;

    let mut prog = with_host(host, || {
        lang::compile_project(
            "__main__",
            Some(file),
            &modules,
            files,
            argv,
            false,
        )
    })?;

    if !python_ops(host) {
        let mut funcs: Vec<bytecode::FuncProto> = prog.functions.into_iter().collect();
        natives::lower_py_fast_ops_to_slow(&mut funcs);
        prog.functions = funcs.into();
        prog.python_natives = false;
    }

    let lazy = prog
        .python_lazy
        .take()
        .map(|b| *b)
        .ok_or_else(|| "zipp-lang-python: missing PyLazy".to_owned())?;
    #[cfg(feature = "precompile-runtime")]
    let zbc = precompiled::encode(&prog);
    #[cfg(not(feature = "precompile-runtime"))]
    let zbc = zipp_bytecode::codec::encode(&prog, None);
    let zbc = zbc
        .ok_or_else(|| "zipp-lang-python: failed to encode ZBC".to_owned())?;
    Ok((zbc, lazy))
}

extern "C" fn python_compile_to_zbc(
    host: *const ZippHostVtable,
    src_ptr: *const u8,
    src_len: usize,
    file_ptr: *const u8,
    file_len: usize,
    out_zbc: *mut ZippOwnedBuf,
    out_err: *mut ZippOwnedBuf,
) -> i32 {
    if host.is_null() || !unsafe { (&*host).is_compatible() } {
        return ZippStatus::InternalError as i32;
    }
    let src = unsafe {
        if src_ptr.is_null() || src_len == 0 {
            ""
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(src_ptr, src_len)).unwrap_or("")
        }
    };
    let file = unsafe {
        if file_ptr.is_null() || file_len == 0 {
            "<python>"
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(file_ptr, file_len))
                .unwrap_or("<python>")
        }
    };
    match compile_python_zbc_and_lazy(host, src, file, &[], None) {
        Ok((zbc, _)) => {
            if !out_zbc.is_null() {
                unsafe { *out_zbc = ZippOwnedBuf::from_vec(zbc) };
            }
            ZippStatus::Ok as i32
        }
        Err(e) => {
            if !out_err.is_null() {
                unsafe { *out_err = ZippOwnedBuf::from_string(e) };
            }
            ZippStatus::CompileError as i32
        }
    }
}

extern "C" fn python_run_source(
    host: *const ZippHostVtable,
    src_ptr: *const u8,
    src_len: usize,
    file_ptr: *const u8,
    file_len: usize,
    argc: u32,
    argv: *const ZippSlice,
    stream_stdout: u8,
    out_stdout: *mut ZippOwnedBuf,
    out_err: *mut ZippOwnedBuf,
) -> i32 {
    if host.is_null() || !unsafe { (&*host).is_compatible() } {
        return ZippStatus::InternalError as i32;
    }
    let src = unsafe {
        if src_ptr.is_null() || src_len == 0 {
            ""
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(src_ptr, src_len)).unwrap_or("")
        }
    };
    let file = unsafe {
        if file_ptr.is_null() || file_len == 0 {
            "<python>"
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(file_ptr, file_len))
                .unwrap_or("<python>")
        }
    };
    let mut args_vec = Vec::new();
    if !argv.is_null() && argc > 0 {
        let slice = unsafe { std::slice::from_raw_parts(argv, argc as usize) };
        for s in slice {
            args_vec.push(unsafe { s.as_str() }.to_owned());
        }
    }
    let (zbc, mut lazy) = match compile_python_zbc_and_lazy(host, src, file, &args_vec, None) {
        Ok(v) => v,
        Err(e) => {
            if !out_err.is_null() {
                unsafe { *out_err = ZippOwnedBuf::from_string(e) };
            }
            return ZippStatus::CompileError as i32;
        }
    };
    let decls = natives::native_decls(&mut lazy as *mut bytecode::PyLazy as *mut c_void);
    let host_ref = unsafe { &*host };
    (host_ref.run_zbc_program)(
        zbc.as_ptr(),
        zbc.len(),
        decls.as_ptr(),
        decls.len(),
        stream_stdout,
        out_stdout,
        out_err,
    )
}

/// A program's text, or why the file cannot be run.
fn read_program(path: &str, print_bc: bool) -> Result<String, String> {
    let dir = std::path::Path::new(path);
    if dir.is_dir() {
        return Err(if print_bc {
            format!("--bc takes a file, and '{path}' is a folder")
        } else {
            let main = dir.join("main.py");
            let hint = if main.is_file() { main } else { dir.join("SCRIPT.py") };
            format!("'{path}' is a folder: name the script to run, as in `zipp py {}`", hint.display())
        });
    }
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|e| {
            format!("{path}: not UTF-8 text (at byte {})", e.utf8_error().valid_up_to())
        }),
        Err(e) => Err(format!("cannot read '{path}': {e}")),
    }
}

extern "C" fn python_run_cli(
    host: *const ZippHostVtable,
    argc: u32,
    argv: *const ZippSlice,
) -> i32 {
    if host.is_null() || !unsafe { (&*host).is_compatible() } {
        eprintln!("zipp py: plugin host ABI mismatch");
        return 1;
    }
    let mut args = Vec::new();
    if !argv.is_null() && argc > 0 {
        let slice = unsafe { std::slice::from_raw_parts(argv, argc as usize) };
        for s in slice {
            args.push(unsafe { s.as_str() }.to_owned());
        }
    }
    let mut print_bc = false;
    let mut inline_code: Option<String> = None;
    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--bc" => {
                print_bc = true;
                idx += 1;
            }
            "--no-gpu" => {
                idx += 1;
            }
            "-c" => {
                if let Some(code) = args.get(idx + 1) {
                    // What follows the code belongs to the program.
                    inline_code = Some(code.clone());
                    idx += 2;
                    break;
                } else {
                    eprintln!("zipp py: -c requires Python code argument");
                    return 1;
                }
            }
            _ => break,
        }
    }
    let (file, src, prog_args) = if let Some(code) = inline_code {
        ("<string>".to_owned(), code, &args[idx..])
    } else {
        let Some(path) = args.get(idx) else {
            eprintln!("usage: zipp py [--bc] [-c <code>] <file.py|-> [args...]");
            return 1;
        };
        if path == "-" {
            use std::io::Read;
            let mut buf = String::new();
            match std::io::stdin().read_to_string(&mut buf) {
                Ok(_) => ("<stdin>".to_owned(), buf, &args[idx + 1..]),
                Err(e) => {
                    eprintln!("zipp py: cannot read stdin: {e}");
                    return 1;
                }
            }
        } else {
            match read_program(path, print_bc) {
                Ok(s) => (path.clone(), s, &args[idx + 1..]),
                Err(e) => {
                    eprintln!("zipp py: {e}");
                    return 1;
                }
            }
        }
    };
    if print_bc {
        match compile_python_zbc_and_lazy(host, &src, &file, &[], None) {
            Ok((zbc, _)) => {
                if let Ok(prog) = zipp_bytecode::codec::decode(&zbc, None) {
                    println!("{prog:#?}");
                }
                return 0;
            }
            Err(e) => {
                eprintln!("zipp py: {e}");
                return 1;
            }
        }
    }
    let mut project = project::Project::default();
    let compiled = compile_python_zbc_and_lazy(host, &src, &file, prog_args, Some(&mut project));
    let (zbc, mut lazy) = match compiled {
        Ok(v) => v,
        Err(e) => {
            eprintln!("zipp py: {e}");
            return 1;
        }
    };
    let mut decls = Vec::from(natives::native_decls(&mut lazy as *mut bytecode::PyLazy as *mut c_void));
    decls.push(natives::project_decl(&mut project));
    let host_ref = unsafe { &*host };
    let mut out = ZippOwnedBuf::empty();
    let mut err = ZippOwnedBuf::empty();
    let rc = (host_ref.run_zbc_program)(
        zbc.as_ptr(),
        zbc.len(),
        decls.as_ptr(),
        decls.len(),
        1,
        &mut out,
        &mut err,
    );
    let _ = out.to_vec_and_free();
    let saved = project.finish();
    if rc != ZippStatus::Ok as i32 {
        let msg = err.to_string_and_free();
        if let Some(code_str) = msg.strip_prefix("__ZIPP_EXIT_CODE__:") {
            if let Ok(code) = code_str.trim().parse::<u8>() {
                return code as i32;
            }
        }
        if let Some(text) = msg.strip_prefix("__ZIPP_EXIT_TEXT__:") {
            if !text.is_empty() {
                eprintln!("{text}");
            }
            return 1;
        }
        if !msg.is_empty() {
            eprintln!("zipp py: {msg}");
        }
        return 1;
    }
    let _ = err.to_vec_and_free();
    i32::from(!saved)
}
