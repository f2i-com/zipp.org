//! Zero-VM-duplication Rust language plugin (`zipp_lang_rust.dll` / `.so`).
//!
//! Compiles Rust scripts, Cargo projects and test suites to ZBC for the shared
//! host VM and JIT. The default build precompiles the bundled runtime without
//! linking VM code into the plugin. Smaller builds use the host JS compiler.

#![allow(dead_code, unused_imports, unused_variables, unexpected_cfgs)]

use std::cell::Cell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use zipp_plugin_api::abi::{
    ZippHostVtable, ZippOwnedBuf, ZippPluginKind, ZippPluginV1, ZippSlice, ZippStatus,
    ZIPP_PLUGIN_ABI_VERSION,
};

mod natives;

#[cfg(feature = "precompile-runtime")]
#[path = "../../precompiled.rs"]
mod precompiled;

// ---- Shims so `crates/zipp-vm/src/lang/rust/frontend/` compiles unchanged with ZERO `zipp-vm` ----

pub(crate) use zipp_bytecode::bytecode;
pub(crate) use zipp_bytecode::value;

pub(crate) mod vm {
    pub const STRING_CONST_BIT: u32 = zipp_bytecode::STRING_CONST_BIT;
}

pub(crate) mod compile {
    pub use zipp_bytecode::bytecode::placeholder;
}

static RUST_RUNTIME_ZLZ1: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rust_runtime.zlz1"));
static RUST_RUNTIME_TEXT: OnceLock<String> = OnceLock::new();

pub(crate) fn runtime_js_text() -> &'static str {
    RUST_RUNTIME_TEXT
        .get_or_init(|| {
            let raw = zipp_plugin_api::lz::decompress(RUST_RUNTIME_ZLZ1)
                .expect("decompress embedded rust_runtime.zlz1");
            String::from_utf8(raw).expect("rust_runtime UTF-8")
        })
        .as_str()
}

thread_local! {
    static ACTIVE_HOST: Cell<*const ZippHostVtable> = const { Cell::new(std::ptr::null()) };
}

fn with_host<R>(host: *const ZippHostVtable, f: impl FnOnce() -> R) -> R {
    ACTIVE_HOST.with(|c| {
        let prev = c.replace(host);
        let res = f();
        c.set(prev);
        res
    })
}

pub(crate) fn compile_only(source: &str, is_module: bool) -> Result<bytecode::Program, String> {
    #[cfg(feature = "precompile-runtime")]
    if !is_module && source.trim().is_empty() {
        return precompiled::load();
    }
    let real_src = if source.trim().is_empty() {
        runtime_js_text()
    } else {
        source
    };
    let host_ptr = ACTIVE_HOST.with(|c| c.get());
    if host_ptr.is_null() {
        return Err("zipp-lang-rust: missing host vtable".to_owned());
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
    zipp_bytecode::codec::decode(zbc.as_bytes(), Some(real_src))
}

pub(crate) mod bytecode_codec {
    pub fn decode(bytes: &[u8], source: Option<&str>) -> Result<crate::bytecode::Program, String> {
        let src = source.map(|s| {
            if s.trim().is_empty() {
                crate::runtime_js_text()
            } else {
                s
            }
        });
        zipp_bytecode::codec::decode(bytes, src)
    }
    pub fn encode(prog: &crate::bytecode::Program, source: Option<&str>) -> Option<Vec<u8>> {
        let src = source.map(|s| {
            if s.trim().is_empty() {
                crate::runtime_js_text()
            } else {
                s
            }
        });
        zipp_bytecode::codec::encode(prog, src)
    }
}

pub(crate) mod code_cache {
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock};

    static CACHE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
    static CACHE_DIR_LEAK: Mutex<Vec<&'static Path>> = Mutex::new(Vec::new());

    pub fn set_dir(dir: Option<PathBuf>) {
        if let Ok(mut g) = CACHE_DIR.lock() {
            *g = dir;
        }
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
        let mut buf = Vec::new();
        buf.extend_from_slice(b"zipp-plugin-rs-zbc-v2:");
        buf.extend_from_slice(&zipp_bytecode::codec::FORMAT.to_le_bytes());
        buf.extend_from_slice(crate::RUST_RUNTIME_ZLZ1);
        for p in parts {
            buf.extend_from_slice(p);
        }
        let mut h = zipp_plugin_api::sha256::Sha256::new();
        h.update(&buf);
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
    #[path = "rust/frontend/mod.rs"]
    pub(crate) mod rust_frontend;
}

use lang::rust_frontend::{
    compile_program, set_runtime_cache, set_runtime_memo, RustProgramConfig,
};

// ---- C-ABI v2 Plugin Descriptor ----

static RUST_PLUGIN: ZippPluginV1 = ZippPluginV1 {
    abi_version: ZIPP_PLUGIN_ABI_VERSION,
    struct_size: ZippPluginV1::STRUCT_SIZE,
    kind: ZippPluginKind::Language,
    id: ZippSlice::from_static_str("rust"),
    display_name: ZippSlice::from_static_str("Rust (Shared ZIPP VM)"),
    version: ZippSlice::from_static_str(env!("CARGO_PKG_VERSION")),
    description: ZippSlice::from_static_str(
        "Zero-VM-duplication Rust script, Cargo project & #[test] frontend running on core VM + JIT",
    ),
    names_csv: ZippSlice::from_static_str("rust,rs"),
    extensions_csv: ZippSlice::from_static_str("rs"),
    shebang_match: Some(rust_shebang),
    compile_to_zbc: Some(rust_compile_to_zbc),
    compile_to_js: None,
    attach_vm: None,
    run_source: Some(rust_run_source),
    run_cli: Some(rust_run_cli),
};

#[no_mangle]
pub extern "C" fn zipp_plugin_entry(abi_version: u32) -> *const ZippPluginV1 {
    if abi_version != ZIPP_PLUGIN_ABI_VERSION {
        return std::ptr::null();
    }
    &RUST_PLUGIN
}

extern "C" fn rust_shebang(cmd_ptr: *const u8, cmd_len: usize) -> u8 {
    let cmd = unsafe {
        if cmd_ptr.is_null() || cmd_len == 0 {
            ""
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(cmd_ptr, cmd_len)).unwrap_or("")
        }
    };
    matches!(cmd, "rust-script" | "cargo-script" | "rust" | "zipp-rust") as u8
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

fn resolve_entry(path: &Path, test_mode: bool) -> Result<PathBuf, String> {
    if !path.is_dir() {
        return Ok(path.to_path_buf());
    }
    let candidates: &[&str] = if test_mode {
        &["src/main.rs", "src/lib.rs", "main.rs", "lib.rs"]
    } else {
        &["src/main.rs", "main.rs", "src/lib.rs"]
    };
    for rel in candidates {
        let p = path.join(rel);
        if p.is_file() {
            return Ok(p);
        }
    }
    Err(format!(
        "Rust directory `{}` has no src/main.rs or main.rs",
        path.display()
    ))
}

fn strip_verbatim(p: &Path) -> String {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => rest.to_string(),
        _ => s.into_owned(),
    }
}

