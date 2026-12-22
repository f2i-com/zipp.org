//! Zero-VM-duplication PHP 8.x language plugin (`zipp_lang_php.dll` / `.so`).
//!
//! Compiles PHP scripts into register bytecode for the host VM and JIT.
//! The bundled PHP runtime is precompiled at build time by default. Smaller
//! builds can use the host's `compile_js_to_zbc` callback at startup.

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

// ---- Shims so `crates/zipp-vm/src/lang/php/frontend/` compiles unchanged with ZERO `zipp-vm` ----

pub(crate) use zipp_bytecode::bytecode;
pub(crate) use zipp_bytecode::value;

pub(crate) mod vm {
    pub const STRING_CONST_BIT: u32 = zipp_bytecode::STRING_CONST_BIT;
}

pub(crate) mod compile {
    pub use zipp_bytecode::bytecode::placeholder;
}

static PHP_RUNTIME_ZLZ1: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/php_runtime.zlz1"));
static PHP_RUNTIME_TEXT: OnceLock<String> = OnceLock::new();

pub(crate) fn runtime_js_text() -> &'static str {
    PHP_RUNTIME_TEXT
        .get_or_init(|| {
            let raw = zipp_plugin_api::lz::decompress(PHP_RUNTIME_ZLZ1)
                .expect("decompress embedded php_runtime.zlz1");
            String::from_utf8(raw).expect("php_runtime UTF-8")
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
        return Err("zipp-lang-php: missing host vtable".to_owned());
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
        if parts.first().copied() == Some(b"php-runtime") {
            touch(leaked);
            return None;
        }
        let mut h = zipp_plugin_api::sha256::Sha256::new();
        h.update(b"zipp-plugin-php-zbc-v3:");
        h.update(&zipp_bytecode::codec::FORMAT.to_le_bytes());
        h.update(crate::PHP_RUNTIME_ZLZ1);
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

    fn checksum(payload: &[u8]) -> [u8; 8] {
        let mut h = zipp_plugin_api::sha256::Sha256::new();
        h.update(payload);
        h.finalize()[..8].try_into().unwrap()
    }

    /// The payload of the entry `name`, if it is intact and was written for `expected_key`.
    /// Damaged bytecode must not run.
    pub fn load(dir: &Path, name: &str, expected_key: u64) -> Option<Vec<u8>> {
        let mut bytes = std::fs::read(dir.join(name)).ok()?;
        let payload = bytes.get(16..)?;
        if bytes[..8] != expected_key.to_le_bytes() || bytes[8..16] != checksum(payload) {
            return None;
        }
        bytes.drain(..16);
        Some(bytes)
    }

    /// Writes the entry `name`, whole or not at all: another process may read it meanwhile.
    pub fn store(dir: &Path, name: &str, key_val: u64, payload: &[u8]) {
        let mut out = Vec::with_capacity(16 + payload.len());
        out.extend_from_slice(&key_val.to_le_bytes());
        out.extend_from_slice(&checksum(payload));
        out.extend_from_slice(payload);
        let tmp = dir.join(format!("{name}.tmp{}", std::process::id()));
        if std::fs::write(&tmp, &out).is_err() || std::fs::rename(&tmp, dir.join(name)).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

#[path = "../../../crates/zipp-vm/src/lang"]
pub(crate) mod lang {
    #[path = "php/frontend/mod.rs"]
    pub(crate) mod php_frontend;
}

use lang::php_frontend::{
    compile_program, flush_opcache_pack, set_runtime_cache, set_runtime_memo, PhpProgramConfig,
};

// ---- C-ABI v2 Plugin Descriptor ----

static PHP_PLUGIN: ZippPluginV1 = ZippPluginV1 {
    abi_version: ZIPP_PLUGIN_ABI_VERSION,
    struct_size: ZippPluginV1::STRUCT_SIZE,
    kind: ZippPluginKind::Language,
    id: ZippSlice::from_static_str("php"),
    display_name: ZippSlice::from_static_str("PHP 8.x (Shared ZIPP VM)"),
    version: ZippSlice::from_static_str(env!("CARGO_PKG_VERSION")),
    description: ZippSlice::from_static_str(
        "Zero-VM-duplication PHP 8.x frontend (HTML, OOP, SPL, GD, AES, OPcache) on core VM + JIT",
    ),
    names_csv: ZippSlice::from_static_str("php,php8"),
    extensions_csv: ZippSlice::from_static_str("php,phtml"),
    shebang_match: Some(php_shebang),
    compile_to_zbc: Some(php_compile_to_zbc),
    compile_to_js: None,
    attach_vm: None,
    run_source: Some(php_run_source),
    run_cli: Some(php_run_cli),
};

#[no_mangle]
pub extern "C" fn zipp_plugin_entry(abi_version: u32) -> *const ZippPluginV1 {
    if abi_version != ZIPP_PLUGIN_ABI_VERSION {
        return std::ptr::null();
    }
    &PHP_PLUGIN
}

extern "C" fn php_shebang(cmd_ptr: *const u8, cmd_len: usize) -> u8 {
    let cmd = unsafe {
        if cmd_ptr.is_null() || cmd_len == 0 {
            ""
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(cmd_ptr, cmd_len)).unwrap_or("")
        }
    };
    let ok = cmd
        .strip_prefix("php")
        .is_some_and(|s| s.is_empty() || s.chars().all(|c| c.is_ascii_digit() || c == '.'));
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

fn strip_verbatim(p: &Path) -> String {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => rest.to_string(),
        _ => s.into_owned(),
    }
}

fn compile_php_zbc_and_ctx(
    host: *const ZippHostVtable,
    src: &str,
    file: &str,
    argv: Vec<String>,
    stream_stdout: bool,
) -> Result<(Vec<u8>, bytecode::PhpCtx), String> {
    set_runtime_memo(true);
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
    let config = PhpProgramConfig {
        file: abs_str,
        base_dir,
        argv: full_argv,
        allow_native_fs: true,
        stream_stdout,
        ..Default::default()
    };
    let mut prog = with_host(host, || compile_program(src, config))?;
    let ctx = prog
        .php_ctx
        .take()
        .map(|b| *b)
        .ok_or_else(|| "zipp-lang-php: missing PhpCtx".to_owned())?;
    prog.php_natives = false;
    #[cfg(feature = "precompile-runtime")]
    let zbc = precompiled::encode(&prog);
    #[cfg(not(feature = "precompile-runtime"))]
    let zbc = zipp_bytecode::codec::encode(&prog, None);
    let zbc = zbc
        .ok_or_else(|| "zipp-lang-php: failed to encode ZBC".to_owned())?;
    Ok((zbc, ctx))
}

extern "C" fn php_compile_to_zbc(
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
            "<php>"
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(file_ptr, file_len)).unwrap_or("<php>")
        }
    };
    match compile_php_zbc_and_ctx(host, src, file, Vec::new(), false) {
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

extern "C" fn php_run_source(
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
            "<php>"
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(file_ptr, file_len)).unwrap_or("<php>")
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
        match compile_php_zbc_and_ctx(host, src, file, args_vec, stream_stdout != 0) {
            Ok(v) => v,
            Err(e) => {
                if !out_err.is_null() {
                    unsafe { *out_err = ZippOwnedBuf::from_string(e) };
                }
                return ZippStatus::CompileError as i32;
            }
        };
    let decls = natives::native_decls(&mut ctx as *mut bytecode::PhpCtx as *mut c_void);
    let host_ref = unsafe { &*host };
    let rc = (host_ref.run_zbc_program)(
        zbc.as_ptr(),
        zbc.len(),
        decls.as_ptr(),
        decls.len(),
        stream_stdout,
        out_stdout,
        out_err,
    );
    flush_opcache_pack();
    rc
}

