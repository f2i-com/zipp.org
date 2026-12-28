#![allow(unused_imports)]
use super::*;

use crate::bytecode::{Instr, Program, UpvalSource};
use crate::heap::{
    same_bytes,
    AsyncGenState, AsyncStateData, ClassData, GenState, Handler, Heap, HeapObj, ObjMap,
    PromiseState, PropAttr, ReactionPair, Reactions,
};
use crate::value::Value;

/// Parts from which a string `split` allocates its result old (W9 static
/// pretenure): a split this large is a document cut into the pieces a
/// program keeps; a smaller one is usually a temporary (a row's fields).
const SPLIT_PRETENURE_MIN_PARTS: usize = 128;

#[cold]
#[inline(never)]
fn err_invalid_code_point(n: f64) -> Thrown {
    Thrown::join2("RangeError: Invalid code point ", &n.to_string())
}

/// `ZIPP_NO_MATCHALL_PRISTINE=1` disables the pristine dispatch shortcut for
/// `String.prototype.matchAll` (the B77 retry), restoring the fully observable
/// preamble on every call — the rollback switch and one side of a one-binary
/// A/B (`tools/bench.py --ab-env`). Same idiom as `ZIPP_NO_PROMISE_SLOT_CACHE`.
#[inline]
fn matchall_pristine_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::{AtomicU8, Ordering};
    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    match ON.load(Ordering::Relaxed) {
        0 => false,
        1 => true,
        _ => {
            let v = crate::env_var_os("ZIPP_NO_MATCHALL_PRISTINE").is_none() as u8;
            ON.store(v, Ordering::Relaxed);
            v == 1
        }
    }
}

impl<'p> Vm<'p> {
    /// Allocate the ASCII upper/lower-cased copy of flat ASCII string `idx`
    /// (known length `len`, known to contain at least one letter that changes
    /// case) and populate `ascii_case_cache` for short strings (`<= 32B`).
    pub(crate) fn ascii_case_map_alloc(
        &mut self,
        idx: u32,
        len: usize,
        upper: bool,
    ) -> Result<Value, Thrown> {
        self.preflight_guest_string_size(len)?;
        let res_idx = if len <= crate::heap::STR_INLINE_CAP {
            let mut stack = [0u8; 24];
            if let HeapObj::Str(js) = self.heap.get(idx) {
                stack[..len].copy_from_slice(js.as_bytes());
            }
            if upper {
                stack[..len].make_ascii_uppercase();
            } else {
                stack[..len].make_ascii_lowercase();
            }
            let js = crate::heap::JsStr::from_ascii_slice(&stack[..len]);
            #[cfg(jit_native)]
            let idx_out = if len <= 8 {
                self.heap.alloc_str_settled_packed_ascii(js)
            } else {
                self.heap.alloc_str_settled(js)
            };
            #[cfg(not(jit_native))]
            let idx_out = self.heap.alloc_str_settled(js);
            idx_out
        } else {
            let mut buf = self.heap.take_byte_buf(len);
            if let HeapObj::Str(js) = self.heap.get(idx) {
                buf.extend_from_slice(js.as_bytes());
            }
            if upper {
                buf.make_ascii_uppercase();
            } else {
                buf.make_ascii_lowercase();
            }
            self.heap.alloc_str_settled(crate::heap::JsStr::from_ascii(buf))
        };
        if len <= 32 {
            let cache_tag: u8 = if upper { 2 } else { 1 };
            let cache_slot = ((idx as usize) ^ if upper { 131 } else { 0 }) & 255;
            let src_ver = self.heap.version_of(idx);
            self.heap.freeze_shared_str(idx);
            self.heap.freeze_shared_str(res_idx);
            let res_ver = self.heap.version_of(res_idx);
            self.ascii_case_cache[cache_slot] = (idx, src_ver, res_idx, res_ver, cache_tag);
        }
        Ok(Value::heap(res_idx))
    }

    /// Fast ASCII `toUpperCase` / `toLowerCase` for flat ASCII `HeapObj::Str(idx)`.
    /// Returns `Ok(None)` for non-ASCII strings or ropes so the caller runs the
    /// general Unicode path.
    pub(crate) fn ascii_case_map_str(
        &mut self,
        idx: u32,
        upper: bool,
    ) -> Result<Option<Value>, Thrown> {
        self.charge_text_scan(idx);
        let len = match self.heap.get(idx) {
            HeapObj::Str(js) if js.is_ascii() => {
                let b = js.as_bytes();
                let changes = if upper {
                    b.iter().any(u8::is_ascii_lowercase)
                } else {
                    b.iter().any(u8::is_ascii_uppercase)
                };
                if !changes {
                    return Ok(Some(Value::heap(idx)));
                }
                if b.len() == 1 {
                    let ch = if upper {
                        b[0].to_ascii_uppercase()
                    } else {
                        b[0].to_ascii_lowercase()
                    };
                    return Ok(Some(Value::heap(ch as u32)));
                }
                b.len()
            }
            _ => return Ok(None),
        };
        if len <= 32 {
            let cache_tag: u8 = if upper { 2 } else { 1 };
            let cache_slot = ((idx as usize) ^ if upper { 131 } else { 0 }) & 255;
            let src_ver = self.heap.version_of(idx);
            let e = self.ascii_case_cache[cache_slot];
            if e.4 == cache_tag
                && e.0 == idx
                && e.1 == src_ver
                && (e.2 as usize) < self.heap.len()
                && self.heap.version_of(e.2) == e.3
                && matches!(self.heap.get(e.2), HeapObj::Str(_))
            {
                return Ok(Some(Value::heap(e.2)));
            }
        }
        self.ascii_case_map_alloc(idx, len, upper).map(Some)
    }

    /// Narrow interpreter leaf for the overwhelmingly common
    /// `flat_primitive_string.charCodeAt(int)` shape. A miss is read-only and
    /// returns to the full named-method route, which performs property lookup,
    /// argument coercion, rope flattening and cross-realm selection.
    ///
    /// The live intrinsic proof is deliberately shared with the generic string
    /// builtin dispatcher: it rejects a replaced/deleted/accessorized prototype
    /// slot and any active child realm. Boxed strings, proxies, ropes and
    /// non-Int arguments are excluded before any observable work.
    pub(crate) fn interp_char_code_at_fast(&mut self, recv: Value, arg: Value) -> Option<Value> {
        if !recv.is_heap()
            || !arg.is_int()
            || !matches!(self.heap.get(recv.heap_index()), HeapObj::Str(_))
            || !self.char_code_at_is_intrinsic()
        {
            return None;
        }

        // Keep the optional diagnostics identical to dispatch_builtin_method:
        // stats are counted outside the StringOps phase, then the actual string
        // operation is attributed to that phase when the sampler is enabled.
        super::builtins::builtin_stats_count(self, recv, "charCodeAt");
        let _prof = crate::vm::prof::enter(crate::vm::prof::Phase::StringOps);
        let i = arg.as_int();
        let unit = if i < 0 {
            None
        } else if let HeapObj::Str(s) = self.heap.get(recv.heap_index()) {
            if s.is_ascii() {
                s.as_bytes().get(i as usize).map(|&b| b as u16)
            } else {
                self.heap_unit_at(recv.heap_index(), i as usize)
            }
        } else {
            None
        };
        Some(match unit {
            Some(unit) => Value::int(unit as i32),
            None => Value::num(f64::NAN),
        })
    }

    /// [`Vm::interp_char_code_at_fast`] for a call whose callee is KNOWN to be
    /// `String.prototype.charCodeAt` (a captured native of that id): no proof
    /// of what the prototype holds. Out of line, as the rest of the captured
    /// own-method path: inlined into the interpreter's call arms it moved the
    /// profile-guided layout of their hot code (parse-large-js 10% slower).
    #[inline(never)]
    pub(crate) fn captured_char_code_at(&mut self, recv: Value, arg: Value) -> Option<Value> {
        if !recv.is_heap() || !arg.is_int() || !matches!(self.heap.get(recv.heap_index()), HeapObj::Str(_)) {
            return None;
        }
        super::builtins::builtin_stats_count(self, recv, "charCodeAt");
        let _prof = crate::vm::prof::enter(crate::vm::prof::Phase::StringOps);
        let i = arg.as_int();
        let unit = if i < 0 {
            None
        } else if let HeapObj::Str(s) = self.heap.get(recv.heap_index()) {
            if s.is_ascii() {
                s.as_bytes().get(i as usize).map(|&b| b as u16)
            } else {
                self.heap_unit_at(recv.heap_index(), i as usize)
            }
        } else {
            None
        };
        Some(match unit {
            Some(unit) => Value::int(unit as i32),
            None => Value::num(f64::NAN),
        })
    }

    /// IsRegExp(v) (ES 7.2.8): a `@@match` property overrides — when present it is
    /// ToBoolean'd; otherwise true iff `v` is a RegExp exotic. Non-objects are not
    /// regexps. Used by `String.prototype.{includes,startsWith,endsWith}`, which
    /// reject a regexp searchString.
    pub(crate) fn is_regexp(&mut self, v: Value) -> Result<bool, Thrown> {
        if !self.is_object_value(v) {
            return Ok(false);
        }
        let m = self.get_prop(v, "@@match")?;
        if m != Value::UNDEFINED {
            return Ok(self.truthy(m));
        }
        Ok(matches!(
            self.heap.get(v.heap_index()),
            HeapObj::RegExp(_)
        ))
    }

    /// `String.raw`'s join: ToString(raw[i]) interleaved with ToString of the
    /// substitutions, `args[1..]`. The caller roots `raw`, which a `raw`
    /// getter may have made for this call.
    pub(crate) fn string_raw_join(&mut self, raw: Value, args: &[Value]) -> Result<Value, Thrown> {
        let len_v = self.get_prop(raw, "length")?;
        let n = self.to_number_strict(len_v)?;
        let raw_len = if n.is_finite() && n > 0.0 {
            n as usize
        } else {
            0
        };
        self.preflight_native_iteration_work(raw_len as u64)?;
        let subs = args.get(1..).unwrap_or(&[]);
        // Every segment and substitution is appended EXACTLY: the lossy
        // `String` form turned a lone surrogate in a raw segment or a
        // substitution into U+FFFD, so `String.raw` could not round-trip
        // text the template literal itself holds. The parts join as `+`
        // joins them: a high half ending one part pairs with a low half
        // starting the next.
        let mut out: Vec<u8> = Vec::new();
        for i in 0..raw_len {
            let seg = self.get_index(raw, Value::num(i as f64))?;
            self.append_guest_tostring(&mut out, seg)?;
            if i + 1 == raw_len {
                break;
            }
            if let Some(sub) = subs.get(i) {
                self.append_guest_tostring(&mut out, *sub)?;
            }
        }
        Ok(self.alloc_wtf8(out))
    }

    /// The value-form (`.call`/`.apply`) entry for the String.prototype methods that
    /// consult an argument's well-known Symbol method: replace/replaceAll/split/
    /// match/search/matchAll. Per spec these do RequireObjectCoercible(this) and
    /// observe the argument (IsRegExp/flags for replaceAll/matchAll, then
    /// GetMethod(arg, @@…)) with the RAW receiver BEFORE ToString(this) — so a
    /// poison `this` is not coerced early and an @@-method receives the raw
    /// receiver. When no @@-method applies, the receiver is ToString'd and the call
    /// falls to the default algorithm in `string_method`.
    pub(crate) fn string_symbol_method(
        &mut self,
        recv: Value,
        name: &str,
        args: &[Value],
    ) -> Result<Value, Thrown> {
        if recv == Value::UNDEFINED || recv == Value::NULL {
            return Err(Thrown::join3("TypeError: String.prototype.", &*name, " called on null or undefined"));
        }
        let arg0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        // ── pristine dispatch shortcut (the B77 retry) ──
        // When every read the preamble below would perform is proven to yield
        // the intrinsic, the whole sequence reduces to invoking
        // %RegExp.prototype[Symbol.matchAll]% directly. `None` falls through
        // to the fully observable protocol.
        if name == "matchAll" && matchall_pristine_enabled() {
            if let Some(r) = self.matchall_pristine_dispatch(recv, arg0) {
                return r;
            }
        }
        if matches!(name, "match" | "replace" | "split" | "search") {
            if let Some(r) = self.regexp_symbol_pristine_dispatch(recv, name, arg0, args) {
                return r;
            }
        }
        let sym = match name {
            "replace" | "replaceAll" => "@@replace",
            "split" => "@@split",
            "match" => "@@match",
            "search" => "@@search",
            "matchAll" => "@@matchAll",
            _ => unreachable!("string_symbol_method called with {name}"),
        };
        // replaceAll/matchAll require a RegExp argument to be global — observed
        // (IsRegExp → Get flags → RequireObjectCoercible → ToString contains 'g')
        // BEFORE any ToString of the receiver.
        if (name == "replaceAll" || name == "matchAll")
            && arg0 != Value::UNDEFINED
            && arg0 != Value::NULL
            && self.is_regexp(arg0)?
        {
            let flags = self.get_prop(arg0, "flags")?;
            if flags == Value::UNDEFINED || flags == Value::NULL {
                return Err(Thrown::join3("TypeError: String.prototype.", &*name, " called with a RegExp whose flags is not coercible"));
            }
            let fs = self.to_js_string(flags)?;
            if !fs.contains('g') {
                return Err(Thrown::join3("TypeError: String.prototype.", &*name, " must be called with a global RegExp"));
            }
        }
        // GetMethod(arg0, @@sym) with the RAW receiver (a present-but-not-callable
        // method is a TypeError; null/undefined falls through to the default path).
        if self.is_object_value(arg0) {
            let m = self.get_prop(arg0, sym)?;
            if m != Value::UNDEFINED && m != Value::NULL {
                if !self.is_callable(m) {
                    return Err(Thrown::join3("TypeError: ", &*sym, " is not a function"));
                }
                return match name {
                    "replace" | "replaceAll" | "split" => {
                        let extra = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                        self.call_value(m, arg0, &[recv, extra])
                    }
                    _ => self.call_value(m, arg0, &[recv]),
                };
            }
        }
        // No @@-method: ToString(receiver), then the default algorithm. A receiver
        // that already IS a string passes through EXACTLY (its lone surrogates
        // survive — `to_js_string` would be lossy).
        let s_idx = if recv.is_heap() && self.heap.is_str_like(recv.heap_index()) {
            recv.heap_index()
        } else {
            let s = self.to_js_string(recv)?;
            self.alloc_str(s).heap_index()
        };
        if !self.is_object_value(arg0) {
            // `split`'s limit and a replacement can be objects, or a function
            // to call, and nothing else holds a receiver's fresh string.
            return self.with_host_roots(&[Value::heap(s_idx)], |vm| {
                Ok(vm
                    .string_method(s_idx, name, args)?
                    .unwrap_or(Value::UNDEFINED))
            });
        }
        // An OBJECT argument has had its one Get of the @@-method (and, for
        // replaceAll/matchAll, its IsRegExp). The default algorithm's next use
        // of it is a ToString: RegExpCreate's for match/search/matchAll,
        // ToString(searchValue) for replace, and for split ToString(separator)
        // after ToUint32(limit). Doing that here hands `string_method`
        // primitives, whose arms would otherwise Get the @@-method again and
        // re-run IsRegExp, which a Proxy or getter observes (kangax
        // compat-table "Proxy, internal 'get' calls").
        self.with_host_roots(&[Value::heap(s_idx)], |vm| {
            let mut coerced = vm.copy_arguments(args)?;
            if name == "split" {
                if let Some(limit) = args.get(1).copied().filter(|v| !v.is_undefined()) {
                    let lim = crate::vm::helpers_num2::to_uint32(vm.to_number_strict(limit)?);
                    coerced[1] = Value::num(lim as f64);
                }
            }
            let s = vm.to_js_str_owned(arg0)?;
            coerced[0] = Value::heap(vm.heap.alloc_js(s));
            vm.with_host_roots(&[coerced[0]], |vm| {
                Ok(vm
                    .string_method(s_idx, name, &coerced)?
                    .unwrap_or(Value::UNDEFINED))
            })
        })
    }

    /// The pristine dispatch shortcut for `String.prototype.matchAll` — B77's
    /// mechanism, retried with different PLACEMENT per its revert note: the
    /// guards live in this separate `#[inline(never)]` function instead of
    /// inline in `string_symbol_method`, so the hot ~40 lines get their own
    /// code address rather than reshaping the caller (B77's target win was
    /// real twice; the revert was fat-LTO layout collateral on a row with no
    /// `matchAll` in it).
    ///
    /// `Some(result)` when the preamble's every observable step provably
    /// yields the intrinsic, in which case the whole protocol reduces to
    /// calling %RegExp.prototype[Symbol.matchAll]% directly:
    ///
    ///   * IsRegExp(arg): `Get(arg, @@match)` — no own `@@match`, prototype is
    ///     exactly %RegExp.prototype%, its `@@match` still the intrinsic DATA
    ///     property (truthy, so IsRegExp answers true);
    ///   * `Get(arg, "flags")` + ToString + the `'g'` test —
    ///     `regexp_pristine_flags` (no own `flags`/flag-name shadow, all eight
    ///     flag accessors intrinsic — a lying `global` getter declines) plus
    ///     the `flags` slot itself still the intrinsic accessor, checked here;
    ///   * `GetMethod(arg, @@matchAll)` — no own `@@matchAll`, the prototype
    ///     slot still the intrinsic native;
    ///   * the `call_value` — replaced by a direct native call.
    ///
    /// `None` (any guard fails, including a missing `'g'` — the generic path
    /// re-derives and throws the identical TypeError) falls through to the
    /// fully observable protocol. Every slot value and accessor bit is re-read
    /// per call: an in-place `RegExp.prototype.exec = f`-style overwrite bumps
    /// no version (B67/B110), so nothing here is trusted from a cache.
    #[inline(never)]
    pub(crate) fn matchall_pristine_dispatch(
        &mut self,
        recv: Value,
        arg0: Value,
    ) -> Option<Result<Value, Thrown>> {
        let re = self.as_regexp(arg0)?;
        // Own shadows of the two symbols make the preamble observable again.
        // (`flags` and the eight flag names are re-checked by
        // `regexp_pristine_flags`, which also pins the [[Prototype]].)
        if self
            .arr_props
            .get(&re)
            .is_some_and(|m| m.pos("@@match").is_some() || m.pos("@@matchAll").is_some())
        {
            return None;
        }
        if !self.regexp_pristine_flag_accessors_ok(re, arg0) {
            return None;
        }
        let proto_ok = match self.heap.get(self.regexp_proto) {
            HeapObj::Object(m) => {
                self.regexp_proto_match_slots_pinned(m) || {
                    let data_native =
                        |k: &str, id: u16| self.regexp_proto_slot_is_intrinsic(m, k, false, id);
                    data_native("@@match", native::REGEXP_SYM_MATCH)
                        && data_native("@@matchAll", native::REGEXP_SYM_MATCHALL)
                }
            }
            _ => false,
        };
        if !proto_ok {
            return None;
        }
        if !matches!(
            self.heap.get(re),
            HeapObj::RegExp(re) if (re.core.flag_bits & super::proxy_regexp::ITFB_GLOBAL) != 0
        ) {
            return None;
        }
        if self.realm_global_objs.is_empty() {
            Some(self.native_regexp_sym_matchall(arg0, recv))
        } else {
            Some(self.call_native(native::REGEXP_SYM_MATCHALL, arg0, &[recv]))
        }
    }

