//! Host-VM-backed PHP 8.x core natives (`__zipp_php_*`) communicating with core
//! `zipp.exe` exclusively through [`ZippHostVtable`] (zero `zipp-vm` duplication).

use std::collections::HashSet;
use std::ffi::c_void;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use zipp_bytecode::bytecode::PhpCtx;
use zipp_plugin_api::abi::{
    zipp_val_bool, zipp_val_f64, ZippHostVtable, ZippNativeDecl, ZippOwnedBuf, ZippSlice,
    ZippStatus, ZippVal, ZIPP_VAL_FALSE, ZIPP_VAL_NULL, ZIPP_VAL_TRUE, ZIPP_VAL_UNDEFINED,
};
use zipp_plugin_api::sha256::Sha256;

#[path = "../../../crates/zipp-vm/src/lang/python/vm/py_zlib.rs"]
pub(crate) mod py_zlib;
#[path = "../../../crates/zipp-vm/src/lang/php/vm/php_aes.rs"]
mod php_aes;
#[path = "../../../crates/zipp-vm/src/lang/php/vm/php_gd.rs"]
mod php_gd;

const STATE_KEY: u64 = 0x5A49_5050_5048_5001; // "ZIPPPHP\1"

struct PhpPluginState {
    ctx: PhpCtx,
    included: HashSet<String>,
    rng_state: u64,
    gd_images: Vec<Option<php_gd::GdImage>>,
}

impl PhpPluginState {
    fn new(ctx: PhpCtx) -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Self {
            ctx,
            included: HashSet::new(),
            rng_state: seed ^ 0xA076_1D64_78BD_642F,
            gd_images: Vec::new(),
        }
    }

    fn gd_store(&mut self, img: php_gd::GdImage) -> Option<usize> {
        let total: usize = self
            .gd_images
            .iter()
            .filter_map(|s| s.as_ref().map(|im| im.byte_len()))
            .sum();
        if total.saturating_add(img.byte_len()) > php_gd::MAX_TOTAL_BYTES {
            return None;
        }
        for (i, slot) in self.gd_images.iter_mut().enumerate() {
            if slot.is_none() {
                *slot = Some(img);
                return Some(i + 1);
            }
        }
        if self.gd_images.len() >= php_gd::MAX_IMAGES {
            return None;
        }
        self.gd_images.push(Some(img));
        Some(self.gd_images.len())
    }

    fn gd_get(&self, id: usize) -> Option<&php_gd::GdImage> {
        if id == 0 {
            return None;
        }
        self.gd_images.get(id - 1)?.as_ref()
    }

    fn gd_get_mut(&mut self, id: usize) -> Option<&mut php_gd::GdImage> {
        if id == 0 {
            return None;
        }
        self.gd_images.get_mut(id - 1)?.as_mut()
    }

    fn next_rand_u64(&mut self) -> u64 {
        self.rng_state = self.rng_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

extern "C" fn drop_php_state(ptr: *mut c_void) {
    if !ptr.is_null() {
        unsafe { drop(Box::from_raw(ptr as *mut PhpPluginState)) };
    }
}

unsafe fn get_state<'a>(
    host: &ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
) -> Option<&'a mut PhpPluginState> {
    let existing = (host.vm_plugin_state_get)(vm, STATE_KEY);
    if !existing.is_null() {
        return Some(&mut *(existing as *mut PhpPluginState));
    }
    if user_data.is_null() {
        return None;
    }
    let ctx = (*(user_data as *const PhpCtx)).clone();
    let boxed = Box::into_raw(Box::new(PhpPluginState::new(ctx)));
    (host.vm_plugin_state_set)(vm, STATE_KEY, boxed as *mut c_void, Some(drop_php_state));
    Some(&mut *boxed)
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

unsafe fn to_num(host: &ZippHostVtable, vm: *mut c_void, v: ZippVal) -> Result<f64, ()> {
    let mut out = 0.0f64;
    if (host.vm_to_number)(vm, v, &mut out) != 0 {
        return Err(());
    }
    Ok(out)
}

unsafe fn alloc_str(host: &ZippHostVtable, vm: *mut c_void, s: &str) -> ZippVal {
    (host.vm_alloc_str)(vm, s.as_ptr(), s.len())
}

fn js_bstr_to_bytes(s: &str) -> Vec<u8> {
    if s.is_ascii() {
        return s.as_bytes().to_vec();
    }
    s.chars().map(|c| (c as u32 & 0xFF) as u8).collect()
}

fn bytes_to_js_bstr(bytes: &[u8]) -> String {
    if bytes.is_ascii() {
        if let Ok(s) = String::from_utf8(bytes.to_vec()) {
            return s;
        }
    }
    let mut out = String::with_capacity(bytes.len() + bytes.len() / 2);
    for &b in bytes {
        out.push(char::from(b));
    }
    out
}

pub(crate) fn native_decls(ctx_ptr: *mut c_void) -> [ZippNativeDecl; 7] {
    [
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_php_output"),
            arity: 1,
            func: php_output,
            user_data: ctx_ptr,
        },
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_php_include"),
            arity: 3,
            func: php_include,
            user_data: ctx_ptr,
        },
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_php_fs"),
            arity: 4,
            func: php_fs,
            user_data: ctx_ptr,
        },
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_php_crypto"),
            arity: 4,
            func: php_crypto,
            user_data: ctx_ptr,
        },
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_php_env"),
            arity: 0,
            func: php_env,
            user_data: ctx_ptr,
        },
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_php_sapi"),
            arity: 1,
            func: php_sapi,
            user_data: ctx_ptr,
        },
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_php_gd"),
            arity: 4,
            func: php_gd_fn,
            user_data: ctx_ptr,
        },
    ]
}

extern "C" fn php_output(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    _user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host;
        let Ok(s) = to_str(host, vm, arg_at(argc, argv, 0)) else {
            return ZippStatus::RuntimeError as i32;
        };
        let bytes = js_bstr_to_bytes(&s);
        (host.vm_write_output)(vm, bytes.as_ptr(), bytes.len());
        *out_ret = ZIPP_VAL_UNDEFINED;
        ZippStatus::Ok as i32
    }
}

