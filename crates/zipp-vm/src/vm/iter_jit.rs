//! Tier-C helpers for the sync `for-of` machinery and its finally bracket.
//!
//! An application-shaped tree walk (`for (const k of Object.keys(o))`,
//! `key in other`, recursion) used to blacklist its whole function: the
//! iterator ops, the close-on-abrupt-exit finally bracket, `ObjectKeys` and
//! `HasProp` all had no Tier-C arm. Each helper here implements exactly the
//! interpreter arm's built-in FAST PATH — the pristine dense-array iterator,
//! the no-op normal-completion finally tails, the ordinary-object key
//! snapshot — and declines everything else as a pure prefix, so the
//! interpreter replays observable protocol steps (patched iterators,
//! generators, proxies, abrupt completions) exactly once.
//!
//! The finally bracket itself reuses the REGION helpers (`jit_push_finally` /
//! `jit_pop_finally` / `jit_iter_next` / `jit_has_property`), which mutate the
//! ACTIVE FRAME's state. Functions containing handler ops are excluded from
//! native cross-entries (codegen), so a frame-free activation can never reach
//! them: every invocation is an ordinary framed call, and an unwind through a
//! native throw finds the handlers exactly where the interpreter's own
//! unwinder looks for them.

use super::*;

env_off_switch! {
    /// Same-binary ablation for the whole iterator/finally Tier-C lane.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_iter_enabled() = "ZIPP_NO_TIERC_ITER"
}

/// `GetIterator { dst, src }` — the pristine dense-array identity subset. All
/// five proofs are pure reads: no own `@@iterator` (or any named override) on
/// the array, the DEFAULT `%Array.prototype%` link, `%Array.prototype%`'s own
/// `@@iterator` being the pristine data method, the pristine
/// `%ArrayIteratorPrototype%.next`, and no `return` reachable from it for a
/// `break` to call. Anything else — including the observable
/// replaced-iterator call and every non-array iterable — declines so the
/// interpreter performs the real protocol exactly once.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_get_iterator(vm: *mut core::ffi::c_void, v_bits: u64) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
        let vm = unsafe { &*(vm as *const Vm) };
        let v = Value::from_bits(v_bits);
        if !v.is_heap() || v.heap_index() as usize >= vm.heap.len() {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let idx = v.heap_index();
        // Fast identity iterables: Array, Set, Map, String (`builtin_iter_fast`),
        // and pristine `RegExpStringIterator` (`s.matchAll(re)`).
        if vm.realm_global_objs.is_empty() {
            // A generator is its own iterator while its `@@iterator` is the
            // intrinsic.
            if matches!(vm.heap.get(idx), HeapObj::Generator(_)) {
                return if crate::codegen::js_gen_enabled() && vm.gen_iterator_pristine(idx) {
                    v_bits
                } else {
                    crate::codegen::SELF_CALL_DEOPT
                };
            }
            return if vm.builtin_iter_fast(v, true) || vm.regexp_string_iter_jit_fast_ok(v) {
                v_bits
            } else {
                crate::codegen::SELF_CALL_DEOPT
            };
        }
        if !matches!(vm.heap.get(idx), HeapObj::Array(_)) {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        if vm.arr_props.get(&idx).is_some() || vm.proto_of.get(&idx).is_some() {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let pristine_data = |holder: u32, key: &str, expected: Value| -> bool {
            match vm.heap.get(holder) {
                HeapObj::Object(map) => match map.pos(key) {
                    Some(i) => !map.attr_at(i).accessor && map.val_at(i) == expected,
                    None => false,
                },
                _ => false,
            }
        };
        let proven = pristine_data(vm.arr_proto, "@@iterator", vm.default_array_iter)
            && pristine_data(vm.array_iter_proto, "next", vm.default_array_iter_next)
            && vm.array_iter_proto_pristine();
        if !proven {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        v_bits
    })
}

/// `IterPrime { dst, iter }` — built-in fast iterables perform no observable
/// `next` get and prime `undefined`; user-object/proxy/iterator-object kinds
/// decline (their get is observable).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_iter_prime(vm: *mut core::ffi::c_void, it_bits: u64) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
        let vm = unsafe { &*(vm as *const Vm) };
        let it = Value::from_bits(it_bits);
        if it.is_heap() {
            if it.heap_index() as usize >= vm.heap.len() {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            match vm.heap.get(it.heap_index()) {
                HeapObj::Iterator { .. } => {
                    if vm.regexp_string_iter_plain(it) {
                        if let Some(c) = vm.regexp_iter_protocol_memo() {
                            return c.next_bits;
                        }
                    }
                    if let Some(next_v) = vm.regexp_string_iter_intrinsic_method(
                        it,
                        "next",
                        crate::vm::native::ITER_NEXT,
                    ) {
                        return next_v.bits();
                    }
                    return crate::codegen::SELF_CALL_DEOPT;
                }
                HeapObj::Object(_)
                | HeapObj::Proxy { .. }
                | HeapObj::IterHelper(_)
                | HeapObj::Intl { .. } => {
                    return crate::codegen::SELF_CALL_DEOPT;
                }
                // `undefined` says that the step is the intrinsic `next`, so a
                // replaced one is read. (It was ignored here: a loop compiled
                // for other iterables stepped such a generator directly.)
                HeapObj::Generator(_) if !vm.gen_method_pristine(it.heap_index(), "next") => {
                    return crate::codegen::SELF_CALL_DEOPT;
                }
                _ => {}
            }
        }
        Value::UNDEFINED.bits()
    })
}

