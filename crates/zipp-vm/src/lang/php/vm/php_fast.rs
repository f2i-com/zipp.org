//! High-performance pure safe Rust fast paths for hot PHP 8.x runtime operations
//! (`unpack`, `json_encode`, `json_decode`, `str_replace`, `preg_match`,
//! `openssl_encrypt`/`openssl_decrypt`, `strlen`, `count`, `arr_get`, and batched array literals).
//!
//! 100% `#![forbid(unsafe_code)]`-compatible across native, `safe-sandbox`, and `wasm32`.
//! Every fast path either returns the exact PHP 8.4 result directly or returns
//! `Value::UNDEFINED` as a transparent fallback sentinel so the JS runtime handles
//! rare/exotic cases (e.g., `JsonSerializable`, `(?|)` branch reset, `ArrayAccess`,
//! custom error exceptions) with 100% fidelity.

use super::*;
use crate::heap::{key_bytes_eq, HeapObj, JsStr, ObjMap};
use crate::value::Value;
use rustc_hash::FxHashMap;
use std::borrow::Cow;
use std::sync::Arc;

const MAX_JSON_DEPTH: usize = 256;
const MAX_JSON_TEXT: usize = 1 << 26;
const MAX_UNPACK_CACHE: usize = 2048;
const MAX_PCRE_CACHE: usize = 1024;
const MAX_INTERN_STRINGS: usize = 512;
const MAX_INTERN_LEN: usize = 32;
const MAX_PHP_REGEX_PROGRAM_BYTES: usize = 4 * 1024 * 1024;

// ---- Cached PHP runtime state stored lazily on `Vm::php_fast` ----

pub(crate) struct PhpFastState {
    /// Cloned 9-slot `PhpArray` `ObjMap` template (`__php`, `m`, `next`, `shared`,
    /// `hasRefs`, `pos`, `_list`, `_e`, `_kv`) with slot `m` replaced by `Value::NULL` so
    /// it holds zero heap references (100% GC-safe without tracing!).
    arr_template: Option<ObjMap>,
    /// Cached global `Shape` ID for the 9-slot `PhpArray` layout (used with `Heap::alloc_finalized_static`
    /// for zero-malloc slab/pool allocation!).
    arr_shape: Option<u32>,
    slot_m: usize,
    slot_next: usize,
    slot_list: usize,
    /// GC-rooted intern pool for short ASCII keys/tokens (<= 32 bytes, max 512 entries).
    intern: FxHashMap<Box<[u8]>, Value>,
    /// Bounded cache of compiled `unpack()` format plans.
    unpack_cache: FxHashMap<String, Option<Arc<UnpackPlan>>>,
    /// 1-entry MRU cache for `unpack()` format string (`Value` handle is GC-rooted!).
    last_unpack_fmt: Value,
    last_unpack_plan: Option<Arc<UnpackPlan>>,
    /// Bounded cache of compiled PCRE patterns (`regress::Regex` + anchored literal prefix).
    pcre_cache: FxHashMap<String, CachedPcre>,
    /// Reusable scratch buffers for OpenSSL binary encode/decode (capped at 64 KiB).
    crypto_in_buf: Vec<u8>,
    crypto_out_buf: Vec<u8>,
    /// Last `json_encode` / `json_decode` error code (`0` = `JSON_ERROR_NONE`).
    pub(crate) last_json_err: u32,
}

impl PhpFastState {
    pub(crate) fn new() -> Self {
        Self {
            arr_template: None,
            arr_shape: None,
            slot_m: 1,
            slot_next: 2,
            slot_list: 6,
            intern: FxHashMap::default(),
            unpack_cache: FxHashMap::default(),
            last_unpack_fmt: Value::UNDEFINED,
            last_unpack_plan: None,
            pcre_cache: FxHashMap::default(),
            crypto_in_buf: Vec::new(),
            crypto_out_buf: Vec::new(),
            last_json_err: 0,
        }
    }

    /// Trace all GC-held `Value` handles inside `PhpFastState` (called by `vm/gc.rs`).
    pub(crate) fn roots(&self, mut visit: impl FnMut(Value)) {
        if self.last_unpack_fmt.is_heap() {
            visit(self.last_unpack_fmt);
        }
        for &v in self.intern.values() {
            visit(v);
        }
        for plan_opt in self.unpack_cache.values() {
            if let Some(plan) = plan_opt {
                for seg in &plan.segs {
                    if let UnpackKey::Val(v) = seg.single_key {
                        visit(v);
                    }
                }
            }
        }
    }
}

// ---- Fast zero-copy Latin-1 PHP byte-string conversion ----

/// Decode a `JsStr`'s WTF-8 bytes (holding Latin-1 code units U+0000..=U+00FF) into raw bytes.
/// Zero allocation and zero copy when ASCII; SSSE3 SIMD (native x86-64) or branchless scalar otherwise!
#[inline]
pub(crate) fn jsstr_to_php_bytes<'a>(s: &'a JsStr) -> Cow<'a, [u8]> {
    let raw = s.as_bytes();
    if s.is_ascii() {
        return Cow::Borrowed(raw);
    }
    let mut out = Vec::with_capacity(s.units());
    php_aes::utf8_to_latin1_into(raw, s.units(), &mut out);
    Cow::Owned(out)
}

/// Encode raw PHP bytes as a `JsStr` holding Latin-1 code units U+0000..=U+00FF.
/// Single-pass AVX2 high-byte check + exact-capacity Latin-1 -> UTF-8 + `JsStr::from_utf8_known`
/// (zero redundant ASCII scan, ~25% less memory traffic than `2*len`, skips `from_wtf8` rescan!).
#[inline]
pub(crate) fn php_bytes_to_jsstr(bytes: &[u8]) -> JsStr {
    match php_aes::latin1_to_utf8_jsstr_bytes(bytes) {
        None => JsStr::from_ascii_slice(bytes),
        Some(out) => JsStr::from_utf8_known(out, bytes.len(), false, false),
    }
}

/// True if `b` is a canonical PHP decimal int64 array key (`"0"`, `"42"`, `"-7"`).
#[inline]
fn parse_php_int_key_bytes(b: &[u8]) -> Option<i64> {
    if b.is_empty() || b.len() > 20 {
        return None;
    }
    let b0 = b[0];
    if b0 != b'-' && !b0.is_ascii_digit() {
        return None;
    }
    if b == b"0" {
        return Some(0);
    }
    let start = if b0 == b'-' { 1 } else { 0 };
    if start >= b.len() || !(b'1'..=b'9').contains(&b[start]) {
        return None;
    }
    if !b[start + 1..].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    std::str::from_utf8(b).ok()?.parse::<i64>().ok()
}

// ---- Pure Rust Base64 for direct `openssl_encrypt` / `openssl_decrypt` ----

fn b64_encode(input: &[u8]) -> Vec<u8> {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);
    for c in chunks.by_ref() {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
        out.push(T[((n >> 18) & 63) as usize]);
        out.push(T[((n >> 12) & 63) as usize]);
        out.push(T[((n >> 6) & 63) as usize]);
        out.push(T[(n & 63) as usize]);
    }
    match chunks.remainder() {
        [a] => {
            let n = (*a as u32) << 16;
            out.push(T[((n >> 18) & 63) as usize]);
            out.push(T[((n >> 12) & 63) as usize]);
            out.push(b'=');
            out.push(b'=');
        }
        [a, b] => {
            let n = ((*a as u32) << 16) | ((*b as u32) << 8);
            out.push(T[((n >> 18) & 63) as usize]);
            out.push(T[((n >> 12) & 63) as usize]);
            out.push(T[((n >> 6) & 63) as usize]);
            out.push(b'=');
        }
        _ => {}
    }
    out
}

fn b64_decode_strict(input: &[u8]) -> Option<Vec<u8>> {
    let mut clean = Vec::with_capacity(input.len());
    for &b in input {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            continue;
        }
        clean.push(b);
    }
    if clean.is_empty() {
        return Some(Vec::new());
    }
    if clean.len() % 4 != 0 {
        return None;
    }
    let val = |b: u8| -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some((b - b'A') as u32),
            b'a'..=b'z' => Some((b - b'a' + 26) as u32),
            b'0'..=b'9' => Some((b - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for (ci, chunk) in clean.chunks_exact(4).enumerate() {
        let is_last = (ci + 1) * 4 == clean.len();
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return None;
            }
            out.push(((a << 2) | (b >> 4)) as u8);
        } else if chunk[3] == b'=' {
            if !is_last {
                return None;
            }
            let c = val(chunk[2])?;
            out.push(((a << 2) | (b >> 4)) as u8);
            out.push((((b & 0xF) << 4) | (c >> 2)) as u8);
        } else {
            let c = val(chunk[2])?;
            let d = val(chunk[3])?;
            out.push(((a << 2) | (b >> 4)) as u8);
            out.push((((b & 0xF) << 4) | (c >> 2)) as u8);
            out.push((((c & 0x3) << 6) | d) as u8);
        }
    }
    Some(out)
}

// ---- `unpack()` compiled format plan (with pre-interned GC-rooted `Value` keys!) ----

#[derive(Clone, Copy)]
enum UnpackOp {
    StrNullPad,
    StrSpacePad,
    StrNullTerm,
    HexLo,
    HexHi,
    U8,
    I8,
    U16Be,
    U16Le,
    I16Le,
    U32Be,
    U32Le,
    I32Le,
    I64Le,
    I64Be,
    F32Le,
    F32Be,
    F64Le,
    F64Be,
    Skip,
    Back,
    Seek,
}

#[derive(Clone)]
enum UnpackKey {
    Int(i64),
    /// Pre-interned, GC-rooted `HeapObj::Str` `Value` (zero alloc per `unpack()` call!).
    Val(Value),
    Str(String),
}

#[derive(Clone)]
struct UnpackSeg {
    op: UnpackOp,
    elem_size: usize,
    rep: usize,
    star: bool,
    name: String,
    single_key: UnpackKey,
    is_single: bool,
}

struct UnpackPlan {
    segs: Vec<UnpackSeg>,
    /// True when every segment outputs at most 1 statically unique key (skips O(K^2) dedup!).
    all_unique_single: bool,
    out_cap: usize,
    max_int_key_next: i64,
}

// ---- Compiled PCRE cache for direct `preg_match` ----

enum CachedPcre {
    Unsupported,
    Ready {
        regex: Arc<regress::Regex>,
        anchored_start: bool,
        anchored_prefix: Option<Vec<u8>>,
        /// The names of the groups that have one, by group number.
        names: Vec<(usize, String)>,
        /// The pattern means something else for a subject that ends with a newline: PCRE's `$`
        /// also matches before it.
        ends: bool,
        /// Likewise for a subject with a carriage return, which ends a line only in JavaScript.
        lines: bool,
    },
}

fn extract_anchored_prefix(norm: &str, icase: bool, multiline: bool) -> Option<Vec<u8>> {
    if icase || multiline || !norm.starts_with('^') || !norm.is_ascii() {
        return None;
    }
    let bytes = norm.as_bytes();
    let mut depth = 0usize;
    let mut in_cls = false;
    let mut i = 1usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 2;
            continue;
        }
        if b == b'[' && !in_cls {
            in_cls = true;
        } else if b == b']' && in_cls {
            in_cls = false;
        } else if !in_cls {
            if b == b'(' {
                depth += 1;
            } else if b == b')' {
                depth = depth.saturating_sub(1);
            } else if b == b'|' && depth == 0 {
                return None;
            }
        }
        i += 1;
    }
    let mut prefix = Vec::new();
    let mut j = 1usize;
    while j < bytes.len() {
        let b = bytes[j];
        let (lit, next_j) = if b == b'\\' {
            if j + 1 >= bytes.len() {
                break;
            }
            let nx = bytes[j + 1];
            if nx.is_ascii_alphanumeric() {
                break;
            }
            (nx, j + 2)
        } else if matches!(
            b,
            b'^' | b'$' | b'.' | b'*' | b'+' | b'?' | b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'|'
        ) {
            break;
        } else {
            (b, j + 1)
        };
        let next_b = bytes.get(next_j).copied();
        if matches!(next_b, Some(b'?' | b'*' | b'{')) {
            break;
        }
        prefix.push(lit);
        if next_b == Some(b'+') {
            break;
        }
        j = next_j;
    }
    if prefix.is_empty() { None } else { Some(prefix) }
}