extern "C" fn php_include(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host;
        let Some(st) = get_state(host, vm, user_data) else {
            *out_ret = ZIPP_VAL_NULL;
            return ZippStatus::Ok as i32;
        };
        let Ok(path_str) = to_str(host, vm, arg_at(argc, argv, 0)) else {
            return ZippStatus::RuntimeError as i32;
        };
        let cur_dir = to_str(host, vm, arg_at(argc, argv, 1)).unwrap_or_default();
        let mode = to_num(host, vm, arg_at(argc, argv, 2)).unwrap_or(0.0) as i32;
        let base_id = (host.vm_func_count)(vm);

        let protos = if mode == 2 {
            match (st.ctx.compile_unit)(None, "<eval>", &path_str, st.ctx.rt_slot, base_id, None) {
                Ok(p) => p,
                Err(e) => {
                    let msg = format!("ParseError: {e}");
                    (host.vm_throw_error)(vm, msg.as_ptr(), msg.len());
                    return ZippStatus::RuntimeError as i32;
                }
            }
        } else {
            if !st.ctx.allow_native_fs || (host.vm_is_sandbox)(vm) != 0 {
                *out_ret = ZIPP_VAL_NULL;
                return ZippStatus::Ok as i32;
            }
            let Some((dedup_key, display_path, disk_path, mtime_nanos, file_len)) =
                resolve_native_php_file(&st.ctx.base_dir, &path_str, &cur_dir)
            else {
                *out_ret = ZIPP_VAL_NULL;
                return ZippStatus::Ok as i32;
            };
            if mode == 1 && st.included.contains(&dedup_key) {
                *out_ret = ZIPP_VAL_TRUE;
                return ZippStatus::Ok as i32;
            }
            st.included.insert(dedup_key.clone());
            if let Some(hit) =
                (st.ctx.lookup_cached_by_stat)(&dedup_key, mtime_nanos, file_len, base_id)
            {
                hit
            } else {
                let Ok(bytes) = std::fs::read(&disk_path) else {
                    *out_ret = ZIPP_VAL_NULL;
                    return ZippStatus::Ok as i32;
                };
                let src = String::from_utf8_lossy(&bytes);
                match (st.ctx.compile_unit)(
                    Some(&dedup_key),
                    &display_path,
                    &src,
                    st.ctx.rt_slot,
                    base_id,
                    Some((mtime_nanos, file_len)),
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        let msg = format!("ParseError: {e}");
                        (host.vm_throw_error)(vm, msg.as_ptr(), msg.len());
                        return ZippStatus::RuntimeError as i32;
                    }
                }
            }
        };

        if protos.is_empty() {
            *out_ret = ZIPP_VAL_NULL;
            return ZippStatus::Ok as i32;
        }
        let zbc_funcs = zipp_bytecode::codec::encode_functions(&protos);
        (host.vm_eval_zbc_funcs)(vm, zbc_funcs.as_ptr(), zbc_funcs.len(), out_ret)
    }
}

extern "C" fn php_fs(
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
        let b_v = arg_at(argc, argv, 2);
        let b = if b_v == ZIPP_VAL_UNDEFINED {
            String::new()
        } else {
            to_str(host, vm, b_v).unwrap_or_default()
        };
        let Some(st) = get_state(host, vm, user_data) else {
            *out_ret = ZIPP_VAL_NULL;
            return ZippStatus::Ok as i32;
        };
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
        let ret = match op.as_str() {
            "read" => match std::fs::read(resolve(&a)) {
                Ok(bytes) => alloc_str(host, vm, &bytes_to_js_bstr(&bytes)),
                Err(_) => ZIPP_VAL_NULL,
            },
            "write" => {
                let bytes = js_bstr_to_bytes(&b);
                zipp_val_bool(std::fs::write(resolve(&a), &bytes).is_ok())
            }
            "append" => {
                let bytes = js_bstr_to_bytes(&b);
                let ok = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(resolve(&a))
                    .and_then(|mut f| f.write_all(&bytes))
                    .is_ok();
                zipp_val_bool(ok)
            }
            "exists" => zipp_val_bool(resolve(&a).exists()),
            "is_file" => zipp_val_bool(resolve(&a).is_file()),
            "is_dir" => zipp_val_bool(resolve(&a).is_dir()),
            "size" => match std::fs::metadata(resolve(&a)) {
                Ok(m) => zipp_val_f64(m.len() as f64),
                Err(_) => ZIPP_VAL_NULL,
            },
            "mtime" => match std::fs::metadata(resolve(&a))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            {
                Some(d) => zipp_val_f64(d.as_secs() as f64),
                None => ZIPP_VAL_NULL,
            },
            "stat" => match std::fs::metadata(resolve(&a)) {
                Ok(m) => {
                    let sz = m.len() as f64;
                    let mode = if m.is_dir() { 0o040755u32 as f64 } else { 0o100644u32 as f64 };
                    let mtime = m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as f64)
                        .unwrap_or(0.0);
                    let atime = m
                        .accessed()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as f64)
                        .unwrap_or(mtime);
                    let ctime = m
                        .created()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as f64)
                        .unwrap_or(mtime);
                    let vals = [
                        zipp_val_f64(0.0),
                        zipp_val_f64(0.0),
                        zipp_val_f64(mode),
                        zipp_val_f64(1.0),
                        zipp_val_f64(0.0),
                        zipp_val_f64(0.0),
                        zipp_val_f64(0.0),
                        zipp_val_f64(sz),
                        zipp_val_f64(atime),
                        zipp_val_f64(mtime),
                        zipp_val_f64(ctime),
                        zipp_val_f64(-1.0),
                        zipp_val_f64(-1.0),
                    ];
                    (host.vm_alloc_array)(vm, vals.as_ptr(), vals.len())
                }
                Err(_) => ZIPP_VAL_NULL,
            },
            "mkdir" => {
                let p = resolve(&a);
                let ok = if b == "1" {
                    std::fs::create_dir_all(p).is_ok()
                } else {
                    std::fs::create_dir(p).is_ok()
                };
                zipp_val_bool(ok)
            }
            // What is there of the standard input, at most 8 KiB; null at its end.
            "stdin" => {
                let mut buf = [0u8; 8192];
                match std::io::stdin().read(&mut buf) {
                    Ok(n) if n > 0 => alloc_str(host, vm, &bytes_to_js_bstr(&buf[..n])),
                    _ => ZIPP_VAL_NULL,
                }
            }
            "stderr" => zipp_val_bool(std::io::stderr().write_all(&js_bstr_to_bytes(&a)).is_ok()),
            // Sets the modification time to `b` seconds, or to now.
            "touch" => {
                let at = match b.parse::<i64>() {
                    Ok(s) if s >= 0 => UNIX_EPOCH.checked_add(Duration::from_secs(s as u64)),
                    Ok(s) => UNIX_EPOCH.checked_sub(Duration::from_secs(s.unsigned_abs())),
                    Err(_) => Some(SystemTime::now()),
                };
                let file = std::fs::OpenOptions::new().write(true).open(resolve(&a));
                zipp_val_bool(at.is_some_and(|at| file.and_then(|f| f.set_modified(at)).is_ok()))
            }
            "rmdir" => zipp_val_bool(std::fs::remove_dir(resolve(&a)).is_ok()),
            "unlink" => zipp_val_bool(std::fs::remove_file(resolve(&a)).is_ok()),
            "rename" => zipp_val_bool(std::fs::rename(resolve(&a), resolve(&b)).is_ok()),
            "copy" => zipp_val_bool(std::fs::copy(resolve(&a), resolve(&b)).is_ok()),
            "realpath" => match std::fs::canonicalize(resolve(&a)) {
                Ok(p) => {
                    let s = p.to_string_lossy().replace('\\', "/");
                    let s = s.strip_prefix("//?/").unwrap_or(&s).to_owned();
                    alloc_str(host, vm, &s)
                }
                Err(_) => ZIPP_VAL_NULL,
            },
            "cwd" => {
                let s = std::env::current_dir()
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|_| ".".to_owned());
                alloc_str(host, vm, &s)
            }
            "tmpdir" => {
                let s = std::env::temp_dir().to_string_lossy().replace('\\', "/");
                alloc_str(host, vm, &s)
            }
            "glob" => {
                let flags: u32 = b.parse().unwrap_or(0);
                let matched = php_glob_native(&a, &base, flags);
                let arr = (host.vm_alloc_array)(vm, std::ptr::null(), 0);
                let depth = (host.vm_root_push)(vm, arr);
                for s in &matched {
                    let sv = alloc_str(host, vm, s);
                    (host.vm_array_push)(vm, arr, sv);
                }
                (host.vm_root_pop)(vm, depth);
                arr
            }
            "scandir" => match std::fs::read_dir(resolve(&a)) {
                Ok(rd) => {
                    let mut names: Vec<String> = vec![".".to_owned(), "..".to_owned()];
                    for ent in rd.flatten() {
                        if let Some(n) = ent.file_name().to_str() {
                            names.push(n.to_owned());
                        }
                    }
                    names.sort();
                    let arr = (host.vm_alloc_array)(vm, std::ptr::null(), 0);
                    let depth = (host.vm_root_push)(vm, arr);
                    for s in &names {
                        let sv = alloc_str(host, vm, s);
                        (host.vm_array_push)(vm, arr, sv);
                    }
                    (host.vm_root_pop)(vm, depth);
                    arr
                }
                Err(_) => ZIPP_VAL_NULL,
            },
            _ => ZIPP_VAL_NULL,
        };
        *out_ret = ret;
        ZippStatus::Ok as i32
    }
}