    /// Pristine `String.prototype.{match,replace,split,search}(re, ...)` shortcut:
    /// when `arg0` is a plain RegExp with default prototype, no own shadow of
    /// `@@sym`, and `%RegExp.prototype%[@@sym]` still holds the intrinsic native,
    /// invoke the native directly without a prototype walk or `call_value`.
    #[inline(never)]
    pub(crate) fn regexp_symbol_pristine_dispatch(
        &mut self,
        recv: Value,
        name: &str,
        arg0: Value,
        args: &[Value],
    ) -> Option<Result<Value, Thrown>> {
        let re = self.as_regexp(arg0)?;
        if self.proto_of.get_copied(re).is_some() {
            return None;
        }
        let (sym, native_id, two_arg) = match name {
            "match" => ("@@match", native::REGEXP_SYM_MATCH, false),
            "replace" => ("@@replace", native::REGEXP_SYM_REPLACE, true),
            "split" => ("@@split", native::REGEXP_SYM_SPLIT, true),
            "search" => ("@@search", native::REGEXP_SYM_SEARCH, false),
            _ => return None,
        };
        if self
            .arr_props
            .get(&re)
            .is_some_and(|m| m.pos(sym).is_some())
        {
            return None;
        }
        let proto_ok = match self.heap.get(self.regexp_proto) {
            HeapObj::Object(m) => self.regexp_proto_slot_is_intrinsic(m, sym, false, native_id),
            _ => false,
        };
        if !proto_ok {
            return None;
        }
        if two_arg {
            let extra = args.get(1).copied().unwrap_or(Value::UNDEFINED);
            Some(self.call_native(native_id, arg0, &[recv, extra]))
        } else {
            Some(self.call_native(native_id, arg0, &[recv]))
        }
    }

    /// Guarded captured `RegExpMethod` for the two hot primitive-string /
    /// RegExp combinations: `s.matchAll(re)` and `s.replace(re, string)` (or
    /// `s.replace(re, function)`).
    ///
    /// `Ok(None)` is a PURE decline.  Every type, realm, live method-slot and
    /// RegExp-protocol proof is complete before coercion, getters, writes,
    /// allocation, or matching.  The caller can therefore run the unchanged
    /// generic method route without replaying an effect.  `is_replace = false`
    /// selects matchAll; `true` selects replace.  `from_jit` is diagnostic only.
    pub(crate) fn string_regexp_call_direct(
        &mut self,
        callee: Value,
        recv: Value,
        arg0: Value,
        replacement: Value,
        op: crate::bytecode::RegExpMethod,
        from_jit: bool,
    ) -> Result<Option<Value>, Thrown> {
        let name = match op {
            crate::bytecode::RegExpMethod::Replace => "replace",
            crate::bytecode::RegExpMethod::Match => "match",
            _ => "matchAll",
        };
        let s_idx = if recv.is_heap()
            && matches!(
                self.heap.get(recv.heap_index()),
                HeapObj::Str(_) | HeapObj::Cons { .. }
            ) {
            recv.heap_index()
        } else {
            super::proxy_regexp::rxstats::count_string_call_direct_decline();
            return Ok(None);
        };

        // EvaluateCall already performed the observable method Get. Validate
        // its captured result against the permanent main-realm identity; never
        // re-read the live prototype slot after argument effects.
        if !self.captured_regexp_method_is_intrinsic(op, callee) {
            super::proxy_regexp::rxstats::count_string_call_direct_decline();
            return Ok(None);
        }

        let Some(re) = self.as_regexp(arg0) else {
            super::proxy_regexp::rxstats::count_string_call_direct_decline();
            return Ok(None);
        };

        if op == crate::bytecode::RegExpMethod::Match {
            #[cfg(not(feature = "safe-sandbox"))]
            if let Some(res) = self.regexp_match_pristine_direct(re, recv) {
                super::builtins::builtin_stats_count(self, recv, name);
                super::proxy_regexp::rxstats::count_string_call_direct_hit(false, from_jit);
                return res.map(Some);
            }
            if (!self.arr_props.is_empty() && self.arr_props.has(re))
                || !self.regexp_method_is_intrinsic(re, "@@match", native::REGEXP_SYM_MATCH)
            {
                super::proxy_regexp::rxstats::count_string_call_direct_decline();
                return Ok(None);
            }
            super::builtins::builtin_stats_count(self, recv, name);
            super::proxy_regexp::rxstats::count_string_call_direct_hit(false, from_jit);
            return self.regexp_match_impl(re, recv).map(Some);
        }

        if op == crate::bytecode::RegExpMethod::MatchAll {
            // Keep the older matchAll pristine mechanism's rollback contract:
            // disabling it also removes this direct route's final sub-proof.
            if !matchall_pristine_enabled() {
                super::proxy_regexp::rxstats::count_string_call_direct_decline();
                return Ok(None);
            }
            let Some(result) = self.matchall_pristine_dispatch(recv, arg0) else {
                super::proxy_regexp::rxstats::count_string_call_direct_decline();
                return Ok(None);
            };
            // The dispatcher has now committed to (and run) the intrinsic.  An
            // Err is still a served call and must be counted before propagation.
            super::builtins::builtin_stats_count(self, recv, name);
            super::proxy_regexp::rxstats::count_string_call_direct_hit(false, from_jit);
            return result.map(Some);
        }

        // A replacement object runs ToString at a spec point that precedes
        // the live `exec`/flags reads.  It could invalidate proofs made above,
        // so of the non-callable replacements this lane accepts only
        // already-primitive heap strings.  A callable one is not coerced, and
        // is first called after the protocol's exec loop has collected every
        // match, so it is accepted too (see the `"replace"` arm of
        // `string_method`).
        let primitive_string = replacement.is_heap()
            && matches!(
                self.heap.get(replacement.heap_index()),
                HeapObj::Str(_) | HeapObj::Cons { .. }
            );
        if !(primitive_string || self.is_callable(replacement))
            // Conservative exact-instance proof: even an unrelated expando
            // sends the call to the fully observable protocol.
            || (!self.arr_props.is_empty() && self.arr_props.has(re))
            || !self.regexp_replace_fast_ok(re)
        {
            super::proxy_regexp::rxstats::count_string_call_direct_decline();
            return Ok(None);
        }

        let global = matches!(
            self.heap.get(re),
            HeapObj::RegExp(re) if (re.core.flag_bits & super::proxy_regexp::ITFB_GLOBAL) != 0
        );
        super::builtins::builtin_stats_count(self, recv, name);
        super::proxy_regexp::rxstats::count_string_call_direct_hit(true, from_jit);
        self.regex_replace(s_idx, re, replacement, global).map(Some)
    }

    /// UTF-16 unit length (JS `.length`) of a flat string by heap index — O(1).
    pub(crate) fn heap_str_units(&self, idx: u32) -> usize {
        match self.heap.get(idx) {
            HeapObj::Str(js) => js.units(),
            _ => 0,
        }
    }

    /// The UTF-16 code unit at unit position `i` (`charCodeAt`) — O(1) for
    /// ASCII (i-th byte), else an O(i) decode. `None` if out of range or not a
    /// flat string.
    pub(crate) fn heap_unit_at(&self, idx: u32, i: usize) -> Option<u16> {
        match self.heap.get(idx) {
            HeapObj::Str(js) => js.unit_at(i),
            _ => None,
        }
    }

    /// CodePointAt(unit position) per spec: the FULL code point at a lead
    /// unit, the trail surrogate's value in the middle of a pair.
    pub(crate) fn heap_code_point_at(&self, idx: u32, i: usize) -> Option<u32> {
        match self.heap.get(idx) {
            HeapObj::Str(js) => js.code_point_at(i),
            _ => None,
        }
    }

    /// The 1-unit string Value for code unit `u` (`charAt`/`at`/bracket
    /// index): an interned slot for ASCII, else a fresh 1-unit string — a REAL
    /// lone-surrogate string when `u` is a surrogate half.
    pub(crate) fn str_from_unit(&mut self, u: u16) -> Value {
        self.str_from_cp(u32::from(u))
    }

    /// The string Value for code point `cp` (for-of / iterator steps): an
    /// interned slot for ASCII, else the heap's cached 1-code-point string
    /// (`cp` may be a lone surrogate).
    pub(crate) fn str_from_cp(&mut self, cp: u32) -> Value {
        if cp < 128 {
            return Value::heap(cp);
        }
        Value::heap(self.heap.cp_str(cp))
    }

    /// Allocate the receiver substring corresponding to subslice `t` of the
    /// receiver's LOSSY view `s` (e.g. a trim result): the lossy form is
    /// byte-length preserving, so `t`'s offsets address the same content in
    /// the EXACT WTF-8 bytes `js`. Well-formed receivers (the common case)
    /// just allocate `t`.
    fn alloc_recv_slice(&mut self, js: &crate::heap::JsStr, s: &str, t: &str) -> Value {
        if js.is_wellformed() {
            return Value::heap(self.heap.alloc_str_copy(t));
        }
        let start = t.as_ptr() as usize - s.as_ptr() as usize;
        let exact = crate::heap::JsStr::from_wtf8(js.as_bytes()[start..start + t.len()].to_vec());
        Value::heap(self.heap.alloc_js(exact))
    }

    /// Append ToString(`v`) to a WTF-8 buffer EXACTLY: a string value's own
    /// bytes are copied straight out of the heap (a lone surrogate survives,
    /// and no intermediate `String` is allocated per element), an object's
    /// ToString result goes the same way, and every other primitive renders as
    /// UTF-8, which is already WTF-8. A Symbol still throws, in ToString.
    ///
    /// This is the join/concat counterpart of `append_guest_string`: it is what
    /// makes `['\uD83D', '\uDE00'].join('')` the astral character it spells
    /// rather than two U+FFFDs.
    pub(crate) fn append_guest_tostring(
        &mut self,
        out: &mut Vec<u8>,
        v: Value,
    ) -> Result<(), Thrown> {
        if v.is_heap() && self.heap.is_str_like(v.heap_index()) {
            return self.append_guest_heap_str(out, v.heap_index());
        }
        if self.is_object_value(v) {
            let sv = self.to_str_value(v)?;
            return self.append_guest_heap_str(out, sv.heap_index());
        }
        // An Int's digits from a stack buffer: `to_js_string` built a
        // `String` for each, a malloc and a free per number a `join` printed.
        if v.is_int() {
            let mut buf = [0u8; 11];
            let n = fmt_i32_into(v.as_int(), &mut buf);
            return self.append_guest_wtf8(out, &buf[buf.len() - n..]);
        }
        let s = self.to_js_string(v)?;
        self.append_guest_wtf8(out, s.as_bytes())
    }

    /// Append a heap string's exact bytes to a WTF-8 buffer, admitted and
    /// reserved as [`Self::append_guest_wtf8`] does, but copied without an
    /// owned intermediate.
    pub(crate) fn append_guest_heap_str(
        &mut self,
        out: &mut Vec<u8>,
        idx: u32,
    ) -> Result<(), Thrown> {
        self.heap.flatten(idx);
        let len = match self.heap.get(idx) {
            HeapObj::Str(js) => js.as_bytes().len(),
            _ => 0,
        };
        if len == 0 {
            return Ok(());
        }
        let total = out
            .len()
            .checked_add(len)
            .filter(|&n| n <= MAX_STRING_BYTES)
            .ok_or_else(invalid_string_length)?;
        #[cfg(feature = "instrument")]
        self.instrument_preflight_builder_growth(total, len)
            .map_err(|message| Thrown(message.into()))?;
        #[cfg(not(feature = "instrument"))]
        let _ = total;
        if !crate::heap::text_fits(out, len, self.heap.string_room(0)) {
            return Err(self.string_too_long());
        }
        if let HeapObj::Str(js) = self.heap.get(idx) {
            crate::heap::wtf8_push(out, js.as_bytes());
        }
        Ok(())
    }

    /// Allocate a WTF-8 buffer built by the appenders above as a guest string.
    pub(crate) fn alloc_wtf8(&mut self, out: Vec<u8>) -> Value {
        match out.len() {
            0 => {
                self.heap.return_byte_buf(out);
                return Value::heap(crate::heap::INTERN_EMPTY);
            }
            1 if out[0] < 128 => {
                let b = out[0] as u32;
                self.heap.return_byte_buf(out);
                return Value::heap(b);
            }
            len if len <= crate::heap::STR_INLINE_CAP && out.is_ascii() => {
                let js = crate::heap::JsStr::from_ascii_slice(&out);
                self.heap.return_byte_buf(out);
                return Value::heap(self.heap.alloc_str_settled(js));
            }
            _ => {}
        }
        Value::heap(self.heap.alloc_js(crate::heap::JsStr::from_wtf8(out)))
    }

    /// Append guest-derived text without allowing a native helper to build an
    /// unbounded Rust `String` between VM meter polls. `total` is charged as an
    /// external in-flight allocation because `out` is not in the VM heap until
    /// it is moved into `alloc_str`.
    pub(crate) fn append_guest_string(
        &mut self,
        out: &mut String,
        text: &str,
    ) -> Result<(), Thrown> {
        let total = out
            .len()
            .checked_add(text.len())
            .filter(|&n| n <= MAX_STRING_BYTES)
            .ok_or_else(|| Thrown::from_static("RangeError: Invalid string length"))?;
        #[cfg(feature = "instrument")]
        self.instrument_preflight_builder_growth(total, text.len())
            .map_err(|message| Thrown(message.into()))?;
        let limit = self.heap.string_room(0);
        if text.len() > out.capacity() - out.len() {
            // Doubling, but not past the longest string the heap may hold.
            let size = total.max(out.capacity().saturating_mul(2).min(limit));
            out.try_reserve_exact(size - out.len())
                .map_err(|_| Thrown::from_static("RangeError: string allocation failed"))?;
        }
        out.push_str(text);
        Ok(())
    }

    /// The error for a string that `Heap::string_room` has no room for: too
    /// long for the engine, or for the heap ceiling when that is lower.
    #[cold]
    pub(crate) fn string_too_long(&mut self) -> Thrown {
        #[cfg(feature = "instrument")]
        if self.heap.string_room(0) < MAX_STRING_BYTES {
            if let Some(message) = self.instrument_allocation_refused() {
                return Thrown(message.into());
            }
        }
        invalid_string_length()
    }

    /// Admit a complete guest-visible string result before constructing it.
    /// Native helpers use this when a cheap first pass can determine the exact
    /// size, preventing a large unmetered temporary between interpreter polls.
    pub(crate) fn preflight_guest_string_size(&mut self, total: usize) -> Result<(), Thrown> {
        if total > MAX_STRING_BYTES {
            return Err(Thrown::from_static("RangeError: Invalid string length"));
        }
        #[cfg(feature = "instrument")]
        self.instrument_preflight_heap_growth(total)
            .map_err(|message| Thrown(message.into()))?;
        Ok(())
    }

    /// Create a fallibly allocated result buffer after applying the guest
    /// string cap and instrumentation heap budget.
    pub(crate) fn guest_string_with_capacity(&mut self, total: usize) -> Result<String, Thrown> {
        self.preflight_guest_string_size(total)?;
        let mut out = String::new();
        out.try_reserve_exact(total)
            .map_err(|_| Thrown::from_static("RangeError: string allocation failed"))?;
        Ok(out)
    }

    pub(crate) fn append_guest_join_part(
        &mut self,
        out: &mut String,
        separator: &str,
        part: &str,
        index: usize,
    ) -> Result<(), Thrown> {
        if index != 0 {
            self.append_guest_string(out, separator)?;
        }
        self.append_guest_string(out, part)
    }