/// Non-deopting Tier-O `GetIterator` fallback (`f.generic(ip)` after an
/// `IterPure` deopt on a custom `[Symbol.iterator]` iterable, Step 53C).
/// Matches the interpreter's `Instr::GetIterator` arm verbatim, routing any
/// JS exception through `jit_thrown_to_sentinel`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_get_iterator_full(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    _packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    crate::vm::helpers_misc::catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        if vm.at_call_cap() {
            vm.osr_deopt_exempt = true;
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let src = Value::from_bits(*caller_base_ptr.add(packed_args as usize));
        vm.jit.hot.call_depth += 1;
        let res = vm.get_iterator(src);
        vm.jit.hot.call_depth -= 1;
        match res {
            Ok(v) => v.bits(),
            Err(t) => vm.jit_thrown_to_sentinel(t),
        }
    })
}

/// Non-deopting Tier-O `IterPrime` fallback (`f.generic(ip)` after an
/// `IterPure` deopt on a custom iterator object, Step 53C).
/// Matches the interpreter's `Instr::IterPrime` arm verbatim.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_iter_prime_full(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    _packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    crate::vm::helpers_misc::catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        let it = Value::from_bits(*caller_base_ptr.add(packed_args as usize));
        let needs_get = it.is_heap()
            && (matches!(
                vm.heap.get(it.heap_index()),
                HeapObj::Object(_)
                    | HeapObj::Proxy { .. }
                    | HeapObj::Iterator { .. }
                    | HeapObj::IterHelper(_)
                    | HeapObj::Intl { .. }
            ) || (matches!(vm.heap.get(it.heap_index()), HeapObj::Generator(_))
                && !vm.gen_method_pristine(it.heap_index(), "next")));
        if !needs_get {
            return Value::UNDEFINED.bits();
        }
        if vm.at_call_cap() {
            vm.osr_deopt_exempt = true;
            return crate::codegen::SELF_CALL_DEOPT;
        }
        vm.jit.hot.call_depth += 1;
        let res = vm.get_prop(it, "next");
        vm.jit.hot.call_depth -= 1;
        match res {
            Ok(v) => v.bits(),
            Err(t) => vm.jit_thrown_to_sentinel(t),
        }
    })
}