extern "C" fn php_crypto(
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
        let a_v = arg_at(argc, argv, 1);
        let b_v = arg_at(argc, argv, 2);
        let c_v = arg_at(argc, argv, 3);
        match op.as_str() {
            "hash" => {
                let algo = to_str(host, vm, a_v).unwrap_or_default();
                let data = js_bstr_to_bytes(&to_str(host, vm, b_v).unwrap_or_default());
                let binary = (host.vm_truthy)(vm, c_v) != 0;
                let Some(digest) = compute_hash(&algo, &data) else {
                    let msg = "ValueError: hash(): Argument #1 ($algo) must be a valid hashing algorithm";
                    (host.vm_throw_error)(vm, msg.as_ptr(), msg.len());
                    return ZippStatus::RuntimeError as i32;
                };
                let out = if binary {
                    bytes_to_js_bstr(&digest)
                } else {
                    hex_encode(&digest)
                };
                *out_ret = alloc_str(host, vm, &out);
                ZippStatus::Ok as i32
            }
            "hmac" => {
                let algo = to_str(host, vm, a_v).unwrap_or_default();
                let data = js_bstr_to_bytes(&to_str(host, vm, b_v).unwrap_or_default());
                let kf = to_str(host, vm, c_v).unwrap_or_default();
                let (key_str, bin_flag) = kf.rsplit_once('\0').unwrap_or((&kf, "0"));
                let key = js_bstr_to_bytes(key_str);
                let binary = bin_flag == "1";
                let Some(digest) = compute_hmac(&algo, &key, &data) else {
                    let msg = "ValueError: hash_hmac(): Argument #1 ($algo) must be a valid cryptographic hashing algorithm";
                    (host.vm_throw_error)(vm, msg.as_ptr(), msg.len());
                    return ZippStatus::RuntimeError as i32;
                };
                let out = if binary {
                    bytes_to_js_bstr(&digest)
                } else {
                    hex_encode(&digest)
                };
                *out_ret = alloc_str(host, vm, &out);
                ZippStatus::Ok as i32
            }
            "pbkdf2" => {
                let pw = js_bstr_to_bytes(&to_str(host, vm, a_v).unwrap_or_default());
                let salt = js_bstr_to_bytes(&to_str(host, vm, b_v).unwrap_or_default());
                let iters = (to_num(host, vm, c_v).unwrap_or(1000.0) as u32).clamp(1, 500_000);
                let dk = pbkdf2_hmac_sha256(&pw, &salt, iters, 32);
                *out_ret = alloc_str(host, vm, &hex_encode(&dk));
                ZippStatus::Ok as i32
            }
            "crc32" => {
                let data = js_bstr_to_bytes(&to_str(host, vm, a_v).unwrap_or_default());
                let c = crc32_ieee(&data);
                *out_ret = (host.vm_alloc_bigint_u64)(vm, c as u64);
                ZippStatus::Ok as i32
            }
            "random_bytes" => {
                let n = (to_num(host, vm, a_v).unwrap_or(16.0) as usize).min(1 << 20);
                let mut bytes = Vec::with_capacity(n);
                if let Some(st) = get_state(host, vm, user_data) {
                    while bytes.len() < n {
                        let r = st.next_rand_u64().to_le_bytes();
                        let take = (n - bytes.len()).min(8);
                        bytes.extend_from_slice(&r[..take]);
                    }
                } else {
                    bytes.resize(n, 0);
                }
                *out_ret = alloc_str(host, vm, &bytes_to_js_bstr(&bytes));
                ZippStatus::Ok as i32
            }
            "aes_encrypt" | "aes_decrypt" => {
                let len = (host.vm_array_len)(vm, a_v);
                if len < 7 {
                    *out_ret = ZIPP_VAL_FALSE;
                    return ZippStatus::Ok as i32;
                }
                let mut items = Vec::with_capacity(len as usize);
                for i in 0..len as usize {
                    let mut elem = ZIPP_VAL_UNDEFINED;
                    let _ = (host.vm_array_get)(vm, a_v, i, &mut elem);
                    items.push(elem);
                }
                let algo = to_str(host, vm, items[0]).unwrap_or_default();
                let data = js_bstr_to_bytes(&to_str(host, vm, items[1]).unwrap_or_default());
                let key = js_bstr_to_bytes(&to_str(host, vm, items[2]).unwrap_or_default());
                let iv = js_bstr_to_bytes(&to_str(host, vm, items[3]).unwrap_or_default());
                let opts = to_num(host, vm, items[4]).unwrap_or(0.0) as u32;
                let aad = js_bstr_to_bytes(&to_str(host, vm, items[5]).unwrap_or_default());
                if op == "aes_encrypt" {
                    let tag_len = to_num(host, vm, items[6]).unwrap_or(16.0) as usize;
                    match php_aes::aes_encrypt(&algo, &data, &key, &iv, opts, &aad, tag_len) {
                        Some((ct, Some(tag))) => {
                            let arr = (host.vm_alloc_array)(vm, std::ptr::null(), 0);
                            let d = (host.vm_root_push)(vm, arr);
                            let ct_v = alloc_str(host, vm, &bytes_to_js_bstr(&ct));
                            (host.vm_array_push)(vm, arr, ct_v);
                            let tag_v = alloc_str(host, vm, &bytes_to_js_bstr(&tag));
                            (host.vm_array_push)(vm, arr, tag_v);
                            (host.vm_root_pop)(vm, d);
                            *out_ret = arr;
                        }
                        Some((ct, None)) => {
                            *out_ret = alloc_str(host, vm, &bytes_to_js_bstr(&ct));
                        }
                        None => *out_ret = ZIPP_VAL_FALSE,
                    }
                } else {
                    let tag = js_bstr_to_bytes(&to_str(host, vm, items[6]).unwrap_or_default());
                    match php_aes::aes_decrypt(&algo, &data, &key, &iv, opts, &aad, &tag) {
                        Some(pt) => *out_ret = alloc_str(host, vm, &bytes_to_js_bstr(&pt)),
                        None => *out_ret = ZIPP_VAL_FALSE,
                    }
                }
                ZippStatus::Ok as i32
            }
            _ => {
                *out_ret = ZIPP_VAL_NULL;
                ZippStatus::Ok as i32
            }
        }
    }
}

