//! Modular Node.js compatibility runtime plugin (`zipp_plugin_node.dll`).
//!
//! Zero VM duplication: attaches Node.js globals (`process`, `Buffer`, `URL`,
//! `URLSearchParams`, `EventTarget`, `AbortController`, `structuredClone`,
//! `queueMicrotask`, `setTimeout`/`clearTimeout`/`setInterval`, `require`,
//! `module`, `exports`, `__filename`, `__dirname`, and `node:fs`, `node:path`,
//! `node:os`, `node:events`, `node:util`, `node:buffer`, `node:crypto`,
//! `node:assert`, `node:stream`, `node:url`, `node:tty`, `node:string_decoder`,
//! `node:readline`, `node:module`) directly onto the core ZIPP VM + JIT via
//! [`ZippHostVtable`]. All embedded polyfill JS is ZLZ1-compressed.

use std::cell::RefCell;
use std::ffi::c_void;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Instant, UNIX_EPOCH};

use zipp_plugin_api::abi::{
    zipp_val_as_f64, zipp_val_bool, zipp_val_f64, zipp_val_is_null, ZippHostVtable, ZippNativeDecl,
    ZippOwnedBuf, ZippPluginKind, ZippPluginV1, ZippSlice, ZippStatus, ZippVal,
    ZIPP_PLUGIN_ABI_VERSION, ZIPP_VAL_NULL, ZIPP_VAL_UNDEFINED,
};

include!(concat!(env!("OUT_DIR"), "/node_parts.rs"));

thread_local! {
    static CURRENT_ARGV: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static LIVE_OUTPUT: RefCell<bool> = const { RefCell::new(true) };
    static PARTIAL_OUT: RefCell<[String; 2]> = const { RefCell::new([String::new(), String::new()]) };
}

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

const OP_WRITE: i32 = 1;
const OP_ENV: i32 = 2;
const OP_ARGV: i32 = 3;
const OP_CWD: i32 = 4;
const OP_EXIT: i32 = 5;
const OP_HRTIME: i32 = 6;
const OP_ISATTY: i32 = 7;
const OP_LOAD: i32 = 8;
const OP_READ_FILE: i32 = 9;
const OP_RESOLVE: i32 = 10;
const OP_FORMAT: i32 = 11;
const OP_FS: i32 = 12;
const OP_READ_STDIN: i32 = 13;
const OP_FLUSH: i32 = 14;
const OP_META: i32 = 15;

unsafe fn to_str(host: &ZippHostVtable, vm: *mut c_void, v: ZippVal) -> Result<String, ()> {
    let mut buf = ZippOwnedBuf::empty();
    let rc = (host.vm_to_string)(vm, v, &mut buf);
    if rc != 0 {
        return Err(());
    }
    Ok(buf.to_string_and_free())
}

unsafe fn to_latin1(host: &ZippHostVtable, vm: *mut c_void, v: ZippVal) -> Result<Vec<u8>, ()> {
    let mut buf = ZippOwnedBuf::empty();
    let rc = (host.vm_str_to_latin1)(vm, v, &mut buf);
    if rc == 0 {
        return Ok(buf.to_vec_and_free());
    }
    Ok(to_str(host, vm, v)?.into_bytes())
}

unsafe fn alloc_str(host: &ZippHostVtable, vm: *mut c_void, s: &str) -> ZippVal {
    (host.vm_alloc_str)(vm, s.as_ptr(), s.len())
}

unsafe fn throw_msg(host: &ZippHostVtable, vm: *mut c_void, msg: &str) -> i32 {
    (host.vm_throw_error)(vm, msg.as_ptr(), msg.len());
    ZippStatus::RuntimeError as i32
}

fn io_err_msg(e: &std::io::Error, syscall: &str, path: &str) -> String {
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
    format!("Error: {code}: {what}, {syscall} '{path}'")
}

fn strip_verbatim(p: &Path) -> String {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => rest.to_string(),
        _ => s.into_owned(),
    }
}

