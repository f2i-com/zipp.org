//! Host-VM-backed Rust natives (`__zipp_rs_*`) communicating with core `zipp.exe`
//! exclusively through [`ZippHostVtable`] (zero `zipp-vm` duplication).

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use zipp_bytecode::bytecode::RustCtx;
use zipp_plugin_api::abi::{
    zipp_val_bool, zipp_val_f64, zipp_val_int as zipp_val_i32, ZippHostVtable, ZippNativeDecl,
    ZippOwnedBuf, ZippSlice, ZippStatus, ZippVal, ZIPP_VAL_NULL, ZIPP_VAL_UNDEFINED,
};
use zipp_plugin_api::sha256::Sha256;

#[inline]
fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize()
}

thread_local! {
    /// The status that the last program ended with, if it set one.
    static EXIT_STATUS: Cell<Option<i32>> = const { Cell::new(None) };
}

/// Take the exit status of the program that just ran on this thread.
pub(crate) fn take_exit_status() -> Option<i32> {
    EXIT_STATUS.take()
}

const STATE_KEY: u64 = 0x5A49_5050_5253_0001; // "ZIPPRS\0\1"

pub(crate) struct RustPluginState {
    pub ctx: RustCtx,
    pub env_overrides: HashMap<String, Option<String>>,
    pub epoch: Instant,
    pub next_handle: u32,
    pub listeners: HashMap<u32, TcpListener>,
    pub streams: HashMap<u32, TcpStream>,
    pub rng_state: u64,
}

impl RustPluginState {
    /// Keep a new connection. The runtime takes `handle|address of the peer`.
    fn add_accepted(&mut self, (stream, peer): (TcpStream, std::net::SocketAddr)) -> String {
        let _ = stream.set_nonblocking(false);
        let sid = self.next_handle;
        self.next_handle += 1;
        self.streams.insert(sid, stream);
        format!("{sid}|{peer}")
    }

    pub fn new(ctx: RustCtx) -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Self {
            ctx,
            env_overrides: HashMap::new(),
            epoch: Instant::now(),
            next_handle: 1,
            listeners: HashMap::new(),
            streams: HashMap::new(),
            rng_state: seed ^ 0xA076_1D64_78BD_642F,
        }
    }

    fn next_rand_u64(&mut self) -> u64 {
        self.rng_state = self.rng_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

extern "C" fn drop_rust_state(ptr: *mut c_void) {
    if !ptr.is_null() {
        unsafe { drop(Box::from_raw(ptr as *mut RustPluginState)) };
    }
}

unsafe fn get_state<'a>(
    host: &ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
) -> &'a mut RustPluginState {
    let existing = (host.vm_plugin_state_get)(vm, STATE_KEY);
    if !existing.is_null() {
        return &mut *(existing as *mut RustPluginState);
    }
    let ctx = if user_data.is_null() {
        RustCtx {
            file: "<rust>".to_owned(),
            base_dir: ".".to_owned(),
            argv: Vec::new(),
            vfs: None,
            allow_vfs_write: false,
            allow_native_fs: true,
            allow_net: true,
            stream_stdout: true,
            mode: "run".to_owned(),
            pkg_env: Vec::new(),
        }
    } else {
        (*(user_data as *const RustCtx)).clone()
    };
    let boxed = Box::into_raw(Box::new(RustPluginState::new(ctx)));
    (host.vm_plugin_state_set)(vm, STATE_KEY, boxed as *mut c_void, Some(drop_rust_state));
    &mut *boxed
}

#[inline]
unsafe fn arg_at(argc: u32, argv: *const ZippVal, idx: usize) -> ZippVal {
    if idx < argc as usize && !argv.is_null() {
        *argv.add(idx)
    } else {
        ZIPP_VAL_UNDEFINED
    }
}

unsafe fn to_str(host: &ZippHostVtable, vm: *mut c_void, v: ZippVal) -> Result<String, ()> {
    let mut buf = ZippOwnedBuf::empty();
    if (host.vm_to_string)(vm, v, &mut buf) != 0 {
        return Err(());
    }
    Ok(buf.to_string_and_free())
}

unsafe fn alloc_str(host: &ZippHostVtable, vm: *mut c_void, s: &str) -> ZippVal {
    (host.vm_alloc_str)(vm, s.as_ptr(), s.len())
}

unsafe fn to_num(host: &ZippHostVtable, vm: *mut c_void, v: ZippVal) -> Result<f64, ()> {
    let mut out = 0.0f64;
    if (host.vm_to_number)(vm, v, &mut out) != 0 {
        return Err(());
    }
    Ok(out)
}