/// `EndFinally { kind_reg, val_reg }` — only the NORMAL completion resumes
/// inline (a no-op fall-through); return/throw/jump completions decline so the
/// interpreter routes them through its full finally/unwind machinery.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_end_finally(vm: *mut core::ffi::c_void, kind_bits: u64) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let kind = Value::from_bits(kind_bits);
    if kind.is_int() && kind.as_int() & 3 == 0 {
        0
    } else {
        crate::codegen::SELF_CALL_DEOPT
    }
}

/// What [`jit_end_finally_route`] returns for a normal completion: go on to
/// the next op.
#[cfg(jit_native)]
pub(crate) const END_FINALLY_NEXT: u64 = u64::MAX;

/// What the return routing below answers when no `finally` is left to run:
/// the function returns. Not an ip, and not [`END_FINALLY_NEXT`].
#[cfg(jit_native)]
pub(crate) const FINALLY_RETURN: u64 = u64::MAX - 1;

/// What [`jit_jump_finally_opt`] returns when every popped `finally` above
/// `floor` was a no-op `for-of` `IterCloseFinally`: jump straight to `target`
/// inside the Tier O body without leaving to the interpreter.
#[cfg(jit_native)]
pub(crate) const FINALLY_JUMP_DIRECT: u64 = u64::MAX - 2;

/// If `code[target..]` is the standard `for-of` close stub
/// (`IterCloseFinally { iter, kind_reg }; EndFinally { kind_reg, val_reg }`),
/// return its `iter` register.
#[cfg(jit_native)]
#[inline]
pub(crate) fn for_of_close_iter_reg(
    code: &[crate::bytecode::Instr],
    target: u32,
    kind_reg: u16,
    val_reg: u16,
) -> Option<u16> {
    let t = target as usize;
    match (code.get(t), code.get(t + 1)) {
        (
            Some(&crate::bytecode::Instr::IterCloseFinally { iter, kind_reg: k1 }),
            Some(&crate::bytecode::Instr::EndFinally { kind_reg: k2, val_reg: v2 }),
        ) if k1 == kind_reg && k2 == kind_reg && v2 == val_reg => Some(iter),
        _ => None,
    }
}

/// Pure check matching `Vm::iterator_close_inner`: returns `true` when closing
/// `iter` is an observable no-op (primitive, string, or built-in collection
/// left as itself by `GetIterator` with no own `"return"` property).
#[cfg(jit_native)]
#[inline]
fn iter_close_is_noop(vm: &Vm, iter: Value) -> bool {
    if !iter.is_heap() {
        return true;
    }
    let idx = iter.heap_index();
    match vm.heap.get(idx) {
        HeapObj::Str(_) | HeapObj::Cons { .. } => true,
        HeapObj::Array(_) | HeapObj::TypedArray { .. } | HeapObj::Map { .. } | HeapObj::Set(_)
            if vm.arr_props.is_empty()
                || vm.arr_props.get(&idx).map_or(true, |m| m.pos("return").is_none()) =>
        {
            true
        }
        _ => false,
    }
}

/// Win64 helper for Tier O lazy `for-of` early `return`: returns `1` iff
/// closing `iter_bits` is an observable no-op (no user `return()` method),
/// without touching `vm.frames` so frame-free lazy bodies stay native.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_iter_close_is_noop(
    vm: *mut core::ffi::c_void,
    iter_bits: u64,
) -> u64 {
    if vm.is_null() {
        return 0;
    }
    // SAFETY: read-only check; no allocation, no user code, no frame access.
    let vm = unsafe { &*(vm as *const Vm) };
    u64::from(iter_close_is_noop(vm, Value::from_bits(iter_bits)))
}

/// A `return` in a `try` of a Tier C body, or one resumed at `EndFinally`: the
/// interpreter arm's `route_through_finally` on the activation's own frame
/// (handler-op bodies take only frame-backed entries). Returns the `finally` to
/// run, entered with the return completion, or [`FINALLY_RETURN`]. Such a return
/// used to bail on every call, and the rest of the function ran interpreted.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_return_finally(vm: *mut core::ffi::c_void, val_bits: u64) -> u64 {
    // SAFETY: the running VM; the calling body holds no borrow of it.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.route_through_finally(1, Value::from_bits(val_bits))
        .map_or(FINALLY_RETURN, u64::from)
}