extern "C" fn php_env(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    _argc: u32,
    _argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host;
        let obj = (host.vm_alloc_object)(vm);
        let depth = (host.vm_root_push)(vm, obj);
        if let Some(st) = get_state(host, vm, user_data) {
            if st.ctx.allow_native_fs && (host.vm_is_sandbox)(vm) == 0 {
                for (k, v) in std::env::vars_os() {
                    if let (Some(k), Some(v)) = (k.to_str(), v.to_str()) {
                        let sv = alloc_str(host, vm, v);
                        let _ = (host.vm_set_prop)(vm, obj, k.as_ptr(), k.len(), sv);
                    }
                }
            }
            for (k, v) in &st.ctx.env {
                let sv = alloc_str(host, vm, v);
                let _ = (host.vm_set_prop)(vm, obj, k.as_ptr(), k.len(), sv);
            }
        }
        (host.vm_root_pop)(vm, depth);
        *out_ret = obj;
        ZippStatus::Ok as i32
    }
}

extern "C" fn php_sapi(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host;
        let Ok(kind) = to_str(host, vm, arg_at(argc, argv, 0)) else {
            return ZippStatus::RuntimeError as i32;
        };
        let Some(st) = get_state(host, vm, user_data) else {
            *out_ret = ZIPP_VAL_NULL;
            return ZippStatus::Ok as i32;
        };
        let ret = match kind.as_str() {
            "request" => match &st.ctx.sapi_request_json {
                Some(json) => alloc_str(host, vm, json),
                None => ZIPP_VAL_NULL,
            },
            "cli_info" => {
                let mut argv_json = String::from("[");
                for (i, a) in st.ctx.argv.iter().enumerate() {
                    if i > 0 {
                        argv_json.push(',');
                    }
                    push_json_escaped(&mut argv_json, a);
                }
                argv_json.push(']');
                let mut out = String::from("{\"script\":");
                push_json_escaped(&mut out, &st.ctx.file);
                out.push_str(",\"argv\":");
                out.push_str(&argv_json);
                out.push('}');
                alloc_str(host, vm, &out)
            }
            _ => ZIPP_VAL_NULL,
        };
        *out_ret = ret;
        ZippStatus::Ok as i32
    }
}

unsafe fn read_js_array(host: &ZippHostVtable, vm: *mut c_void, v: ZippVal) -> Vec<ZippVal> {
    let len = (host.vm_array_len)(vm, v);
    if len <= 0 {
        return Vec::new();
    }
    let mut items = Vec::with_capacity(len as usize);
    for i in 0..len as usize {
        let mut elem = ZIPP_VAL_UNDEFINED;
        let _ = (host.vm_array_get)(vm, v, i, &mut elem);
        items.push(elem);
    }
    items
}

