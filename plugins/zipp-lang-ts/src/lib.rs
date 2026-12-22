//! Standalone TypeScript / TSX / JSX dynamic language plugin (`zipp_lang_ts.dll` / `.so`).
//!
//! ZERO VM duplication: parses TypeScript/TSX/JSX with ZIPP's full TS grammar
//! (type stripping, `enum`, `const enum`, `namespace`, constructor parameter
//! properties, `tsconfig.json`, `experimentalDecorators`, `emitDecoratorMetadata`,
//! automatic & classic React JSX) and emits JavaScript with a source map
//! (`compile_to_js`). The host runs that as it runs a `.js` file, and its
//! module loader asks for the TypeScript files a program imports one by one.

#![allow(dead_code, unused_imports, unused_variables, unexpected_cfgs)]

use std::path::Path;
use zipp_plugin_api::abi::{
    ZippHostVtable, ZippOwnedBuf, ZippPluginKind, ZippPluginV1, ZippSlice, ZippStatus,
    ZIPP_PLUGIN_ABI_VERSION,
};

pub(crate) mod emit_js;
pub(crate) mod parse;

pub(crate) mod lang {
    pub(crate) mod ts;
}

/// Minimal shims required by `parse/` and `lang/ts/` so this plugin links with ZERO `zipp-vm` dependency.
pub(crate) mod num_parse {
    #[inline]
    pub fn parse_f64(s: &str) -> Option<f64> {
        zipp_numparse::parse_f64(s)
    }
}

pub(crate) mod vm {
    pub(crate) mod prof {
        #[derive(Clone, Copy)]
        pub enum Phase {
            Parse,
        }
        pub struct Guard;
        #[inline(always)]
        pub fn enter(_: Phase) -> Guard {
            Guard
        }
    }
    pub(crate) mod helpers_num2 {
        /// ECMAScript's `Number::toString`: an exponent from 1e21 up and
        /// below 1e-6, written with its sign (`1e+21`).
        pub fn fmt_f64(n: f64) -> String {
            let size = n.abs();
            if n == 0.0 {
                "0".to_owned()
            } else if n.is_nan() {
                "NaN".to_owned()
            } else if n.is_infinite() {
                if n.is_sign_positive() {
                    "Infinity".to_owned()
                } else {
                    "-Infinity".to_owned()
                }
            } else if size >= 1e21 {
                format!("{n:e}").replace('e', "e+")
            } else if size < 1e-6 {
                format!("{n:e}")
            } else {
                format!("{n}")
            }
        }
    }
}

pub(crate) mod heap {
    fn wtf8_decode(b: &[u8], i: usize) -> (u32, usize) {
        let b0 = b[i];
        if b0 < 0x80 {
            return (b0 as u32, 1);
        }
        if b0 < 0xE0 && i + 1 < b.len() {
            return ((((b0 & 0x1F) as u32) << 6) | ((b[i + 1] & 0x3F) as u32), 2);
        }
        if b0 < 0xF0 && i + 2 < b.len() {
            return (
                (((b0 & 0x0F) as u32) << 12)
                    | (((b[i + 1] & 0x3F) as u32) << 6)
                    | ((b[i + 2] & 0x3F) as u32),
                3,
            );
        }
        if i + 3 < b.len() {
            return (
                (((b0 & 0x07) as u32) << 18)
                    | (((b[i + 1] & 0x3F) as u32) << 12)
                    | (((b[i + 2] & 0x3F) as u32) << 6)
                    | ((b[i + 3] & 0x3F) as u32),
                4,
            );
        }
        (0xFFFD, 1)
    }

    pub fn wtf8_units_iter(b: &[u8]) -> impl Iterator<Item = u16> + '_ {
        let mut i = 0usize;
        let mut low: Option<u16> = None;
        std::iter::from_fn(move || {
            if let Some(u) = low.take() {
                return Some(u);
            }
            if i >= b.len() {
                return None;
            }
            let (cp, len) = wtf8_decode(b, i);
            i += len;
            if cp >= 0x10000 {
                let adj = cp - 0x10000;
                low = Some(0xDC00 + (adj & 0x3FF) as u16);
                Some(0xD800 + (adj >> 10) as u16)
            } else {
                Some(cp as u16)
            }
        })
    }
}

pub(crate) mod front {
    use crate::parse::parser::SyntaxError;
    use std::path::Path;

    #[derive(Debug)]
    pub struct ParseFailure {
        pub message: String,
        pub pos: Option<u32>,
    }

    impl ParseFailure {
        /// The message with its place in `src` as a stack frame of `path`,
        /// as the core reports a JavaScript file's syntax error: 1-based, the
        /// column in UTF-16 units.
        pub fn located(&self, src: &str, path: Option<&Path>) -> String {
            let Some(pos) = self.pos else {
                return self.message.clone();
            };
            let mut p = (pos as usize).min(src.len());
            while !src.is_char_boundary(p) {
                p -= 1;
            }
            let (mut line, mut col) = (1usize, 1usize);
            let mut chars = src[..p].chars().peekable();
            while let Some(c) = chars.next() {
                let crlf = c == '\r' && chars.peek() == Some(&'\n');
                if matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}') && !crlf {
                    line += 1;
                    col = 1;
                } else {
                    col += c.len_utf16();
                }
            }
            let name = path
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<anonymous>".to_owned());
            format!("{}\n    at {name}:{line}:{col}", self.message)
        }
    }

    pub fn failure(err: SyntaxError) -> ParseFailure {
        // Nesting past the parser's budget is a limit, not a syntax error.
        if err.msg.starts_with("RangeError: ") {
            return ParseFailure { message: err.msg, pos: None };
        }
        ParseFailure {
            message: format!("SyntaxError: {}", err.msg.strip_prefix("SyntaxError: ").unwrap_or(&err.msg)),
            pos: Some(err.pos),
        }
    }

    #[cfg(test)]
    pub fn parse_script(src: &str) -> Result<crate::parse::ast::Program, ParseFailure> {
        crate::lang::ts::parse_script(src, false, crate::lang::ts::TsConfig::default())
    }
}