fn decompress_part(name: &str) -> Option<String> {
    let (_, zbytes) = COMPRESSED_PARTS.iter().find(|(n, _)| *n == name)?;
    let raw = zipp_plugin_api::lz::decompress(zbytes).ok()?;
    String::from_utf8(raw).ok()
}

fn probe_cjs_path(base: &Path) -> Option<PathBuf> {
    if base.is_file() {
        return Some(base.to_path_buf());
    }
    let s = base.as_os_str();
    for ext in [".js", ".cjs", ".json", ".mjs", ".ts"] {
        let mut cand = s.to_os_string();
        cand.push(ext);
        let p = PathBuf::from(cand);
        if p.is_file() {
            return Some(p);
        }
    }
    if base.is_dir() {
        let pkg = base.join("package.json");
        if pkg.is_file() {
            if let Ok(txt) = std::fs::read_to_string(&pkg) {
                if let Some(main) = extract_json_string(&txt, "main") {
                    if let Some(found) = probe_cjs_path(&base.join(main)) {
                        return Some(found);
                    }
                }
            }
        }
        for idx in ["index.js", "index.cjs", "index.json"] {
            let p = base.join(idx);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn extract_json_string(src: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = src.find(&needle)? + needle.len();
    let rest = src[pos..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn is_bare_spec(spec: &str) -> bool {
    let b = spec.as_bytes();
    !(spec.is_empty()
        || spec.starts_with("./")
        || spec.starts_with("../")
        || spec.starts_with(".\\")
        || spec.starts_with("..\\")
        || spec == "."
        || spec == ".."
        || b[0] == b'/'
        || b[0] == b'\\'
        || b[0] == b'#'
        || spec.contains(':'))
}

fn resolve_cjs(spec: &str, dir: &Path) -> Option<PathBuf> {
    if is_bare_spec(spec) {
        let mut cur = Some(dir);
        while let Some(d) = cur {
            let candidate = d.join("node_modules").join(spec);
            if let Some(found) = probe_cjs_path(&candidate) {
                return Some(found);
            }
            cur = d.parent();
        }
        None
    } else {
        probe_cjs_path(&dir.join(spec))
    }
}

fn detect_format(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "cjs" => "commonjs",
        "mjs" => "module",
        "json" => "json",
        _ => "commonjs",
    }
}

extern "C" fn node_host_op(
    host_ptr: *const ZippHostVtable,
    vm: *mut c_void,
    _user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host_ptr;
        let args = if argc == 0 || argv.is_null() {
            &[]
        } else {
            std::slice::from_raw_parts(argv, argc as usize)
        };
        let arg = |i: usize| args.get(i).copied().unwrap_or(ZIPP_VAL_UNDEFINED);
        let op = zipp_val_as_f64(arg(0)).unwrap_or(0.0) as i32;

        let result: Result<ZippVal, String> = (|| match op {
            OP_WRITE => {
                let to_stderr = zipp_val_as_f64(arg(1)).unwrap_or(1.0) == 2.0;
                let text = to_str(host, vm, arg(2)).unwrap_or_default();
                let live = LIVE_OUTPUT.with(|b| *b.borrow());
                if live {
                    if to_stderr {
                        let mut e = std::io::stderr().lock();
                        let _ = e.write_all(text.as_bytes()).and_then(|_| e.flush());
                    } else {
                        let mut o = std::io::stdout().lock();
                        let _ = o.write_all(text.as_bytes()).and_then(|_| o.flush());
                    }
                } else {
                    let idx = to_stderr as usize;
                    PARTIAL_OUT.with(|cell| {
                        let mut arr = cell.borrow_mut();
                        let mut buf = std::mem::take(&mut arr[idx]);
                        buf.push_str(&text);
                        let mut rest = buf.as_str();
                        while let Some(n) = rest.find('\n') {
                            let line = rest[..n].strip_suffix('\r').unwrap_or(&rest[..n]);
                            if to_stderr {
                                (host.vm_write_stderr)(vm, line.as_ptr(), line.len());
                            } else {
                                (host.vm_write_stdout)(vm, line.as_ptr(), line.len());
                            }
                            rest = &rest[n + 1..];
                        }
                        arr[idx] = rest.to_string();
                    });
                }
                Ok(zipp_val_bool(true))
            }
            OP_FLUSH => {
                PARTIAL_OUT.with(|cell| {
                    let mut arr = cell.borrow_mut();
                    for i in 0..2 {
                        let rest = std::mem::take(&mut arr[i]);
                        if !rest.is_empty() {
                            if i == 1 {
                                (host.vm_write_stderr)(vm, rest.as_ptr(), rest.len());
                            } else {
                                (host.vm_write_stdout)(vm, rest.as_ptr(), rest.len());
                            }
                        }
                    }
                });
                Ok(ZIPP_VAL_UNDEFINED)
            }
            OP_ENV => {
                let obj = (host.vm_alloc_object)(vm);
                for (k, v) in std::env::vars_os() {
                    let (Some(k), Some(v)) = (k.to_str(), v.to_str()) else {
                        continue;
                    };
                    let val = alloc_str(host, vm, v);
                    (host.vm_set_prop)(vm, obj, k.as_ptr(), k.len(), val);
                }
                Ok(obj)
            }
            OP_ARGV => {
                let items: Vec<ZippVal> = CURRENT_ARGV.with(|a| {
                    a.borrow()
                        .iter()
                        .map(|s| alloc_str(host, vm, s))
                        .collect()
                });
                Ok((host.vm_alloc_array)(vm, items.as_ptr(), items.len()))
            }
            OP_CWD => {
                let cwd = std::env::current_dir()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Ok(alloc_str(host, vm, &cwd))
            }
            OP_EXIT => {
                let code = zipp_val_as_f64(arg(1)).unwrap_or(0.0);
                let code = if code.is_finite() { code as i32 } else { 0 };
                let _ = std::io::stdout().flush();
                let _ = std::io::stderr().flush();
                std::process::exit(code);
            }
            OP_HRTIME => {
                let d = Instant::now().saturating_duration_since(epoch());
                let vals = [
                    zipp_val_f64(d.as_secs() as f64),
                    zipp_val_f64(d.subsec_nanos() as f64),
                ];
                Ok((host.vm_alloc_array)(vm, vals.as_ptr(), vals.len()))
            }
            OP_ISATTY => {
                let fd = zipp_val_as_f64(arg(1)).unwrap_or(-1.0) as i64;
                let tty = match fd {
                    0 => std::io::stdin().is_terminal(),
                    1 => std::io::stdout().is_terminal(),
                    2 => std::io::stderr().is_terminal(),
                    _ => false,
                };
                Ok(zipp_val_bool(tty))
            }
            OP_LOAD => {
                let name = to_str(host, vm, arg(1)).unwrap_or_default();
                let Some(src) = decompress_part(&name) else {
                    return Err(format!("Error: no such part of Node's globals: {name}"));
                };
                let mut val = ZIPP_VAL_UNDEFINED;
                let rc = (host.vm_eval_js)(vm, src.as_ptr(), src.len(), &mut val);
                if rc != 0 {
                    return Err(format!("Error evaluating Node runtime part '{name}'"));
                }
                Ok(val)
            }
            OP_READ_FILE => {
                let path = to_str(host, vm, arg(1)).unwrap_or_default();
                let as_text = (host.vm_truthy)(vm, arg(2)) != 0;
                let bytes = std::fs::read(&path).map_err(|e| io_err_msg(&e, "open", &path))?;
                if as_text {
                    let text = String::from_utf8(bytes)
                        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                    Ok(alloc_str(host, vm, &text))
                } else {
                    Ok((host.vm_alloc_latin1)(vm, bytes.as_ptr(), bytes.len()))
                }
            }
            OP_RESOLVE => {
                let spec = to_str(host, vm, arg(1)).unwrap_or_default();
                let dir = to_str(host, vm, arg(2)).unwrap_or_default();
                match resolve_cjs(&spec, Path::new(&dir)) {
                    Some(found) => {
                        let real = std::fs::canonicalize(&found).unwrap_or(found);
                        Ok(alloc_str(host, vm, &strip_verbatim(&real)))
                    }
                    None => Ok(ZIPP_VAL_NULL),
                }
            }
            OP_FORMAT => {
                let path = to_str(host, vm, arg(1)).unwrap_or_default();
                Ok(alloc_str(host, vm, detect_format(Path::new(&path))))
            }
            OP_READ_STDIN => {
                let max = zipp_val_as_f64(arg(1)).unwrap_or(-1.0);
                let raw_bytes = (host.vm_truthy)(vm, arg(2)) != 0;
                let mut stdin = std::io::stdin().lock();
                let mut bytes = Vec::new();
                if max < 0.0 {
                    stdin
                        .read_to_end(&mut bytes)
                        .map_err(|e| io_err_msg(&e, "read", "<stdin>"))?;
                } else {
                    bytes.resize((max as usize).clamp(1, 1 << 20), 0);
                    let n = stdin
                        .read(&mut bytes)
                        .map_err(|e| io_err_msg(&e, "read", "<stdin>"))?;
                    if n == 0 {
                        return Ok(ZIPP_VAL_NULL);
                    }
                    bytes.truncate(n);
                }
                if raw_bytes {
                    Ok((host.vm_alloc_latin1)(vm, bytes.as_ptr(), bytes.len()))
                } else {
                    let text = String::from_utf8(bytes)
                        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                    Ok(alloc_str(host, vm, &text))
                }
            }
            OP_FS => {
                let fop = to_str(host, vm, arg(1)).unwrap_or_default();
                let path = to_str(host, vm, arg(2)).unwrap_or_default();
                let p = Path::new(&path);
                match fop.as_str() {
                    "stat" | "lstat" => {
                        let meta = if fop == "lstat" {
                            std::fs::symlink_metadata(p)
                        } else {
                            std::fs::metadata(p)
                        };
                        match meta {
                            Ok(m) => {
                                let obj = (host.vm_alloc_object)(vm);
                                let kind = if m.is_dir() {
                                    "dir"
                                } else if m.file_type().is_symlink() {
                                    "link"
                                } else {
                                    "file"
                                };
                                let kv = alloc_str(host, vm, kind);
                                (host.vm_set_prop)(vm, obj, b"kind".as_ptr(), 4, kv);
                                (host.vm_set_prop)(
                                    vm,
                                    obj,
                                    b"size".as_ptr(),
                                    4,
                                    zipp_val_f64(m.len() as f64),
                                );
                                let ms = |t: std::io::Result<std::time::SystemTime>| {
                                    t.ok()
                                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                                        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
                                };
                                (host.vm_set_prop)(
                                    vm,
                                    obj,
                                    b"mtimeMs".as_ptr(),
                                    7,
                                    zipp_val_f64(ms(m.modified())),
                                );
                                (host.vm_set_prop)(
                                    vm,
                                    obj,
                                    b"atimeMs".as_ptr(),
                                    7,
                                    zipp_val_f64(ms(m.accessed())),
                                );
                                (host.vm_set_prop)(
                                    vm,
                                    obj,
                                    b"birthtimeMs".as_ptr(),
                                    11,
                                    zipp_val_f64(ms(m.created())),
                                );
                                (host.vm_set_prop)(
                                    vm,
                                    obj,
                                    b"readonly".as_ptr(),
                                    8,
                                    zipp_val_bool(m.permissions().readonly()),
                                );
                                Ok(obj)
                            }
                            Err(_) if (host.vm_truthy)(vm, arg(3)) != 0 => Ok(ZIPP_VAL_UNDEFINED),
                            Err(e) => Err(io_err_msg(&e, &fop, &path)),
                        }
                    }
                    "readdir" => {
                        let mut names: Vec<String> = std::fs::read_dir(p)
                            .map_err(|e| io_err_msg(&e, "scandir", &path))?
                            .filter_map(|e| e.ok())
                            .map(|e| e.file_name().to_string_lossy().into_owned())
                            .collect();
                        names.sort();
                        let vals: Vec<ZippVal> =
                            names.iter().map(|n| alloc_str(host, vm, n)).collect();
                        Ok((host.vm_alloc_array)(vm, vals.as_ptr(), vals.len()))
                    }
                    "write" | "append" => {
                        let is_binary = (host.vm_truthy)(vm, arg(4)) != 0;
                        let data = if is_binary {
                            to_latin1(host, vm, arg(3)).unwrap_or_default()
                        } else {
                            to_str(host, vm, arg(3)).unwrap_or_default().into_bytes()
                        };
                        let mut f = std::fs::OpenOptions::new()
                            .create(true)
                            .write(true)
                            .append(fop == "append")
                            .truncate(fop == "write")
                            .open(p)
                            .map_err(|e| io_err_msg(&e, "open", &path))?;
                        f.write_all(&data)
                            .map_err(|e| io_err_msg(&e, "write", &path))?;
                        Ok(ZIPP_VAL_UNDEFINED)
                    }
                    "mkdir" => {
                        let r = if (host.vm_truthy)(vm, arg(3)) != 0 {
                            std::fs::create_dir_all(p)
                        } else {
                            std::fs::create_dir(p)
                        };
                        r.map_err(|e| io_err_msg(&e, "mkdir", &path))?;
                        Ok(ZIPP_VAL_UNDEFINED)
                    }
                    "rm" => {
                        let recursive = (host.vm_truthy)(vm, arg(3)) != 0;
                        let force = (host.vm_truthy)(vm, arg(4)) != 0;
                        let r = match std::fs::symlink_metadata(p) {
                            Ok(m) if m.is_dir() && recursive => std::fs::remove_dir_all(p),
                            Ok(m) if m.is_dir() => std::fs::remove_dir(p),
                            Ok(_) => std::fs::remove_file(p),
                            Err(_) if force => Ok(()),
                            Err(e) => Err(e),
                        };
                        r.map_err(|e| io_err_msg(&e, "rm", &path))?;
                        Ok(ZIPP_VAL_UNDEFINED)
                    }
                    "rename" => {
                        let to = to_str(host, vm, arg(3)).unwrap_or_default();
                        std::fs::rename(p, &to).map_err(|e| io_err_msg(&e, "rename", &path))?;
                        Ok(ZIPP_VAL_UNDEFINED)
                    }
                    "copy" => {
                        let to = to_str(host, vm, arg(3)).unwrap_or_default();
                        std::fs::copy(p, &to).map_err(|e| io_err_msg(&e, "copyfile", &path))?;
                        Ok(ZIPP_VAL_UNDEFINED)
                    }
                    "realpath" => {
                        let real = std::fs::canonicalize(p)
                            .map_err(|e| io_err_msg(&e, "realpath", &path))?;
                        Ok(alloc_str(host, vm, &strip_verbatim(&real)))
                    }
                    _ => Err(format!("Error: unsupported file operation {fop}")),
                }
            }
            OP_META => {
                let obj = (host.vm_alloc_object)(vm);
                let platform = match std::env::consts::OS {
                    "windows" => "win32",
                    "macos" => "darwin",
                    other => other,
                };
                let arch = match std::env::consts::ARCH {
                    "x86_64" => "x64",
                    "aarch64" => "arm64",
                    "x86" => "ia32",
                    other => other,
                };
                let exe = std::env::current_exe()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| "zipp".into());
                let pv = alloc_str(host, vm, platform);
                let av = alloc_str(host, vm, arch);
                let ev = alloc_str(host, vm, &exe);
                let vv = alloc_str(host, vm, env!("CARGO_PKG_VERSION"));
                (host.vm_set_prop)(vm, obj, b"platform".as_ptr(), 8, pv);
                (host.vm_set_prop)(vm, obj, b"arch".as_ptr(), 4, av);
                (host.vm_set_prop)(
                    vm,
                    obj,
                    b"pid".as_ptr(),
                    3,
                    zipp_val_f64(std::process::id() as f64),
                );
                (host.vm_set_prop)(vm, obj, b"execPath".as_ptr(), 8, ev);
                (host.vm_set_prop)(vm, obj, b"zippVersion".as_ptr(), 11, vv);
                Ok(obj)
            }
            _ => {
                let _ = zipp_val_is_null(arg(0));
                Ok(ZIPP_VAL_UNDEFINED)
            }
        })();

        match result {
            Ok(v) => {
                if !out_ret.is_null() {
                    *out_ret = v;
                }
                ZippStatus::Ok as i32
            }
            Err(msg) => throw_msg(host, vm, &msg),
        }
    }
}

/// Tiny JS bridge that wires `bootstrap.js` + all lazy Node parts onto the
/// single `__zipp_node_op` native function registered via `ZippHostVtable`.
const NODE_PRELUDE_JS: &str = r##"(function(__op) {
  "use strict";
  let _meta = __op(15);
  let _exitHook = null;
  let _tickHook = null;
  let _tickQueued = false;
  let _cjsObj = null;
  let _b64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  let _latin1ToU8 = function(s) {
    let n = s.length, u = new Uint8Array(n);
    for (let i = 0; i < n; i++) u[i] = s.charCodeAt(i) & 255;
    return u;
  };
  let _bytesToLatin1 = function(b) {
    let u = b instanceof Uint8Array ? b : new Uint8Array(b.buffer, b.byteOffset || 0, b.byteLength);
    let out = "";
    for (let i = 0; i < u.length; i += 4096) {
      out += String.fromCharCode.apply(null, u.subarray(i, Math.min(i + 4096, u.length)));
    }
    return out;
  };
  let host = {
    platform: _meta.platform,
    arch: _meta.arch,
    pid: _meta.pid,
    execPath: _meta.execPath,
    zippVersion: _meta.zippVersion,
    write: function(fd, text) { return __op(1, fd, String(text)); },
    env: function() { return __op(2); },
    argv: function() { return __op(3); },
    cwd: function() { return __op(4); },
    exit: function(code) { __op(14); return __op(5, code); },
    hrtime: function() { return __op(6); },
    isatty: function(fd) { return __op(7, fd); },
    onExit: function(fn) { _exitHook = fn; },
    onTicks: function(fn) { _tickHook = fn; },
    requestTicks: function() {
      if (!_tickQueued && _tickHook) {
        _tickQueued = true;
        Promise.resolve().then(function() {
          _tickQueued = false;
          if (_tickHook) _tickHook();
        });
      }
    },
    load: function(name) { return __op(8, name); },
    readFile: function(path, asText) {
      let r = __op(9, path, !!asText);
      return asText ? r : _latin1ToU8(r);
    },
    resolve: function(spec, dir) { return __op(10, spec, dir); },
    format: function(path) { return __op(11, path); },
    compileCjs: function(src, file) {
      let body = src === null ? __op(9, file, true) : String(src);
      if (body.startsWith("#!")) body = "//" + body.slice(2);
      if (body.charCodeAt(0) === 0xfeff) body = body.slice(1);
      return (0, eval)("(function (exports, require, module, __filename, __dirname) {" + body + "\n})");
    },
    importEsm: function(path) {
      throw new Error("Dynamic require(esm) from plugin mode is not supported yet: " + path);
    },
    fs: function(op, path, a, b) {
      if ((op === "write" || op === "append") && a != null && typeof a !== "string" && (a instanceof Uint8Array || ArrayBuffer.isView(a))) {
        return __op(12, op, path, _bytesToLatin1(a), true);
      }
      return __op(12, op, path, a, b);
    },
    cjs: function() {
      if (!_cjsObj) _cjsObj = __op(8, "cjs")(host);
      return _cjsObj;
    },
    inspect: function(v) {
      try { return typeof v === "string" ? JSON.stringify(v) : String(v); } catch (_) { return "[object]"; }
    },
    readStdin: function(max, raw) {
      let r = __op(13, max, !!raw);
      return (r === null || !raw) ? r : _latin1ToU8(r);
    },
    timer: function() {},
    // `Buffer`'s encodings, `atob` and `btoa` (natives in the core's layer).
    bytes: function(s, enc) {
      let out = [], bits = 0, acc = 0;
      if (enc === "utf8") return new TextEncoder().encode(s);
      if (enc === "latin1" || enc === "ascii") return _latin1ToU8(s);
      for (let i = 0; i < s.length; i++) {
        let c = s.charCodeAt(i);
        if (enc === "utf16le") {
          out.push(c & 255, c >> 8);
        } else if (enc === "hex") {
          if (++i >= s.length) break;
          let pair = String.fromCharCode(c & 255, s.charCodeAt(i) & 255);
          if (!/^[0-9a-f]{2}$/i.test(pair)) break;
          out.push(parseInt(pair, 16));
        } else {
          c = String.fromCharCode(c & 255);
          if (c === "=") break;
          let v = (c === "-" ? "+" : c === "_" ? "/" : c);
          v = _b64.indexOf(v);
          if (v < 0) continue;
          acc = ((acc << 6) | v) & 0xffff;
          bits += 6;
          if (bits >= 8) out.push((acc >> (bits -= 8)) & 255);
        }
      }
      return new Uint8Array(out);
    },
    text: function(b, enc, start, end) {
      let u = new Uint8Array(b.buffer, b.byteOffset + start, end - start), s = "";
      switch (enc) {
        case "utf8": return new TextDecoder("utf-8", { ignoreBOM: true }).decode(u);
        case "hex": return u.toHex();
        case "base64": return u.toBase64();
        case "base64url": return u.toBase64({ alphabet: "base64url", omitPadding: true });
        case "latin1": return _bytesToLatin1(u);
        case "ascii": return _bytesToLatin1(u.map(function(x) { return x & 127; }));
      }
      for (let i = 0; i + 1 < u.length; i += 2) s += String.fromCharCode(u[i] | (u[i + 1] << 8));
      return s;
    },
    atob: function(s) {
      s = s.replace(/[\t\n\f\r ]/g, "");
      if (s.length % 4 === 0) s = s.replace(/==?$/, "");
      if (/[^A-Za-z0-9+/]/.test(s)) return false;
      return s.length % 4 === 1 ? null : _bytesToLatin1(host.bytes(s, "base64"));
    },
    btoa: function(s) {
      return /[^\0-\xff]/.test(s) ? false : _latin1ToU8(s).toBase64();
    },
  };
  host.primordials = {};
  for (let path of __op(8, "primordials").split("`")[1].trim().split(/\s+/)) {
    let value = globalThis, name = "";
    for (let key of path.split(".")) {
      value = value[key];
      name += name ? key[0].toUpperCase() + key.slice(1) : key;
    }
    host.primordials[name] = value;
  }
  let boot = __op(8, "bootstrap");
  boot(host, true);
  globalThis.__zipp_node_finish = function() {
    if (_exitHook) _exitHook();
    __op(14);
  };
})(__zipp_node_op);
"##;