extern "C" fn php_gd_fn(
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
        let Some(st) = get_state(host, vm, user_data) else {
            *out_ret = ZIPP_VAL_NULL;
            return ZippStatus::Ok as i32;
        };
        let ret = match op.as_str() {
            "probe" => {
                let bytes = js_bstr_to_bytes(&to_str(host, vm, arg_at(argc, argv, 1)).unwrap_or_default());
                match php_gd::probe_image_info(&bytes) {
                    Some(info) => {
                        let arr = (host.vm_alloc_array)(vm, std::ptr::null(), 0);
                        let d = (host.vm_root_push)(vm, arr);
                        (host.vm_array_push)(vm, arr, zipp_val_f64(info.width as f64));
                        (host.vm_array_push)(vm, arr, zipp_val_f64(info.height as f64));
                        (host.vm_array_push)(vm, arr, zipp_val_f64(info.imagetype as f64));
                        (host.vm_array_push)(vm, arr, zipp_val_f64(info.bits as f64));
                        let ch_v = info.channels.map(|c| zipp_val_f64(c as f64)).unwrap_or(ZIPP_VAL_NULL);
                        (host.vm_array_push)(vm, arr, ch_v);
                        let mime_v = alloc_str(host, vm, info.mime);
                        (host.vm_array_push)(vm, arr, mime_v);
                        (host.vm_root_pop)(vm, d);
                        arr
                    }
                    None => ZIPP_VAL_NULL,
                }
            }
            "decode" => {
                let bytes = js_bstr_to_bytes(&to_str(host, vm, arg_at(argc, argv, 1)).unwrap_or_default());
                let kind = to_str(host, vm, arg_at(argc, argv, 2)).unwrap_or_default();
                let res = match kind.as_str() {
                    "jpeg" => php_gd::decode_jpeg(&bytes),
                    "png" => php_gd::decode_png(&bytes),
                    "gif" => php_gd::decode_gif(&bytes),
                    "bmp" => php_gd::decode_bmp(&bytes),
                    _ => php_gd::decode_any(&bytes),
                };
                match res {
                    Ok(img) => {
                        let (w, h) = (img.width, img.height);
                        match st.gd_store(img) {
                            Some(id) => {
                                let vals = [zipp_val_f64(id as f64), zipp_val_f64(w as f64), zipp_val_f64(h as f64)];
                                (host.vm_alloc_array)(vm, vals.as_ptr(), vals.len())
                            }
                            None => ZIPP_VAL_NULL,
                        }
                    }
                    Err(_) => ZIPP_VAL_NULL,
                }
            }
            "create" => {
                let w = to_num(host, vm, arg_at(argc, argv, 1)).unwrap_or(0.0) as i64;
                let h = to_num(host, vm, arg_at(argc, argv, 2)).unwrap_or(0.0) as i64;
                if w <= 0 || h <= 0 {
                    ZIPP_VAL_NULL
                } else if let Some(img) = php_gd::GdImage::new_truecolor(w as u32, h as u32) {
                    st.gd_store(img)
                        .map(|id| zipp_val_f64(id as f64))
                        .unwrap_or(ZIPP_VAL_NULL)
                } else {
                    ZIPP_VAL_NULL
                }
            }
            "size" => {
                let id = to_num(host, vm, arg_at(argc, argv, 1)).unwrap_or(0.0) as usize;
                match st.gd_get(id) {
                    Some(img) => {
                        let vals = [zipp_val_f64(img.width as f64), zipp_val_f64(img.height as f64)];
                        (host.vm_alloc_array)(vm, vals.as_ptr(), vals.len())
                    }
                    None => ZIPP_VAL_NULL,
                }
            }
            "copy_resampled" | "copy_resized" => {
                let p = read_js_array(host, vm, arg_at(argc, argv, 1));
                if p.len() < 10 {
                    ZIPP_VAL_FALSE
                } else {
                    let dst_id = to_num(host, vm, p[0]).unwrap_or(0.0) as usize;
                    let src_id = to_num(host, vm, p[1]).unwrap_or(0.0) as usize;
                    let dx = to_num(host, vm, p[2]).unwrap_or(0.0) as i32;
                    let dy = to_num(host, vm, p[3]).unwrap_or(0.0) as i32;
                    let sx = to_num(host, vm, p[4]).unwrap_or(0.0) as i32;
                    let sy = to_num(host, vm, p[5]).unwrap_or(0.0) as i32;
                    let dw = to_num(host, vm, p[6]).unwrap_or(0.0) as i32;
                    let dh = to_num(host, vm, p[7]).unwrap_or(0.0) as i32;
                    let sw = to_num(host, vm, p[8]).unwrap_or(0.0) as i32;
                    let sh = to_num(host, vm, p[9]).unwrap_or(0.0) as i32;
                    if let Some((sw_full, sh_full, s_rgba)) = st
                        .gd_get(src_id)
                        .map(|s| (s.width, s.height, s.rgba.clone()))
                    {
                        if let Some(dst) = st.gd_get_mut(dst_id) {
                            if op == "copy_resampled" {
                                php_gd::copy_resampled(dst, sw_full, sh_full, &s_rgba, dx, dy, sx, sy, dw, dh, sw, sh);
                            } else {
                                php_gd::copy_resized(dst, sw_full, sh_full, &s_rgba, dx, dy, sx, sy, dw, dh, sw, sh);
                            }
                            ZIPP_VAL_TRUE
                        } else {
                            ZIPP_VAL_FALSE
                        }
                    } else {
                        ZIPP_VAL_FALSE
                    }
                }
            }
            "rotate" => {
                let id = to_num(host, vm, arg_at(argc, argv, 1)).unwrap_or(0.0) as usize;
                let angle = to_num(host, vm, arg_at(argc, argv, 2)).unwrap_or(0.0);
                let bg = to_num(host, vm, arg_at(argc, argv, 3)).unwrap_or(0.0) as i64;
                if let Some(rot) = st.gd_get(id).and_then(|s| php_gd::rotate(s, angle, bg)) {
                    let (w, h) = (rot.width, rot.height);
                    st.gd_store(rot)
                        .map(|new_id| {
                            let vals = [zipp_val_f64(new_id as f64), zipp_val_f64(w as f64), zipp_val_f64(h as f64)];
                            (host.vm_alloc_array)(vm, vals.as_ptr(), vals.len())
                        })
                        .unwrap_or(ZIPP_VAL_NULL)
                } else {
                    ZIPP_VAL_NULL
                }
            }
            "flip" => {
                let id = to_num(host, vm, arg_at(argc, argv, 1)).unwrap_or(0.0) as usize;
                let mode = to_num(host, vm, arg_at(argc, argv, 2)).unwrap_or(0.0) as i32;
                st.gd_get_mut(id)
                    .map(|img| zipp_val_bool(php_gd::flip(img, mode)))
                    .unwrap_or(ZIPP_VAL_FALSE)
            }
            "encode_jpeg" => {
                let id = to_num(host, vm, arg_at(argc, argv, 1)).unwrap_or(0.0) as usize;
                let quality = to_num(host, vm, arg_at(argc, argv, 2)).unwrap_or(-1.0) as i32;
                match st.gd_get(id) {
                    Some(img) => {
                        let bytes = php_gd::encode_jpeg(img, quality);
                        alloc_str(host, vm, &bytes_to_js_bstr(&bytes))
                    }
                    None => ZIPP_VAL_NULL,
                }
            }
            "encode_png" => {
                let id = to_num(host, vm, arg_at(argc, argv, 1)).unwrap_or(0.0) as usize;
                let quality = to_num(host, vm, arg_at(argc, argv, 2)).unwrap_or(-1.0) as i32;
                match st.gd_get(id).and_then(|img| php_gd::encode_png(img, quality).ok()) {
                    Some(bytes) => alloc_str(host, vm, &bytes_to_js_bstr(&bytes)),
                    None => ZIPP_VAL_NULL,
                }
            }
            "destroy" => {
                let id = to_num(host, vm, arg_at(argc, argv, 1)).unwrap_or(0.0) as usize;
                if id == 0 || id > st.gd_images.len() {
                    ZIPP_VAL_FALSE
                } else {
                    zipp_val_bool(st.gd_images[id - 1].take().is_some())
                }
            }
            "fill" => {
                let p = read_js_array(host, vm, arg_at(argc, argv, 1));
                if p.len() < 4 {
                    ZIPP_VAL_FALSE
                } else {
                    let id = to_num(host, vm, p[0]).unwrap_or(0.0) as usize;
                    let x = to_num(host, vm, p[1]).unwrap_or(0.0) as i32;
                    let y = to_num(host, vm, p[2]).unwrap_or(0.0) as i32;
                    let color = to_num(host, vm, p[3]).unwrap_or(0.0) as i64;
                    if let Some(img) = st.gd_get_mut(id) {
                        php_gd::flood_fill(img, x, y, color);
                        ZIPP_VAL_TRUE
                    } else {
                        ZIPP_VAL_FALSE
                    }
                }
            }
            "filled_rect" => {
                let p = read_js_array(host, vm, arg_at(argc, argv, 1));
                if p.len() < 6 {
                    ZIPP_VAL_FALSE
                } else {
                    let id = to_num(host, vm, p[0]).unwrap_or(0.0) as usize;
                    let x1 = to_num(host, vm, p[1]).unwrap_or(0.0) as i32;
                    let y1 = to_num(host, vm, p[2]).unwrap_or(0.0) as i32;
                    let x2 = to_num(host, vm, p[3]).unwrap_or(0.0) as i32;
                    let y2 = to_num(host, vm, p[4]).unwrap_or(0.0) as i32;
                    let color = to_num(host, vm, p[5]).unwrap_or(0.0) as i64;
                    if let Some(img) = st.gd_get_mut(id) {
                        php_gd::fill_rect(img, x1, y1, x2, y2, color);
                        ZIPP_VAL_TRUE
                    } else {
                        ZIPP_VAL_FALSE
                    }
                }
            }
            "color_at" => {
                let id = to_num(host, vm, arg_at(argc, argv, 1)).unwrap_or(0.0) as usize;
                let x = to_num(host, vm, arg_at(argc, argv, 2)).unwrap_or(-1.0) as i32;
                let y = to_num(host, vm, arg_at(argc, argv, 3)).unwrap_or(-1.0) as i32;
                match st.gd_get(id) {
                    Some(img) if x >= 0 && y >= 0 && (x as u32) < img.width && (y as u32) < img.height => {
                        let o = ((y as usize) * (img.width as usize) + (x as usize)) * 4;
                        let px = [img.rgba[o], img.rgba[o + 1], img.rgba[o + 2], img.rgba[o + 3]];
                        (host.vm_alloc_bigint_u64)(vm, php_gd::rgba_to_gd_color(px) as u64)
                    }
                    _ => ZIPP_VAL_FALSE,
                }
            }
            "set_pixel" => {
                let p = read_js_array(host, vm, arg_at(argc, argv, 1));
                if p.len() < 4 {
                    ZIPP_VAL_FALSE
                } else {
                    let id = to_num(host, vm, p[0]).unwrap_or(0.0) as usize;
                    let x = to_num(host, vm, p[1]).unwrap_or(-1.0) as i32;
                    let y = to_num(host, vm, p[2]).unwrap_or(-1.0) as i32;
                    let color = to_num(host, vm, p[3]).unwrap_or(0.0) as i64;
                    match st.gd_get_mut(id) {
                        Some(img) if x >= 0 && y >= 0 && (x as u32) < img.width && (y as u32) < img.height => {
                            let o = ((y as usize) * (img.width as usize) + (x as usize)) * 4;
                            let px = php_gd::gd_color_to_rgba(color);
                            img.rgba[o..o + 4].copy_from_slice(&px);
                            ZIPP_VAL_TRUE
                        }
                        _ => ZIPP_VAL_FALSE,
                    }
                }
            }
            "set_alpha_blending" => {
                let id = to_num(host, vm, arg_at(argc, argv, 1)).unwrap_or(0.0) as usize;
                let enable = (host.vm_truthy)(vm, arg_at(argc, argv, 2)) != 0;
                if let Some(img) = st.gd_get_mut(id) {
                    img.alpha_blending = enable;
                    ZIPP_VAL_TRUE
                } else {
                    ZIPP_VAL_FALSE
                }
            }
            "set_save_alpha" => {
                let id = to_num(host, vm, arg_at(argc, argv, 1)).unwrap_or(0.0) as usize;
                let enable = (host.vm_truthy)(vm, arg_at(argc, argv, 2)) != 0;
                if let Some(img) = st.gd_get_mut(id) {
                    img.save_alpha = enable;
                    ZIPP_VAL_TRUE
                } else {
                    ZIPP_VAL_FALSE
                }
            }
            _ => ZIPP_VAL_NULL,
        };
        *out_ret = ret;
        ZippStatus::Ok as i32
    }
}

