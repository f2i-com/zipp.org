//! Lua 5.4 for ZIPP (`zipp_lang_lua.dll` / `.so`), as a plugin that links no
//! part of the engine.
//!
//! A chunk is parsed ([`parser`]), looked over for what can be known before it
//! runs ([`infer`]) and written as JavaScript ([`emit`]) that the engine
//! compiles like any other. The parts of Lua that JavaScript has no operator
//! for are in `runtime/`, in JavaScript too; files, local time and `load` are
//! in [`natives`]. `docs/LANGUAGES.md` lists what is not supported.

use zipp_plugin_api::abi::{
    ZippHostVtable, ZippOwnedBuf, ZippPluginKind, ZippPluginV1, ZippSlice, ZippStatus, ZIPP_PLUGIN_ABI_VERSION,
};

mod ast;
mod emit;
mod infer;
mod lexer;
mod natives;
mod parser;

static RUNTIME: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lua_runtime.zlz1"));

static LUA_PLUGIN: ZippPluginV1 = ZippPluginV1 {
    abi_version: ZIPP_PLUGIN_ABI_VERSION,
    struct_size: ZippPluginV1::STRUCT_SIZE,
    kind: ZippPluginKind::Language,
    id: ZippSlice::from_static_str("lua"),
    display_name: ZippSlice::from_static_str("Lua 5.4 (ZIPP Plugin)"),
    version: ZippSlice::from_static_str(env!("CARGO_PKG_VERSION")),
    description: ZippSlice::from_static_str("Lua 5.4 language and standard library on ZIPP's VM + JIT"),
    names_csv: ZippSlice::from_static_str("lua,lua5.4"),
    extensions_csv: ZippSlice::from_static_str("lua"),
    shebang_match: Some(lua_shebang),
    compile_to_zbc: Some(lua_compile_to_zbc),
    compile_to_js: Some(lua_compile_to_js),
    attach_vm: None,
    run_source: Some(lua_run_source),
    run_cli: Some(lua_run_cli),
};

#[no_mangle]
pub extern "C" fn zipp_plugin_entry(abi_version: u32) -> *const ZippPluginV1 {
    if abi_version != ZIPP_PLUGIN_ABI_VERSION {
        return std::ptr::null();
    }
    &LUA_PLUGIN
}

/// A chunk to compile.
pub(crate) struct Request<'a> {
    pub src: &'a [u8],
    /// As messages show it.
    pub name: &'a [u8],
    /// The first number for its positions.
    pub base: u64,
    pub coroutines: bool,
    /// Nothing has run yet that could have changed the library.
    pub closed: bool,
}

/// The JavaScript for a chunk, or `name:line: message`.
pub(crate) fn compile_chunk(r: Request) -> Result<String, Vec<u8>> {
    let compile = || {
        let mut chunk = parser::parse(r.src)?;
        let facts = infer::infer(&mut chunk, r.closed);
        let options = emit::Options { base: r.base, coroutines: r.coroutines };
        emit::emit(&chunk, &facts, &options, r.name)
    };
    // The tree of a long expression is deep, and is walked by recursion.
    let result = if r.src.len() < 4000 {
        compile()
    } else {
        std::thread::scope(|s| {
            let thread = std::thread::Builder::new().stack_size(256 << 20).spawn_scoped(s, compile);
            match thread {
                Ok(t) => t.join().unwrap_or_else(|_| Err(lexer::LexError { line: 0, msg: "compiler failure".into() })),
                Err(e) => Err(lexer::LexError { line: 0, msg: format!("not enough memory to compile: {e}") }),
            }
        })
    };
    result.map_err(|e| {
        let mut m = r.name.to_vec();
        m.extend_from_slice(format!(":{}: {}", e.line, e.msg).as_bytes());
        m
    })
}