    /// `String.prototype[name]` on the string at `idx`. An object argument is
    /// coerced (or, for `replace`, called) by program code that can collect:
    /// the receiver is then often a string made just now from the real `this`,
    /// so it and the arguments stay rooted for the whole method.
    pub(crate) fn string_method(
        &mut self,
        idx: u32,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, Thrown> {
        if args.iter().any(|&a| self.is_object_value(a)) {
            return self.string_method_rooted(idx, name, args);
        }
        self.string_method_inner(idx, name, args)
    }

    #[inline(never)]
    fn string_method_rooted(
        &mut self,
        idx: u32,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, Thrown> {
        self.with_host_roots(args, |vm| {
            vm.push_host_root(Value::heap(idx));
            vm.string_method_inner(idx, name, args)
        })
    }

    fn string_method_inner(
        &mut self,
        idx: u32,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, Thrown> {
        let _prof = crate::vm::prof::enter(crate::vm::prof::Phase::StringOps);
        self.heap.flatten(idx); // materialize a rope receiver before reading it
        let arg0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        // Only flat strings can skip coercion and the RegExp check.
        if arg0.is_heap() {
            if let (Some(search), Some(at)) = (Search::named(name), search_position(args)) {
                if let Some(result) = self.search_flat_strings(search, idx, arg0.heap_index(), at) {
                    return Ok(Some(result));
                }
            }
        }
        // The position is an i64 ToIntegerOrInfinity: `usize::try_from` (not
        // `as usize`, which wraps 2^32 to 0 on a 32-bit host) makes a negative
        // or unaddressable one simply out of range.
        match name {
            "charCodeAt" => {
                let i = self.to_integer_strict(arg0)?;
                let u = match usize::try_from(i) {
                    Ok(i) => self.heap_unit_at(idx, i),
                    Err(_) => None,
                };
                return Ok(Some(match u {
                    Some(u) => Value::int(u as i32),
                    None => Value::num(f64::NAN),
                }));
            }
            "codePointAt" => {
                let i = self.to_integer_strict(arg0)?;
                let c = match usize::try_from(i) {
                    Ok(i) => self.heap_code_point_at(idx, i),
                    Err(_) => None,
                };
                return Ok(Some(match c {
                    Some(cp) => Value::int(cp as i32),
                    None => Value::UNDEFINED,
                }));
            }
            "charAt" => {
                let i = self.to_integer_strict(arg0)?;
                let u = match usize::try_from(i) {
                    Ok(i) => self.heap_unit_at(idx, i),
                    Err(_) => None,
                };
                return Ok(Some(match u {
                    Some(u) => self.str_from_unit(u),
                    None => Value::heap(crate::heap::INTERN_EMPTY),
                }));
            }
            "at" => {
                let len = self.heap_str_units(idx) as i64;
                let i = self.to_integer_strict(arg0)?;
                let abs = if i < 0 { i + len } else { i };
                let u = if abs >= 0 && abs < len {
                    self.heap_unit_at(idx, abs as usize)
                } else {
                    None
                };
                return Ok(Some(match u {
                    Some(u) => self.str_from_unit(u),
                    None => Value::UNDEFINED,
                }));
            }
            // No-clone trims of a well-formed receiver: the result is a part of
            // it, read in place, and the receiver itself when nothing is
            // trimmed (strings have no identity). The general path below
            // copied the receiver first, and copied the result again.
            "trim" | "trimStart" | "trimEnd" => {
                let mut trimmed_bytes = 0usize;
                let trimmed = match self.heap.get(idx) {
                    HeapObj::Str(js) if js.is_wellformed() => {
                        let s = js.as_str_wf();
                        let ws = crate::vm::helpers_numeric::str_white_space;
                        let t = match name {
                            "trim" => s.trim_matches(ws),
                            "trimStart" => s.trim_start_matches(ws),
                            _ => s.trim_end_matches(ws),
                        };
                        if t.len() == s.len() {
                            Some(None)
                        } else {
                            trimmed_bytes = s.len() - t.len();
                            let start = t.as_ptr() as usize - s.as_ptr() as usize;
                            Some(Some((start, start + t.len(), js.is_ascii())))
                        }
                    }
                    _ => None,
                };
                self.charge_native_work(trimmed_bytes as u64 / 8)?;
                match trimmed {
                    Some(None) => return Ok(Some(Value::heap(idx))),
                    Some(Some((a, b, is_ascii))) => {
                        if a == b {
                            return Ok(Some(Value::heap(crate::heap::INTERN_EMPTY)));
                        }
                        if b - a == 1 {
                            if let HeapObj::Str(js) = self.heap.get(idx) {
                                let ch = js.as_bytes()[a];
                                if ch < 128 {
                                    return Ok(Some(Value::heap(ch as u32)));
                                }
                            }
                        }
                        if is_ascii && b - a <= crate::heap::STR_INLINE_CAP {
                            let js = match self.heap.get(idx) {
                                HeapObj::Str(js) => {
                                    crate::heap::JsStr::from_ascii_slice(&js.as_bytes()[a..b])
                                }
                                _ => return Ok(None),
                            };
                            return Ok(Some(Value::heap(
                                self.heap.alloc_str_settled_packed_ascii(js),
                            )));
                        }
                        let mut buf = self.heap.take_byte_buf(b - a);
                        if let HeapObj::Str(js) = self.heap.get(idx) {
                            buf.extend_from_slice(&js.as_bytes()[a..b]);
                        }
                        let js = if is_ascii {
                            crate::heap::JsStr::from_ascii(buf)
                        } else {
                            crate::heap::JsStr::new(String::from_utf8(buf).unwrap_or_default())
                        };
                        return Ok(Some(Value::heap(self.heap.alloc_str_settled(js))));
                    }
                    None => {}
                }
            }
            // No-clone case mapping: ASCII maps byte for byte (the receiver
            // itself when no letter changes), and short well-formed text in
            // one pass (`case_map_one_pass`). Arguments are ignored, as the
            // general path does.
            "toUpperCase" | "toLowerCase" => {
                let upper = name == "toUpperCase";
                if let Some(v) = self.ascii_case_map_str(idx, upper)? {
                    return Ok(Some(v));
                }
                let mapped = match self.heap.get(idx) {
                    HeapObj::Str(js) if case_map_one_pass(js) => {
                        let s = js.as_str_wf();
                        Some(if upper {
                            crate::vm::special_casing::str_to_uppercase(s)
                        } else {
                            crate::vm::special_casing::str_to_lowercase(s)
                        })
                    }
                    _ => None,
                };
                if let Some(m) = mapped {
                    self.preflight_guest_string_size(m.len())?;
                    return Ok(Some(Value::heap(self.heap.alloc_js(crate::heap::JsStr::new(m)))));
                }
            }
            // No-clone padding of an ASCII receiver to an integer length with
            // an ASCII string filler (or the default space): no coercion can
            // run, so StringPad is built straight from the two strings. A long
            // target (its RangeError included) takes the general path.
            "padStart" | "padEnd" if arg0.is_int() => {
                let fill = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                let target = arg0.as_int().max(0) as usize;
                let built = match self.heap.get(idx) {
                    HeapObj::Str(js) if js.is_ascii() && target <= SHORT_STRING_BUILD_BYTES => {
                        let cur = js.as_bytes();
                        let filler: Option<&[u8]> = if fill == Value::UNDEFINED {
                            Some(b" ")
                        } else if fill.is_heap() {
                            match self.heap.get(fill.heap_index()) {
                                HeapObj::Str(f) if f.is_ascii() => Some(f.as_bytes()),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        match filler {
                            _ if target <= cur.len() => Some(None),
                            Some(f) if f.is_empty() => Some(None),
                            Some(f) => {
                                let mut out = Vec::with_capacity(target);
                                let pad = f.iter().cycle().take(target - cur.len());
                                if name == "padStart" {
                                    out.extend(pad);
                                    out.extend_from_slice(cur);
                                } else {
                                    out.extend_from_slice(cur);
                                    out.extend(pad);
                                }
                                Some(Some(out))
                            }
                            None => None,
                        }
                    }
                    _ => None,
                };
                match built {
                    Some(None) => return Ok(Some(Value::heap(idx))),
                    Some(Some(out)) => {
                        // ASCII is UTF-8.
                        let s = String::from_utf8(out).unwrap_or_default();
                        return Ok(Some(self.alloc_str(s)));
                    }
                    None => {}
                }
            }
            // No-clone `repeat` of a well-formed receiver by a small integer
            // count; a negative count's RangeError and long results take the
            // general path.
            "repeat" if arg0.is_int() && arg0.as_int() >= 0 => {
                let n = arg0.as_int() as usize;
                let out = match self.heap.get(idx) {
                    HeapObj::Str(js)
                        if js.is_wellformed()
                            && js.as_bytes().len().saturating_mul(n) <= SHORT_STRING_BUILD_BYTES =>
                    {
                        Some(js.as_str_wf().repeat(n))
                    }
                    _ => None,
                };
                if let Some(s) = out {
                    return Ok(Some(self.alloc_str(s)));
                }
            }
            // No-clone `replace`/`replaceAll` of a plain string by a plain
            // string with no `$` pattern: no user code can run (neither
            // operand is an object, so no `@@replace`, `toString` or RegExp
            // check), so the result is built from the three strings in place
            // instead of after the receiver copy below. Anything else falls
            // through to the general path.
            "replace" | "replaceAll" => {
                let repl = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                if let Some(re) = self.as_regexp(arg0) {
                    let primitive_string = repl.is_heap()
                        && matches!(
                            self.heap.get(repl.heap_index()),
                            HeapObj::Str(_) | HeapObj::Cons { .. }
                        );
                    let direct = primitive_string || self.is_callable(repl);
                    if direct && self.regexp_replace_fast_ok(re) {
                        let global = matches!(
                            self.heap.get(re),
                            HeapObj::RegExp(re) if re.flags.contains('g')
                        );
                        if name == "replace" {
                            return Ok(Some(self.regex_replace(idx, re, repl, global)?));
                        } else if global
                            && self.regexp_method_is_intrinsic(
                                re,
                                "@@match",
                                native::REGEXP_SYM_MATCH,
                            )
                        {
                            return Ok(Some(self.regex_replace(idx, re, repl, true)?));
                        }
                    }
                } else if let Some(v) =
                    self.replace_plain_strings_fast(idx, arg0, repl, name == "replaceAll")?
                {
                    return Ok(Some(v));
                }
            }
            // No-clone substring/slice: produce the O(slice) result by borrowing
            // the receiver and slicing its WTF-8 directly — skipping the two
            // full-receiver copies (`js.clone()` + `to_lossy_string()`) the generic
            // path below makes. Hot in string-rendering / scanning loops.
            "slice" => {
                // Negative indices count from the end (i64 so a saturated
                // ±Infinity clamps correctly); absent/undefined end -> length.
                let len = self.heap_str_units(idx) as i64;
                let norm = |i: i64| {
                    if i < 0 {
                        len.saturating_add(i).max(0)
                    } else {
                        i.min(len)
                    }
                };
                let start = if args.is_empty() {
                    0
                } else {
                    norm(self.to_integer_strict(arg0)?)
                };
                let end = if args.len() < 2 || args[1] == Value::UNDEFINED {
                    len
                } else {
                    norm(self.to_integer_strict(args[1])?)
                };
                return Ok(self.slice_str_units(idx, start as usize, end as usize, len as usize));
            }
            // Legacy substr(start, length); a negative start counts from the
            // end. Copying the receiver first made a scan by `substr`
            // quadratic in its length.
            "substr" => {
                let len = self.heap_str_units(idx) as i64;
                let start = if args.is_empty() { 0 } else { self.to_integer_strict(arg0)? };
                let start = if start < 0 { len.saturating_add(start).max(0) } else { start.min(len) };
                let count = if args.len() < 2 || args[1] == Value::UNDEFINED {
                    len
                } else {
                    self.to_integer_strict(args[1])?
                };
                let end = start + count.clamp(0, len - start);
                return Ok(self.slice_str_units(idx, start as usize, end as usize, len as usize));
            }
            // As `+` does it: a long result is a rope, so appending with
            // `s = s.concat(x)` costs what `s += x` does. Each argument is
            // ToString'd in turn (a Symbol throws).
            "concat" => {
                return self.with_host_roots(args, |vm| {
                    let mut out = Value::heap(idx);
                    let slot = vm.host_result_roots.len();
                    vm.push_host_root(out);
                    for &a in args {
                        let part = vm.to_str_value(a)?;
                        out = vm.add_values(out, part)?;
                        vm.host_result_roots[slot] = out;
                    }
                    Ok(Some(out))
                });
            }
            // (One that is not well-formed is rebuilt below.)
            "toWellFormed" if matches!(self.heap.get(idx), HeapObj::Str(js) if js.is_wellformed()) => {
                return Ok(Some(Value::heap(idx)));
            }
            "isWellFormed" => {
                return Ok(match self.heap.get(idx) {
                    HeapObj::Str(js) => Some(Value::bool(js.is_wellformed())),
                    _ => None,
                });
            }
            "substring" => {
                // Each index clamps to [0,len] (negatives -> 0), then start/end
                // swap so start <= end (distinct from slice's negative-from-end).
                let len = self.heap_str_units(idx) as i64;
                let s0 = if args.is_empty() {
                    0
                } else {
                    self.to_integer_strict(arg0)?.clamp(0, len)
                };
                let e0 = if args.len() < 2 || args[1] == Value::UNDEFINED {
                    len
                } else {
                    self.to_integer_strict(args[1])?.clamp(0, len)
                };
                let (from, to) = if s0 <= e0 {
                    (s0 as usize, e0 as usize)
                } else {
                    (e0 as usize, s0 as usize)
                };
                return Ok(self.slice_str_units(idx, from, to, len as usize));
            }
            // The rest of the search family (a position argument, a non-ASCII
            // or non-string operand) also allocates nothing, so it reads both
            // operands in place instead of taking the receiver copy below.
            "indexOf" | "lastIndexOf" | "includes" | "startsWith" | "endsWith" => {
                if !matches!(self.heap.get(idx), HeapObj::Str(_)) {
                    return Ok(None);
                }
                return self.string_search(idx, name, args).map(Some);
            }
            // RegExp-driven string methods read the heap string directly via `idx`
            // without needing the owned `js_recv` clone below (saving O(N) full-string
            // copies on every `.replace(/.../)`, `.match(/.../)`, `.search(/.../)`,
            // `.matchAll(/.../)`, `.split(/.../)`, and `.replaceAll(/.../g)` call).
            "search" => {
                if self.is_object_value(arg0) {
                    let searcher = self.get_prop(arg0, "@@search")?;
                    if searcher != Value::UNDEFINED && searcher != Value::NULL {
                        return Ok(Some(self.call_value(
                            searcher,
                            arg0,
                            &[Value::heap(idx)],
                        )?));
                    }
                }
                let rxv = Value::heap(self.to_regexp_arg(arg0)?);
                let searcher = self.get_prop(rxv, "@@search")?;
                return Ok(Some(self.call_value(searcher, rxv, &[Value::heap(idx)])?));
            }
            "match" => {
                if let Some(re) = self.as_regexp(arg0) {
                    if self.regexp_method_is_intrinsic(re, "@@match", native::REGEXP_SYM_MATCH) {
                        return Ok(Some(self.regexp_match_impl(re, Value::heap(idx))?));
                    }
                }
                if self.is_object_value(arg0) {
                    let matcher = self.get_prop(arg0, "@@match")?;
                    if matcher != Value::UNDEFINED && matcher != Value::NULL {
                        return Ok(Some(self.call_value(matcher, arg0, &[Value::heap(idx)])?));
                    }
                }
                let rxv = Value::heap(self.to_regexp_arg(arg0)?);
                let matcher = self.get_prop(rxv, "@@match")?;
                return Ok(Some(self.call_value(matcher, rxv, &[Value::heap(idx)])?));
            }
            "matchAll" => {
                if matchall_pristine_enabled() {
                    if let Some(r) = self.matchall_pristine_dispatch(Value::heap(idx), arg0) {
                        return r.map(Some);
                    }
                }
                let regexp = arg0;
                let s_val = Value::heap(idx);
                if self.is_object_value(regexp) {
                    if self.is_regexp(regexp)? {
                        let flags_v = self.get_prop(regexp, "flags")?;
                        let flags = self.to_js_string(flags_v)?;
                        if !flags.contains('g') {
                            return Err(Thrown::from_static(
                                "TypeError: String.prototype.matchAll called with a non-global RegExp argument",
                            ));
                        }
                    }
                    let matcher = self.get_prop(regexp, "@@matchAll")?;
                    if matcher != Value::UNDEFINED && matcher != Value::NULL {
                        return Ok(Some(self.call_value(matcher, regexp, &[s_val])?));
                    }
                }
                let gflag = self.alloc_str("g".to_string());
                let rx = self.regexp_create(regexp, gflag)?;
                let matcher = self.get_prop(rx, "@@matchAll")?;
                return Ok(Some(self.call_value(matcher, rx, &[s_val])?));
            }
            "split" if self.as_regexp(arg0).is_some_and(|re| self.regexp_split_fast_ok(re)) => {
                let re = self.as_regexp(arg0).unwrap();
                let limit = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                return Ok(Some(self.regexp_split_impl(re, Value::heap(idx), limit)?));
            }
            // No-clone plain-string `split(sep[, limit])`: avoids copying both
            // the receiver and the separator when both are well-formed flat
            // strings and `limit` needs no user-code coercion.
            "split"
                if arg0.is_heap()
                    && (args.len() < 2
                        || args[1] == Value::UNDEFINED
                        || args[1].is_int()) =>
            {
                let sep_idx = arg0.heap_index();
                let lim = match args.get(1).copied() {
                    Some(v) if v.is_int() => (v.as_int() as u32) as usize,
                    _ => usize::MAX,
                };
                if let Some(res) = self.split_plain_str_fast(idx, sep_idx, lim)? {
                    return Ok(Some(res));
                }
            }
            _ => {}
        }
        // Other methods need owned content (slice/replace/split/…): the exact
        // WTF-8 form `js_recv` (position math, slicing — surrogate-exact) and a
        // LOSSY `&str` view `s` for the byte-oriented search/Unicode paths.
        // The lossy form replaces each lone surrogate with U+FFFD — SAME byte
        // length — so byte offsets/unit positions computed on `s` are valid for
        // `js_recv` too. For a well-formed receiver (the overwhelmingly common
        // case) `s` IS the exact content.
        self.charge_text_scan(idx);
        let (js_recv, ascii) = match self.heap.get(idx) {
            HeapObj::Str(js) => (js.clone(), js.is_ascii()),
            _ => return Ok(None),
        };
        // BORROW the lossy view rather than copying it. `as_str_lossy` is
        // `Cow::Borrowed` whenever the receiver is well-formed — i.e. always,
        // outside lone-surrogate strings — so this turns a second full copy of
        // the receiver into a pointer. Every string method reaching this point
        // paid it: `s.indexOf(t)` on an 880-char subject was copying 880 bytes
        // per call on top of the `js.clone()` above.
        let s_cow = js_recv.as_str_lossy();
        let s: &str = &s_cow;
        // JS positions/lengths are UTF-16 code units; `ascii` short-circuits the
        // walks (unit == byte). The closure takes the RECEIVER `s` only.
        let unit_len = |s: &str| -> usize {
            if ascii {
                s.len()
            } else {
                crate::heap::str_units(s)
            }
        };
        match name {
            "toUpperCase" => {
                let mapped_len = case_map_exact_len(js_recv.as_bytes(), true)?;
                self.preflight_guest_string_size(mapped_len)?;
                Ok(Some(Value::heap(self.heap.alloc_js(case_map_exact(
                    js_recv.as_bytes(),
                    true,
                    mapped_len,
                )?))))
            }
            "toLowerCase" => {
                let mapped_len = case_map_exact_len(js_recv.as_bytes(), false)?;
                self.preflight_guest_string_size(mapped_len)?;
                Ok(Some(Value::heap(self.heap.alloc_js(case_map_exact(
                    js_recv.as_bytes(),
                    false,
                    mapped_len,
                )?))))
            }
            // NB: `slice` / `substring` are handled by the no-clone fast path in
            // the early match above (before the receiver is copied).
            "repeat" => {
                // ToIntegerOrInfinity(count): a NEGATIVE or +Infinity count is a
                // RangeError — checked on the coerced number BEFORE the empty-string
                // fast path (`"".repeat(Infinity)` must still throw, not yield "").
                let nf = self.to_number_strict(arg0)?;
                let n_int = if nf.is_nan() { 0.0 } else { nf.trunc() };
                if n_int < 0.0 || n_int == f64::INFINITY {
                    return Err(Thrown::from_static("RangeError: Invalid count value"));
                }
                // Bound the result (an unbounded build would hang / OOM): a too-long
                // string is a RangeError per spec. (n_int is now finite and ≥ 0.)
                let result_bytes = n_int * (s.len() as f64);
                if result_bytes > MAX_STRING_BYTES as f64 {
                    return Err(Thrown::from_static("RangeError: Invalid string length"));
                }
                #[cfg(feature = "instrument")]
                self.instrument_preflight_heap_growth(result_bytes as usize)
                    .map_err(|message| Thrown(message.into()))?;
                if js_recv.is_wellformed() {
                    return Ok(Some(self.alloc_str(s.repeat(n_int as usize))));
                }
                // Non-well-formed receiver: repeat the EXACT bytes, with seam
                // canonicalization — '\uDC00\uD800'.repeat(2) forms a real
                // astral scalar at each junction (UTF-16 unit semantics).
                let mut out: Vec<u8> =
                    Vec::with_capacity(js_recv.as_bytes().len() * n_int as usize);
                for _ in 0..n_int as usize {
                    crate::heap::wtf8_push(&mut out, js_recv.as_bytes());
                }
                let js = crate::heap::JsStr::from_wtf8(out);
                Ok(Some(Value::heap(self.heap.alloc_js(js))))
            }
            // NB: `search`, `match`, `matchAll`, pristine RegExp `split`, and
            // pristine RegExp `replace`/`replaceAll` are handled before `js.clone()` above.
            "split" => {
                // A custom @@split fully overrides the default algorithm and runs
                // FIRST — before any ToString / ToUint32 — receiving the receiver
                // and the RAW limit (it does its own coercion). (RegExp's @@split is
                // wired here too.) Only an OBJECT separator is consulted: a
                // primitive separator's @@split is NOT accessed (test262
                // cstm-split-on-*-primitive), it is just ToString'd as a delimiter.
                if self.is_object_value(arg0) {
                    let m = self.get_prop(arg0, "@@split")?;
                    if self.is_callable(m) {
                        let limit_raw = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                        return Ok(Some(self.call_value(
                            m,
                            arg0,
                            &[Value::heap(idx), limit_raw],
                        )?));
                    }
                    // GetMethod step 3: a present-but-NOT-CALLABLE @@split is a
                    // TypeError, not a silent fall-through to the default
                    // algorithm — `"a-a".split({[Symbol.split]: 1, toString(){…}})`
                    // must throw (staging/sm/String/split-GetMethod.js).
                    // undefined/null alone mean "no splitter".
                    if !m.is_nullish() {
                        return Err(Thrown::from_static(
                            "TypeError: Symbol.split method is not a function",
                        ));
                    }
                }
                // lim = ToUint32(ToNumber(limit)) — runs valueOf/@@toPrimitive and
                // propagates a throw; `undefined` → no cap.
                let lim = match args.get(1).copied() {
                    Some(v) if v != Value::UNDEFINED => {
                        crate::vm::helpers_num2::to_uint32(self.to_number_strict(v)?) as usize
                    }
                    _ => usize::MAX,
                };
                // ToString(separator) — runs a user toString (propagating a
                // throw) and rejects a Symbol; after ToUint32(limit) and before
                // the lim==0 early-out, matching the spec ordering. Hoisted
                // ABOVE the pretenure scope below so no user code (and no `?`)
                // runs inside it. Taken as a string VALUE, so a lone-surrogate
                // separator is itself and not U+FFFD.
                let sep_or = if args.is_empty() || arg0 == Value::UNDEFINED {
                    None
                } else {
                    Some(self.to_js_str_owned(arg0)?)
                };
                // Every part is located and admitted before anything is
                // allocated. A single split could otherwise build millions of
                // parts inside one instruction, past the heap meter, and a
                // failed infallible allocation traps a WebAssembly host.
                let ranges = match &sep_or {
                    Some(sep) if lim != 0 && sep.units() != 0 => {
                        Some(self.split_ranges(&js_recv, &s, sep, lim)?)
                    }
                    Some(_) if lim != 0 => {
                        let count = js_recv.units().min(lim);
                        let bytes = if ascii { 0 } else { js_recv.as_bytes().len() };
                        self.split_admit(count, bytes)?;
                        None
                    }
                    _ => None,
                };
                let count = match (&sep_or, &ranges) {
                    (_, Some((r, _))) => r.len(),
                    (Some(_), None) if lim != 0 => js_recv.units().min(lim),
                    _ => 1,
                };
                let mut parts: Vec<Value> = if count <= crate::heap::ARR_POOL_MAX_CAP {
                    self.heap.take_arr_buf(count)
                } else {
                    let mut v = Vec::new();
                    v.try_reserve_exact(count)
                        .map_err(|_| Thrown::from_static("RangeError: Invalid array length"))?;
                    v
                };
                // W9 static pretenure (docs/archive/NURSERY_DESIGN.md §4): split's parts and
                // result array are the markdown/regex rows' retained "builder"
                // output — measured to survive minors wholesale, so they
                // allocate OLD. Purely internal from here down: nothing throws
                // and no user code runs, so the begin/end pair is airtight.
                //
                // Only a large split, though: a document cut into lines is the
                // builder, and a line cut into its few fields in a loop is a
                // temporary. Born old, every such field waited for a major,
                // and twelve majors traced the whole heap for it (a third of
                // strings-build-slice's split loop; 227 of 240 ms of GC in a
                // loop of `line.split(";").length`).
                let pretenure = count >= SPLIT_PRETENURE_MIN_PARTS;
                if pretenure {
                    self.heap.pretenure_begin();
                }
                let parts: Vec<Value> = match &sep_or {
                    // No separator → the whole string as a single element (lim 0
                    // → []). The receiver itself — exact, strings are immutable.
                    None => {
                        if lim != 0 {
                            parts.push(Value::heap(idx));
                        }
                        parts
                    }
                    Some(_) => {
                        match &ranges {
                            // Split into 1-UNIT pieces (spec: code units). An
                            // astral scalar's halves are REAL lone-surrogate
                            // strings.
                            None => {
                                if lim != 0 {
                                    for u in js_recv.units_iter().take(lim) {
                                        parts.push(self.str_from_unit(u));
                                    }
                                }
                            }
                            // Byte ranges of the exact bytes.
                            Some((ranges, false)) => {
                                let raw = js_recv.as_bytes();
                                for &(a, b) in ranges {
                                    let len = b - a;
                                    if len == 0 {
                                        parts.push(Value::heap(crate::heap::INTERN_EMPTY));
                                    } else if len == 1 && raw[a] < 128 {
                                        parts.push(Value::heap(raw[a] as u32));
                                    } else if !pretenure && a == 0 && b == raw.len() {
                                        parts.push(Value::heap(idx));
                                    } else if ascii && len <= crate::heap::STR_INLINE_CAP {
                                        let js = crate::heap::JsStr::from_ascii_slice(&raw[a..b]);
                                        parts.push(Value::heap(
                                            self.heap.alloc_str_settled_packed_ascii(js),
                                        ));
                                    } else {
                                        let mut buf = self.heap.take_byte_buf(len);
                                        buf.extend_from_slice(&raw[a..b]);
                                        let js = if ascii {
                                            crate::heap::JsStr::from_ascii(buf)
                                        } else {
                                            crate::heap::JsStr::from_wtf8(buf)
                                        };
                                        parts.push(Value::heap(self.heap.alloc_str_settled(js)));
                                    }
                                }
                            }
                            // Unit ranges: a bound between the halves of a pair
                            // keeps the real half.
                            Some((ranges, true)) => {
                                for &(a, b) in ranges {
                                    let js = js_recv.slice_units(a, b);
                                    parts.push(Value::heap(self.heap.alloc_js(js)));
                                }
                            }
                        }
                        parts
                    }
                };
                let arr = Value::heap(self.heap.alloc_array_settled(parts));
                if pretenure {
                    self.heap.pretenure_end();
                }
                if pretenure && sep_or.is_none() && lim != 0 {
                    // The one element is the pre-existing receiver, not a part
                    // allocated in the scope: an OLD-born array holding a
                    // possibly-young string is an old->young edge no store saw.
                    self.heap.write_barrier_val(arr.heap_index(), Value::heap(idx));
                }
                Ok(Some(arr))
            }
            // ECMAScript TrimString whitespace is `str_white_space`: Unicode
            // White_Space plus U+FEFF (ZWNBSP/BOM) and MINUS U+0085 (NEL),
            // which is not ECMAScript whitespace at all — `char::is_whitespace`
            // alone trimmed a NEL the spec keeps. The trim is computed on the
            // lossy view (U+FFFD is not whitespace, neither are surrogates) and
            // the result sliced from the EXACT bytes at the same offsets.
            "trim" => {
                let t = s.trim_matches(crate::vm::helpers_numeric::str_white_space);
                Ok(Some(self.alloc_recv_slice(&js_recv, &s, t)))
            }
            "trimStart" => {
                let t = s.trim_start_matches(crate::vm::helpers_numeric::str_white_space);
                Ok(Some(self.alloc_recv_slice(&js_recv, &s, t)))
            }
            "trimEnd" => {
                let t = s.trim_end_matches(crate::vm::helpers_numeric::str_white_space);
                Ok(Some(self.alloc_recv_slice(&js_recv, &s, t)))
            }
            // Without ECMA-402 use a deterministic, canonically equivalent
            // ordering. Stream decomposed code points, preserving lone surrogates.
            #[cfg(feature = "wasm-lite")]
            "localeCompare" => {
                let that = self.to_js_str_owned(arg0)?;
                self.charge_native_work(js_recv.as_bytes().len() as u64)?;
                let ord = if js_recv.is_ascii() && that.is_ascii() {
                    super::collate::ascii(js_recv.as_bytes(), that.as_bytes(), super::collate::CollateOptions::DEFAULT)
                } else {
                    super::collate::lite(|| lite_collation_units(&js_recv), || lite_collation_units(&that))
                };
                Ok(Some(Value::int(ord as i32)))
            }
            #[cfg(not(feature = "wasm-lite"))]
            "localeCompare" => {
                // ECMA-402 defines this as `Intl.Collator(locales, options)
                // .compare(this, that)` — so it is routed through a real
                // Collator rather than reimplemented. Two things follow that the
                // old standalone NFC comparison got wrong: the `locales`/
                // `options` arguments are validated (a bad tag or an invalid
                // `sensitivity` throws exactly what the constructor throws), and
                // the ordering cannot drift from `Intl.Collator.prototype.compare`
                // (`localeCompare/{throws-same-exceptions-as,returns-same-results-as}
                // -Collator.js`).
                //
                // `that` is ToString'd to a string VALUE and copied out before
                // the Collator's options can run user code.
                let that = self.to_js_str_owned(arg0)?;
                self.charge_native_work(js_recv.as_bytes().len() as u64)?;
                let locales = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                let options = args.get(2).copied().unwrap_or(Value::UNDEFINED);
                // A Collator made of neither has the default options, and
                // nothing can see it made.
                if locales.is_undefined() && options.is_undefined() {
                    let (a, b) = (collation_view(&js_recv), collation_view(&that));
                    self.preflight_native_iteration_work((a.len() + b.len()) as u64)?;
                    let ord = self.collate(&a, &b, super::collate::CollateOptions::DEFAULT)?;
                    return Ok(Some(Value::int(ord as i32)));
                }
                let coll = self.make_intl(crate::vm::native::INTL_COLLATOR, locales, options)?;
                let resolved = self.intl_this(coll, crate::vm::native::INTL_COLLATOR, "compare")?;
                let (a, b) = (collation_view(&js_recv), collation_view(&that));
                let ord = self.collator_compare(resolved, &a, &b)?;
                Ok(Some(Value::int(ord as i32)))
            }
            "normalize" => {
                // Validate the form; engine strings are already normalized for ASCII
                // (full Unicode normalization isn't modelled).
                // ToString(form) runs (and may throw — TypeError for a Symbol, or a
                // propagated toString error) BEFORE the form-name validation, per
                // spec steps 5-7. `display` is infallible and skips toString, so it
                // wrongly turned those into the RangeError below.
                let form = if args.is_empty() || arg0 == Value::UNDEFINED {
                    "NFC".to_string()
                } else {
                    self.to_js_string(arg0)?
                };
                if !matches!(form.as_str(), "NFC" | "NFD" | "NFKC" | "NFKD") {
                    return Err(Thrown::from_static(
                        "RangeError: The normalization form should be one of NFC, NFD, NFKC, NFKD.",
                    ));
                }
                if !js_recv.is_ascii() {
                    self.charge_native_work(js_recv.as_bytes().len() as u64)?;
                }
                if !js_recv.is_wellformed() {
                    // The lossy view shows each lone surrogate as U+FFFD, and
                    // the result kept it. Normalize each well-formed run of the
                    // exact bytes and copy the surrogates through: a surrogate
                    // is a starter with no decomposition, so it blocks
                    // reordering and composition exactly as a run boundary.
                    let bytes = js_recv.as_bytes();
                    let mut out_len = 0usize;
                    for run in wtf8_runs(bytes) {
                        match run {
                            Ok(r) => {
                                for_each_normalized(&form, r, &mut |c| out_len += c.len_utf8())
                            }
                            Err(b) => out_len += b.len(),
                        }
                        if out_len > MAX_STRING_BYTES {
                            return Err(invalid_string_length());
                        }
                    }
                    self.preflight_guest_string_size(out_len)?;
                    let mut out: Vec<u8> = Vec::new();
                    out.try_reserve_exact(out_len)
                        .map_err(|_| Thrown::from_static("RangeError: string allocation failed"))?;
                    for run in wtf8_runs(bytes) {
                        match run {
                            Ok(r) => for_each_normalized(&form, r, &mut |c| {
                                let mut buf = [0u8; 4];
                                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                            }),
                            Err(b) => out.extend_from_slice(b),
                        }
                    }
                    let js = crate::heap::JsStr::from_wtf8(out);
                    return Ok(Some(Value::heap(self.heap.alloc_js(js))));
                }
                use crate::unorm::{nfc, nfd, nfkc, nfkd};
                // ASCII is in every normalization form: no ASCII character has
                // a decomposition or composes, and strings are values, so the
                // receiver is the result.
                if js_recv.is_ascii() {
                    return Ok(Some(Value::heap(idx)));
                }
                // A short receiver is normalized once and admitted after: the
                // longest expansion (a compatibility decomposition, U+FDFA's 18
                // characters from one) keeps the result a small allocation to
                // make before the size check. Longer ones are measured first.
                if s.len() <= CASE_MAP_ONE_PASS_BYTES {
                    let mut out = String::with_capacity(s.len() + (s.len() >> 2));
                    match form.as_str() {
                        "NFC" => extend_chars(&mut out, nfc(s)),
                        "NFD" => extend_chars(&mut out, nfd(s)),
                        "NFKC" => extend_chars(&mut out, nfkc(s)),
                        _ => extend_chars(&mut out, nfkd(s)),
                    }
                    if out == s {
                        return Ok(Some(Value::heap(idx)));
                    }
                    self.preflight_guest_string_size(out.len())?;
                    return Ok(Some(self.alloc_str(out)));
                }
                let out_len = match form.as_str() {
                    "NFC" => checked_char_output_len(nfc(s))?,
                    "NFD" => checked_char_output_len(nfd(s))?,
                    "NFKC" => checked_char_output_len(nfkc(s))?,
                    _ => checked_char_output_len(nfkd(s))?,
                };
                let mut out = self.guest_string_with_capacity(out_len)?;
                match form.as_str() {
                    "NFC" => extend_chars(&mut out, nfc(s)),
                    "NFD" => extend_chars(&mut out, nfd(s)),
                    "NFKC" => extend_chars(&mut out, nfkc(s)),
                    _ => extend_chars(&mut out, nfkd(s)),
                }
                debug_assert_eq!(out.len(), out_len);
                Ok(Some(self.alloc_str(out)))
            }
            // Real well-formedness: the WTF-8 representation tracks lone
            // surrogates, and the flag is computed once at construction (O(1)).
            // `s` is the lossy view — each lone surrogate already replaced with
            // U+FFFD, which is EXACTLY the ToWellFormed result. A well-formed
            // receiver returns itself (identity is unobservable for strings).
            "toWellFormed" => Ok(Some(self.alloc_str(s.to_string()))),
            // String.prototype.valueOf/toString return the string primitive itself
            // (used by a boxed String's valueOf/toString after unwrapping).
            "valueOf" | "toString" => Ok(Some(Value::heap(idx))),
            "padStart" | "padEnd" => {
                let cur = unit_len(&s);
                let t = self.to_integer_strict(arg0)?;
                // Saturating: `t as usize` wraps 2^32 to 0 on a 32-bit host,
                // which returned the string unpadded instead of throwing.
                let target = if t > 0 { usize::try_from(t).unwrap_or(usize::MAX) } else { 0 };
                if cur >= target {
                    return Ok(Some(Value::heap(idx)));
                }
                // ToString(fillString) — a Symbol/abrupt fill throws (after the
                // length early-return above, matching the spec's StringPad order).
                // The filler is taken as a string VALUE (its own lone
                // surrogates, or those of a `toString` result, survive).
                let fill_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                let pad: crate::heap::JsStr = if fill_arg != Value::UNDEFINED {
                    self.to_js_str_owned(fill_arg)?
                } else {
                    crate::heap::JsStr::new(" ".to_string())
                };
                if pad.units() == 0 {
                    return Ok(Some(Value::heap(idx)));
                }
                // The length cap is the first step that builds anything, so it
                // follows the fill's ToString and the empty-fill return, as in
                // StringPad: `"abc".padStart(2 ** 32, "")` is "abc".
                if target > MAX_STRING_UNITS {
                    return Err(Thrown::from_static("RangeError: Invalid string length"));
                }
                // StringPad truncates the repeated filler to (target - cur)
                // UNITS; a truncation that splits an astral filler char keeps
                // the REAL lead half (a 1-unit lone high surrogate).
                let need = target - cur;
                let (whole, tail) = (need / pad.units(), pad.slice_units(0, need % pad.units()));
                // The unit cap above bounds units, not bytes: a 3-byte filler
                // character made one call build up to 3x MAX_STRING_BYTES in an
                // unmetered buffer. Admit the exact size first (an upper bound:
                // a seam that pairs two surrogate halves saves two bytes), and
                // build into that one reservation.
                let total = whole
                    .checked_mul(pad.as_bytes().len())
                    .and_then(|n| n.checked_add(tail.as_bytes().len()))
                    .and_then(|n| n.checked_add(js_recv.as_bytes().len()))
                    .ok_or_else(invalid_string_length)?;
                self.preflight_guest_string_size(total)?;
                let mut out: Vec<u8> = Vec::new();
                out.try_reserve_exact(total)
                    .map_err(|_| Thrown::from_static("RangeError: string allocation failed"))?;
                // Joined as WTF-8: a seam may canonicalize (a filler ending in a
                // high surrogate against a receiver starting with a low one).
                if name == "padEnd" {
                    out.extend_from_slice(js_recv.as_bytes());
                }
                for _ in 0..whole {
                    crate::heap::wtf8_push(&mut out, pad.as_bytes());
                }
                crate::heap::wtf8_push(&mut out, tail.as_bytes());
                if name == "padStart" {
                    crate::heap::wtf8_push(&mut out, js_recv.as_bytes());
                }
                let js = crate::heap::JsStr::from_wtf8(out);
                Ok(Some(Value::heap(self.heap.alloc_js(js))))
            }
            "replace" => {
                let r = self.string_replace_plain(
                    idx,
                    &js_recv,
                    arg0,
                    args.get(1).copied().unwrap_or(Value::UNDEFINED),
                    false,
                )?;
                Ok(Some(r))
            }
            "replaceAll" => {
                let r = self.string_replace_plain(
                    idx,
                    &js_recv,
                    arg0,
                    args.get(1).copied().unwrap_or(Value::UNDEFINED),
                    true,
                )?;
                Ok(Some(r))
            }
            // TransformCase (ECMA-402): CanonicalizeLocaleList first (so a
            // structurally invalid tag is a RangeError), then BestAvailableLocale
            // over "the languages for which the UCD contains language sensitive
            // case mappings" — az, lt, tr. Anything else, including no argument
            // at all, is "und" and takes the locale-independent mapping.
            "toLocaleUpperCase" | "toLocaleLowerCase" => {
                #[cfg(not(feature = "wasm-lite"))]
                let locales = self.canonicalize_locale_list(arg0)?;
                let upper = name == "toLocaleUpperCase";
                #[cfg(feature = "wasm-lite")]
                let lang = None;
                #[cfg(not(feature = "wasm-lite"))]
                let lang = locales
                    .first()
                    .and_then(|t| crate::vm::special_casing::special_casing_language(t));
                // Both mappings size the result exactly and admit it before
                // building, over the EXACT bytes. A case mapping can triple a
                // string (U+0390 uppercases to three code points); building it
                // straight into an unchecked `String` went past
                // MAX_STRING_BYTES and trapped a WebAssembly host, where
                // toUpperCase threw RangeError. Lone surrogates have no mapping
                // and copy through, as in toUpperCase/toLowerCase.
                let bytes = js_recv.as_bytes();
                let out = match lang {
                    // "und": the locale-independent mapping.
                    None => {
                        let mapped_len = case_map_exact_len(bytes, upper)?;
                        self.preflight_guest_string_size(mapped_len)?;
                        case_map_exact(bytes, upper, mapped_len)?
                    }
                    Some(lang) => {
                        let mapped_len = special_case_exact_len(bytes, lang, upper);
                        self.preflight_guest_string_size(mapped_len)?;
                        special_case_exact(bytes, lang, upper, mapped_len)?
                    }
                };
                Ok(Some(Value::heap(self.heap.alloc_js(out))))
            }
            // Annex B HTML wrapper methods (B.2.3): wrap the string in a tag, with
            // the attribute value's `"` escaped to `&quot;`.
            "anchor" | "big" | "blink" | "bold" | "fixed" | "fontcolor" | "fontsize"
            | "italics" | "link" | "small" | "strike" | "sub" | "sup" => {
                let (tag, attr): (&str, Option<&str>) = match name {
                    "anchor" => ("a", Some("name")),
                    "big" => ("big", None),
                    "blink" => ("blink", None),
                    "bold" => ("b", None),
                    "fixed" => ("tt", None),
                    "fontcolor" => ("font", Some("color")),
                    "fontsize" => ("font", Some("size")),
                    "italics" => ("i", None),
                    "link" => ("a", Some("href")),
                    "small" => ("small", None),
                    "strike" => ("strike", None),
                    "sub" => ("sub", None),
                    _ => ("sup", None),
                };
                // The attribute value is ToString(value) (can throw, e.g. a
                // {toString(){throw}}), not the non-throwing display(). Keep it
                // borrowed while quote expansion is streamed into the single
                // admitted output buffer; `replace` + two `format!` temporaries
                // could otherwise multiply a near-limit guest string.
                // Both are WTF-8, so a lone surrogate stays what it is. (Every
                // part ends in ASCII: no two halves meet.)
                let aval = match attr {
                    Some(_) => Some(self.to_wtf8_string(arg0)?),
                    None => None,
                };
                let body = js_recv.as_bytes();
                let mut total = checked_string_output_add(0, 1 + tag.len() + 1)?; // <tag>
                if let (Some(aname), Some(aval)) = (attr, aval.as_deref()) {
                    total = checked_string_output_add(total, 1 + aname.len() + 2)?; // name="
                    total = checked_string_output_add(total, aval.len())?;
                    let quote_growth = aval
                        .iter()
                        .filter(|&&b| b == b'"')
                        .count()
                        .checked_mul("&quot;".len() - 1)
                        .ok_or_else(invalid_string_length)?;
                    total = checked_string_output_add(total, quote_growth)?;
                    total = checked_string_output_add(total, 1)?; // closing quote
                }
                total = checked_string_output_add(total, body.len())?;
                total = checked_string_output_add(total, 2 + tag.len() + 1)?; // </tag>

                let mut out = self.guest_string_with_capacity(total)?.into_bytes();
                out.push(b'<');
                out.extend_from_slice(tag.as_bytes());
                if let (Some(aname), Some(aval)) = (attr, aval.as_deref()) {
                    out.push(b' ');
                    out.extend_from_slice(aname.as_bytes());
                    out.extend_from_slice(b"=\"");
                    for (i, part) in aval.split(|&b| b == b'"').enumerate() {
                        if i != 0 {
                            out.extend_from_slice(b"&quot;");
                        }
                        out.extend_from_slice(part);
                    }
                    out.push(b'"');
                }
                out.push(b'>');
                out.extend_from_slice(body);
                out.extend_from_slice(b"</");
                out.extend_from_slice(tag.as_bytes());
                out.push(b'>');
                debug_assert_eq!(out.len(), total);
                Ok(Some(self.alloc_wtf8_str(out)))
            }
            _ => Ok(None),
        }
    }

    /// Shared no-clone `slice`/`substring` slice builder on unit bounds `[from, to)`.
    fn slice_str_units(&mut self, idx: u32, from: usize, to: usize, len: usize) -> Option<Value> {
        if from >= to {
            return Some(Value::heap(crate::heap::INTERN_EMPTY));
        }
        if from == 0 && to == len {
            return Some(Value::heap(idx));
        }
        let inplace = crate::vm::slice_replace_inplace_enabled();
        let ascii_fast: Option<(usize, usize)> = match self.heap.get(idx) {
            HeapObj::Str(js) if js.is_ascii() => {
                let bytes = js.as_bytes();
                if to <= bytes.len() {
                    let sl = &bytes[from..to];
                    if sl.len() == 1 {
                        return Some(Value::heap(sl[0] as u32));
                    }
                    if inplace {
                        if sl.len() == 2
                            && sl[0].is_ascii_digit()
                            && sl[1].is_ascii_digit()
                        {
                            return Some(Value::heap(
                                crate::heap::INTERN_PAD2_START
                                    + ((sl[0] - b'0') as u32 * 10 + (sl[1] - b'0') as u32),
                            ));
                        }
                        #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
                        if sl.len() <= 8 && self.jit_enabled {
                            if let Some(hit) = self.heap.packed_ascii_hit(sl) {
                                return Some(Value::heap(hit));
                            }
                        }
                    }
                    (sl.len() <= crate::heap::BYTE_POOL_MAX_CAP).then_some((from, to))
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some((a, b)) = ascii_fast {
            let slen = b - a;
            #[cfg(all(not(feature = "safe-sandbox"), jit_native))]
            if inplace && slen > 8 && self.jit_enabled {
                if let Some(id) = self.heap.memo_ascii_piece(idx, a..b) {
                    return Some(Value::heap(id));
                }
            }
            if slen <= crate::heap::STR_INLINE_CAP {
                #[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
                if inplace && !self.packed_slice_lane(slen) {
                    return Some(Value::heap(self.heap.alloc_ascii_piece_settled(idx, a..b)));
                }
                let js = match self.heap.get(idx) {
                    HeapObj::Str(js) => {
                        crate::heap::JsStr::from_ascii_slice(&js.as_bytes()[a..b])
                    }
                    _ => return None,
                };
                return Some(Value::heap(self.heap.alloc_str_settled_packed_ascii(js)));
            }
            self.preflight_guest_string_size(slen).ok()?;
            let mut buf = self.heap.take_byte_buf(b - a);
            if let HeapObj::Str(js) = self.heap.get(idx) {
                buf.extend_from_slice(&js.as_bytes()[a..b]);
            }
            return Some(Value::heap(
                self.heap.alloc_str_settled(crate::heap::JsStr::from_ascii(buf)),
            ));
        }
        // (A refusal is terminal: the caller's own path reports it.)
        self.preflight_guest_string_size(to - from).ok()?;
        #[cfg(not(feature = "safe-sandbox"))]
        if matches!(self.heap.get(idx), HeapObj::Str(js) if !js.is_ascii()) {
            return Some(self.unit_slice_value(idx, from, to));
        }
        let out = match self.heap.get(idx) {
            HeapObj::Str(js) => js.slice_units(from, to),
            _ => return None,
        };
        Some(Value::heap(self.heap.alloc_js(out)))
    }

    /// No-clone `str.split(sep[, lim])` for two flat well-formed strings.
    /// Returns `Ok(None)` when either operand is non-flat/non-well-formed or
    /// `sep` is empty (falling through to the general `split` arm).
    fn split_plain_str_fast(
        &mut self,
        idx: u32,
        sep_idx: u32,
        lim: usize,
    ) -> Result<Option<Value>, Thrown> {
        let alloc_error = || Thrown::from_static("RangeError: Invalid array length");
        // Check receiver & separator without cloning either, recording the
        // first match offset so single-byte splits do not rescan `0..first`.
        let (ascii, hay_len, single_byte_first) =
            match (self.heap.get(idx), self.heap.get(sep_idx)) {
                (HeapObj::Str(hay), HeapObj::Str(sep))
                    if hay.is_wellformed() && sep.is_wellformed() && sep.units() != 0 =>
                {
                    if lim == 0 {
                        return Ok(Some(Value::heap(self.heap.alloc_array_settled(Vec::new()))));
                    }
                    let hb = hay.as_bytes();
                    let sb = sep.as_bytes();
                    if sb.len() == 1 {
                        match memchr::memchr(sb[0], hb) {
                            None => (hay.is_ascii(), hb.len(), None),
                            Some(pos) => (hay.is_ascii(), hb.len(), Some((Some((sb[0], pos)), true))),
                        }
                    } else if Self::find_bytes(hb, sb).is_some() {
                        (hay.is_ascii(), hb.len(), Some((None, true)))
                    } else {
                        (hay.is_ascii(), hb.len(), None)
                    }
                }
                _ => return Ok(None),
            };
        let Some((sb_first, _)) = single_byte_first else {
            self.split_admit(1, hay_len)?;
            let mut parts = self.heap.take_arr_buf(1);
            parts.push(Value::heap(idx));
            return Ok(Some(Value::heap(self.heap.alloc_array_settled(parts))));
        };
        let counted = hay_len > SPLIT_ADMIT_BYTES && self.split_counts_first();
        if counted {
            let count = match (self.heap.get(idx), self.heap.get(sep_idx)) {
                (HeapObj::Str(hay), HeapObj::Str(sep)) => {
                    let s = hay.as_str_wf();
                    let n = sep.as_str_wf();
                    let mut chars = n.chars();
                    match (chars.next(), chars.next()) {
                        (Some(c), None) => s.split(c).take(lim).count(),
                        _ => s.split(n).take(lim).count(),
                    }
                }
                _ => return Ok(None),
            };
            self.split_admit(count, hay_len)?;
        }
        let mut stack_ranges = [(0usize, 0usize); 32];
        let mut stack_len = 0usize;
        let mut heap_ranges: Vec<(usize, usize)> = Vec::new();
        {
            let (HeapObj::Str(hay), HeapObj::Str(sep)) =
                (self.heap.get(idx), self.heap.get(sep_idx))
            else {
                return Ok(None);
            };
            let mut push_range = |a: usize, b: usize| -> Result<(), Thrown> {
                if heap_ranges.is_empty() && stack_len < stack_ranges.len() {
                    stack_ranges[stack_len] = (a, b);
                    stack_len += 1;
                    return Ok(());
                }
                if heap_ranges.is_empty() {
                    heap_ranges
                        .try_reserve(stack_ranges.len() * 2)
                        .map_err(|_| alloc_error())?;
                    heap_ranges.extend_from_slice(&stack_ranges[..stack_len]);
                } else if heap_ranges.len() == heap_ranges.capacity() {
                    heap_ranges
                        .try_reserve(heap_ranges.len().max(16))
                        .map_err(|_| alloc_error())?;
                }
                heap_ranges.push((a, b));
                Ok(())
            };
            if let Some((byte, first)) = sb_first {
                let hb = hay.as_bytes();
                push_range(0, first)?;
                let base = first + 1;
                let mut start = base;
                let mut pushed = 1usize;
                if pushed < lim {
                    for rel in memchr::memchr_iter(byte, &hb[base..]) {
                        let pos = base + rel;
                        push_range(start, pos)?;
                        start = pos + 1;
                        pushed += 1;
                        if pushed == lim {
                            break;
                        }
                    }
                    if pushed < lim {
                        push_range(start, hb.len())?;
                    }
                }
            } else {
                let s = hay.as_str_wf();
                let n = sep.as_str_wf();
                let mut chars = n.chars();
                let single = match (chars.next(), chars.next()) {
                    (Some(c), None) => Some(c),
                    _ => None,
                };
                let base = s.as_ptr() as usize;
                let mut push = |p: &str| -> Result<(), Thrown> {
                    let off = p.as_ptr() as usize - base;
                    push_range(off, off + p.len())
                };
                match single {
                    Some(c) => s.split(c).take(lim).try_for_each(&mut push)?,
                    None => s.split(n).take(lim).try_for_each(&mut push)?,
                }
            }
        }
        let ranges: &[(usize, usize)] = if heap_ranges.is_empty() {
            &stack_ranges[..stack_len]
        } else {
            &heap_ranges
        };
        if !counted {
            self.split_admit(ranges.len(), hay_len)?;
        }
        let count = ranges.len();
        let mut parts: Vec<Value> = if count <= crate::heap::ARR_POOL_MAX_CAP {
            self.heap.take_arr_buf(count)
        } else {
            let mut v = Vec::new();
            v.try_reserve_exact(count).map_err(|_| alloc_error())?;
            v
        };
        let pretenure = count >= SPLIT_PRETENURE_MIN_PARTS;
        if pretenure {
            self.heap.pretenure_begin();
        }
        for &(a, b) in ranges {
            let len = b - a;
            if len == 0 {
                parts.push(Value::heap(crate::heap::INTERN_EMPTY));
            } else if len == 1 {
                let ch = match self.heap.get(idx) {
                    HeapObj::Str(js) => js.as_bytes()[a],
                    _ => 0,
                };
                if ch < 128 {
                    parts.push(Value::heap(ch as u32));
                } else {
                    let mut buf = self.heap.take_byte_buf(1);
                    buf.push(ch);
                    parts.push(Value::heap(
                        self.heap.alloc_str_settled(crate::heap::JsStr::from_wtf8(buf)),
                    ));
                }
            } else if ascii && len <= crate::heap::STR_INLINE_CAP {
                let js = match self.heap.get(idx) {
                    HeapObj::Str(js) => {
                        crate::heap::JsStr::from_ascii_slice(&js.as_bytes()[a..b])
                    }
                    _ => unreachable!(),
                };
                parts.push(Value::heap(self.heap.alloc_str_settled_packed_ascii(js)));
            } else {
                let mut buf = self.heap.take_byte_buf(len);
                if let HeapObj::Str(js) = self.heap.get(idx) {
                    buf.extend_from_slice(&js.as_bytes()[a..b]);
                }
                let js = if ascii {
                    crate::heap::JsStr::from_ascii(buf)
                } else {
                    crate::heap::JsStr::from_wtf8(buf)
                };
                parts.push(Value::heap(self.heap.alloc_str_settled(js)));
            }
        }
        let arr = Value::heap(self.heap.alloc_array_settled(parts));
        if pretenure {
            self.heap.pretenure_end();
        }
        Ok(Some(arr))
    }

    /// `hay.search(ned, at)` for two flat strings, `at` a position clamped at
    /// zero or absent, with the scan of a long receiver charged to the step
    /// budget. `None`, with nothing done, when the needle holds a lone
    /// surrogate.
    #[inline]
    pub(crate) fn search_flat_strings(
        &mut self,
        search: Search,
        hay: u32,
        needle: u32,
        at: Option<usize>,
    ) -> Option<Value> {
        let (HeapObj::Str(h), HeapObj::Str(n)) = (self.heap.get(hay), self.heap.get(needle)) else {
            return None;
        };
        if !n.is_wellformed() {
            return None;
        }
        let (hb, nb) = (h.as_bytes(), n.as_bytes());
        let long = hb.len();
        let to_end = matches!(search, Search::EndsWith | Search::LastIndexOf);
        let from = at.unwrap_or(if to_end { usize::MAX } else { 0 }).min(h.units());
        // In ASCII a unit is a byte. Elsewhere only an answer or a position
        // other than the string's own end needs its units sought.
        let result = if h.is_ascii() || (at.is_none() && !matches!(search, Search::IndexOf | Search::LastIndexOf)) {
            let place = |found: Option<usize>| Value::int(found.map_or(-1, |b| b as i32));
            match search {
                Search::StartsWith => Value::bool(starts_with(&hb[from..], nb)),
                Search::EndsWith => {
                    let head = if at.is_none() { hb } else { &hb[..from] };
                    Value::bool(head.len().checked_sub(nb.len()).is_some_and(|k| same_bytes(&head[k..], nb)))
                }
                Search::Includes => Value::bool(Self::find_bytes(&hb[from..], nb).is_some()),
                Search::IndexOf => place(Self::find_bytes(&hb[from..], nb).map(|b| from + b)),
                Search::LastIndexOf if at.is_none() => place(Self::rfind_bytes(hb, nb)),
                Search::LastIndexOf => Self::search_text(search, h, n, from),
            }
        } else {
            Self::search_text(search, h, n, from)
        };
        if long >= LONG_SCAN_BYTES {
            self.charge_string_search(search, hay, needle, from, result);
        }
        Some(result)
    }

    /// `search` for the well-formed `ned` from unit `pos` of `hay`, which is
    /// no more than its length.
    ///
    /// The needle is searched for in the receiver's own bytes. A lone
    /// surrogate in the receiver is `ED A0..BF xx` in WTF-8, bytes well-formed
    /// UTF-8 never holds, and the needle starts on a lead byte, so a match can
    /// neither start inside one nor cross it: the byte search is the
    /// code-unit search, a U+FFFD in the needle included. Searching a lossy
    /// copy instead cost a copy of the whole receiver on every call, which
    /// made a find-all loop over a string with one lone surrogate quadratic.
    #[inline]
    fn search_text(search: Search, hay: &crate::heap::JsStr, ned: &crate::heap::JsStr, pos: usize) -> Value {
        if ned.units() == 0 {
            return match search {
                Search::IndexOf | Search::LastIndexOf => Value::int(pos as i32),
                _ => Value::TRUE,
            };
        }
        let s = hay.as_bytes();
        let n = ned.as_bytes();
        let is_char_boundary = |i: usize| i >= s.len() || (s[i] & 0xC0) != 0x80;
        let (lo, hi) = hay.unit_byte_bounds(pos);
        match search {
            Search::IndexOf => match Self::find_bytes(&s[hi..], n) {
                Some(b) if hay.is_ascii() => Value::int((hi + b) as i32),
                Some(b) => {
                    // `hi` is unit `pos`, or `pos + 1` when `pos` split a pair.
                    let from = pos + usize::from(lo != hi);
                    let at = from + crate::heap::wtf8_units(&s[hi..hi + b]);
                    hay.note_boundary(at, hi + b);
                    Value::int(at as i32)
                }
                None => Value::int(-1),
            },
            Search::Includes => Value::bool(Self::find_bytes(&s[hi..], n).is_some()),
            // Anchored positions: a start or end between the halves of a
            // pair leaves a lone surrogate at the edge of the spec's
            // substring, which a well-formed needle cannot match.
            Search::StartsWith => Value::bool(lo == hi && s[lo..].starts_with(n)),
            Search::EndsWith => Value::bool(lo == hi && s[..lo].ends_with(n)),
            Search::LastIndexOf => {
                // The last match starting at or before `lo`.
                let mut end = (lo + n.len()).min(s.len());
                while !is_char_boundary(end) {
                    end += 1;
                }
                let found = loop {
                    match Self::rfind_bytes(&s[..end], n) {
                        Some(b) if b <= lo => break Some(b),
                        Some(b) => {
                            end = b + n.len() - 1;
                            while !is_char_boundary(end) {
                                end -= 1;
                            }
                        }
                        None => break None,
                    }
                };
                match found {
                    None => Value::int(-1),
                    Some(b) if hay.is_ascii() => Value::int(b as i32),
                    Some(b) => {
                        // `lo` is unit `pos`, or `pos - 1` inside a pair.
                        let lo_unit = pos - usize::from(lo != hi);
                        let at = lo_unit - crate::heap::wtf8_units(&s[b..lo]);
                        hay.note_boundary(at, b);
                        Value::int(at as i32)
                    }
                }
            }
        }
    }

    /// Charge a method that reads the whole of the flat string `idx`, when it
    /// is long. A spent budget is terminal, so the next instruction reports it.
    #[inline]
    pub(crate) fn charge_text_scan(&mut self, idx: u32) {
        if let HeapObj::Str(js) = self.heap.get(idx) {
            let bytes = js.as_bytes().len();
            if bytes >= LONG_SCAN_BYTES {
                let _ = self.charge_native_work(bytes as u64 / 8);
            }
        }
    }

    /// Charge a search of a long string for what it read: from unit `from` to
    /// the hit, or to the end. A spent budget is terminal, so the next
    /// instruction reports it.
    #[cold]
    #[inline(never)]
    fn charge_string_search(&mut self, search: Search, hay: u32, needle: u32, from: usize, result: Value) {
        #[cfg(feature = "instrument")]
        if self.instr_rec.is_some() {
            let (HeapObj::Str(h), HeapObj::Str(n)) = (self.heap.get(hay), self.heap.get(needle)) else {
                return;
            };
            let hit = result.is_int().then(|| usize::try_from(result.as_int()).ok()).flatten();
            let read = match search {
                Search::IndexOf => hit.unwrap_or(h.units()).saturating_sub(from),
                Search::LastIndexOf => from.saturating_sub(hit.unwrap_or(0)),
                // The answer does not say where, so look again.
                Search::Includes => {
                    let bytes = &h.as_bytes()[h.unit_byte_bounds(from).1..];
                    match result == Value::TRUE {
                        true => Self::find_bytes(bytes, n.as_bytes()).unwrap_or(0),
                        false => bytes.len(),
                    }
                }
                Search::StartsWith | Search::EndsWith => 0,
            };
            let _ = self.charge_native_work(read as u64 / 8);
        }
        #[cfg(not(feature = "instrument"))]
        let _ = (search, hay, needle, from, result);
    }

    /// Byte search shared by `string_search` and the JIT. memmem builds a searcher
    /// (its SIMD prefilter) on every call, which costs more than the scan
    /// itself when the match is near, as in a find-the-next-delimiter loop.
    /// Try a few first-byte hits for short needles. Switch to memmem when
    /// that byte is common, so repeated runs don't call memchr per byte.
    pub(crate) fn find_bytes(h: &[u8], n: &[u8]) -> Option<usize> {
        if let [b] = n {
            return memchr::memchr(*b, h);
        }
        let Some((first, rest)) = n.split_first().filter(|_| n.len() <= SHORT_NEEDLE) else {
            return memchr::memmem::find(h, n);
        };
        let mut from = 0;
        for _ in 0..SHORT_PROBES {
            let at = from + memchr::memchr(*first, &h[from..])?;
            if starts_with(&h[at + 1..], rest) {
                return Some(at);
            }
            from = at + 1;
        }
        memchr::memmem::find(&h[from..], n).map(|at| from + at)
    }

    /// [`Self::find_bytes`]'s `memmem::rfind` twin: the last start of `n` in
    /// `h` (the whole needle within `h`).
    fn rfind_bytes(h: &[u8], n: &[u8]) -> Option<usize> {
        if let [b] = n {
            return memchr::memrchr(*b, h);
        }
        let Some((first, rest)) = n.split_first().filter(|_| n.len() <= SHORT_NEEDLE) else {
            return memchr::memmem::rfind(h, n);
        };
        // Only consider starts with room for the entire needle.
        let mut end = h.len().checked_sub(rest.len())?;
        for _ in 0..SHORT_PROBES {
            let at = memchr::memrchr(*first, &h[..end])?;
            if h[at + 1..].starts_with(rest) {
                return Some(at);
            }
            end = at;
        }
        // A match starting just before end may overlap a rejected start.
        memchr::memmem::rfind(&h[..end + rest.len()], n)
    }

    fn string_search(&mut self, idx: u32, name: &str, args: &[Value]) -> Result<Value, Thrown> {
        let arg0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        if name != "indexOf" && name != "lastIndexOf" && self.is_regexp(arg0)? {
            return Err(Thrown::join3("TypeError: String.prototype.", &*name, " argument must not be a RegExp"));
        }
        // ToString(searchString) before the position coercion (spec order).
        let needle = self.to_str_value(arg0)?;
        let len = self.heap_str_units(idx);
        // The position coercion can run a user `valueOf`, so a needle
        // allocated by the ToString above is rooted across it.
        let roots = self.host_result_roots.len();
        self.host_result_roots.push(needle);
        let pos = self.string_search_position(name, args.get(1).copied(), len);
        self.host_result_roots.truncate(roots);
        let pos = pos?;
        let nidx = needle.heap_index();
        self.heap.flatten(nidx);

        let (hay, ned) = match (self.heap.get(idx), self.heap.get(nidx)) {
            (HeapObj::Str(hay), HeapObj::Str(ned)) => (hay, ned),
            _ => return Ok(Value::UNDEFINED),
        };
        if let Some(search) = Search::named(name).filter(|_| ned.is_wellformed()) {
            let long = hay.as_bytes().len() >= LONG_SCAN_BYTES;
            let result = Self::search_text(search, hay, ned, pos);
            if long {
                self.charge_string_search(search, idx, nidx, pos, result);
            }
            return Ok(result);
        }

        let (hay_len, ned_len, ned_units) = (
            unit_chars_len(hay.as_bytes()),
            unit_chars_len(ned.as_bytes()),
            ned.units(),
        );
        let mut hm = self.string_scratch(hay_len)?;
        let mut nm = self.string_scratch(ned_len)?;
        if let (HeapObj::Str(hay), HeapObj::Str(ned)) = (self.heap.get(idx), self.heap.get(nidx)) {
            unit_chars_into(hay.as_bytes(), &mut hm);
            unit_chars_into(ned.as_bytes(), &mut nm);
        }
        // One char per unit: a unit position is a char index.
        let byte_of = |u: usize| hm.char_indices().nth(u).map_or(hm.len(), |(b, _)| b);
        Ok(match name {
            "indexOf" => {
                let from = byte_of(pos);
                match hm[from..].find(nm.as_str()) {
                    Some(b) => Value::int((pos + hm[from..from + b].chars().count()) as i32),
                    None => Value::int(-1),
                }
            }
            "includes" => Value::bool(hm[byte_of(pos)..].contains(nm.as_str())),
            "startsWith" => Value::bool(hm[byte_of(pos)..].starts_with(nm.as_str())),
            "endsWith" => Value::bool(hm[..byte_of(pos)].ends_with(nm.as_str())),
            _ => {
                let end = byte_of((pos + ned_units).min(len));
                match hm[..end].rfind(nm.as_str()) {
                    Some(b) => Value::int(hm[..b].chars().count() as i32),
                    None => Value::int(-1),
                }
            }
        })
    }

    /// The clamped unit position argument of a [`Self::string_search`]
    /// method: ToIntegerOrInfinity for `indexOf`/`includes`/`startsWith`
    /// (absent is 0), the same for `endsWith` with absent or undefined meaning
    /// the length, and `lastIndexOf`'s ToNumber, where NaN means the length.
    fn string_search_position(
        &mut self,
        name: &str,
        arg: Option<Value>,
        len: usize,
    ) -> Result<usize, Thrown> {
        let len_i = len as i64;
        Ok(match (name, arg) {
            ("endsWith" | "lastIndexOf", None) => len,
            ("endsWith" | "lastIndexOf", Some(v)) if v == Value::UNDEFINED => len,
            ("lastIndexOf", Some(v)) => {
                let n = self.to_number_strict(v)?;
                if n.is_nan() {
                    len
                } else {
                    (n.trunc().max(0.0) as usize).min(len)
                }
            }
            (_, None) => 0,
            (_, Some(v)) => self.to_integer_strict(v)?.clamp(0, len_i) as usize,
        })
    }

    /// An empty scratch `String` with exactly `bytes` reserved: charged to the
    /// instrumented heap budget first and fallibly allocated, so a native
    /// helper's temporary copy of guest text cannot trap the host.
    fn string_scratch(&mut self, bytes: usize) -> Result<String, Thrown> {
        #[cfg(feature = "instrument")]
        self.instrument_preflight_heap_growth(bytes)
            .map_err(|message| Thrown(message.into()))?;
        let mut out = String::new();
        out.try_reserve_exact(bytes)
            .map_err(|_| Thrown::from_static("RangeError: string allocation failed"))?;
        Ok(out)
    }

    /// The part ranges of `recv.split(sep)` for a non-empty separator, at most
    /// `lim` of them: byte ranges of `recv`'s exact bytes (`false`), or unit
    /// ranges (`true`) when the separator can only be matched per code unit
    /// (see [`Self::string_search`] for the two strategies). `s` is `recv`'s
    /// lossy view. Under a size cap or heap ceiling
    /// ([`Self::split_counts_first`]), a receiver past [`SPLIT_ADMIT_BYTES`]
    /// has its parts counted and admitted before the range vector is
    /// allocated.
    fn split_ranges(
        &mut self,
        recv: &crate::heap::JsStr,
        s: &str,
        sep: &crate::heap::JsStr,
        lim: usize,
    ) -> Result<(Vec<(usize, usize)>, bool), Thrown> {
        let alloc_error = || Thrown::from_static("RangeError: Invalid array length");
        if sep.is_wellformed()
            && (recv.is_wellformed() || !bytes_contain_replacement_char(sep.as_bytes()))
        {
            let n = sep.as_str_wf();
            // A one-character separator (the common `split(",")`) searches
            // as a `char`, which is memchr-based.
            let mut chars = n.chars();
            let single = match (chars.next(), chars.next()) {
                (Some(c), None) => Some(c),
                _ => None,
            };
            let mut ranges: Vec<(usize, usize)> = Vec::new();
            let counted = s.len() > SPLIT_ADMIT_BYTES && self.split_counts_first();
            if counted {
                let count = match single {
                    Some(c) => s.split(c).take(lim).count(),
                    None => s.split(n).take(lim).count(),
                };
                self.split_admit(count, s.len())?;
                ranges.try_reserve_exact(count).map_err(|_| alloc_error())?;
            }
            let base = s.as_ptr() as usize;
            let mut push = |p: &str| -> Result<(), Thrown> {
                if ranges.len() == ranges.capacity() {
                    ranges
                        .try_reserve(ranges.len().max(16))
                        .map_err(|_| alloc_error())?;
                }
                let off = p.as_ptr() as usize - base;
                ranges.push((off, off + p.len()));
                Ok(())
            };
            match single {
                Some(c) => s.split(c).take(lim).try_for_each(&mut push)?,
                None => s.split(n).take(lim).try_for_each(&mut push)?,
            }
            if !counted {
                self.split_admit(ranges.len(), s.len())?;
            }
            return Ok((ranges, false));
        }
        let mut hm = self.string_scratch(unit_chars_len(recv.as_bytes()))?;
        let mut nm = self.string_scratch(unit_chars_len(sep.as_bytes()))?;
        unit_chars_into(recv.as_bytes(), &mut hm);
        unit_chars_into(sep.as_bytes(), &mut nm);
        let count = hm.split(nm.as_str()).take(lim).count();
        self.split_admit(count, recv.as_bytes().len())?;
        let mut ranges = Vec::new();
        ranges.try_reserve_exact(count).map_err(|_| alloc_error())?;
        let mut at = 0usize;
        for piece in hm.split(nm.as_str()).take(lim) {
            let end = at + piece.chars().count();
            ranges.push((at, end));
            at = end + sep.units();
        }
        Ok((ranges, true))
    }

    /// Whether a large `split` counts its parts before it collects their
    /// ranges: the hardened profile's dense-array cap and an attached heap
    /// ceiling must refuse a result before even its range vector exists. The
    /// ordinary run collects the ranges in one pass, growing fallibly, and
    /// admits them afterwards.
    fn split_counts_first(&self) -> bool {
        #[cfg(feature = "safe-sandbox")]
        return true;
        #[cfg(all(not(feature = "safe-sandbox"), feature = "instrument"))]
        return self
            .instr_rec
            .as_ref()
            .is_some_and(|rec| rec.heap_limit != usize::MAX);
        #[cfg(all(not(feature = "safe-sandbox"), not(feature = "instrument")))]
        return false;
    }

    /// Admit a split result of `parts` strings holding at most `bytes` of
    /// text: the hardened profile's dense-array cap, the native iteration
    /// bound, and the heap budget for the parts, their slots and the result
    /// array.
    fn split_admit(&mut self, parts: usize, bytes: usize) -> Result<(), Thrown> {
        #[cfg(feature = "safe-sandbox")]
        if parts > MAX_DENSE_ARRAY_LEN {
            return Err(Thrown::from_static("RangeError: Invalid array length"));
        }
        self.preflight_native_iteration_work(parts as u64)?;
        #[cfg(feature = "instrument")]
        {
            let per_part = std::mem::size_of::<HeapObj>()
                + std::mem::size_of::<Value>()
                + std::mem::size_of::<(usize, usize)>();
            self.instrument_preflight_heap_growth(
                parts.saturating_mul(per_part).saturating_add(bytes),
            )
            .map_err(|message| Thrown(message.into()))?;
        }
        #[cfg(not(feature = "instrument"))]
        let _ = bytes;
        Ok(())
    }

    /// Fast value-returning wrapper over `string_from_char_codes`: empty and
    /// single-ASCII calls return pre-interned strings with zero allocation.
    #[inline]
    pub(crate) fn string_from_char_codes_val(
        &mut self,
        args: &[Value],
    ) -> Result<Value, Thrown> {
        if args.is_empty() {
            self.preflight_native_iteration_work(0)?;
            return Ok(Value::heap(crate::heap::INTERN_EMPTY));
        }
        if args.len() == 1 {
            self.preflight_native_iteration_work(1)?;
            let u = if args[0].is_int() {
                args[0].as_int() as u16
            } else {
                crate::vm::helpers_num2::to_uint32(self.to_number_strict(args[0])?) as u16
            };
            if u < 128 {
                return Ok(Value::heap(u as u32));
            }
            self.preflight_guest_string_size(3)?;
            let mut out = Vec::with_capacity(3);
            crate::heap::wtf8_push_cp(&mut out, u as u32);
            return Ok(Value::heap(self.heap.alloc_js(crate::heap::JsStr::from_wtf8(out))));
        }
        let js = self.string_from_char_codes(args)?;
        Ok(Value::heap(self.heap.alloc_js(js)))
    }

    /// `String.fromCharCode(...codes)`: each arg is ToUint16(ToNumber) — strict
    /// ToNumber (ToPrimitive-aware, BigInt/Symbol → TypeError, a throwing valueOf
    /// propagates), coerced in argument order. The result is built as WTF-8:
    /// `wtf8_push_cp` combines ADJACENT (high, low) surrogate halves into the
    /// astral scalar they encode (canonical form), and a LONE half is stored
    /// as a real lone surrogate.
    pub(crate) fn string_from_char_codes(
        &mut self,
        args: &[Value],
    ) -> Result<crate::heap::JsStr, Thrown> {
        self.preflight_native_iteration_work(args.len() as u64)?;
        // One UTF-16 code unit needs at most three WTF-8 bytes. Reserve that
        // admitted worst case once so a large argument vector cannot drive
        // geometric, infallible growth inside this single native instruction.
        let capacity = args
            .len()
            .checked_mul(3)
            .filter(|&n| n <= MAX_STRING_BYTES)
            .ok_or_else(invalid_string_length)?;
        self.preflight_guest_string_size(capacity)?;
        let mut out: Vec<u8> = Vec::new();
        out.try_reserve_exact(capacity)
            .map_err(|_| Thrown::from_static("RangeError: string allocation failed"))?;
        for &v in args {
            let u = crate::vm::helpers_num2::to_uint32(self.to_number_strict(v)?) as u16;
            crate::heap::wtf8_push_cp(&mut out, u as u32);
        }
        Ok(crate::heap::JsStr::from_wtf8(out))
    }

    /// Single-argument `String.fromCodePoint(v)` fast helper (zero `Vec<Value>`
    /// allocation and zero heap allocation for ASCII code points `0..128`).
    #[inline]
    pub(crate) fn string_from_code_point_1(&mut self, v: Value) -> Result<Value, Thrown> {
        self.preflight_native_iteration_work(1)?;
        let cp = if v.is_int() {
            let i = v.as_int();
            if !(0..=0x10FFFF).contains(&i) {
                return Err(err_invalid_code_point(i as f64));
            }
            i as u32
        } else {
            let n = self.to_number_strict(v)?;
            if !n.is_finite() || n < 0.0 || n > 0x10FFFF as f64 || n.fract() != 0.0 {
                return Err(err_invalid_code_point(n));
            }
            n as u32
        };
        if cp < 128 {
            Ok(Value::heap(cp))
        } else {
            self.preflight_guest_string_size(4)?;
            let mut out = Vec::with_capacity(4);
            crate::heap::wtf8_push_cp(&mut out, cp);
            Ok(Value::heap(self.heap.alloc_js(crate::heap::JsStr::from_wtf8(out))))
        }
    }

    /// `String.fromCodePoint(...codes)` shared by `STR_FROM_CODE_POINT` and
    /// `Instr::StaticFn(StringFromCodePoint)`.
    pub(crate) fn string_from_code_points_val(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        if args.is_empty() {
            self.preflight_native_iteration_work(0)?;
            Ok(Value::heap(crate::heap::INTERN_EMPTY))
        } else if args.len() == 1 {
            self.string_from_code_point_1(args[0])
        } else {
            self.preflight_native_iteration_work(args.len() as u64)?;
            let capacity = args
                .len()
                .checked_mul(4)
                .filter(|&n| n <= MAX_STRING_BYTES)
                .ok_or_else(invalid_string_length)?;
            self.preflight_guest_string_size(capacity)?;
            let mut out: Vec<u8> = Vec::new();
            out.try_reserve_exact(capacity)
                .map_err(|_| Thrown::from_static("RangeError: string allocation failed"))?;
            for &v in args {
                let n = self.to_number_strict(v)?;
                if !n.is_finite() || n < 0.0 || n > 0x10FFFF as f64 || n.fract() != 0.0 {
                    return Err(err_invalid_code_point(n));
                }
                crate::heap::wtf8_push_cp(&mut out, n as u32);
            }
            let js = crate::heap::JsStr::from_wtf8(out);
            Ok(Value::heap(self.heap.alloc_js(js)))
        }
    }

    /// String.prototype.replace / replaceAll with a NON-regexp searchValue.
    /// `s_idx` is the receiver string's heap index and `recv` the caller's copy
    /// of its content; `all` selects replaceAll.
    /// Delegates to a custom `searchValue[Symbol.replace]` if present, else does a
    /// plain substring replacement with full GetSubstitution ($-pattern) support
    /// and functional replacers.
    /// `replace` (`all` false) or `replaceAll` of the string `idx` when the
    /// search value and the replacement are both primitive, well-formed
    /// strings, the search value is not empty and the replacement names no
    /// `$` pattern: the matches are found and the result built in place,
    /// with its exact length checked against the string cap first. `None`
    /// for anything else (the general path then runs from the start; nothing
    /// observable has happened). No match gives back the receiver itself.
    fn replace_plain_strings_fast(
        &mut self,
        idx: u32,
        search_v: Value,
        repl_v: Value,
        all: bool,
    ) -> Result<Option<Value>, Thrown> {
        if !search_v.is_heap() || !repl_v.is_heap() {
            return Ok(None);
        }
        self.charge_text_scan(idx);
        let (first, count, total, ascii) = {
            let (HeapObj::Str(hay), HeapObj::Str(needle), HeapObj::Str(rep)) = (
                self.heap.get(idx),
                self.heap.get(search_v.heap_index()),
                self.heap.get(repl_v.heap_index()),
            ) else {
                return Ok(None);
            };
            if !hay.is_wellformed() || !needle.is_wellformed() || !rep.is_wellformed() {
                return Ok(None);
            }
            let ascii = hay.is_ascii() && rep.is_ascii();
            let (hay, needle, rep) = (hay.as_bytes(), needle.as_bytes(), rep.as_bytes());
            if needle.is_empty() || rep.contains(&b'$') {
                return Ok(None);
            }
            let Some(first) = Self::find_bytes(hay, needle) else {
                return Ok(Some(Value::heap(idx)));
            };
            // Keep only the first offset. Dense replaceAll inputs can have
            // one match per byte, so count the rest without a positions Vec.
            let count = if all {
                1 + memchr::memmem::find_iter(&hay[first + needle.len()..], needle).count()
            } else {
                1
            };
            // The result's exact length: each match trades the needle for the
            // replacement (well-formed UTF-8 pieces join without a seam).
            let total = (hay.len() - count * needle.len())
                .checked_add(count.checked_mul(rep.len()).ok_or_else(invalid_string_length)?)
                .ok_or_else(invalid_string_length)?;
            (first, count, total, ascii)
        };
        self.preflight_guest_string_size(total)?;
        let out = {
            let (HeapObj::Str(hay), HeapObj::Str(needle), HeapObj::Str(rep)) = (
                self.heap.get(idx),
                self.heap.get(search_v.heap_index()),
                self.heap.get(repl_v.heap_index()),
            ) else {
                return Ok(None);
            };
            let (hay, needle, rep) = (hay.as_bytes(), needle.as_bytes(), rep.as_bytes());
            let mut out: Vec<u8> = Vec::new();
            out.try_reserve_exact(total)
                .map_err(|_| Thrown::from_static("RangeError: string allocation failed"))?;
            out.extend_from_slice(&hay[..first]);
            out.extend_from_slice(rep);
            let tail = &hay[first + needle.len()..];
            let mut last = 0;
            if count > 1 {
                for pos in memchr::memmem::find_iter(tail, needle) {
                    out.extend_from_slice(&tail[last..pos]);
                    out.extend_from_slice(rep);
                    last = pos + needle.len();
                }
            }
            out.extend_from_slice(&tail[last..]);
            out
        };
        let js = if ascii {
            crate::heap::JsStr::from_ascii(out)
        } else {
            crate::heap::JsStr::from_wtf8(out)
        };
        Ok(Some(Value::heap(self.heap.alloc_js(js))))
    }

    pub(crate) fn string_replace_plain(
        &mut self,
        s_idx: u32,
        recv: &crate::heap::JsStr,
        search_v: Value,
        repl_v: Value,
        all: bool,
    ) -> Result<Value, Thrown> {
        // replaceAll step 2.b: when searchValue is a RegExp (IsRegExp — reads its
        // @@match, propagating an abrupt), it must be global — `Get(searchValue,
        // "flags")` (propagating an abrupt getter) must be object-coercible (a null/
        // undefined `flags` is a TypeError) and `ToString(flags)` must contain "g".
        // All of this BEFORE the @@replace delegation and before any ToString of the
        // receiver/searchValue. String.prototype.replace has no such restriction.
        self.charge_text_scan(s_idx);
        if all
            && search_v != Value::UNDEFINED
            && search_v != Value::NULL
            && self.is_regexp(search_v)?
        {
            let flags = self.get_prop(search_v, "flags")?;
            if flags == Value::UNDEFINED || flags == Value::NULL {
                return Err(Thrown::from_static(
                    "TypeError: String.prototype.replaceAll called with a RegExp whose flags is not coercible",
                ));
            }
            let fs = self.to_js_string(flags)?;
            if !fs.contains('g') {
                return Err(Thrown::from_static(
                    "TypeError: replaceAll must be called with a global RegExp",
                ));
            }
        }
        // If searchValue is an OBJECT with a @@replace method, defer to it
        // (GetMethod: a present-but-not-callable @@replace is a TypeError; null/
        // undefined falls through). The `is_object_value` guard matters: per spec the
        // `@@replace` property is only accessed when searchValue is an Object, so a
        // primitive searchValue (a number/string/boolean) must NOT trigger a
        // `Number.prototype[@@replace]` getter etc.
        if self.is_object_value(search_v) {
            let m = self.get_prop(search_v, "@@replace")?;
            if m != Value::UNDEFINED && m != Value::NULL {
                if !self.is_callable(m) {
                    return Err(Thrown::from_static(
                        "TypeError: searchValue[Symbol.replace] is not a function",
                    ));
                }
                let sval = Value::heap(s_idx);
                return self.call_value(m, search_v, &[sval, repl_v]);
            }
        }
        // ToString(searchValue), then ToString(replaceValue) unless it is
        // callable, each as the exact string VALUE. The lossy `String` form
        // made a lone-surrogate needle match a real U+FFFD and dropped the
        // surrogates of a replacement. Both are copied out of the heap, as the
        // receiver is, so a functional replacer cannot disturb them.
        let search = self.to_js_str_owned(search_v)?;
        let functional = self.is_callable(repl_v);
        let tmpl = if functional {
            crate::heap::JsStr::new(String::new())
        } else {
            self.to_js_str_owned(repl_v)?
        };
        let bytes = recv.as_bytes();
        let tmpl = tmpl.as_bytes();
        let len = recv.units();
        // `` $` `` and `$'` copy the text around a match; it is sliced only
        // when the template names one of them.
        let context = !functional && tmpl.windows(2).any(|w| w == b"$`" || w == b"$'");
        let empty = crate::heap::JsStr::new(String::new());
        let mut out: Vec<u8> = Vec::new();
        let mut any = false;
        if search.units() == 0 {
            // An empty searchValue matches at position 0 (replace), or at every
            // UNIT boundary including the end (replaceAll), so also between the
            // halves of a surrogate pair, which stay apart unless the
            // replacement between them is empty.
            let ends = if all { len } else { 0 };
            let mut units = recv.units_iter();
            for p in 0..=ends {
                let (pre, post) = if context {
                    (recv.slice_units(0, p), recv.slice_units(p, len))
                } else {
                    (empty.clone(), empty.clone())
                };
                self.append_plain_replacement(
                    &mut out,
                    s_idx,
                    repl_v,
                    functional,
                    tmpl,
                    &[],
                    p,
                    pre.as_bytes(),
                    post.as_bytes(),
                )?;
                if p < ends {
                    if let Some(u) = units.next() {
                        self.append_guest_unit(&mut out, u)?;
                    }
                }
            }
            if !all {
                self.append_guest_wtf8(&mut out, bytes)?;
            }
            any = true;
        } else if search.is_wellformed()
            && (recv.is_wellformed() || !bytes_contain_replacement_char(search.as_bytes()))
        {
            // The receiver's lossy view differs from its content only where a
            // lone surrogate reads as U+FFFD, which this needle cannot match,
            // and it is byte-for-byte aligned with the content, so its match
            // offsets slice the exact bytes. Matches are non-overlapping.
            let s = recv.as_str_lossy();
            let needle = search.as_str_wf();
            let ascii = recv.is_ascii();
            // The replacer's position argument is a UNIT position, counted
            // forward from the previous match rather than from byte 0.
            let (mut last, mut counted, mut units) = (0usize, 0usize, 0usize);
            while let Some(off) = s[last..].find(needle) {
                let pos = last + off;
                any = true;
                self.append_guest_wtf8(&mut out, &bytes[last..pos])?;
                let position = if ascii {
                    pos
                } else {
                    units += crate::heap::wtf8_units(&bytes[counted..pos]);
                    counted = pos;
                    units
                };
                let end = pos + needle.len();
                let (pre, post): (&[u8], &[u8]) = if context {
                    (&bytes[..pos], &bytes[end..])
                } else {
                    (&[], &[])
                };
                self.append_plain_replacement(
                    &mut out,
                    s_idx,
                    repl_v,
                    functional,
                    tmpl,
                    search.as_bytes(),
                    position,
                    pre,
                    post,
                )?;
                last = end;
                if !all {
                    break;
                }
            }
            if any {
                self.append_guest_wtf8(&mut out, &bytes[last..])?;
            }
        } else {
            // A lone-surrogate needle (or a U+FFFD one against a receiver
            // whose lossy view has substitutes) is matched per UTF-16 code
            // unit, where it can also match half of a pair: both sides map to
            // one `char` per unit (see `string_search`), so a char index is a
            // unit position.
            let mut hm = self.string_scratch(unit_chars_len(bytes))?;
            let mut nm = self.string_scratch(unit_chars_len(search.as_bytes()))?;
            unit_chars_into(bytes, &mut hm);
            unit_chars_into(search.as_bytes(), &mut nm);
            let n_units = search.units();
            let (mut last, mut at_byte, mut at_unit) = (0usize, 0usize, 0usize);
            for (b, _) in hm.match_indices(nm.as_str()) {
                at_unit += hm[at_byte..b].chars().count();
                at_byte = b;
                let pos = at_unit;
                any = true;
                let gap = recv.slice_units(last, pos);
                self.append_guest_wtf8(&mut out, gap.as_bytes())?;
                let (pre, post) = if context {
                    (
                        recv.slice_units(0, pos),
                        recv.slice_units(pos + n_units, len),
                    )
                } else {
                    (empty.clone(), empty.clone())
                };
                self.append_plain_replacement(
                    &mut out,
                    s_idx,
                    repl_v,
                    functional,
                    tmpl,
                    search.as_bytes(),
                    pos,
                    pre.as_bytes(),
                    post.as_bytes(),
                )?;
                last = pos + n_units;
                if !all {
                    break;
                }
            }
            if any {
                let tail = recv.slice_units(last, len);
                self.append_guest_wtf8(&mut out, tail.as_bytes())?;
            }
        }
        if !any {
            // No match: the receiver itself (strings are immutable, so the
            // same value is indistinguishable from a copy).
            return Ok(Value::heap(s_idx));
        }
        Ok(Value::heap(
            self.heap.alloc_js(crate::heap::JsStr::from_wtf8(out)),
        ))
    }

    /// Append the replacement for one match of a plain `replace`/`replaceAll`:
    /// the functional replacer's result, ToString'd exactly, or
    /// GetSubstitution of the template. A string search has no captures and
    /// no groups object, so only `$$`, `$&`, `` $` `` and `$'` are special and
    /// `$n`/`$<` stay literal. The template is scanned as WTF-8 bytes, which is
    /// exact: `$` and the four selectors are ASCII, and no byte of a
    /// multi-byte sequence is.
    #[allow(clippy::too_many_arguments)]
    fn append_plain_replacement(
        &mut self,
        out: &mut Vec<u8>,
        s_idx: u32,
        repl_v: Value,
        functional: bool,
        tmpl: &[u8],
        matched: &[u8],
        position: usize,
        pre: &[u8],
        post: &[u8],
    ) -> Result<(), Thrown> {
        if functional {
            let m = self
                .heap
                .alloc_js(crate::heap::JsStr::from_wtf8(matched.to_vec()));
            // The third callback argument is the original receiver string.
            // Reuse its immutable heap value: cloning a near-limit source
            // once per match made replaceAll's native loop an unchecked
            // O(matches * source_len) allocator despite an O(1) alias being
            // semantically identical.
            let argv = [
                Value::heap(m),
                Value::num(position as f64),
                Value::heap(s_idx),
            ];
            let r = self.call_value(repl_v, Value::UNDEFINED, &argv)?;
            let r = self.to_str_value(r)?;
            let exact = self
                .heap
                .str_wtf8_cow(r.heap_index())
                .map(|c| c.into_owned())
                .unwrap_or_default();
            return self.append_guest_wtf8(out, &exact);
        }
        let (mut literal, mut i) = (0usize, 0usize);
        while i + 1 < tmpl.len() {
            let piece: Option<&[u8]> = if tmpl[i] == b'$' {
                match tmpl[i + 1] {
                    b'$' => Some(b"$"),
                    b'&' => Some(matched),
                    b'`' => Some(pre),
                    b'\'' => Some(post),
                    _ => None,
                }
            } else {
                None
            };
            match piece {
                Some(piece) => {
                    self.append_guest_wtf8(out, &tmpl[literal..i])?;
                    self.append_guest_wtf8(out, piece)?;
                    i += 2;
                    literal = i;
                }
                None => i += 1,
            }
        }
        self.append_guest_wtf8(out, &tmpl[literal..])
    }

    /// `append_guest_string` for a WTF-8 buffer: the total is admitted against
    /// MAX_STRING_BYTES and the heap budget, the buffer grows fallibly, and the
    /// segment joins with `wtf8_push`, so surrogate halves meeting at the seam
    /// pair up as they do in the UTF-16 string they spell.
    pub(crate) fn append_guest_wtf8(
        &mut self,
        out: &mut Vec<u8>,
        seg: &[u8],
    ) -> Result<(), Thrown> {
        if seg.is_empty() {
            return Ok(());
        }
        let total = out
            .len()
            .checked_add(seg.len())
            .filter(|&n| n <= MAX_STRING_BYTES)
            .ok_or_else(invalid_string_length)?;
        #[cfg(feature = "instrument")]
        self.instrument_preflight_builder_growth(total, seg.len())
            .map_err(|message| Thrown(message.into()))?;
        #[cfg(not(feature = "instrument"))]
        let _ = total;
        if !crate::heap::text_fits(out, seg.len(), self.heap.string_room(0)) {
            return Err(self.string_too_long());
        }
        crate::heap::wtf8_push(out, seg);
        Ok(())
    }

    /// Append one UTF-16 code unit to a WTF-8 buffer, as [`Self::append_guest_wtf8`].
    fn append_guest_unit(&mut self, out: &mut Vec<u8>, unit: u16) -> Result<(), Thrown> {
        // Generalized UTF-8 of one BMP code point (a surrogate included).
        let u = unit as u32;
        let (buf, n) = match u {
            0..=0x7F => ([u as u8, 0, 0], 1),
            0x80..=0x7FF => ([0xC0 | (u >> 6) as u8, 0x80 | (u & 0x3F) as u8, 0], 2),
            _ => (
                [
                    0xE0 | (u >> 12) as u8,
                    0x80 | ((u >> 6) & 0x3F) as u8,
                    0x80 | (u & 0x3F) as u8,
                ],
                3,
            ),
        };
        self.append_guest_wtf8(out, &buf[..n])
    }

    /// ToString(`v`) as an owned copy of the exact string (lone surrogates
    /// kept), safe to hold across user code.
    pub(crate) fn to_js_str_owned(&mut self, v: Value) -> Result<crate::heap::JsStr, Thrown> {
        let sv = self.to_str_value(v)?;
        self.heap.flatten(sv.heap_index());
        Ok(match self.heap.get(sv.heap_index()) {
            HeapObj::Str(js) => js.clone(),
            _ => crate::heap::JsStr::new(String::new()),
        })
    }
}

pub(super) fn invalid_string_length() -> Thrown {
    Thrown::from_static("RangeError: Invalid string length")
}

/// `i`'s decimal text (ToString of an Int), right-aligned in `buf`, and its
/// length: `i32::MIN` takes all 11 bytes.
#[inline]
pub(crate) fn fmt_i32_into(i: i32, buf: &mut [u8; 11]) -> usize {
    let mut u = (i as i64).unsigned_abs();
    let mut p = buf.len();
    loop {
        p -= 1;
        buf[p] = b'0' + (u % 10) as u8;
        u /= 10;
        if u == 0 {
            break;
        }
    }
    if i < 0 {
        p -= 1;
        buf[p] = b'-';
    }
    buf.len() - p
}

/// A `split` receiver at most this long never takes the counting pass: its
/// result is bounded by its length and admitted after the ranges are found.
const SPLIT_ADMIT_BYTES: usize = 4096;

/// A receiver this long has its searches charged to the step budget.
const LONG_SCAN_BYTES: usize = 32 * 1024;

/// `h.starts_with(n)`, for a needle that is mostly short.
#[inline(always)]
fn starts_with(h: &[u8], n: &[u8]) -> bool {
    h.get(..n.len()).is_some_and(|head| same_bytes(head, n))
}

/// The String methods that look for one string in another.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Search {
    IndexOf,
    LastIndexOf,
    Includes,
    StartsWith,
    EndsWith,
}

impl Search {
    pub(crate) fn named(name: &str) -> Option<Search> {
        Some(match name {
            "indexOf" => Search::IndexOf,
            "lastIndexOf" => Search::LastIndexOf,
            "includes" => Search::Includes,
            "startsWith" => Search::StartsWith,
            "endsWith" => Search::EndsWith,
            _ => return None,
        })
    }

    /// By the method's place in `builtins::str_memo_id`.
    #[cfg(jit_native)]
    #[inline(always)]
    pub(crate) fn by_memo(memo: u8) -> Option<Search> {
        Some(match memo {
            2 => Search::IndexOf,
            8 => Search::Includes,
            9 => Search::StartsWith,
            10 => Search::EndsWith,
            15 => Search::LastIndexOf,
            _ => return None,
        })
    }
}

/// The position of a search's arguments: `Some(None)` when it has none, and
/// `None` when it is one the general search has to convert.
#[inline(always)]
pub(crate) fn search_position(args: &[Value]) -> Option<Option<usize>> {
    match args {
        [_] => Some(None),
        [_, at] if at.is_int() => Some(Some(at.as_int().max(0) as usize)),
        [_, Value::UNDEFINED] => Some(None),
        _ => None,
    }
}

/// Limit the size and number of comparisons before building a searcher.
const SHORT_NEEDLE: usize = 8;
const SHORT_PROBES: usize = 4;

/// Whether WTF-8 `bytes` hold a U+FFFD. A needle without one can be searched
/// for in a receiver's LOSSY view exactly: the view differs from the content
/// only where a lone surrogate reads as U+FFFD.
fn bytes_contain_replacement_char(bytes: &[u8]) -> bool {
    bytes.windows(3).any(|w| w == [0xEF, 0xBF, 0xBD])
}

/// UTF-8 length of [`unit_chars_into`]'s output for `bytes`.
fn unit_chars_len(bytes: &[u8]) -> usize {
    if bytes.is_ascii() {
        return bytes.len();
    }
    crate::heap::wtf8_units_iter(bytes)
        .map(|u| match u {
            0..=0x7F => 1,
            0x80..=0x7FF => 2,
            0xD800..=0xDFFF => 4,
            _ => 3,
        })
        .sum()
}

/// Append one `char` per UTF-16 code unit of WTF-8 `bytes`: each non-surrogate
/// unit as itself, and each surrogate (lone, or a half of an astral pair) as
/// U+F0000 plus its offset from U+D800. No other unit produces that
/// supplementary private-use range, so `str` search over two mapped strings is
/// exactly the spec's code-unit search, and a char index is a unit position.
fn unit_chars_into(bytes: &[u8], out: &mut String) {
    if bytes.is_ascii() {
        // ASCII is valid UTF-8 and maps to itself.
        out.push_str(std::str::from_utf8(bytes).unwrap_or_default());
        return;
    }
    for u in crate::heap::wtf8_units_iter(bytes) {
        let cp = match u {
            0xD800..=0xDFFF => 0xF0000 + (u as u32 - 0xD800),
            _ => u as u32,
        };
        out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
    }
}

fn checked_string_output_add(current: usize, additional: usize) -> Result<usize, Thrown> {
    current
        .checked_add(additional)
        .filter(|&total| total <= MAX_STRING_BYTES)
        .ok_or_else(invalid_string_length)
}

fn checked_char_output_len(iter: impl Iterator<Item = char>) -> Result<usize, Thrown> {
    let mut total = 0usize;
    for c in iter {
        total = checked_string_output_add(total, c.len_utf8())?;
    }
    Ok(total)
}

fn extend_chars(out: &mut String, iter: impl Iterator<Item = char>) {
    for c in iter {
        out.push(c);
    }
}

/// Receivers whose case mapping is built in one pass and admitted after:
/// well-formed (no lone surrogate to copy through) and short enough that
/// the result, at most three times the bytes (U+0390 uppercases to three
/// code points), is a small allocation to make before the size check. The
/// rest are measured exactly first ([`case_map_exact_len`]), which mapped
/// every character twice.
const CASE_MAP_ONE_PASS_BYTES: usize = 64 * 1024;

/// The largest result the no-clone `padStart`/`padEnd`/`repeat` arms of
/// `string_method` build; longer ones, and their size checks, take the
/// general path.
const SHORT_STRING_BUILD_BYTES: usize = 4096;

fn case_map_one_pass(s: &crate::heap::JsStr) -> bool {
    s.is_wellformed() && !s.is_ascii() && s.as_bytes().len() <= CASE_MAP_ONE_PASS_BYTES
}

/// `toUpperCase`/`toLowerCase` over the receiver's EXACT WTF-8 bytes. The
/// lossy `&str` view decays each lone surrogate to U+FFFD, but case mapping is
/// per UTF-16 code unit: a lone surrogate has no mapping and must survive
/// unchanged (staging/sm/String/string-upper-lower-mapping.js). Each maximal
/// well-formed segment maps through Rust's Unicode tables (which include the
/// locale-independent context rules — final sigma needs the whole segment, so
/// per-char mapping would be wrong); a surrogate's WTF-8 bytes copy through
/// verbatim. A surrogate is neither cased nor case-ignorable, so it breaks the
/// UCD context exactly where the segments break.
fn case_map_exact_len(bytes: &[u8], upper: bool) -> Result<usize, Thrown> {
    // ASCII maps within ASCII, one byte for one.
    if bytes.is_ascii() {
        return Ok(bytes.len());
    }
    let mut total = 0usize;
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                for c in s.chars() {
                    // The contextual final sigma has the same UTF-8 width as
                    // the ordinary sigma counted here.
                    let mapped_len = crate::vm::special_casing::mapped_len(c, upper);
                    total = checked_string_output_add(total, mapped_len)?;
                }
                break;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                let s = std::str::from_utf8(&rest[..valid]).unwrap();
                for c in s.chars() {
                    let mapped_len = crate::vm::special_casing::mapped_len(c, upper);
                    total = checked_string_output_add(total, mapped_len)?;
                }
                let skip = e.error_len().unwrap_or(rest.len() - valid);
                total = checked_string_output_add(total, skip)?;
                rest = &rest[valid + skip..];
            }
        }
    }
    Ok(total)
}

fn case_map_exact(
    bytes: &[u8],
    upper: bool,
    mapped_len: usize,
) -> Result<crate::heap::JsStr, Thrown> {
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(mapped_len)
        .map_err(|_| Thrown::from_static("RangeError: string allocation failed"))?;
    if bytes.is_ascii() && bytes.len() == mapped_len {
        out.extend(bytes.iter().map(|b| {
            if upper {
                b.to_ascii_uppercase()
            } else {
                b.to_ascii_lowercase()
            }
        }));
        return Ok(crate::heap::JsStr::from_wtf8(out));
    }
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                let mapped = if upper {
                    crate::vm::special_casing::str_to_uppercase(s)
                } else {
                    crate::vm::special_casing::str_to_lowercase(s)
                };
                if out
                    .len()
                    .checked_add(mapped.len())
                    .filter(|&total| total <= mapped_len)
                    .is_none()
                {
                    return Err(invalid_string_length());
                }
                out.extend_from_slice(mapped.as_bytes());
                break;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                // The valid prefix is UTF-8 by construction.
                let s = std::str::from_utf8(&rest[..valid]).unwrap();
                let mapped = if upper {
                    crate::vm::special_casing::str_to_uppercase(s)
                } else {
                    crate::vm::special_casing::str_to_lowercase(s)
                };
                if out
                    .len()
                    .checked_add(mapped.len())
                    .filter(|&total| total <= mapped_len)
                    .is_none()
                {
                    return Err(invalid_string_length());
                }
                out.extend_from_slice(mapped.as_bytes());
                // Copy the invalid (lone-surrogate) bytes verbatim and resume.
                let skip = e.error_len().unwrap_or(rest.len() - valid);
                if out
                    .len()
                    .checked_add(skip)
                    .filter(|&total| total <= mapped_len)
                    .is_none()
                {
                    return Err(invalid_string_length());
                }
                out.extend_from_slice(&rest[valid..valid + skip]);
                rest = &rest[valid + skip..];
            }
        }
    }
    if out.len() != mapped_len {
        return Err(invalid_string_length());
    }
    Ok(crate::heap::JsStr::from_wtf8(out))
}

/// WTF-8 `bytes` as its maximal well-formed runs (`Ok`) and the lone-surrogate
/// bytes between them (`Err`), in order. A lone surrogate is neither cased nor
/// case-ignorable, has combining class 0 and no decomposition, so a
/// per-character context (final sigma, `After_I`, `More_Above`, normalization
/// blocking) ends at it exactly as it ends at a run boundary.
fn wtf8_runs(bytes: &[u8]) -> impl Iterator<Item = Result<&str, &[u8]>> {
    let mut rest = bytes;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let (run, tail) = match std::str::from_utf8(rest) {
            Ok(s) => (Ok(s), &rest[rest.len()..]),
            Err(e) if e.valid_up_to() > 0 => {
                let (head, tail) = rest.split_at(e.valid_up_to());
                // The valid prefix is UTF-8 by construction.
                (Ok(std::str::from_utf8(head).unwrap_or_default()), tail)
            }
            Err(e) => {
                let (bad, tail) = rest.split_at(e.error_len().unwrap_or(rest.len()));
                (Err(bad), tail)
            }
        };
        rest = tail;
        Some(run)
    })
}