const PHP_GLOB_MARK: u32 = 2;
const PHP_GLOB_NOSORT: u32 = 4;
const PHP_GLOB_NOCHECK: u32 = 16;
const PHP_GLOB_NOESCAPE: u32 = 64;
const PHP_GLOB_BRACE: u32 = 1024;
const PHP_GLOB_ONLYDIR: u32 = 8192;

fn expand_glob_braces(pattern: &str, no_escape: bool) -> Vec<String> {
    let bytes = pattern.as_bytes();
    let mut open = None;
    let mut i = 0;
    while i < bytes.len() {
        if !no_escape && bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'{' {
            open = Some(i);
            break;
        }
        i += 1;
    }
    let Some(start) = open else {
        return vec![pattern.to_owned()];
    };
    let mut depth = 0usize;
    let mut splits = Vec::new();
    let mut end = None;
    let mut j = start + 1;
    let mut seg_start = j;
    while j < bytes.len() {
        if !no_escape && bytes[j] == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        if bytes[j] == b'{' {
            depth += 1;
        } else if bytes[j] == b'}' {
            if depth == 0 {
                splits.push(&pattern[seg_start..j]);
                end = Some(j);
                break;
            }
            depth -= 1;
        } else if bytes[j] == b',' && depth == 0 {
            splits.push(&pattern[seg_start..j]);
            seg_start = j + 1;
        }
        j += 1;
    }
    let Some(close) = end else {
        return vec![pattern.to_owned()];
    };
    let prefix = &pattern[..start];
    let suffix = &pattern[close + 1..];
    let mut out = Vec::new();
    for alt in splits {
        let joined = format!("{prefix}{alt}{suffix}");
        for expanded in expand_glob_braces(&joined, no_escape) {
            if out.len() >= 1024 {
                return out;
            }
            out.push(expanded);
        }
    }
    out
}