/// Whether the program uses coroutines: then functions are written so that
/// they can be suspended. Files it names in `require` count as part of it.
fn uses_coroutines(src: &[u8], seen: &mut Vec<String>) -> bool {
    let find = |at: usize, what: &[u8]| src[at..].windows(what.len()).position(|w| w == what).map(|i| at + i);
    if find(0, b"coroutine").is_some() {
        return true;
    }
    for word in [&b"require"[..], b"dofile", b"loadfile"] {
        let mut at = 0;
        while let Some(i) = find(at, word) {
            at = i + word.len();
            let mut k = at;
            while src.get(k).is_some_and(|c| b" \t(".contains(c)) {
                k += 1;
            }
            let Some(&quote) = src.get(k).filter(|c| b"\"'".contains(c)) else { continue };
            let Some(len) = src[k + 1..].iter().position(|&c| c == quote) else { continue };
            let Ok(name) = std::str::from_utf8(&src[k + 1..k + 1 + len]) else { continue };
            let files = if word == b"require" {
                let base = name.replace('.', "/");
                vec![format!("./{base}.lua"), format!("./{base}/init.lua")]
            } else {
                vec![name.to_owned()]
            };
            for f in files {
                if seen.len() < 1000 && !seen.contains(&f) {
                    seen.push(f.clone());
                    if std::fs::read(&f).is_ok_and(|b| uses_coroutines(&b, seen)) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// The JavaScript for a program's main chunk.
fn main_chunk(src: &[u8], file: &str, coroutines: bool) -> Result<String, String> {
    let src = src.strip_prefix(b"\xef\xbb\xbf").unwrap_or(src);
    // A first line that starts with "#" is for the system.
    let line = src.iter().position(|&c| c == b'\n').unwrap_or(src.len());
    let src = if src.first() == Some(&b'#') { &src[line..] } else { src };
    let request = Request { src, name: file.as_bytes(), base: 0, coroutines, closed: true };
    compile_chunk(request).map_err(|m| String::from_utf8_lossy(&m).into_owned())
}

fn unpack(data: &[u8]) -> Result<Vec<u8>, String> {
    zipp_plugin_api::lz::decompress(data).map_err(|_| "zipp lua: damaged plugin".to_owned())
}

/// The whole program as JavaScript: the runtime and `$start_program(main)`.
fn program(main: &str) -> Result<String, String> {
    let mut js = String::from_utf8(unpack(RUNTIME)?).map_err(|_| "zipp lua: damaged plugin".to_owned())?;
    js.push_str("$start_program(");
    js.push_str(main);
    js.push_str(");\n");
    Ok(js)
}

/// The runtime as bytecode. It asks for the main chunk when it starts.
#[cfg(feature = "precompile-runtime")]
fn runtime(_: &ZippHostVtable) -> Result<Vec<u8>, String> {
    unpack(include_bytes!(concat!(env!("OUT_DIR"), "/lua_runtime.zbc.zlz1")))
}

#[cfg(not(feature = "precompile-runtime"))]
fn runtime(host: &ZippHostVtable) -> Result<Vec<u8>, String> {
    to_zbc(host, &program("")?)
}

fn to_zbc(host: &ZippHostVtable, js: &str) -> Result<Vec<u8>, String> {
    let (mut zbc, mut err) = (ZippOwnedBuf::empty(), ZippOwnedBuf::empty());
    if (host.compile_js_to_zbc)(js.as_ptr(), js.len(), 0, &mut zbc, &mut err) != ZippStatus::Ok as i32 {
        return Err(err.to_string_and_free());
    }
    Ok(zbc.to_vec_and_free())
}

/// Runs a program. `args` is the script and what follows it.
fn run(host: &ZippHostVtable, src: &[u8], args: Vec<String>, stream: bool) -> Result<(natives::Outcome, String), String> {
    let coroutines = uses_coroutines(src, &mut Vec::new());
    let main = main_chunk(src, &args[0], coroutines)?;
    let zbc = runtime(host)?;
    let state = natives::State::new(args, coroutines, main);
    let decl = state.decl();
    let (mut out, mut err) = (ZippOwnedBuf::empty(), ZippOwnedBuf::empty());
    let rc = (host.run_zbc_program)(zbc.as_ptr(), zbc.len(), &decl, 1, stream as u8, &mut out, &mut err);
    let text = out.to_string_and_free();
    if rc != ZippStatus::Ok as i32 {
        return Err(err.to_string_and_free());
    }
    let outcome = state.outcome.take();
    Ok((outcome.unwrap_or_default(), text))
}

/// # Safety
/// `ptr` must be null or valid for `len` bytes.
unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(ptr, len)
    }
}

/// # Safety
/// `argv` must be null or valid for `argc` slices.
unsafe fn strings(argc: u32, argv: *const ZippSlice) -> Vec<String> {
    if argv.is_null() || argc == 0 {
        return Vec::new();
    }
    std::slice::from_raw_parts(argv, argc as usize).iter().map(|s| s.as_str().to_owned()).collect()
}

fn give(out: *mut ZippOwnedBuf, b: Vec<u8>) {
    if !out.is_null() {
        unsafe { *out = ZippOwnedBuf::from_vec(b) };
    }
}

extern "C" fn lua_shebang(cmd_ptr: *const u8, cmd_len: usize) -> u8 {
    let cmd = unsafe { bytes(cmd_ptr, cmd_len) };
    (cmd == b"lua" || cmd.starts_with(b"lua5") || cmd == b"luajit") as u8
}

extern "C" fn lua_compile_to_js(
    _host: *const ZippHostVtable,
    src_ptr: *const u8,
    src_len: usize,
    file_ptr: *const u8,
    file_len: usize,
    out_js: *mut ZippOwnedBuf,
    out_err: *mut ZippOwnedBuf,
) -> i32 {
    let src = unsafe { bytes(src_ptr, src_len) };
    let file = String::from_utf8_lossy(unsafe { bytes(file_ptr, file_len) });
    match main_chunk(src, &file, uses_coroutines(src, &mut Vec::new())).and_then(|main| program(&main)) {
        Ok(js) => {
            give(out_js, js.into_bytes());
            ZippStatus::Ok as i32
        }
        Err(e) => {
            give(out_err, e.into_bytes());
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
    let mut js = ZippOwnedBuf::empty();
    let status = lua_compile_to_js(host, src_ptr, src_len, file_ptr, file_len, &mut js, out_err);
    if status != ZippStatus::Ok as i32 {
        return status;
    }
    match to_zbc(unsafe { &*host }, &js.to_string_and_free()) {
        Ok(zbc) => {
            give(out_zbc, zbc);
            ZippStatus::Ok as i32
        }
        Err(e) => {
            give(out_err, e.into_bytes());
            ZippStatus::CompileError as i32
        }
    }
}

extern "C" fn lua_run_source(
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
    let mut args = unsafe { strings(argc, argv) };
    args.insert(0, String::from_utf8_lossy(unsafe { bytes(file_ptr, file_len) }).into_owned());
    let (status, message) = match run(unsafe { &*host }, unsafe { bytes(src_ptr, src_len) }, args, stream_stdout != 0) {
        Ok((outcome, text)) => {
            give(out_stdout, text.into_bytes());
            match outcome {
                natives::Outcome { code: 0, .. } => return ZippStatus::Ok as i32,
                natives::Outcome { message: Some(m), .. } => (ZippStatus::RuntimeError, m),
                natives::Outcome { code, .. } => (ZippStatus::RuntimeError, format!("exit status {code}")),
            }
        }
        Err(e) => (ZippStatus::CompileError, e),
    };
    give(out_err, message.into_bytes());
    status as i32
}

const USAGE: &str = "usage: zipp lua [-e code] [--js] [-] [script [args...]]";

extern "C" fn lua_run_cli(host: *const ZippHostVtable, argc: u32, argv: *const ZippSlice) -> i32 {
    let args = unsafe { strings(argc, argv) };
    let host = unsafe { &*host };
    if !host.is_compatible() {
        eprintln!("zipp lua: plugin host ABI mismatch");
        return 1;
    }
    let mut i = 0;
    let mut show = false;
    let mut version = false;
    let mut code = None;
    while let Some(a) = args.get(i) {
        match a.as_str() {
            "--js" => show = true,
            "-e" if i + 1 < args.len() => {
                i += 1;
                code = Some(args[i].clone().into_bytes());
            }
            "-v" => {
                version = true;
                println!("Lua 5.4 (ZIPP {})", env!("CARGO_PKG_VERSION"));
            }
            "--" => {
                i += 1;
                break;
            }
            a if a.starts_with('-') && a != "-" => {
                eprintln!("zipp lua: unrecognized option '{a}'\n{USAGE}");
                return 1;
            }
            _ => break,
        }
        i += 1;
    }
    let (src, args) = match code {
        Some(c) => (c, [vec!["(command line)".to_owned()], args[i..].to_vec()].concat()),
        None => {
            let Some(path) = args.get(i) else {
                if version {
                    return 0;
                }
                eprintln!("{USAGE}");
                return 1;
            };
            let src = if path == "-" {
                let mut b = Vec::new();
                std::io::Read::read_to_end(&mut std::io::stdin(), &mut b).map(|_| b)
            } else {
                std::fs::read(path)
            };
            match src {
                Ok(b) => (b, args[i..].to_vec()),
                Err(e) => {
                    eprintln!("lua: cannot open {path}: {e}");
                    return 1;
                }
            }
        }
    };
    if show {
        return match main_chunk(&src, &args[0], uses_coroutines(&src, &mut Vec::new())) {
            Ok(js) => {
                println!("{js}");
                0
            }
            Err(e) => {
                eprintln!("lua: {e}");
                1
            }
        };
    }
    match run(host, &src, args, true) {
        Ok((outcome, _)) => {
            if let Some(m) = outcome.message {
                eprintln!("lua: {m}");
            }
            outcome.code
        }
        Err(e) => {
            eprintln!("lua: {e}");
            1
        }
    }
}