/// UTF-8 length of the language-sensitive (`az`/`lt`/`tr`) case mapping of
/// WTF-8 `bytes`: every well-formed run mapped, lone surrogates copied. At
/// most three output bytes per input byte, so it cannot overflow `usize` for
/// an admitted receiver.
fn special_case_exact_len(bytes: &[u8], lang: &str, upper: bool) -> usize {
    let mut total = 0usize;
    for run in wtf8_runs(bytes) {
        match run {
            Ok(s) => {
                crate::vm::special_casing::transform_case_each(s, lang, upper, &mut |c| {
                    total += c.len_utf8()
                });
            }
            Err(b) => total += b.len(),
        }
    }
    total
}

/// Build the mapping [`special_case_exact_len`] sized into exactly
/// `mapped_len` fallibly reserved bytes.
fn special_case_exact(
    bytes: &[u8],
    lang: &str,
    upper: bool,
    mapped_len: usize,
) -> Result<crate::heap::JsStr, Thrown> {
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(mapped_len)
        .map_err(|_| Thrown::from_static("RangeError: string allocation failed"))?;
    for run in wtf8_runs(bytes) {
        match run {
            Ok(s) => {
                crate::vm::special_casing::transform_case_each(s, lang, upper, &mut |c| {
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                });
            }
            Err(b) => out.extend_from_slice(b),
        }
    }
    if out.len() != mapped_len {
        return Err(invalid_string_length());
    }
    Ok(crate::heap::JsStr::from_wtf8(out))
}