fn glob_match_segment(pat: &str, text: &str, no_escape: bool) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    if t.first() == Some(&'.') && p.first() != Some(&'.') {
        return false;
    }
    fn rec(p: &[char], t: &[char], no_escape: bool) -> bool {
        let mut pi = 0;
        let mut ti = 0;
        while pi < p.len() {
            let pc = p[pi];
            if !no_escape && pc == '\\' && pi + 1 < p.len() {
                pi += 1;
                if ti >= t.len() || t[ti] != p[pi] {
                    return false;
                }
                pi += 1;
                ti += 1;
                continue;
            }
            if pc == '*' {
                while pi + 1 < p.len() && p[pi + 1] == '*' {
                    pi += 1;
                }
                pi += 1;
                if pi == p.len() {
                    return true;
                }
                for k in ti..=t.len() {
                    if rec(&p[pi..], &t[k..], no_escape) {
                        return true;
                    }
                }
                return false;
            }
            if ti >= t.len() {
                return false;
            }
            if pc == '?' {
                pi += 1;
                ti += 1;
            } else if pc == '[' {
                let mut j = pi + 1;
                let neg = j < p.len() && (p[j] == '!' || p[j] == '^');
                if neg {
                    j += 1;
                }
                let mut matched = false;
                let mut closed = false;
                while j < p.len() {
                    if p[j] == ']' && j > pi + 1 + usize::from(neg) {
                        closed = true;
                        break;
                    }
                    let c1 = p[j];
                    if j + 2 < p.len() && p[j + 1] == '-' && p[j + 2] != ']' {
                        let c2 = p[j + 2];
                        if t[ti] >= c1 && t[ti] <= c2 {
                            matched = true;
                        }
                        j += 3;
                    } else {
                        if t[ti] == c1 {
                            matched = true;
                        }
                        j += 1;
                    }
                }
                if !closed {
                    if t[ti] != '[' {
                        return false;
                    }
                    pi += 1;
                    ti += 1;
                } else {
                    if matched == neg {
                        return false;
                    }
                    pi = j + 1;
                    ti += 1;
                }
            } else {
                if t[ti] != pc {
                    return false;
                }
                pi += 1;
                ti += 1;
            }
        }
        ti == t.len()
    }
    rec(&p, &t, no_escape)
}

fn php_glob_native(pattern: &str, base_dir: &str, flags: u32) -> Vec<String> {
    let no_escape = (flags & PHP_GLOB_NOESCAPE) != 0;
    let only_dir = (flags & PHP_GLOB_ONLYDIR) != 0;
    let mark = (flags & PHP_GLOB_MARK) != 0;
    let patterns = if (flags & PHP_GLOB_BRACE) != 0 {
        expand_glob_braces(pattern, no_escape)
    } else {
        vec![pattern.to_owned()]
    };
    let mut results: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for pat in &patterns {
        let p_slash = pat.replace('\\', "/");
        let (root_disk, root_disp, rest): (PathBuf, String, &str) =
            if p_slash.len() >= 2 && p_slash.as_bytes()[1] == b':' {
                let drv = &p_slash[..2];
                let after = p_slash[2..].trim_start_matches('/');
                (PathBuf::from(format!("{drv}/")), format!("{drv}/"), after)
            } else if let Some(after) = p_slash.strip_prefix('/') {
                (PathBuf::from("/"), "/".to_owned(), after)
            } else {
                let b = if base_dir.is_empty() || base_dir == "." {
                    PathBuf::from(".")
                } else {
                    PathBuf::from(base_dir)
                };
                (b, String::new(), p_slash.as_str())
            };
        let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        if segs.is_empty() {
            continue;
        }
        let mut stack: Vec<(PathBuf, String, usize)> = vec![(root_disk, root_disp, 0)];
        while let Some((cur_disk, cur_disp, depth)) = stack.pop() {
            let seg = segs[depth];
            let is_last = depth + 1 == segs.len();
            let has_magic = seg.contains('*') || seg.contains('?') || seg.contains('[');
            if !has_magic {
                let next_disk = cur_disk.join(seg);
                let Ok(meta) = std::fs::metadata(&next_disk) else {
                    continue;
                };
                let next_disp = if cur_disp.is_empty() || cur_disp.ends_with('/') {
                    format!("{cur_disp}{seg}")
                } else {
                    format!("{cur_disp}/{seg}")
                };
                if is_last {
                    let is_dir = meta.is_dir();
                    if only_dir && !is_dir {
                        continue;
                    }
                    let mut final_disp = next_disp;
                    if mark && is_dir && !final_disp.ends_with('/') {
                        final_disp.push('/');
                    }
                    if seen.insert(final_disp.clone()) {
                        results.push(final_disp);
                    }
                } else if meta.is_dir() {
                    stack.push((next_disk, next_disp, depth + 1));
                }
            } else if let Ok(rd) = std::fs::read_dir(&cur_disk) {
                for ent in rd.flatten() {
                    let Some(name) = ent.file_name().to_str().map(|s| s.to_owned()) else {
                        continue;
                    };
                    if !glob_match_segment(seg, &name, no_escape) {
                        continue;
                    }
                    let next_disk = ent.path();
                    let is_dir = ent.file_type().map(|t| t.is_dir()).unwrap_or(false)
                        || next_disk.is_dir();
                    let next_disp = if cur_disp.is_empty() || cur_disp.ends_with('/') {
                        format!("{cur_disp}{name}")
                    } else {
                        format!("{cur_disp}/{name}")
                    };
                    if is_last {
                        if only_dir && !is_dir {
                            continue;
                        }
                        let mut final_disp = next_disp;
                        if mark && is_dir && !final_disp.ends_with('/') {
                            final_disp.push('/');
                        }
                        if seen.insert(final_disp.clone()) {
                            results.push(final_disp);
                        }
                    } else if is_dir {
                        stack.push((next_disk, next_disp, depth + 1));
                    }
                }
            }
        }
    }
    if results.is_empty() && (flags & PHP_GLOB_NOCHECK) != 0 {
        return patterns;
    }
    if (flags & PHP_GLOB_NOSORT) == 0 {
        results.sort();
    }
    results
}