pub(crate) fn native_decls(ctx_ptr: *mut c_void) -> [ZippNativeDecl; 7] {
    [
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_rs_io"),
            arity: 2,
            func: rs_io,
            user_data: ctx_ptr,
        },
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_rs_fs"),
            arity: 4,
            func: rs_fs,
            user_data: ctx_ptr,
        },
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_rs_env"),
            arity: 3,
            func: rs_env,
            user_data: ctx_ptr,
        },
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_rs_time"),
            arity: 2,
            func: rs_time,
            user_data: ctx_ptr,
        },
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_rs_net"),
            arity: 4,
            func: rs_net,
            user_data: ctx_ptr,
        },
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_rs_crypto"),
            arity: 3,
            func: rs_crypto,
            user_data: ctx_ptr,
        },
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_rs_proc"),
            arity: 2,
            func: rs_proc,
            user_data: ctx_ptr,
        },
    ]
}

extern "C" fn rs_io(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host;
        let Ok(op) = to_str(host, vm, arg_at(argc, argv, 0)) else {
            return ZippStatus::RuntimeError as i32;
        };
        let data_v = arg_at(argc, argv, 1);
        let st = get_state(host, vm, user_data);
        let ret = match op.as_str() {
            "mode" => alloc_str(host, vm, &st.ctx.mode),
            "drain_microtasks" => {
                (host.vm_microtask_checkpoint)(vm);
                ZIPP_VAL_UNDEFINED
            }
            "stdout" => {
                let Ok(text) = to_str(host, vm, data_v) else {
                    return ZippStatus::RuntimeError as i32;
                };
                (host.vm_write_output)(vm, text.as_ptr(), text.len());
                ZIPP_VAL_UNDEFINED
            }
            "stderr" => {
                let Ok(text) = to_str(host, vm, data_v) else {
                    return ZippStatus::RuntimeError as i32;
                };
                (host.vm_write_stderr)(vm, text.as_ptr(), text.len());
                ZIPP_VAL_UNDEFINED
            }
            "exit_status" => {
                let code = to_num(host, vm, data_v).unwrap_or(1.0) as i32;
                EXIT_STATUS.set(Some(code));
                ZIPP_VAL_UNDEFINED
            }
            "stdin_line" => {
                let mut line = String::new();
                match std::io::stdin().read_line(&mut line) {
                    Ok(_) => alloc_str(host, vm, &line),
                    Err(_) => alloc_str(host, vm, ""),
                }
            }
            _ => ZIPP_VAL_UNDEFINED,
        };
        *out_ret = ret;
        ZippStatus::Ok as i32
    }
}

extern "C" fn rs_fs(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host;
        let Ok(op) = to_str(host, vm, arg_at(argc, argv, 0)) else {
            return ZippStatus::RuntimeError as i32;
        };
        let Ok(a) = to_str(host, vm, arg_at(argc, argv, 1)) else {
            return ZippStatus::RuntimeError as i32;
        };
        let b_v = arg_at(argc, argv, 2);
        let b = if b_v == ZIPP_VAL_UNDEFINED {
            String::new()
        } else {
            to_str(host, vm, b_v).unwrap_or_default()
        };
        let st = get_state(host, vm, user_data);
        if !st.ctx.allow_native_fs || (host.vm_is_sandbox)(vm) != 0 {
            *out_ret = ZIPP_VAL_NULL;
            return ZippStatus::Ok as i32;
        }
        let base = st.ctx.base_dir.clone();
        let resolve = |path: &str| {
            let p = Path::new(path);
            if p.is_absolute() || base.is_empty() || base == "." {
                p.to_path_buf()
            } else {
                Path::new(&base).join(path)
            }
        };
        let p = resolve(&a);
        let ret = match op.as_str() {
            "read" => match std::fs::read_to_string(&p) {
                Ok(s) => alloc_str(host, vm, &s),
                Err(_) => ZIPP_VAL_NULL,
            },
            "read_bytes_hex" => match std::fs::read(&p) {
                Ok(bytes) => alloc_str(host, vm, &hex_encode(&bytes)),
                Err(_) => ZIPP_VAL_NULL,
            },
            "write" => zipp_val_bool(std::fs::write(&p, b.as_bytes()).is_ok()),
            "write_bytes_hex" => zipp_val_bool(std::fs::write(&p, hex_decode(&b)).is_ok()),
            "append" => zipp_val_bool(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&p)
                    .and_then(|mut f| f.write_all(b.as_bytes()))
                    .is_ok(),
            ),
            "append_bytes_hex" => zipp_val_bool(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&p)
                    .and_then(|mut f| f.write_all(&hex_decode(&b)))
                    .is_ok(),
            ),
            "exists" => zipp_val_bool(p.exists()),
            "is_file" => zipp_val_bool(p.is_file()),
            "is_dir" => zipp_val_bool(p.is_dir()),
            "mkdir" => zipp_val_bool(std::fs::create_dir(&p).is_ok()),
            "mkdir_all" => zipp_val_bool(std::fs::create_dir_all(&p).is_ok()),
            "remove_file" => zipp_val_bool(std::fs::remove_file(&p).is_ok()),
            "remove_dir" => zipp_val_bool(std::fs::remove_dir(&p).is_ok()),
            "remove_dir_all" => zipp_val_bool(std::fs::remove_dir_all(&p).is_ok()),
            "rename" => zipp_val_bool(std::fs::rename(&p, resolve(&b)).is_ok()),
            "copy" => match std::fs::copy(&p, resolve(&b)) {
                Ok(n) => zipp_val_f64(n as f64),
                Err(_) => ZIPP_VAL_NULL,
            },
            "canonicalize" => match std::fs::canonicalize(&p) {
                Ok(c) => {
                    let s = c.to_string_lossy().replace('\\', "/");
                    let s = s.strip_prefix("//?/").unwrap_or(&s).to_owned();
                    alloc_str(host, vm, &s)
                }
                Err(_) => ZIPP_VAL_NULL,
            },
            "metadata" => match std::fs::metadata(&p) {
                Ok(m) => {
                    let json = format!(
                        "{{\"len\":{},\"is_file\":{},\"is_dir\":{}}}",
                        m.len(),
                        m.is_file(),
                        m.is_dir()
                    );
                    alloc_str(host, vm, &json)
                }
                Err(_) => ZIPP_VAL_NULL,
            },
            "read_dir" => match std::fs::read_dir(&p) {
                Ok(rd) => {
                    let mut out = String::from("[");
                    let mut first = true;
                    for entry in rd.flatten() {
                        if !first {
                            out.push(',');
                        }
                        first = false;
                        let name = entry.file_name().to_string_lossy().into_owned();
                        let ep = entry.path().to_string_lossy().replace('\\', "/");
                        out.push_str("{\"name\":");
                        push_json_str(&mut out, &name);
                        out.push_str(",\"path\":");
                        push_json_str(&mut out, &ep);
                        out.push('}');
                    }
                    out.push(']');
                    alloc_str(host, vm, &out)
                }
                Err(_) => ZIPP_VAL_NULL,
            },
            _ => ZIPP_VAL_NULL,
        };
        *out_ret = ret;
        ZippStatus::Ok as i32
    }
}

