//! Modular Lua language plugin for ZIPP (`zipp_lang_lua.dll` / `.so`).
//!
//! Demonstrates ZIPP's C-ABI plugin architecture with ZERO VM duplication:
//! - Depends ONLY on `zipp-plugin-api` (zero dependency on `zipp-vm`!).
//! - Lexes and parses Lua (local/global variables, functions, closures, tables,
//!   1-based indexing, `#len`, `..` concat, numeric & generic `for`, `while`,
//!   `repeat..until`, `if/elseif/else`, `math`/`string`/`table`/`print`).
//! - Lowers into clean ES2025 + compact Lua runtime prelude, compiles to ZIPP
//!   register bytecode (`ZBC`) via `host.compile_js_to_zbc`, and runs natively
//!   on core `zipp.exe`'s VM + x86-64 JIT via `host.run_zbc_program`.

use std::ffi::c_void;
use zipp_plugin_api::abi::{
    ZippHostVtable, ZippOwnedBuf, ZippPluginKind, ZippPluginV1, ZippSlice, ZippStatus,
    ZIPP_PLUGIN_ABI_VERSION,
};

mod compiler;

static LUA_PLUGIN: ZippPluginV1 = ZippPluginV1 {
    abi_version: ZIPP_PLUGIN_ABI_VERSION,
    struct_size: ZippPluginV1::STRUCT_SIZE,
    kind: ZippPluginKind::Language,
    id: ZippSlice::from_static_str("lua"),
    display_name: ZippSlice::from_static_str("Lua 5.4 (ZIPP Plugin)"),
    version: ZippSlice::from_static_str(env!("CARGO_PKG_VERSION")),
    description: ZippSlice::from_static_str(
        "Standalone Lua frontend plugin compiling directly onto ZIPP's VM + JIT",
    ),
    names_csv: ZippSlice::from_static_str("lua,lua5.4"),
    extensions_csv: ZippSlice::from_static_str("lua"),
    shebang_match: Some(lua_shebang),
    compile_to_zbc: Some(lua_compile_to_zbc),
    compile_to_js: Some(lua_compile_to_js),
    attach_vm: None,
    run_source: Some(lua_run_source),
    run_cli: None,
};

#[no_mangle]
pub extern "C" fn zipp_plugin_entry(abi_version: u32) -> *const ZippPluginV1 {
    if abi_version != ZIPP_PLUGIN_ABI_VERSION {
        return std::ptr::null();
    }
    &LUA_PLUGIN
}

extern "C" fn lua_shebang(cmd_ptr: *const u8, cmd_len: usize) -> u8 {
    let cmd = unsafe {
        if cmd_ptr.is_null() || cmd_len == 0 {
            ""
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(cmd_ptr, cmd_len)).unwrap_or("")
        }
    };
    if cmd == "lua" || cmd.starts_with("lua5") || cmd == "luajit" {
        1
    } else {
        0
    }
}

extern "C" fn lua_compile_to_js(
    _host: *const ZippHostVtable,
    src_ptr: *const u8,
    src_len: usize,
    _file_ptr: *const u8,
    _file_len: usize,
    out_js: *mut ZippOwnedBuf,
    out_err: *mut ZippOwnedBuf,
) -> i32 {
    let src = unsafe {
        if src_ptr.is_null() || src_len == 0 {
            ""
        } else {
            match std::str::from_utf8(std::slice::from_raw_parts(src_ptr, src_len)) {
                Ok(s) => s,
                Err(e) => {
                    if !out_err.is_null() {
                        *out_err = ZippOwnedBuf::from_string(format!("Lua UTF-8 error: {e}"));
                    }
                    return ZippStatus::CompileError as i32;
                }
            }
        }
    };
    match compiler::compile_lua_to_js(src) {
        Ok(js) => {
            if !out_js.is_null() {
                unsafe { *out_js = ZippOwnedBuf::from_string(js) };
            }
            ZippStatus::Ok as i32
        }
        Err(e) => {
            if !out_err.is_null() {
                unsafe { *out_err = ZippOwnedBuf::from_string(format!("Lua syntax error: {e}")) };
            }
            ZippStatus::CompileError as i32
        }
    }
}

extern "C" fn lua_compile_to_zbc(
    host: *const ZippHostVtable,
    src_ptr: *const u8,
    src_len: usize,
    file_ptr: *const u8,
    file_len: usize,
    out_zbc: *mut ZippOwnedBuf,
    out_err: *mut ZippOwnedBuf,
) -> i32 {
    let mut js_buf = ZippOwnedBuf::empty();
    let st = lua_compile_to_js(host, src_ptr, src_len, file_ptr, file_len, &mut js_buf, out_err);
    if st != ZippStatus::Ok as i32 {
        return st;
    }
    let js = js_buf.to_vec_and_free();
    let host = unsafe { &*host };
    (host.compile_js_to_zbc)(js.as_ptr(), js.len(), 0, out_zbc, out_err)
}

extern "C" fn lua_run_source(
    host: *const ZippHostVtable,
    src_ptr: *const u8,
    src_len: usize,
    file_ptr: *const u8,
    file_len: usize,
    _argc: u32,
    _argv: *const ZippSlice,
    stream_stdout: u8,
    out_stdout: *mut ZippOwnedBuf,
    out_err: *mut ZippOwnedBuf,
) -> i32 {
    let mut zbc_buf = ZippOwnedBuf::empty();
    let st = lua_compile_to_zbc(
        host,
        src_ptr,
        src_len,
        file_ptr,
        file_len,
        &mut zbc_buf,
        out_err,
    );
    if st != ZippStatus::Ok as i32 {
        return st;
    }
    let zbc = zbc_buf.to_vec_and_free();
    let host = unsafe { &*host };
    (host.run_zbc_program)(
        zbc.as_ptr(),
        zbc.len(),
        std::ptr::null(),
        0,
        stream_stdout,
        out_stdout,
        out_err,
    )
}

#[allow(dead_code)]
fn _keep_c_void(_: *mut c_void) {}