// ---- Path resolution & crypto helpers ----

fn resolve_native_php_file(
    base_dir: &str,
    req_path: &str,
    cur_dir: &str,
) -> Option<(String, String, PathBuf, u128, u64)> {
    let candidates = {
        let p = Path::new(req_path);
        if p.is_absolute() {
            vec![p.to_path_buf()]
        } else {
            let mut c = Vec::new();
            if !cur_dir.is_empty() && cur_dir != "." {
                c.push(Path::new(cur_dir).join(req_path));
            }
            if !base_dir.is_empty() && base_dir != "." {
                c.push(Path::new(base_dir).join(req_path));
            }
            c.push(p.to_path_buf());
            c
        }
    };
    for cand in candidates {
        if let Ok(meta) = std::fs::metadata(&cand) {
            if meta.is_file() {
                let canon = std::fs::canonicalize(&cand).unwrap_or(cand);
                let raw = canon.to_string_lossy().replace('\\', "/");
                let disp = raw.strip_prefix("//?/").unwrap_or(&raw).to_owned();
                let dedup = if cfg!(windows) {
                    disp.to_ascii_lowercase()
                } else {
                    disp.clone()
                };
                let mtime_nanos = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                return Some((dedup, disp, canon, mtime_nanos, meta.len()));
            }
        }
    }
    None
}

fn push_json_escaped(out: &mut String, s: &str) {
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

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize()
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for i in 0..80 {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 20];
    for (i, &w) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
    }
    out
}

fn sha512(data: &[u8]) -> [u8; 64] {
    sha512_from(
        [
            0x6a09e667f3bcc908, 0xbb67ae8584caa73b, 0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1,
            0x510e527fade682d1, 0x9b05688c2b3e6c1f, 0x1f83d9abfb41bd6b, 0x5be0cd19137e2179,
        ],
        data,
    )
}

/// SHA-384 is SHA-512 from another start state, cut to 48 bytes.
fn sha384(data: &[u8]) -> Vec<u8> {
    let full = sha512_from(
        [
            0xcbbb9d5dc1059ed8, 0x629a292a367cd507, 0x9159015a3070dd17, 0x152fecd8f70e5939,
            0x67332667ffc00b31, 0x8eb44a8768581511, 0xdb0c2e0d64f98fa7, 0x47b5481dbefa4fa4,
        ],
        data,
    );
    full[..48].to_vec()
}

fn sha512_from(mut h: [u64; 8], data: &[u8]) -> [u8; 64] {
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

fn compute_hash(algo: &str, data: &[u8]) -> Option<Vec<u8>> {
    match algo.to_ascii_lowercase().as_str() {
        "md5" => Some(md5(data).to_vec()),
        "sha1" => Some(sha1(data).to_vec()),
        "sha256" => Some(sha256(data).to_vec()),
        "sha384" => Some(sha384(data)),
        "sha512" => Some(sha512(data).to_vec()),
        "crc32b" => Some(crc32_ieee(data).to_be_bytes().to_vec()),
        _ => None,
    }
}

fn compute_hmac(algo: &str, key: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    let block = match algo.to_ascii_lowercase().as_str() {
        "md5" | "sha1" | "sha256" => 64,
        "sha384" | "sha512" => 128,
        _ => return None,
    };
    let mut k = vec![0u8; block];
    if key.len() > block {
        let hashed = compute_hash(algo, key)?;
        k[..hashed.len()].copy_from_slice(&hashed);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = vec![0x36u8; block];
    let mut opad = vec![0x5cu8; block];
    for i in 0..block {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Vec::with_capacity(block + data.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(data);
    let ih = compute_hash(algo, &inner)?;
    let mut outer = Vec::with_capacity(block + ih.len());
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&ih);
    compute_hash(algo, &outer)
}

fn pbkdf2_hmac_sha256(pw: &[u8], salt: &[u8], iters: u32, dk_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(dk_len);
    let mut block_idx = 1u32;
    while out.len() < dk_len {
        let mut msg = Vec::with_capacity(salt.len() + 4);
        msg.extend_from_slice(salt);
        msg.extend_from_slice(&block_idx.to_be_bytes());
        let mut u = compute_hmac("sha256", pw, &msg).unwrap();
        let mut t = u.clone();
        for _ in 1..iters {
            u = compute_hmac("sha256", pw, &u).unwrap();
            for i in 0..t.len() {
                t[i] ^= u[i];
            }
        }
        out.extend_from_slice(&t);
        block_idx += 1;
    }
    out.truncate(dk_len);
    out
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}