extern "C" fn rs_env(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host;
        let Ok(op) = to_str(host, vm, arg_at(argc, argv, 0)) else {
            return ZippStatus::RuntimeError as i32;
        };
        let a = to_str(host, vm, arg_at(argc, argv, 1)).unwrap_or_default();
        let b = to_str(host, vm, arg_at(argc, argv, 2)).unwrap_or_default();
        let st = get_state(host, vm, user_data);
        let allow_native = st.ctx.allow_native_fs && (host.vm_is_sandbox)(vm) == 0;
        let ret = match op.as_str() {
            "args" => {
                let mut out = String::from("[");
                for (i, arg) in st.ctx.argv.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    push_json_str(&mut out, arg);
                }
                out.push(']');
                alloc_str(host, vm, &out)
            }
            "var" => {
                if let Some(ov) = st.env_overrides.get(&a) {
                    match ov {
                        Some(val) => alloc_str(host, vm, val),
                        None => ZIPP_VAL_NULL,
                    }
                } else if let Some((_, val)) = st.ctx.pkg_env.iter().find(|(k, _)| k == &a) {
                    alloc_str(host, vm, val)
                } else if allow_native {
                    match std::env::var(&a) {
                        Ok(val) => alloc_str(host, vm, &val),
                        Err(_) => ZIPP_VAL_NULL,
                    }
                } else {
                    ZIPP_VAL_NULL
                }
            }
            "set_var" => {
                st.env_overrides.insert(a, Some(b));
                ZIPP_VAL_UNDEFINED
            }
            "remove_var" => {
                st.env_overrides.insert(a, None);
                ZIPP_VAL_UNDEFINED
            }
            "vars" => {
                let mut map: HashMap<String, String> = HashMap::new();
                if allow_native {
                    for (k, v) in std::env::vars() {
                        map.insert(k, v);
                    }
                }
                for (k, v) in &st.ctx.pkg_env {
                    map.insert(k.clone(), v.clone());
                }
                for (k, v) in &st.env_overrides {
                    match v {
                        Some(val) => {
                            map.insert(k.clone(), val.clone());
                        }
                        None => {
                            map.remove(k);
                        }
                    }
                }
                let mut out = String::from("[");
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push('[');
                    push_json_str(&mut out, k);
                    out.push(',');
                    push_json_str(&mut out, v);
                    out.push(']');
                }
                out.push(']');
                alloc_str(host, vm, &out)
            }
            "current_dir" => {
                if allow_native {
                    if let Ok(d) = std::env::current_dir() {
                        let s = d.to_string_lossy().replace('\\', "/");
                        *out_ret = alloc_str(host, vm, &s);
                        return ZippStatus::Ok as i32;
                    }
                }
                alloc_str(host, vm, &st.ctx.base_dir)
            }
            "temp_dir" => {
                let s = std::env::temp_dir().to_string_lossy().replace('\\', "/");
                alloc_str(host, vm, &s)
            }
            "pid" => zipp_val_f64(std::process::id() as f64),
            _ => ZIPP_VAL_NULL,
        };
        *out_ret = ret;
        ZippStatus::Ok as i32
    }
}