/// Compiles the patterns that mean the same in JavaScript, for subjects in ASCII. The runtime
/// (runtime/preg.js) translates the others.
fn compile_pcre_native(pattern: &str) -> CachedPcre {
    let bytes = pattern.as_bytes();
    if bytes.len() < 2 || !pattern.is_ascii() {
        return CachedPcre::Unsupported;
    }
    let open = bytes[0];
    let close = match open {
        b'(' => b')',
        b'[' => b']',
        b'{' => b'}',
        b'<' => b'>',
        c => c,
    };
    let mut end = None;
    let mut i = 1usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == close {
            end = Some(i);
            break;
        }
        i += 1;
    }
    let Some(end) = end else {
        return CachedPcre::Unsupported;
    };
    let body_raw = &pattern[1..end];
    let mods = &pattern[end + 1..];

    let mut icase = false;
    let mut multiline = false;
    let mut dotall = false;
    let mut is_unicode = false;
    let mut extended = false;
    let mut anchored_a = false;
    let mut dollar_end_only = false;
    for mb in mods.bytes() {
        match mb {
            b'i' => icase = true,
            b'm' => multiline = true,
            b's' => dotall = true,
            b'u' => is_unicode = true,
            b'x' => extended = true,
            b'A' => anchored_a = true,
            b'D' => dollar_end_only = true,
            b'S' => {}
            _ => return CachedPcre::Unsupported,
        }
    }
    if anchored_a && multiline {
        return CachedPcre::Unsupported;
    }

    let body_owned: String;
    let body = if extended {
        let mut out = String::with_capacity(body_raw.len());
        let rb = body_raw.as_bytes();
        let mut k = 0;
        let mut in_cls = false;
        while k < rb.len() {
            let c = rb[k];
            if c == b'\\' && k + 1 < rb.len() {
                out.push('\\');
                out.push(rb[k + 1] as char);
                k += 2;
                continue;
            }
            if c == b'[' {
                in_cls = true;
            } else if c == b']' {
                in_cls = false;
            }
            if !in_cls {
                if c == b'#' {
                    while k < rb.len() && rb[k] != b'\n' {
                        k += 1;
                    }
                    continue;
                }
                if matches!(c, b' ' | b'\t' | b'\r' | b'\n') {
                    k += 1;
                    continue;
                }
            }
            out.push(c as char);
            k += 1;
        }
        body_owned = out;
        body_owned.as_str()
    } else {
        body_raw
    };

    let mut norm = String::with_capacity(body.len());
    let bb = body.as_bytes();
    let mut k = 0usize;
    let mut in_cls = false;
    let mut groups = 0usize;
    let mut names = Vec::new();
    let mut ends = false;
    let mut lines = multiline;
    let unescape_delim = close != b'/'
        && close != b'\\'
        && !matches!(
            close,
            b'^' | b'$' | b'.' | b'*' | b'+' | b'?' | b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'|'
        );
    while k < bb.len() {
        let c = bb[k];
        if c == b'\\' && k + 1 < bb.len() {
            let nx = bb[k + 1];
            if unescape_delim && nx == close {
                norm.push(nx as char);
                k += 2;
                continue;
            }
            if !in_cls && !multiline && matches!(nx, b'A' | b'z' | b'Z') {
                norm.push(if nx == b'A' { '^' } else { '$' });
                ends |= nx == b'Z';
                k += 2;
                continue;
            }
            if nx.is_ascii_alphanumeric() {
                let same = match nx {
                    b'd' | b'D' | b'w' | b'W' | b's' | b'S' | b'n' | b'r' | b't' | b'f' => true,
                    b'b' | b'B' => !in_cls,
                    b'x' => bb.len() > k + 3 && bb[k + 2].is_ascii_hexdigit() && bb[k + 3].is_ascii_hexdigit(),
                    _ => false,
                };
                if !same {
                    return CachedPcre::Unsupported;
                }
            }
            if is_unicode
                && matches!(
                    nx,
                    b':' | b'_' | b';' | b'\'' | b'"' | b'#' | b'%' | b'~' | b'!' | b',' | b'=' | b'@' | b'`'
                )
            {
                norm.push(nx as char);
                k += 2;
                continue;
            }
            norm.push('\\');
            norm.push(nx as char);
            k += 2;
            continue;
        }
        if c == b'[' && !in_cls {
            // A `]` that comes first is one of the characters.
            let first = k + 1 + usize::from(bb.get(k + 1) == Some(&b'^'));
            if bb.get(first) == Some(&b']') {
                return CachedPcre::Unsupported;
            }
            in_cls = true;
            norm.push('[');
            k += 1;
            continue;
        }
        if c == b'[' && matches!(bb.get(k + 1), Some(b':' | b'.' | b'=')) {
            return CachedPcre::Unsupported;
        }
        if c == b']' && in_cls {
            in_cls = false;
            norm.push(']');
            k += 1;
            continue;
        }
        if !in_cls {
            if c == b'(' && k + 1 < bb.len() {
                if bb[k + 1] == b'*' {
                    return CachedPcre::Unsupported;
                }
                if bb[k + 1] == b'?' {
                    let rest = &bb[k + 2..];
                    let skip = match rest {
                        [b':' | b'=' | b'!', ..] => 0,
                        [b'P', b'<', ..] => 2,
                        [b'<', b2, ..] if !matches!(b2, b'=' | b'!') => 1,
                        // Atomic groups, lookbehind, inline flags, conditions, recursion.
                        _ => return CachedPcre::Unsupported,
                    };
                    if skip > 0 {
                        let name: Vec<u8> = rest[skip..]
                            .iter()
                            .copied()
                            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                            .collect();
                        let Ok(name) = String::from_utf8(name) else {
                            return CachedPcre::Unsupported;
                        };
                        if name.is_empty() || bb.get(k + 2 + skip + name.len()) != Some(&b'>') {
                            return CachedPcre::Unsupported;
                        }
                        groups += 1;
                        norm.push_str("(?<");
                        norm.push_str(&name);
                        norm.push('>');
                        k += 3 + skip + name.len();
                        names.push((groups, name));
                        continue;
                    }
                }
            }
            match c {
                b'(' => groups += usize::from(bb.get(k + 1) != Some(&b'?')),
                b'$' => ends |= !multiline && !dollar_end_only,
                b'.' => lines |= !dotall,
                // A possessive quantifier, and `{,n}`, which is literal text in JavaScript.
                b'+' | b'*' | b'?' | b'}' if bb.get(k + 1) == Some(&b'+') => {
                    return CachedPcre::Unsupported;
                }
                b'{' if bb.get(k + 1) == Some(&b',') => return CachedPcre::Unsupported,
                _ => {}
            }
        }
        norm.push(c as char);
        k += 1;
    }

    if anchored_a && !norm.starts_with('^') {
        norm = format!("^(?:{norm})");
    }

    let mut flags = String::new();
    if icase {
        flags.push('i');
    }
    if multiline {
        flags.push('m');
    }
    if dotall {
        flags.push('s');
    }
    if is_unicode {
        flags.push('u');
    }

    let anchored_prefix = extract_anchored_prefix(&norm, icase, multiline);
    let anchored_start = anchored_a || (norm.starts_with('^') && !multiline && anchored_prefix.is_some());

    let limits = regress::CompileLimits {
        max_program_bytes: MAX_PHP_REGEX_PROGRAM_BYTES,
    };
    let cps: Vec<u32> = norm.chars().map(|c| c as u32).collect();
    match regress::Regex::from_unicode_byteopt_with_limits(cps.into_iter(), flags.as_str(), limits) {
        Ok(re) => CachedPcre::Ready {
            regex: Arc::new(re),
            anchored_start,
            anchored_prefix,
            names,
            ends,
            lines,
        },
        Err(_) => CachedPcre::Unsupported,
    }
}

// ---- Direct PHP JSON encoder / decoder helpers ----

/// Writes a string. False if it is not valid UTF-8, which is an error in PHP.
#[inline]
fn php_json_quote_bytes(out: &mut Vec<u8>, bytes: &[u8], ascii: bool, esc_slash: bool, esc_uni: bool) -> bool {
    if ascii {
        let mut clean = true;
        for &b in bytes {
            if b < 0x20 || b == b'"' || b == b'\\' || (esc_slash && b == b'/') {
                clean = false;
                break;
            }
        }
        if clean {
            out.push(b'"');
            out.extend_from_slice(bytes);
            out.push(b'"');
            return true;
        }
    }

    let utf8_owned: String;
    let text: &str = if ascii {
        std::str::from_utf8(bytes).unwrap_or("")
    } else {
        let mut raw = Vec::with_capacity(bytes.len());
        php_aes::utf8_to_latin1_into(bytes, bytes.len(), &mut raw);
        let Ok(text) = String::from_utf8(raw) else {
            return false;
        };
        utf8_owned = text;
        &utf8_owned
    };

    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(b'"');
    for ch in text.chars() {
        match ch {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '/' if esc_slash => out.extend_from_slice(b"\\/"),
            '\x08' => out.extend_from_slice(b"\\b"),
            '\x0c' => out.extend_from_slice(b"\\f"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            c if (c as u32) < 0x20 => {
                let u = c as u32;
                out.extend_from_slice(&[b'\\', b'u', b'0', b'0', HEX[((u >> 4) & 0xF) as usize], HEX[(u & 0xF) as usize]]);
            }
            c if (c as u32) >= 0x80 => {
                // The line separators are escaped even with JSON_UNESCAPED_UNICODE.
                if esc_uni || matches!(c, '\u{2028}' | '\u{2029}') {
                    let mut units = [0u16; 2];
                    for &u in c.encode_utf16(&mut units).iter() {
                        out.extend_from_slice(&[
                            b'\\',
                            b'u',
                            HEX[((u >> 12) & 0xF) as usize],
                            HEX[((u >> 8) & 0xF) as usize],
                            HEX[((u >> 4) & 0xF) as usize],
                            HEX[(u & 0xF) as usize],
                        ]);
                    }
                } else {
                    let mut u8buf = [0u8; 4];
                    for &b in c.encode_utf8(&mut u8buf).as_bytes() {
                        if b < 0x80 {
                            out.push(b);
                        } else {
                            out.push(0xC0 | (b >> 6));
                            out.push(0x80 | (b & 0x3F));
                        }
                    }
                }
            }
            c => out.push(c as u8),
        }
    }
    out.push(b'"');
    true
}

struct PhpJsonParser<'s> {
    src: &'s [u8],
    i: usize,
}

impl<'s> PhpJsonParser<'s> {
    #[inline]
    fn ws(&mut self) {
        super::helpers_json::json_skip_ws(self.src, &mut self.i);
    }

    fn value(&mut self, vm: &mut Vm<'_>, depth: usize) -> Option<Value> {
        if depth > MAX_JSON_DEPTH {
            return None;
        }
        self.ws();
        let c = *self.src.get(self.i)?;
        match c {
            b'{' => self.object(vm, depth),
            b'[' => self.array(vm, depth),
            b'"' => self.string(vm, false),
            b't' => self.word(b"true", Value::TRUE),
            b'f' => self.word(b"false", Value::FALSE),
            b'n' => self.word(b"null", Value::NULL),
            b'-' | b'0'..=b'9' => self.number(vm),
            _ => None,
        }
    }

    #[inline]
    fn word(&mut self, w: &[u8], v: Value) -> Option<Value> {
        if self.src[self.i..].starts_with(w) {
            self.i += w.len();
            Some(v)
        } else {
            None
        }
    }