fn compile_rust_zbc_and_ctx(
    host: *const ZippHostVtable,
    src: &str,
    file: &str,
    argv: Vec<String>,
    mode: &str,
    stream_stdout: bool,
) -> Result<(Vec<u8>, bytecode::RustCtx), String> {
    set_runtime_memo(true);
    // Only the fallback build needs a disk cache. The embedded runtime has
    // private placeholder slots that must never be written to a host cache.
    #[cfg(not(feature = "precompile-runtime"))]
    set_runtime_cache(cache_dir());
    let p = Path::new(file);
    let abs = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let abs_str = strip_verbatim(&abs);
    let base_dir = abs
        .parent()
        .map(strip_verbatim)
        .unwrap_or_else(|| ".".to_owned());
    let mut full_argv = vec![abs_str.clone()];
    full_argv.extend(argv);
    let config = RustProgramConfig {
        file: abs_str,
        base_dir,
        argv: full_argv,
        allow_native_fs: true,
        allow_net: true,
        stream_stdout,
        mode: mode.to_owned(),
        ..Default::default()
    };
    let mut prog = with_host(host, || compile_program(src, config))?;
    let ctx = prog
        .rust_ctx
        .take()
        .map(|b| *b)
        .unwrap_or_else(|| bytecode::RustCtx {
            file: file.to_owned(),
            base_dir: ".".to_owned(),
            argv: Vec::new(),
            vfs: None,
            allow_vfs_write: false,
            allow_native_fs: true,
            allow_net: true,
            stream_stdout,
            mode: mode.to_owned(),
            pkg_env: Vec::new(),
        });
    // Natives are registered dynamically via ZippNativeDecl on core zipp.exe!
    prog.rust_natives = false;
    #[cfg(feature = "precompile-runtime")]
    let zbc = precompiled::encode(&prog);
    #[cfg(not(feature = "precompile-runtime"))]
    let zbc = zipp_bytecode::codec::encode(&prog, None);
    let zbc = zbc.ok_or_else(|| "zipp-lang-rust: failed to encode ZBC".to_owned())?;
    Ok((zbc, ctx))
}

#[cfg(all(test, feature = "precompile-runtime"))]
#[test]
fn embedded_runtime_restores_host_bytecode_for_independent_scripts() {
    for name in ["double", "twice"] {
        let src = format!("fn {name}(x: i32) -> i32 {{ x + x }} fn main() {{ {name}(21); }}");
        // A null compiler host ensures this path uses only the embedded seed.
        let (bytes, _) =
            compile_rust_zbc_and_ctx(std::ptr::null(), &src, "test.rs", Vec::new(), "run", false)
                .unwrap();
        let program = zipp_bytecode::codec::decode(&bytes, None).unwrap();
        assert!(!program.rust_natives && program.rust_ctx.is_none());
        for expected in [
            "__zipp_rs_run_tests",
            "__zipp_rs_entry",
            "__rs_fn_main",
            &format!("__rs_fn_{name}"),
        ] {
            let f = program
                .functions
                .iter()
                .find(|f| f.name == expected)
                .unwrap();
            assert!(!f.code.is_empty());
        }
        assert!(zipp_bytecode::codec::encode(&program, None).unwrap() == bytes);
    }
}