extern "C" fn rs_time(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host;
        let Ok(op) = to_str(host, vm, arg_at(argc, argv, 0)) else {
            return ZippStatus::RuntimeError as i32;
        };
        let arg_v = arg_at(argc, argv, 1);
        let st = get_state(host, vm, user_data);
        let ret = match op.as_str() {
            "mono" => {
                let ns = st.epoch.elapsed().as_nanos() as u64;
                (host.vm_alloc_bigint_u64)(vm, ns)
            }
            "unix" => {
                let ns = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                (host.vm_alloc_bigint_u64)(vm, ns)
            }
            "sleep_ms" => {
                if let Ok(raw) = to_num(host, vm, arg_v) {
                    if raw.is_finite() && raw > 0.0 {
                        std::thread::sleep(std::time::Duration::from_millis(raw as u64));
                    }
                }
                ZIPP_VAL_UNDEFINED
            }
            "rfc3339" => {
                let secs = to_num(host, vm, arg_v).unwrap_or(0.0).trunc() as i64;
                alloc_str(host, vm, &format_unix_rfc3339(secs))
            }
            _ => ZIPP_VAL_UNDEFINED,
        };
        *out_ret = ret;
        ZippStatus::Ok as i32
    }
}

extern "C" fn rs_net(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host;
        let Ok(op) = to_str(host, vm, arg_at(argc, argv, 0)) else {
            return ZippStatus::RuntimeError as i32;
        };
        let a = to_str(host, vm, arg_at(argc, argv, 1)).unwrap_or_default();
        let b = to_str(host, vm, arg_at(argc, argv, 2)).unwrap_or_default();
        let st = get_state(host, vm, user_data);
        if !st.ctx.allow_net || (host.vm_is_sandbox)(vm) != 0 {
            *out_ret = zipp_val_i32(-1);
            return ZippStatus::Ok as i32;
        }
        let ret = match op.as_str() {
            "bind" => match TcpListener::bind(&a) {
                Ok(listener) => {
                    let id = st.next_handle;
                    st.next_handle += 1;
                    st.listeners.insert(id, listener);
                    zipp_val_i32(id as i32)
                }
                Err(_) => zipp_val_i32(-1),
            },
            "local_addr" => {
                let id: u32 = a.parse().unwrap_or(0);
                match st.listeners.get(&id).and_then(|l| l.local_addr().ok()) {
                    Some(addr) => alloc_str(host, vm, &addr.to_string()),
                    None => ZIPP_VAL_NULL,
                }
            }
            "accept" => {
                let id: u32 = a.parse().unwrap_or(0);
                match st.listeners.get(&id).and_then(|l| l.accept().ok()) {
                    Some(accepted) => alloc_str(host, vm, &st.add_accepted(accepted)),
                    None => ZIPP_VAL_NULL,
                }
            }
            "set_nonblocking" => {
                let id: u32 = a.parse().unwrap_or(0);
                let nb = b == "1" || b == "true";
                let ok = st
                    .listeners
                    .get(&id)
                    .is_some_and(|l| l.set_nonblocking(nb).is_ok());
                zipp_val_bool(ok)
            }
            "try_accept" => {
                let id: u32 = a.parse().unwrap_or(0);
                match st.listeners.get(&id).map(|l| l.accept()) {
                    Some(Ok(accepted)) => alloc_str(host, vm, &st.add_accepted(accepted)),
                    Some(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock => alloc_str(host, vm, ""),
                    _ => ZIPP_VAL_NULL,
                }
            }
            "connect" => match TcpStream::connect(&a) {
                Ok(stream) => {
                    let sid = st.next_handle;
                    st.next_handle += 1;
                    st.streams.insert(sid, stream);
                    zipp_val_i32(sid as i32)
                }
                Err(_) => zipp_val_i32(-1),
            },
            "peer_addr" => {
                let id: u32 = a.parse().unwrap_or(0);
                match st.streams.get(&id).and_then(|s| s.peer_addr().ok()) {
                    Some(addr) => alloc_str(host, vm, &addr.to_string()),
                    None => ZIPP_VAL_NULL,
                }
            }
            "read_str" => {
                let id: u32 = a.parse().unwrap_or(0);
                let max_bytes: usize = b.parse().unwrap_or(65536).min(16 * 1024 * 1024);
                let mut buf = vec![0u8; max_bytes];
                match st.streams.get_mut(&id).and_then(|s| s.read(&mut buf).ok()) {
                    Some(n) => {
                        let s = String::from_utf8_lossy(&buf[..n]);
                        alloc_str(host, vm, &s)
                    }
                    None => ZIPP_VAL_NULL,
                }
            }
            "read_all_str" => {
                let id: u32 = a.parse().unwrap_or(0);
                let mut buf = Vec::new();
                match st
                    .streams
                    .get_mut(&id)
                    .and_then(|s| s.read_to_end(&mut buf).ok())
                {
                    Some(_) => alloc_str(host, vm, &String::from_utf8_lossy(&buf)),
                    None => ZIPP_VAL_NULL,
                }
            }
            "read_http" => {
                let id: u32 = a.parse().unwrap_or(0);
                match st
                    .streams
                    .get_mut(&id)
                    .and_then(read_http1_request_json)
                {
                    Some(json) => alloc_str(host, vm, &json),
                    None => ZIPP_VAL_NULL,
                }
            }
            "write_str" => {
                let id: u32 = a.parse().unwrap_or(0);
                let ok = st
                    .streams
                    .get_mut(&id)
                    .is_some_and(|s| s.write_all(b.as_bytes()).is_ok() && s.flush().is_ok());
                if ok {
                    zipp_val_f64(b.len() as f64)
                } else {
                    zipp_val_i32(-1)
                }
            }
            "read_hex" => {
                let id: u32 = a.parse().unwrap_or(0);
                let mut buf = vec![0u8; b.parse().unwrap_or(4096usize).min(1024 * 1024)];
                match st.streams.get_mut(&id).and_then(|s| s.read(&mut buf).ok()) {
                    Some(n) => alloc_str(host, vm, &hex_encode(&buf[..n])),
                    None => ZIPP_VAL_NULL,
                }
            }
            "write_hex" => {
                let id: u32 = a.parse().unwrap_or(0);
                let data = hex_decode(&b);
                let ok = st
                    .streams
                    .get_mut(&id)
                    .is_some_and(|s| s.write_all(&data).is_ok() && s.flush().is_ok());
                zipp_val_bool(ok)
            }
            "clone_stream" => {
                let id: u32 = a.parse().unwrap_or(0);
                match st.streams.get(&id).and_then(|s| s.try_clone().ok()) {
                    Some(stream) => {
                        let sid = st.next_handle;
                        st.next_handle += 1;
                        st.streams.insert(sid, stream);
                        zipp_val_i32(sid as i32)
                    }
                    None => zipp_val_i32(-1),
                }
            }
            "set_stream" => {
                let id: u32 = a.parse().unwrap_or(0);
                zipp_val_bool(st.streams.get(&id).is_some_and(|s| set_stream(s, &b)))
            }
            "close_listener" => {
                let id: u32 = a.parse().unwrap_or(0);
                st.listeners.remove(&id);
                ZIPP_VAL_UNDEFINED
            }
            "close_stream" => {
                let id: u32 = a.parse().unwrap_or(0);
                st.streams.remove(&id);
                ZIPP_VAL_UNDEFINED
            }
            _ => ZIPP_VAL_NULL,
        };
        *out_ret = ret;
        ZippStatus::Ok as i32
    }
}