    fn number(&mut self, vm: &mut Vm<'_>) -> Option<Value> {
        let b = self.src;
        let start = self.i;
        let mut i = start;
        let neg = if b.get(i) == Some(&b'-') {
            i += 1;
            true
        } else {
            false
        };
        match b.get(i) {
            Some(b'0') => {
                i += 1;
                if b.get(i).is_some_and(u8::is_ascii_digit) {
                    return None;
                }
            }
            Some(c) if c.is_ascii_digit() => {
                i += 1;
                while b.get(i).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                }
            }
            _ => return None,
        }
        let mut is_float = false;
        if b.get(i) == Some(&b'.') {
            is_float = true;
            i += 1;
            if !b.get(i).is_some_and(u8::is_ascii_digit) {
                return None;
            }
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        }
        if matches!(b.get(i), Some(b'e' | b'E')) {
            is_float = true;
            i += 1;
            if matches!(b.get(i), Some(b'+' | b'-')) {
                i += 1;
            }
            if !b.get(i).is_some_and(u8::is_ascii_digit) {
                return None;
            }
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        }
        self.i = i;
        let slice = &b[start..i];
        if !is_float {
            let dlen = slice.len() - usize::from(neg);
            if dlen <= 15 {
                let mut acc: i64 = 0;
                for &d in &slice[usize::from(neg)..] {
                    acc = acc * 10 + (d - b'0') as i64;
                }
                let val = if neg { -acc } else { acc };
                return Some(vm.php_int_val(val));
            }
            let tok = std::str::from_utf8(slice).ok()?;
            if let Ok(iv) = tok.parse::<i64>() {
                return Some(vm.make_bigint(iv as i128));
            }
            return crate::num_parse::parse_f64(tok).map(Value::num);
        }
        let tok = std::str::from_utf8(slice).ok()?;
        let f = crate::num_parse::parse_f64(tok)?;
        Some(Value::num(f))
    }

    #[inline]
    fn string(&mut self, vm: &mut Vm<'_>, is_key: bool) -> Option<Value> {
        let start = self.i + 1;
        let mut j = start;
        let mut pure_ascii = true;
        while let Some(&c) = self.src.get(j) {
            if c == b'"' || c == b'\\' || c < 0x20 {
                break;
            }
            if c >= 0x80 {
                pure_ascii = false;
            }
            j += 1;
        }
        if self.src.get(j) == Some(&b'"') && pure_ascii {
            let slice = &self.src[start..j];
            self.i = j + 1;
            if slice.is_empty() {
                return Some(Value::heap(crate::heap::INTERN_EMPTY));
            }
            if slice.len() == 1 {
                return Some(Value::heap(slice[0] as u32));
            }
            if is_key && slice.len() <= MAX_INTERN_LEN {
                return Some(vm.php_intern_ascii(slice));
            }
            if slice.len() <= 8 {
                return Some(vm.php_intern_ascii(slice));
            }
            return Some(Value::heap(vm.heap.alloc_js(JsStr::from_ascii_slice(slice))));
        }
        let js_str = super::helpers_json::json_parse_string(self.src, &mut self.i).ok()?;
        if js_str.is_ascii() {
            return Some(Value::heap(vm.heap.alloc_js(js_str)));
        }
        // Half of a surrogate pair is an error in PHP.
        std::str::from_utf8(js_str.as_bytes()).ok()?;
        let php_str = php_bytes_to_jsstr(js_str.as_bytes());
        Some(Value::heap(vm.heap.alloc_js(php_str)))
    }

    #[inline]
    fn object_key(&mut self, vm: &mut Vm<'_>, next: &mut i64) -> Option<Value> {
        let start = self.i + 1;
        let mut j = start;
        let mut pure_ascii = true;
        while let Some(&c) = self.src.get(j) {
            if c == b'"' || c == b'\\' || c < 0x20 {
                break;
            }
            if c >= 0x80 {
                pure_ascii = false;
            }
            j += 1;
        }
        if self.src.get(j) == Some(&b'"') && pure_ascii {
            let slice = &self.src[start..j];
            self.i = j + 1;
            if slice.is_empty() {
                return Some(Value::heap(crate::heap::INTERN_EMPTY));
            }
            let b0 = slice[0];
            if (b0 == b'-' || b0.is_ascii_digit()) && slice.len() <= 20 {
                if let Some(ik) = parse_php_int_key_bytes(slice) {
                    if ik >= *next {
                        *next = ik.saturating_add(1);
                    }
                    return Some(vm.php_int_val(ik));
                }
            }
            if slice.len() == 1 {
                return Some(Value::heap(b0 as u32));
            }
            if slice.len() <= MAX_INTERN_LEN {
                return Some(vm.php_intern_ascii(slice));
            }
            return Some(Value::heap(vm.heap.alloc_js(JsStr::from_ascii_slice(slice))));
        }
        let raw_k = self.string(vm, true)?;
        let kidx = raw_k.heap_index();
        let int_k = match vm.heap.get(kidx) {
            HeapObj::Str(ks) if ks.is_ascii() => {
                let b = ks.as_bytes();
                let b0 = b.first().copied().unwrap_or(0);
                if (b0 == b'-' || b0.is_ascii_digit()) && b.len() <= 20 {
                    parse_php_int_key_bytes(b)
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(ik) = int_k {
            if ik >= *next {
                *next = ik.saturating_add(1);
            }
            return Some(vm.php_int_val(ik));
        }
        Some(raw_k)
    }

    fn array(&mut self, vm: &mut Vm<'_>, depth: usize) -> Option<Value> {
        self.i += 1;
        let mut keys = Vec::with_capacity(4);
        let mut vals = Vec::with_capacity(4);
        self.ws();
        if self.src.get(self.i) == Some(&b']') {
            self.i += 1;
        } else {
            let mut idx: i64 = 0;
            loop {
                let v = self.value(vm, depth + 1)?;
                keys.push(vm.php_int_val(idx));
                vals.push(v);
                idx += 1;
                self.ws();
                match self.src.get(self.i) {
                    Some(b',') => self.i += 1,
                    Some(b']') => {
                        self.i += 1;
                        break;
                    }
                    _ => return None,
                }
            }
        }
        let next = keys.len() as i64;
        vm.php_alloc_array(keys, vals, next, true)
    }

    fn object(&mut self, vm: &mut Vm<'_>, depth: usize) -> Option<Value> {
        self.i += 1;
        let mut keys: Vec<Value> = Vec::with_capacity(4);
        let mut vals: Vec<Value> = Vec::with_capacity(4);
        let mut next: i64 = 0;
        self.ws();
        if self.src.get(self.i) == Some(&b'}') {
            self.i += 1;
        } else {
            loop {
                self.ws();
                if self.src.get(self.i) != Some(&b'"') {
                    return None;
                }
                let k = self.object_key(vm, &mut next)?;
                self.ws();
                if self.src.get(self.i) != Some(&b':') {
                    return None;
                }
                self.i += 1;
                let v = self.value(vm, depth + 1)?;
                // Each key is compared with all before it. The runtime reads large objects.
                if keys.len() >= 512 {
                    return None;
                }
                if let Some(p) = keys.iter().position(|&prev| vm.php_key_eq(prev, k)) {
                    vals[p] = v;
                } else {
                    keys.push(k);
                    vals.push(v);
                }
                self.ws();
                match self.src.get(self.i) {
                    Some(b',') => self.i += 1,
                    Some(b'}') => {
                        self.i += 1;
                        break;
                    }
                    _ => return None,
                }
            }
        }
        vm.php_alloc_array(keys, vals, next, false)
    }
}

// ---- Vm methods ----

impl<'p> Vm<'p> {
    #[inline]
    pub(crate) fn php_fast_state(&mut self) -> &mut PhpFastState {
        self.php_fast
            .get_or_insert_with(|| Box::new(PhpFastState::new()))
    }

    #[inline]
    pub(crate) fn php_int_val(&mut self, n: i64) -> Value {
        if let Some(v) = Value::small_bigint(n as i128) {
            v
        } else {
            self.make_bigint(n as i128)
        }
    }

    /// Intern a short ASCII string (<= 32 bytes) in the GC-rooted VM pool.
    #[inline]
    fn php_intern_ascii(&mut self, bytes: &[u8]) -> Value {
        if bytes.is_empty() {
            return Value::heap(crate::heap::INTERN_EMPTY);
        }
        if bytes.len() == 1 && bytes[0] < 128 {
            return Value::heap(bytes[0] as u32);
        }
        if bytes.len() <= MAX_INTERN_LEN {
            if let Some(st) = self.php_fast.as_deref() {
                if let Some(&v) = st.intern.get(bytes) {
                    return v;
                }
            }
            let v = Value::heap(self.heap.alloc_js(JsStr::from_ascii_slice(bytes)));
            let st = self.php_fast_state();
            if st.intern.len() < MAX_INTERN_STRINGS {
                st.intern.insert(bytes.to_vec().into_boxed_slice(), v);
            }
            return v;
        }
        Value::heap(self.heap.alloc_js(JsStr::from_ascii_slice(bytes)))
    }

    /// Unwrap a `PhpRef` (`{ __php: 5, v }`) in O(1) without JS calls.
    #[inline]
    fn php_deref_fast(&self, v: Value) -> Value {
        if !v.is_heap() {
            return v;
        }
        if let HeapObj::Object(m) = self.heap.get(v.heap_index()) {
            if !m.is_ctor && m.slot_len() >= 2 && m.key_at(0) == "__php" && m.val_at(0) == Value::num(5.0) {
                if m.key_at(1) == "v" {
                    return m.val_at(1);
                }
                if let Some(s) = m.pos("v") {
                    return m.val_at(s);
                }
            }
        }
        v
    }

    /// Write `val` into a `PhpRef`'s `.v` slot in Rust (if `ref_v` is a valid `PhpRef`).
    #[inline]
    fn php_set_ref(&mut self, ref_v: Value, val: Value) -> bool {
        if !ref_v.is_heap() {
            return false;
        }
        let idx = ref_v.heap_index();
        let slot = match self.heap.get(idx) {
            HeapObj::Object(m)
                if !m.is_ctor && m.slot_len() >= 2 && m.key_at(0) == "__php" && m.val_at(0) == Value::num(5.0) =>
            {
                if m.key_at(1) == "v" {
                    Some(1)
                } else {
                    m.pos("v")
                }
            }
            _ => None,
        };
        if let Some(s) = slot {
            self.heap.write_barrier_val(idx, val);
            if let HeapObj::Object(m) = self.heap.get_mut(idx) {
                m.set_val_at(s, val);
            }
            self.heap.version_step(idx);
            return true;
        }
        false
    }

    #[inline]
    fn php_mark_shared_if_arr(&mut self, v: Value) {
        if !v.is_heap() {
            return;
        }
        let idx = v.heap_index();
        let slot = match self.heap.get(idx) {
            HeapObj::Object(m)
                if !m.is_ctor && m.slot_len() >= 4 && m.key_at(0) == "__php" && m.val_at(0) == Value::num(1.0) =>
            {
                if m.key_at(3) == "shared" {
                    Some(3)
                } else {
                    m.pos("shared")
                }
            }
            _ => None,
        };
        if let Some(s) = slot {
            if let HeapObj::Object(m) = self.heap.get_mut(idx) {
                m.set_val_at(s, Value::TRUE);
            }
        }
    }

    /// Allocate a `PhpArray` directly from `(keys, vals, next, is_list)` using `Heap::alloc_finalized_static`
    /// (zero-malloc pooled `ObjMap` shell + slab value cell + pre-settled JIT shape!) when static key plans
    /// are enabled, falling back to cloning `arr_template` otherwise.
    #[inline]
    fn php_alloc_array(
        &mut self,
        keys: Vec<Value>,
        vals: Vec<Value>,
        next: i64,
        is_list: bool,
    ) -> Option<Value> {
        if crate::bytecode::static_key_plans_enabled() {
            let shape = match self.php_fast.as_deref().and_then(|st| st.arr_shape) {
                Some(s) => s,
                None => {
                    let data = crate::shape::attr_bits(true, true, true, false);
                    let mut sh = crate::shape::EMPTY;
                    for k in ["__php", "m", "next", "shared", "hasRefs", "pos", "_list", "_e", "_kv"] {
                        sh = crate::shape::add(sh, k, data);
                    }
                    self.php_fast_state().arr_shape = Some(sh);
                    sh
                }
            };
            static PHP_ARR_PLAN: std::sync::OnceLock<crate::bytecode::StaticKeyPlan> =
                std::sync::OnceLock::new();
            let plan = PHP_ARR_PLAN.get_or_init(|| {
                crate::bytecode::StaticKeyPlan::new(vec![
                    "__php".into(),
                    "m".into(),
                    "next".into(),
                    "shared".into(),
                    "hasRefs".into(),
                    "pos".into(),
                    "_list".into(),
                    "_e".into(),
                    "_kv".into(),
                ])
            });
            let map_idx = self.heap.alloc(HeapObj::Map { keys, vals });
            let next_v = self.php_int_val(next);
            let slots = [
                Value::num(1.0),
                Value::heap(map_idx),
                next_v,
                Value::FALSE,
                Value::FALSE,
                Value::num(0.0),
                Value::bool(is_list),
                Value::NULL,
                Value::NULL,
            ];
            let idx = self.heap.alloc_finalized_static(plan, &slots, shape);
            return Some(self.adopt_current_realm_object(idx));
        }
        let (mut tmpl, slot_m, slot_next, slot_list) = {
            let st = self.php_fast.as_deref()?;
            let t = st.arr_template.as_ref()?.clone();
            (t, st.slot_m, st.slot_next, st.slot_list)
        };
        let map_idx = self.heap.alloc(HeapObj::Map { keys, vals });
        let next_v = self.php_int_val(next);
        tmpl.set_val_at(slot_m, Value::heap(map_idx));
        tmpl.set_val_at(slot_next, next_v);
        tmpl.set_val_at(slot_list, Value::bool(is_list));
        Some(self.alloc_object_current_realm(tmpl))
    }

    #[inline]
    fn php_key_eq(&self, a: Value, b: Value) -> bool {
        if a.bits() == b.bits() {
            return true;
        }
        if a.is_heap() && b.is_heap() {
            match (self.heap.get(a.heap_index()), self.heap.get(b.heap_index())) {
                (HeapObj::Str(sa), HeapObj::Str(sb)) => key_bytes_eq(sa.as_bytes(), sb.as_bytes()),
                (HeapObj::BigInt(na), HeapObj::BigInt(nb)) => na == nb,
                _ => false,
            }
        } else {
            false
        }
    }

    #[inline]
    fn php_flatten_str_idx(&mut self, v: Value) -> Option<u32> {
        if !v.is_heap() {
            return None;
        }
        let idx = v.heap_index();
        if matches!(self.heap.get(idx), HeapObj::Str(_)) {
            return Some(idx);
        }
        if !self.heap.is_str_like(idx) {
            return None;
        }
        self.heap.flatten(idx);
        if matches!(self.heap.get(idx), HeapObj::Str(_)) {
            Some(idx)
        } else {
            None
        }
    }

    #[inline]
    fn php_opt_i64(&self, v: Value) -> Option<i64> {
        let v = self.php_deref_fast(v);
        if let Some(n) = v.small_bigint_val() {
            return Some(n);
        }
        if v.is_number() {
            let f = v.as_f64();
            if f.is_finite() {
                return Some(f as i64);
            }
        }
        if v.is_heap() {
            if let HeapObj::BigInt(n) = self.heap.get(v.heap_index()) {
                return i64::try_from(*n).ok();
            }
        }
        None
    }

    fn compile_unpack_plan_interned(&mut self, fmt: &str) -> Option<UnpackPlan> {
        let mut segs = Vec::new();
        let mut seen_str_keys: Vec<String> = Vec::new();
        let mut seen_int_keys: Vec<i64> = Vec::new();
        let mut all_unique_single = true;
        let mut out_cap = 0usize;
        let mut max_int_key_next: i64 = 0;

        for raw_part in fmt.split('/') {
            let part = raw_part.trim();
            if part.is_empty() {
                continue;
            }
            let bytes = part.as_bytes();
            let code = bytes[0] as char;
            let mut idx = 1usize;
            let mut star = false;
            let mut rep = 1usize;
            if idx < bytes.len() && bytes[idx] == b'*' {
                star = true;
                idx += 1;
            } else {
                let ns = idx;
                while idx < bytes.len() && bytes[idx].is_ascii_digit() {
                    idx += 1;
                }
                if idx > ns {
                    rep = part[ns..idx].parse::<usize>().ok()?;
                }
            }
            let name = &part[idx..];
            let (op, elem_size) = match code {
                'a' => (UnpackOp::StrNullPad, 1),
                'A' => (UnpackOp::StrSpacePad, 1),
                'Z' => (UnpackOp::StrNullTerm, 1),
                'h' => (UnpackOp::HexLo, 1),
                'H' => (UnpackOp::HexHi, 1),
                'C' => (UnpackOp::U8, 1),
                'c' => (UnpackOp::I8, 1),
                'n' => (UnpackOp::U16Be, 2),
                'v' | 'S' => (UnpackOp::U16Le, 2),
                's' => (UnpackOp::I16Le, 2),
                'N' => (UnpackOp::U32Be, 4),
                'V' | 'L' | 'I' => (UnpackOp::U32Le, 4),
                'l' | 'i' => (UnpackOp::I32Le, 4),
                'P' | 'Q' | 'q' => (UnpackOp::I64Le, 8),
                'J' => (UnpackOp::I64Be, 8),
                'f' | 'g' => (UnpackOp::F32Le, 4),
                'G' => (UnpackOp::F32Be, 4),
                'd' | 'e' => (UnpackOp::F64Le, 8),
                'E' => (UnpackOp::F64Be, 8),
                'x' => (UnpackOp::Skip, 1),
                'X' => (UnpackOp::Back, 1),
                '@' => (UnpackOp::Seek, 1),
                _ => return None,
            };
            let is_str_or_hex = matches!(
                op,
                UnpackOp::StrNullPad | UnpackOp::StrSpacePad | UnpackOp::StrNullTerm | UnpackOp::HexLo | UnpackOp::HexHi
            );
            let is_move = matches!(op, UnpackOp::Skip | UnpackOp::Back | UnpackOp::Seek);
            let is_single = (!star && rep == 1 && !name.is_empty()) || is_str_or_hex;
            let single_key = if name.is_empty() {
                UnpackKey::Int(1)
            } else if let Some(ik) = parse_php_int_key_bytes(name.as_bytes()) {
                UnpackKey::Int(ik)
            } else if name.is_ascii() && name.len() <= MAX_INTERN_LEN {
                UnpackKey::Val(self.php_intern_ascii(name.as_bytes()))
            } else {
                UnpackKey::Str(name.to_owned())
            };
            if !is_move {
                if !is_single {
                    all_unique_single = false;
                } else {
                    out_cap += 1;
                    match &single_key {
                        UnpackKey::Int(ik) => {
                            if seen_int_keys.contains(ik) {
                                all_unique_single = false;
                            } else {
                                seen_int_keys.push(*ik);
                                if *ik >= max_int_key_next {
                                    max_int_key_next = ik.saturating_add(1);
                                }
                            }
                        }
                        UnpackKey::Val(_) | UnpackKey::Str(_) => {
                            if seen_str_keys.iter().any(|s| s == name) {
                                all_unique_single = false;
                            } else {
                                seen_str_keys.push(name.to_owned());
                            }
                        }
                    }
                }
            }
            segs.push(UnpackSeg {
                op,
                elem_size,
                rep,
                star,
                name: name.to_owned(),
                single_key,
                is_single,
            });
        }
        Some(UnpackPlan {
            segs,
            all_unique_single,
            out_cap: out_cap.max(4),
            max_int_key_next,
        })
    }

    pub(crate) fn php_fast_init_native(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        let a0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        let a1 = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        if a0 == Value::num(0.0) {
            let err = self.php_fast.as_deref().map(|s| s.last_json_err).unwrap_or(0);
            return Ok(self.php_int_val(err as i64));
        }
        if a0 == Value::num(1.0) {
            let code = self.php_opt_i64(a1).unwrap_or(0) as u32;
            self.php_fast_state().last_json_err = code;
            return Ok(Value::UNDEFINED);
        }
        if a0.is_heap() {
            if let HeapObj::Object(m) = self.heap.get(a0.heap_index()) {
                let expected = ["__php", "m", "next", "shared", "hasRefs", "pos", "_list", "_e", "_kv"];
                if !m.is_ctor
                    && m.extensible
                    && m.slot_len() == expected.len()
                    && expected
                        .iter()
                        .enumerate()
                        .all(|(i, k)| m.key_at(i) == *k && !m.attr_at(i).accessor)
                {
                    let mut tmpl = (**m).clone();
                    tmpl.set_val_at(1, Value::NULL);
                    let data = crate::shape::attr_bits(true, true, true, false);
                    let mut sh = crate::shape::EMPTY;
                    for k in expected {
                        sh = crate::shape::add(sh, k, data);
                    }
                    let st = self.php_fast_state();
                    st.arr_template = Some(tmpl);
                    st.arr_shape = Some(sh);
                    st.slot_m = 1;
                    st.slot_next = 2;
                    st.slot_list = 6;
                }
            }
        }
        if a1.is_heap() {
            self.php_empty_cow_arr = a1;
        }
        Ok(Value::TRUE)
    }

    /// `__zipp_php_arr_lit(v0, v1, ...)` (variadic flat) OR `__zipp_php_arr_lit([v0, v1, ...])` (legacy).
    pub(crate) fn php_arr_lit_native(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        // Legacy 1-arg JS Array wrapper used by `R.arrLit(jsArr)` for >16 elements.
        if args.len() == 1 && args[0].is_heap() && matches!(self.heap.get(args[0].heap_index()), HeapObj::Array(_)) {
            let items: Vec<Value> = match self.heap.get(args[0].heap_index()) {
                HeapObj::Array(v) => v.clone(),
                _ => return Ok(Value::UNDEFINED),
            };
            let n = items.len();
            let mut keys = Vec::with_capacity(n);
            let mut vals = Vec::with_capacity(n);
            for (i, raw) in items.into_iter().enumerate() {
                let v = self.php_deref_fast(raw);
                self.php_mark_shared_if_arr(v);
                keys.push(self.php_int_val(i as i64));
                vals.push(v);
            }
            return Ok(self.php_alloc_array(keys, vals, n as i64, true).unwrap_or(Value::UNDEFINED));
        }
        // Flat variadic fast path (zero intermediate JS Array allocation!).
        let n = args.len();
        let mut keys = Vec::with_capacity(n);
        let mut vals = Vec::with_capacity(n);
        for (i, &raw) in args.iter().enumerate() {
            let v = self.php_deref_fast(raw);
            self.php_mark_shared_if_arr(v);
            keys.push(self.php_int_val(i as i64));
            vals.push(v);
        }
        Ok(self.php_alloc_array(keys, vals, n as i64, true).unwrap_or(Value::UNDEFINED))
    }

    /// `__zipp_php_arr_map_lit(k0, v0, k1, v1, ...)` (flat variadic) OR `(keysJsArr, valsJsArr)` (legacy).
    pub(crate) fn php_arr_map_lit_native(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        if args.len() == 2
            && args[0].is_heap()
            && args[1].is_heap()
            && matches!(self.heap.get(args[0].heap_index()), HeapObj::Array(_))
            && matches!(self.heap.get(args[1].heap_index()), HeapObj::Array(_))
        {
            let raw_keys: Vec<Value> = match self.heap.get(args[0].heap_index()) {
                HeapObj::Array(v) => v.clone(),
                _ => return Ok(Value::UNDEFINED),
            };
            let raw_vals: Vec<Value> = match self.heap.get(args[1].heap_index()) {
                HeapObj::Array(v) => v.clone(),
                _ => return Ok(Value::UNDEFINED),
            };
            if raw_keys.len() != raw_vals.len() {
                return Ok(Value::UNDEFINED);
            }
            let n = raw_keys.len();
            let mut keys: Vec<Value> = Vec::with_capacity(n);
            let mut vals: Vec<Value> = Vec::with_capacity(n);
            for (k, raw_v) in raw_keys.into_iter().zip(raw_vals.into_iter()) {
                if k.is_heap() {
                    self.heap.flatten(k.heap_index());
                }
                let v = self.php_deref_fast(raw_v);
                self.php_mark_shared_if_arr(v);
                if let Some(pos) = keys.iter().position(|&prev| self.php_key_eq(prev, k)) {
                    vals[pos] = v;
                } else {
                    keys.push(k);
                    vals.push(v);
                }
            }
            return Ok(self.php_alloc_array(keys, vals, 0, false).unwrap_or(Value::UNDEFINED));
        }
        if args.len() % 2 != 0 {
            return Ok(Value::UNDEFINED);
        }
        let pairs = args.len() / 2;
        let mut keys: Vec<Value> = Vec::with_capacity(pairs);
        let mut vals: Vec<Value> = Vec::with_capacity(pairs);
        for i in 0..pairs {
            let k = args[2 * i];
            if k.is_heap() && !matches!(self.heap.get(k.heap_index()), HeapObj::Str(_)) {
                self.heap.flatten(k.heap_index());
            }
            let v = self.php_deref_fast(args[2 * i + 1]);
            self.php_mark_shared_if_arr(v);
            if let Some(pos) = keys.iter().position(|&prev| self.php_key_eq(prev, k)) {
                vals[pos] = v;
            } else {
                keys.push(k);
                vals.push(v);
            }
        }
        Ok(self.php_alloc_array(keys, vals, 0, false).unwrap_or(Value::UNDEFINED))
    }

    /// `__zipp_php_arr_get(target, canonicalKey)`: O(1) Rust element lookup for statically canonical keys.
    /// Returns value (or `null` if absent on a `PhpArray`), or `undefined` sentinel to fall back to JS `idxGet`.
    pub(crate) fn php_arr_get_native(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        let target = args.first().copied().unwrap_or(Value::UNDEFINED);
        let key = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        if !target.is_heap() {
            return Ok(Value::UNDEFINED);
        }
        let map_v = match self.heap.get(target.heap_index()) {
            HeapObj::Object(m)
                if !m.is_ctor
                    && m.slot_len() >= 5
                    && m.key_at(0) == "__php"
                    && m.val_at(0) == Value::num(1.0)
                    && m.key_at(4) == "hasRefs"
                    && m.val_at(4) == Value::FALSE =>
            {
                if m.key_at(1) == "m" {
                    m.val_at(1)
                } else {
                    return Ok(Value::UNDEFINED);
                }
            }
            _ => return Ok(Value::UNDEFINED),
        };
        if !map_v.is_heap() {
            return Ok(Value::UNDEFINED);
        }
        let map_idx = map_v.heap_index();
        if key.is_heap() && !matches!(self.heap.get(key.heap_index()), HeapObj::Str(_) | HeapObj::BigInt(_)) {
            if self.heap.is_str_like(key.heap_index()) {
                self.heap.flatten(key.heap_index());
            } else {
                return Ok(Value::UNDEFINED);
            }
        }
        // Small maps (<= 12 entries): single-pass direct scan (pointer-bits hit or inline byte compare).
        let small_result = match self.heap.get(map_idx) {
            HeapObj::Map { keys, vals } if keys.len() <= 12 => {
                let kbits = key.bits();
                let mut found: Option<Value> = None;
                if key.is_heap() {
                    match self.heap.get(key.heap_index()) {
                        HeapObj::Str(ks) => {
                            let kb = ks.as_bytes();
                            for (i, &k) in keys.iter().enumerate() {
                                if k.bits() == kbits {
                                    found = Some(vals[i]);
                                    break;
                                }
                                if k.is_heap() {
                                    if let HeapObj::Str(es) = self.heap.get(k.heap_index()) {
                                        if key_bytes_eq(es.as_bytes(), kb) {
                                            found = Some(vals[i]);
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        HeapObj::BigInt(kn) => {
                            for (i, &k) in keys.iter().enumerate() {
                                if k.bits() == kbits {
                                    found = Some(vals[i]);
                                    break;
                                }
                                if k.is_heap() {
                                    if let HeapObj::BigInt(en) = self.heap.get(k.heap_index()) {
                                        if en == kn {
                                            found = Some(vals[i]);
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        _ => {
                            for (i, &k) in keys.iter().enumerate() {
                                if k.bits() == kbits {
                                    found = Some(vals[i]);
                                    break;
                                }
                            }
                        }
                    }
                } else {
                    for (i, &k) in keys.iter().enumerate() {
                        if k.bits() == kbits {
                            found = Some(vals[i]);
                            break;
                        }
                    }
                }
                Some(found.unwrap_or(Value::NULL))
            }
            _ => None,
        };
        if let Some(res) = small_result {
            return Ok(res);
        }
        // Larger maps: use VM's indexed `coll_find`.
        match self.coll_find(map_idx, key) {
            Some(pos) => match self.heap.get(map_idx) {
                HeapObj::Map { vals, .. } => Ok(vals.get(pos).copied().unwrap_or(Value::NULL)),
                _ => Ok(Value::UNDEFINED),
            },
            None => Ok(Value::NULL),
        }
    }

    pub(crate) fn php_strlen_native(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        let v = self.php_deref_fast(args.first().copied().unwrap_or(Value::UNDEFINED));
        let Some(idx) = self.php_flatten_str_idx(v) else {
            return Ok(Value::UNDEFINED);
        };
        let units = match self.heap.get(idx) {
            HeapObj::Str(s) => s.units() as i64,
            _ => return Ok(Value::UNDEFINED),
        };
        Ok(self.php_int_val(units))
    }

    pub(crate) fn php_count_native(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        let v = self.php_deref_fast(args.first().copied().unwrap_or(Value::UNDEFINED));
        if !v.is_heap() {
            return Ok(Value::UNDEFINED);
        }
        let map_v = match self.heap.get(v.heap_index()) {
            HeapObj::Object(m)
                if !m.is_ctor && m.slot_len() >= 2 && m.key_at(0) == "__php" && m.val_at(0) == Value::num(1.0) =>
            {
                if m.key_at(1) == "m" {
                    m.val_at(1)
                } else if let Some(s) = m.pos("m") {
                    m.val_at(s)
                } else {
                    return Ok(Value::UNDEFINED);
                }
            }
            _ => return Ok(Value::UNDEFINED),
        };
        if !map_v.is_heap() {
            return Ok(Value::UNDEFINED);
        }
        let map_idx = map_v.heap_index();
        if !matches!(self.heap.get(map_idx), HeapObj::Map { .. }) {
            return Ok(Value::UNDEFINED);
        }
        let count = self.coll_live_len(map_idx) as i64;
        Ok(self.php_int_val(count))
    }

    /// `__zipp_php_unpack(fmt, data, offset)`: full PHP 8 `unpack()` in pure safe Rust
    /// with pre-interned keys, unique-key fast path, and stack buffer for small binary packets!
    pub(crate) fn php_unpack_native(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        if self.php_fast.as_deref().and_then(|s| s.arr_template.as_ref()).is_none() {
            return Ok(Value::UNDEFINED);
        }
        let fmt_v = self.php_deref_fast(args.first().copied().unwrap_or(Value::UNDEFINED));
        let data_v = self.php_deref_fast(args.get(1).copied().unwrap_or(Value::UNDEFINED));
        let off_v = args.get(2).copied().unwrap_or(Value::UNDEFINED);

        let Some(fmt_idx) = self.php_flatten_str_idx(fmt_v) else {
            return Ok(Value::UNDEFINED);
        };
        let Some(data_idx) = self.php_flatten_str_idx(data_v) else {
            return Ok(Value::UNDEFINED);
        };
        let offset = if off_v.is_undefined() || off_v == Value::NULL {
            0i64
        } else if let Some(o) = self.php_opt_i64(off_v) {
            o
        } else {
            return Ok(Value::UNDEFINED);
        };
        if offset < 0 {
            return Ok(Value::UNDEFINED);
        }

        // 1-entry MRU hit (zero hash lookup!) or lookup/compile format plan.
        let mru_hit: Option<Arc<UnpackPlan>> = self.php_fast.as_deref().and_then(|st| {
            if st.last_unpack_fmt.bits() == fmt_v.bits() {
                st.last_unpack_plan.clone()
            } else {
                None
            }
        });
        let plan: Option<Arc<UnpackPlan>> = if let Some(p) = mru_hit {
            Some(p)
        } else {
            let cached_opt: Option<Option<Arc<UnpackPlan>>> = {
                let Vm { heap, php_fast, .. } = self;
                let HeapObj::Str(fs) = heap.get(fmt_idx) else {
                    return Ok(Value::UNDEFINED);
                };
                if fs.is_ascii() {
                    let fmt_str = std::str::from_utf8(fs.as_bytes()).unwrap_or("");
                    php_fast
                        .as_deref()
                        .and_then(|st| st.unpack_cache.get(fmt_str).cloned())
                } else {
                    let fmt_str = fs.as_str_lossy();
                    php_fast
                        .as_deref()
                        .and_then(|st| st.unpack_cache.get(fmt_str.as_ref()).cloned())
                }
            };
            let resolved = match cached_opt {
                Some(entry) => entry,
                None => {
                    let fmt_owned = match self.heap.get(fmt_idx) {
                        HeapObj::Str(fs) => fs.to_lossy_string(),
                        _ => return Ok(Value::UNDEFINED),
                    };
                    let compiled = self.compile_unpack_plan_interned(&fmt_owned).map(Arc::new);
                    let st = self.php_fast_state();
                    if st.unpack_cache.len() >= MAX_UNPACK_CACHE {
                        st.unpack_cache.clear();
                    }
                    st.unpack_cache.insert(fmt_owned, compiled.clone());
                    compiled
                }
            };
            if let Some(ref p) = resolved {
                let st = self.php_fast_state();
                st.last_unpack_fmt = fmt_v;
                st.last_unpack_plan = Some(Arc::clone(p));
            }
            resolved
        };
        let Some(plan) = plan else {
            return Ok(Value::UNDEFINED);
        };

        // Decode packet into stack `[u8; 128]` for small binary packets (zero Vec alloc!).
        let mut stack_buf = [0u8; 128];
        let heap_buf: Vec<u8>;
        let data_bytes: &[u8] = match self.heap.get(data_idx) {
            HeapObj::Str(ds) => {
                let raw = jsstr_to_php_bytes(ds);
                if raw.len() <= stack_buf.len() {
                    stack_buf[..raw.len()].copy_from_slice(&raw);
                    &stack_buf[..raw.len()]
                } else {
                    heap_buf = raw.into_owned();
                    &heap_buf
                }
            }
            _ => return Ok(Value::UNDEFINED),
        };
        let slen = data_bytes.len();
        let mut pos = offset as usize;
        if pos > slen {
            return Ok(Value::UNDEFINED);
        }

        let mut keys: Vec<Value> = Vec::with_capacity(plan.out_cap);
        let mut vals: Vec<Value> = Vec::with_capacity(plan.out_cap);
        let mut next_int_key: i64 = if plan.all_unique_single {
            plan.max_int_key_next
        } else {
            0
        };
        let fast_unique = plan.all_unique_single;

        for seg in &plan.segs {
            match seg.op {
                UnpackOp::Skip => {
                    let n = if seg.star { slen - pos } else { seg.rep };
                    if pos + n > slen {
                        return Ok(Value::FALSE);
                    }
                    pos += n;
                    continue;
                }
                UnpackOp::Back => {
                    let n = if seg.star { pos } else { seg.rep };
                    if n > pos {
                        return Ok(Value::FALSE);
                    }
                    pos -= n;
                    continue;
                }
                UnpackOp::Seek => {
                    if seg.rep > slen {
                        return Ok(Value::FALSE);
                    }
                    pos = seg.rep;
                    continue;
                }
                UnpackOp::StrNullPad | UnpackOp::StrSpacePad | UnpackOp::StrNullTerm => {
                    let avail = slen - pos;
                    let take = if seg.star { avail } else { seg.rep };
                    if !seg.star && pos + take > slen {
                        return Ok(Value::FALSE);
                    }
                    let slice = &data_bytes[pos..pos + take];
                    pos += take;
                    let trimmed: &[u8] = match seg.op {
                        UnpackOp::StrNullPad => slice,
                        UnpackOp::StrSpacePad => {
                            let mut e = slice.len();
                            while e > 0 && (slice[e - 1] == 0 || slice[e - 1] == b' ') {
                                e -= 1;
                            }
                            &slice[..e]
                        }
                        UnpackOp::StrNullTerm => {
                            let z = memchr::memchr(0, slice).unwrap_or(slice.len());
                            &slice[..z]
                        }
                        _ => unreachable!(),
                    };
                    let val = Value::heap(self.heap.alloc_js(php_bytes_to_jsstr(trimmed)));
                    let k = match &seg.single_key {
                        UnpackKey::Val(v) => *v,
                        UnpackKey::Int(n) => {
                            if !fast_unique && *n >= next_int_key {
                                next_int_key = n.saturating_add(1);
                            }
                            self.php_int_val(*n)
                        }
                        UnpackKey::Str(s) => Value::heap(self.heap.alloc_str(s.clone())),
                    };
                    if fast_unique {
                        keys.push(k);
                        vals.push(val);
                    } else if let Some(p) = keys.iter().position(|&prev| self.php_key_eq(prev, k)) {
                        vals[p] = val;
                    } else {
                        keys.push(k);
                        vals.push(val);
                    }
                    continue;
                }
                UnpackOp::HexLo | UnpackOp::HexHi => {
                    const HEX: &[u8; 16] = b"0123456789abcdef";
                    let nibbles = if seg.star { (slen - pos) * 2 } else { seg.rep };
                    let need = nibbles.div_ceil(2);
                    if !seg.star && pos + need > slen {
                        return Ok(Value::FALSE);
                    }
                    let hi_first = matches!(seg.op, UnpackOp::HexHi);
                    let mut hex = Vec::with_capacity(nibbles);
                    for j in 0..nibbles {
                        let b = data_bytes[pos + (j >> 1)];
                        let nib = if hi_first {
                            if (j & 1) == 0 { b >> 4 } else { b & 0xF }
                        } else if (j & 1) == 0 {
                            b & 0xF
                        } else {
                            b >> 4
                        };
                        hex.push(HEX[nib as usize]);
                    }
                    pos += need;
                    let val = Value::heap(self.heap.alloc_js(JsStr::from_ascii(hex)));
                    let k = match &seg.single_key {
                        UnpackKey::Val(v) => *v,
                        UnpackKey::Int(n) => {
                            if !fast_unique && *n >= next_int_key {
                                next_int_key = n.saturating_add(1);
                            }
                            self.php_int_val(*n)
                        }
                        UnpackKey::Str(s) => Value::heap(self.heap.alloc_str(s.clone())),
                    };
                    if fast_unique {
                        keys.push(k);
                        vals.push(val);
                    } else if let Some(p) = keys.iter().position(|&prev| self.php_key_eq(prev, k)) {
                        vals[p] = val;
                    } else {
                        keys.push(k);
                        vals.push(val);
                    }
                    continue;
                }
                _ => {}
            }

            let count = if seg.star {
                (slen - pos) / seg.elem_size
            } else {
                seg.rep
            };
            if !seg.star && pos + count.saturating_mul(seg.elem_size) > slen {
                return Ok(Value::FALSE);
            }
            for k_idx in 1..=count {
                let d = &data_bytes[pos..pos + seg.elem_size];
                pos += seg.elem_size;
                let val = match seg.op {
                    UnpackOp::U8 => self.php_int_val(d[0] as i64),
                    UnpackOp::I8 => self.php_int_val((d[0] as i8) as i64),
                    UnpackOp::U16Be => self.php_int_val(u16::from_be_bytes([d[0], d[1]]) as i64),
                    UnpackOp::U16Le => self.php_int_val(u16::from_le_bytes([d[0], d[1]]) as i64),
                    UnpackOp::I16Le => self.php_int_val(i16::from_le_bytes([d[0], d[1]]) as i64),
                    UnpackOp::U32Be => {
                        self.php_int_val(u32::from_be_bytes([d[0], d[1], d[2], d[3]]) as i64)
                    }
                    UnpackOp::U32Le => {
                        self.php_int_val(u32::from_le_bytes([d[0], d[1], d[2], d[3]]) as i64)
                    }
                    UnpackOp::I32Le => {
                        self.php_int_val(i32::from_le_bytes([d[0], d[1], d[2], d[3]]) as i64)
                    }
                    UnpackOp::I64Le => self.php_int_val(i64::from_le_bytes([
                        d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7],
                    ])),
                    UnpackOp::I64Be => self.php_int_val(i64::from_be_bytes([
                        d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7],
                    ])),
                    UnpackOp::F32Le => Value::num(f32::from_le_bytes([d[0], d[1], d[2], d[3]]) as f64),
                    UnpackOp::F32Be => Value::num(f32::from_be_bytes([d[0], d[1], d[2], d[3]]) as f64),
                    UnpackOp::F64Le => Value::num(f64::from_le_bytes([
                        d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7],
                    ])),
                    UnpackOp::F64Be => Value::num(f64::from_be_bytes([
                        d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7],
                    ])),
                    _ => unreachable!(),
                };
                if seg.is_single {
                    let k = match &seg.single_key {
                        UnpackKey::Val(v) => *v,
                        UnpackKey::Int(n) => {
                            if !fast_unique && *n >= next_int_key {
                                next_int_key = n.saturating_add(1);
                            }
                            self.php_int_val(*n)
                        }
                        UnpackKey::Str(s) => Value::heap(self.heap.alloc_str(s.clone())),
                    };
                    if fast_unique {
                        keys.push(k);
                        vals.push(val);
                    } else if let Some(p) = keys.iter().position(|&prev| self.php_key_eq(prev, k)) {
                        vals[p] = val;
                    } else {
                        keys.push(k);
                        vals.push(val);
                    }
                } else if !seg.name.is_empty() {
                    let kn = format!("{}{}", seg.name, k_idx);
                    let k = Value::heap(self.heap.alloc_str(kn));
                    if let Some(p) = keys.iter().position(|&prev| self.php_key_eq(prev, k)) {
                        vals[p] = val;
                    } else {
                        keys.push(k);
                        vals.push(val);
                    }
                } else {
                    let n = k_idx as i64;
                    if n >= next_int_key {
                        next_int_key = n.saturating_add(1);
                    }
                    let k = self.php_int_val(n);
                    if let Some(p) = keys.iter().position(|&prev| self.php_key_eq(prev, k)) {
                        vals[p] = val;
                    } else {
                        keys.push(k);
                        vals.push(val);
                    }
                }
            }
        }

        Ok(self
            .php_alloc_array(keys, vals, next_int_key, false)
            .unwrap_or(Value::UNDEFINED))
    }

    /// `__zipp_php_json_encode(val, flags)`: zero-clone direct Rust byte serializer.
    pub(crate) fn php_json_encode_native(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        let val = args.first().copied().unwrap_or(Value::NULL);
        let flags_v = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let flags = if flags_v.is_undefined() || flags_v == Value::NULL {
            0i64
        } else if let Some(f) = self.php_opt_i64(flags_v) {
            f
        } else {
            return Ok(Value::UNDEFINED);
        };
        // A limit that values with fewer levels than `stack` can pass is left to the runtime.
        let max_depth = args.get(2).copied().unwrap_or(Value::UNDEFINED);
        if !max_depth.is_undefined() && !self.php_opt_i64(max_depth).is_some_and(|d| d >= 32) {
            return Ok(Value::UNDEFINED);
        }
        // JSON_FORCE_OBJECT, JSON_UNESCAPED_SLASHES, JSON_UNESCAPED_UNICODE and JSON_THROW_ON_ERROR.
        const THROW: i64 = 4_194_304;
        if (flags & !(16 | 64 | 256 | THROW)) != 0 {
            return Ok(Value::UNDEFINED);
        }
        let force_obj = (flags & 16) != 0;
        let esc_slash = (flags & 64) == 0;
        let esc_uni = (flags & 256) == 0;
        let mut out: Vec<u8> = Vec::with_capacity(128);
        let mut stack = [0u32; 32];
        if !self.php_json_encode_val(val, force_obj, esc_slash, esc_uni, 0, &mut stack, &mut out) {
            return Ok(Value::UNDEFINED);
        }
        if (flags & THROW) == 0 {
            self.php_fast_state().last_json_err = 0;
        }
        let js = if esc_uni || out.is_ascii() {
            JsStr::from_ascii(out)
        } else {
            JsStr::from_wtf8(out)
        };
        Ok(Value::heap(self.heap.alloc_js(js)))
    }

    #[allow(clippy::too_many_arguments)]
    fn php_json_encode_val(
        &mut self,
        v: Value,
        force_obj: bool,
        esc_slash: bool,
        esc_uni: bool,
        depth: usize,
        stack: &mut [u32; 32],
        out: &mut Vec<u8>,
    ) -> bool {
        if depth >= stack.len() || depth > MAX_JSON_DEPTH || out.len() > MAX_JSON_TEXT {
            return false;
        }
        let v = self.php_deref_fast(v);
        if v == Value::NULL || v.is_undefined() {
            out.extend_from_slice(b"null");
            return true;
        }
        if v == Value::TRUE {
            out.extend_from_slice(b"true");
            return true;
        }
        if v == Value::FALSE {
            out.extend_from_slice(b"false");
            return true;
        }
        if let Some(n) = v.small_bigint_val() {
            let mut buf = [0u8; 24];
            out.extend_from_slice(fmt_i64_buf(n, &mut buf).as_bytes());
            return true;
        }
        if v.is_number() {
            // Beyond these magnitudes PHP writes an exponent where JavaScript does not, or in
            // another form. It also keeps the sign of -0.0.
            let f = v.as_f64();
            if f != 0.0 && !(1e-4..1e15).contains(&f.abs()) || f == 0.0 && f.is_sign_negative() {
                return false;
            }
            out.extend_from_slice(fmt_f64(f).as_bytes());
            return true;
        }
        if !v.is_heap() {
            return false;
        }
        let idx = v.heap_index();
        if self.heap.is_str_like(idx) {
            self.heap.flatten(idx);
        }
        if let HeapObj::Str(s) = self.heap.get(idx) {
            return php_json_quote_bytes(out, s.as_bytes(), s.is_ascii(), esc_slash, esc_uni);
        }
        let (map_v, is_list_hint, next_v) = match self.heap.get(idx) {
            HeapObj::BigInt(n) => {
                out.extend_from_slice(n.to_string().as_bytes());
                return true;
            }
            HeapObj::BigIntBig(b) => {
                out.extend_from_slice(b.to_string().as_bytes());
                return true;
            }
            HeapObj::Object(m) => {
                if m.is_ctor || m.slot_len() < 7 || m.key_at(0) != "__php" || m.val_at(0) != Value::num(1.0) {
                    return false;
                }
                let mv = if m.key_at(1) == "m" {
                    m.val_at(1)
                } else {
                    m.pos("m").map(|s| m.val_at(s)).unwrap_or(Value::UNDEFINED)
                };
                let nv = if m.key_at(2) == "next" {
                    m.val_at(2)
                } else {
                    m.pos("next").map(|s| m.val_at(s)).unwrap_or(Value::UNDEFINED)
                };
                let lv = if m.key_at(6) == "_list" {
                    m.val_at(6)
                } else {
                    m.pos("_list").map(|s| m.val_at(s)).unwrap_or(Value::FALSE)
                };
                (mv, lv == Value::TRUE, nv)
            }
            _ => return false,
        };
        if stack[..depth].contains(&idx) {
            return false;
        }
        if !map_v.is_heap() {
            return false;
        }
        let map_idx = map_v.heap_index();
        let (len, is_list) = match self.heap.get(map_idx) {
            HeapObj::Map { keys, vals } => {
                let len = keys.len().min(vals.len());
                if len == 0 {
                    out.extend_from_slice(if force_obj { b"{}" } else { b"[]" });
                    return true;
                }
                let mut dense = !force_obj;
                let fast_list = dense && is_list_hint && self.php_opt_i64(next_v) == Some(len as i64);
                let mut non_hole = 0usize;
                let mut expected_i: i64 = 0;
                for i in 0..len {
                    let k = keys[i];
                    if k.is_hole() {
                        dense = false;
                        continue;
                    }
                    non_hole += 1;
                    if dense && !fast_list {
                        if k.small_bigint_val() != Some(expected_i) {
                            dense = false;
                        }
                        expected_i += 1;
                    }
                }
                if non_hole == 0 {
                    out.extend_from_slice(if force_obj { b"{}" } else { b"[]" });
                    return true;
                }
                if fast_list && non_hole != len {
                    dense = false;
                }
                (len, dense)
            }
            _ => return false,
        };

        // Iterate `HeapObj::Map` by index directly (ZERO `Vec<(Value, Value)>` allocation!).
        stack[depth] = idx;
        if is_list {
            out.push(b'[');
            let mut emitted = 0usize;
            for i in 0..len {
                let (k, val) = match self.heap.get(map_idx) {
                    HeapObj::Map { keys, vals } => (keys[i], vals[i]),
                    _ => return false,
                };
                if k.is_hole() {
                    continue;
                }
                if emitted > 0 {
                    out.push(b',');
                }
                emitted += 1;
                if !self.php_json_encode_val(val, force_obj, esc_slash, esc_uni, depth + 1, stack, out) {
                    return false;
                }
            }
            out.push(b']');
        } else {
            out.push(b'{');
            let mut emitted = 0usize;
            for i in 0..len {
                let (k, val) = match self.heap.get(map_idx) {
                    HeapObj::Map { keys, vals } => (keys[i], vals[i]),
                    _ => return false,
                };
                if k.is_hole() {
                    continue;
                }
                if emitted > 0 {
                    out.push(b',');
                }
                emitted += 1;
                if let Some(n) = k.small_bigint_val() {
                    let mut buf = [0u8; 24];
                    out.push(b'"');
                    out.extend_from_slice(fmt_i64_buf(n, &mut buf).as_bytes());
                    out.push(b'"');
                } else if let Some(kidx) = self.php_flatten_str_idx(k) {
                    let HeapObj::Str(ks) = self.heap.get(kidx) else {
                        return false;
                    };
                    if !php_json_quote_bytes(out, ks.as_bytes(), ks.is_ascii(), esc_slash, esc_uni) {
                        return false;
                    }
                } else if k.is_heap() {
                    if let HeapObj::BigInt(n) = self.heap.get(k.heap_index()) {
                        out.push(b'"');
                        out.extend_from_slice(n.to_string().as_bytes());
                        out.push(b'"');
                    } else {
                        return false;
                    }
                } else {
                    return false;
                }
                out.push(b':');
                if !self.php_json_encode_val(val, force_obj, esc_slash, esc_uni, depth + 1, stack, out) {
                    return false;
                }
            }
            out.push(b'}');
        }
        true
    }

    /// `__zipp_php_json_decode(json, assoc, depth, flags)`: single-pass Rust JSON -> `PhpArray`
    /// with stack buffer for small JSON + GC-rooted short key interning.
    pub(crate) fn php_json_decode_native(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        if self.php_fast.as_deref().and_then(|s| s.arr_template.as_ref()).is_none() {
            return Ok(Value::UNDEFINED);
        }
        let json_v = self.php_deref_fast(args.first().copied().unwrap_or(Value::UNDEFINED));
        let assoc_v = self.php_deref_fast(args.get(1).copied().unwrap_or(Value::FALSE));
        if assoc_v != Value::TRUE && self.php_opt_i64(assoc_v).is_none_or(|n| n == 0) {
            return Ok(Value::UNDEFINED);
        }
        // Another depth than the default, or any flag, is left to the runtime.
        for (i, default) in [(2, 512), (3, 0)] {
            let given = self.php_deref_fast(args.get(i).copied().unwrap_or(Value::UNDEFINED));
            if !given.is_undefined() && self.php_opt_i64(given) != Some(default) {
                return Ok(Value::UNDEFINED);
            }
        }
        let Some(jidx) = self.php_flatten_str_idx(json_v) else {
            return Ok(Value::UNDEFINED);
        };
        let mut stack_buf = [0u8; 512];
        let heap_buf: Vec<u8>;
        let src: &[u8] = match self.heap.get(jidx) {
            HeapObj::Str(s) => {
                if s.as_bytes().len() > MAX_JSON_TEXT {
                    return Ok(Value::UNDEFINED);
                }
                if s.is_ascii() {
                    let b = s.as_bytes();
                    if b.len() <= stack_buf.len() {
                        stack_buf[..b.len()].copy_from_slice(b);
                        &stack_buf[..b.len()]
                    } else {
                        heap_buf = b.to_vec();
                        &heap_buf
                    }
                } else {
                    let raw = jsstr_to_php_bytes(s).into_owned();
                    if std::str::from_utf8(&raw).is_err() {
                        return Ok(Value::UNDEFINED);
                    }
                    heap_buf = raw;
                    &heap_buf
                }
            }
            _ => return Ok(Value::UNDEFINED),
        };
        let mut p = PhpJsonParser { src, i: 0 };
        let Some(val) = p.value(self, 0) else {
            return Ok(Value::UNDEFINED);
        };
        p.ws();
        if p.i != src.len() {
            return Ok(Value::UNDEFINED);
        }
        self.php_fast_state().last_json_err = 0;
        Ok(val)
    }

    /// `__zipp_php_str_replace(search, replace, subject, countRef)`: zero-heap-alloc stack fast path
    /// for short strings & `<= 8` search pairs, spilling cleanly to heap `Vec` for large inputs!
    pub(crate) fn php_str_replace_native(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        let search_v = self.php_deref_fast(args.first().copied().unwrap_or(Value::UNDEFINED));
        let replace_v = self.php_deref_fast(args.get(1).copied().unwrap_or(Value::UNDEFINED));
        let subj_v = self.php_deref_fast(args.get(2).copied().unwrap_or(Value::UNDEFINED));
        let count_ref = args.get(3).copied().unwrap_or(Value::UNDEFINED);

        let Some(subj_idx) = self.php_flatten_str_idx(subj_v) else {
            return Ok(Value::UNDEFINED);
        };

        #[derive(Clone, Copy)]
        enum StrRef {
            HeapStr(u32),
            Empty,
            SmallInt([u8; 24], usize),
        }
        let to_str_ref = |vm: &mut Self, v: Value| -> Option<StrRef> {
            let v = vm.php_deref_fast(v);
            if let Some(idx) = vm.php_flatten_str_idx(v) {
                return Some(StrRef::HeapStr(idx));
            }
            if v == Value::NULL {
                return Some(StrRef::Empty);
            }
            if let Some(n) = v.small_bigint_val() {
                let mut buf = [0u8; 24];
                let s = fmt_i64_buf(n, &mut buf);
                let len = s.len();
                let start = buf.len() - len;
                buf.copy_within(start.., 0);
                return Some(StrRef::SmallInt(buf, len));
            }
            None
        };

        let mut stack_pairs = [(StrRef::Empty, StrRef::Empty); 8];
        let mut heap_pairs: Vec<(StrRef, StrRef)> = Vec::new();
        let mut use_heap_pairs = false;
        let mut pair_len = 0usize;

        let mut push_pair = |p: (StrRef, StrRef)| {
            if !use_heap_pairs {
                if pair_len < stack_pairs.len() {
                    stack_pairs[pair_len] = p;
                    pair_len += 1;
                    return;
                }
                heap_pairs.reserve(16);
                heap_pairs.extend_from_slice(&stack_pairs[..pair_len]);
                use_heap_pairs = true;
            }
            heap_pairs.push(p);
        };

        if let Some(sr) = to_str_ref(self, search_v) {
            let Some(rr) = to_str_ref(self, replace_v) else {
                return Ok(Value::UNDEFINED);
            };
            push_pair((sr, rr));
        } else {
            let s_map_idx = match search_v.is_heap().then(|| self.heap.get(search_v.heap_index())) {
                Some(HeapObj::Object(m))
                    if !m.is_ctor && m.slot_len() >= 2 && m.key_at(0) == "__php" && m.val_at(0) == Value::num(1.0) =>
                {
                    let mv = if m.key_at(1) == "m" { m.val_at(1) } else { return Ok(Value::UNDEFINED); };
                    if mv.is_heap() { mv.heap_index() } else { return Ok(Value::UNDEFINED); }
                }
                _ => return Ok(Value::UNDEFINED),
            };
            let mut s_stack = [Value::UNDEFINED; 8];
            let mut s_heap: Vec<Value> = Vec::new();
            let mut s_len = 0usize;
            let mut s_use_heap = false;
            match self.heap.get(s_map_idx) {
                HeapObj::Map { keys, vals } => {
                    for (k, &v) in keys.iter().zip(vals.iter()) {
                        if k.is_hole() {
                            continue;
                        }
                        if !s_use_heap {
                            if s_len < s_stack.len() {
                                s_stack[s_len] = v;
                                s_len += 1;
                            } else {
                                s_heap.reserve(keys.len());
                                s_heap.extend_from_slice(&s_stack[..s_len]);
                                s_heap.push(v);
                                s_use_heap = true;
                            }
                        } else {
                            s_heap.push(v);
                        }
                    }
                }
                _ => return Ok(Value::UNDEFINED),
            }
            let s_slice: &[Value] = if s_use_heap { &s_heap } else { &s_stack[..s_len] };

            if let Some(rr) = to_str_ref(self, replace_v) {
                for &sv in s_slice {
                    let Some(sr) = to_str_ref(self, sv) else {
                        return Ok(Value::UNDEFINED);
                    };
                    push_pair((sr, rr));
                }
            } else {
                let r_map_idx = match replace_v.is_heap().then(|| self.heap.get(replace_v.heap_index())) {
                    Some(HeapObj::Object(m))
                        if !m.is_ctor && m.slot_len() >= 2 && m.key_at(0) == "__php" && m.val_at(0) == Value::num(1.0) =>
                    {
                        let mv = if m.key_at(1) == "m" { m.val_at(1) } else { return Ok(Value::UNDEFINED); };
                        if mv.is_heap() { mv.heap_index() } else { return Ok(Value::UNDEFINED); }
                    }
                    _ => return Ok(Value::UNDEFINED),
                };
                let mut r_stack = [Value::UNDEFINED; 8];
                let mut r_heap: Vec<Value> = Vec::new();
                let mut r_len = 0usize;
                let mut r_use_heap = false;
                match self.heap.get(r_map_idx) {
                    HeapObj::Map { keys, vals } => {
                        for (k, &v) in keys.iter().zip(vals.iter()) {
                            if k.is_hole() {
                                continue;
                            }
                            if !r_use_heap {
                                if r_len < r_stack.len() {
                                    r_stack[r_len] = v;
                                    r_len += 1;
                                } else {
                                    r_heap.reserve(keys.len());
                                    r_heap.extend_from_slice(&r_stack[..r_len]);
                                    r_heap.push(v);
                                    r_use_heap = true;
                                }
                            } else {
                                r_heap.push(v);
                            }
                        }
                    }
                    _ => return Ok(Value::UNDEFINED),
                }
                let r_slice: &[Value] = if r_use_heap { &r_heap } else { &r_stack[..r_len] };
                for (i, &sv) in s_slice.iter().enumerate() {
                    let Some(sr) = to_str_ref(self, sv) else {
                        return Ok(Value::UNDEFINED);
                    };
                    let rr = match r_slice.get(i) {
                        Some(&rv) => match to_str_ref(self, rv) {
                            Some(x) => x,
                            None => return Ok(Value::UNDEFINED),
                        },
                        None => StrRef::Empty,
                    };
                    push_pair((sr, rr));
                }
            }
        }
        let pairs: &[(StrRef, StrRef)] = if use_heap_pairs {
            &heap_pairs
        } else {
            &stack_pairs[..pair_len]
        };

        #[inline]
        fn slice_of<'a>(heap: &'a crate::heap::Heap, r: &'a StrRef) -> (&'a [u8], bool) {
            match r {
                StrRef::HeapStr(id) => match heap.get(*id) {
                    HeapObj::Str(s) => (s.as_bytes(), s.is_ascii()),
                    _ => (&[], true),
                },
                StrRef::Empty => (&[], true),
                StrRef::SmallInt(b, l) => (&b[..*l], true),
            }
        }

        #[inline]
        fn find_short(hay: &[u8], needle: &[u8]) -> Option<usize> {
            let nlen = needle.len();
            if nlen == 0 || nlen > hay.len() {
                return None;
            }
            if hay.len() > 256 {
                return memchr::memmem::find(hay, needle);
            }
            let first = needle[0];
            let last_start = hay.len() - nlen;
            let mut off = 0usize;
            while off <= last_start {
                let rel = memchr::memchr(first, &hay[off..=last_start])?;
                let pos = off + rel;
                if hay[pos + 1..pos + nlen] == needle[1..] {
                    return Some(pos);
                }
                off = pos + 1;
            }
            None
        }

        // Stack double-buffer fast path for short subjects (<= 256 bytes): ZERO heap allocations!
        let mut stack_a = [0u8; 256];
        let mut stack_b = [0u8; 256];
        enum OutBuf {
            Unmodified,
            StackA(usize),
            StackB(usize),
            Heap(Vec<u8>),
        }

        // A result longer than a string may be is refused where it is first
        // seen to be one, not after it is built: a subject and a replacement of
        // 100 KB each make 10 GB.
        let room = self.heap.string_room(0);
        let (out_buf, all_ascii, total_count) = {
            let heap = &self.heap;
            let HeapObj::Str(subj_s) = heap.get(subj_idx) else {
                return Ok(Value::UNDEFINED);
            };
            let subj_bytes = subj_s.as_bytes();
            let mut all_ascii = subj_s.is_ascii();
            let mut total_count: i64 = 0;

            if subj_bytes.len() <= stack_a.len() {
                let mut cur_in_a = true;
                let mut cur_len = subj_bytes.len();
                stack_a[..cur_len].copy_from_slice(subj_bytes);
                let mut modified = false;
                let mut spilled: Option<(Vec<u8>, Vec<u8>)> = None;

                for (sr, rr) in pairs {
                    let (needle, _) = slice_of(heap, sr);
                    if needle.is_empty() {
                        continue;
                    }
                    if let Some((ref mut cur, ref mut next_buf)) = spilled {
                        if needle.len() > cur.len() {
                            continue;
                        }
                        let Some(first) = find_short(cur, needle) else {
                            continue;
                        };
                        let (rep, rep_ascii) = slice_of(heap, rr);
                        all_ascii &= rep_ascii;
                        modified = true;
                        next_buf.clear();
                        let mut last = 0usize;
                        let mut pos = first;
                        loop {
                            if !crate::heap::text_fits(next_buf, pos - last + rep.len(), room) {
                                return Err(self.string_too_long());
                            }
                            next_buf.extend_from_slice(&cur[last..pos]);
                            next_buf.extend_from_slice(rep);
                            total_count += 1;
                            last = pos + needle.len();
                            match find_short(&cur[last..], needle) {
                                Some(rel) => pos = last + rel,
                                None => break,
                            }
                        }
                        next_buf.extend_from_slice(&cur[last..]);
                        std::mem::swap(cur, next_buf);
                    } else {
                        let (src_buf, dst_buf) = if cur_in_a {
                            (&stack_a[..cur_len], &mut stack_b)
                        } else {
                            (&stack_b[..cur_len], &mut stack_a)
                        };
                        if needle.len() > src_buf.len() {
                            continue;
                        }
                        let Some(first) = find_short(src_buf, needle) else {
                            continue;
                        };
                        let (rep, rep_ascii) = slice_of(heap, rr);
                        all_ascii &= rep_ascii;
                        modified = true;
                        let mut dpos = 0usize;
                        let mut last = 0usize;
                        let mut pos = first;
                        let mut overflow = false;
                        loop {
                            let seg = &src_buf[last..pos];
                            if dpos + seg.len() + rep.len() > dst_buf.len() {
                                overflow = true;
                                break;
                            }
                            dst_buf[dpos..dpos + seg.len()].copy_from_slice(seg);
                            dpos += seg.len();
                            dst_buf[dpos..dpos + rep.len()].copy_from_slice(rep);
                            dpos += rep.len();
                            total_count += 1;
                            last = pos + needle.len();
                            match find_short(&src_buf[last..], needle) {
                                Some(rel) => pos = last + rel,
                                None => break,
                            }
                        }
                        if !overflow {
                            let tail = &src_buf[last..];
                            if dpos + tail.len() <= dst_buf.len() {
                                dst_buf[dpos..dpos + tail.len()].copy_from_slice(tail);
                                dpos += tail.len();
                                cur_len = dpos;
                                cur_in_a = !cur_in_a;
                                continue;
                            }
                            overflow = true;
                        }
                        if overflow {
                            let mut next_buf = Vec::with_capacity(cur_len + rep.len().min(1024) * 4 + 64);
                            next_buf.extend_from_slice(&dst_buf[..dpos]);
                            loop {
                                if !crate::heap::text_fits(&mut next_buf, pos - last + rep.len(), room) {
                                    return Err(self.string_too_long());
                                }
                                next_buf.extend_from_slice(&src_buf[last..pos]);
                                next_buf.extend_from_slice(rep);
                                total_count += 1;
                                last = pos + needle.len();
                                match find_short(&src_buf[last..], needle) {
                                    Some(rel) => pos = last + rel,
                                    None => break,
                                }
                            }
                            next_buf.extend_from_slice(&src_buf[last..]);
                            spilled = Some((next_buf, Vec::with_capacity(cur_len + 64)));
                        }
                    }
                }
                let ob = if !modified {
                    OutBuf::Unmodified
                } else if let Some((cur, _)) = spilled {
                    OutBuf::Heap(cur)
                } else if cur_in_a {
                    OutBuf::StackA(cur_len)
                } else {
                    OutBuf::StackB(cur_len)
                };
                (ob, all_ascii, total_count)
            } else {
                let mut cur: Vec<u8> = subj_bytes.to_vec();
                let mut next_buf: Vec<u8> = Vec::with_capacity(cur.len() + 32);
                let mut modified = false;
                for (sr, rr) in pairs {
                    let (needle, _) = slice_of(heap, sr);
                    if needle.is_empty() || needle.len() > cur.len() {
                        continue;
                    }
                    let finder = memchr::memmem::Finder::new(needle);
                    let Some(first) = finder.find(&cur) else {
                        continue;
                    };
                    let (rep, rep_ascii) = slice_of(heap, rr);
                    all_ascii &= rep_ascii;
                    modified = true;
                    next_buf.clear();
                    let mut last = 0usize;
                    let mut pos = first;
                    loop {
                        if !crate::heap::text_fits(&mut next_buf, pos - last + rep.len(), room) {
                            return Err(self.string_too_long());
                        }
                        next_buf.extend_from_slice(&cur[last..pos]);
                        next_buf.extend_from_slice(rep);
                        total_count += 1;
                        last = pos + needle.len();
                        match finder.find(&cur[last..]) {
                            Some(rel) => pos = last + rel,
                            None => break,
                        }
                    }
                    next_buf.extend_from_slice(&cur[last..]);
                    std::mem::swap(&mut cur, &mut next_buf);
                }
                let ob = if !modified {
                    OutBuf::Unmodified
                } else {
                    OutBuf::Heap(cur)
                };
                (ob, all_ascii, total_count)
            }
        };

        if !count_ref.is_undefined() {
            let cv = self.php_int_val(total_count);
            self.php_set_ref(count_ref, cv);
        }
        match out_buf {
            OutBuf::Unmodified => Ok(subj_v),
            OutBuf::StackA(len) => {
                let js = if all_ascii {
                    JsStr::from_ascii_slice(&stack_a[..len])
                } else {
                    JsStr::from_wtf8(stack_a[..len].to_vec())
                };
                Ok(Value::heap(self.heap.alloc_js(js)))
            }
            OutBuf::StackB(len) => {
                let js = if all_ascii {
                    JsStr::from_ascii_slice(&stack_b[..len])
                } else {
                    JsStr::from_wtf8(stack_b[..len].to_vec())
                };
                Ok(Value::heap(self.heap.alloc_js(js)))
            }
            OutBuf::Heap(result_bytes) => {
                let js = if all_ascii {
                    JsStr::from_ascii(result_bytes)
                } else {
                    JsStr::from_wtf8(result_bytes)
                };
                Ok(Value::heap(self.heap.alloc_js(js)))
            }
        }
    }

    /// `__zipp_php_preg_match(pat, subj, matchesRef, flags, offset)`:
    /// Zero-clone cache lookup (disjoint struct borrow) + anchored literal prefix rejection + `regress`.
    pub(crate) fn php_preg_match_native(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        if self.php_fast.as_deref().and_then(|s| s.arr_template.as_ref()).is_none()
            || !self.php_empty_cow_arr.is_heap()
        {
            return Ok(Value::UNDEFINED);
        }
        let pat_v = self.php_deref_fast(args.first().copied().unwrap_or(Value::UNDEFINED));
        let subj_v = self.php_deref_fast(args.get(1).copied().unwrap_or(Value::UNDEFINED));
        let matches_ref = args.get(2).copied().unwrap_or(Value::UNDEFINED);
        let flags_v = args.get(3).copied().unwrap_or(Value::UNDEFINED);
        let offset_v = args.get(4).copied().unwrap_or(Value::UNDEFINED);

        if !flags_v.is_undefined() && flags_v != Value::NULL && self.php_opt_i64(flags_v) != Some(0) {
            return Ok(Value::UNDEFINED);
        }
        // From an offset, the pattern still sees what is before it.
        if !offset_v.is_undefined() && self.php_opt_i64(offset_v) != Some(0) {
            return Ok(Value::UNDEFINED);
        }

        let Some(pat_idx) = self.php_flatten_str_idx(pat_v) else {
            return Ok(Value::UNDEFINED);
        };
        let Some(subj_idx) = self.php_flatten_str_idx(subj_v) else {
            return Ok(Value::UNDEFINED);
        };

        // Ensure pattern is in cache (only clones on cache miss, never on hit!).
        let need_compile = {
            let Vm { heap, php_fast, .. } = self;
            let (HeapObj::Str(ps), HeapObj::Str(ss)) = (heap.get(pat_idx), heap.get(subj_idx)) else {
                return Ok(Value::UNDEFINED);
            };
            if !ps.is_ascii() || !ss.is_ascii() {
                return Ok(Value::UNDEFINED);
            }
            let pat_str = std::str::from_utf8(ps.as_bytes()).unwrap_or("");
            php_fast.as_deref().is_none_or(|st| !st.pcre_cache.contains_key(pat_str))
        };
        if need_compile {
            let pat_owned = match self.heap.get(pat_idx) {
                HeapObj::Str(ps) => std::str::from_utf8(ps.as_bytes()).unwrap_or("").to_owned(),
                _ => return Ok(Value::UNDEFINED),
            };
            let compiled = compile_pcre_native(&pat_owned);
            let st = self.php_fast_state();
            if st.pcre_cache.len() >= MAX_PCRE_CACHE {
                st.pcre_cache.clear();
            }
            st.pcre_cache.insert(pat_owned, compiled);
        }

        // Disjoint borrow of `heap` and `php_fast` — ZERO `Arc::clone`, ZERO `Vec::clone`!
        #[cfg(feature = "safe-sandbox")]
        let limits = self.instrument_regex_limits();
        #[cfg(feature = "safe-sandbox")]
        let mut usage_out: Option<regress::MatchUsage> = None;

        enum MatchOut {
            Miss,
            Fallback,
            Hit {
                full: std::ops::Range<usize>,
                caps: Vec<Option<std::ops::Range<usize>>>,
                names: Vec<(usize, String)>,
            },
        }

        let outcome = {
            let Vm { heap, php_fast, .. } = self;
            let (HeapObj::Str(ps), HeapObj::Str(ss)) = (heap.get(pat_idx), heap.get(subj_idx)) else {
                return Ok(Value::UNDEFINED);
            };
            let pat_str = std::str::from_utf8(ps.as_bytes()).unwrap_or("");
            let Some(st) = php_fast.as_deref() else {
                return Ok(Value::UNDEFINED);
            };
            match st.pcre_cache.get(pat_str) {
                Some(CachedPcre::Ready {
                    regex,
                    anchored_start,
                    anchored_prefix,
                    names,
                    ends,
                    lines,
                }) => {
                    let sub_bytes = ss.as_bytes();
                    if anchored_prefix
                        .as_deref()
                        .is_some_and(|pfx| !sub_bytes.starts_with(pfx))
                    {
                        MatchOut::Miss
                    } else if *ends && sub_bytes.last() == Some(&b'\n')
                        || *lines && memchr::memchr(b'\r', sub_bytes).is_some()
                    {
                        MatchOut::Fallback
                    } else {
                        let sub_str = std::str::from_utf8(sub_bytes).unwrap_or("");
                        #[cfg(feature = "safe-sandbox")]
                        let found = {
                            let (m_opt, u) = if *anchored_start {
                                regex.match_at_ascii_with_limits(sub_str, 0, limits)
                            } else {
                                let mut it = regex.find_from_ascii_with_limits(sub_str, 0, limits);
                                let m = it.next();
                                let u = it.match_usage();
                                (m, u)
                            };
                            let exhausted = u.exhaustion.is_some();
                            usage_out = Some(u);
                            if exhausted { None } else { Some(m_opt) }
                        };
                        #[cfg(not(feature = "safe-sandbox"))]
                        let found = Some(if *anchored_start {
                            regex.match_at_ascii(sub_str, 0)
                        } else {
                            regex.find_from_ascii(sub_str, 0).next()
                        });
                        match found {
                            None => MatchOut::Fallback,
                            Some(None) => MatchOut::Miss,
                            Some(Some(m)) => {
                                MatchOut::Hit {
                                    full: m.range(),
                                    caps: m.captures,
                                    names: names.clone(),
                                }
                            }
                        }
                    }
                }
                _ => MatchOut::Fallback,
            }
        };

        #[cfg(feature = "safe-sandbox")]
        if let Some(u) = usage_out {
            self.instrument_regex_usage(u).map_err(|m| Thrown(m.into()))?;
        }

        match outcome {
            MatchOut::Fallback => Ok(Value::UNDEFINED),
            MatchOut::Miss => {
                if !matches_ref.is_undefined() {
                    let empty = self.php_empty_cow_arr;
                    self.php_set_ref(matches_ref, empty);
                }
                Ok(Value::small_bigint(0).unwrap())
            }
            MatchOut::Hit { full, caps, names } => {
                if !matches_ref.is_undefined() {
                    let mut cap_limit = caps.len();
                    while cap_limit > 0 && caps[cap_limit - 1].is_none() {
                        cap_limit -= 1;
                    }
                    let mut keys = Vec::with_capacity(1 + cap_limit + names.len());
                    let mut vals = Vec::with_capacity(1 + cap_limit + names.len());
                    // Build match strings directly via `JsStr::from_ascii_slice` (no `sub_bytes.to_vec()`!).
                    let full_js = match self.heap.get(subj_idx) {
                        HeapObj::Str(ss) => JsStr::from_ascii_slice(&ss.as_bytes()[full]),
                        _ => return Ok(Value::UNDEFINED),
                    };
                    keys.push(self.php_int_val(0));
                    vals.push(Value::heap(self.heap.alloc_js(full_js)));
                    for (ci, r_opt) in caps.into_iter().take(cap_limit).enumerate() {
                        let cap_js = match r_opt {
                            Some(r) => match self.heap.get(subj_idx) {
                                HeapObj::Str(ss) => JsStr::from_ascii_slice(&ss.as_bytes()[r]),
                                _ => return Ok(Value::UNDEFINED),
                            },
                            None => JsStr::from_ascii_slice(&[]),
                        };
                        let val = Value::heap(self.heap.alloc_js(cap_js));
                        // A named group is there under its name and then its number.
                        if let Some((_, name)) = names.iter().find(|(g, _)| *g == ci + 1) {
                            keys.push(self.php_intern_ascii(name.as_bytes()));
                            vals.push(val);
                        }
                        keys.push(self.php_int_val((ci + 1) as i64));
                        vals.push(val);
                    }
                    let next_k = (1 + cap_limit) as i64;
                    let is_list = names.is_empty();
                    if let Some(arr) = self.php_alloc_array(keys, vals, next_k, is_list) {
                        self.php_set_ref(matches_ref, arr);
                    }
                }
                Ok(Value::small_bigint(1).unwrap())
            }
        }
    }

    /// `__zipp_php_openssl_enc(data, cipher, key, options, iv, tagRef, aad, tagLen)`:
    /// Zero-copy `&[u8]` borrow for ASCII inputs + zero-rescan `JsStr::from_utf8_known` output!
    pub(crate) fn php_openssl_enc_native(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        let data_v = self.php_deref_fast(args.first().copied().unwrap_or(Value::UNDEFINED));
        let cipher_v = self.php_deref_fast(args.get(1).copied().unwrap_or(Value::UNDEFINED));
        let key_v = self.php_deref_fast(args.get(2).copied().unwrap_or(Value::UNDEFINED));
        let opts_v = args.get(3).copied().unwrap_or(Value::UNDEFINED);
        let iv_v = self.php_deref_fast(args.get(4).copied().unwrap_or(Value::UNDEFINED));
        let tag_ref = args.get(5).copied().unwrap_or(Value::UNDEFINED);
        let aad_v = self.php_deref_fast(args.get(6).copied().unwrap_or(Value::UNDEFINED));
        let tag_len_v = args.get(7).copied().unwrap_or(Value::UNDEFINED);

        let Some(cipher_idx) = self.php_flatten_str_idx(cipher_v) else {
            return Ok(Value::UNDEFINED);
        };
        let data_idx = if data_v.is_undefined() || data_v == Value::NULL {
            None
        } else {
            Some(match self.php_flatten_str_idx(data_v) {
                Some(i) => i,
                None => return Ok(Value::UNDEFINED),
            })
        };
        let key_idx = if key_v.is_undefined() || key_v == Value::NULL {
            None
        } else {
            Some(match self.php_flatten_str_idx(key_v) {
                Some(i) => i,
                None => return Ok(Value::UNDEFINED),
            })
        };
        let iv_idx = if iv_v.is_undefined() || iv_v == Value::NULL {
            None
        } else {
            Some(match self.php_flatten_str_idx(iv_v) {
                Some(i) => i,
                None => return Ok(Value::UNDEFINED),
            })
        };
        let aad_idx = if aad_v.is_undefined() || aad_v == Value::NULL {
            None
        } else {
            Some(match self.php_flatten_str_idx(aad_v) {
                Some(i) => i,
                None => return Ok(Value::UNDEFINED),
            })
        };
        let opts = if opts_v.is_undefined() || opts_v == Value::NULL {
            0u32
        } else if let Some(o) = self.php_opt_i64(opts_v) {
            o as u32
        } else {
            return Ok(Value::UNDEFINED);
        };
        let tag_len = if tag_len_v.is_undefined() || tag_len_v == Value::NULL {
            16usize
        } else if let Some(tl) = self.php_opt_i64(tag_len_v) {
            if tl < 0 {
                return Ok(Value::FALSE);
            }
            tl as usize
        } else {
            return Ok(Value::UNDEFINED);
        };

        self.php_fast_state();
        let enc_res = {
            let Vm { heap, php_fast, .. } = self;
            let st = php_fast.as_deref_mut().expect("php_fast initialized");
            let algo_str = match heap.get(cipher_idx) {
                HeapObj::Str(s) if s.is_ascii() => std::str::from_utf8(s.as_bytes()).unwrap_or(""),
                _ => return Ok(Value::UNDEFINED),
            };
            // Avoid `to_ascii_lowercase()` heap allocation when already lowercase (99% of calls!).
            let algo_buf: String;
            let algo: &str = if algo_str.bytes().any(|b| b.is_ascii_uppercase()) {
                algo_buf = algo_str.to_ascii_lowercase();
                &algo_buf
            } else {
                algo_str
            };
            let borrow = |opt_idx: Option<u32>| -> Cow<'_, [u8]> {
                match opt_idx {
                    None => Cow::Borrowed(&[]),
                    Some(i) => match heap.get(i) {
                        HeapObj::Str(s) => jsstr_to_php_bytes(s),
                        _ => Cow::Borrowed(&[]),
                    },
                }
            };
            let data: &[u8] = match data_idx {
                None => &[],
                Some(i) => match heap.get(i) {
                    HeapObj::Str(s) if s.is_ascii() => s.as_bytes(),
                    HeapObj::Str(s) => {
                        st.crypto_in_buf.clear();
                        php_aes::utf8_to_latin1_into(s.as_bytes(), s.units(), &mut st.crypto_in_buf);
                        &st.crypto_in_buf
                    }
                    _ => &[],
                },
            };
            let key = borrow(key_idx);
            let iv = borrow(iv_idx);
            let aad = borrow(aad_idx);
            let tag_opt = php_aes::aes_encrypt_into(
                algo,
                data,
                &key,
                &iv,
                opts,
                &aad,
                tag_len,
                &mut st.crypto_out_buf,
            );
            let out_js = tag_opt.map(|maybe_tag| {
                let js = if (opts & 1) != 0 {
                    php_bytes_to_jsstr(&st.crypto_out_buf)
                } else {
                    JsStr::from_ascii(b64_encode(&st.crypto_out_buf))
                };
                (js, maybe_tag)
            });
            if st.crypto_in_buf.capacity() > 65536 {
                st.crypto_in_buf = Vec::new();
            }
            if st.crypto_out_buf.capacity() > 65536 {
                st.crypto_out_buf = Vec::new();
            }
            out_js
        };

        match enc_res {
            Some((ct_js, maybe_tag)) => {
                if let Some((tag, tlen)) = maybe_tag {
                    if !tag_ref.is_undefined() {
                        let tv = Value::heap(self.heap.alloc_js(php_bytes_to_jsstr(&tag[..tlen])));
                        self.php_set_ref(tag_ref, tv);
                    }
                }
                Ok(Value::heap(self.heap.alloc_js(ct_js)))
            }
            None => Ok(Value::FALSE),
        }
    }

    /// `__zipp_php_openssl_dec(data, cipher, key, options, iv, tag, aad)`
    pub(crate) fn php_openssl_dec_native(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        let data_v = self.php_deref_fast(args.first().copied().unwrap_or(Value::UNDEFINED));
        let cipher_v = self.php_deref_fast(args.get(1).copied().unwrap_or(Value::UNDEFINED));
        let key_v = self.php_deref_fast(args.get(2).copied().unwrap_or(Value::UNDEFINED));
        let opts_v = args.get(3).copied().unwrap_or(Value::UNDEFINED);
        let iv_v = self.php_deref_fast(args.get(4).copied().unwrap_or(Value::UNDEFINED));
        let tag_v = self.php_deref_fast(args.get(5).copied().unwrap_or(Value::UNDEFINED));
        let aad_v = self.php_deref_fast(args.get(6).copied().unwrap_or(Value::UNDEFINED));

        let Some(cipher_idx) = self.php_flatten_str_idx(cipher_v) else {
            return Ok(Value::UNDEFINED);
        };
        let data_idx = if data_v.is_undefined() || data_v == Value::NULL {
            None
        } else {
            Some(match self.php_flatten_str_idx(data_v) {
                Some(i) => i,
                None => return Ok(Value::UNDEFINED),
            })
        };
        let key_idx = if key_v.is_undefined() || key_v == Value::NULL {
            None
        } else {
            Some(match self.php_flatten_str_idx(key_v) {
                Some(i) => i,
                None => return Ok(Value::UNDEFINED),
            })
        };
        let iv_idx = if iv_v.is_undefined() || iv_v == Value::NULL {
            None
        } else {
            Some(match self.php_flatten_str_idx(iv_v) {
                Some(i) => i,
                None => return Ok(Value::UNDEFINED),
            })
        };
        let tag_idx = if tag_v.is_undefined() || tag_v == Value::NULL {
            None
        } else {
            Some(match self.php_flatten_str_idx(tag_v) {
                Some(i) => i,
                None => return Ok(Value::UNDEFINED),
            })
        };
        let aad_idx = if aad_v.is_undefined() || aad_v == Value::NULL {
            None
        } else {
            Some(match self.php_flatten_str_idx(aad_v) {
                Some(i) => i,
                None => return Ok(Value::UNDEFINED),
            })
        };
        let opts = if opts_v.is_undefined() || opts_v == Value::NULL {
            0u32
        } else if let Some(o) = self.php_opt_i64(opts_v) {
            o as u32
        } else {
            return Ok(Value::UNDEFINED);
        };

        self.php_fast_state();
        let dec_res = {
            let Vm { heap, php_fast, .. } = self;
            let st = php_fast.as_deref_mut().expect("php_fast initialized");
            let algo_str = match heap.get(cipher_idx) {
                HeapObj::Str(s) if s.is_ascii() => std::str::from_utf8(s.as_bytes()).unwrap_or(""),
                _ => return Ok(Value::UNDEFINED),
            };
            let algo_buf: String;
            let algo: &str = if algo_str.bytes().any(|b| b.is_ascii_uppercase()) {
                algo_buf = algo_str.to_ascii_lowercase();
                &algo_buf
            } else {
                algo_str
            };
            let borrow = |opt_idx: Option<u32>| -> Cow<'_, [u8]> {
                match opt_idx {
                    None => Cow::Borrowed(&[]),
                    Some(i) => match heap.get(i) {
                        HeapObj::Str(s) => jsstr_to_php_bytes(s),
                        _ => Cow::Borrowed(&[]),
                    },
                }
            };
            let raw_in: &[u8] = match data_idx {
                None => &[],
                Some(i) => match heap.get(i) {
                    HeapObj::Str(s) if s.is_ascii() => s.as_bytes(),
                    HeapObj::Str(s) => {
                        st.crypto_in_buf.clear();
                        php_aes::utf8_to_latin1_into(s.as_bytes(), s.units(), &mut st.crypto_in_buf);
                        &st.crypto_in_buf
                    }
                    _ => &[],
                },
            };
            let ct_owned: Vec<u8>;
            let ct: &[u8] = if (opts & 1) != 0 {
                raw_in
            } else {
                match b64_decode_strict(raw_in) {
                    Some(d) => {
                        ct_owned = d;
                        &ct_owned
                    }
                    None => return Ok(Value::FALSE),
                }
            };
            let key = borrow(key_idx);
            let iv = borrow(iv_idx);
            let tag = borrow(tag_idx);
            let aad = borrow(aad_idx);
            let res = php_aes::aes_decrypt_with_ascii(algo, ct, &key, &iv, opts, &aad, &tag);
            if st.crypto_in_buf.capacity() > 65536 {
                st.crypto_in_buf = Vec::new();
            }
            res
        };

        match dec_res {
            Some((pt, true)) => Ok(Value::heap(self.heap.alloc_js(JsStr::from_ascii(pt)))),
            Some((pt, false)) => Ok(Value::heap(self.heap.alloc_js(php_bytes_to_jsstr(&pt)))),
            None => Ok(Value::FALSE),
        }
    }
}

/// Stack-allocated fast decimal `i64` formatter (zero heap allocation).
#[inline]
fn fmt_i64_buf(n: i64, buf: &mut [u8; 24]) -> &str {
    let mut i = buf.len();
    let neg = n < 0;
    let mut u = n.unsigned_abs();
    if u == 0 {
        i -= 1;
        buf[i] = b'0';
    } else {
        while u > 0 {
            i -= 1;
            buf[i] = b'0' + (u % 10) as u8;
            u /= 10;
        }
    }
    if neg {
        i -= 1;
        buf[i] = b'-';
    }
    std::str::from_utf8(&buf[i..]).unwrap_or("0")
}
