//! Modular PHP 8.x dynamic language plugin (`zipp_lang_php.dll` / `.so`).
//!
//! Exports the single C-ABI `zipp_plugin_entry` symbol (`ZippPluginV1`) so core
//! `zipp.exe` contains zero PHP code and loads PHP 8.x dynamically on demand.

use std::path::{Path, PathBuf};
use zipp_plugin_api::abi::{
    ZippHostVtable, ZippOwnedBuf, ZippPluginKind, ZippPluginV1, ZippSlice, ZippStatus,
    ZIPP_PLUGIN_ABI_VERSION,
};
use zipp_vm::lang::{
    compile_php_program, compile_source_to_text, flush_php_opcache, set_php_runtime_cache,
    set_php_runtime_memo, Frontend, PhpMode, PhpProgramConfig,
};

static PHP_PLUGIN: ZippPluginV1 = ZippPluginV1 {
    abi_version: ZIPP_PLUGIN_ABI_VERSION,
    kind: ZippPluginKind::Language,
    id: ZippSlice::from_static_str("php"),
    display_name: ZippSlice::from_static_str("PHP 8.x"),
    version: ZippSlice::from_static_str("0.1.0"),
    description: ZippSlice::from_static_str(
        "PHP 8.x frontend plugin (HTML templates, OOP, SPL, GD, OpenSSL AES, OPcache, JIT)",
    ),
    names_csv: ZippSlice::from_static_str("php,php8"),
    extensions_csv: ZippSlice::from_static_str("php,phtml"),
    shebang_match: Some(php_shebang),
    compile_to_zbc: None,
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

fn execute_php(
    src: &str,
    file: &str,
    argv: Vec<String>,
    stream_stdout: bool,
) -> Result<Vec<u8>, String> {
    set_php_runtime_memo(false);
    set_php_runtime_cache(cache_dir());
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
    let mut compiled = compile_php_program(src, config)?;
    let state = compiled.state_mut();
    state.enable_vm_jit();
    let res = state.run_init();
    flush_php_opcache();
    let out = state.take_php_output();
    res?;
    Ok(out)
}

extern "C" fn php_run_source(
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
    match execute_php(src, file, args_vec, stream_stdout != 0) {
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

extern "C" fn php_run_cli(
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
    if args.is_empty() {
        eprintln!("usage: zipp php [--bc] [-r <code>] <file.php> [args...]");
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
            eprintln!("usage: zipp php [--bc] [-r <code>] <file.php> [args...]");
            return 1;
        };
        match std::fs::read_to_string(path) {
            Ok(s) => (path.clone(), s, args[idx + 1..].to_vec()),
            Err(e) => {
                eprintln!("zipp php: cannot read '{path}': {e}");
                return 1;
            }
        }
    };
    if print_bc {
        match compile_source_to_text(&src, Frontend::Php { mode: PhpMode::Script }) {
            Ok(txt) => {
                println!("{txt}");
                return 0;
            }
            Err(e) => {
                eprintln!("zipp php: {e}");
                return 1;
            }
        }
    }
    match execute_php(&src, &file, prog_args, true) {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("zipp php: {e}");
            1
        }
    }
}