extern "C" fn rs_crypto(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host;
        let Ok(op) = to_str(host, vm, arg_at(argc, argv, 0)) else {
            return ZippStatus::RuntimeError as i32;
        };
        let a = to_str(host, vm, arg_at(argc, argv, 1)).unwrap_or_default();
        let b = to_str(host, vm, arg_at(argc, argv, 2)).unwrap_or_default();
        let st = get_state(host, vm, user_data);
        let out = match op.as_str() {
            "sha256" => hex_encode(&sha256(a.as_bytes())),
            "sha256_bytes_hex" => hex_encode(&sha256(&hex_decode(&a))),
            "sha512" => hex_encode(&sha512(a.as_bytes())),
            "hmac_sha256" => hex_encode(&hmac_sha256(a.as_bytes(), b.as_bytes())),
            "hmac_sha256_hex" => hex_encode(&hmac_sha256(&hex_decode(&a), &hex_decode(&b))),
            "md5" => hex_encode(&md5(a.as_bytes())),
            "hex_encode" => hex_encode(a.as_bytes()),
            "hex_decode" => String::from_utf8_lossy(&hex_decode(&a)).into_owned(),
            "base64_encode" => base64_encode(a.as_bytes()),
            "base64_encode_hex" => base64_encode(&hex_decode(&a)),
            "base64_decode" => String::from_utf8_lossy(&base64_decode(&a)).into_owned(),
            "base64_decode_hex" => hex_encode(&base64_decode(&a)),
            "base64url_encode" => base64url_encode(a.as_bytes()),
            "base64url_encode_hex" => base64url_encode(&hex_decode(&a)),
            "base64url_decode" => String::from_utf8_lossy(&base64url_decode(&a)).into_owned(),
            "base64url_decode_hex" => hex_encode(&base64url_decode(&a)),
            "hash_password" | "argon2_hash" => {
                let mut salt = [0u8; 16];
                salt[..8].copy_from_slice(&st.next_rand_u64().to_le_bytes());
                salt[8..].copy_from_slice(&st.next_rand_u64().to_le_bytes());
                let dk = pbkdf_sha256(a.as_bytes(), &salt, 10_000);
                format!("$zsha256$10000${}${}", hex_encode(&salt), hex_encode(&dk))
            }
            "verify_password" | "argon2_verify" => {
                *out_ret = zipp_val_bool(verify_password_hash(&a, &b));
                return ZippStatus::Ok as i32;
            }
            "jwt_sign" => {
                let hdr = base64url_encode(br#"{"alg":"HS256","typ":"JWT"}"#);
                let pay = base64url_encode(a.as_bytes());
                let signing = format!("{hdr}.{pay}");
                let sig = base64url_encode(&hmac_sha256(b.as_bytes(), signing.as_bytes()));
                format!("{signing}.{sig}")
            }
            "jwt_sign_hex" => {
                let key = hex_decode(&b);
                let hdr = base64url_encode(br#"{"alg":"HS256","typ":"JWT"}"#);
                let pay = base64url_encode(a.as_bytes());
                let signing = format!("{hdr}.{pay}");
                let sig = base64url_encode(&hmac_sha256(&key, signing.as_bytes()));
                format!("{signing}.{sig}")
            }
            "jwt_verify" | "jwt_verify_hex" => {
                let parts: Vec<&str> = a.split('.').collect();
                if parts.len() != 3 {
                    *out_ret = ZIPP_VAL_NULL;
                    return ZippStatus::Ok as i32;
                }
                let key = if op == "jwt_verify_hex" {
                    hex_decode(&b)
                } else {
                    b.into_bytes()
                };
                let signing = format!("{}.{}", parts[0], parts[1]);
                let expected = base64url_encode(&hmac_sha256(&key, signing.as_bytes()));
                if !const_time_eq(expected.as_bytes(), parts[2].as_bytes()) {
                    *out_ret = ZIPP_VAL_NULL;
                    return ZippStatus::Ok as i32;
                }
                String::from_utf8_lossy(&base64url_decode(parts[1])).into_owned()
            }
            "random_bytes" => {
                let n: usize = a.parse().unwrap_or(16).min(65536);
                let mut bytes = Vec::with_capacity(n);
                while bytes.len() < n {
                    let r = st.next_rand_u64().to_le_bytes();
                    let take = (n - bytes.len()).min(8);
                    bytes.extend_from_slice(&r[..take]);
                }
                hex_encode(&bytes)
            }
            "uuid_v4" => {
                let hi = st.next_rand_u64();
                let lo = st.next_rand_u64();
                let mut bytes = [0u8; 16];
                bytes[..8].copy_from_slice(&hi.to_be_bytes());
                bytes[8..].copy_from_slice(&lo.to_be_bytes());
                bytes[6] = (bytes[6] & 0x0F) | 0x40;
                bytes[8] = (bytes[8] & 0x3F) | 0x80;
                let h = hex_encode(&bytes);
                format!(
                    "{}-{}-{}-{}-{}",
                    &h[0..8],
                    &h[8..12],
                    &h[12..16],
                    &h[16..20],
                    &h[20..32]
                )
            }
            _ => {
                *out_ret = ZIPP_VAL_NULL;
                return ZippStatus::Ok as i32;
            }
        };
        *out_ret = alloc_str(host, vm, &out);
        ZippStatus::Ok as i32
    }
}

extern "C" fn rs_proc(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host;
        let Ok(op) = to_str(host, vm, arg_at(argc, argv, 0)) else {
            return ZippStatus::RuntimeError as i32;
        };
        let Ok(spec) = to_str(host, vm, arg_at(argc, argv, 1)) else {
            return ZippStatus::RuntimeError as i32;
        };
        let st = get_state(host, vm, user_data);
        if op != "run" || !st.ctx.allow_native_fs || (host.vm_is_sandbox)(vm) != 0 {
            *out_ret = ZIPP_VAL_NULL;
            return ZippStatus::Ok as i32;
        }
        let Some((prog, args, cwd, env)) = parse_proc_spec(&spec) else {
            *out_ret = ZIPP_VAL_NULL;
            return ZippStatus::Ok as i32;
        };
        let mut cmd = std::process::Command::new(&prog);
        cmd.args(&args).envs(env.chunks_exact(2).map(|e| (&e[0], &e[1])));
        if !cwd.is_empty() {
            cmd.current_dir(&cwd);
        }
        let json = match cmd.output() {
            Ok(out) => {
                let code = out.status.code().unwrap_or(-1);
                let mut j = format!("{{\"code\":{code},\"stdout\":");
                push_json_str(&mut j, &String::from_utf8_lossy(&out.stdout));
                j.push_str(",\"stderr\":");
                push_json_str(&mut j, &String::from_utf8_lossy(&out.stderr));
                j.push('}');
                j
            }
            Err(e) => {
                let mut j = String::from("{\"error\":");
                push_json_str(&mut j, &e.to_string());
                j.push('}');
                j
            }
        };
        *out_ret = alloc_str(host, vm, &json);
        ZippStatus::Ok as i32
    }
}

