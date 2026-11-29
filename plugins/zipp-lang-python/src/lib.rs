//! Modular Python 3.13 dynamic language plugin (`zipp_lang_python.dll` / `.so`).
//!
//! Exports `zipp_plugin_entry` (`ZippPluginV1`) so core `zipp.exe` contains zero
//! Python code (~2.5 MB of stdlib/torch/runtime kept completely outside core)
//! and loads Python 3.13 + native JIT dynamically on demand.

use std::path::{Path, PathBuf};
use zipp_plugin_api::abi::{
    ZippHostVtable, ZippOwnedBuf, ZippPluginKind, ZippPluginV1, ZippSlice, ZippStatus,
    ZIPP_PLUGIN_ABI_VERSION,
};
use zipp_vm::embed::ConsoleStream;
use zipp_vm::lang::{
    compile_python_script_files, compile_source_to_text, set_python_runtime_cache,
    set_python_runtime_memo, Frontend, PythonFile, PythonMode,
};

static PYTHON_PLUGIN: ZippPluginV1 = ZippPluginV1 {
    abi_version: ZIPP_PLUGIN_ABI_VERSION,
    kind: ZippPluginKind::Language,
    id: ZippSlice::from_static_str("python"),
    display_name: ZippSlice::from_static_str("Python 3.13"),
    version: ZippSlice::from_static_str("0.1.0"),
    description: ZippSlice::from_static_str(
        "Python 3.13 frontend plugin (23 stdlib modules, torch, native x86-64 JIT)",
    ),
    names_csv: ZippSlice::from_static_str("python,py,python3"),
    extensions_csv: ZippSlice::from_static_str("py,pyw"),
    shebang_match: Some(python_shebang),
    compile_to_zbc: None,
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

fn execute_python(
    src: &str,
    file: &str,
    argv: &[String],
    stream_stdout: bool,
) -> Result<String, String> {
    set_python_runtime_memo(false);
    set_python_runtime_cache(cache_dir());

    let entry_path = Path::new(file);
    let mut modules_owned: Vec<(String, String)> = vec![("__main__".to_owned(), src.to_owned())];
    let mut files: Vec<(String, PythonFile)> = Vec::new();

    if let Some(dir) = entry_path.parent().filter(|p| p.is_dir()) {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("py") {
                    if let (Some(stem), Ok(text)) = (
                        p.file_stem().and_then(|s| s.to_str()),
                        std::fs::read_to_string(&p),
                    ) {
                        if stem != "__main__" {
                            modules_owned.push((stem.to_owned(), text));
                        }
                    }
                    if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
                        let size = p.metadata().map(|m| m.len() as usize).unwrap_or(0);
                        let p_clone = p.clone();
                        files.push((
                            fname.to_owned(),
                            PythonFile::Deferred {
                                size,
                                read: std::sync::Arc::new(move || std::fs::read(&p_clone).ok()),
                            },
                        ));
                    }
                }
            }
        }
    }

    let mod_refs: Vec<(String, &str)> = modules_owned
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str()))
        .collect();
    let mut compiled =
        compile_python_script_files("__main__", file, &mod_refs, files, argv, false)?;
    let state = compiled.state_mut();
    if zipp_vm::lang::python_jit_env() != Some(false) {
        state.enable_vm_jit();
    }
    if stream_stdout {
        state.set_console_sink(Box::new(|stream, line| {
            use std::io::Write;
            match stream {
                ConsoleStream::Stdout => {
                    let _ = writeln!(std::io::stdout().lock(), "{line}");
                }
                ConsoleStream::Stderr => {
                    let _ = writeln!(std::io::stderr().lock(), "{line}");
                }
            }
        }));
    }
    state.run_init()?;
    let mut out = String::new();
    if !stream_stdout {
        for line in state.take_output() {
            out.push_str(&line);
            out.push('\n');
        }
    }
    Ok(out)
}

extern "C" fn python_run_source(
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
    match execute_python(src, file, &args_vec, stream_stdout != 0) {
        Ok(text) => {
            if !out_stdout.is_null() && stream_stdout == 0 {
                unsafe { *out_stdout = ZippOwnedBuf::from_string(text) };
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

extern "C" fn python_run_cli(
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
    let mut print_bc = false;
    let mut inline_code: Option<String> = None;
    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--bc" => {
                print_bc = true;
                idx += 1;
            }
            "-c" => {
                if let Some(code) = args.get(idx + 1) {
                    inline_code = Some(code.clone());
                    idx += 2;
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
            eprintln!("usage: zipp py [--bc] [-c <code>] <file.py> [args...]");
            return 1;
        };
        match std::fs::read_to_string(path) {
            Ok(s) => (path.clone(), s, &args[idx + 1..]),
            Err(e) => {
                eprintln!("zipp py: cannot read '{path}': {e}");
                return 1;
            }
        }
    };
    if print_bc {
        match compile_source_to_text(&src, Frontend::Python { mode: PythonMode::Module }) {
            Ok(txt) => {
                println!("{txt}");
                return 0;
            }
            Err(e) => {
                eprintln!("zipp py: {e}");
                return 1;
            }
        }
    }
    match execute_python(&src, &file, prog_args, true) {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("zipp py: {e}");
            1
        }
    }
}