extern "C" fn php_run_cli(
    host: *const ZippHostVtable,
    argc: u32,
    argv: *const ZippSlice,
) -> i32 {
    if host.is_null() || !unsafe { (&*host).is_compatible() } {
        eprintln!("zipp php: plugin host ABI mismatch");
        return 1;
    }
    let mut args = Vec::new();
    if !argv.is_null() && argc > 0 {
        let slice = unsafe { std::slice::from_raw_parts(argv, argc as usize) };
        for s in slice {
            args.push(unsafe { s.as_str() }.to_owned());
        }
    }
    if args.is_empty() {
        eprintln!("usage: zipp php [--bc] [-r <code>] <file.php|-> [args...]");
        return 1;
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
            "-r" => {
                if let Some(code) = args.get(idx + 1) {
                    inline_code = Some(format!("<?php {code}"));
                    idx += 2;
                } else {
                    eprintln!("zipp php: -r requires PHP code argument");
                    return 1;
                }
            }
            _ => break,
        }
    }
    let (file, src, prog_args) = if let Some(code) = inline_code {
        ("<inline>".to_owned(), code, args[idx..].to_vec())
    } else {
        let Some(path) = args.get(idx) else {
            eprintln!("usage: zipp php [--bc] [-r <code>] <file.php|-> [args...]");
            return 1;
        };
        let read = if path == "-" {
            std::io::read_to_string(std::io::stdin())
        } else {
            std::fs::read_to_string(path)
        };
        match read {
            Ok(s) => (path.clone(), s, args[idx + 1..].to_vec()),
            Err(e) => {
                eprintln!("zipp php: cannot read '{path}': {e}");
                return 1;
            }
        }
    };
    if print_bc {
        match compile_php_zbc_and_ctx(host, &src, &file, Vec::new(), false) {
            Ok((zbc, _)) => {
                if let Ok(prog) = zipp_bytecode::codec::decode(&zbc, None) {
                    println!("{prog:#?}");
                }
                return 0;
            }
            Err(e) => {
                eprintln!("zipp php: {e}");
                return 1;
            }
        }
    }
    let (zbc, mut ctx) = match compile_php_zbc_and_ctx(host, &src, &file, prog_args, true) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("zipp php: {e}");
            return 1;
        }
    };
    let decls = natives::native_decls(&mut ctx as *mut bytecode::PhpCtx as *mut c_void);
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
    flush_opcache_pack();
    let _ = out.to_vec_and_free();
    if rc != ZippStatus::Ok as i32 {
        let msg = err.to_string_and_free();
        // `exit(4)`
        if let Some(code) = msg.strip_prefix("__ZIPP_EXIT_CODE__:") {
            return code.parse().unwrap_or(1);
        }
        if !msg.is_empty() {
            eprintln!("zipp php: {msg}");
        }
        // PHP's own status for a fatal error.
        return 255;
    }
    let _ = err.to_vec_and_free();
    0
}