// ---- Pure std helpers (JSON, HTTP/1.1, hex, base64, HMAC-SHA256, SHA-512, MD5, RFC3339) ----

fn read_http1_request_json(stream: &mut TcpStream) -> Option<String> {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let mut reader = BufReader::new(stream);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).ok()? == 0 {
        return None;
    }
    let parts: Vec<&str> = req_line.trim_end().split_whitespace().collect();
    if parts.len() < 2 {
        return None;
    }
    let method = parts[0];
    let uri = parts[1];
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    loop {
        if headers.len() >= 256 {
            return None;
        }
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim().to_owned();
            if k == "content-length" {
                content_length = v.parse().unwrap_or(0).min(16 * 1024 * 1024);
            }
            headers.push((k, v));
        }
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        let _ = reader.read_exact(&mut body);
    }
    let body_str = String::from_utf8_lossy(&body);
    let mut out = String::from("{\"method\":");
    push_json_str(&mut out, method);
    out.push_str(",\"uri\":");
    push_json_str(&mut out, uri);
    out.push_str(",\"headers\":{");
    for (i, (k, v)) in headers.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_json_str(&mut out, k);
        out.push(':');
        push_json_str(&mut out, v);
    }
    out.push_str("},\"body\":");
    push_json_str(&mut out, &body_str);
    out.push('}');
    Some(out)
}