extern "C" fn rust_compile_to_zbc(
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
            "<rust>"
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(file_ptr, file_len)).unwrap_or("<rust>")
        }
    };
    match compile_rust_zbc_and_ctx(host, src, file, Vec::new(), "run", false) {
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

extern "C" fn rust_run_source(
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
            "<rust>"
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(file_ptr, file_len)).unwrap_or("<rust>")
        }
    };
    let mut args_vec = Vec::new();
    if !argv.is_null() && argc > 0 {
        let slice = unsafe { std::slice::from_raw_parts(argv, argc as usize) };
        for s in slice {
            args_vec.push(unsafe { s.as_str() }.to_owned());
        }
    }
    let (zbc, mut ctx) =
        match compile_rust_zbc_and_ctx(host, src, file, args_vec, "run", stream_stdout != 0) {
            Ok(v) => v,
            Err(e) => {
                if !out_err.is_null() {
                    unsafe { *out_err = ZippOwnedBuf::from_string(e) };
                }
                return ZippStatus::CompileError as i32;
            }
        };
    let decls = natives::native_decls(&mut ctx as *mut bytecode::RustCtx as *mut c_void);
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

extern "C" fn rust_run_cli(
    host: *const ZippHostVtable,
    argc: u32,
    argv: *const ZippSlice,
) -> i32 {
    if host.is_null() || !unsafe { (&*host).is_compatible() } {
        eprintln!("zipp rs: plugin host ABI mismatch");
        return 1;
    }
    let mut args = Vec::new();
    if !argv.is_null() && argc > 0 {
        let slice = unsafe { std::slice::from_raw_parts(argv, argc as usize) };
        for s in slice {
            args.push(unsafe { s.as_str() }.to_owned());
        }
    }
    let mut test_mode = false;
    let mut print_bc = false;
    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--test" => {
                test_mode = true;
                idx += 1;
            }
            "--bc" => {
                print_bc = true;
                idx += 1;
            }
            _ => break,
        }
    }
    let Some(target) = args.get(idx) else {
        eprintln!("usage: zipp rs [--test] [--bc] <file.rs|project-dir|-> [args...]");
        return 1;
    };
    let (entry, src) = if target == "-" {
        let mut src = String::new();
        if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut src) {
            eprintln!("zipp rs: cannot read stdin: {e}");
            return 1;
        }
        (PathBuf::from("<stdin>"), src)
    } else {
        let entry = match resolve_entry(Path::new(target), test_mode) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("zipp rs: {e}");
                return 1;
            }
        };
        match std::fs::read_to_string(&entry) {
            Ok(s) => (entry, s),
            Err(e) => {
                eprintln!("zipp rs: cannot read '{}': {e}", entry.display());
                return 1;
            }
        }
    };
    let mode = if test_mode { "test" } else { "run" };
    if print_bc {
        match compile_rust_zbc_and_ctx(host, &src, &entry.to_string_lossy(), Vec::new(), mode, false) {
            Ok((zbc, _)) => {
                if let Ok(prog) = zipp_bytecode::codec::decode(&zbc, None) {
                    println!("{prog:#?}");
                }
                return 0;
            }
            Err(e) => {
                eprintln!("zipp rs: {e}");
                return 1;
            }
        }
    }
    let (zbc, mut ctx) = match compile_rust_zbc_and_ctx(
        host,
        &src,
        &entry.to_string_lossy(),
        args[idx + 1..].to_vec(),
        mode,
        true,
    ) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("zipp rs: {e}");
            return 1;
        }
    };
    let decls = natives::native_decls(&mut ctx as *mut bytecode::RustCtx as *mut c_void);
    let host_ref = unsafe { &*host };
    let mut out = ZippOwnedBuf::empty();
    let mut err = ZippOwnedBuf::empty();
    let _ = natives::take_exit_status();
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
    if rc != ZippStatus::Ok as i32 {
        let msg = err.to_string_and_free();
        // `process::exit(4)`, an error from `main`, a failed test or a panic.
        if let Some(code) = msg.strip_prefix("__ZIPP_EXIT_CODE__:") {
            return code.parse().unwrap_or(1);
        }
        if !msg.is_empty() {
            eprintln!("zipp rs: {msg}");
        }
        return natives::take_exit_status().filter(|c| *c != 0).unwrap_or(1);
    }
    let _ = err.to_vec_and_free();
    natives::take_exit_status().unwrap_or(0)
}