// ---- C-ABI Plugin Descriptor ----

static TS_PLUGIN: ZippPluginV1 = ZippPluginV1 {
    abi_version: ZIPP_PLUGIN_ABI_VERSION,
    struct_size: ZippPluginV1::STRUCT_SIZE,
    kind: ZippPluginKind::Language,
    id: ZippSlice::from_static_str("typescript"),
    display_name: ZippSlice::from_static_str("TypeScript / TSX / JSX"),
    version: ZippSlice::from_static_str(env!("CARGO_PKG_VERSION")),
    description: ZippSlice::from_static_str(
        "Full TS/TSX/JSX frontend plugin (enums, namespaces, decorators, JSX) running on core VM + JIT",
    ),
    names_csv: ZippSlice::from_static_str("typescript,ts,tsx,jsx"),
    extensions_csv: ZippSlice::from_static_str("ts,mts,cts,tsx,jsx"),
    shebang_match: Some(ts_shebang),
    compile_to_zbc: Some(ts_compile_to_zbc),
    compile_to_js: Some(ts_compile_to_js),
    attach_vm: None,
    // The host runs `compile_to_js`'s text itself: only it can link modules.
    run_source: None,
    run_cli: None,
};

#[no_mangle]
pub extern "C" fn zipp_plugin_entry(abi_version: u32) -> *const ZippPluginV1 {
    if abi_version != ZIPP_PLUGIN_ABI_VERSION {
        return std::ptr::null();
    }
    &TS_PLUGIN
}

extern "C" fn ts_shebang(cmd_ptr: *const u8, cmd_len: usize) -> u8 {
    let cmd = unsafe {
        if cmd_ptr.is_null() || cmd_len == 0 {
            ""
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(cmd_ptr, cmd_len)).unwrap_or("")
        }
    };
    if matches!(cmd, "ts-node" | "tsx" | "ts-node-esm") {
        1
    } else {
        0
    }
}

/// The JavaScript of the TypeScript (or JSX) file `file`, and whether it is a
/// module. A `.mts` file is one and a `.cts` file is not; any other is a script
/// unless it does not parse as one, as tsc decides: a top-level `import`,
/// `export` or `await` is a syntax error in a script, while an `export` inside
/// a `namespace` is the namespace's own.
fn lower_ts_to_js(src: &str, file: Option<&Path>) -> Result<(String, bool), String> {
    use parse::ast::Goal;
    let config = match file {
        Some(p) => lang::ts::config::config_for(p),
        None => lang::ts::TsConfig::default(),
    };
    let ext = file.and_then(Path::extension).and_then(|e| e.to_str()).unwrap_or("");
    let ast = match ext {
        "mts" => lang::ts::parse_module(src, config),
        "cts" => lang::ts::parse_script(src, true, config),
        _ if lang::ts::jsx_needs_module(&config) => lang::ts::parse_module(src, config),
        _ => match lang::ts::parse_script(src, true, config) {
            Ok(ast) => Ok(ast),
            Err(script) => lang::ts::parse_module(src, config)
                .map_err(|module| if lang::ts::looks_like_module(src) { module } else { script }),
        },
    }
    .map_err(|f| f.located(src, file))?;
    let name = file.map(|p| p.display().to_string()).unwrap_or_default();
    Ok((emit_js::emit_program(&ast, src, &name), ast.goal == Goal::Module))
}

extern "C" fn ts_compile_to_js(
    _host: *const ZippHostVtable,
    src_ptr: *const u8,
    src_len: usize,
    file_ptr: *const u8,
    file_len: usize,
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
                        *out_err = ZippOwnedBuf::from_string(format!("UTF-8 error: {e}"));
                    }
                    return ZippStatus::CompileError as i32;
                }
            }
        }
    };
    let file_path = unsafe {
        if file_ptr.is_null() || file_len == 0 {
            None
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(file_ptr, file_len))
                .ok()
                .map(Path::new)
        }
    };
    match lower_ts_to_js(src, file_path) {
        Ok((js, _)) => {
            if !out_js.is_null() {
                unsafe { *out_js = ZippOwnedBuf::from_string(js) };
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

extern "C" fn ts_compile_to_zbc(
    host: *const ZippHostVtable,
    src_ptr: *const u8,
    src_len: usize,
    file_ptr: *const u8,
    file_len: usize,
    out_zbc: *mut ZippOwnedBuf,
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
                        *out_err = ZippOwnedBuf::from_string(format!("UTF-8 error: {e}"));
                    }
                    return ZippStatus::CompileError as i32;
                }
            }
        }
    };
    let file_path = unsafe {
        if file_ptr.is_null() || file_len == 0 {
            None
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(file_ptr, file_len))
                .ok()
                .map(Path::new)
        }
    };
    let (js, is_module) = match lower_ts_to_js(src, file_path) {
        Ok(r) => r,
        Err(e) => {
            if !out_err.is_null() {
                unsafe { *out_err = ZippOwnedBuf::from_string(e) };
            }
            return ZippStatus::CompileError as i32;
        }
    };
    let host = unsafe { &*host };
    (host.compile_js_to_zbc)(js.as_ptr(), js.len(), is_module as u8, out_zbc, out_err)
}