/// Shut a stream down, or set an option of it: `read`, `write` or `both`,
/// `nodelay 1`, `read_timeout 250` (milliseconds, 0 for none).
fn set_stream(s: &TcpStream, what: &str) -> bool {
    let (name, value) = what.split_once(' ').unwrap_or((what, "0"));
    let n: u64 = value.parse().unwrap_or(0);
    let time = (n > 0).then(|| std::time::Duration::from_millis(n));
    match name {
        "read" => s.shutdown(std::net::Shutdown::Read),
        "write" => s.shutdown(std::net::Shutdown::Write),
        "both" => s.shutdown(std::net::Shutdown::Both),
        "nodelay" => s.set_nodelay(n != 0),
        "read_timeout" => s.set_read_timeout(time),
        "write_timeout" => s.set_write_timeout(time),
        _ => return false,
    }
    .is_ok()
}

/// Program, arguments, directory and environment of a command. The
/// environment alternates names and values.
fn parse_proc_spec(spec: &str) -> Option<(String, Vec<String>, String, Vec<String>)> {
    let prog = extract_json_string(spec, "program")?;
    let cwd = extract_json_string(spec, "cwd").unwrap_or_default();
    Some((prog, json_string_list(spec, "\"args\":[")?, cwd, json_string_list(spec, "\"env\":[")?))
}

/// The strings of the list `key` in the text the runtime writes.
fn json_string_list(spec: &str, key: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let Some(pos) = spec.find(key) else { return Some(out) };
    let mut i = pos + key.len();
    while spec.as_bytes().get(i).is_some_and(|&b| b != b']') {
        if spec.as_bytes()[i] == b'"' {
            let (s, next) = read_json_str_at(spec, i)?;
            out.push(s);
            i = next;
        } else {
            i += 1;
        }
    }
    Some(out)
}