/// Emit the `form` normalization of the well-formed run `s` (`form` is one of
/// the four validated names; anything else is NFKD).
fn for_each_normalized(form: &str, s: &str, emit: &mut impl FnMut(char)) {
    use crate::unorm::{nfc, nfd, nfkc, nfkd};
    match form {
        "NFC" => nfc(s).for_each(emit),
        "NFD" => nfd(s).for_each(emit),
        "NFKC" => nfkc(s).for_each(emit),
        _ => nfkd(s).for_each(emit),
    }
}

/// The text `localeCompare` and `Intl.Collator.prototype.compare` collate for
/// `js`. A well-formed string is itself (borrowed). The lossy view shows every
/// lone surrogate as U+FFFD, so two different surrogates, or one and a real
/// U+FFFD, collated equal. Each is shown instead as U+D0000 plus the
/// surrogate, a code point of unassigned plane 13: equal to no assigned or
/// private-use character, ordered by code unit, and after every letter, digit
/// and symbol (emoji included), where ICU's implicit weights put a lone
/// surrogate. (ICU also puts it before U+FFFD and the private-use characters,
/// which no one code point can stand for as well.) Changes here reach
/// `Intl.Collator.prototype.compare` too, which views its operands through
/// this so the two keep agreeing.
pub(crate) fn collation_view(js: &crate::heap::JsStr) -> std::borrow::Cow<'_, str> {
    if js.is_wellformed() {
        return std::borrow::Cow::Borrowed(js.as_str_wf());
    }
    std::borrow::Cow::Owned(
        crate::heap::wtf8_code_points(js.as_bytes())
            .map(|cp| match cp {
                0xD800..=0xDFFF => char::from_u32(0xD_0000 + cp).unwrap_or('\u{FFFD}'),
                _ => char::from_u32(cp).unwrap_or('\u{FFFD}'),
            })
            .collect(),
    )
}

/// Locale-independent canonical ordering for the ECMA-262-only artifact.
#[cfg(feature = "wasm-lite")]
fn lite_collation_units(js: &crate::heap::JsStr) -> impl Iterator<Item = u32> + '_ {
    let mut rest = js.as_bytes();
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        // UTF-8 error_len can split a surrogate into individual bytes. Locate
        // whole WTF-8 surrogate encodings instead, before normalizing each run.
        let end = rest
            .windows(3)
            .position(|b| b[0] == 0xed && b[1] >= 0xa0)
            .unwrap_or(rest.len());
        if end == 0 {
            let cp = crate::heap::wtf8_decode(rest, 0).0;
            rest = &rest[3..];
            Some(("", Some(cp)))
        } else {
            let text = std::str::from_utf8(&rest[..end]).expect("well-formed run");
            rest = &rest[end..];
            Some((text, None))
        }
    })
    .flat_map(|(text, surrogate)| crate::unorm::nfd(text).map(u32::from).chain(surrogate))
}