/// Tier O `ReturnFinally`: unwinds `Catch` handlers and any `for-of`
/// `IterCloseFinally; EndFinally` handler whose iterator needs no observable
/// `return()` call directly, returning [`FINALLY_RETURN`] when no real
/// `finally` remains so early `return` from `for (x of arr)` stays in Tier O
/// without bailing or evicting the body.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_return_finally_opt(
    vm: *mut core::ffi::c_void,
    val_bits: u64,
) -> u64 {
    // SAFETY: the running VM; the calling body holds no borrow of it.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let top = vm.frames.len() - 1;
    let base = vm.frames[top].base;
    let fid = vm.frames[top].func;
    let code = vm.funcs[fid as usize].code.as_slice();
    let value = Value::from_bits(val_bits);
    while let Some(h) = vm.frames[top].handlers.pop() {
        match h {
            Handler::Finally {
                target,
                kind_reg,
                val_reg,
            } => {
                if let Some(iter_reg) = for_of_close_iter_reg(code, target, kind_reg, val_reg) {
                    let iter = vm.regs[base + iter_reg as usize];
                    if iter_close_is_noop(vm, iter) {
                        continue;
                    }
                }
                vm.regs[base + kind_reg as usize] = Value::int(1);
                vm.regs[base + val_reg as usize] = value;
                return u64::from(target);
            }
            Handler::Catch { .. } => {}
        }
    }
    FINALLY_RETURN
}

/// Tier O `JumpFinally { target, floor }`: unwinds `Catch` handlers and any
/// `for-of` `IterCloseFinally; EndFinally` handler above `floor` directly
/// (for jump completions `kind & 3 == 3`, `IterCloseFinally` is always a no-op
/// because `break` emits an explicit `IterClose` beforehand). Returns
/// [`FINALLY_JUMP_DIRECT`] when the stack reaches `floor` with no real user
/// `finally`, else the first user `finally` ip to route to.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_jump_finally_opt(
    vm: *mut core::ffi::c_void,
    target: u64,
    floor: u64,
) -> u64 {
    // SAFETY: the running VM; the calling body holds no borrow of it.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let top = vm.frames.len() - 1;
    let base = vm.frames[top].base;
    let fid = vm.frames[top].func;
    let code = vm.funcs[fid as usize].code.as_slice();
    let target_u32 = target as u32;
    let floor_usize = floor as usize;
    while vm.frames[top].handlers.len() > floor_usize {
        let h = vm.frames[top].handlers.pop().unwrap();
        if let Handler::Finally {
            target: ft,
            kind_reg,
            val_reg,
        } = h
        {
            if for_of_close_iter_reg(code, ft, kind_reg, val_reg).is_some() {
                continue;
            }
            vm.regs[base + kind_reg as usize] = Value::int(3 | ((floor_usize as i32) << 2));
            vm.regs[base + val_reg as usize] = Value::int(target_u32 as i32);
            return u64::from(ft);
        }
    }
    FINALLY_JUMP_DIRECT
}

/// [`jit_end_finally_route`] in a body whose returns route natively: a return
/// completion goes on through [`jit_return_finally`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_end_finally_returns(
    vm: *mut core::ffi::c_void,
    kind_bits: u64,
    val_bits: u64,
) -> u64 {
    let kind = Value::from_bits(kind_bits);
    if kind.is_int() && kind.as_int() & 3 == 1 {
        return jit_return_finally(vm, val_bits);
    }
    jit_end_finally_route(vm, kind_bits, val_bits)
}