fn extract_json_string(s: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let pos = s.find(&pat)? + pat.len();
    let rest = &s[pos..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    if !after.starts_with('"') {
        return None;
    }
    read_json_str_at(after, 0).map(|(v, _)| v)
}

fn read_json_str_at(s: &str, start: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            return Some((out, i + 1));
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 1;
            match bytes[i] {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'b' => out.push('\u{8}'),
                b'f' => out.push('\u{c}'),
                b'u' => {
                    let code = u32::from_str_radix(s.get(i + 1..i + 5)?, 16).ok()?;
                    out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                    i += 4;
                }
                other => out.push(other as char),
            }
            i += 1;
        } else {
            let ch = s[i..].chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    None
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xF) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Vec<u8> {
    let hex_val = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i + 1 < bytes.len() {
        if let (Some(hi), Some(lo)) = (hex_val(bytes[i]), hex_val(bytes[i + 1])) {
            out.push((hi << 4) | lo);
        }
        i += 2;
    }
    out
}

fn base64_encode(data: &[u8]) -> String {
    const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TBL[((n >> 18) & 63) as usize] as char);
        out.push(TBL[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TBL[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TBL[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn base64_decode(s: &str) -> Vec<u8> {
    let val = |b: u8| match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in s.bytes() {
        if b == b'=' {
            break;
        }
        if let Some(v) = val(b) {
            buf = (buf << 6) | (v as u32);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push(((buf >> bits) & 0xFF) as u8);
            }
        }
    }
    out
}

fn base64url_encode(data: &[u8]) -> String {
    base64_encode(data)
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_owned()
}

fn base64url_decode(s: &str) -> Vec<u8> {
    base64_decode(s)
}

fn const_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&sha256(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Vec::with_capacity(64 + data.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(data);
    let ih = sha256(&inner);
    let mut outer = [0u8; 96];
    outer[..64].copy_from_slice(&opad);
    outer[64..].copy_from_slice(&ih);
    sha256(&outer)
}

fn pbkdf_sha256(password: &[u8], salt: &[u8], rounds: u32) -> [u8; 32] {
    let mut msg = Vec::with_capacity(salt.len() + 4);
    msg.extend_from_slice(salt);
    msg.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &msg);
    let mut out = u;
    for _ in 1..rounds {
        u = hmac_sha256(password, &u);
        for i in 0..32 {
            out[i] ^= u[i];
        }
    }
    out
}

fn verify_password_hash(password: &str, encoded: &str) -> bool {
    let parts: Vec<&str> = encoded.split('$').collect();
    if parts.len() != 5 || parts[1] != "zsha256" {
        return false;
    }
    let Ok(rounds) = parts[2].parse::<u32>() else {
        return false;
    };
    let salt = hex_decode(parts[3]);
    let expected = hex_decode(parts[4]);
    let dk = pbkdf_sha256(password.as_bytes(), &salt, rounds.clamp(1, 200_000));
    const_time_eq(&dk, &expected)
}

fn format_unix_rfc3339(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let rem = unix_secs.rem_euclid(86_400);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

fn sha512(data: &[u8]) -> [u8; 64] {
    const K: [u64; 80] = [
        0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
        0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
        0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
        0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
        0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
        0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
        0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
        0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
        0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
        0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
        0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
        0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
        0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
        0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
        0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
        0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
        0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
        0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
        0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
        0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
    ];
    let mut h: [u64; 8] = [
        0x6a09e667f3bcc908, 0xbb67ae8584caa73b, 0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1,
        0x510e527fade682d1, 0x9b05688c2b3e6c1f, 0x1f83d9abfb41bd6b, 0x5be0cd19137e2179,
    ];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 128 != 112 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u128) * 8).to_be_bytes());
    for block in msg.chunks_exact(128) {
        let mut w = [0u64; 80];
        for i in 0..16 {
            w[i] = u64::from_be_bytes(block[i * 8..i * 8 + 8].try_into().unwrap());
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g; g = f; f = e; e = d.wrapping_add(t1);
            d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 64];
    for (i, &w) in h.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&w.to_be_bytes());
    }
    out
}

fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7,12,17,22,7,12,17,22,7,12,17,22,7,12,17,22,
        5,9,14,20,5,9,14,20,5,9,14,20,5,9,14,20,
        4,11,16,23,4,11,16,23,4,11,16,23,4,11,16,23,
        6,10,15,21,6,10,15,21,6,10,15,21,6,10,15,21,
    ];
    const K: [u32; 64] = [
        0xd76aa478,0xe8c7b756,0x242070db,0xc1bdceee,0xf57c0faf,0x4787c62a,0xa8304613,0xfd469501,
        0x698098d8,0x8b44f7af,0xffff5bb1,0x895cd7be,0x6b901122,0xfd987193,0xa679438e,0x49b40821,
        0xf61e2562,0xc040b340,0x265e5a51,0xe9b6c7aa,0xd62f105d,0x02441453,0xd8a1e681,0xe7d3fbc8,
        0x21e1cde6,0xc33707d6,0xf4d50d87,0x455a14ed,0xa9e3e905,0xfcefa3f8,0x676f02d9,0x8d2a4c8a,
        0xfffa3942,0x8771f681,0x6d9d6122,0xfde5380c,0xa4beea44,0x4bdecfa9,0xf6bb4b60,0xbebfbc70,
        0x289b7ec6,0xeaa127fa,0xd4ef3085,0x04881d05,0xd9d4d039,0xe6db99e5,0x1fa27cf8,0xc4ac5665,
        0xf4292244,0x432aff97,0xab9423a7,0xfc93a039,0x655b59c3,0x8f0ccc92,0xffeff47d,0x85845dd1,
        0x6fa87e4f,0xfe2ce6e0,0xa3014314,0x4e0811a1,0xf7537e82,0xbd3af235,0x2ad7d2bb,0xeb86d391,
    ];
    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_le_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}