extern "C" fn node_attach_vm(host_ptr: *const ZippHostVtable, vm: *mut c_void) -> i32 {
    unsafe {
        let host = &*host_ptr;
        let name = b"__zipp_node_op";
        let rc = (host.vm_register_native)(
            vm,
            name.as_ptr(),
            name.len(),
            5,
            node_host_op,
            std::ptr::null_mut(),
        );
        if rc != 0 {
            return rc;
        }
        let mut ignored = ZIPP_VAL_UNDEFINED;
        (host.vm_eval_js)(
            vm,
            NODE_PRELUDE_JS.as_ptr(),
            NODE_PRELUDE_JS.len(),
            &mut ignored,
        )
    }
}

extern "C" fn node_run_source(
    host_ptr: *const ZippHostVtable,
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
    unsafe {
        let host = &*host_ptr;
        let src = std::str::from_utf8(std::slice::from_raw_parts(src_ptr, src_len)).unwrap_or("");
        let file =
            std::str::from_utf8(std::slice::from_raw_parts(file_ptr, file_len)).unwrap_or("");

        // Populate process.argv: [exe, script, ...user_args]
        let mut full_argv = Vec::with_capacity(argc as usize + 2);
        full_argv.push(
            std::env::current_exe()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| "zipp".into()),
        );
        full_argv.push(if file.is_empty() {
            "[eval]".into()
        } else {
            std::fs::canonicalize(file)
                .map(|p| strip_verbatim(&p))
                .unwrap_or_else(|_| file.to_string())
        });
        if argc > 0 && !argv.is_null() {
            let slices = std::slice::from_raw_parts(argv, argc as usize);
            for s in slices {
                full_argv.push(s.as_str().to_string());
            }
        }
        CURRENT_ARGV.with(|a| *a.borrow_mut() = full_argv);
        LIVE_OUTPUT.with(|b| *b.borrow_mut() = stream_stdout != 0);
        PARTIAL_OUT.with(|c| {
            let mut arr = c.borrow_mut();
            arr[0].clear();
            arr[1].clear();
        });

        let body = match src.strip_prefix("#!") {
            Some(rest) => format!("//{rest}"),
            None => src.to_string(),
        };
        let combined = format!(
            "{NODE_PRELUDE_JS}\ntry {{\n{body}\n}} finally {{ if (typeof __zipp_node_finish === 'function') __zipp_node_finish(); }}\n"
        );

        let mut zbc = ZippOwnedBuf::empty();
        let rc = (host.compile_js_to_zbc)(
            combined.as_ptr(),
            combined.len(),
            0,
            &mut zbc,
            out_err,
        );
        if rc != 0 {
            return rc;
        }
        let zbc_bytes = zbc.to_vec_and_free();
        let native_decl = ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_node_op"),
            arity: 5,
            func: node_host_op,
            user_data: std::ptr::null_mut(),
        };
        (host.run_zbc_program)(
            zbc_bytes.as_ptr(),
            zbc_bytes.len(),
            &native_decl,
            1,
            stream_stdout,
            out_stdout,
            out_err,
        )
    }
}

static PLUGIN: ZippPluginV1 = ZippPluginV1 {
    abi_version: ZIPP_PLUGIN_ABI_VERSION,
    struct_size: ZippPluginV1::STRUCT_SIZE,
    kind: ZippPluginKind::Runtime,
    id: ZippSlice::from_static_str("node"),
    display_name: ZippSlice::from_static_str("Node.js Compatibility Runtime"),
    version: ZippSlice::from_static_str(env!("CARGO_PKG_VERSION")),
    description: ZippSlice::from_static_str(
        "Node.js globals (process, Buffer, URL, fs, path, stream, CJS) on the core ZIPP VM + JIT",
    ),
    names_csv: ZippSlice::from_static_str("node,nodejs,cjs"),
    extensions_csv: ZippSlice::from_static_str("cjs"),
    shebang_match: None,
    compile_to_zbc: None,
    compile_to_js: None,
    attach_vm: Some(node_attach_vm),
    run_source: Some(node_run_source),
    run_cli: None,
};

#[no_mangle]
pub extern "C" fn zipp_plugin_entry(abi_version: u32) -> *const ZippPluginV1 {
    if abi_version != ZIPP_PLUGIN_ABI_VERSION {
        return std::ptr::null();
    }
    &PLUGIN
}