/// `JumpFinally { target, floor }` in a Tier C body — a `break` or
/// `continue` leaving `try` blocks (a `for-of`'s body is one): the
/// interpreter arm's routing (`Vm::route_jump_through_finally`) on the
/// activation's own frame (handler-op bodies take only frame-backed
/// entries), which pops the handlers above `floor` and enters the first
/// `finally` with a jump completion, or reaches `target`. Returns the ip to
/// go on at. Allocates nothing and runs no user code.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_jump_finally(vm: *mut core::ffi::c_void, target: u64, floor: u64) -> u64 {
    // SAFETY: the running VM; the calling body holds no borrow of it.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let target = target as u32;
    u64::from(vm.route_jump_through_finally(target, floor as usize).unwrap_or(target))
}

/// `EndFinally { kind_reg, val_reg }` in a Tier C body, as the interpreter
/// arm resumes the completion its `finally` was entered with: a normal one
/// goes on to the next op ([`END_FINALLY_NEXT`]), a `break`/`continue` jump
/// goes on routing toward its target (`jit_jump_finally`'s) and returns the
/// ip to go on at, and a return or throw declines (`SELF_CALL_DEOPT`) for the
/// interpreter's unwinding, before any effect.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_end_finally_route(
    vm: *mut core::ffi::c_void,
    kind_bits: u64,
    val_bits: u64,
) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let kind = Value::from_bits(kind_bits);
    if !kind.is_int() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let raw = kind.as_int();
    match raw & 3 {
        0 => END_FINALLY_NEXT,
        3 => {
            let val = Value::from_bits(val_bits);
            if !val.is_int() {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            // SAFETY: as `jit_jump_finally`'s.
            let vm = unsafe { &mut *(vm as *mut Vm) };
            let target = val.as_int() as u32;
            let floor = (raw >> 2) as usize;
            u64::from(vm.route_jump_through_finally(target, floor).unwrap_or(target))
        }
        _ => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Tier-C / Tier-O fast `IterCloseFinally { iter, kind_reg }`: in addition to normal/jump
/// completions, also treats return/throw completions over built-in iterables
/// left as themselves by `GetIterator` (`Array`, `Str`, `Cons`, `TypedArray`,
/// `Map`, `Set` with no own `"return"` property) as a pure no-op — mirroring
/// `Vm::iterator_close_inner` verbatim so early `return` from `for (x of arr)`
/// never bails out of Tier C.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_iter_close_finally_fast(
    vm: *mut core::ffi::c_void,
    kind_bits: u64,
    iter_bits: u64,
) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let kind = Value::from_bits(kind_bits);
    if !kind.is_int() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if !matches!(kind.as_int() & 3, 1 | 2) {
        return 0;
    }
    let iter = Value::from_bits(iter_bits);
    // SAFETY: read-only check; no allocation, no user code.
    let vm = unsafe { &*(vm as *const Vm) };
    if iter_close_is_noop(vm, iter) {
        0
    } else {
        crate::codegen::SELF_CALL_DEOPT
    }
}

/// `ObjectKeys { dst, obj }` — the own enumerable string-key snapshot for
/// ordinary objects and arrays (no traps, no user code). Proxies, primitives,
/// and nullish receivers decline purely.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_object_keys(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    callee_bits: u64,
    this_bits: u64,
) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
        let vm = unsafe { &mut *(vm as *mut Vm) };
        if !vm.static_builtin_is_intrinsic(
            "Object",
            crate::vm::native::OBJ_KEYS,
            Value::from_bits(callee_bits),
            Value::from_bits(this_bits),
        ) {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let o = Value::from_bits(obj_bits);
        if !o.is_heap() || o.heap_index() as usize >= vm.heap.len() {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        if !matches!(
            vm.heap.get(o.heap_index()),
            HeapObj::Object(_) | HeapObj::Array(_)
        ) {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        vm.maybe_gc();
        match vm.object_enum_own(o, EnumWhat::Keys) {
            Ok(v) => v.bits(),
            Err(t) => vm.jit_thrown_to_sentinel(t),
        }
    })
}
