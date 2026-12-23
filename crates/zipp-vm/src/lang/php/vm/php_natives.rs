//! Private VM natives for the PHP frontend (`__zipp_php_*`).
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`-compatible across native,
//! `safe-sandbox`, and `wasm32`). Bound by global slot ONLY when
//! `Program::php_natives == true`.

use super::*;
use crate::heap::{HeapObj, ObjMap, PropAttr};
use crate::value::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Maximum bytes retained in a sandboxed PHP VM's in-memory writable VFS overlay.
const MAX_PHP_VFS_OVERLAY_BYTES: usize = 64 * 1024 * 1024;

/// Convert a PHP byte-string (Latin-1 code units U+0000..=U+00FF) to raw bytes.
fn js_bstr_to_bytes(s: &str) -> Vec<u8> {
    if s.is_ascii() {
        return s.as_bytes().to_vec();
    }
    s.chars().map(|c| (c as u32 & 0xFF) as u8).collect()
}

/// Convert raw bytes into a PHP byte-string (Latin-1 code units U+0000..=U+00FF).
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

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xF) as usize] as char);
    }
    out
}

impl<'p> Vm<'p> {
    pub(crate) fn php_native_call(&mut self, id: u16, args: &[Value]) -> Result<Value, Thrown> {
        let arg = |i: usize| args.get(i).copied().unwrap_or(Value::UNDEFINED);
        match id {
            native::PHP_OUTPUT => self.php_output_native(arg(0)),
            native::PHP_INCLUDE => self.php_include_native(arg(0), arg(1), arg(2)),
            native::PHP_FS => self.php_fs_native(arg(0), arg(1), arg(2), arg(3)),
            native::PHP_CRYPTO => self.php_crypto_native(arg(0), arg(1), arg(2), arg(3)),
            native::PHP_ENV => self.php_env_native(),
            native::PHP_SAPI => self.php_sapi_native(arg(0)),
            native::PHP_MAP_KV => self.php_map_kv_native(arg(0)),
            native::PHP_SQL => self.php_sql_native(arg(0), arg(1), arg(2), arg(3)),
            native::PHP_GD => self.php_gd_native(args),
            native::PHP_FAST_INIT => self.php_fast_init_native(args),
            native::PHP_ARR_LIT => self.php_arr_lit_native(args),
            native::PHP_ARR_MAP_LIT => self.php_arr_map_lit_native(args),
            native::PHP_UNPACK => self.php_unpack_native(args),
            native::PHP_JSON_ENCODE => self.php_json_encode_native(args),
            native::PHP_JSON_DECODE => self.php_json_decode_native(args),
            native::PHP_STR_REPLACE => self.php_str_replace_native(args),
            native::PHP_PREG_MATCH => self.php_preg_match_native(args),
            native::PHP_OPENSSL_ENC => self.php_openssl_enc_native(args),
            native::PHP_OPENSSL_DEC => self.php_openssl_dec_native(args),
            native::PHP_STRLEN => self.php_strlen_native(args),
            native::PHP_COUNT => self.php_count_native(args),
            native::PHP_ARR_GET => self.php_arr_get_native(args),
            _ => Err(Thrown::from_static("InternalError: unknown PHP native")),
        }
    }

    fn php_output_native(&mut self, chunk: Value) -> Result<Value, Thrown> {
        let s = self.to_js_string(chunk)?;
        let bytes = js_bstr_to_bytes(&s);
        let stream_stdout = self
            .program
            .php_ctx
            .as_deref()
            .is_some_and(|c| c.stream_stdout);
        #[cfg(not(target_arch = "wasm32"))]
        if stream_stdout {
            use std::io::Write;
            let _ = std::io::stdout().lock().write_all(&bytes);
            return Ok(Value::UNDEFINED);
        }
        let _ = stream_stdout;
        self.php_output.extend_from_slice(&bytes);
        Ok(Value::UNDEFINED)
    }

    fn php_include_native(
        &mut self,
        path_val: Value,
        cur_dir_val: Value,
        mode_val: Value,
    ) -> Result<Value, Thrown> {
        let program: &'p crate::bytecode::Program = self.program;
        let Some(ctx) = program.php_ctx.as_deref() else {
            return Ok(Value::NULL);
        };
        let path_str = self.to_js_string(path_val)?;
        let cur_dir = self.to_js_string(cur_dir_val)?;
        let mode = self.to_number_coerce(mode_val)? as i32; // 0=include, 1=once, 2=eval
        let base_id = (self.main_func_count + self.eval_funcs.len()) as u32;

        let protos = if mode == 2 {
            (ctx.compile_unit)(None, "<eval>", &path_str, ctx.rt_slot, base_id, None)
                .map_err(|e| Thrown(format!("ParseError: {e}")))?
        } else {
            // Fast zero-syscall `include_once`/`require_once` check for absolute native paths!
            #[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
            if mode == 1 && ctx.allow_native_fs && ctx.vfs.is_none() {
                let p = Path::new(&path_str);
                if p.is_absolute() {
                    let clean = normalize_fs_path(p);
                    let dedup = include_dedup_key(&clean);
                    if self.php_included.contains(&dedup) {
                        return Ok(Value::TRUE);
                    }
                }
            }
            match resolve_php_file_meta(ctx, &path_str, &cur_dir) {
                None => return Ok(Value::NULL),
                Some(ResolvedPhpFile::Vfs { key, disp, bytes }) => {
                    if mode == 1 && self.php_included.contains(&key) {
                        return Ok(Value::TRUE);
                    }
                    self.php_included.insert(key.clone());
                    let src = String::from_utf8_lossy(&bytes);
                    (ctx.compile_unit)(Some(&key), &disp, &src, ctx.rt_slot, base_id, None)
                        .map_err(|e| Thrown(format!("ParseError: {e}")))?
                }
                #[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
                Some(ResolvedPhpFile::Native {
                    dedup_key,
                    display_path,
                    disk_path,
                    mtime_nanos,
                    file_len,
                }) => {
                    if mode == 1 && self.php_included.contains(&dedup_key) {
                        return Ok(Value::TRUE);
                    }
                    self.php_included.insert(dedup_key.clone());
                    if let Some(hit) = (ctx.lookup_cached_by_stat)(
                        &dedup_key,
                        mtime_nanos,
                        file_len,
                        base_id,
                    ) {
                        hit
                    } else {
                        let Ok(bytes) = std::fs::read(&disk_path) else {
                            return Ok(Value::NULL);
                        };
                        let src = String::from_utf8_lossy(&bytes);
                        (ctx.compile_unit)(
                            Some(&dedup_key),
                            &display_path,
                            &src,
                            ctx.rt_slot,
                            base_id,
                            Some((mtime_nanos, file_len)),
                        )
                        .map_err(|e| Thrown(format!("ParseError: {e}")))?
                    }
                }
            }
        };

        if protos.is_empty() {
            return Ok(Value::NULL);
        }
        let count = protos.len() as u32;
        #[cfg(jit_native)]
        self.jit.php_functions_installed(base_id as usize, &protos);
        for f in protos {
            let node = self.eval_arena.funcs.push(self.eval_func_tail, f);
            self.eval_func_tail = Some(node);
            self.note_code_stores(&node.value);
            self.install_func(&node.value);
        }
        let top_id = base_id + count - 1;
        let fn_val = Value::heap(self.heap.alloc(HeapObj::Func(top_id)));
        self.realm_tag_new(fn_val.heap_index());
        Ok(fn_val)
    }

    /// Extract a JS `Map`'s live `(keys, vals)` directly into `[keysArr, valsArr, hasObj]`
    /// in Rust without a JS callback per entry (used by `R.iterStart` and JIT `foreach`).
    fn php_map_kv_native(&mut self, map_val: Value) -> Result<Value, Thrown> {
        if !map_val.is_heap() {
            let ks = self.alloc_array_current_realm(Vec::new());
            let vs = self.alloc_array_current_realm(Vec::new());
            return Ok(self.alloc_array_current_realm(vec![ks, vs, Value::FALSE]));
        }
        let idx = map_val.heap_index();
        let (out_keys, out_vals, has_obj) = match self.heap.get(idx) {
            HeapObj::Map { keys, vals } => {
                let len = keys.len().min(vals.len());
                let mut ok = Vec::with_capacity(len);
                let mut ov = Vec::with_capacity(len);
                let mut any_obj = false;
                for i in 0..len {
                    let k = keys[i];
                    if k.is_hole() {
                        continue;
                    }
                    let v = vals[i];
                    if !any_obj
                        && v.is_heap()
                        && matches!(self.heap.get(v.heap_index()), HeapObj::Object(_))
                    {
                        any_obj = true;
                    }
                    ok.push(k);
                    ov.push(v);
                }
                (ok, ov, any_obj)
            }
            _ => (Vec::new(), Vec::new(), false),
        };
        let ks = self.alloc_array_current_realm(out_keys);
        let vs = self.alloc_array_current_realm(out_vals);
        Ok(self.alloc_array_current_realm(vec![ks, vs, Value::bool(has_obj)]))
    }

    fn php_fs_native(
        &mut self,
        op_v: Value,
        a_v: Value,
        b_v: Value,
        _c_v: Value,
    ) -> Result<Value, Thrown> {
        let op = self.to_js_string(op_v)?;
        let a = self.to_js_string(a_v)?;
        let b = self.to_js_string(b_v)?;
        let ctx = self.program.php_ctx.as_deref();
        let allow_native = ctx.is_some_and(|c| c.allow_native_fs);
        let vfs_opt = ctx.and_then(|c| c.vfs.clone());
        let overlay_opt = ctx.and_then(|c| c.vfs_overlay.clone());

        // Check VFS + optional writable overlay first (used in sandbox / WASM / embedded runs).
        if vfs_opt.is_some() || overlay_opt.is_some() {
            let base_dir = ctx.map(|c| c.base_dir.as_str()).unwrap_or("");
            let resolve_vfs_path = |raw: &str| -> String {
                if !raw.is_empty()
                    && !raw.starts_with('/')
                    && !raw.starts_with('\\')
                    && !base_dir.is_empty()
                    && base_dir != "."
                    && base_dir != "/"
                {
                    normalize_rel(&format!("{base_dir}/{raw}"))
                } else {
                    normalize_rel(raw)
                }
            };
            let norm = resolve_vfs_path(&a);
            let read_vfs = |key: &str| -> Option<Vec<u8>> {
                if let Some(ref ov_arc) = overlay_opt {
                    let ov = ov_arc.lock().unwrap_or_else(|e| e.into_inner());
                    if ov.deleted.contains(key) {
                        return None;
                    }
                    if let Some(bytes) = ov.writes.get(key) {
                        return Some(bytes.clone());
                    }
                }
                vfs_opt.as_deref().and_then(|v| v.get(key).cloned())
            };
            let is_vfs_dir = |dir: &str| -> bool {
                if dir.is_empty() || dir == "tmp" {
                    return true;
                }
                let prefix = format!("{dir}/");
                let deleted_has = |k: &str| -> bool {
                    overlay_opt.as_ref().is_some_and(|ov_arc| {
                        ov_arc.lock().unwrap_or_else(|e| e.into_inner()).deleted.contains(k)
                    })
                };
                if let Some(ref ov_arc) = overlay_opt {
                    let ov = ov_arc.lock().unwrap_or_else(|e| e.into_inner());
                    if ov.dirs.contains(dir) {
                        return true;
                    }
                    if ov.writes.keys().any(|k| k.starts_with(&prefix) && !ov.deleted.contains(k)) {
                        return true;
                    }
                }
                if let Some(v) = vfs_opt.as_deref() {
                    if v.keys().any(|k| k.starts_with(&prefix) && !deleted_has(k)) {
                        return true;
                    }
                }
                false
            };
            match op.as_str() {
                "read" => {
                    if let Some(bytes) = read_vfs(&norm) {
                        return Ok(self.alloc_str(bytes_to_js_bstr(&bytes)));
                    }
                    if !allow_native {
                        return Ok(Value::NULL);
                    }
                }
                "exists" => {
                    if read_vfs(&norm).is_some() || is_vfs_dir(&norm) {
                        return Ok(Value::TRUE);
                    }
                    if !allow_native {
                        return Ok(Value::FALSE);
                    }
                }
                "is_file" => {
                    if read_vfs(&norm).is_some() {
                        return Ok(Value::TRUE);
                    }
                    if !allow_native {
                        return Ok(Value::FALSE);
                    }
                }
                "is_dir" => {
                    if is_vfs_dir(&norm) {
                        return Ok(Value::TRUE);
                    }
                    if !allow_native {
                        return Ok(Value::FALSE);
                    }
                }
                "size" => {
                    if let Some(bytes) = read_vfs(&norm) {
                        return Ok(Value::num(bytes.len() as f64));
                    }
                    if !allow_native {
                        return Ok(Value::NULL);
                    }
                }
                "mtime" => {
                    if read_vfs(&norm).is_some() || is_vfs_dir(&norm) {
                        let secs = (crate::vm::clock::now_epoch_ms() / 1000.0).floor();
                        return Ok(Value::num(secs));
                    }
                    if !allow_native {
                        return Ok(Value::NULL);
                    }
                }
                "stat" => {
                    let file_bytes = read_vfs(&norm);
                    let dir_hit = file_bytes.is_none() && is_vfs_dir(&norm);
                    if file_bytes.is_some() || dir_hit {
                        let sz = file_bytes.map(|v| v.len() as f64).unwrap_or(0.0);
                        let mode = if dir_hit { 0o040755u32 as f64 } else { 0o100644u32 as f64 };
                        let now = (crate::vm::clock::now_epoch_ms() / 1000.0).floor();
                        let vals = vec![
                            Value::num(0.0), Value::num(0.0), Value::num(mode), Value::num(1.0),
                            Value::num(0.0), Value::num(0.0), Value::num(0.0), Value::num(sz),
                            Value::num(now), Value::num(now), Value::num(now), Value::num(-1.0), Value::num(-1.0),
                        ];
                        return Ok(self.alloc_array_current_realm(vals));
                    }
                    if !allow_native {
                        return Ok(Value::NULL);
                    }
                }
                "glob" => {
                    let flags: u32 = b.parse().unwrap_or(0);
                    let mut all_files: HashSet<String> = HashSet::new();
                    let mut all_dirs: HashSet<String> = HashSet::new();
                    if let Some(ref ov_arc) = overlay_opt {
                        let ov = ov_arc.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(v) = vfs_opt.as_deref() {
                            for k in v.keys() {
                                if !ov.deleted.contains(k) {
                                    all_files.insert(k.clone());
                                }
                            }
                        }
                        for k in ov.writes.keys() {
                            if !ov.deleted.contains(k) {
                                all_files.insert(k.clone());
                            }
                        }
                        for d in &ov.dirs {
                            all_dirs.insert(d.clone());
                        }
                    } else if let Some(v) = vfs_opt.as_deref() {
                        for k in v.keys() {
                            all_files.insert(k.clone());
                        }
                    }
                    for f in &all_files {
                        let mut cur = f.as_str();
                        while let Some((parent, _)) = cur.rsplit_once('/') {
                            if parent.is_empty() {
                                break;
                            }
                            all_dirs.insert(parent.to_owned());
                            cur = parent;
                        }
                    }
                    let matched = php_glob_vfs(&a, base_dir, flags, &all_files, &all_dirs);
                    if !matched.is_empty() || !allow_native {
                        let vals: Vec<Value> = matched.into_iter().map(|s| self.alloc_str(s)).collect();
                        return Ok(self.alloc_array_current_realm(vals));
                    }
                }
                "realpath" => {
                    if read_vfs(&norm).is_some() || is_vfs_dir(&norm) {
                        return Ok(self.alloc_str(if norm.is_empty() { "/".to_owned() } else { format!("/{norm}") }));
                    }
                    if !allow_native {
                        return Ok(Value::NULL);
                    }
                }
                "cwd" if !allow_native => {
                    let base = ctx.map(|c| c.base_dir.as_str()).unwrap_or(".");
                    return Ok(self.alloc_str(if base.is_empty() || base == "." { "/".to_owned() } else { base.to_owned() }));
                }
                "tmpdir" if !allow_native => {
                    return Ok(self.alloc_str("/tmp".to_owned()));
                }
                "scandir" => {
                    if is_vfs_dir(&norm) {
                        let prefix = if norm.is_empty() { String::new() } else { format!("{norm}/") };
                        let mut seen: HashSet<String> = HashSet::new();
                        let mut collect_key = |k: &str| {
                            if let Some(rest) = k.strip_prefix(&prefix) {
                                if let Some(first) = rest.split('/').next() {
                                    if !first.is_empty() {
                                        seen.insert(first.to_owned());
                                    }
                                }
                            }
                        };
                        if let Some(ref ov_arc) = overlay_opt {
                            let ov = ov_arc.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(v) = vfs_opt.as_deref() {
                                for k in v.keys() {
                                    if !ov.deleted.contains(k) {
                                        collect_key(k);
                                    }
                                }
                            }
                            for k in ov.writes.keys() {
                                if !ov.deleted.contains(k) {
                                    collect_key(k);
                                }
                            }
                            for d in &ov.dirs {
                                collect_key(d);
                            }
                        } else if let Some(v) = vfs_opt.as_deref() {
                            for k in v.keys() {
                                collect_key(k);
                            }
                        }
                        let mut names: Vec<String> = vec![".".to_owned(), "..".to_owned()];
                        let mut extra: Vec<String> = seen.into_iter().collect();
                        extra.sort();
                        names.extend(extra);
                        let vals: Vec<Value> = names.into_iter().map(|s| self.alloc_str(s)).collect();
                        return Ok(self.alloc_array_current_realm(vals));
                    }
                    if !allow_native {
                        return Ok(Value::NULL);
                    }
                }
                "write" | "append" if !allow_native => {
                    let Some(ref ov_arc) = overlay_opt else {
                        return Ok(Value::FALSE);
                    };
                    let bytes = js_bstr_to_bytes(&b);
                    let mut next = if op == "append" {
                        read_vfs(&norm).unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    next.extend_from_slice(&bytes);
                    let mut ov = ov_arc.lock().unwrap_or_else(|e| e.into_inner());
                    let prev_len = ov.writes.get(&norm).map(|v| v.len()).unwrap_or(0);
                    let new_total = ov.total_bytes.saturating_sub(prev_len).saturating_add(next.len());
                    if new_total > MAX_PHP_VFS_OVERLAY_BYTES {
                        return Ok(Value::FALSE);
                    }
                    ov.total_bytes = new_total;
                    ov.deleted.remove(&norm);
                    let mut cur = norm.as_str();
                    while let Some((parent, _)) = cur.rsplit_once('/') {
                        if parent.is_empty() {
                            break;
                        }
                        ov.dirs.insert(parent.to_owned());
                        cur = parent;
                    }
                    ov.writes.insert(norm, next);
                    return Ok(Value::TRUE);
                }
                "mkdir" if !allow_native => {
                    let Some(ref ov_arc) = overlay_opt else {
                        return Ok(Value::FALSE);
                    };
                    let mut ov = ov_arc.lock().unwrap_or_else(|e| e.into_inner());
                    if !norm.is_empty() {
                        let mut acc = String::new();
                        for seg in norm.split('/') {
                            if !acc.is_empty() {
                                acc.push('/');
                            }
                            acc.push_str(seg);
                            ov.dirs.insert(acc.clone());
                        }
                    }
                    return Ok(Value::TRUE);
                }
                "rmdir" if !allow_native => {
                    let Some(ref ov_arc) = overlay_opt else {
                        return Ok(Value::FALSE);
                    };
                    let mut ov = ov_arc.lock().unwrap_or_else(|e| e.into_inner());
                    ov.dirs.remove(&norm);
                    return Ok(Value::TRUE);
                }
                "unlink" if !allow_native => {
                    let Some(ref ov_arc) = overlay_opt else {
                        return Ok(Value::FALSE);
                    };
                    let existed = read_vfs(&norm).is_some();
                    if existed {
                        let mut ov = ov_arc.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(old) = ov.writes.remove(&norm) {
                            ov.total_bytes = ov.total_bytes.saturating_sub(old.len());
                        }
                        ov.deleted.insert(norm);
                    }
                    return Ok(Value::bool(existed));
                }
                "rename" if !allow_native => {
                    let Some(ref ov_arc) = overlay_opt else {
                        return Ok(Value::FALSE);
                    };
                    let dst = normalize_rel(&b);
                    let Some(bytes) = read_vfs(&norm) else {
                        return Ok(Value::FALSE);
                    };
                    let mut ov = ov_arc.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(old) = ov.writes.remove(&norm) {
                        ov.total_bytes = ov.total_bytes.saturating_sub(old.len());
                    }
                    ov.deleted.insert(norm);
                    let prev_dst = ov.writes.get(&dst).map(|v| v.len()).unwrap_or(0);
                    let new_total = ov.total_bytes.saturating_sub(prev_dst).saturating_add(bytes.len());
                    if new_total > MAX_PHP_VFS_OVERLAY_BYTES {
                        return Ok(Value::FALSE);
                    }
                    ov.total_bytes = new_total;
                    ov.deleted.remove(&dst);
                    ov.writes.insert(dst, bytes);
                    return Ok(Value::TRUE);
                }
                "copy" if !allow_native => {
                    let Some(ref ov_arc) = overlay_opt else {
                        return Ok(Value::FALSE);
                    };
                    let dst = normalize_rel(&b);
                    let Some(bytes) = read_vfs(&norm) else {
                        return Ok(Value::FALSE);
                    };
                    let mut ov = ov_arc.lock().unwrap_or_else(|e| e.into_inner());
                    let prev_dst = ov.writes.get(&dst).map(|v| v.len()).unwrap_or(0);
                    let new_total = ov.total_bytes.saturating_sub(prev_dst).saturating_add(bytes.len());
                    if new_total > MAX_PHP_VFS_OVERLAY_BYTES {
                        return Ok(Value::FALSE);
                    }
                    ov.total_bytes = new_total;
                    ov.deleted.remove(&dst);
                    ov.writes.insert(dst, bytes);
                    return Ok(Value::TRUE);
                }
                _ if !allow_native => return Ok(Value::NULL),
                _ => {}
            }
        }

        #[cfg(any(feature = "safe-sandbox", target_arch = "wasm32"))]
        {
            let _ = (op, a, b);
            return Ok(Value::NULL);
        }

        #[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
        {
            if !ctx.is_some_and(|c| c.allow_native_fs) {
                return Ok(Value::NULL);
            }
            let base = ctx.map(|c| c.base_dir.as_str()).unwrap_or(".");
            let resolve = |p: &str| -> PathBuf {
                let pb = Path::new(p);
                if pb.is_absolute() {
                    pb.to_path_buf()
                } else {
                    Path::new(base).join(pb)
                }
            };
            Ok(match op.as_str() {
                "read" => match std::fs::read(resolve(&a)) {
                    Ok(bytes) => self.alloc_str(bytes_to_js_bstr(&bytes)),
                    Err(_) => Value::NULL,
                },
                "write" => {
                    let bytes = js_bstr_to_bytes(&b);
                    Value::bool(std::fs::write(resolve(&a), &bytes).is_ok())
                }
                "append" => {
                    use std::io::Write;
                    let bytes = js_bstr_to_bytes(&b);
                    let ok = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(resolve(&a))
                        .and_then(|mut f| f.write_all(&bytes))
                        .is_ok();
                    Value::bool(ok)
                }
                "exists" => Value::bool(resolve(&a).exists()),
                "is_file" => Value::bool(resolve(&a).is_file()),
                "is_dir" => Value::bool(resolve(&a).is_dir()),
                "size" => match std::fs::metadata(resolve(&a)) {
                    Ok(m) => Value::num(m.len() as f64),
                    Err(_) => Value::NULL,
                },
                "mtime" => match std::fs::metadata(resolve(&a))
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                {
                    Some(d) => Value::num(d.as_secs() as f64),
                    None => Value::NULL,
                },
                "stat" => match std::fs::metadata(resolve(&a)) {
                    Ok(m) => {
                        let sz = m.len() as f64;
                        let mode = if m.is_dir() { 0o040755u32 as f64 } else { 0o100644u32 as f64 };
                        let mtime = m.modified().ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_secs() as f64)
                            .unwrap_or(0.0);
                        let atime = m.accessed().ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_secs() as f64)
                            .unwrap_or(mtime);
                        let ctime = m.created().ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_secs() as f64)
                            .unwrap_or(mtime);
                        let vals = vec![
                            Value::num(0.0), Value::num(0.0), Value::num(mode), Value::num(1.0),
                            Value::num(0.0), Value::num(0.0), Value::num(0.0), Value::num(sz),
                            Value::num(atime), Value::num(mtime), Value::num(ctime), Value::num(-1.0), Value::num(-1.0),
                        ];
                        self.alloc_array_current_realm(vals)
                    }
                    Err(_) => Value::NULL,
                },
                "glob" => {
                    let flags: u32 = b.parse().unwrap_or(0);
                    let matched = php_glob_native(&a, base, flags);
                    let vals: Vec<Value> = matched.into_iter().map(|s| self.alloc_str(s)).collect();
                    self.alloc_array_current_realm(vals)
                }
                "mkdir" => {
                    let p = resolve(&a);
                    let ok = if b == "1" {
                        std::fs::create_dir_all(p).is_ok()
                    } else {
                        std::fs::create_dir(p).is_ok()
                    };
                    Value::bool(ok)
                }
                // What is there of the standard input, at most 8 KiB; null at its end.
                "stdin" => {
                    use std::io::Read;
                    let mut buf = [0u8; 8192];
                    match std::io::stdin().read(&mut buf) {
                        Ok(n) if n > 0 => self.alloc_str(bytes_to_js_bstr(&buf[..n])),
                        _ => Value::NULL,
                    }
                }
                "stderr" => {
                    use std::io::Write;
                    Value::bool(std::io::stderr().write_all(&js_bstr_to_bytes(&a)).is_ok())
                }
                // Sets the modification time to `b` seconds, or to now.
                "touch" => {
                    use std::time::{Duration, SystemTime, UNIX_EPOCH};
                    let at = match b.parse::<i64>() {
                        Ok(s) if s >= 0 => UNIX_EPOCH.checked_add(Duration::from_secs(s as u64)),
                        Ok(s) => UNIX_EPOCH.checked_sub(Duration::from_secs(s.unsigned_abs())),
                        Err(_) => Some(SystemTime::now()),
                    };
                    let file = std::fs::OpenOptions::new().write(true).open(resolve(&a));
                    Value::bool(at.is_some_and(|at| file.and_then(|f| f.set_modified(at)).is_ok()))
                }
                "rmdir" => Value::bool(std::fs::remove_dir(resolve(&a)).is_ok()),
                "unlink" => Value::bool(std::fs::remove_file(resolve(&a)).is_ok()),
                "rename" => Value::bool(std::fs::rename(resolve(&a), resolve(&b)).is_ok()),
                "copy" => Value::bool(std::fs::copy(resolve(&a), resolve(&b)).is_ok()),
                "realpath" => match std::fs::canonicalize(resolve(&a)) {
                    Ok(p) => {
                        let s = p.to_string_lossy().replace('\\', "/");
                        let s = s.strip_prefix("//?/").unwrap_or(&s).to_owned();
                        self.alloc_str(s)
                    }
                    Err(_) => Value::NULL,
                },
                "cwd" => {
                    let s = std::env::current_dir()
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_else(|_| ".".to_owned());
                    self.alloc_str(s)
                }
                "tmpdir" => {
                    let s = std::env::temp_dir().to_string_lossy().replace('\\', "/");
                    self.alloc_str(s)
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
                        let vals: Vec<Value> = names.into_iter().map(|s| self.alloc_str(s)).collect();
                        self.alloc_array_current_realm(vals)
                    }
                    Err(_) => Value::NULL,
                },
                _ => Value::NULL,
            })
        }
    }

    fn php_crypto_native(
        &mut self,
        op_v: Value,
        a_v: Value,
        b_v: Value,
        c_v: Value,
    ) -> Result<Value, Thrown> {
        let op = self.to_js_string(op_v)?;
        match op.as_str() {
            "hash" => {
                let algo = self.to_js_string(a_v)?;
                let data = js_bstr_to_bytes(&self.to_js_string(b_v)?);
                let binary = self.truthy(c_v);
                let digest = compute_hash(&algo, &data).ok_or_else(|| {
                    Thrown("ValueError: hash(): Argument #1 ($algo) must be a valid hashing algorithm".into())
                })?;
                let out = if binary {
                    bytes_to_js_bstr(&digest)
                } else {
                    hex_encode(&digest)
                };
                Ok(self.alloc_str(out))
            }
            "hmac" => {
                let algo = self.to_js_string(a_v)?;
                let data = js_bstr_to_bytes(&self.to_js_string(b_v)?);
                let key_and_flag = self.to_js_string(c_v)?;
                let (key_str, bin_flag) = key_and_flag
                    .rsplit_once('\0')
                    .unwrap_or((&key_and_flag, "0"));
                let key = js_bstr_to_bytes(key_str);
                let binary = bin_flag == "1";
                let digest = compute_hmac(&algo, &key, &data).ok_or_else(|| {
                    Thrown("ValueError: hash_hmac(): Argument #1 ($algo) must be a valid cryptographic hashing algorithm".into())
                })?;
                let out = if binary {
                    bytes_to_js_bstr(&digest)
                } else {
                    hex_encode(&digest)
                };
                Ok(self.alloc_str(out))
            }
            "pbkdf2" => {
                let pw = js_bstr_to_bytes(&self.to_js_string(a_v)?);
                let salt = js_bstr_to_bytes(&self.to_js_string(b_v)?);
                let iters = (self.to_number_coerce(c_v)? as u32).clamp(1, 500_000);
                let dk = pbkdf2_hmac_sha256(&pw, &salt, iters, 32);
                Ok(self.alloc_str(hex_encode(&dk)))
            }
            "crc32" => {
                let data = js_bstr_to_bytes(&self.to_js_string(a_v)?);
                let c = crc32_ieee(&data);
                Ok(self.make_bigint(c as i128))
            }
            "random_bytes" => {
                let n = (self.to_number_coerce(a_v)? as usize).min(1 << 20);
                let bytes = csprng_bytes(n)?;
                Ok(self.alloc_str(bytes_to_js_bstr(&bytes)))
            }
            "aes_encrypt" | "aes_decrypt" => {
                let items = self.php_read_js_array(a_v)?;
                if items.len() < 7 {
                    return Ok(Value::FALSE);
                }
                let algo = self.to_js_string(items[0])?;
                let data = js_bstr_to_bytes(&self.to_js_string(items[1])?);
                let key = js_bstr_to_bytes(&self.to_js_string(items[2])?);
                let iv = js_bstr_to_bytes(&self.to_js_string(items[3])?);
                let opts = self.to_number_coerce(items[4])? as u32;
                let aad = js_bstr_to_bytes(&self.to_js_string(items[5])?);
                if op == "aes_encrypt" {
                    let tag_len = self.to_number_coerce(items[6])? as usize;
                    match php_aes::aes_encrypt(&algo, &data, &key, &iv, opts, &aad, tag_len) {
                        Some((ct, Some(tag))) => {
                            let ct_v = self.alloc_str(bytes_to_js_bstr(&ct));
                            let tag_v = self.alloc_str(bytes_to_js_bstr(&tag));
                            Ok(self.alloc_array_current_realm(vec![ct_v, tag_v]))
                        }
                        Some((ct, None)) => Ok(self.alloc_str(bytes_to_js_bstr(&ct))),
                        None => Ok(Value::FALSE),
                    }
                } else {
                    let tag = js_bstr_to_bytes(&self.to_js_string(items[6])?);
                    match php_aes::aes_decrypt(&algo, &data, &key, &iv, opts, &aad, &tag) {
                        Some(pt) => Ok(self.alloc_str(bytes_to_js_bstr(&pt))),
                        None => Ok(Value::FALSE),
                    }
                }
            }
            _ => Err(Thrown::from_static("Error: unknown crypto op")),
        }
    }

    fn php_read_js_array(&self, v: Value) -> Result<Vec<Value>, Thrown> {
        if !v.is_heap() {
            return Ok(Vec::new());
        }
        match self.heap.get(v.heap_index()) {
            HeapObj::Array(items) => Ok(items.clone()),
            _ => Ok(Vec::new()),
        }
    }

    fn php_gd_store(&mut self, img: php_gd::GdImage) -> Option<usize> {
        let total: usize = self
            .php_gd_images
            .iter()
            .filter_map(|s| s.as_ref().map(|im| im.byte_len()))
            .sum();
        if total.saturating_add(img.byte_len()) > php_gd::MAX_TOTAL_BYTES {
            return None;
        }
        for (i, slot) in self.php_gd_images.iter_mut().enumerate() {
            if slot.is_none() {
                *slot = Some(img);
                return Some(i + 1);
            }
        }
        if self.php_gd_images.len() >= php_gd::MAX_IMAGES {
            return None;
        }
        self.php_gd_images.push(Some(img));
        Some(self.php_gd_images.len())
    }

    fn php_gd_get(&self, id: usize) -> Option<&php_gd::GdImage> {
        if id == 0 {
            return None;
        }
        self.php_gd_images.get(id - 1)?.as_ref()
    }

    fn php_gd_get_mut(&mut self, id: usize) -> Option<&mut php_gd::GdImage> {
        if id == 0 {
            return None;
        }
        self.php_gd_images.get_mut(id - 1)?.as_mut()
    }

    fn php_gd_native(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        let arg = |i: usize| args.get(i).copied().unwrap_or(Value::UNDEFINED);
        let op = self.to_js_string(arg(0))?;
        match op.as_str() {
            "probe" => {
                let bytes = js_bstr_to_bytes(&self.to_js_string(arg(1))?);
                let Some(info) = php_gd::probe_image_info(&bytes) else {
                    return Ok(Value::NULL);
                };
                let ch_v = match info.channels {
                    Some(c) => Value::num(c as f64),
                    None => Value::NULL,
                };
                let mime_v = self.alloc_str(info.mime.to_owned());
                Ok(self.alloc_array_current_realm(vec![
                    Value::num(info.width as f64),
                    Value::num(info.height as f64),
                    Value::num(info.imagetype as f64),
                    Value::num(info.bits as f64),
                    ch_v,
                    mime_v,
                ]))
            }
            "decode" => {
                let bytes = js_bstr_to_bytes(&self.to_js_string(arg(1))?);
                let kind = self.to_js_string(arg(2))?;
                let res = match kind.as_str() {
                    "jpeg" => php_gd::decode_jpeg(&bytes),
                    "png" => php_gd::decode_png(&bytes),
                    "gif" => php_gd::decode_gif(&bytes),
                    "bmp" => php_gd::decode_bmp(&bytes),
                    _ => php_gd::decode_any(&bytes),
                };
                let Ok(img) = res else {
                    return Ok(Value::NULL);
                };
                let (w, h) = (img.width, img.height);
                let Some(id) = self.php_gd_store(img) else {
                    return Ok(Value::NULL);
                };
                Ok(self.alloc_array_current_realm(vec![
                    Value::num(id as f64),
                    Value::num(w as f64),
                    Value::num(h as f64),
                ]))
            }
            "create" => {
                let w = self.to_number_coerce(arg(1))? as i64;
                let h = self.to_number_coerce(arg(2))? as i64;
                if w <= 0 || h <= 0 {
                    return Ok(Value::NULL);
                }
                let Some(img) = php_gd::GdImage::new_truecolor(w as u32, h as u32) else {
                    return Ok(Value::NULL);
                };
                let Some(id) = self.php_gd_store(img) else {
                    return Ok(Value::NULL);
                };
                Ok(Value::num(id as f64))
            }
            "size" => {
                let id = self.to_number_coerce(arg(1))? as usize;
                let Some(img) = self.php_gd_get(id) else {
                    return Ok(Value::NULL);
                };
                let (w, h) = (img.width, img.height);
                Ok(self.alloc_array_current_realm(vec![Value::num(w as f64), Value::num(h as f64)]))
            }
            "copy_resampled" | "copy_resized" => {
                let p = self.php_read_js_array(arg(1))?;
                if p.len() < 10 {
                    return Ok(Value::FALSE);
                }
                let dst_id = self.to_number_coerce(p[0])? as usize;
                let src_id = self.to_number_coerce(p[1])? as usize;
                let dx = self.to_number_coerce(p[2])? as i32;
                let dy = self.to_number_coerce(p[3])? as i32;
                let sx = self.to_number_coerce(p[4])? as i32;
                let sy = self.to_number_coerce(p[5])? as i32;
                let dw = self.to_number_coerce(p[6])? as i32;
                let dh = self.to_number_coerce(p[7])? as i32;
                let sw = self.to_number_coerce(p[8])? as i32;
                let sh = self.to_number_coerce(p[9])? as i32;
                let Some(src_ref) = self.php_gd_get(src_id) else {
                    return Ok(Value::FALSE);
                };
                let (src_w_full, src_h_full, src_rgba) = (src_ref.width, src_ref.height, src_ref.rgba.clone());
                let Some(dst) = self.php_gd_get_mut(dst_id) else {
                    return Ok(Value::FALSE);
                };
                if op == "copy_resampled" {
                    php_gd::copy_resampled(dst, src_w_full, src_h_full, &src_rgba, dx, dy, sx, sy, dw, dh, sw, sh);
                } else {
                    php_gd::copy_resized(dst, src_w_full, src_h_full, &src_rgba, dx, dy, sx, sy, dw, dh, sw, sh);
                }
                Ok(Value::TRUE)
            }
            "rotate" => {
                let id = self.to_number_coerce(arg(1))? as usize;
                let angle = self.to_number_coerce(arg(2))?;
                let bg = self.to_number_coerce(arg(3))? as i64;
                let Some(src) = self.php_gd_get(id) else {
                    return Ok(Value::NULL);
                };
                let Some(rot) = php_gd::rotate(src, angle, bg) else {
                    return Ok(Value::NULL);
                };
                let (w, h) = (rot.width, rot.height);
                let Some(new_id) = self.php_gd_store(rot) else {
                    return Ok(Value::NULL);
                };
                Ok(self.alloc_array_current_realm(vec![
                    Value::num(new_id as f64),
                    Value::num(w as f64),
                    Value::num(h as f64),
                ]))
            }
            "flip" => {
                let id = self.to_number_coerce(arg(1))? as usize;
                let mode = self.to_number_coerce(arg(2))? as i32;
                let Some(img) = self.php_gd_get_mut(id) else {
                    return Ok(Value::FALSE);
                };
                Ok(Value::bool(php_gd::flip(img, mode)))
            }
            "encode_jpeg" => {
                let id = self.to_number_coerce(arg(1))? as usize;
                let quality = self.to_number_coerce(arg(2))? as i32;
                let Some(img) = self.php_gd_get(id) else {
                    return Ok(Value::NULL);
                };
                let bytes = php_gd::encode_jpeg(img, quality);
                Ok(self.alloc_str(bytes_to_js_bstr(&bytes)))
            }
            "encode_png" => {
                let id = self.to_number_coerce(arg(1))? as usize;
                let quality = self.to_number_coerce(arg(2))? as i32;
                let Some(img) = self.php_gd_get(id) else {
                    return Ok(Value::NULL);
                };
                match php_gd::encode_png(img, quality) {
                    Ok(bytes) => Ok(self.alloc_str(bytes_to_js_bstr(&bytes))),
                    Err(_) => Ok(Value::NULL),
                }
            }
            "destroy" => {
                let id = self.to_number_coerce(arg(1))? as usize;
                if id == 0 || id > self.php_gd_images.len() {
                    return Ok(Value::FALSE);
                }
                let had = self.php_gd_images[id - 1].take().is_some();
                Ok(Value::bool(had))
            }
            "fill" => {
                let p = self.php_read_js_array(arg(1))?;
                if p.len() < 4 {
                    return Ok(Value::FALSE);
                }
                let id = self.to_number_coerce(p[0])? as usize;
                let x = self.to_number_coerce(p[1])? as i32;
                let y = self.to_number_coerce(p[2])? as i32;
                let color = self.to_number_coerce(p[3])? as i64;
                let Some(img) = self.php_gd_get_mut(id) else {
                    return Ok(Value::FALSE);
                };
                php_gd::flood_fill(img, x, y, color);
                Ok(Value::TRUE)
            }
            "filled_rect" => {
                let p = self.php_read_js_array(arg(1))?;
                if p.len() < 6 {
                    return Ok(Value::FALSE);
                }
                let id = self.to_number_coerce(p[0])? as usize;
                let x1 = self.to_number_coerce(p[1])? as i32;
                let y1 = self.to_number_coerce(p[2])? as i32;
                let x2 = self.to_number_coerce(p[3])? as i32;
                let y2 = self.to_number_coerce(p[4])? as i32;
                let color = self.to_number_coerce(p[5])? as i64;
                let Some(img) = self.php_gd_get_mut(id) else {
                    return Ok(Value::FALSE);
                };
                php_gd::fill_rect(img, x1, y1, x2, y2, color);
                Ok(Value::TRUE)
            }
            "color_at" => {
                let id = self.to_number_coerce(arg(1))? as usize;
                let x = self.to_number_coerce(arg(2))? as i32;
                let y = self.to_number_coerce(arg(3))? as i32;
                let Some(img) = self.php_gd_get(id) else {
                    return Ok(Value::FALSE);
                };
                if x < 0 || y < 0 || (x as u32) >= img.width || (y as u32) >= img.height {
                    return Ok(Value::FALSE);
                }
                let o = ((y as usize) * (img.width as usize) + (x as usize)) * 4;
                let px = [img.rgba[o], img.rgba[o + 1], img.rgba[o + 2], img.rgba[o + 3]];
                Ok(self.make_bigint(php_gd::rgba_to_gd_color(px) as i128))
            }
            "set_pixel" => {
                let p = self.php_read_js_array(arg(1))?;
                if p.len() < 4 {
                    return Ok(Value::FALSE);
                }
                let id = self.to_number_coerce(p[0])? as usize;
                let x = self.to_number_coerce(p[1])? as i32;
                let y = self.to_number_coerce(p[2])? as i32;
                let color = self.to_number_coerce(p[3])? as i64;
                let Some(img) = self.php_gd_get_mut(id) else {
                    return Ok(Value::FALSE);
                };
                if x < 0 || y < 0 || (x as u32) >= img.width || (y as u32) >= img.height {
                    return Ok(Value::FALSE);
                }
                let o = ((y as usize) * (img.width as usize) + (x as usize)) * 4;
                let px = php_gd::gd_color_to_rgba(color);
                img.rgba[o..o + 4].copy_from_slice(&px);
                Ok(Value::TRUE)
            }
            "set_alpha_blending" => {
                let id = self.to_number_coerce(arg(1))? as usize;
                let enable = self.truthy(arg(2));
                let Some(img) = self.php_gd_get_mut(id) else {
                    return Ok(Value::FALSE);
                };
                img.alpha_blending = enable;
                Ok(Value::TRUE)
            }
            "set_save_alpha" => {
                let id = self.to_number_coerce(arg(1))? as usize;
                let enable = self.truthy(arg(2));
                let Some(img) = self.php_gd_get_mut(id) else {
                    return Ok(Value::FALSE);
                };
                img.save_alpha = enable;
                Ok(Value::TRUE)
            }
            _ => Ok(Value::NULL),
        }
    }

    fn php_env_native(&mut self) -> Result<Value, Thrown> {
        let mut m = ObjMap::new();
        #[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
        if self.program.php_ctx.as_deref().is_some_and(|c| c.allow_native_fs) {
            for (k, v) in std::env::vars_os() {
                if let (Some(k), Some(v)) = (k.to_str(), v.to_str()) {
                    let sv = self.alloc_str(v.to_owned());
                    m.define(k, sv, PropAttr::data());
                }
            }
        }
        let env_pairs = self
            .program
            .php_ctx
            .as_deref()
            .map(|c| c.env.clone())
            .unwrap_or_default();
        for (k, v) in env_pairs {
            let sv = self.alloc_str(v);
            m.define(&k, sv, PropAttr::data());
        }
        Ok(self.alloc_object_current_realm(m))
    }

    fn php_sql_native(
        &mut self,
        op_v: Value,
        a_v: Value,
        b_v: Value,
        c_v: Value,
    ) -> Result<Value, Thrown> {
        let op = self.to_js_string(op_v)?;
        let a = self.to_js_string(a_v)?;
        let b = self.to_js_string(b_v)?;
        let c = self.to_js_string(c_v)?;

        if self.host_ctx.is_some() || self.host.is_some() {
            let kind = format!("app.sql.{op}");
            let req_args = [a, b, c];
            let reply = if let Some(mut host) = self.host_ctx.take() {
                let r = host(self, &kind, &req_args);
                self.host_ctx = Some(host);
                r
            } else if let Some(mut host) = self.host.take() {
                let r = host(&kind, &req_args);
                self.host = Some(host);
                r
            } else {
                unreachable!()
            };
            #[cfg(feature = "instrument")]
            if let Some(msg) = self.host_terminal_error() {
                return Err(Thrown(msg.to_owned()));
            }
            return match reply {
                Ok(s) => {
                    self.preflight_guest_string_size(s.len())?;
                    Ok(self.alloc_str(s))
                }
                Err(e) => {
                    let mut out = String::from("{\"error\":");
                    push_json_escaped(&mut out, &e);
                    out.push('}');
                    self.preflight_guest_string_size(out.len())?;
                    Ok(self.alloc_str(out))
                }
            };
        }

        Ok(self.alloc_str(
            r#"{"error":"SQL driver not attached: install a sandboxed SQL host plugin (app.sql.*)"}"#.to_owned(),
        ))
    }

    fn php_sapi_native(&mut self, kind_v: Value) -> Result<Value, Thrown> {
        let kind = self.to_js_string(kind_v)?;
        let Some(ctx) = self.program.php_ctx.as_deref() else {
            return Ok(Value::NULL);
        };
        match kind.as_str() {
            "request" => match &ctx.sapi_request_json {
                Some(json) => Ok(self.alloc_str(json.clone())),
                None => Ok(Value::NULL),
            },
            "cli_info" => {
                let mut argv_json = String::from("[");
                for (i, a) in ctx.argv.iter().enumerate() {
                    if i > 0 {
                        argv_json.push(',');
                    }
                    push_json_escaped(&mut argv_json, a);
                }
                argv_json.push(']');
                let mut out = String::from("{\"script\":");
                push_json_escaped(&mut out, &ctx.file);
                out.push_str(",\"argv\":");
                out.push_str(&argv_json);
                out.push('}');
                Ok(self.alloc_str(out))
            }
            _ => Ok(Value::NULL),
        }
    }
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
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

// ---- POSIX-compatible `glob()` implementation for both VFS and native FS ----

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
    // Standard POSIX rule: leading '.' only matches an explicit leading '.' in pattern.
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

fn php_glob_vfs(
    pattern: &str,
    base_dir: &str,
    flags: u32,
    all_files: &HashSet<String>,
    all_dirs: &HashSet<String>,
) -> Vec<String> {
    let no_escape = (flags & PHP_GLOB_NOESCAPE) != 0;
    let only_dir = (flags & PHP_GLOB_ONLYDIR) != 0;
    let mark = (flags & PHP_GLOB_MARK) != 0;
    let patterns = if (flags & PHP_GLOB_BRACE) != 0 {
        expand_glob_braces(pattern, no_escape)
    } else {
        vec![pattern.to_owned()]
    };
    let norm_base = normalize_rel(base_dir);
    let mut results: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for pat in &patterns {
        let p_slash = pat.replace('\\', "/");
        let is_abs = p_slash.starts_with('/');
        let has_dot_slash = p_slash.starts_with("./");
        let eff_pat = if !is_abs && !norm_base.is_empty() {
            normalize_rel(&format!("{norm_base}/{p_slash}"))
        } else {
            normalize_rel(&p_slash)
        };
        let pat_segs: Vec<&str> = eff_pat.split('/').filter(|s| !s.is_empty()).collect();
        if pat_segs.is_empty() {
            continue;
        }
        let mut check_cand = |cand: &str, is_dir: bool| {
            if only_dir && !is_dir {
                return;
            }
            let c_segs: Vec<&str> = cand.split('/').filter(|s| !s.is_empty()).collect();
            if c_segs.len() != pat_segs.len() {
                return;
            }
            for (ps, cs) in pat_segs.iter().zip(c_segs.iter()) {
                if !glob_match_segment(ps, cs, no_escape) {
                    return;
                }
            }
            let mut disp = if is_abs {
                format!("/{cand}")
            } else if !norm_base.is_empty() {
                let rel = cand
                    .strip_prefix(&format!("{norm_base}/"))
                    .unwrap_or(cand);
                if has_dot_slash {
                    format!("./{rel}")
                } else {
                    rel.to_owned()
                }
            } else if has_dot_slash {
                format!("./{cand}")
            } else {
                cand.to_owned()
            };
            if mark && is_dir && !disp.ends_with('/') {
                disp.push('/');
            }
            if seen.insert(disp.clone()) {
                results.push(disp);
            }
        };
        if !only_dir {
            for f in all_files {
                check_cand(f, false);
            }
        }
        for d in all_dirs {
            check_cand(d, true);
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

#[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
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

enum ResolvedPhpFile {
    Vfs {
        key: String,
        disp: String,
        bytes: Vec<u8>,
    },
    #[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
    Native {
        dedup_key: String,
        display_path: String,
        disk_path: PathBuf,
        mtime_nanos: u128,
        file_len: u64,
    },
}

#[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
fn normalize_fs_path(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let stripped = raw.strip_prefix("//?/").unwrap_or(&raw);
    let mut prefix = String::new();
    let rest = if stripped.len() >= 2 && stripped.as_bytes()[1] == b':' {
        // Normalize Windows drive letter to uppercase for consistent keys.
        prefix.push((stripped.as_bytes()[0] as char).to_ascii_uppercase());
        prefix.push(':');
        &stripped[2..]
    } else if stripped.starts_with('/') {
        prefix.push('/');
        stripped
    } else {
        stripped
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if prefix.ends_with(':') {
        format!("{prefix}/{}", parts.join("/"))
    } else if prefix == "/" {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

#[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
fn include_dedup_key(clean_path: &str) -> String {
    if cfg!(windows) {
        clean_path.to_ascii_lowercase()
    } else {
        clean_path.to_owned()
    }
}

fn resolve_php_file_meta(
    ctx: &crate::bytecode::PhpCtx,
    req_path: &str,
    cur_dir: &str,
) -> Option<ResolvedPhpFile> {
    // 1. Check virtual filesystem + writable overlay first (for sandboxed / WASM / multi-file embedded runs).
    if ctx.vfs.is_some() || ctx.vfs_overlay.is_some() {
        let norm_req = req_path.replace('\\', "/");
        let is_abs = norm_req.starts_with('/');
        let mut candidates: Vec<String> = Vec::with_capacity(3);
        if is_abs {
            candidates.push(normalize_rel(&norm_req));
        } else {
            if !cur_dir.is_empty() && cur_dir != "." && cur_dir != "/" {
                candidates.push(normalize_rel(&format!("{cur_dir}/{norm_req}")));
            }
            if !ctx.base_dir.is_empty() && ctx.base_dir != "." && ctx.base_dir != "/" {
                candidates.push(normalize_rel(&format!("{}/{norm_req}", ctx.base_dir)));
            }
            candidates.push(normalize_rel(&norm_req));
        }
        for cand in candidates {
            if let Some(ref ov_arc) = ctx.vfs_overlay {
                let ov = ov_arc.lock().unwrap_or_else(|e| e.into_inner());
                if ov.deleted.contains(&cand) {
                    continue;
                }
                if let Some(bytes) = ov.writes.get(&cand) {
                    let disp = format!("/{cand}");
                    return Some(ResolvedPhpFile::Vfs {
                        key: format!("vfsw:{cand}:{}", bytes.len()),
                        disp,
                        bytes: bytes.clone(),
                    });
                }
            }
            if let Some(vfs) = &ctx.vfs {
                if let Some(bytes) = vfs.get(&cand) {
                    let disp = format!("/{cand}");
                    return Some(ResolvedPhpFile::Vfs {
                        key: format!("vfs:{cand}"),
                        disp,
                        bytes: bytes.clone(),
                    });
                }
            }
        }
    }

    // 2. Native filesystem (single `metadata()` syscall, zero `canonicalize()`, zero upfront read!).
    #[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
    if ctx.allow_native_fs {
        let p = Path::new(req_path);
        let candidates: Vec<PathBuf> = if p.is_absolute() {
            vec![p.to_path_buf()]
        } else {
            let mut v = Vec::with_capacity(3);
            if !cur_dir.is_empty() {
                v.push(Path::new(cur_dir).join(p));
            }
            if !ctx.base_dir.is_empty() {
                v.push(Path::new(&ctx.base_dir).join(p));
            }
            v.push(p.to_path_buf());
            v
        };
        for cand in candidates {
            if let Ok(meta) = std::fs::metadata(&cand) {
                if meta.is_file() {
                    let abs = if cand.is_absolute() {
                        cand
                    } else {
                        std::env::current_dir()
                            .map(|cwd| cwd.join(&cand))
                            .unwrap_or(cand)
                    };
                    let display_path = normalize_fs_path(&abs);
                    let dedup_key = include_dedup_key(&display_path);
                    let mtime_nanos = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos())
                        .unwrap_or(0);
                    return Some(ResolvedPhpFile::Native {
                        dedup_key,
                        display_path,
                        disk_path: abs,
                        mtime_nanos,
                        file_len: meta.len(),
                    });
                }
            }
        }
    }

    None
}

fn normalize_rel(p: &str) -> String {
    let norm = p.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in norm.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

// ---- Pure-safe-Rust cryptographic primitives (SHA-256, SHA-512, SHA-1, MD5, HMAC, PBKDF2, CRC32, CSPRNG) ----

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g; g = f; f = e; e = d.wrapping_add(t1);
            d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a); h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c); h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e); h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g); h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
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
    let bit_len = (data.len() as u128).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 128) != 112 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(128) {
        let mut w = [0u64; 80];
        for i in 0..16 {
            w[i] = u64::from_be_bytes(chunk[8 * i..8 * i + 8].try_into().unwrap());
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
        h[0] = h[0].wrapping_add(a); h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c); h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e); h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g); h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 64];
    for (i, word) in h.iter().enumerate() {
        out[8 * i..8 * i + 8].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[4 * i..4 * i + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a827999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdcu32),
                _ => (b ^ c ^ d, 0xca62c1d6u32),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
            e = d; d = c; c = b.rotate_left(30); b = a; a = t;
        }
        h[0] = h[0].wrapping_add(a); h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c); h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7,12,17,22,7,12,17,22,7,12,17,22,7,12,17,22,
        5, 9,14,20,5, 9,14,20,5, 9,14,20,5, 9,14,20,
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
    let mut h: [u32; 4] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes(chunk[4 * i..4 * i + 4].try_into().unwrap());
        }
        let [mut a, mut b, mut c, mut d] = h;
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let t = d;
            d = c;
            c = b;
            b = b.wrapping_add(a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]).rotate_left(S[i]));
            a = t;
        }
        h[0] = h[0].wrapping_add(a); h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c); h[3] = h[3].wrapping_add(d);
    }
    let mut out = [0u8; 16];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn compute_hash(algo: &str, data: &[u8]) -> Option<Vec<u8>> {
    match algo {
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
    let block = match algo {
        "md5" | "sha1" | "sha256" => 64,
        "sha384" | "sha512" => 128,
        _ => return None,
    };
    let mut k = if key.len() > block {
        compute_hash(algo, key)?
    } else {
        key.to_vec()
    };
    k.resize(block, 0);
    let mut ipad = vec![0x36u8; block];
    let mut opad = vec![0x5cu8; block];
    for i in 0..block {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Vec::with_capacity(block + data.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(data);
    let inner_hash = compute_hash(algo, &inner)?;
    let mut outer = Vec::with_capacity(block + inner_hash.len());
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&inner_hash);
    compute_hash(algo, &outer)
}

fn pbkdf2_hmac_sha256(pw: &[u8], salt: &[u8], iters: u32, dk_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(dk_len);
    let mut block_idx: u32 = 1;
    while out.len() < dk_len {
        let mut s = Vec::with_capacity(salt.len() + 4);
        s.extend_from_slice(salt);
        s.extend_from_slice(&block_idx.to_be_bytes());
        let mut u = compute_hmac("sha256", pw, &s).unwrap();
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

// PHP apps get a fresh WebAssembly instance per request. Source bytes
// directly from the embedding host's Web Crypto implementation.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn csprng_bytes(len: usize) -> Result<Vec<u8>, Thrown> {
    let mut bytes = vec![0; len];
    getrandom::fill(&mut bytes)
        .map_err(|_| Thrown("RandomException: System randomness unavailable".into()))?;
    Ok(bytes)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn csprng_bytes(len: usize) -> Result<Vec<u8>, Thrown> {
    Ok(native_bytes(len))
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
/// Cryptographic random bytes seeded from OS entropy (zero `unsafe`, zero extra deps):
/// draws 256 bits from `std::collections::hash_map::RandomState` (which invokes
/// BCryptGenRandom on Windows and getrandom/urandom on Unix) + monotonic counter,
/// expanded via SHA-256 CTR.
fn native_bytes(len: usize) -> Vec<u8> {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);

    let mut seed = [0u8; 40];
    for i in 0..4 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        seed[i * 8..(i + 1) * 8].copy_from_slice(&h.finish().to_le_bytes());
    }
    seed[32..40].copy_from_slice(&COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());

    let mut out = Vec::with_capacity(len);
    let mut ctr: u64 = 0;
    while out.len() < len {
        let mut block_in = [0u8; 48];
        block_in[..40].copy_from_slice(&seed);
        block_in[40..48].copy_from_slice(&ctr.to_le_bytes());
        let digest = sha256(&block_in);
        let take = (len - out.len()).min(32);
        out.extend_from_slice(&digest[..take]);
        ctr += 1;
    }
    out
}
