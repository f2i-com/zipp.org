//! Modular Rust dynamic language plugin (`zipp_lang_rust.dll` / `.so`).
//!
//! Exports `zipp_plugin_entry` (`ZippPluginV1`) so core `zipp.exe` stays pure JS
//! and loads Rust support (`zipp rs`, `#[test]`, Cargo projects) dynamically on demand.

use std::path::{Path, PathBuf};
use zipp_plugin_api::abi::{
    ZippHostVtable, ZippOwnedBuf, ZippPluginKind, ZippPluginV1, ZippSlice, ZippStatus,
    ZIPP_PLUGIN_ABI_VERSION,
};
use zipp_vm::lang::{
    compile_rust_program, compile_source_to_text, set_rust_runtime_cache, set_rust_runtime_memo,
    Frontend, RustMode, RustProgramConfig,
};

static RUST_PLUGIN: ZippPluginV1 = ZippPluginV1 {
    abi_version: ZIPP_PLUGIN_ABI_VERSION,
    kind: ZippPluginKind::Language,
    id: ZippSlice::from_static_str("rust"),
    display_name: ZippSlice::from_static_str("Rust (ZIPP VM)"),
    version: ZippSlice::from_static_str("0.1.0"),
    description: ZippSlice::from_static_str(
        "Rust script, Cargo project & #[test] frontend plugin running directly on ZIPP bytecode + JIT",
    ),
    names_csv: ZippSlice::from_static_str("rust,rs"),
    extensions_csv: ZippSlice::from_static_str("rs"),
    shebang_match: Some(rust_shebang),
    compile_to_zbc: None,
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

fn execute_rust(
    src: &str,
    file: &str,
    argv: Vec<String>,
    mode: &str,
    stream_stdout: bool,
) -> Result<Vec<u8>, String> {
    set_rust_runtime_memo(false);
    set_rust_runtime_cache(cache_dir());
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
    let mut compiled = compile_rust_program(src, config)?;
    let state = compiled.state_mut();
    state.enable_vm_jit();
    let res = state.run_init();
    let out = state.take_rust_output();
    res?;
    Ok(out)
}

extern "C" fn rust_run_source(
    _host: *const ZippHostVtable,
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
    match execute_rust(src, file, args_vec, "run", stream_stdout != 0) {
        Ok(bytes) => {
            if !out_stdout.is_null() && stream_stdout == 0 {
                unsafe { *out_stdout = ZippOwnedBuf::from_vec(bytes) };
            }
            ZippStatus::Ok as i32
        }
        Err(e) => {
            if !out_err.is_null() {
                unsafe { *out_err = ZippOwnedBuf::from_string(e) };
            }
            ZippStatus::RuntimeError as i32
        }
    }
}

extern "C" fn rust_run_cli(
    _host: *const ZippHostVtable,
    argc: u32,
    argv: *const ZippSlice,
) -> i32 {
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
        eprintln!("usage: zipp rs [--test] [--bc] <file.rs|project-dir> [args...]");
        return 1;
    };
    let entry = match resolve_entry(Path::new(target), test_mode) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("zipp rs: {e}");
            return 1;
        }
    };
    let src = match std::fs::read_to_string(&entry) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("zipp rs: cannot read '{}': {e}", entry.display());
            return 1;
        }
    };
    if print_bc {
        match compile_source_to_text(&src, Frontend::Rust { mode: RustMode::Script }) {
            Ok(txt) => {
                println!("{txt}");
                return 0;
            }
            Err(e) => {
                eprintln!("zipp rs: {e}");
                return 1;
            }
        }
    }
    let mode = if test_mode { "test" } else { "run" };
    match execute_rust(
        &src,
        &entry.to_string_lossy(),
        args[idx + 1..].to_vec(),
        mode,
        true,
    ) {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("zipp rs: {e}");
            1
        }
    }
}
