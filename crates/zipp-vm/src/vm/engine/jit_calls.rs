// Split out of the former monolithic parent file by tools/split_rs.py.
// Pure code move: `use super::*` keeps the parent module's imports in
// scope, and items are widened to pub(crate) so the pieces still see
// each other. No logic changed.
#![allow(unused_imports)]
use super::*;

env_off_switch! {
    /// Disable the dense Array.prototype.push spread shortcut.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    fn push_spread_enabled() = "ZIPP_NO_PUSH_SPREAD"
}

env_off_switch! {
    /// Send Set spreads through the generic array append helper.
    #[cfg(jit_native)]
    fn jit_set_spread_enabled() = "ZIPP_NO_JIT_SET_SPREAD"
}

#[cfg(jit_native)]
#[inline(always)]
pub(crate) fn set_spread_enabled() -> bool {
    jit_set_spread_enabled()
}

env_off_switch! {
    /// `ZIPP_NO_JIT_CTOR_CALL=1`: a compiled call of a built-in constructor
    /// as a function deopts, as before `jit_native_like_callee`.
    #[cfg(jit_native)]
    fn jit_ctor_call_enabled() = "ZIPP_NO_JIT_CTOR_CALL"
}

env_off_switch! {
    /// `ZIPP_NO_NATIVE_PLAIN_LANE=1`: a compiled plain call of a native
    /// function value takes the general call helper, as before
    /// `Vm::jit_plain_native_call`.
    #[cfg(jit_native)]
    fn native_plain_lane_enabled() = "ZIPP_NO_NATIVE_PLAIN_LANE"
}

env_off_switch! {
    /// `ZIPP_NO_STATIC_CROSS=1`: a compiled `C.m()` on a class value declines
    /// to the generic method helper, as before `jit_class_static_callee`.
    #[cfg(jit_native)]
    fn static_cross_enabled() = "ZIPP_NO_STATIC_CROSS"
}

env_off_switch! {
    /// `ZIPP_NO_PRIVATE_CROSS=1`: compiled `this.#m` reads and `this.#m()`
    /// calls take the generic private paths, as before
    /// (`jit_private_method_callee`, the way-0 method read).
    #[cfg(jit_native)]
    fn private_cross_enabled() = "ZIPP_NO_PRIVATE_CROSS"
}

impl<'p> Vm<'p> {
    /// A callee the compiled call fallback completes through `call_value`, as
    /// the interpreter's Call op does: a native function (`parseInt`), or a
    /// built-in constructor called as a function (`BigInt(x)`, `Number(s)`,
    /// `Boolean(v)`), which is a constructor object on the heap. It deopted
    /// before, so `randBig`'s `x << 32n | BigInt(u32())` left every call's
    /// loop to the interpreter.
    #[cfg(jit_native)]
    #[inline]
    fn jit_native_like_callee(&self, cv: Value) -> bool {
        cv.is_heap()
            && match self.heap.get(cv.heap_index()) {
                HeapObj::Native(_) | HeapObj::Bound { .. } => true,
                HeapObj::Object(m) => m.is_ctor && jit_ctor_call_enabled(),
                _ => false,
            }
    }

    /// Direct fast path for main-realm `String(x)`, `Boolean(x)`, and `Number(x)`
    /// invoked dynamically via `jit_region_call_impl` (e.g. indirect calls or
    /// `Call` sites not lowered to `CallGlobalFn`), bypassing `with_argv` +
    /// `call_value` + `#[cold] call_value_exotic` + `call_ctor_as_function`.
    #[cfg(jit_native)]
    #[inline]
    fn jit_builtin_ctor_call(
        &mut self,
        cv: Value,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> Option<u64> {
        if !cv.is_heap() {
            return None;
        }
        let ci = cv.heap_index();
        if ci == 0 {
            return None;
        }
        if ci == self.global_fn_intrinsics[crate::bytecode::GlobalFn::String.index()] {
            if argc == 0 {
                return Some(Value::heap(crate::heap::INTERN_EMPTY).bits());
            }
            let a0 = self.get(base, arg_base);
            if a0.is_heap() && self.heap.is_str_like(a0.heap_index()) {
                return Some(a0.bits());
            }
            let res = if a0.is_heap()
                && matches!(self.heap.get(a0.heap_index()), HeapObj::Symbol { .. })
            {
                self.symbol_descriptive_value(a0)
            } else {
                self.to_str_value(a0)
            };
            return Some(match res {
                Ok(v) => v.bits(),
                Err(t) => self.jit_thrown_to_sentinel(t),
            });
        }
        if ci == self.global_fn_intrinsics[crate::bytecode::GlobalFn::Boolean.index()] {
            let b = argc > 0 && self.truthy(self.get(base, arg_base));
            return Some(Value::bool(b).bits());
        }
        if ci == self.global_fn_intrinsics[crate::bytecode::GlobalFn::Number.index()] {
            if argc == 0 {
                return Some(Value::int(0).bits());
            }
            let a0 = self.get(base, arg_base);
            if a0.is_int() || a0.is_double() {
                return Some(a0.bits());
            }
            return Some(match self.to_number_coerce(a0) {
                Ok(n) => Value::num(n).bits(),
                Err(t) => self.jit_thrown_to_sentinel(t),
            });
        }
        None
    }

    /// A compiled plain call `f(args)` whose callee is a native function or
    /// a built-in constructor called as a function, completed here: what
    /// `jit_region_call_impl` does for such a callee, in its order, without
    /// the rest of that function around it. `None`, with nothing done, for
    /// any other callee.
    ///
    /// A library keeps the built-ins it uses in bindings of its own
    /// (`const {keys} = Object`, `const $String = String`, imported by every
    /// module that needs them), so `keys(attributes)` and `String(data)` are
    /// plain calls of a variable. Each such call first asked the
    /// native-to-native route, which declines every native, and then entered
    /// the general helper, whose frame serves method calls, explicit
    /// receivers and the call cache: `String(data)` of a string cost about
    /// 40 ns in linkedom's text and attribute constructors.
    ///
    /// The steps, as there: the depth cap, a safe point, the site's call
    /// cache (which holds no native, so the visit is its miss count: the
    /// region gate reads it), `String` / `Boolean` / `Number` answered
    /// directly, a main-realm native through `call_native`, anything else
    /// through `call_value` with `this` undefined.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn jit_plain_native_call(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
        argc: u16,
    ) -> Option<u64> {
        let callee_reg = ((packed_args >> 16) & 0xFFFF) as usize;
        // SAFETY: the callee register is in the caller's window.
        let cv = Value::from_bits(unsafe { *caller_base_ptr.add(callee_reg) });
        if !cv.is_heap() {
            return None;
        }
        let native = match self.heap.get(cv.heap_index()) {
            HeapObj::Native(id) => Some(*id),
            HeapObj::Object(m) if m.is_ctor && jit_ctor_call_enabled() => None,
            HeapObj::BoundResolver { .. } => {
                // SAFETY: the arguments are in the caller's window.
                let args = unsafe { caller_base_ptr.add(packed_args as u16 as usize) };
                return self.jit_resolver_call(cv, args, argc);
            }
            // `pushAll(a, list)`, `apply` bound to `push`.
            HeapObj::Bound { target, this, args } if args.is_empty() => {
                let (target, this) = (*target, *this);
                return self.jit_bound_native_call(target, this, caller_base_ptr, packed_args as u16, argc);
            }
            _ => return None,
        };
        if !native_plain_lane_enabled() || !jit_poly_call_fallback_enabled() {
            return None;
        }
        self.jit_plain_native_call_run(caller_base_ptr, packed_fip, packed_args, argc, cv, native)
    }

    /// A compiled call of `cv` when it is a promise's own resolve or reject
    /// function (`new Promise(r => r(x))`), as the interpreter's Call makes it.
    #[cfg(jit_native)]
    #[inline(never)]
    fn jit_resolver_call(&mut self, cv: Value, args: *const u64, argc: u16) -> Option<u64> {
        let HeapObj::BoundResolver { promise, is_reject, pair } = *self.heap.get(cv.heap_index()) else {
            return None;
        };
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return Some(crate::codegen::SELF_CALL_DEOPT);
        }
        self.maybe_gc();
        // SAFETY: `args` holds `argc` values.
        let arg = if argc == 0 { Value::UNDEFINED } else { Value::from_bits(unsafe { *args }) };
        if self.resolver_pair_fire(pair) {
            if is_reject {
                self.reject(promise, arg);
            } else {
                self.resolve(promise, arg);
            }
        }
        Some(Value::UNDEFINED.bits())
    }

    /// `p.then(f)` or `p.then(f, g)` from compiled code, the method read as
    /// `callee`: the intrinsic on a promise nothing was changed about, whose
    /// species reads no program can see. `None`, with nothing done, for
    /// anything else.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn jit_promise_then_call(&mut self, this: Value, callee: u64, args: *const u64, argc: u32) -> Option<u64> {
        if !self.is_promise_then(callee) || argc == 0 || !this.is_heap() || self.jit.metered() {
            return None;
        }
        self.jit_promise_then_run(this.heap_index(), args, argc)
    }

    #[cfg(jit_native)]
    #[inline(never)]
    fn jit_promise_then_run(&mut self, idx: u32, args: *const u64, argc: u32) -> Option<u64> {
        if !self.realm_global_objs.is_empty() || !self.promise_plain_unobservable(idx) {
            return None;
        }
        self.maybe_gc();
        // SAFETY: `args` holds `argc` values, in the caller's window.
        let arg = |i: u32| if i < argc { Value::from_bits(unsafe { *args.add(i as usize) }) } else { Value::UNDEFINED };
        Some(self.perform_plain_promise_then(idx, arg(0), arg(1)).bits())
    }

    /// What a plain call of `callee` enters: the target of a function bound
    /// with no arguments, called with what it is bound to (plainly when that
    /// is nothing and the function sloppy), or `callee` itself.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn jit_unbound_callee(&self, callee: u64) -> (u64, Option<Value>) {
        let cv = Value::from_bits(callee);
        if cv.is_heap() && self.native_quick_ok() {
            if let HeapObj::Bound { target, this, args } = self.heap.get(cv.heap_index()) {
                if args.is_empty() && target.is_heap() {
                    let fid = match self.heap.get(target.heap_index()) {
                        HeapObj::Func(fid) | HeapObj::Closure { func: fid, .. } => *fid,
                        _ => return (callee, None),
                    };
                    if self.func(fid as usize).is_strict {
                        return (target.bits(), Some(*this));
                    }
                    if this.is_nullish() {
                        return (target.bits(), None);
                    }
                    if this.is_heap() && matches!(self.heap.get(this.heap_index()), HeapObj::Object(_) | HeapObj::Array(_)) {
                        return (target.bits(), Some(*this));
                    }
                }
            }
        }
        (callee, None)
    }

    /// [`Vm::jit_plain_native_call`] once the callee is known to be one it
    /// completes.
    #[cfg(jit_native)]
    #[inline(never)]
    fn jit_plain_native_call_run(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
        argc: u16,
        cv: Value,
        native: Option<u16>,
    ) -> Option<u64> {
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return Some(crate::codegen::SELF_CALL_DEOPT);
        }
        self.maybe_gc();
        let func_id = (packed_fip >> 32) as u32;
        let ip = (packed_fip as u32) as usize;
        let arg_base = (packed_args & 0xFFFF) as u16;
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        self.ic_note_uncached_callee(func_id, ip);
        if jit_call_log() {
            eprintln!("[call] CALL MISS fn{func_id}@{ip}");
        }
        // (`native` is not one of the functions this answers for.)
        if native.is_none() {
            if let Some(bits) = self.jit_builtin_ctor_call(cv, base, arg_base, argc) {
                return Some(bits);
            }
        }
        let main_realm = self.realm_global_objs.nonempty_raw == 0 && self.realm_fns.is_empty();
        // `keys(o)` of an object or an array: the native's own steps for
        // such an argument (it is its own ToObject), without the dispatcher.
        if native == Some(crate::vm::native::OBJ_KEYS) && main_realm && argc >= 1 {
            let o = self.get(base, arg_base);
            if o.is_heap() && matches!(self.heap.get(o.heap_index()), HeapObj::Object(_) | HeapObj::Array(_)) {
                return Some(match self.object_enum_own(o, crate::vm::EnumWhat::Keys) {
                    Ok(v) => v.bits(),
                    Err(t) => self.jit_thrown_to_sentinel(t),
                });
            }
        }
        let called = match native {
            Some(id) if main_realm => {
                self.with_argv(base, arg_base, argc, |vm, argv| {
                    vm.call_native(id, Value::UNDEFINED, argv)
                })
            }
            _ => self.with_argv(base, arg_base, argc, |vm, argv| {
                vm.call_value(cv, Value::UNDEFINED, argv)
            }),
        };
        Some(match called {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        })
    }

    /// The native self-recursive-call implementation behind the `jit_self_call`
    /// FFI trampoline. Runs `self`-recursion natively on a fresh register window
    /// appended to `self.regs`. Returns result Value bits, or
    /// `codegen::SELF_CALL_DEOPT` to make the native caller bail to the interp.
    ///
    /// Register-stability invariant: `self.regs` has reserved capacity for the
    /// whole recursion (`reserve_jit_regs`), so appending the callee window
    /// NEVER reallocates — the native CALLER's window pointer (`rbx`) therefore
    /// stays valid across this call. We `truncate` back to the caller's length
    /// before returning so the register file is exactly as the caller left it.
    ///
    /// NOTE: superseded by the inline native→native fast path + `jit_self_call_at`
    /// (the codegen now calls its own entry directly, no per-call Rust). Retained
    /// for reference / potential reuse; not on any hot path.
    #[allow(dead_code)]
    #[cfg(jit_native)]
    pub(crate) fn jit_self_call_impl(
        &mut self,
        func_id: u32,
        args: *const u64,
        argc: usize,
    ) -> u64 {
        // An arrow needs its lexically-captured `this` bound at reg 0; this fast
        // path sets reg 0 = UNDEFINED, so deopt arrows to the interpreter (which
        // rebinds correctly). Recursive arrows that read `this` are rare.
        if self.func(func_id as usize).lexical_this {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        // Depth guard: deopt (not crash) past the native recursion budget; the
        // interpreter path then enforces MAX_FRAMES / throws RangeError.
        if self.jit_recurse_depth >= jit_self_recurse_max() {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        // Native entry via the one-entry self-call cache (skips the HashMap
        // lookup on the hot recursive path — it always targets the same func_id).
        let entry = match self.jit.self_call_entry(func_id) {
            Some(e) => e,
            None => return crate::codegen::SELF_CALL_DEOPT,
        };
        let proto = self.func(func_id as usize);
        let reg_count = (proto.reg_count as usize).max(1);
        let params = proto.param_count as usize;

        // Fresh window appended to regs. Reserved capacity guarantees no realloc.
        let new_base = self.regs.len();
        let needed = new_base + reg_count;
        if needed > self.regs.capacity() {
            // Out of reserved headroom — deopt rather than risk a realloc that
            // would invalidate the caller's live `rbx`.
            return crate::codegen::SELF_CALL_DEOPT;
        }
        if needed > self.regs_hw {
            // New ground: zero-fill the freshly exposed slots and advance the mark.
            self.regs.resize(needed, Value::UNDEFINED);
            self.bump_regs_hw(needed);
        } else {
            // Window lies within already-initialized memory (a previous recursion
            // reached at least this deep). Slots hold valid Value bits (stale, but
            // the compiled code writes before it reads), so skip the zero-fill —
            // this is the hot path for all but the deepest recursive call.
            // SAFETY: needed ≤ regs_hw ≤ a prior len ≤ capacity; [0..regs_hw] was
            // initialized by an earlier resize and the buffer is pinned, so these
            // slots are live, valid `Value`s.
            unsafe {
                self.regs.set_len(needed);
            }
        }
        // reg 0 = `this` (undefined for a plain self-call); params at 1..
        self.regs[new_base] = Value::UNDEFINED;
        let n = argc.min(params);
        for i in 0..n {
            // SAFETY: args points to `argc` valid Value bits (the caller's reg
            // window); n ≤ argc.
            self.regs[new_base + 1 + i] = Value::from_bits(unsafe { args.add(i).read_volatile() });
        }

        self.jit_recurse_depth += 1;
        let regs_ptr = unsafe { self.regs.as_mut_ptr().add(new_base) } as *mut u64;
        let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
        // Call the cached native entry directly (same win64 ABI as JitFn::run).
        // SAFETY: `entry` is this function's compiled win64 code (stable across
        // HashMap rehashes); the window has `reg_count` valid slots; vm is valid.
        let (bits, bail) = {
            let _prof = crate::vm::prof::enter(crate::vm::prof::Phase::Jit);
            unsafe {
                #[cfg(target_arch = "aarch64")]
let f = |a0: *mut u64, a1: *mut u32, a2: *mut core::ffi::c_void| -> u64 { #[allow(unused_unsafe)] unsafe { crate::codegen::a64::enter(entry as usize, [a0 as u64, a1 as u64, a2 as u64, 0, 0, 0, 0]) as u64 } };
#[cfg(not(target_arch = "aarch64"))]
let f: extern "efiapi" fn(*mut u64, *mut u32, *mut core::ffi::c_void) -> u64 =
                    core::mem::transmute(entry);
                let mut bail: u32 = crate::codegen::NO_BAIL;
                let r = f(regs_ptr, &mut bail as *mut u32, vm_ptr);
                (r, bail)
            }
        };

        let result_bits = if bail == crate::codegen::NO_BAIL {
            bits
        } else {
            // The native callee bailed mid-body: finish this activation on the
            // interpreter over the SAME window via a transient frame. The frame
            // base is `new_base` into self.regs (stable — reserved capacity).
            self.frames.push(Frame {
                super_done: false,
                args_obj: u32::MAX,
                eval_scope: u32::MAX,
                arg_win: u32::MAX,
                argc: 0,
                is_eval: false,
                construct_this: false,
                gen: u32::MAX,
                func: func_id,
                base: new_base,
                ip: bail as usize,
                ret_dst: 0,
                closure: NO_CLOSURE,
                handlers: Vec::new(),
                new_target: Value::UNDEFINED,
                callee: Value::UNDEFINED,
            });
            let stop = self.frames.len() - 1;
            match self.run_loop(stop) {
                Ok(v) => v.bits(),
                // A throw inside the recursion: there is no JS-level way to
                // surface it through the native ABI here, so deopt the whole
                // self-call. pending_throw stays set; the interpreter caller
                // (the original top-level run_loop) re-raises it. We restore
                // regs and return the sentinel.
                Err(_) => {
                    self.jit_recurse_depth -= 1;
                    self.regs.truncate(new_base);
                    return crate::codegen::SELF_CALL_DEOPT;
                }
            }
        };

        self.jit_recurse_depth -= 1;
        self.regs.truncate(new_base);
        result_bits
    }

    /// Slow/finish path for the JIT's inline native→native self-call. Called
    /// when the inline fast path can't complete a recursive call purely natively:
    /// either the native depth limit was hit, or the callee bailed mid-body. The
    /// caller passes its window base EXPLICITLY (`caller_base_ptr`, the native
    /// `rbx`) because the fast path tracks windows by raw pointer, not
    /// `self.regs.len()`. Runs the activation on the interpreter over a transient
    /// frame at the callee window, holding `jit_recurse_depth` ELEVATED for the
    /// duration so the dispatch JIT-entry gate (`== 0`) stays closed and the
    /// recursion can't re-enter native and livelock — frames then accumulate
    /// monotonically to `MAX_FRAMES` → catchable RangeError. Returns the result
    /// bits, or `SELF_CALL_DEOPT` if the activation threw (the throw is left in
    /// `pending_throw`; the native chain unwinds and the top-level interpreter
    /// re-raises it).
    ///
    /// # Safety
    /// `caller_base_ptr` is the caller's window base within `self.regs`; `args`
    /// points to `argc` valid `Value` bits.
    #[cfg(jit_native)]
    pub(crate) fn jit_self_call_at_impl(
        &mut self,
        func_id: u32,
        caller_base_ptr: *const u64,
        args: *const u64,
        argc: usize,
    ) -> u64 {
        // Arrows need their lexical `this` at reg 0 (this path sets UNDEFINED) —
        // deopt them to the interpreter, which rebinds correctly.
        if self.func(func_id as usize).lexical_this {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        // The callee left because its own recursion threw: this activation
        // threw with it (such a body has no handler). Running it again here
        // made each native level of a runaway recursion fill the frame stack
        // once more.
        if self.pending_throw.is_some() {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let proto = self.func(func_id as usize);
        let reg_count = (proto.reg_count as usize).max(1);
        let params = proto.param_count as usize;

        // Caller window base as a slot index (the fast path placed it by raw
        // pointer); the callee window sits contiguously above it.
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' (non-reallocating) buffer.
        let caller_base = unsafe { (caller_base_ptr).offset_from(regs_base) } as usize;
        let new_base = caller_base + reg_count;
        let needed = new_base + reg_count;
        if self.regs_would_overflow(needed) {
            // Out of reserved register headroom (very deep): treat as stack
            // overflow — throw so the interpreter surfaces a catchable RangeError.
            let e = self.alloc_error_from_message("RangeError: Maximum call stack size exceeded");
            self.pending_throw = Some(e);
            return crate::codegen::SELF_CALL_DEOPT;
        }

        // RESYNC self.regs.len() to span the callee window so the transient
        // interpreter frame + MAX_FRAMES accounting are consistent. Save the
        // entry length and restore it on the way out (the native caller doesn't
        // use `len`, but the eventual return to the dispatch loop expects it
        // unchanged).
        let saved_len = self.regs.len();
        // A native-bail window is already within the initialized high-water
        // guard emitted by `emit_self_call`, so changing only logical length
        // preserves every parked native frame. A depth-limit entry can arrive
        // before that window was written and instead grows it through `resize`.
        // A new-ground entry arrives before native code wrote this window.
        // Expose only the already-written native caller windows before using
        // the safe store API to initialize the new callee tail. Starting the
        // resize at `saved_len` would overwrite parked native frames whenever
        // logical length trails their raw-pointer windows (and can turn fib's
        // live `x` into undefined before interpreter replay).
        if needed > self.regs_hw {
            // SAFETY: every slot through `new_base` belongs to an active caller
            // window. The native entry/previous slow path initialized that
            // backing before exposing the window, and RegisterFile enforces the
            // initialized-extent bound in release builds.
            unsafe {
                self.regs.set_len(new_base);
            }
            self.regs.resize(needed, Value::UNDEFINED);
            self.bump_regs_hw(needed);
            self.regs.truncate(saved_len);
            return crate::codegen::SELF_CALL_DEOPT;
        } else {
            // SAFETY: needed ≤ regs_hw ≤ storage.len(); a native-bail window
            // contains valid Values and a depth-limit window is initialized
            // stale backing.
            unsafe {
                self.regs.set_len(needed);
            }
        }
        self.regs[new_base] = Value::UNDEFINED;
        let n = argc.min(params);
        for i in 0..n {
            self.regs[new_base + 1 + i] = Value::from_bits(unsafe { args.add(i).read_volatile() });
        }

        // Run this activation on the interpreter via a transient frame. Depth is
        // held ELEVATED across the whole run (we only restore it after), so any
        // self-call inside stays interpreted (the dispatch gate sees depth != 0)
        // and the recursion can't re-enter native → no livelock; frames grow to
        // MAX_FRAMES → RangeError on runaway.
        self.jit_recurse_depth += 1;
        self.frames.push(Frame {
            super_done: false,
            args_obj: u32::MAX,
            eval_scope: u32::MAX,
            arg_win: u32::MAX,
            argc: 0,
            is_eval: false,
            construct_this: false,
            gen: u32::MAX,
            func: func_id,
            base: new_base,
            ip: 0,
            ret_dst: 0,
            closure: NO_CLOSURE,
            handlers: Vec::new(),
            new_target: Value::UNDEFINED,
            callee: Value::UNDEFINED,
        });
        let stop = self.frames.len() - 1;
        let r = self.run_loop(stop);
        self.jit_recurse_depth -= 1;
        // SAFETY: restore the entry length (allocation unchanged, slots valid).
        unsafe {
            self.regs.set_len(saved_len);
        }
        match r {
            Ok(v) => v.bits(),
            // Threw (e.g. RangeError): leave it in pending_throw and signal the
            // native caller to unwind; the top-level interpreter re-raises it.
            Err(_) => crate::codegen::SELF_CALL_DEOPT,
        }
    }

    /// The Tier C CROSS-CALL fast path (B83), behind the `jit_cross_call` FFI
    /// helper: a compiled body's `Call` site dispatches a Tier-C-compiled plain
    /// callee native→native. Mutual recursion (`pExpr → pTerm → pFactor →
    /// pExpr`) then runs as native calls through this thin helper instead of
    /// paying `ic_call` + `setup_call` + `frames.push` + a nested `run_loop`
    /// per hop (~64ns/call measured; the whole `parse-large-js` parse phase).
    ///
    /// Resolution: the callee's live Value (read from the caller's register by
    /// the emitted site) is resolved HERE, each call, straight off the heap
    /// object — `Func`/`Closure` → func id. Rebinding the global mid-run makes
    /// the register hold a different Value, which resolves to the new function
    /// (or deopts) — the same observable behaviour as the interpreter's
    /// identity-guarded IC.
    ///
    /// Eligibility (everything else returns `SELF_CALL_DEOPT`, and the emitted
    /// site falls through to the unchanged `call_ic` helper, a pure prefix):
    /// * the resolved function has a live cross entry (Tier-C compiled — which
    ///   already excludes generators/async and rest/`arguments` bodies, and
    ///   never bakes a Tier A self-binding assumption);
    /// * an arrow is a real Closure and its captured `this` is copied into reg
    ///   0 before entry (ordinary functions retain the strict/sloppy binding);
    /// * its direct global routes still validate (the `try_run_jit` entry
    ///   check, which this path would otherwise skip);
    /// * the caller's window is the TOP of the live register file (it always
    ///   is — `setup_call` and this helper both leave `len` at the window end
    ///   — but a mismatch deopts rather than trusts).
    ///
    /// GC: the callee window is exposed under `self.regs.len()` BEFORE the
    /// callee runs (zero-filling resize on new ground; `set_len` over the
    /// already-initialized high-water region on the W7 fast fill, with the
    /// may-read-before-write registers explicitly re-zeroed — see the fill
    /// comment in the body), so `len` covers every live native window and the
    /// root set stays complete even when the callee re-enters the interpreter
    /// through its own helpers. Every exposed slot always holds a valid
    /// `Value` (stale at worst — retention-conservative, never forged bits).
    /// `self.regs` never reallocates (`regs_would_overflow` guard + pinned
    /// capacity), so the caller's window pointer stays valid.
    ///
    /// Depth: shares `jit_call_depth` / `JIT_REGION_CALL_MAX` with the region
    /// call helpers (each level is a real Rust/native stack frame); past the
    /// cap the call deopts to the interpreter's flat frames, which enforce
    /// MAX_FRAMES → catchable RangeError.
    #[cfg(jit_native)]
    pub(crate) fn jit_cross_call_impl<const SAME_PROTO_ARROW2: bool>(
        &mut self,
        caller_base_ptr: *const u64,
        args: *const u64,
        packed: u64,
        callee_bits: u64,
        method_this: Option<Value>,
    ) -> u64 {
        use crate::codegen::{CALL_THREW, SELF_CALL_DEOPT};
        // Preserve the generic helper's historical early depth guard. The
        // specialized instantiation instead resolves its immutable descriptor
        // first, so a later different-fid value declines without even the
        // internal `osr_deopt_exempt` mutation.
        if !SAME_PROTO_ARROW2 && self.at_call_cap() {
            crate::vm::helpers_misc::crossstats::decline(
                crate::vm::helpers_misc::crossstats::DECL_DEPTH,
            );
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        // The exact same-prototype arrow lane uses the otherwise-unused high
        // half for its immutable FuncProto id and the low half for the baked
        // callee window. The generic instantiation retains the historical
        // `(caller_regs << 16) | argc` layout byte-for-byte.
        let argc = if SAME_PROTO_ARROW2 {
            2
        } else {
            (packed & 0xFFFF) as usize
        };
        let caller_regs = ((packed >> 16) & 0xFFFF) as usize;
        let expected_fid = (packed >> 32) as u32;
        let expected_reg_count = (packed & 0xFFFF) as usize;
        let cv = Value::from_bits(callee_bits);
        if !cv.is_heap() {
            crate::vm::helpers_misc::crossstats::decline(
                crate::vm::helpers_misc::crossstats::DECL_CALLEE_KIND,
            );
            return SELF_CALL_DEOPT;
        }
        // One match resolves everything the call needs from the callee object:
        // proto id, arrow `this`, and the B189 activation upvalue base — the
        // this-bind and activation-entry paths below must NOT re-touch the
        // heap for what this already read.
        let (fid, closure, lex_this_val, upvals_raw) = match self.heap.get(cv.heap_index()) {
            HeapObj::Func(id) => (*id, NO_CLOSURE, Value::UNDEFINED, 0u64),
            HeapObj::Closure {
                func,
                this_val,
                upvalues,
                ..
            } => (
                *func,
                cv.heap_index(),
                *this_val,
                crate::heap::encode_upvals_mirror(cv.heap_index(), upvalues),
            ),
            HeapObj::Native(crate::vm::native::STR_FROM_CODE_POINT)
                if !SAME_PROTO_ARROW2 && argc == 1 =>
            {
                #[cfg(feature = "instrument")]
                if self.jit.metered() {
                    return SELF_CALL_DEOPT;
                }
                let a0 = Value::from_bits(unsafe { *args });
                if a0.is_int() {
                    let i = a0.as_int();
                    if (0..128).contains(&i) {
                        return Value::heap(i as u32).bits();
                    }
                    if (128..=0x10FFFF).contains(&i) {
                        let mut out = Vec::with_capacity(4);
                        crate::heap::wtf8_push_cp(&mut out, i as u32);
                        return Value::heap(
                            self.heap.alloc_js(crate::heap::JsStr::from_wtf8(out)),
                        )
                        .bits();
                    }
                }
                return SELF_CALL_DEOPT;
            }
            HeapObj::Native(crate::vm::native::STR_FROM_CHAR_CODE)
                if !SAME_PROTO_ARROW2 && argc == 1 =>
            {
                #[cfg(feature = "instrument")]
                if self.jit.metered() {
                    return SELF_CALL_DEOPT;
                }
                let a0 = Value::from_bits(unsafe { *args });
                if a0.is_int() {
                    let u = (a0.as_int() as u32) & 0xFFFF;
                    if u < 128 {
                        return Value::heap(u).bits();
                    }
                }
                return SELF_CALL_DEOPT;
            }
            _ => {
                crate::vm::helpers_misc::crossstats::decline(
                    crate::vm::helpers_misc::crossstats::DECL_CALLEE_KIND,
                );
                return SELF_CALL_DEOPT;
            }
        };
        // Same FuncProto does not make every dynamic activation equivalent: a
        // closure created under direct eval carries a live EvalScope, and a
        // realm-tagged closure needs OrdinaryCall's realm transition. These
        // map checks are read-only and empty-map gated on the root-realm hot
        // path, so every specialized decline remains a pure prefix.
        if SAME_PROTO_ARROW2
            && (fid != expected_fid
                || closure == NO_CLOSURE
                || expected_reg_count == 0
                || (!self.realm_global_objs.is_empty() && self.current_realm_id().is_some())
                || (!self.obj_realm.is_empty() && self.get_function_realm(cv) != 0)
                || (!self.closure_eval_scope.is_empty()
                    && self.closure_eval_scope.contains_key(&closure)))
        {
            crate::vm::helpers_misc::crossstats::decline(
                crate::vm::helpers_misc::crossstats::DECL_SP2_GUARD,
            );
            return SELF_CALL_DEOPT;
        }
        if SAME_PROTO_ARROW2 && self.at_call_cap() {
            crate::vm::helpers_misc::crossstats::decline(
                crate::vm::helpers_misc::crossstats::DECL_DEPTH,
            );
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        // B272: a handler-op body's entry is flagged `needs_frame`; only this
        // generic instantiation can honour it (the specialized arrow lane
        // keeps its frame-free contract and declines).
        let (entry, uninit_mask, json_walk, markdown_inline, needs_frame) =
            match self.jit.cross_entry_framed(fid) {
                Some((e, m, j, md, nf)) if !(nf && SAME_PROTO_ARROW2) => (e, m, j, md, nf),
                _ => {
                crate::vm::helpers_misc::crossstats::decline(
                    crate::vm::helpers_misc::crossstats::DECL_NO_ENTRY,
                );
                if !SAME_PROTO_ARROW2 && argc <= 8 && self.is_suspending_fid(fid) {
                    let this = method_this.unwrap_or(Value::UNDEFINED);
                    return self.jit_start_suspending_args(fid, closure, cv, this, args, argc);
                }
                // Read once: this is the decline every call to a callee
                // without an entry takes, and an environment read per call
                // (a UTF-16 conversion and a system call on Windows) was a
                // tenth of such a call's time.
                static DECLLOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                if *DECLLOG.get_or_init(|| crate::env_var_os("ZIPP_DECLLOG").is_some()) {
                    eprintln!(
                        "[decl] no-entry fid={fid} compiled={} sp2={}",
                        self.jit.get(fid).is_some(),
                        SAME_PROTO_ARROW2
                    );
                }
                return SELF_CALL_DEOPT;
            }
        };
        // The entry checks `try_run_jit` performs and a direct call would skip:
        // direct global routes can be invalidated by `delete` / defineProperty
        // on globalThis (Tier C never records a self-binding, so that check is
        // structurally unnecessary — asserted at install).
        if self.global_route_epoch != 0
            && !self.jit.cross_route_ok(fid, self.global_route_epoch)
        {
            if !self.jit_globals_still_routable(fid) {
                crate::vm::helpers_misc::crossstats::decline(
                    crate::vm::helpers_misc::crossstats::DECL_ROUTABLE,
                );
                return SELF_CALL_DEOPT;
            }
            self.jit.refresh_cross_route_epoch(fid, self.global_route_epoch);
        }
        // GC safe point — the frame-transition parity point. The route this
        // path replaces ran `maybe_gc` in `dispatch_body` on EVERY call's frame
        // push; without this, a hot loop whose only safe points were its call
        // transitions defers collection for the loop's whole lifetime and the
        // heap balloons (regex-log-scan's corpus-gen: 74 collections → 1, avg
        // live slots 199k → 7.4M, and every subsequent versions/IC access pays
        // the locality bill — measured +9% on the row, all charged to jit-mem).
        // Safe here for the same reason it is safe in `dispatch_body`: every
        // live Value sits in regs[0..len]/globals/frames/side-tables (the
        // callee Value is still in the caller's register; `args` point into the
        // caller's window), no native helper is mid-flight, and the collector
        // is non-moving. The calling region refetches r13/r14 after this
        // helper, so a versions-array reallocation cannot dangle its pins.
        // Cost when no collection is due: two field compares.
        self.maybe_gc();
        // Exact recursive JSON-tree walk: the plan is attached only to the
        // closed bytecode shape and unmetered Tier-C bodies. The reducer first
        // validates the complete graph and numeric globals, and commits no
        // effect on a decline, so falling through here re-runs instruction 0
        // exactly like any other guarded cross-call prefix.
        if !SAME_PROTO_ARROW2 && argc == 1 {
            if let Some(plan) = json_walk {
                let root = Value::from_bits(unsafe { *args });
                let reduced = {
                    let _prof = crate::vm::prof::enter(crate::vm::prof::Phase::Jit);
                    self.json_walk_reduce(plan, cv, root)
                };
                if let Some(bits) = reduced {
                    return bits;
                }
            }
            // Exact ASCII Markdown inline scanner: the compile-time plan pins
            // the complete source, while the reducer revalidates the live
            // escape helper and String intrinsics. A decline has no effects and
            // executes instruction 0 through the normal entry below.
            // This prefix runs before the callee frame exists, so primitive
            // method resolution still reflects the caller realm. Admit only a
            // main-realm callee reached from main-realm code; realm calls fall
            // through and install their proper execution context first.
            // The plan is asked for first: almost no callee has one, and the
            // two realm lookups ran on every one-argument call for nothing.
            if let Some(plan) = markdown_inline {
                if self.current_realm_id().is_none() && self.get_function_realm(cv) == 0 {
                    let input = Value::from_bits(unsafe { *args });
                    let reduced = {
                        let _prof = crate::vm::prof::enter(crate::vm::prof::Phase::Jit);
                        self.markdown_inline_reduce(plan, input)
                    };
                    if let Some(bits) = reduced {
                        return bits;
                    }
                }
            }
        }
        let (lexical_this, is_strict, reg_count, params, rest_reg) = if SAME_PROTO_ARROW2 {
            (true, true, expected_reg_count, 2, None)
        } else {
            let proto = self.func(fid as usize);
            (
                proto.lexical_this,
                proto.is_strict,
                (proto.reg_count as usize).max(1),
                proto.param_count as usize,
                proto.rest_reg,
            )
        };
        // A rest body (Tier C compiles them): its array register must lie in
        // the window, or the call takes the framed route, which builds it.
        if rest_reg.is_some_and(|r| r as usize >= reg_count) {
            return SELF_CALL_DEOPT;
        }
        // OrdinaryCallBindThis for a plain `f()` (`this` = undefined): a strict
        // callee binds undefined; a sloppy one binds its realm's global object.
        let this_v = if lexical_this {
            // The callee match above already read the closure's captured
            // `this` (`closure` IS `cv.heap_index()` whenever it is not
            // NO_CLOSURE, and that match yielded `fid`).
            if closure == NO_CLOSURE {
                crate::vm::helpers_misc::crossstats::decline(
                    crate::vm::helpers_misc::crossstats::DECL_THIS_BIND,
                );
                return SELF_CALL_DEOPT;
            }
            lex_this_val
        } else if let Some(recv) = method_this {
            // The method-cross prefix admits only heap-object receivers. For an
            // ordinary strict or sloppy function, OrdinaryCallBindThis therefore
            // preserves that exact receiver (no primitive boxing/global
            // substitution is needed). Arrows take the branch above instead.
            recv
        } else if is_strict {
            Value::UNDEFINED
        } else if self.global_this != 0 {
            Value::heap(self.callee_this_global(cv))
        } else {
            crate::vm::helpers_misc::crossstats::decline(
                crate::vm::helpers_misc::crossstats::DECL_THIS_BIND,
            );
            return SELF_CALL_DEOPT;
        };
        // The callee window sits contiguously above the caller's, which must be
        // the top of the live register file (see the doc note).
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let caller_base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let new_base = caller_base + caller_regs;
        if new_base != self.regs.len() {
            crate::vm::helpers_misc::crossstats::decline(
                crate::vm::helpers_misc::crossstats::DECL_CONTIG,
            );
            return SELF_CALL_DEOPT;
        }
        let needed = new_base + reg_count;
        if self.regs_would_overflow(needed) {
            let e = self.alloc_error_from_message("RangeError: Maximum call stack size exceeded");
            self.pending_throw = Some(e);
            self.osr_deopt_exempt = true;
            return CALL_THREW;
        }
        // Window init. The interpreter zero-fills the whole window (a body may
        // legally read an unwritten local as `undefined`); re-zeroing all
        // `reg_count` slots per call measured ~2.7ns of the ~19ns cross-call
        // residual (W7 census). When the window lies UNDER the high-water mark
        // (`regs_hw` — every slot below it was zero-initialized once and has
        // only ever been overwritten with live `Value`s since), expose it with
        // `set_len` and zero ONLY what the callee can observe as uninitialized:
        //   * the compile-time may-read-before-write register set
        //     (`cross_uninit_mask`, a must-def dataflow over the CLOSED Tier-C
        //     op set). Callees up to 64 registers use the inline `u64`; wide
        //     callees use JIT-owned words looked up below. Missing or malformed
        //     metadata declines to full fill. Every other register is proven
        //     def-before-use on every path from entry, and Tier C stores every
        //     def to the window (memory tier), so an interpreter resume after
        //     a mid-body bail sees the same defs.
        //   * missing arguments `[1+n, 1+params)` — the dataflow assumes params
        //     are entry-defined; short calls must make that true.
        // GC-COMPLETENESS (the B117 argument, unchanged): `len` spans the
        // window BEFORE the callee runs, and every exposed slot holds a valid
        // (possibly stale) `Value` — the root set stays complete, merely
        // over-approximate, exactly like the `jit_self_call_impl` precedent.
        // The safe point above ran at `len == new_base`, so no stale slot is
        // ever scanned before this call's own `this`/args land.
        let n = argc.min(params);
        // Fetch the wide words only AFTER `maybe_gc`: the slice is JIT-owned
        // and consumed before native/user code can compile or evict anything.
        // Its exact length is a defensive consistency check against the live
        // immutable proto; a mismatch takes the ordinary full-fill arm.
        let wide_uninit_mask = if uninit_mask == u64::MAX {
            self.jit
                .cross_wide_uninit_mask(fid)
                .filter(|mask| mask.len() == reg_count.div_ceil(64))
        } else {
            None
        };
        if (uninit_mask != u64::MAX || wide_uninit_mask.is_some()) && needed <= self.regs_hw {
            // SAFETY: needed ≤ regs_hw ≤ capacity; [0..regs_hw] was initialized
            // by an earlier resize and the buffer is pinned, so these slots are
            // live, valid `Value`s.
            unsafe { self.regs.set_len(needed) };
            if uninit_mask != u64::MAX {
                let mut m = uninit_mask;
                while m != 0 {
                    let r = m.trailing_zeros() as usize;
                    self.regs[new_base + r] = Value::UNDEFINED;
                    m &= m - 1;
                }
            } else if let Some(mask) = wide_uninit_mask {
                for (word_index, word) in mask.iter().copied().enumerate() {
                    let mut m = word;
                    while m != 0 {
                        let r = word_index * 64 + m.trailing_zeros() as usize;
                        if r < reg_count {
                            self.regs[new_base + r] = Value::UNDEFINED;
                        }
                        m &= m - 1;
                    }
                }
            }
            for r in (1 + n)..(1 + params) {
                self.regs[new_base + r] = Value::UNDEFINED;
            }
            crate::vm::helpers_misc::crossstats::fill_fast();
        } else {
            // Full zero-fill: new ground past the high-water mark, or the
            // analysis declined (`ZIPP_NO_CROSSCALL2` forces this arm for all
            // callees; `ZIPP_NO_CROSSCALL_WIDE_MASK` forces it for >64 regs).
            self.regs.resize(needed, Value::UNDEFINED);
            self.bump_regs_hw(needed);
            crate::vm::helpers_misc::crossstats::fill_full();
        }
        self.regs[new_base] = this_v;
        for i in 0..n {
            // SAFETY: args points to `argc` valid Value bits (the caller's
            // staged contiguous arg registers); n ≤ argc.
            self.regs[new_base + 1 + i] = Value::from_bits(unsafe { args.add(i).read_volatile() });
        }
        // A rest parameter: the arguments past the parameters, in a fresh
        // Array, as `setup_call` builds it. Written after the fill (the
        // must-def analysis sees the register read before any def, so the
        // fill zeroed it). The window is exposed, so the array is rooted the
        // moment it lands; no safe point runs before the callee's own.
        if let Some(rreg) = rest_reg {
            let from = self.func(fid as usize).rest_from().min(argc);
            let extra_len = argc - from;
            let extra = if extra_len == 0 {
                Vec::new()
            } else {
                let mut v = self.heap.take_arr_buf(extra_len);
                for i in from..argc {
                    // SAFETY: as above; i < argc.
                    v.push(Value::from_bits(unsafe { *args.add(i) }));
                }
                v
            };
            let arr = self.heap.alloc_array_settled(extra);
            self.regs[new_base + rreg as usize] = Value::heap(arr);
        }
        // A callee that uses `arguments` for its length alone.
        if !SAME_PROTO_ARROW2 {
            let areg = self.jit.cross_areg(fid) as usize;
            if areg != 0 && areg < reg_count {
                self.regs[new_base + areg] = Value::int(argc as i32);
            }
        }
        // B272: a handler-op body runs FRAME-BACKED. Its `push_finally` /
        // `pop_finally` helpers write the ACTIVE frame's handler stack, so the
        // callee's own `Frame` — exactly the record the bail path below
        // materializes, at ip 0 — goes on before native entry. A clean native
        // return pops it; a bail or throw finishes the activation the way the
        // framed route does, over the same frame. What this skips is the
        // framed route's `setup_call` + `run_loop` + `dispatch_body` prologue
        // per call — the interpreter trampoline that made every call into a
        // `for...of`-bearing body cost several times a native cross call.
        if needs_frame {
            if self.frames.len() >= MAX_FRAMES {
                // Let the framed route raise the exact RangeError.
                self.regs.truncate(new_base);
                crate::vm::helpers_misc::crossstats::decline(
                    crate::vm::helpers_misc::crossstats::DECL_DEPTH,
                );
                self.osr_deopt_exempt = true;
                return SELF_CALL_DEOPT;
            }
            let arg_win = unsafe { args.offset_from(regs_base) } as u32;
            let new_target = std::mem::replace(&mut self.pending_new_target, Value::UNDEFINED);
            self.frames.push(Frame {
                super_done: false,
                args_obj: u32::MAX,
                eval_scope: u32::MAX,
                arg_win,
                argc: argc as u16,
                is_eval: false,
                construct_this: false,
                gen: u32::MAX,
                func: fid,
                base: new_base,
                ip: 0,
                ret_dst: 0,
                closure,
                handlers: Vec::new(),
                new_target,
                callee: cv,
            });
        }
        self.jit.hot.call_depth += 1;
        let regs_ptr = unsafe { self.regs.as_mut_ptr().add(new_base) } as *mut u64;
        let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
        // SAFETY: `entry` is `fid`'s Tier-C win64 code (mmap'd, never moves);
        // the window has `reg_count` valid slots; vm is valid.
        let activation_token = match self.enter_tierc_activation(
            closure,
            cv.heap_index(),
            !needs_frame,
            upvals_raw,
        ) {
            Some(token) => token,
            None => {
                // All window writes are scratch above the caller. Keep the
                // initialized high-water mark (those slots remain valid), but
                // hide the window and take the emitted call site's ordinary
                // Frame-backed fallback before native/user effects.
                if needs_frame {
                    self.frames.pop();
                }
                self.regs.truncate(new_base);
                self.jit.hot.call_depth -= 1;
                    crate::vm::helpers_misc::crossstats::decline(
                        crate::vm::helpers_misc::crossstats::DECL_ACTIVATION,
                    );
                    self.osr_deopt_exempt = true;
                    return SELF_CALL_DEOPT;
                }
            };
        let (bits, bail) = {
            let _prof = crate::vm::prof::enter(crate::vm::prof::Phase::Jit);
            unsafe {
                #[cfg(target_arch = "aarch64")]
let f = |a0: *mut u64, a1: *mut u32, a2: *mut core::ffi::c_void| -> u64 { #[allow(unused_unsafe)] unsafe { crate::codegen::a64::enter(entry as usize, [a0 as u64, a1 as u64, a2 as u64, 0, 0, 0, 0]) as u64 } };
#[cfg(not(target_arch = "aarch64"))]
let f: extern "efiapi" fn(*mut u64, *mut u32, *mut core::ffi::c_void) -> u64 =
                    core::mem::transmute(entry);
                let mut b: u32 = crate::codegen::NO_BAIL;
                let route = self.route_run_begin();
                let r = f(regs_ptr, &mut b as *mut u32, vm_ptr);
                self.route_run_end(route);
                (r, b)
            }
        };
        self.leave_tierc_activation(activation_token);
        let out = if bail == crate::codegen::NO_BAIL {
            debug_assert!(
                !self.has_lazy_handlers(new_base),
                "a clean return defers no handler push"
            );
            if needs_frame {
                // B272: the native body completed; its frame carried no live
                // handler (the brackets are balanced on a normal completion).
                let popped = self.frames.pop();
                debug_assert!(
                    popped.as_ref().is_some_and(|f| f.base == new_base && f.func == fid),
                    "B272: the frame-backed cross activation must pop its own frame"
                );
                // Its handler buffer's storage, for another frame's first
                // push, as the interpreter's return keeps it (`handler_pool`):
                // a for-of in the callee allocated and freed one per call.
                if let Some(mut f) = popped {
                    if f.handlers.capacity() != 0 {
                        crate::vm::handler_pool::give(&mut self.handler_pool, std::mem::take(&mut f.handlers));
                    }
                }
            }
            self.regs.truncate(new_base);
            bits
        } else if needs_frame {
            // B272: the frame is already in place — finish the activation on
            // the interpreter exactly as the framed route would: a pending
            // throw first unwinds to a handler AT OR ABOVE this frame (a
            // `finally` in the body runs here; none means the frame is
            // popped and the region exits to unwind), a guard bail resumes at
            // the recorded ip.
            let stop = self.frames.len() - 1;
            self.frames[stop].ip = bail as usize;
            #[cfg(not(target_arch = "wasm32"))]
            if self.pending_throw.is_none() && crate::vm::dispatch::interp_stats::enabled() {
                crate::vm::dispatch::interp_stats::bump_region(fid, u32::MAX, bail);
            }
            let resumable = match self.pending_throw {
                Some(tv) => {
                    if self.unwind_to_handler(tv, stop) {
                        self.pending_throw = None;
                        true
                    } else {
                        false
                    }
                }
                None => true,
            };
            if resumable {
                match self.run_loop(stop) {
                    Ok(v) => {
                        self.regs.truncate(new_base);
                        v.bits()
                    }
                    Err(_) => {
                        self.osr_deopt_exempt = true;
                        CALL_THREW
                    }
                }
            } else {
                self.osr_deopt_exempt = true;
                CALL_THREW
            }
        } else if self.pending_throw.is_some() && !self.has_lazy_handlers(new_base) {
            // The callee's own (deeper) call threw and its native code
            // signalled unwind via a bail with the throw pending (the
            // `try_run_jit` (b) case): unwind, never resume.
            self.regs.truncate(new_base);
            self.osr_deopt_exempt = true;
            CALL_THREW
        } else {
            // Guard bail mid-body, or a throw out of a lazy bracket whose
            // handler push waits for this frame (`jit_lazy_push`): finish this
            // activation on the interpreter over the SAME window via a
            // transient frame (regs stay as the native code left them; ip =
            // the recorded resume point). A throw first unwinds to the
            // handlers the frame adopted, as the frame-backed route above.
            if self.frames.len() >= MAX_FRAMES {
                self.drop_lazy_handlers(new_base);
                let e =
                    self.alloc_error_from_message("RangeError: Maximum call stack size exceeded");
                self.pending_throw = Some(e);
                self.regs.truncate(new_base);
                self.jit.hot.call_depth -= 1;
                self.osr_deopt_exempt = true;
                return CALL_THREW;
            }
            let arg_win = unsafe { args.offset_from(regs_base) } as u32;
            let new_target = std::mem::replace(&mut self.pending_new_target, Value::UNDEFINED);
            self.frames.push(Frame {
                super_done: false,
                args_obj: u32::MAX,
                eval_scope: u32::MAX,
                arg_win,
                argc: argc as u16,
                is_eval: false,
                construct_this: false,
                gen: u32::MAX,
                func: fid,
                base: new_base,
                ip: bail as usize,
                ret_dst: 0,
                closure,
                handlers: Vec::new(),
                new_target,
                callee: cv,
            });
            let stop = self.frames.len() - 1;
            self.adopt_lazy_handlers(stop);
            if self.finish_lazy_throw(stop) {
                #[cfg(not(target_arch = "wasm32"))]
                if crate::vm::dispatch::interp_stats::enabled() {
                    crate::vm::dispatch::interp_stats::bump_region(fid, u32::MAX, bail);
                }
                match self.run_loop(stop) {
                    Ok(v) => {
                        self.regs.truncate(new_base);
                        v.bits()
                    }
                    Err(_) => {
                        // pending_throw is set; the native chain unwinds and the
                        // enclosing interpreter dispatches it to a handler.
                        self.osr_deopt_exempt = true;
                        CALL_THREW
                    }
                }
            } else {
                self.osr_deopt_exempt = true;
                CALL_THREW
            }
        };
        self.jit.hot.call_depth -= 1;
        out
    }

    /// Pure, allocation-free preflight for the direct own-data `CallMethod`
    /// prefix. It returns `(cross-call packing, live callee bits, receiver bits)`
    /// only when an existing IC OwnData way's hidden-class shape, exact slot/key
    /// and descriptor still match and the LIVE slot value is a plain user
    /// Func/Closure with a Tier-C entry. No IC fill, GC, allocation or user code
    /// occurs here, so a panic/decline may safely replay the unchanged method op.
    ///
    /// Pointer validation deliberately uses integer bounds rather than
    /// `offset_from`: malformed helper arguments fail closed instead of invoking
    /// pointer-provenance UB. Generated code always supplies the pinned caller
    /// window and its instruction-declared argument subwindow.
    #[cfg(jit_native)]
    pub(crate) fn jit_cross_own_method_preflight(
        &self,
        caller_base_ptr: *const u64,
        args: *const u64,
        packed_fip: u64,
    ) -> Option<(u64, u64, u64)> {
        let func_id = (packed_fip >> 32) as u32;
        let ip = packed_fip as u32 as usize;
        let proto = self.main_func(func_id as usize).or_else(|| {
            self.loader_module_func(func_id)
                .then(|| self.func(func_id as usize))
        })?;
        let Instr::CallMethod {
            obj,
            name,
            arg_base,
            argc,
            ..
        } = *proto.code.get(ip)?
        else {
            return None;
        };
        let key = proto.string_constants.get(name as usize)?;
        let caller_regs = proto.reg_count.max(1) as usize;
        let obj = obj as usize;
        let arg_base = arg_base as usize;
        let argc = argc as usize;
        if obj >= caller_regs
            || arg_base > caller_regs
            || argc > caller_regs.saturating_sub(arg_base)
        {
            return None;
        }

        let regs_start = self.regs.as_ptr() as usize;
        let regs_bytes = self.regs.len().checked_mul(core::mem::size_of::<u64>())?;
        let regs_end = regs_start.checked_add(regs_bytes)?;
        let caller_addr = caller_base_ptr as usize;
        if caller_addr < regs_start
            || caller_addr > regs_end
            || (caller_addr - regs_start) % core::mem::size_of::<u64>() != 0
        {
            return None;
        }
        let base = (caller_addr - regs_start) / core::mem::size_of::<u64>();
        if caller_regs > self.regs.len().saturating_sub(base) {
            return None;
        }
        let expected_args = caller_addr.checked_add(arg_base.checked_mul(8)?)?;
        if args as usize != expected_args {
            return None;
        }

        let recv = self.get(base, obj as u16);
        let (fid, _closure, callee) =
            self.ic_call_method_own_data_cached(func_id, ip, recv, key)?;
        self.jit.cross_entry(fid)?;
        let packed = argc as u64 | ((caller_regs as u64) << 16);
        Some((packed, callee.bits(), recv.bits()))
    }

    /// The callee the `CallMethod` at `packed_fip` reaches for the receiver
    /// `recv_bits`, as the interpreter's method cache resolves it (a class
    /// method, an own one), with nothing called: the emitted class-method lane
    /// guards its fid and calls it natively (`emit_cross3_call`). The lookup
    /// half of `jit_cross_method_call_impl`, without its helper-driven call.
    /// `SELF_CALL_DEOPT` for a primitive receiver or a member the cache does
    /// not resolve to a user function, before any effect.
    #[cfg(jit_native)]
    pub(crate) fn jit_method_callee_impl(&mut self, recv_bits: u64, packed_fip: u64) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        let func_id = (packed_fip >> 32) as u32;
        let ip = packed_fip as u32 as usize;
        let recv = Value::from_bits(recv_bits);
        if !recv.is_heap() {
            return SELF_CALL_DEOPT;
        }
        // A `Func`/`Closure` receiver (e.g. `fn.apply`, `fn.bind`, or a
        // declined `fn.call`) is never an `ObjMap` object — decline immediately
        // before probing method ICs (`ic_call_method_mirror`/`ic_call_method`).
        #[cfg(not(feature = "safe-sandbox"))]
        {
            let rmir = self.heap.hot_mirror_of(recv.heap_index());
            if rmir.fid < crate::heap::FID_MIRROR_STR {
                return SELF_CALL_DEOPT;
            }
        }
        // The class method this site last resolved, under the cache's own
        // guards: ahead of decoding the instruction and walking the cache's
        // tables, which took the lookup to over 300 instructions a call.
        let way = crate::vm::method_memo_way(packed_fip);
        if let Some(m) = self.jit_method_memo.get(way) {
            if m.packed_fip == packed_fip
                && self.ic_class_method_guards_hold(recv, m.recv_shape, m.class, m.ver, m.epoch)
            {
                return m.callee;
            }
        }
        // Fast mirror lookup for both ClassMethod and stamped/multi-way ProtoData
        // before decoding the instruction or touching `Heap::objs`.
        #[cfg(not(feature = "safe-sandbox"))]
        if let Some((_fid, _closure, callee)) = self.ic_call_method_mirror(func_id, ip, recv) {
            if let Some(Instr::CallMethod { name, .. }) =
                self.func(func_id as usize).code.get(ip).copied()
            {
                if let Some(key) = self
                    .func(func_id as usize)
                    .string_constants
                    .get(name as usize)
                {
                    let key = key.as_str();
                    crate::vm::helpers_misc::warm_mega_method_memo(self, recv, func_id, name, key);
                }
            }
            return callee.bits();
        }
        // `func()` borrows for the program's lifetime (as in
        // `jit_cross_method_call_impl`).
        let (name, key) = {
            let proto = self.func(func_id as usize);
            let Some(Instr::CallMethod { name, .. }) = proto.code.get(ip).copied() else {
                return SELF_CALL_DEOPT;
            };
            let Some(key) = proto.string_constants.get(name as usize) else {
                return SELF_CALL_DEOPT;
            };
            (name, key.as_str())
        };
        let Some((_fid, _closure, callee)) = self.ic_call_method(func_id, ip, recv, key) else {
            return crate::vm::helpers_misc::warm_mega_method_memo(self, recv, func_id, name, key)
                .map_or(SELF_CALL_DEOPT, Value::bits);
        };
        crate::vm::helpers_misc::warm_mega_method_memo(self, recv, func_id, name, key);
        if crate::vm::method_memo_enabled() {
            if let Some((recv_shape, class, ver, epoch)) = self.ic_class_method_guards(func_id, ip, recv, callee) {
                if self.jit_method_memo.is_empty() {
                    self.jit_method_memo =
                        vec![crate::vm::MethodMemo::default(); crate::vm::METHOD_MEMO_WAYS].into_boxed_slice();
                }
                self.jit_method_memo[way] = crate::vm::MethodMemo {
                    packed_fip,
                    recv_shape,
                    class,
                    ver,
                    epoch,
                    callee: callee.bits(),
                };
            }
        }
        callee.bits()
    }

    /// The class getter a `GetProp` reads for `recv` (`q.size`), resolved and
    /// not called, for the emitted getter lane: Tier C guards its fid and
    /// calls it natively with the receiver as `this`. Served from the class
    /// lane's memo (`jit_method_memo`, keyed by the site) under the cache's
    /// own guards, else from the site's `ClassGetter` way serving `recv`
    /// (`ic_class_getter_guards`), which it then memoizes. A primitive or
    /// dictionary receiver, an own property of the key, a stale class or
    /// prototype epoch, or a getter that is not a plain user function:
    /// `SELF_CALL_DEOPT`, before any effect.
    #[cfg(jit_native)]
    pub(crate) fn jit_getter_callee_impl(&mut self, recv_bits: u64, packed_fip: u64) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        let recv = Value::from_bits(recv_bits);
        if !recv.is_heap() {
            return SELF_CALL_DEOPT;
        }
        // A `Func`/`Closure` receiver (e.g. `fn.apply`, `fn.bind`, or a
        // declined `fn.call`) is never an `ObjMap` object — decline immediately
        // before probing method ICs (`ic_call_method_mirror`/`ic_call_method`).
        #[cfg(not(feature = "safe-sandbox"))]
        {
            let rmir = self.heap.hot_mirror_of(recv.heap_index());
            if rmir.fid < crate::heap::FID_MIRROR_STR {
                return SELF_CALL_DEOPT;
            }
        }
        let way = crate::vm::method_memo_way(packed_fip);
        if let Some(m) = self.jit_method_memo.get(way) {
            if m.packed_fip == packed_fip
                && self.ic_class_method_guards_hold(recv, m.recv_shape, m.class, m.ver, m.epoch)
            {
                return m.callee;
            }
        }
        let func_id = (packed_fip >> 32) as u32;
        let ip = packed_fip as u32 as usize;
        // Megamorphic class-getter fallback before the 4-way IC: handles
        // polymorphic DOM node hierarchies without deopting past 4 shapes.
        #[cfg(not(feature = "safe-sandbox"))]
        let memo_hit: Option<(u32, u32, u32, u32, Value)> = if self.deferred_ns_nonempty == 0 {
            let mir = self.heap.hot_mirror_of(recv.heap_index());
            if mir.shape != crate::shape::DICT
                && (mir.fid & 0x8000_0000) != 0
                && mir.fid != crate::heap::FID_MIRROR_NONE
            {
                if let Some(Instr::GetProp { name, .. }) =
                    self.func(func_id as usize).code.get(ip).copied()
                {
                    let key_id = self.prop_key_id(func_id, name);
                    let class = mir.fid & 0x7FFF_FFFF;
                    if crate::vm::helpers_misc::shape_prop_memo_is_class_miss(
                        self, mir.shape, key_id,
                    ) {
                        crate::vm::helpers_misc::class_prop_memo_get_getter(self, class, key_id)
                            .map(|bits| {
                                (
                                    mir.shape,
                                    class,
                                    self.heap.version_of(class),
                                    self.class_proto_epoch,
                                    Value::from_bits(bits),
                                )
                            })
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        #[cfg(feature = "safe-sandbox")]
        let memo_hit: Option<(u32, u32, u32, u32, Value)> = None;
        let Some((recv_shape, class, ver, epoch, getter)) =
            memo_hit.or_else(|| self.ic_class_getter_guards(func_id, ip, recv))
        else {
            return SELF_CALL_DEOPT;
        };
        if self.ic_plain_fn(getter).is_none() {
            return SELF_CALL_DEOPT;
        }
        if crate::vm::method_memo_enabled() {
            if self.jit_method_memo.is_empty() {
                self.jit_method_memo =
                    vec![crate::vm::MethodMemo::default(); crate::vm::METHOD_MEMO_WAYS].into_boxed_slice();
            }
            self.jit_method_memo[way] = crate::vm::MethodMemo {
                packed_fip,
                recv_shape,
                class,
                ver,
                epoch,
                callee: getter.bits(),
            };
        }
        getter.bits()
    }

    /// Resolve a live `CallMethod` data property and, when its current value has
    /// a Tier-C cross entry, dispatch it native-to-native with the receiver as
    /// `this`. This is a pure prefix: accessors, proxies/exotics, primitives,
    /// natives and non-callables decline before user code, after which generated
    /// code runs the unchanged generic method helper.
    #[cfg(jit_native)]
    pub(crate) fn jit_cross_method_call_impl(
        &mut self,
        caller_base_ptr: *const u64,
        args: *const u64,
        packed_fip: u64,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;

        let func_id = (packed_fip >> 32) as u32;
        let ip = packed_fip as u32 as usize;
        // `func()` borrows for the program's lifetime, which outlives
        // `&mut self`: the key is borrowed, not copied, for every call.
        let (obj, name, arg_base, argc, caller_regs, key) = {
            let proto = self.func(func_id as usize);
            let Some(Instr::CallMethod {
                obj,
                name,
                arg_base,
                argc,
                ..
            }) = proto.code.get(ip).copied()
            else {
                return SELF_CALL_DEOPT;
            };
            let Some(key) = proto.string_constants.get(name as usize) else {
                return SELF_CALL_DEOPT;
            };
            (obj, name, arg_base, argc, proto.reg_count.max(1), key.as_str())
        };

        // The emitted helper owns both pointers and derives them from the same
        // pinned frame window. Recheck their exact relationship before exposing
        // a callee window; a malformed/stale call fails closed.
        let expected_args = unsafe { caller_base_ptr.add(arg_base as usize) };
        if args != expected_args {
            return SELF_CALL_DEOPT;
        }
        let regs_base = self.regs.as_ptr() as *const u64;
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let recv = self.get(base, obj);
        // A primitive method receiver needs strict/sloppy receiver conversion;
        // leave that richer path to setup_call. The NanoID/ordinary-object lane
        // and the common class/object method lane are heap receivers.
        if let Some(bits) = self.native_site_call(packed_fip, name, recv, base, arg_base, argc) {
            return bits;
        }
        if !recv.is_heap() {
            return SELF_CALL_DEOPT;
        }
        // A `Func`/`Closure` receiver is never an `ObjMap` object, so no method
        // IC holds it. A function it carries as a property (`_.map(xs)`) is
        // called as a method; anything else (`fn.apply`, `fn.bind`, or a
        // declined `fn.call`) declines before those ICs are probed.
        #[cfg(not(feature = "safe-sandbox"))]
        {
            let rmir = self.heap.hot_mirror_of(recv.heap_index());
            if rmir.fid < crate::heap::FID_MIRROR_STR {
                let Some(callee) = crate::vm::helpers_misc::warm_mega_method_memo(self, recv, func_id, name, key) else {
                    return SELF_CALL_DEOPT;
                };
                let packed = argc as u64 | ((caller_regs as u64) << 16);
                return self.jit_cross_call_impl::<false>(caller_base_ptr, args, packed, callee.bits(), Some(recv));
            }
        }
        if let Some(callee) = self.jit_suspending_method(packed_fip, recv) {
            let packed = argc as u64 | ((caller_regs as u64) << 16);
            return self.jit_cross_call_impl::<false>(caller_base_ptr, args, packed, callee.bits(), Some(recv));
        }
        // `p.then(f)` of a promise nothing was changed about.
        if key == "then"
            && argc != 0
            && matches!(self.heap.get(recv.heap_index()), HeapObj::Promise { .. })
            && !self.jit.metered()
        {
            if let Some(bits) = self.jit_promise_then_run(recv.heap_index(), args, argc.into()) {
                return bits;
            }
        }
        // A class value's static data method (`Probe.make(s)`,
        // `Entity.isEntity(o)`): the method cache keeps no way for a class
        // receiver (`ic_recv_map` wants an object), so these declined to the
        // generic helper, whose member walk and `call_value` ran each call
        // in a nested interpreter loop (43 ns against 4 for a plain call).
        // The interpreter's own lane (`class_static_data_read`) resolves it
        // where it lies; a getter, a non-function or an excluded key keeps
        // the old path.
        #[cfg(not(feature = "safe-sandbox"))]
        let mirror_hit = self.ic_call_method_mirror(func_id, ip, recv);
        #[cfg(feature = "safe-sandbox")]
        let mirror_hit: Option<(u32, u32, Value)> = None;
        let callee = if let Some((fid, _closure, callee)) = mirror_hit {
            // Warmed once: the walk it takes is the whole lookup this helper
            // exists to skip (`mega_method_memo_is_warm`).
            if self.jit.cross_dyn_ok(fid)
                && !crate::vm::helpers_misc::mega_method_memo_is_warm(self, recv, func_id, name)
            {
                crate::vm::helpers_misc::warm_mega_method_memo(self, recv, func_id, name, key);
            }
            callee
        } else if crate::vm::helpers_misc::is_private_key(key) {
            // `recv.#m(...)`: the private method, brand-checked, as the
            // interpreter resolves it (`jit_private_method_callee`); anything
            // else the private call can be keeps the generic helper.
            match self.jit_private_method_callee(func_id, ip, base, recv, name, key) {
                Some(f) => f,
                None => return SELF_CALL_DEOPT,
            }
        } else if matches!(self.heap.get(recv.heap_index()), HeapObj::Class(_)) {
            match self.jit_class_static_callee(recv, key) {
                Some(f) => {
                    if !self.is_suspending_fn(f) {
                        crate::vm::helpers_misc::warm_mega_method_memo(self, recv, func_id, name, key);
                    }
                    f
                }
                None => return SELF_CALL_DEOPT,
            }
        } else if let Some((_fid, _closure, callee)) = {
            self.ic_suspending = Value::UNDEFINED;
            self.ic_call_method(func_id, ip, recv, key)
        } {
            if !crate::vm::helpers_misc::mega_method_memo_is_warm(self, recv, func_id, name) {
                crate::vm::helpers_misc::warm_mega_method_memo(self, recv, func_id, name, key);
            }
            callee
        } else if !self.ic_suspending.is_undefined() {
            let callee = self.ic_suspending;
            self.jit_note_suspending_method(packed_fip, recv, key, callee);
            callee
        } else if let Some(callee) =
            crate::vm::helpers_misc::warm_mega_method_memo(self, recv, func_id, name, key)
        {
            callee
        } else {
            return SELF_CALL_DEOPT;
        };
        let packed = argc as u64 | ((caller_regs as u64) << 16);
        self.jit_cross_call_impl::<false>(caller_base_ptr, args, packed, callee.bits(), Some(recv))
    }

    /// The user function `recv.#m(...)` calls (`key` the private name,
    /// `name` its string constant) from compiled code running `func_id` over
    /// the window at `base`: the site's way-0 private method
    /// (`ic_private_method_way0`), else PrivateMethodCall's resolution for
    /// the running callee (`private_member_from_owner` once the brand check
    /// `private_receiver_ok` passes), which fills that way as the
    /// interpreter's CallMethod does. `None`, with nothing observable done,
    /// for a name that is a private accessor or field, a receiver that fails
    /// the brand check (the generic path throws its TypeError) and a callee
    /// that is not a function of the program. The generic helper resolved the method
    /// without the site on every call and ran it through `call_value`.
    #[cfg(jit_native)]
    fn jit_private_method_callee(
        &mut self,
        func_id: u32,
        ip: usize,
        base: usize,
        recv: Value,
        name: u32,
        key: &str,
    ) -> Option<Value> {
        if !private_cross_enabled() || !recv.is_heap() {
            return None;
        }
        let ctx = self.jit_running_callee(func_id, base)?;
        #[cfg(not(feature = "safe-sandbox"))]
        if let Some(m) = self.ic_private_method_way0(func_id, ip, ctx, recv.heap_index()) {
            return self.is_user_fn(m).then_some(m);
        }
        let site = super::values::private_site(func_id, name);
        let (brand, kind, owner, _) = match self.private_memo_hit(ctx, site) {
            Some(hit) => hit,
            None => self.resolve_private_site(ctx, site, key)?,
        };
        if kind & 1 == 0 || !self.private_receiver_ok(recv, brand, kind, owner) {
            return None;
        }
        let m = self.private_member_from_owner(owner, key, (kind & 8) | 1)?;
        #[cfg(not(feature = "safe-sandbox"))]
        if kind & 8 == 0 && m.is_heap() {
            self.ic_private_method_fill(func_id, ip, ctx, brand, m, recv);
        }
        let _ = ip;
        self.is_user_fn(m).then_some(m)
    }

    /// Whether `v` is a function `jit_cross_call_impl` can call: a plain one,
    /// or one that suspends.
    #[cfg(jit_native)]
    #[inline]
    fn is_user_fn(&self, v: Value) -> bool {
        self.ic_plain_fn(v).is_some() || self.is_suspending_fn(v)
    }

    /// The user function a class value `recv` holds as its static data
    /// method `key`, own or through its `extends` chain, as the interpreter's
    /// class-static lane reads it (`class_static_data_read`); `None` for an
    /// accessor, a getter or setter of the name, a non-function value, and
    /// while that lane is off.
    #[cfg(jit_native)]
    #[inline]
    fn jit_class_static_callee(&self, recv: Value, key: &str) -> Option<Value> {
        // A private name (`this.#m()` in a static method) is a private
        // method call: its brand check, not a member read. A class keeps its
        // static private methods in `statics` under the name's text, where
        // the `extends` walk below would find a parent's for a subclass
        // receiver that has no such brand (the interpreter reaches its
        // class-static lane only after its private arms).
        if !static_cross_enabled() || crate::vm::helpers_misc::is_private_key(key) {
            return None;
        }
        let f = self.class_static_data_read(recv, key)?;
        self.is_user_fn(f).then_some(f)
    }

    /// The plain user function class `c` holds as its own static data
    /// `[Symbol.hasInstance]`, read as `instance_of_op` reads it (no static
    /// getter or setter of the name, not an accessor); `None` for anything
    /// else, which keeps that path.
    #[cfg(jit_native)]
    #[inline]
    fn jit_own_has_instance(&self, c: Value) -> Option<Value> {
        if !c.is_heap() || !static_cross_enabled() {
            return None;
        }
        let HeapObj::Class(cc) = self.heap.get(c.heap_index()) else {
            return None;
        };
        if cc.static_getters.iter().any(|(k, _)| k == "@@hasInstance")
            || cc.static_setters.iter().any(|(k, _)| k == "@@hasInstance")
        {
            return None;
        }
        let i = cc.statics.pos("@@hasInstance")?;
        if cc.statics.attr_at(i).accessor {
            return None;
        }
        let h = cc.statics.val_at(i);
        self.ic_plain_fn(h).map(|_| h)
    }

    /// The value of `recv[key]` for a computed call when it takes no key made
    /// and no program code run to find it. `None`: not found that way.
    #[cfg(jit_native)]
    fn computed_callee_quick(&mut self, recv: Value, key: Value) -> Option<Value> {
        let recv_idx = recv.heap_index();
        if let Some(index) = array_index(key) {
            // Arguments objects use an Array backing representation but a mapped
            // index aliases the activation's formal register. Descriptor-backed or
            // sparse indices in arr_props are authoritative over the dense slot.
            if self.arguments_objs.contains_key(&recv_idx)
                || self.array_index_override(recv_idx, index).is_some()
            {
                return None;
            }
            return match self.heap.get(recv_idx) {
                HeapObj::Array(items) => items.get(index).copied().filter(|v| !v.is_hole()),
                _ => None,
            };
        }
        if !key.is_heap() || !matches!(self.heap.get(recv_idx), HeapObj::Object(_) | HeapObj::Class(_)) {
            return None;
        }
        // A string-key dispatch table (`table[key](args...)`, e.g. css-select
        // `attributeRules[selector.action](...)`), a visitor
        // (`this["visit" + type](node)`), a protocol method under a symbol.
        // SAFETY: the read runs no JavaScript and collects nothing.
        let bits = crate::vm::helpers_misc::jit_get_index(
            self as *mut Self as *mut core::ffi::c_void,
            recv.bits(),
            key.bits(),
        );
        (bits != crate::codegen::SELF_CALL_DEOPT).then(|| Value::from_bits(bits))
    }

    /// `obj[key](args)` (`CallMethodComputed`) for the compiled tiers. A dense
    /// Array's element at a numeric key, an own data property, and what the
    /// memos of a computed read answer (`jit_get_index`: a class's method, an
    /// inherited one, by a string or a symbol) are found without a key made;
    /// anything else is the interpreter's whole operation
    /// (`Vm::computed_callee`). Bailing out for those left a loop that calls
    /// `this[name](x)` on a class instance to the interpreter for good.
    ///
    /// The callee is re-read and resolved every invocation (array replacement
    /// after warmup is observable), and `jit_frame_call` goes through
    /// `setup_call`, which is load-bearing for an arrow's captured lexical
    /// `this`. `SELF_CALL_DEOPT` only before anything observable: at the call
    /// depth cap, and where `jit_complete_declines` says so.
    #[cfg(jit_native)]
    pub(crate) fn jit_region_call_computed_dense_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
        argc: u16,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }

        let ip = packed_fip as u32 as usize;
        let obj_reg = (packed_args >> 32) as u16;
        let key_reg = ((packed_args >> 16) & 0xFFFF) as u16;
        let arg_base = (packed_args & 0xFFFF) as u16;
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: the emitted region passes its pinned window base inside the
        // non-reallocating register buffer, as every sibling call helper does.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let recv = self.get(base, obj_reg);
        let key = self.get(base, key_reg);
        let quick = recv
            .is_heap()
            .then(|| self.computed_callee_quick(recv, key))
            .flatten()
            .and_then(|callee| self.ic_plain_fn(callee).map(|(fid, closure)| (fid, closure, callee)));
        let (fid, closure, callee) = match quick {
            Some(found) => found,
            None if self.jit_complete_declines() => return SELF_CALL_DEOPT,
            None => match self.computed_callee(recv, key, base, arg_base, argc) {
                Ok(crate::vm::dispatch_cold::ComputedCallee::Func(fid, closure, callee)) => (fid, closure, callee),
                Ok(crate::vm::dispatch_cold::ComputedCallee::Done(v)) => return v.bits(),
                Err(t) => return self.jit_thrown_to_sentinel(t),
            },
        };
        // A compiled body with a frame-free entry runs over a fresh window, as
        // a builtin's callback does; anything else gets its frame.
        if let Some(this) = self.frame_free_this(fid, callee, recv) {
            let at = base + arg_base as usize;
            self.jit.hot.call_depth += 1;
            let r = self.call_compiled_windowed(callee, this, WinArgs::Regs { at, argc }, fid, closure);
            self.jit.hot.call_depth -= 1;
            if let Some(r) = r {
                return match r {
                    Ok(v) => v.bits(),
                    Err(t) => self.jit_thrown_to_sentinel(t),
                };
            }
        }
        self.jit_frame_call(fid, closure, recv, base, arg_base, argc, ip, callee)
    }

    /// OrdinaryCallBindThis for a frame-free call of the plain function `fid`
    /// (`callee`) with the receiver `this`, as a frame's call setup binds it:
    /// a strict function takes it as it is; a sloppy one takes the global
    /// object of its realm for `undefined` or `null`, and an object as it is.
    /// An arrow ignores the receiver for the `this` it captured, which is what
    /// its frame's setup would put in register 0. `None` for a sloppy
    /// function given a primitive (the setup boxes it).
    #[cfg(jit_native)]
    pub(crate) fn frame_free_this(&self, fid: u32, callee: Value, this: Value) -> Option<Value> {
        let proto = self.func(fid as usize);
        if proto.lexical_this {
            return self.arrow_captured_this(callee);
        }
        if proto.is_strict || self.is_object_value(this) {
            return Some(this);
        }
        if this.is_nullish() && self.global_this != 0 {
            return Some(Value::heap(self.callee_this_global(callee)));
        }
        None
    }

    /// The implementation behind `jit_new_ic`: the interpreter's `New` for a
    /// compiled caller. The callee and arguments are read from the caller's
    /// window, which stays the GC root for them (the argument `Vec` is a copy,
    /// as the interpreter's is). `SELF_CALL_DEOPT` only at the region call
    /// depth cap, before anything ran; a throw is `CALL_THREW`.
    #[cfg(jit_native)]
    pub(crate) fn jit_region_new_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
        argc: u16,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let callee_reg = ((packed_args >> 16) & 0xFFFF) as u16;
        let arg_base = (packed_args & 0xFFFF) as u16;
        let cv = self.get(base, callee_reg);
        self.jit_new_value(cv, base, arg_base, argc, packed_fip)
    }

    /// `new cv(...)` from compiled code, the arguments `argc` registers of the
    /// window at `base` from `arg_base`.
    #[cfg(jit_native)]
    fn jit_new_value(&mut self, cv: Value, base: usize, arg_base: u16, argc: u16, packed_fip: u64) -> u64 {
        if cv.is_heap() {
            let ci = cv.heap_index();
            match self.heap.get(ci) {
                HeapObj::Func(_) | HeapObj::Closure { .. } => {
                    if let Some(bits) = self.jit_new_plain_fn(cv, base, arg_base, argc, packed_fip) {
                        return bits;
                    }
                }
                HeapObj::Class(c) => {
                    let is_derived = c.parent.is_some();
                    if is_derived {
                        if let Some(bits) =
                            self.jit_new_derived_class(cv, base, arg_base, argc, packed_fip)
                        {
                            return bits;
                        }
                    } else if let Some(bits) =
                        self.jit_new_base_class(cv, base, arg_base, argc, packed_fip)
                    {
                        return bits;
                    }
                }
                HeapObj::Object(m)
                    if m.is_ctor
                        && argc <= 2
                        && ci == self.regexp_ctor
                        && ci != 0
                        && self.regexp_proto != 0
                        && self.obj_realm.is_empty()
                        && crate::vm::jit_new_regexp_ctor_enabled() =>
                {
                    let a0 = if argc >= 1 {
                        self.get(base, arg_base)
                    } else {
                        Value::UNDEFINED
                    };
                    let a1 = if argc >= 2 {
                        self.get(base, arg_base + 1)
                    } else {
                        Value::UNDEFINED
                    };
                    self.jit.hot.call_depth += 1;
                    let site =
                        std::mem::replace(&mut self.jit_new_site, (packed_fip, self.frames.len()));
                    let r = self.new_regexp_value(a0, a1, true);
                    self.jit_new_site = site;
                    self.jit.hot.call_depth -= 1;
                    return match r {
                        Ok(v) => v.bits(),
                        Err(t) => self.jit_thrown_to_sentinel(t),
                    };
                }
                HeapObj::Object(m)
                    if m.is_ctor
                        && ci == self.date_ctor
                        && self.obj_realm.is_empty()
                        && ci != 0
                        && (argc == 0 || argc == 1 && self.get(base, arg_base).is_number()) =>
                {
                    if self.heap.gc_requested() {
                        self.maybe_gc();
                    }
                    let first = if argc == 0 { None } else { Some(self.get(base, arg_base)) };
                    let r = self.new_date(first.as_slice());
                    return self.jit_native_result(r);
                }
                HeapObj::Object(m)
                    if m.is_ctor
                        && argc == 1
                        && self.obj_realm.is_empty()
                        && ci != 0
                        && (ci == self.map_ctor || ci == self.set_ctor) =>
                {
                    if self.heap.gc_requested() {
                        self.maybe_gc();
                    }
                    let from = self.get(base, arg_base);
                    self.jit.hot.call_depth += 1;
                    let site = std::mem::replace(&mut self.jit_new_site, (packed_fip, self.frames.len()));
                    let r = self.new_collection_from(ci == self.map_ctor, from);
                    self.jit_new_site = site;
                    self.jit.hot.call_depth -= 1;
                    return self.jit_native_result(r);
                }
                HeapObj::Object(m) if m.is_ctor && argc == 0 && self.obj_realm.is_empty() && ci != 0 => {
                    if ci == self.map_ctor {
                        if self.heap.gc_requested() {
                            self.maybe_gc();
                        }
                        return Value::heap(self.heap.alloc_map_settled()).bits();
                    }
                    if ci == self.set_ctor {
                        if self.heap.gc_requested() {
                            self.maybe_gc();
                        }
                        return Value::heap(self.heap.alloc_set_settled()).bits();
                    }
                    if ci == self.weakmap_ctor {
                        if self.heap.gc_requested() {
                            self.maybe_gc();
                        }
                        let wm_idx = self.heap.alloc(HeapObj::WeakMap {
                            keys: Vec::new(),
                            vals: Vec::new(),
                        });
                        self.register_weak_container(wm_idx);
                        return Value::heap(wm_idx).bits();
                    }
                    if ci == self.weakset_ctor {
                        if self.heap.gc_requested() {
                            self.maybe_gc();
                        }
                        let ws_idx = self.heap.alloc(HeapObj::WeakSet(Vec::new()));
                        self.register_weak_container(ws_idx);
                        return Value::heap(ws_idx).bits();
                    }
                }
                _ => {}
            }
        }
        const ARGS_ON_STACK: usize = 8;
        let mut small = [Value::UNDEFINED; ARGS_ON_STACK];
        let mut spill = Vec::new();
        let args: &[Value] = if (argc as usize) <= ARGS_ON_STACK {
            for (i, dst) in small.iter_mut().take(argc as usize).enumerate() {
                *dst = self.get_arg(base, arg_base + i as u16);
            }
            &small[..argc as usize]
        } else {
            spill.extend((0..argc).map(|i| self.get(base, arg_base + i)));
            &spill
        };
        self.jit.hot.call_depth += 1;
        // The compiled caller may have no interpreter frame: an Error this
        // creates still names it (`mark_error_data`).
        let site = std::mem::replace(&mut self.jit_new_site, (packed_fip, self.frames.len()));
        let r = self.construct(cv, args);
        self.jit_new_site = site;
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The `IterPrime` at `ip` of `func_id` is about to read the `next` of
    /// `it` (`Jit::note_iter_site`). The iterator `matchAll` makes is one the
    /// quick form of that op takes as it is.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn note_iter_protocol(&mut self, func_id: u32, ip: usize, it: Value) {
        if self.jit_enabled && !self.regexp_string_iters.contains_key(&it.heap_index()) {
            self.jit.note_iter_site(func_id, ip);
        }
    }

    /// The loop whose `IterPrime` is at `ip` of `func_id` goes over `it`: note
    /// it unless that is an Array, which Tier O takes a loop's to be.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn note_iter_other(&mut self, func_id: u32, ip: usize, it: Value) {
        if self.jit_enabled && !(it.is_heap() && matches!(self.heap.get(it.heap_index()), HeapObj::Array(_))) {
            let len = self.func(func_id as usize).code.len();
            self.jit.note_ta_kind(func_id, ip, len, crate::codegen::ELEM_ITER_OTHER);
        }
    }

    /// The implementation behind [`jit_iter_op_ic`]: the interpreter's arms
    /// for `GetIterator`, `IterPrime`, `IterClose`, `IterCloseQuiet` and
    /// `IterCloseFinally`.
    #[cfg(jit_native)]
    pub(crate) fn jit_region_iter_op_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        let op = (packed_args >> 56) as u8;
        if op > 4 {
            return SELF_CALL_DEOPT;
        }
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let a = (packed_args & 0xFFFF) as u16;
        if op == 0 {
            // An iterator object may be allocated: the safe point precedes
            // the operand read (the window's Values are roots).
            self.maybe_gc();
        }
        self.jit.hot.call_depth += 1;
        let v = self.get(base, a);
        let r: Result<Value, Thrown> = match op {
            0 => self.get_iterator(v),
            1 => {
                // As the interpreter's `IterPrime`: a user-object iterator's
                // `next` is read once; a generator's only when replaced.
                let read = v.is_heap()
                    && (matches!(
                        self.heap.get(v.heap_index()),
                        HeapObj::Object(_)
                            | HeapObj::Proxy { .. }
                            | HeapObj::Iterator { .. }
                            | HeapObj::IterHelper(_)
                            | HeapObj::Intl { .. }
                    ) || (matches!(self.heap.get(v.heap_index()), HeapObj::Generator(_))
                        && !self.gen_method_pristine(v.heap_index(), "next")));
                if read {
                    self.note_iter_protocol((packed_fip >> 32) as u32, packed_fip as u32 as usize, v);
                    self.get_prop(v, "next")
                } else {
                    Ok(Value::UNDEFINED)
                }
            }
            2 => self.loop_iterator_close(v).map(|_| v),
            3 => {
                let _ = self.loop_iterator_close(v);
                Ok(v)
            }
            _ => {
                let kind_reg = ((packed_args >> 16) & 0xFFFF) as u16;
                match self.get(base, kind_reg).as_int() & 3 {
                    1 => self.loop_iterator_close(v).map(|_| v),
                    2 => {
                        let _ = self.loop_iterator_close(v);
                        Ok(v)
                    }
                    _ => Ok(v),
                }
            }
        };
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The three `Reflect` functions and `Object.hasOwn` on an ordinary
    /// object with a string key: nothing is allocated and no code runs but
    /// the getter `Reflect.get` finds, so no safe point and no argument
    /// list. `None` (nothing done) leaves it to the shared implementation.
    #[cfg(jit_native)]
    #[inline]
    fn static_property_fn_quick(
        &mut self,
        op: crate::bytecode::StaticFn,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> Option<Result<Value, Thrown>> {
        use crate::bytecode::StaticFn as S;
        if argc < 2 {
            return None;
        }
        let (o, k) = (self.get(base, arg_base), self.get(base, arg_base + 1));
        if !o.is_heap() || !k.is_heap() {
            return None;
        }
        let (oi, ki) = (o.heap_index(), k.heap_index());
        let v = match op {
            S::ReflectGet => {
                let HeapObj::Object(_) = self.heap.get(oi) else {
                    return None;
                };
                // `get_index`'s remembered own slots, for the objects it
                // consults them for. A data property ignores the receiver.
                if !(oi == self.global_this && self.global_this != 0)
                    && self.module_namespaces.is_empty()
                    && self.deferred_ns_state.is_empty()
                {
                    if let Some(v) = self.keyed_memo_get(oi, ki) {
                        return Some(Ok(v));
                    }
                }
                use crate::vm::values::PlainGet;
                match self.plain_chain_get(o, k)? {
                    PlainGet::Data(v) => Some(v),
                    PlainGet::Getter(g) if g != Value::UNDEFINED => {
                        let receiver = if argc > 2 { self.get(base, arg_base + 2) } else { o };
                        self.jit.hot.call_depth += 1;
                        let r = self.call_value(g, receiver, &[]);
                        self.jit.hot.call_depth -= 1;
                        return Some(r);
                    }
                    PlainGet::Getter(_) | PlainGet::Absent => Some(Value::UNDEFINED),
                }
            }
            S::ReflectHas => match self.heap.get(oi) {
                HeapObj::Object(_) => self.plain_string_key_has_memo(oi, k).map(Value::bool),
                _ => None,
            },
            S::ReflectSet if argc >= 3 => {
                let value = self.get(base, arg_base + 2);
                let receiver = if argc > 3 { self.get(base, arg_base + 3) } else { o };
                self.reflect_set_present_fast(o, k, value, receiver).map(Value::bool)
            }
            S::ObjectHasOwn => self.has_own_str_fast(o, k).map(Value::bool),
            _ => None,
        };
        v.map(Ok)
    }

    /// The implementation behind [`jit_static_fn_ic`]: the interpreter's
    /// `StaticFn` arm for the instruction at `packed_fip` — the intrinsic
    /// when the callee and receiver captured before the arguments are still
    /// it (`static_fn_is_intrinsic`), else a call of that captured callee.
    #[cfg(jit_native)]
    pub(crate) fn jit_region_static_fn_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        let fid = (packed_fip >> 32) as u32;
        let ip = (packed_fip as u32) as usize;
        let crate::bytecode::Instr::StaticFn {
            op,
            callee,
            this_v,
            arg_base,
            argc,
            ..
        } = self.func(fid as usize).code[ip]
        else {
            return SELF_CALL_DEOPT;
        };
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let callee = self.get(base, callee);
        let this_v = self.get(base, this_v);
        {
            use crate::bytecode::StaticFn as S;
            if matches!(op, S::ReflectGet | S::ReflectSet | S::ReflectHas | S::ObjectHasOwn)
                && self.static_fn_is_intrinsic(op, callee, this_v)
            {
                match self.static_property_fn_quick(op, base, arg_base, argc) {
                    Some(Ok(v)) => return v.bits(),
                    Some(Err(t)) => return self.jit_thrown_to_sentinel(t),
                    None => {}
                }
            }
        }
        if argc == 1 && self.static_fn_is_intrinsic(op, callee, this_v) {
            use crate::bytecode::StaticFn as S;
            let a0 = self.get(base, arg_base);
            match op {
                S::StringFromCodePoint => {
                    return match self.string_from_code_point_1(a0) {
                        Ok(v) => v.bits(),
                        Err(t) => self.jit_thrown_to_sentinel(t),
                    };
                }
                S::StringFromCharCode => {
                    return match self.string_from_char_codes_val(&[a0]) {
                        Ok(v) => v.bits(),
                        Err(t) => self.jit_thrown_to_sentinel(t),
                    };
                }
                _ => {}
            }
        }
        if argc == 3
            && matches!(op, crate::bytecode::StaticFn::ObjectDefineProperty)
            && !self.heap.gc_requested()
            && !self.gc_stress
            && crate::vm::define_fn_name_fast_enabled()
            && self.static_fn_is_intrinsic(op, callee, this_v)
        {
            let a0 = self.get(base, arg_base);
            let a1 = self.get(base, arg_base + 1);
            let a2 = self.get(base, arg_base + 2);
            if a0.is_heap() && a1.is_heap() {
                let key = match self.heap.get(a1.heap_index()) {
                    HeapObj::Str(js) if js.as_bytes() == b"name" => Some("name"),
                    HeapObj::Str(js) if js.as_bytes() == b"length" => Some("length"),
                    _ => None,
                };
                if let Some(k) = key {
                    let oi = a0.heap_index();
                    if matches!(self.heap.get(oi), HeapObj::Func(_) | HeapObj::Closure { .. })
                        && !self.heap.has_side_props(oi)
                        && (self.arr_props.is_empty() || !self.arr_props.has_bloom(oi))
                        && self.try_define_fresh_fn_intrinsic(oi, k, a2)
                    {
                        return a0.bits();
                    }
                }
            }
        }
        // Most of these allocate: the safe point precedes the operand reads
        // (the window's Values are roots).
        self.maybe_gc();
        // `Object.create(null)`, the empty dictionary: nothing to check and
        // no code to run (`Vm::object_create`).
        if argc == 1
            && matches!(op, crate::bytecode::StaticFn::ObjectCreate)
            && self.get(base, arg_base) == Value::NULL
            && self.static_fn_is_intrinsic(op, callee, this_v)
        {
            if let Ok(v) = self.object_create(Value::NULL, Value::UNDEFINED) {
                return v.bits();
            }
        }
        if argc == 2
            && matches!(op, crate::bytecode::StaticFn::ObjectGetOwnPropertyDescriptor)
            && self.static_fn_is_intrinsic(op, callee, this_v)
        {
            let (o, k) = (self.get_arg(base, arg_base), self.get_arg(base, arg_base + 1));
            if let Some(d) = self.plain_own_descriptor(o, k) {
                return d.bits();
            }
        }
        let mut small = [Value::UNDEFINED; 8];
        let spill: Vec<Value>;
        let args: &[Value] = if (argc as usize) <= small.len() {
            for (i, dst) in small.iter_mut().take(argc as usize).enumerate() {
                *dst = self.get_arg(base, arg_base + i as u16);
            }
            &small[..argc as usize]
        } else {
            spill = (0..argc).map(|i| self.get(base, arg_base + i)).collect();
            &spill
        };
        self.jit.hot.call_depth += 1;
        let r = if self.static_fn_is_intrinsic(op, callee, this_v) {
            self.static_fn_exec(op, args)
        } else {
            self.call_value(callee, this_v, args)
        };
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The implementation behind [`jit_array_ctor_ic`]: the interpreter's
    /// `ArrayCtor` arm (a replaced `Array` is called or constructed through
    /// the ordinary value paths).
    #[cfg(jit_native)]
    pub(crate) fn jit_region_array_ctor_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_args: u64,
        argc: u16,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let callee = (packed_args & 0xFFFF) as u16;
        let arg_base = ((packed_args >> 16) & 0xFFFF) as u16;
        let is_construct = (packed_args >> 32) & 1 != 0;
        self.maybe_gc();
        self.jit.hot.call_depth += 1;
        let r: Result<Value, Thrown> = (|| {
            if callee != 0xFFFF {
                let live = self.get(base, callee);
                if !self.bare_builtin_is_intrinsic(self.array_ctor, live) {
                    let argv: Vec<Value> = (0..argc).map(|i| self.get(base, arg_base + i)).collect();
                    return if is_construct {
                        self.construct(live, &argv)
                    } else {
                        self.call_value(live, Value::UNDEFINED, &argv)
                    };
                }
            }
            if argc == 1 && self.get(base, arg_base).is_number() {
                // A short one from the recycled arrays, as a literal's.
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    const HOLES: [Value; crate::heap::READY_ARRAY_CAP] = [Value::HOLE; crate::heap::READY_ARRAY_CAP];
                    let len = self.get(base, arg_base).as_f64();
                    let n = len as usize;
                    if n as f64 == len && n <= HOLES.len() {
                        if let Some(idx) = self.heap.alloc_array_ready(&HOLES[..n]) {
                            return Ok(Value::heap(idx));
                        }
                    }
                }
                return self.alloc_array_by_length(self.get(base, arg_base).as_f64());
            }
            let items = (0..argc).map(|i| self.get(base, arg_base + i)).collect();
            Ok(Value::heap(self.heap.alloc(HeapObj::Array(items))))
        })();
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The implementation behind [`jit_obj_init_ic`]: the interpreter's
    /// `ObjectSpread`, `InitDataProp` and `FinalizeObjectKeyed` arms.
    #[cfg(jit_native)]
    pub(crate) fn jit_region_obj_init_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        let op = (packed_args >> 56) as u8;
        let func_id = (packed_fip >> 32) as usize;
        if op > 2 || func_id >= self.main_func_count.saturating_add(self.eval_funcs.len()) {
            return SELF_CALL_DEOPT;
        }
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let a = (packed_args & 0xFFFF) as u16;
        let b = ((packed_args >> 16) & 0xFFFF) as u16;
        if op == 2 {
            // `a` is the block's first key and `b` the number of members.
            // The block's registers are roots, so the safe point comes
            // before they are read; nothing here runs code or throws.
            if b == 0
                || b as usize > crate::bytecode::FINALIZE_STAGE_SLOTS
                || base + a as usize + 2 * b as usize > self.regs.len()
            {
                return SELF_CALL_DEOPT;
            }
            if self.heap.gc_requested() {
                self.maybe_gc();
            }
            return self
                .finalize_object_keyed(func_id as u32, packed_fip as u32, base, a, b)
                .bits();
        }
        if op == 0 {
            // The spread allocates its keys and values: the window's Values
            // are roots, so the safe point precedes the operand reads.
            self.maybe_gc();
        }
        self.jit.hot.call_depth += 1;
        let o = self.get(base, a);
        let r = if op == 0 {
            let s = self.get(base, b);
            self.object_spread(o, s)
        } else {
            let v = self.get(base, b);
            let name = ((packed_args >> 32) & 0xFF_FFFF) as usize;
            let func: &'p crate::bytecode::FuncProto = self.func(func_id);
            match func.string_constants.get(name) {
                None => Err(Thrown::from_static("InternalError: invalid static property name")),
                Some(key) => {
                    if o.is_heap() && matches!(self.heap.get(o.heap_index()), HeapObj::Object(_)) {
                        let oi = o.heap_index();
                        self.init_data_prop_static_object(oi, key, v);
                        Ok(())
                    } else if o.is_heap() {
                        let k = key.to_string();
                        self.set_prop(o, &k, v, false).map(|_| ())
                    } else {
                        Ok(())
                    }
                }
            }
        };
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(()) => o.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The implementation behind `jit_global_fn_ic`.
    #[cfg(jit_native)]
    pub(crate) fn jit_region_global_fn_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
    ) -> u64 {
        use crate::bytecode::GlobalFn as G;
        use crate::codegen::SELF_CALL_DEOPT;
        let func_id = (packed_fip >> 32) as usize;
        if func_id >= self.main_func_count.saturating_add(self.eval_funcs.len()) {
            return SELF_CALL_DEOPT;
        }
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        let op = match (packed_args >> 48) as u8 {
            0 => G::Number,
            1 => G::String,
            2 => G::Boolean,
            3 => G::ParseInt,
            4 => G::ParseFloat,
            5 => G::IsNaN,
            6 => G::IsFinite,
            7 => G::BigInt,
            _ => return SELF_CALL_DEOPT,
        };
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let callee = (packed_args & 0xFFFF) as u16;
        let arg_base = ((packed_args >> 16) & 0xFFFF) as u16;
        let argc = ((packed_args >> 32) & 0xFFFF) as u16;
        // A number's string allocates: the safe point precedes the operand
        // reads (the window's Values are roots).
        self.maybe_gc();
        let live = self.get(base, callee);
        self.jit.hot.call_depth += 1;
        let r = if self.global_fn_is_intrinsic(op, live) {
            self.global_fn_value(op, base, arg_base, argc)
        } else {
            let args: Vec<Value> = (0..argc).map(|i| self.get(base, arg_base + i)).collect();
            self.call_value(live, Value::UNDEFINED, &args)
        };
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The implementation behind `jit_super_get_ic`: `super.name` as the
    /// interpreter's arm reads it, the cache's data hit first, then the walk
    /// (`super_base`, RequireObjectCoercible, `get_member` with `this` =
    /// register 0), which may run an inherited getter. A repeated class (a
    /// class expression evaluated more than once) is resolved from the top
    /// frame, as `class_value_for` does, so unless that frame is this code's
    /// it declines before any effect.
    #[cfg(jit_native)]
    pub(crate) fn jit_super_get_impl(&mut self, caller_base_ptr: *const u64, packed_fip: u64, packed_args: u64) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        let func_id = (packed_fip >> 32) as u32;
        let ip = packed_fip as u32 as usize;
        if func_id as usize >= self.main_func_count.saturating_add(self.eval_funcs.len()) {
            return SELF_CALL_DEOPT;
        }
        let home = packed_args as u32;
        let name = (packed_args >> 32) as u32;
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        if self.class_repeated(home) && !self.frames.last().is_some_and(|f| f.func == func_id && f.base == base) {
            return SELF_CALL_DEOPT;
        }
        let func: &'p crate::bytecode::FuncProto = self.func(func_id as usize);
        let Some(key) = func.string_constants.get(name as usize) else {
            return SELF_CALL_DEOPT;
        };
        let key: &'p str = key.as_str();
        let is_static = func.super_static;
        if let crate::vm::GetAct::Value(v) = self.ic_super_get(func_id, ip, home, is_static, key) {
            return v.bits();
        }
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        self.jit.hot.call_depth += 1;
        let proto = self.super_base(home, is_static);
        let r = match self.require_object_coercible(proto) {
            Err(t) => Err(t),
            Ok(()) => {
                let this = self.get(base, 0);
                self.get_member(proto, key, this)
            }
        };
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The implementation behind `jit_private_in_ic`: the interpreter's
    /// `#x in obj` arm for the code's running callee (`jit_running_callee`
    /// in place of the top frame's). A non-object right side (a TypeError)
    /// and a name the private memo cannot resolve (the textual fallback)
    /// decline before any effect, so the interpreter re-executes them.
    #[cfg(jit_native)]
    pub(crate) fn jit_private_in_impl(&mut self, caller_base_ptr: *const u64, packed_fip: u64, packed_args: u64) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        let func_id = (packed_fip >> 32) as u32;
        let ip = packed_fip as u32 as usize;
        if func_id as usize >= self.main_func_count.saturating_add(self.eval_funcs.len()) {
            return SELF_CALL_DEOPT;
        }
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let o = self.get(base, (packed_args & 0xFFFF) as u16);
        let k = self.get(base, ((packed_args >> 16) & 0xFFFF) as u16);
        if !self.is_object_value(o) {
            return SELF_CALL_DEOPT;
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if let HeapObj::Object(m) = self.heap.get(o.heap_index()) {
            if let Some(has) = self.ic_private_shape_slot(func_id, ip, m.shape()) {
                return Value::bool(has != 0).bits();
            }
        }
        let Some(ctx) = self.jit_running_callee(func_id, base) else {
            return SELF_CALL_DEOPT;
        };
        let site = super::values::private_site(func_id, 0x8000_0000 | ip as u32);
        let resolved = match self.private_memo_hit(ctx, site) {
            Some(hit) => Some(hit),
            None => {
                let key = self.display(k);
                self.resolve_private_site(ctx, site, &key)
            }
        };
        let Some((brand, kind, owner, pid)) = resolved else {
            return SELF_CALL_DEOPT;
        };
        let present = if kind & 7 == 0 {
            self.private_field_get_id(o, brand, pid).is_some()
        } else {
            self.private_receiver_ok(o, brand, kind, owner)
        };
        #[cfg(not(feature = "safe-sandbox"))]
        self.ic_private_in_fill(func_id, ip, brand, pid, o, present);
        Value::bool(present).bits()
    }

    /// `jit_private_prop_ic`'s first try, for a read or a write (op 0 or 1)
    /// of a field already there: the field the site's way 0 last served, for
    /// the running callee, as the interpreter's own hit takes it. `None` for
    /// everything else, which the general path answers. Nothing here can
    /// throw, call user code or allocate.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    #[inline(always)]
    pub(crate) fn jit_private_way0_hit(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
    ) -> Option<u64> {
        let op = ((packed_args >> 56) & 3) as u8;
        let func_id = (packed_fip >> 32) as u32;
        let ip = packed_fip as u32 as usize;
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let o = self.get(base, (packed_args & 0xFFFF) as u16);
        if !o.is_heap() {
            return None;
        }
        let idx = o.heap_index();
        // A field in the receiver's own map: its layout is the whole check
        // (`Vm::ic_private_shape_fill`).
        if let HeapObj::Object(m) = self.heap.get(idx) {
            let shape = m.shape();
            if shape != crate::shape::DICT {
                if let Some(slot) = self.ic_private_shape_slot(func_id, ip, shape) {
                    if op == 0 {
                        return Some(m.val_at(slot as usize).bits());
                    }
                    let nv = self.get(base, ((packed_args >> 16) & 0xFFFF) as u16);
                    if nv.is_heap() {
                        self.heap.write_barrier_val(idx, nv);
                    }
                    if let HeapObj::Object(m) = self.heap.get_mut(idx) {
                        m.set_val_at(slot as usize, nv);
                    }
                    return Some(nv.bits());
                }
            }
        }
        if op == 2 {
            return None;
        }
        let ctx = self.jit_running_callee(func_id, base)?;
        let Some((brand, id, pos)) = self.ic_private_way0(func_id, ip, ctx) else {
            // A read of a private method (`this.#m` ahead of its call): the
            // method the site's way 0 remembers, under the same guards as the
            // interpreter's hit.
            if op == 0 && private_cross_enabled() {
                let m = self.ic_private_method_way0(func_id, ip, ctx, idx)?;
                if let Some(brand) = self.ic_private_method_brand(func_id, ip) {
                    self.ic_private_method_shape(func_id, ip, brand, idx);
                }
                return Some(m.bits());
            }
            return None;
        };
        let (at, v) = self.private_field_at(idx, brand, id, pos)?;
        if op == 0 {
            return Some(v.bits());
        }
        let nv = self.get(base, ((packed_args >> 16) & 0xFFFF) as u16);
        self.private_field_write(idx, brand, at, nv);
        Some(nv.bits())
    }

    /// The implementation behind `jit_private_prop_ic`: the interpreter's
    /// private-name arms, for the code's own running callee
    /// (`jit_running_callee`: the frame a region or a frame-backed Tier C
    /// body runs on, or a frame-free body's activation). A name that does not
    /// resolve to a declaring class (the interpreter's textual fallback) and
    /// a callee that cannot be named decline before any effect.
    #[cfg(jit_native)]
    pub(crate) fn jit_region_private_prop_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        let func_id = (packed_fip >> 32) as u32;
        let ip = packed_fip as u32 as usize;
        if func_id as usize >= self.main_func_count.saturating_add(self.eval_funcs.len()) {
            return SELF_CALL_DEOPT;
        }
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let Some(ctx) = self.jit_running_callee(func_id, base) else {
            return SELF_CALL_DEOPT;
        };
        let o = self.get(base, (packed_args & 0xFFFF) as u16);
        let val_reg = ((packed_args >> 16) & 0xFFFF) as u16;
        let name = ((packed_args >> 32) & 0xFF_FFFF) as u32;
        let op = ((packed_args >> 56) & 3) as u8;
        // The way-0 hit (`jit_private_way0_hit`) was tried before this.
        let func: &'p crate::bytecode::FuncProto = self.func(func_id as usize);
        let Some(key) = func.string_constants.get(name as usize) else {
            return SELF_CALL_DEOPT;
        };
        let key: &'p str = key.as_str();
        let site = super::values::private_site(func_id, name);
        if self.private_memo_hit(ctx, site).is_none()
            && self.resolve_private_site(ctx, site, key).is_none()
        {
            return SELF_CALL_DEOPT;
        }
        self.jit.hot.call_depth += 1;
        let r = match op {
            0 => self.private_get_slow_in(ctx, func_id, ip, name, o, key).map(|v| v.map(|v| v.bits())),
            1 => {
                let v = self.get(base, val_reg);
                self.private_set_strict_in(ctx, func_id, ip, name, o, key, v).map(|()| Some(v.bits()))
            }
            _ => {
                let v = self.get(base, val_reg);
                self.private_set_slow_in(ctx, func_id, ip, name, o, key, v)
                    .map(|took| took.then_some(v.bits()))
            }
        };
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(Some(bits)) => bits,
            // Resolved names never reach the textual tail that answers this.
            Ok(None) => SELF_CALL_DEOPT,
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The implementation behind `jit_new_regexp_ic`.
    #[cfg(jit_native)]
    pub(crate) fn jit_region_new_regexp_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        let func_id = (packed_fip >> 32) as usize;
        if func_id >= self.main_func_count.saturating_add(self.eval_funcs.len()) {
            return SELF_CALL_DEOPT;
        }
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        // A literal in a loop allocates every iteration: the window's Values
        // are roots, so the safe point precedes the operand reads.
        self.maybe_gc();
        let p = self.get(base, (packed_args & 0xFFFF) as u16);
        let f = self.get(base, ((packed_args >> 16) & 0xFFFF) as u16);
        self.jit.hot.call_depth += 1;
        let r = if (packed_args >> 32) & 1 == 1 {
            self.new_regexp_literal(packed_fip, p, f)
        } else {
            self.new_regexp_value(p, f, false)
        };
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The implementation behind `jit_regexp_lit_test_ic`: the interpreter's
    /// `RegExpLitTest` arm (`Vm::regexp_literal_test`).
    #[cfg(jit_native)]
    pub(crate) fn jit_region_regexp_lit_test_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        let func_id = (packed_fip >> 32) as usize;
        if func_id >= self.main_func_count.saturating_add(self.eval_funcs.len()) {
            return SELF_CALL_DEOPT;
        }
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let a = self.get(base, (packed_args & 0xFFFF) as u16);
        let pat = ((packed_args >> 16) & 0xFF_FFFF) as u32;
        let flg = (packed_args >> 40) as u32;
        self.jit.hot.call_depth += 1;
        let r = self.regexp_literal_test(func_id as u32, pat, flg, a);
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The implementation behind [`jit_obj_enum_ic`]: the interpreter's arms
    /// for `ObjectKeys`/`ObjectValues`/`ObjectEntries` (without the
    /// interpreter-only whole-loop reductions), `ForInKeys` and `LenOf`.
    #[cfg(jit_native)]
    pub(crate) fn jit_region_obj_enum_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_args: u64,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        use crate::vm::EnumWhat;
        let op = (packed_args >> 56) as u8;
        if op > 4 {
            return SELF_CALL_DEOPT;
        }
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let obj = (packed_args & 0xFFFF) as u16;
        if op == 4 {
            // `LenOf`: no user code, no allocation.
            let o = self.get(base, obj);
            let v = if o.is_heap() {
                match self.heap.get(o.heap_index()) {
                    HeapObj::Array(items) => crate::vm::len_value(
                        self.array_js_len
                            .get(&o.heap_index())
                            .map_or(items.len(), |&n| n as usize),
                    ),
                    HeapObj::Str(s) => crate::vm::len_value(s.units()),
                    HeapObj::Cons { len, .. } => crate::vm::len_value(*len),
                    HeapObj::Map { .. } | HeapObj::Set(_) => {
                        crate::vm::len_value(self.coll_live_len(o.heap_index()))
                    }
                    _ => Value::int(0),
                }
            } else {
                Value::int(0)
            };
            return v.bits();
        }
        // Each of the others allocates its list: the window's Values are
        // roots, so the safe point precedes the operand reads.
        self.maybe_gc();
        self.jit.hot.call_depth += 1;
        let o = self.get(base, obj);
        let r = if op == 3 {
            // ForIn/OfHeadEvaluation: a null/undefined receiver iterates
            // nothing (no ToObject error).
            if o.is_nullish() {
                Ok(Value::heap(self.heap.alloc(HeapObj::Array(Vec::new()))))
            } else {
                self.to_object(o).and_then(|o| self.for_in_keys(o))
            }
        } else {
            let callee = self.get(base, ((packed_args >> 16) & 0xFFFF) as u16);
            let this_v = self.get(base, ((packed_args >> 32) & 0xFFFF) as u16);
            let (native_id, what) = match op {
                0 => (crate::vm::native::OBJ_KEYS, EnumWhat::Keys),
                1 => (crate::vm::native::OBJ_VALUES, EnumWhat::Values),
                _ => (crate::vm::native::OBJ_ENTRIES, EnumWhat::Entries),
            };
            if !self.static_builtin_is_intrinsic("Object", native_id, callee, this_v) {
                self.call_value(callee, this_v, &[o])
            } else {
                self.require_object_coercible(o)
                    .and_then(|()| self.to_object(o))
                    .and_then(|o| self.object_enum_own(o, what))
            }
        };
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The argument list has already been evaluated and iterated. Use the
    /// actual captured native, never a second lookup of the "push" property.
    /// No user code can run between checking the arrays and extending dst.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    fn jit_push_spread(&mut self, callee: Value, recv: Value, args: u32) -> Option<Value> {
        if !callee.is_heap()
            || !recv.is_heap()
            || !matches!(self.heap.get(callee.heap_index()), HeapObj::Native(crate::vm::native::ARR_PUSH))
            || !self.realm_global_objs.is_empty()
            || !self.realm_fns.is_empty()
            || self.array_proto_has_index
        {
            return None;
        }
        let dst = recv.heap_index();
        // Only a dense, extensible destination with the standard prototype.
        // This excludes indexed setters, descriptors, mapped arguments,
        // non-writable length, virtual length, and constrained arrays.
        if self.proto_of.has(dst)
            || self.arr_props.contains_key(&dst)
            || self.array_js_len.has(dst)
            || self.array_length_nonwritable.contains(&dst)
            || self.arguments_objs.contains_key(&dst)
        {
            return None;
        }
        let len = match (self.heap.get(dst), self.heap.get(args)) {
            (HeapObj::Array(d), HeapObj::Array(s)) => i32::try_from(d.len() + s.len()).ok()?,
            _ => return None,
        };
        // The list is charged as the interpreter's copy of it is, so that a
        // program's step count does not depend on the tier that ran it. A
        // refusal is terminal, and the generic path reports it.
        let listed = match self.heap.get(args) {
            HeapObj::Array(items) => items.len(),
            _ => return None,
        };
        if self.admit_bulk(listed, std::mem::size_of::<Value>()).is_err()
            || self.reserve_array_store(dst, listed).is_err()
        {
            return None;
        }
        // The helper declines aliases and holes before any mutation, applies
        // the nursery barrier and invalidates raw array snapshots on growth.
        if !self.heap.array_extend_from_array(dst, args) {
            return None;
        }
        self.heap.repair_arr_mirror(dst);
        Some(Value::int(len))
    }

    /// The implementation behind [`jit_cold_op_ic`]:
    /// - `op = 0`: `ObjectRest`
    /// - `op = 1`: `MathSpread`
    /// - `op = 2`: `ArrayFrom`
    /// - `op = 3`: `NewMap`
    /// - `op = 4`: `NewSet`
    /// - `op = 5`: `CallMethodSpread`
    /// - `op = 6`: `CallWithThisSpread`
    /// - `op = 7`: `NewSpread`
    /// - `op = 8`: `DeleteIndex`
    /// - `op = 9`: `JsonStringify`
    /// - `op = 10`: `JsonParse`
    /// Every decline precedes the first effect.
    #[cfg(jit_native)]
    pub(crate) fn jit_cold_op_impl(&mut self, op: u32, caller_base_ptr: *const u64, packed_fip: u64, packed_args: u64) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(self.regs.as_ptr() as *const u64) } as usize;
        let func_id = (packed_fip >> 32) as u32;
        let ip = (packed_fip as u32) as usize;
        let field = |k: u32| ((packed_args >> (16 * k)) & 0xFFFF) as u16;
        if op == 1 {
            let m = field(3) as u8;
            let args = self.get(base, field(2));
            if (m as usize) >= crate::bytecode::MATH_FN_COUNT
                || !args.is_heap()
                || !matches!(self.heap.get(args.heap_index()), HeapObj::Array(_))
            {
                return SELF_CALL_DEOPT;
            }
        }
        if op == 8 {
            // An element of a plain Array, or a plain object's own property.
            if let Some(&Instr::DeleteIndex { obj, key, .. }) = self.func(func_id as usize).code.get(ip) {
                let (obj, key) = (self.get(base, obj), self.get(base, key));
                let vm = self as *mut Self as *mut core::ffi::c_void;
                let r = crate::vm::helpers_misc::jit_delete_index(vm, obj.bits(), key.bits());
                if r != SELF_CALL_DEOPT {
                    return r;
                }
            }
        }
        // The window's Values are roots: the safe point may precede the reads.
        self.maybe_gc();
        self.jit.hot.call_depth += 1;
        let r: Result<Value, Thrown> = match op {
            crate::vm::COLD_OP_MATH => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::MathOp { op, callee, this_v, arg_base, argc, .. }) => {
                    self.math_op_value(func_id, base, op, callee, this_v, arg_base, argc)
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            0 => self.object_rest_value(
                base,
                func_id,
                field(0),
                u32::from(field(1)),
                u32::from(field(2)),
            ),
            1 => {
                let m = field(3) as u8;
                // SAFETY: `MathFn` is a fieldless `repr(u8)` enum of
                // `MATH_FN_COUNT` variants, and `m` was checked above.
                let f: crate::bytecode::MathFn = unsafe { core::mem::transmute(m) };
                self.math_spread_value(base, f, field(0), field(1), field(2))
            }
            2 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::ArrayFrom {
                    src,
                    mapfn,
                    callee,
                    this_v,
                    argc,
                    ..
                }) => {
                    let sv = self.get(base, src);
                    let fnv = self.get(base, mapfn);
                    let callee = self.get(base, callee);
                    let this_v = self.get(base, this_v);
                    if self.static_builtin_is_intrinsic(
                        "Array",
                        crate::vm::native::ARR_FROM,
                        callee,
                        this_v,
                    ) {
                        self.array_from(this_v, sv, fnv, Value::UNDEFINED)
                    } else if argc == 1 {
                        self.call_value(callee, this_v, &[sv])
                    } else {
                        self.call_value(callee, this_v, &[sv, fnv])
                    }
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            3 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::NewMap { src, .. }) => {
                    let sv = src.map(|s| self.get(base, s));
                    self.exec_new_map(sv)
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            4 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::NewSet { src, .. }) => {
                    let sv = src.map(|s| self.get(base, s));
                    self.exec_new_set(sv)
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            5 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::CallMethodSpread {
                    obj, name, args, ..
                }) => {
                    let recv = self.get(base, obj);
                    let args_v = self.get(base, args);
                    if !args_v.is_heap()
                        || !matches!(self.heap.get(args_v.heap_index()), HeapObj::Array(_))
                    {
                        self.jit.hot.call_depth -= 1;
                        return SELF_CALL_DEOPT;
                    }
                    let key: &'p str =
                        &self.func(func_id as usize).string_constants[name as usize];
                    let mut buf = [Value::UNDEFINED; 8];
                    let small = match self.heap.get(args_v.heap_index()) {
                        HeapObj::Array(items) if items.len() <= buf.len() => {
                            for (slot, &v) in buf.iter_mut().zip(items.iter()) {
                                *slot = if v.is_hole() { Value::UNDEFINED } else { v };
                            }
                            Some(items.len())
                        }
                        _ => None,
                    };
                    if let Some(n) = small {
                        let slice = &buf[..n];
                        match self.dispatch_builtin_method(recv, key, slice) {
                            Ok(Some(v)) => Ok(v),
                            Ok(None) => self
                                .get_prop(recv, key)
                                .and_then(|prop| self.call_value(prop, recv, slice)),
                            Err(e) => Err(e),
                        }
                    } else {
                        self.spread_arguments(args_v.heap_index()).and_then(|arg_vec| {
                            match self.dispatch_builtin_method(recv, key, &arg_vec)? {
                                Some(v) => Ok(v),
                                None => {
                                    let prop = self.get_prop(recv, key)?;
                                    self.call_value(prop, recv, &arg_vec)
                                }
                            }
                        })
                    }
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            6 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::CallWithThisSpread {
                    callee,
                    this_v,
                    args,
                    ..
                }) => {
                    let callee_v = self.get(base, callee);
                    let this_v = self.get(base, this_v);
                    let args_v = self.get(base, args);
                    if !args_v.is_heap()
                        || !matches!(self.heap.get(args_v.heap_index()), HeapObj::Array(_))
                    {
                        self.jit.hot.call_depth -= 1;
                        return SELF_CALL_DEOPT;
                    }
                    #[cfg(not(feature = "safe-sandbox"))]
                    if push_spread_enabled() {
                        if let Some(len) = self.jit_push_spread(callee_v, this_v, args_v.heap_index()) {
                            self.jit.hot.call_depth -= 1;
                            return len.bits();
                        }
                    }
                    // (It counts the call itself.)
                    self.jit.hot.call_depth -= 1;
                    if let Some(bits) = self.jit_spread_call(callee_v, this_v, args_v, base, ip) {
                        return bits;
                    }
                    self.jit.hot.call_depth += 1;
                    self.with_spread_list(args_v, |vm, args| vm.call_value(callee_v, this_v, args))
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            7 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::NewSpread { callee, args, .. }) => {
                    let cv = self.get(base, callee);
                    let args_v = self.get(base, args);
                    if !args_v.is_heap()
                        || !matches!(self.heap.get(args_v.heap_index()), HeapObj::Array(_))
                    {
                        self.jit.hot.call_depth -= 1;
                        return SELF_CALL_DEOPT;
                    }
                    if let Some((arg_base, argc)) = self.stage_spread(base, args_v) {
                        let bits = self.jit_new_value(cv, base, arg_base, argc, packed_fip);
                        self.unstage(base, arg_base);
                        self.jit.hot.call_depth -= 1;
                        return bits;
                    }
                    self.with_spread_list(args_v, |vm, args| vm.construct(cv, args))
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            8 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::DeleteIndex {
                    obj, key, strict, ..
                }) => {
                    let o = self.get(base, obj);
                    let k = self.get(base, key);
                    self.to_property_key(k).and_then(|ks| {
                        self.require_object_coercible(o)?;
                        let r = self.delete_property(o, &ks)?;
                        if strict && r == Value::bool(false) {
                            return Err(Thrown::join3("TypeError: Cannot delete property '", &*ks, "'"));
                        }
                        Ok(r)
                    })
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            9 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::JsonStringify {
                    val,
                    space,
                    callee,
                    this_v,
                    ..
                }) => {
                    let v = self.get(base, val);
                    let space_v = self.get(base, space);
                    let callee = self.get(base, callee);
                    let this_v = self.get(base, this_v);
                    self.exec_json_stringify(v, space_v, callee, this_v)
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            10 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::JsonParse {
                    a, callee, this_v, ..
                }) => {
                    let arg = self.get(base, a);
                    let callee = self.get(base, callee);
                    let this_v = self.get(base, this_v);
                    self.exec_json_parse(arg, callee, this_v)
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            11 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::SuperCtorFetch { home_class_id, .. }) => {
                    Ok(self.super_ctor_fetch(home_class_id))
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            12 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::SuperCtor {
                    ctor,
                    home_class_id,
                    arg_base,
                    argc,
                }) => self
                    .super_ctor_call(base, ip, ctor, home_class_id, arg_base, argc)
                    .map(|()| self.get(base, 0)),
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            13 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::SuperCtorSpread {
                    ctor,
                    home_class_id,
                    args,
                }) => self
                    .super_ctor_spread_call(base, ip, ctor, home_class_id, args)
                    .map(|()| self.get(base, 0)),
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            14 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::ToPropKey { obj, src, .. }) => {
                    let o = self.get(base, obj);
                    if o.is_nullish() {
                        Err(Thrown::join2("TypeError: cannot read property of ", &self.display(o)))
                    } else {
                        let k = self.get(base, src);
                        self.coerce_index_key(k)
                    }
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            15 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::InitDataPropDyn { obj, key, val }) => {
                    let o = self.get(base, obj);
                    let k = self.get(base, key);
                    let v = self.get(base, val);
                    if o.is_heap() {
                        let oi = o.heap_index();
                        if matches!(self.heap.get(oi), HeapObj::Object(_)) {
                            self.init_data_prop_dyn_object(oi, k, v);
                            Ok(o)
                        } else {
                            let ks = self.key_of(k);
                            self.set_prop(o, &ks, v, false).map(|_| o)
                        }
                    } else {
                        Ok(o)
                    }
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            16 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::ArrayRest { src, start, .. }) => {
                    let sv = self.get(base, src);
                    self.destructure_rest(sv, start as usize)
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            17 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::ToConcatKey { src, .. }) => {
                    let v = self.get(base, src);
                    if !v.is_heap() || self.heap.is_str_like(v.heap_index()) {
                        Ok(v)
                    } else {
                        self.to_primitive_default(v).and_then(|p| {
                            if p.is_heap()
                                && matches!(self.heap.get(p.heap_index()), HeapObj::Symbol { .. })
                            {
                                Err(Thrown::from_static(
                                    "TypeError: Cannot convert a Symbol value to a string",
                                ))
                            } else {
                                Ok(p)
                            }
                        })
                    }
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            18 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::GetIndexConcat { obj, name, key, .. }) => {
                    let o = self.get(base, obj);
                    let k = self.get(base, key);
                    self.get_index_concat(o, name, k, func_id)
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            21 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::GetIteratorObj { src, .. }) => {
                    let s = self.get(base, src);
                    self.get_iterator_direct(s)
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            19 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::Pow { a, b, .. }) => {
                    let va = self.get(base, a);
                    let vb = self.get(base, b);
                    self.numeric_binop(crate::vm::BigOp::Pow, va, vb)
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            20 => match self.func(func_id as usize).code.get(ip).copied() {
                Some(Instr::DeleteProp {
                    obj, name, strict, ..
                }) => {
                    let o = self.get(base, obj);
                    let mut stack_buf = [0u8; 64];
                    let (stack_len, heap_key) = match self
                        .func(func_id as usize)
                        .string_constants
                        .get(name as usize)
                    {
                        Some(s) if s.len() <= stack_buf.len() => {
                            stack_buf[..s.len()].copy_from_slice(s.as_bytes());
                            (Some(s.len()), None)
                        }
                        Some(s) => (None, Some(s.clone())),
                        None => {
                            self.jit.hot.call_depth -= 1;
                            return SELF_CALL_DEOPT;
                        }
                    };
                    let key: &str = match (stack_len, heap_key.as_deref()) {
                        // SAFETY: copied from valid UTF-8 `String` above.
                        (Some(n), _) => unsafe { std::str::from_utf8_unchecked(&stack_buf[..n]) },
                        (None, Some(s)) => s,
                        _ => unreachable!(),
                    };
                    if let Err(t) = self.require_object_coercible(o) {
                        Err(t)
                    } else {
                        match self.delete_property(o, key) {
                            Ok(r) if strict && r == Value::bool(false) => {
                                Err(Thrown::join3("TypeError: Cannot delete property '", key, "'"))
                            }
                            other => other,
                        }
                    }
                }
                _ => {
                    self.jit.hot.call_depth -= 1;
                    return SELF_CALL_DEOPT;
                }
            },
            _ => {
                self.jit.hot.call_depth -= 1;
                return SELF_CALL_DEOPT;
            }
        };
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The implementation behind [`jit_iter_to_array_ic`] (`op` 0),
    /// [`jit_array_append_ic`] (1) and [`jit_call_spread_ic`] (2). Every
    /// decline precedes the first effect.
    #[cfg(jit_native)]
    pub(crate) fn jit_region_spread_op_impl<const OP: u8>(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let a = (packed_args & 0xFFFF) as u16;
        let b = ((packed_args >> 16) & 0xFFFF) as u16;
        // The array under construction (`ArrayAppend`) and the spread
        // arguments (`CallSpread`) are compiler-made Arrays; anything else is
        // malformed bytecode, which declines.
        let array_reg = match OP {
            1 => Some(a),
            2 => Some(b),
            _ => None,
        };
        if let Some(r) = array_reg {
            let v = self.get(base, r);
            if !v.is_heap() || !matches!(self.heap.get(v.heap_index()), HeapObj::Array(_)) {
                return SELF_CALL_DEOPT;
            }
        }
        // The window's Values are roots, so the safe point may precede the
        // operand reads; an op that allocates every iteration (a fresh array)
        // then cannot starve the collector.
        self.maybe_gc();
        self.jit.hot.call_depth += 1;
        let r = match OP {
            0 => {
                let s = self.get(base, a);
                // A LIVE-mapped arguments source: refresh its dense slots
                // first (the array fast path reads them directly).
                if s.is_heap() {
                    self.args_sync_dense(s.heap_index());
                }
                self.iter_to_array(s, (packed_args >> 16) as u32)
            }
            1 => {
                let arr = self.get(base, a);
                let vv = self.get(base, b);
                let spread = (packed_args >> 32) & 1 != 0;
                // A Set cannot have mapped arguments or indexed array
                // overlays. Use the same iterator proof as array_append_op,
                // including subclass overrides and %SetIteratorPrototype%.next.
                // The bulk copy skips tombstones, marks old destinations and
                // invalidates array mirrors. No iterator is read on a decline.
                if spread
                    && jit_set_spread_enabled()
                    && vv.is_heap()
                    && matches!(self.heap.get(vv.heap_index()), HeapObj::Set(_))
                    && self.builtin_iter_fast(vv, false)
                    && self
                        .extend_from_set(
                            arr.heap_index(),
                            vv.heap_index(),
                            self.coll_dead_prefix(vv.heap_index()),
                        )
                        .unwrap_or(false)
                {
                    Ok(arr)
                } else {
                    self.array_append_op(arr.heap_index(), vv, spread).map(|()| arr)
                }
            }
            _ => {
                let callee = self.get(base, a);
                let args = self.get(base, b);
                let ip = (packed_fip as u32) as usize;
                // (It counts the call itself.)
                self.jit.hot.call_depth -= 1;
                if let Some(bits) = self.jit_spread_call(callee, Value::UNDEFINED, args, base, ip) {
                    return bits;
                }
                self.jit.hot.call_depth += 1;
                self.with_spread_list(args, |vm, args| vm.call_value(callee, Value::UNDEFINED, args))
            }
        };
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The implementation behind [`jit_to_str_ic`]: `to_concat_piece` on the
    /// caller's register, the result's bits.
    #[cfg(jit_native)]
    pub(crate) fn jit_region_to_str_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_args: u64,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let v = self.get(base, (packed_args & 0xFFFF) as u16);
        // A string is its own result, and an Int stays one for the join: no
        // user code, nothing to count.
        if v.is_int()
            || (v.is_heap()
                && matches!(self.heap.get(v.heap_index()), HeapObj::Str(_) | HeapObj::Cons { .. }))
        {
            return v.bits();
        }
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        self.jit.hot.call_depth += 1;
        let r = self.to_str_value(v);
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(s) => s.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The implementation behind [`jit_instanceof_ic`]: `instance_of_op` on the
    /// caller's two registers, its result as a boolean's bits.
    #[cfg(jit_native)]
    pub(crate) fn jit_region_instanceof_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
    ) -> u64 {
        use crate::codegen::{CALL_THREW, SELF_CALL_DEOPT};
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let c = self.get(base, ((packed_args >> 16) & 0xFFFF) as u16);
        let v = self.get(base, (packed_args & 0xFFFF) as u16);
        if let Some(b) = self.instanceof_fast(c, v) {
            return Value::bool(b).bits();
        }
        // A class with its own static `[Symbol.hasInstance]` method: what
        // `instance_of_op` calls (with `c` as `this` and `v` its argument,
        // the result made a boolean), called native to native from this
        // window, where `v` already sits in its register. Through
        // `call_value` each test ran the method in a nested interpreter
        // loop (105 ns a test). A decline has done nothing.
        if let Some(h) = self.jit_own_has_instance(c) {
            let func_id = (packed_fip >> 32) as usize;
            let val_reg = packed_args & 0xFFFF;
            if func_id < self.main_func_count.saturating_add(self.eval_funcs.len()) {
                let caller_regs = self.func(func_id).reg_count.max(1) as u64;
                if val_reg < caller_regs {
                    // SAFETY: `val_reg` is a register of this window.
                    let args = unsafe { caller_base_ptr.add(val_reg as usize) };
                    let r = self.jit_cross_call_impl::<false>(
                        caller_base_ptr,
                        args,
                        1 | (caller_regs << 16),
                        h.bits(),
                        Some(c),
                    );
                    if r == CALL_THREW {
                        return r;
                    }
                    if r != SELF_CALL_DEOPT {
                        return Value::bool(self.truthy(Value::from_bits(r))).bits();
                    }
                }
            }
        }
        self.jit.hot.call_depth += 1;
        let r = self.instance_of_op(c, v);
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(b) => Value::bool(b).bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// `new C(...)` of a base class with an explicit constructor, from
    /// compiled code: the interpreter's flat path (`flat_new_class_instance`
    /// makes the instance and runs its field initializers), then the
    /// constructor's body with `this` the instance and `new.target` the
    /// class, frame-free when nothing in it can see `new.target`, else on a
    /// frame. `None` (nothing done) for every other kind of class.
    ///
    /// Once the field initializers have run nothing may replay them, so a
    /// frame that cannot be set up (only the stack's depth can refuse one)
    /// throws its RangeError here instead of declining, as the interpreter's
    /// own flat `new` does.
    #[cfg(jit_native)]
    fn jit_new_base_class(
        &mut self,
        cv: Value,
        base: usize,
        arg_base: u16,
        argc: u16,
        packed_fip: u64,
    ) -> Option<u64> {
        use crate::codegen::{CALL_THREW, SELF_CALL_DEOPT};
        if !cv.is_heap() || !matches!(self.heap.get(cv.heap_index()), HeapObj::Class(_)) {
            return None;
        }
        // The last class this resolved, while its slot holds the same object
        // (a class's constructor and kind never change; the version moves
        // when the slot is freed) and no second realm exists.
        let ci = cv.heap_index();
        let memo = self.new_class_memo;
        let target = if memo.0 == cv.bits()
            && memo.1 == self.heap.version_of(ci)
            && self.obj_realm.is_empty()
            && self.realm_global_objs.is_empty()
        {
            (memo.2, memo.3, Value::from_bits(memo.4))
        } else {
            let t = self.flat_new_class_target(cv)?;
            self.new_class_memo = (cv.bits(), self.heap.version_of(ci), t.0, t.1, t.2.bits());
            t
        };
        // A body that only stores its arguments: the finished instance.
        if let Some(v) = self.ctor_store_new(target.0, cv.heap_index(), Value::UNDEFINED, base, arg_base, argc) {
            return Some(v.bits());
        }
        self.jit.hot.call_depth += 1;
        let made = self.flat_new_class_make(cv, target);
        self.jit.hot.call_depth -= 1;
        let (fid, closure, obj, f) = match made {
            Ok(made) => made,
            Err(t) => {
                self.osr_deopt_exempt = true;
                return Some(self.jit_thrown_to_sentinel(t));
            }
        };
        let rooted = self.host_result_roots.len();
        self.host_result_roots.push(obj);
        if self.ctor_body_framefree(fid) {
            let at = base + arg_base as usize;
            self.jit.hot.call_depth += 1;
            let r = self.call_compiled_windowed(f, obj, WinArgs::Regs { at, argc }, fid, closure);
            self.jit.hot.call_depth -= 1;
            if let Some(r) = r {
                self.host_result_roots.truncate(rooted);
                return Some(match r {
                    Ok(ret) => {
                        self.learn_ctor_field_hint(fid, obj);
                        if let Some((slot, _)) = self.resolve_ctor_chain_cached(ci) {
                            self.promote_ctor_chain_new_class(slot, ci, fid);
                        }
                        if self.is_object_value(ret) {
                            ret.bits()
                        } else {
                            obj.bits()
                        }
                    }
                    Err(t) => {
                        self.osr_deopt_exempt = true;
                        self.jit_thrown_to_sentinel(t)
                    }
                });
            }
        }
        self.pending_new_target = cv;
        let ip = (packed_fip as u32) as usize;
        let bits = self.jit_frame_call(fid, closure, obj, base, arg_base, argc, ip, f);
        self.pending_new_target = Value::UNDEFINED;
        self.host_result_roots.truncate(rooted);
        if bits == SELF_CALL_DEOPT {
            self.osr_deopt_exempt = true;
            return Some(self.jit_thrown_to_sentinel(Thrown::from_static("RangeError: Maximum call stack size exceeded")));
        }
        if bits == CALL_THREW {
            return Some(bits);
        }
        self.learn_ctor_field_hint(fid, obj);
        if let Some((slot, _)) = self.resolve_ctor_chain_cached(ci) {
            self.promote_ctor_chain_new_class(slot, ci, fid);
        }
        let ret = Value::from_bits(bits);
        Some(if self.is_object_value(ret) { bits } else { obj.bits() })
    }

    /// Dedicated implementation behind [`jit_super_ctor_ic`]: executes
    /// `Instr::SuperCtor` directly from its register-packed operands without
    /// bytecode re-decode and polls GC only when `gc_requested()`.
    #[cfg(jit_native)]
    pub(crate) fn jit_super_ctor_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
        argc: u16,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let ip = (packed_fip as u32) as usize;
        let home_class_id = (packed_args >> 32) as u32;
        let ctor = ((packed_args >> 16) & 0xFFFF) as u16;
        let arg_base = (packed_args & 0xFFFF) as u16;
        if self.heap.gc_requested() {
            self.maybe_gc();
        }
        self.jit.hot.call_depth += 1;
        let r = self.super_ctor_call(base, ip, ctor, home_class_id, arg_base, argc);
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(()) => self.get(base, 0).bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// `new D(...)` of a derived class (either with its own explicit
    /// constructor or a plain ctor-less subclass chain leading to an explicit
    /// derived/base ancestor or empty base class), from compiled code.
    #[cfg(jit_native)]
    fn jit_new_derived_class(
        &mut self,
        cv: Value,
        base: usize,
        arg_base: u16,
        argc: u16,
        packed_fip: u64,
    ) -> Option<u64> {
        use crate::codegen::{CALL_THREW, SELF_CALL_DEOPT};
        use super::run::CtorChainTarget;
        if !cv.is_heap() {
            return None;
        }
        let ci = cv.heap_index();
        // `jit_new_base_class` already handled direct base classes; only handle
        // derived classes (`parent.is_some()`, `!extends_null`) here.
        match self.heap.get(ci) {
            HeapObj::Class(c) if c.parent.is_some() && !c.extends_null && c.dec.is_none() => {}
            _ => return None,
        }
        if !self.obj_realm.is_empty()
            || !self.realm_global_objs.is_empty()
            || self.get_function_realm(cv) != 0
        {
            return None;
        }
        // A chain that only stores its arguments: the finished instance.
        if let Some(v) = self.ctor_store_new_derived(ci, base, arg_base, argc) {
            return Some(v.bits());
        }
        let (chain_slot, entry) = self.resolve_ctor_chain_cached(ci)?;
        if entry.kind == 3 {
            // Plain ctor-less `Array` subclass (`class NodeList extends Array {}`):
            // allocate the `Array` directly and stamp its subclass prototype,
            // bypassing `construct_class`, throwaway `ObjMap`, and `Heap::replace`.
            if self.heap.gc_requested() {
                self.maybe_gc();
            }
            let sub_proto = entry.target_val;
            let aidx = if argc == 0 {
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    match self.heap.alloc_array_ready(&[]) {
                        Some(idx) => idx,
                        None => self.heap.alloc_array_settled(Vec::new()),
                    }
                }
                #[cfg(feature = "safe-sandbox")]
                {
                    self.heap.alloc_array_settled(Vec::new())
                }
            } else if argc == 1 {
                let a0 = self.get(base, arg_base);
                if a0.is_number() {
                    let (items, sparse) = match self.array_ctor_holes(a0.as_f64(), false) {
                        Ok(parts) => parts,
                        Err(err) => {
                            self.osr_deopt_exempt = true;
                            return Some(self.jit_thrown_to_sentinel(err));
                        }
                    };
                    let idx = self.heap.alloc_array_settled(items);
                    if let Some(len) = sparse {
                        self.array_js_len.insert(idx, len);
                    }
                    idx
                } else {
                    #[cfg(not(feature = "safe-sandbox"))]
                    {
                        match self.heap.alloc_array_ready(&[a0]) {
                            Some(idx) => idx,
                            None => self.heap.alloc_array_settled(vec![a0]),
                        }
                    }
                    #[cfg(feature = "safe-sandbox")]
                    {
                        self.heap.alloc_array_settled(vec![a0])
                    }
                }
            } else {
                let mut items = Vec::with_capacity(argc as usize);
                for k in 0..argc {
                    items.push(self.get(base, arg_base + k));
                }
                self.heap.alloc_array_settled(items)
            };
            self.note_array_custom_proto(aidx, false);
            self.proto_of.insert(aidx, sub_proto);
            #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
            if (entry.flags & crate::vm::CTOR_CHAIN_NEW_CLASS_OK) == 0 {
                self.derived_ctor_chain_cache[chain_slot].flags |=
                    crate::vm::CTOR_CHAIN_NEW_CLASS_OK;
            }
            return Some(Value::heap(aidx).bits());
        }
        if entry.kind == 0 {
            let obj = Value::heap(self.heap.alloc_ctor_object(0, Some(ci)));
            return Some(obj.bits());
        }
        let target_val = entry.target_val;
        let target_is_derived = entry.kind == 2;
        let f = entry.ctor_fn;
        let (fid, closure) = (entry.ctor_fid, entry.closure);
        let ctor_fid = entry.ctor_fid;
        let hint = self
            .ctor_field_hint
            .get(ctor_fid as usize)
            .copied()
            .unwrap_or(0);
        let obj = Value::heap(self.heap.alloc_ctor_object(hint as usize, Some(ci)));
        let rooted = self.host_result_roots.len();
        self.host_result_roots.push(obj);
        if !target_is_derived {
            // Walked through plain ctor-less derived subclasses to an explicit
            // base constructor (`target_val`): run its brand + fields, then its
            // body with `new.target = cv`.
            if entry.has_private_names() {
                self.brand_instance(obj, target_val);
            }
            if entry.has_field_thunk() {
                if let Err(t) = self.run_field_thunk(obj, target_val) {
                    self.host_result_roots.truncate(rooted);
                    self.osr_deopt_exempt = true;
                    return Some(self.jit_thrown_to_sentinel(t));
                }
            }
            if self.ctor_body_framefree(fid) {
                let at = base + arg_base as usize;
                self.jit.hot.call_depth += 1;
                let r = self.call_compiled_windowed(f, obj, WinArgs::Regs { at, argc }, fid, closure);
                self.jit.hot.call_depth -= 1;
                if let Some(r) = r {
                    self.host_result_roots.truncate(rooted);
                    return Some(match r {
                        Ok(ret) => {
                            self.learn_ctor_field_hint(ctor_fid, obj);
                            self.promote_ctor_chain_new_class(chain_slot, ci, ctor_fid);
                            if self.is_object_value(ret) {
                                ret.bits()
                            } else {
                                obj.bits()
                            }
                        }
                        Err(t) => {
                            self.osr_deopt_exempt = true;
                            self.jit_thrown_to_sentinel(t)
                        }
                    });
                }
            }
            self.pending_new_target = cv;
            let ip = (packed_fip as u32) as usize;
            let bits = self.jit_frame_call(fid, closure, obj, base, arg_base, argc, ip, f);
            self.pending_new_target = Value::UNDEFINED;
            self.host_result_roots.truncate(rooted);
            if bits == SELF_CALL_DEOPT {
                self.osr_deopt_exempt = true;
                return Some(self.jit_thrown_to_sentinel(Thrown::from_static("RangeError: Maximum call stack size exceeded")));
            }
            if bits == CALL_THREW {
                return Some(bits);
            }
            self.learn_ctor_field_hint(ctor_fid, obj);
            self.promote_ctor_chain_new_class(chain_slot, ci, ctor_fid);
            let ret = Value::from_bits(bits);
            return Some(if self.is_object_value(ret) { bits } else { obj.bits() });
        }
        // Explicit derived constructor (either `cv` itself or an explicit derived
        // ancestor reached through plain ctor-less subclasses): try frame-free first.
        let at = base + arg_base as usize;
        self.jit.hot.call_depth += 1;
        let ff = self.call_derived_ctor_windowed(chain_slot, entry, obj, at, argc, cv);
        self.jit.hot.call_depth -= 1;
        let fail = |vm: &mut Self, message: &'static str| {
            vm.osr_deopt_exempt = true;
            Some(vm.jit_thrown_to_sentinel(Thrown::from_static(message)))
        };
        if let Some(res) = ff {
            self.host_result_roots.truncate(rooted);
            let out = match res {
                Ok(o) => o,
                Err(t) => {
                    self.osr_deopt_exempt = true;
                    return Some(self.jit_thrown_to_sentinel(t));
                }
            };
            if self.is_object_value(out.ret) {
                return Some(out.ret.bits());
            }
            if out.ret != Value::UNDEFINED {
                return fail(
                    self,
                    "TypeError: Derived constructors may only return object or undefined",
                );
            }
            if !out.super_done {
                return fail(
                    self,
                    "ReferenceError: Must call super constructor in derived class before returning from derived constructor",
                );
            }
            if out.super_this.is_heap() {
                self.brand_instance(out.super_this, cv);
                return Some(out.super_this.bits());
            }
            self.learn_ctor_field_hint(ctor_fid, obj);
            self.promote_ctor_chain_new_class(chain_slot, ci, ctor_fid);
            return Some(obj.bits());
        }
        self.this_tdz.insert(obj.heap_index());
        self.pending_new_target = cv;
        let ip = (packed_fip as u32) as usize;
        let bits = self.jit_frame_call(fid, closure, obj, base, arg_base, argc, ip, f);
        // A declined frame setup leaves it unconsumed; nothing else may see it.
        self.pending_new_target = Value::UNDEFINED;
        self.host_result_roots.truncate(rooted);
        if bits == SELF_CALL_DEOPT {
            // No frame could be pushed and nothing ran: the general path
            // raises what the interpreter raises. (The instance is garbage,
            // and its mark goes with it.)
            self.this_tdz.remove(&obj.heap_index());
            return None;
        }
        if bits == CALL_THREW {
            return Some(bits);
        }
        let ret = Value::from_bits(bits);
        // An object the body returns replaces the instance, as it stands.
        if self.is_object_value(ret) {
            return Some(bits);
        }
        // A derived constructor returns an object or undefined, and must
        // have initialized `this` with `super(...)`.
        if ret != Value::UNDEFINED {
            return fail(self, "TypeError: Derived constructors may only return object or undefined");
        }
        if !self.super_called.contains(&obj.heap_index()) {
            return fail(
                self,
                "ReferenceError: Must call super constructor in derived class before returning from derived constructor",
            );
        }
        // What `super(...)` produced in place of the instance (a parent's
        // return-override) is the result.
        if let Some(st) = self.super_this.get(&obj.heap_index()).copied() {
            self.brand_instance(st, cv);
            return Some(st.bits());
        }
        self.learn_ctor_field_hint(ctor_fid, obj);
        self.promote_ctor_chain_new_class(chain_slot, ci, ctor_fid);
        Some(obj.bits())
    }

    /// `new F(args…)` from a compiled region or Tier C body when `F` is a plain
    /// constructor function: what `construct` does for one (the instance's
    /// [[Prototype]] from `F.prototype`, the body run with `this` bound to the
    /// new object and `new.target` to `F`, an object result replacing the
    /// instance), with the arguments read from the caller's window and the
    /// frame pushed as a region call pushes one (`jit_frame_call`). A million
    /// constructions paid an argument vector, a host-root scope, `construct`'s
    /// built-in arms and `call_value` around each body. `None`, with nothing
    /// done, for anything else (a class, a bound function, a proxy, a
    /// built-in, a function that cannot construct, a second realm alive).
    #[cfg(jit_native)]
    fn jit_new_plain_fn(
        &mut self,
        cv: Value,
        base: usize,
        arg_base: u16,
        argc: u16,
        packed_fip: u64,
    ) -> Option<u64> {
        use crate::codegen::{CALL_THREW, SELF_CALL_DEOPT};
        let (fid, closure) = self.ic_plain_fn(cv)?;
        {
            let p = self.func(fid as usize);
            if p.non_constructable || p.lexical_this {
                return None;
            }
        }
        if !self.obj_realm.is_empty() || !self.realm_global_objs.is_empty() || self.get_function_realm(cv) != 0
        {
            return None;
        }
        // OrdinaryCreateFromConstructor with newTarget = F, as the Func arm of
        // `construct_with_newtarget_rooted` does it.
        let mut proto = self.prototype_of(cv).unwrap_or(Value::UNDEFINED);
        if !self.is_object_value(proto) {
            if let Some(rp) = self.realm_proto_fallback(cv, self.obj_proto) {
                proto = Value::heap(rp);
            }
        }
        // `proto` is this version's: replacing `F.prototype` moves it.
        let ver = self.heap.version_of(cv.heap_index());
        // A body that only stores its arguments: the finished instance.
        if let Some(v) = self.ctor_store_new(fid, u32::MAX, proto, base, arg_base, argc) {
            return Some(v.bits());
        }
        let hint = self.ctor_field_hint.get(fid as usize).copied().unwrap_or(0);
        let obj = Value::heap(self.heap.alloc_ctor_object(hint as usize, None));
        if proto.is_heap() {
            self.proto_of.insert(obj.heap_index(), proto);
        }
        // The instance is a Rust local until the frame's window holds it as
        // `this`: keep it rooted across the frame setup.
        let rooted = self.host_result_roots.len();
        self.host_result_roots.push(obj);
        // A body nothing in which can see `new.target` runs frame-free, as a
        // compiled caller's call of it would: no frame for it to read.
        if self.ctor_body_framefree(fid) {
            let at = base + arg_base as usize;
            self.jit.hot.call_depth += 1;
            let r = self.call_compiled_windowed(cv, obj, WinArgs::Regs { at, argc }, fid, closure);
            self.jit.hot.call_depth -= 1;
            if let Some(r) = r {
                self.host_result_roots.truncate(rooted);
                return Some(match r {
                    Ok(ret) => {
                        self.learn_ctor_field_hint(fid, obj);
                        self.promote_plain_ctor(cv, ver, fid, closure, proto);
                        if self.is_object_value(ret) {
                            ret.bits()
                        } else {
                            obj.bits()
                        }
                    }
                    Err(t) => {
                        self.osr_deopt_exempt = true;
                        self.jit_thrown_to_sentinel(t)
                    }
                });
            }
        }
        self.pending_new_target = cv;
        let ip = (packed_fip as u32) as usize;
        let bits = self.jit_frame_call(fid, closure, obj, base, arg_base, argc, ip, cv);
        // A declined frame setup leaves it unconsumed; nothing else may see it.
        self.pending_new_target = Value::UNDEFINED;
        self.host_result_roots.truncate(rooted);
        if bits == SELF_CALL_DEOPT || bits == CALL_THREW {
            return Some(bits);
        }
        self.learn_ctor_field_hint(fid, obj);
        let ret = Value::from_bits(bits);
        Some(if self.is_object_value(ret) { bits } else { obj.bits() })
    }

    /// The implementation behind the region call helpers `jit_call_method_ic` /
    /// `jit_call_ic` / `jit_call_with_this_ic` (`call_kind`: 0 plain, 1 legacy
    /// method lookup, 2 captured callee + explicit receiver). A compiled OSR
    /// region reached a call op: consult the SAME per-site inline cache the
    /// interpreter uses, push the resolved plain user function with FULL
    /// `setup_call` semantics (this-binding, rest, arguments object,
    /// MAX_FRAMES), and run it to completion via `run_loop`. Three-state
    /// result (see the helper docs): result bits / `SELF_CALL_DEOPT` /
    /// `CALL_THREW`.
    ///
    /// Reentrancy contract (what the calling region may rely on):
    /// * `self.regs` never reallocates (pinned by `reserve_jit_regs`; every
    ///   growth site checks `regs_would_overflow`) — the region's window base
    ///   (rbx) stays valid. The callee windows are appended above the region's
    ///   frame and truncated back before this returns.
    /// * `self.globals` never reallocates — r12 stays valid.
    /// * The heap's versions array and the JIT IC table MAY move (the callee
    ///   can allocate, and can trigger a nested region compile — nested
    ///   execution runs at `jit_recurse_depth == 0`, so the JIT gates are
    ///   open) — the region RE-FETCHES r13/r14 after this helper returns.
    /// * A nested deopt can EVICT the (still-running) calling region; evicted
    ///   regions are parked in `Jit::retired`, never dropped mid-run.
    /// * No `Value` is held in native registers across this call (the memory
    ///   path stores every result to the reg file before the next op), and
    ///   this function holds no `Vec<Value>` across the callee run — all live
    ///   values sit in regs/frames/heap, the GC root set.
    ///
    /// Depth: each level nests `run_loop` on the Rust stack, so recursion
    /// through region call sites is capped at `JIT_REGION_CALL_MAX`; past it
    /// the call deopts to the interpreter's flat frames (and sets
    /// `osr_deopt_exempt` so the region isn't punished for legal recursion).
    #[cfg(jit_native)]
    pub(crate) fn jit_region_call_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed_args: u64,
        argc: u16,
        call_kind: u8,
    ) -> u64 {
        use crate::codegen::{CALL_THREW, SELF_CALL_DEOPT};
        let is_method = call_kind == 1;
        let has_explicit_this = call_kind == 2;
        if self.at_call_cap() {
            // Legal-but-deep recursion: not a region-quality signal — don't
            // count it toward eviction.
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        // A safe point by the contract above. A user callee polls again at its
        // frame push, but a native one (`"abc".replace("b", "x")`, `parseInt`)
        // had none, so a compiled loop calling one ran a single collection in
        // a million and a half calls.
        self.maybe_gc();
        let func_id = (packed_fip >> 32) as u32;
        let ip = (packed_fip as u32) as usize;
        let arg_base = (packed_args & 0xFFFF) as u16;
        // Caller window base as a slot index (the region tracks it by raw
        // pointer; the buffer is pinned, so the offset is stable).
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;

        // Resolve through the interpreter's per-site IC — IDENTICAL resolution
        // order to the interpreter (which consults the IC first). What the IC
        // won't claim — '#private' names, builtins, natives, accessors,
        // generators/async, exotic receivers — takes the miss arm below, which
        // completes the call the way the interpreter's CallMethod slow arm does.
        let (fid, closure, this_v, callee_v) = if is_method {
            let obj = ((packed_args >> 16) & 0xFFFF) as u16;
            let name = (packed_args >> 32) as u32;
            let recv = self.get(base, obj);
            if let Some(bits) = self.native_site_call(packed_fip, name, recv, base, arg_base, argc) {
                return bits;
            }
            if let Some(callee) = self.jit_suspending_method(packed_fip, recv) {
                return self.jit_start_suspending(callee, recv, base, arg_base, argc);
            }
            // `func()` borrows &'p (program lifetime) — outlives `&mut self`.
            let key: &str = &self.func(func_id as usize).string_constants[name as usize];
            // `recv.#m()` of a private METHOD: resolved through the site's
            // way 0 (filled on a miss) and called as a resolved method below,
            // instead of being looked up without the site and run through
            // `call_value` by the miss arm. A private accessor or field, or a
            // receiver without the brand, keeps that arm.
            let private = if crate::vm::is_private_key(key) {
                let m = self.jit_private_method_callee(func_id, ip, base, recv, name, key);
                if let Some(m) = m.filter(|&m| self.is_suspending_fn(m)) {
                    return self.jit_start_suspending(m, recv, base, arg_base, argc);
                }
                m.and_then(|m| self.ic_plain_fn(m).map(|(f, c)| (f, c, m)))
                    .filter(|&(f, _, _)| !self.func(f as usize).lexical_this)
            } else {
                None
            };
            if let Some((fid, closure, m)) = private {
                (fid, closure, recv, m)
            } else {
                // Fast callable-receiver lanes (matching interpreter order):
                // 1. `fn.call` / `fn.bind` / `fn.apply` on Func/Closure/Native/Bound
                //    (skipping `ic_call_method` which never caches non-Object receivers,
                //    and serving `_createForOfIteratorHelperLoose`'s `it.call(r)` and
                //    `it.next.bind(it)` without touching `try_builtin_method`).
                // 2. Class static methods & function own methods (`NodePath.get(...)`).
                let mut callable_method: Option<(u32, u32, Value)> = None;
                if recv.is_heap()
                    && matches!(self.heap.get(recv.heap_index()), HeapObj::Date(_))
                    && self.native_site_fill(packed_fip, name, recv, key)
                {
                    if let Some(bits) = self.native_site_call(packed_fip, name, recv, base, arg_base, argc) {
                        return bits;
                    }
                }
                // A metered run keeps the route it is charged for.
                #[cfg(feature = "instrument")]
                let array_direct = !self.jit.metered();
                #[cfg(not(feature = "instrument"))]
                let array_direct = true;
                if recv.is_heap() {
                    match self.heap.get(recv.heap_index()) {
                        // `p.then(f)` of a promise nothing was changed about.
                        HeapObj::Promise { .. } if array_direct && argc != 0 && key == "then" => {
                            // SAFETY: the arguments are in the caller's window.
                            let args = unsafe { caller_base_ptr.add(arg_base as usize) };
                            if let Some(bits) = self.jit_promise_then_run(recv.heap_index(), args, argc.into()) {
                                return bits;
                            }
                        }
                        // 0a. The step of a generator whose body is compiled.
                        HeapObj::Generator(_)
                            if key == "next"
                                && self.realm_global_objs.is_empty()
                                && self.gen_method_pristine(recv.heap_index(), "next") =>
                        {
                            let sent = if argc == 0 { Value::UNDEFINED } else { self.get(base, arg_base) };
                            return self.jit_gen_next(recv.heap_index(), sent);
                        }
                        // 0. An Array method on a plain array, at a site that
                        //    has no lane of its own for it (a body compiled
                        //    before the receiver's kind was known, a receiver
                        //    read from a property: `this.stack.indexOf(name)`,
                        //    `rules.some(f)`, `parts.reduce(f, 0)`). No call
                        //    cache holds a native, so each such call missed
                        //    the method cache, asked the megamorphic memo,
                        //    the iterator and DataView lanes and the whole
                        //    dispatcher preamble of other receiver kinds
                        //    before it reached the Array arm: about 100 ns
                        //    around `stack.indexOf(x)` on six elements. The
                        //    arm is called here, on its own conditions: no
                        //    second realm, no own property of the name, the
                        //    default prototype (a subclass instance takes arm
                        //    3), and the arm's own proof that the name is
                        //    still the intrinsic. `Ok(None)` goes on below.
                        HeapObj::Array(_)
                            if array_direct
                                && self.realm_global_objs.is_empty()
                                && !self.proto_of.has(recv.heap_index())
                                && crate::vm::builtins::arr_memo_id(key).is_some_and(|m| m != 31) =>
                        {
                            let idx = recv.heap_index();
                            if self.arr_props.is_empty()
                                || !self.arr_props.get(&idx).is_some_and(|m| m.pos(key).is_some())
                            {
                                let called = self.with_argv(base, arg_base, argc, |vm, argv| {
                                    crate::vm::builtins::builtin_stats_count(vm, recv, key);
                                    vm.array_arm_method(idx, key, argv)
                                });
                                match called {
                                    Ok(Some(v)) => return v.bits(),
                                    Ok(None) => {}
                                    Err(t) => return self.jit_thrown_to_sentinel(t),
                                }
                            }
                        }
                        // 0b. A String method on a primitive string, likewise
                        //     (`line.split(sep)`, `text.isWellFormed()`): the
                        //     interpreter's direct lane, which answers exactly
                        //     when the dispatcher's string arm would and has
                        //     done nothing observable when it declines.
                        HeapObj::Str(_) | HeapObj::Cons { .. }
                            if array_direct && crate::vm::builtins::str_memo_id(key).is_some() =>
                        {
                            match self.interp_string_method_fast(recv.heap_index(), key, base, arg_base, argc) {
                                Ok(Some(v)) => return v.bits(),
                                Ok(None) => {}
                                Err(t) => return self.jit_thrown_to_sentinel(t),
                            }
                        }
                        target @ (HeapObj::Func(_)
                        | HeapObj::Closure { .. }
                        | HeapObj::Native(_)
                        | HeapObj::Bound { .. }) => {
                            // The JS inliner accepts only Func/Closure and the
                            // native lanes only Native. Avoid probing both or
                            // refreshing Function.prototype twice on a miss.
                            let native = matches!(target, HeapObj::Native(_));
                            let plain = matches!(target, HeapObj::Func(_) | HeapObj::Closure { .. });
                            if key == "bind" {
                                // The bind helper refreshes its own witness.
                                if let Some(b) =
                                    self.interp_fn_bind_fast(recv, base, arg_base, argc)
                                {
                                    return b.bits();
                                }
                            } else if plain && matches!(key, "call" | "apply") {
                                if let Some(bits) = self.try_fn_call_apply_inline(
                                    caller_base_ptr,
                                    func_id,
                                    ip,
                                    recv,
                                    key == "apply",
                                    base,
                                    arg_base,
                                    argc,
                                ) {
                                    return bits;
                                }
                            } else if native && matches!(key, "call" | "apply") && self.native_quick_ok() {
                                self.refresh_ci_pristine();
                                let apply = key == "apply";
                                let id = if apply { self.fn_apply_native_target(recv) } else { self.fn_call_native_target(recv) };
                                if let Some(id) = id {
                                    if let Some(bits) = self.jit_native_call_apply(id, apply, base, arg_base, argc) {
                                        return bits;
                                    }
                                }
                            } else if native && key == "call" {
                                self.refresh_ci_pristine();
                                if let Some(id) = self.fn_call_native_target(recv) {
                                    let (this_v, args_at, n) = if argc == 0 {
                                        (Value::UNDEFINED, arg_base, 0)
                                    } else {
                                        (self.get(base, arg_base), arg_base + 1, argc - 1)
                                    };
                                    if let Some(it) = self.interp_array_values_call(id, this_v) {
                                        return it.bits();
                                    }
                                    let called = self.with_argv(base, args_at, n, |vm, argv| {
                                        vm.call_native(id, this_v, argv)
                                    });
                                    return match called {
                                        Ok(v) => v.bits(),
                                        Err(t) => self.jit_thrown_to_sentinel(t),
                                    };
                                }
                            } else if native && key == "apply" {
                                self.refresh_ci_pristine();
                                if let Some(id) = self.fn_apply_native_target(recv) {
                                    let this_v = if argc == 0 {
                                        Value::UNDEFINED
                                    } else {
                                        self.get(base, arg_base)
                                    };
                                    let list = if argc < 2 {
                                        Value::UNDEFINED
                                    } else {
                                        self.get(base, arg_base + 1)
                                    };
                                    if let Some(args) = self.interp_apply_list(list) {
                                        return match self.call_native_held(id, this_v, &args) {
                                            Ok(v) => v.bits(),
                                            Err(t) => self.jit_thrown_to_sentinel(t),
                                        };
                                    }
                                }
                            }
                            if !crate::vm::helpers_misc::is_private_key(key) {
                                if let Some(f) = self.fn_own_data_read(recv, key) {
                                    if let Some((fid, closure)) = self.plain_fn_entry(f) {
                                        callable_method = Some((fid, closure, f));
                                        // The site's next call finds it from
                                        // compiled code.
                                        crate::vm::helpers_misc::warm_mega_method_memo(self, recv, func_id, name, key);
                                    }
                                }
                            }
                        }
                        HeapObj::Class(_) => {
                            // Private static methods (`this.#m()`) require a
                            // brand check; never bypass it via `class_static_data_read`.
                            if !crate::vm::helpers_misc::is_private_key(key) {
                                if let Some(f) = self.class_static_data_read(recv, key) {
                                    if self.is_suspending_fn(f) {
                                        return self.jit_start_suspending(f, recv, base, arg_base, argc);
                                    }
                                    if let Some((fid, closure)) = self.plain_fn_entry(f) {
                                        callable_method = Some((fid, closure, f));
                                        crate::vm::helpers_misc::warm_mega_method_memo(self, recv, func_id, name, key);
                                    }
                                }
                            }
                        }
                        // 0c. A builtin that a constructor or a namespace
                        //     object holds itself (`Object.is(a, b)`,
                        //     `Reflect.ownKeys(o)`): the site remembers which,
                        //     as the interpreter's does.
                        HeapObj::Object(m)
                            if array_direct
                                && (m.is_ctor || self.ic_site_native(func_id, ip))
                                && !crate::vm::is_private_key(key) =>
                        {
                            if self.native_site_fill(packed_fip, name, recv, key) {
                                if let Some(bits) = self.native_site_call(packed_fip, name, recv, base, arg_base, argc) {
                                    return bits;
                                }
                            }
                            if let Some(id) = self.ic_call_native(func_id, ip, recv, key) {
                                return self.jit_call_held_native(id, recv, base, arg_base, argc);
                            }
                        }
                        // 3. An instance of a class that extends a built-in
                        //    (`tokens.contains(t)`, `nodes.item(i)`,
                        //    `tokens.clear()`): no call cache holds it (it has
                        //    no shape), so it took the builtin fallback, which
                        //    asked each receiver kind's lane in turn, then
                        //    walked the chain and called through `call_value`.
                        //    The walk's remembered answer names the method: a
                        //    function of the program is called as a resolved
                        //    method, a native as `call_value` calls it.
                        HeapObj::Array(_)
                        | HeapObj::Map { .. }
                        | HeapObj::Set(_)
                        | HeapObj::WeakMap { .. }
                        | HeapObj::WeakSet(_)
                        | HeapObj::Date(_)
                        | HeapObj::Promise { .. } => {
                            if let Some(crate::vm::props::ChainHit::Data(f)) =
                                self.subclass_chain_hit(recv.heap_index(), key)
                            {
                                if let Some((fid, closure)) = self.plain_fn_entry(f) {
                                    callable_method = Some((fid, closure, f));
                                } else if f.is_heap()
                                    && matches!(self.heap.get(f.heap_index()), HeapObj::Native(_))
                                {
                                    let called = self.with_argv(base, arg_base, argc, |vm, argv| {
                                        vm.call_value(f, recv, argv)
                                    });
                                    return match called {
                                        Ok(v) => v.bits(),
                                        Err(t) => self.jit_thrown_to_sentinel(t),
                                    };
                                }
                            }
                        }
                        _ => {}
                    }
                } else if recv.is_number() && array_direct {
                    // `n.toFixed(2)`, `n.toString()`: no call cache holds a
                    // Number receiver, so these too went the long way round.
                    if self.native_site_fill(packed_fip, name, recv, key) {
                        if let Some(bits) = self.native_site_call(packed_fip, name, recv, base, arg_base, argc) {
                            return bits;
                        }
                    }
                    match self.try_builtin_method(recv, key, base, arg_base, argc) {
                        Ok(Some(v)) => return v.bits(),
                        Ok(None) => {}
                        Err(t) => return self.jit_thrown_to_sentinel(t),
                    }
                }
                if let Some((fid, closure, callee)) = callable_method {
                    (fid, closure, recv, callee)
                } else {
            self.ic_suspending = Value::UNDEFINED;
            match self.ic_call_method(func_id, ip, recv, key) {
                Some((fid, closure, callee)) => {
                    crate::vm::helpers_misc::warm_mega_method_memo(self, recv, func_id, name, key);
                    (fid, closure, recv, callee)
                }
                None => {
                    // A generator or async method: the call only makes the
                    // generator, or runs up to the first `await`.
                    let suspending = self.ic_suspending;
                    if !suspending.is_undefined() {
                        self.jit_note_suspending_method(packed_fip, recv, key, suspending);
                        return self.jit_start_suspending(suspending, recv, base, arg_base, argc);
                    }
                    if let Some(callee) = crate::vm::helpers_misc::warm_mega_method_memo(
                        self, recv, func_id, name, key,
                    ) {
                        if let Some((fid, closure)) = self.ic_plain_fn(callee) {
                            let packed = argc as u64 | ((self.func(func_id as usize).reg_count.max(1) as u64) << 16);
                            let args_ptr = unsafe { caller_base_ptr.add(arg_base as usize) };
                            let fast = self.jit_cross_call_impl::<false>(
                                caller_base_ptr,
                                args_ptr,
                                packed,
                                callee.bits(),
                                Some(recv),
                            );
                            if fast != SELF_CALL_DEOPT {
                                return fast;
                            }
                            if let Some(this) = self.frame_free_this(fid, callee, recv) {
                                let at = base + arg_base as usize;
                                self.jit.hot.call_depth += 1;
                                let r = self.call_compiled_windowed(callee, this, WinArgs::Regs { at, argc }, fid, closure);
                                self.jit.hot.call_depth -= 1;
                                if let Some(r) = r {
                                    return match r {
                                        Ok(v) => v.bits(),
                                        Err(t) => self.jit_thrown_to_sentinel(t),
                                    };
                                }
                            }
                            return self.jit_frame_call(fid, closure, recv, base, arg_base, argc, ip, callee);
                        }
                    }
                    if argc == 1 && array_direct && key == "hasOwnProperty" {
                        let arg = self.get(base, arg_base);
                        let answer = self.ask_has_own(recv, arg);
                        if answer != SELF_CALL_DEOPT {
                            return answer;
                        }
                    }
                    if array_direct
                        && recv.is_heap()
                        && matches!(self.heap.get(recv.heap_index()), HeapObj::Object(m) if m.class.is_none())
                        && !crate::vm::is_private_key(key)
                    {
                        if self.native_site_fill(packed_fip, name, recv, key) {
                            if let Some(bits) = self.native_site_call(packed_fip, name, recv, base, arg_base, argc) {
                                return bits;
                            }
                        }
                        if let Some(id) = self.ic_call_native(func_id, ip, recv, key) {
                            return self.jit_call_held_native(id, recv, base, arg_base, argc);
                        }
                    }
                    if jit_call_log() {
                        eprintln!("[call] METHOD MISS fn{func_id}@{ip} key={key}");
                    }
                    // `recv.#m()`: PrivateMethodCall's brand check, before any
                    // property lookup. The general-miss tail below used to find
                    // `#m` textually on the prototype chain, so a hot site
                    // called ANOTHER class's same-named private method (or one
                    // inherited through `Object.create(instance)`) where the
                    // interpreter throws. The brand chain is the running code's:
                    // the top frame when this window is that frame, else the
                    // frame-free Tier-C activation that owns it.
                    if crate::vm::is_private_key(key) {
                        let Some(ctx) = self.jit_running_callee(func_id, base) else {
                            return SELF_CALL_DEOPT;
                        };
                        match self.private_method_callee(ctx, recv, key, None, None) {
                            Ok(Some(prop)) => {
                                return self
                                    .jit_call_method_value(recv, key, prop, base, arg_base, argc);
                            }
                            Ok(None) => {}
                            Err(t) => return self.jit_thrown_to_sentinel(t),
                        }
                    }
                    // Builtin fallback: the EXACT paths the interpreter runs
                    // next for this op (`try_builtin_method`, then a
                    // ctor-object native like `Math.floor`) — run to
                    // completion, never deopting after a side effect.
                    return self
                        .jit_method_builtin_fallback(func_id, recv, key, base, arg_base, argc);
                }
            }
                }
            }
        } else {
            let callee_reg = ((packed_args >> 16) & 0xFFFF) as u16;
            let cv = self.get(base, callee_reg);
            let explicit_this = if has_explicit_this {
                let this_reg = (packed_args >> 32) as u16;
                self.get(base, this_reg)
            } else {
                Value::UNDEFINED
            };
            // Fast lane for loose for-of `_step = _iterator()` on a bound
            // array-iterator `next`: bypass `ic_call` (which never caches
            // `Bound` callees) so every loop iteration hits `bound_step_call`
            // directly.
            if !has_explicit_this
                && argc == 0
                && cv.is_heap()
                && matches!(self.heap.get(cv.heap_index()), HeapObj::Bound { .. })
            {
                if let Instr::Call { dst, .. } = self.func(func_id as usize).code[ip] {
                    if let Some(res) = self.bound_step_call(func_id, ip, base, dst, cv) {
                        return match res {
                            Ok(v) => v.bits(),
                            Err(t) => self.jit_thrown_to_sentinel(t),
                        };
                    }
                }
            }
            // CallWithThis carries the exact callable. Only a plain Call
            // consults the per-site cache. Resolve the live discriminant
            // once for an explicit receiver or a polymorphic cache miss.
            let mut resolved = if has_explicit_this {
                None
            } else if let Some(bits) = self.jit_plain_suspending_call(cv, caller_base_ptr, arg_base, argc) {
                return bits;
            } else {
                self.ic_call(func_id, ip, cv)
                    .map(|call| (call.fid, call.closure))
            };
            let direct = resolved.is_none()
                && (has_explicit_this || jit_poly_call_fallback_enabled());
            if direct {
                resolved = self.ic_plain_fn(cv);
            }
            // Fast path for 0-bound-arg `Function.prototype.bind(thisArg)` (e.g.
            // `const baseEscape = turndownService.escape.bind(turndownService)`):
            // unwrap up to 8 zero-arg `Bound` layers (innermost `this` wins per ES
            // spec) and invoke plain `Func`/`Closure` targets directly without
            // returning `SELF_CALL_DEOPT` back to the interpreter.
            let mut bound_resolved: Option<(u32, u32, Value, Value)> = None;
            if resolved.is_none() && cv.is_heap() {
                let mut cur = cv;
                let mut bound_this = explicit_this;
                let mut unwrapped = false;
                for _ in 0..8 {
                    if !cur.is_heap() {
                        break;
                    }
                    match self.heap.get(cur.heap_index()) {
                        HeapObj::Bound { target, this, args } if args.is_empty() => {
                            bound_this = *this;
                            cur = *target;
                            unwrapped = true;
                        }
                        _ => break,
                    }
                }
                if unwrapped {
                    if let Some((fid, closure)) = self.ic_plain_fn(cur) {
                        bound_resolved = Some((fid, closure, bound_this, cur));
                    }
                }
            }
            match resolved
                .map(|(fid, closure)| (fid, closure, explicit_this, cv))
                .or(bound_resolved)
            {
                Some(t) => t,
                None => {
                    if jit_call_log() {
                        eprintln!("[call] CALL MISS fn{func_id}@{ip}");
                    }
                    if self.is_suspending_fn(cv) {
                        return self.jit_start_suspending(cv, explicit_this, base, arg_base, argc);
                    }
                    if !self.jit_native_like_callee(cv) {
                        return SELF_CALL_DEOPT;
                    }
                    // Bound iterator steps were already tried before the IC.
                    if direct {
                        if let Some(bits) =
                            self.jit_builtin_ctor_call(cv, base, arg_base, argc)
                        {
                            return bits;
                        }
                        // A captured boot intrinsic takes the fused
                        // `CallMethod` builtin lanes, as it does in the
                        // interpreter's `CallWithThis` arm (B289): the
                        // lane proves the captured Value identical to
                        // the live prototype intrinsic and otherwise
                        // declines before any effect.
                        if has_explicit_this {
                            if let Instr::CallWithThis { name, .. } =
                                self.func(func_id as usize).code[ip]
                            {
                                if name != crate::bytecode::NO_NAME {
                                    match self.captured_intrinsic_lane(
                                        func_id,
                                        base,
                                        explicit_this,
                                        cv,
                                        name,
                                        arg_base,
                                        argc,
                                    ) {
                                        Ok(Some(v)) => return v.bits(),
                                        Ok(None) => {}
                                        Err(t) => return self.jit_thrown_to_sentinel(t),
                                    }
                                }
                            }
                        }
                        // Fast direct dispatch for main-realm `HeapObj::Native(id)`:
                        // skips `call_value` -> `#[cold] call_value_exotic`. Also
                        // collapses captured `Function.prototype.call` (`own.call(o, k)`
                        // in `mdast-util-to-markdown`, `slice.call(...)`, etc.) straight
                        // into its target native/function without a double `call_native`
                        // + `with_native_recursion_guard` round-trip.
                        if cv.is_heap()
                            && self.realm_global_objs.nonempty_raw == 0
                            && self.realm_fns.is_empty()
                        {
                            if let HeapObj::Native(id) = *self.heap.get(cv.heap_index()) {
                                if id == crate::vm::native::FN_CALL
                                    && has_explicit_this
                                    && explicit_this.is_heap()
                                {
                                    let (this_v, args_at, n) = if argc == 0 {
                                        (Value::UNDEFINED, arg_base, 0)
                                    } else {
                                        (self.get(base, arg_base), arg_base + 1, argc - 1)
                                    };
                                    match *self.heap.get(explicit_this.heap_index()) {
                                        HeapObj::Native(target_id)
                                            if target_id != crate::vm::native::FN_CALL
                                                && target_id != crate::vm::native::FN_APPLY =>
                                        {
                                            let called =
                                                self.with_argv(base, args_at, n, |vm, argv| {
                                                    vm.call_native(target_id, this_v, argv)
                                                });
                                            return match called {
                                                Ok(v) => v.bits(),
                                                Err(t) => self.jit_thrown_to_sentinel(t),
                                            };
                                        }
                                        HeapObj::Func(target_fid) => {
                                            let called =
                                                self.with_argv(base, args_at, n, |vm, argv| {
                                                    vm.call_value_plain(
                                                        explicit_this,
                                                        this_v,
                                                        argv,
                                                        target_fid,
                                                        NO_CLOSURE,
                                                    )
                                                });
                                            return match called {
                                                Ok(v) => v.bits(),
                                                Err(t) => self.jit_thrown_to_sentinel(t),
                                            };
                                        }
                                        HeapObj::Closure { func: target_fid, .. } => {
                                            let clo = explicit_this.heap_index();
                                            let called =
                                                self.with_argv(base, args_at, n, |vm, argv| {
                                                    vm.call_value_plain(
                                                        explicit_this,
                                                        this_v,
                                                        argv,
                                                        target_fid,
                                                        clo,
                                                    )
                                                });
                                            return match called {
                                                Ok(v) => v.bits(),
                                                Err(t) => self.jit_thrown_to_sentinel(t),
                                            };
                                        }
                                        _ => {}
                                    }
                                }
                                // `P.apply(this, arguments)`, likewise.
                                if id == crate::vm::native::FN_APPLY && has_explicit_this {
                                    let arg = |i: u16| if i < argc { self.get(base, arg_base + i) } else { Value::UNDEFINED };
                                    let (this_v, list) = (arg(0), arg(1));
                                    if let Some(bits) = self.jit_apply_staged(explicit_this, this_v, list, base, ip) {
                                        return bits;
                                    }
                                }
                                let called = self.with_argv(base, arg_base, argc, |vm, argv| {
                                    vm.call_native(id, explicit_this, argv)
                                });
                                return match called {
                                    Ok(v) => v.bits(),
                                    Err(t) => self.jit_thrown_to_sentinel(t),
                                };
                            }
                        }
                    }
                    let called = self.with_argv(base, arg_base, argc, |vm, argv| {
                        vm.call_value(cv, explicit_this, argv)
                    });
                    return match called {
                        Ok(v) => v.bits(),
                        Err(t) => {
                            let t = self.named_callee_error(func_id, ip, cv, t);
                            self.jit_thrown_to_sentinel(t)
                        }
                    };
                }
            }
        };

        // MI: a legacy method lookup or an identity-safe captured
        // `CallWithThis` whose exact target is a trivial straight-line body can
        // evaluate it off-frame. Lexical-this arrows must go through setup_call,
        // which substitutes their captured receiver.
        if call_kind != 0 && !self.func(fid as usize).lexical_this && !self.mi_hot(fid) {
            if let Some(bits) = self.try_method_inline(fid, this_v, base, arg_base, argc) {
                return bits;
            }
        }
        // A compiled body with a frame-free entry runs over a fresh window, as
        // a builtin's callback does (`call_compiled_windowed`).
        if let Some(this) = self.frame_free_this(fid, callee_v, this_v) {
            let at = base + arg_base as usize;
            self.jit.hot.call_depth += 1;
            let r = self.call_compiled_windowed(callee_v, this, WinArgs::Regs { at, argc }, fid, closure);
            self.jit.hot.call_depth -= 1;
            if let Some(r) = r {
                return match r {
                    Ok(v) => v.bits(),
                    Err(t) => self.jit_thrown_to_sentinel(t),
                };
            }
            // A body whose entry needs a frame (B272: a `try`, a `for...of`, a
            // destructuring's close) takes the cross call's frame-backed
            // entry: its own frame pushed and the body entered natively,
            // without `setup_call` and the interpreter's prologue. `this` is
            // already bound (above), which the cross call keeps as it is; a
            // pure decline falls through.
            if self.jit.cross_needs_frame(fid) || self.jit.cross_lazy_ff(fid) {
                let caller_regs = self.func(func_id as usize).reg_count.max(1);
                let packed = argc as u64 | (u64::from(caller_regs) << 16);
                // SAFETY: the argument registers lie in the caller's window.
                let args = unsafe { caller_base_ptr.add(arg_base as usize) };
                let r = self.jit_cross_call_impl::<false>(
                    caller_base_ptr,
                    args,
                    packed,
                    callee_v.bits(),
                    Some(this),
                );
                if r != SELF_CALL_DEOPT {
                    return r;
                }
            }
        }
        // Push the callee frame exactly like the interpreter's Call/CallMethod
        // IC-hit path, and run it to completion.
        self.jit_frame_call(fid, closure, this_v, base, arg_base, argc, ip, callee_v)
    }

    /// The intrinsic `next(sent)` of generator `idx`, for compiled code.
    #[cfg(jit_native)]
    pub(crate) fn jit_gen_next(&mut self, idx: u32, sent: Value) -> u64 {
        crate::vm::builtins::builtin_stats_count(self, Value::heap(idx), "next");
        let called = match self.gen_native_step_done(idx, sent) {
            Some(step) => step.map(|step| self.gen_step_object(step)),
            None => self.generator_method(idx, "next", &[sent]).map(|v| v.unwrap_or(Value::UNDEFINED)),
        };
        match called {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The interpreter's post-IC `CallMethod` fallbacks, run from a region call
    /// helper TO COMPLETION (a path that has side effects must never deopt
    /// afterwards): `try_builtin_method` (array/string/… builtins, exactly the
    /// interpreter's next step), then a ctor-object data prop holding a NATIVE
    /// (`Math.floor`, `JSON.parse`, … — a side-effect-free resolution) invoked
    /// via `call_value`. Anything else deopts BEFORE doing anything.
    #[cfg(jit_native)]
    pub(crate) fn jit_method_builtin_fallback(
        &mut self,
        func_id: u32,
        recv: Value,
        key: &str,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> u64 {
        // `it.next()` on a generator or a built-in iterator whose `next` is
        // the intrinsic: the step itself, ahead of `try_builtin_method`'s
        // cascade of receiver kinds (the same calls it ends in).
        if argc == 0 && key == "next" && recv.is_heap() {
            let idx = recv.heap_index();
            let iter_proto = match self.heap.get(idx) {
                HeapObj::Generator(_) => None,
                HeapObj::Iterator { proto, .. } => Some(*proto),
                _ => Some(0),
            };
            let step = match iter_proto {
                None if self.gen_method_pristine(idx, "next") => {
                    Some(self.generator_method(idx, "next", &[]).map(|v| v.unwrap_or(Value::UNDEFINED)))
                }
                Some(p)
                    if p != 0
                        && !self.proto_of.has(idx)
                        && !self.arr_props.get(&idx).is_some_and(|m| m.pos("next").is_some())
                        && self.builtin_iter_next_pristine(p) =>
                {
                    Some(self.call_native(crate::vm::native::ITER_NEXT, recv, &[]))
                }
                _ => None,
            };
            if let Some(r) = step {
                return match r {
                    Ok(v) => v.bits(),
                    Err(t) => self.jit_thrown_to_sentinel(t),
                };
            }
        }
        // A pristine DataView accessor, as the interpreter's arm serves it.
        match self.dataview_call_lanes(recv, key, base, arg_base, argc) {
            Ok(Some(v)) => return v.bits(),
            Ok(None) => {}
            Err(t) => return self.jit_thrown_to_sentinel(t),
        }
        match self.try_builtin_method(recv, key, base, arg_base, argc) {
            Ok(Some(v)) => return v.bits(),
            Ok(None) => {}
            Err(t) => return self.jit_thrown_to_sentinel(t),
        }
        if recv.is_heap() {
            if let HeapObj::Object(m) = self.heap.get(recv.heap_index()) {
                if m.is_ctor {
                    if let Some(i) = m.pos(key) {
                        if !m.attr_at(i).accessor {
                            let f = m.val_at(i);
                            if f.is_heap()
                                && matches!(self.heap.get(f.heap_index()), HeapObj::Native(_))
                            {
                                let called = self.with_argv(base, arg_base, argc, |vm, argv| {
                                    vm.call_value(f, recv, argv)
                                });
                                return match called {
                                    Ok(v) => v.bits(),
                                    Err(t) => self.jit_thrown_to_sentinel(t),
                                };
                            }
                        }
                    }
                }
            }
        }
        // ── B184: COMPLETE the general miss — never deopt past this point ──
        // A cross-called body has no frame to resume mid-function, so a
        // SELF_CALL_DEOPT here forces the caller to replay the WHOLE call and
        // double-apply every effect that already ran (B181's forEach callback
        // running twice). This tail mirrors the interpreter's CallMethod slow
        // arm observably: the ordinary property Get (getters run, exactly as
        // they would interpreted, with the same `(in <fn>)` message wrap), the
        // ctor-object route (`this = undefined`), then `call_value` with
        // `this = recv` — which handles natives, bound functions, proxies,
        // generators and plain user functions uniformly, and throws the
        // interpreter's TypeError for a non-callable.
        let prop = match self.get_prop(recv, key) {
            Ok(v) => v,
            Err(Thrown(msg)) => {
                let f = self.func(func_id as usize);
                let name: &str = if f.name.is_empty() {
                    "<anonymous>"
                } else {
                    &f.name
                };
                return self.jit_thrown_to_sentinel(Thrown(format!("{msg} (in {name})")));
            }
        };
        self.jit_call_method_value(recv, key, prop, base, arg_base, argc)
    }

    /// The last step of the interpreter's `CallMethod` slow arm for an already
    /// resolved method VALUE `prop`: the ctor-object route (`this = undefined`),
    /// the interpreter's TypeError for a non-callable, then `call_value` with
    /// `this = recv`. Runs to completion (the B184 contract above).
    #[cfg(jit_native)]
    fn jit_call_method_value(
        &mut self,
        recv: Value,
        key: &str,
        prop: Value,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> u64 {
        let this_v = if prop.is_heap()
            && matches!(self.heap.get(prop.heap_index()), HeapObj::Object(m) if m.is_ctor)
        {
            Value::UNDEFINED
        } else {
            recv
        };
        if !self.is_callable(prop) {
            return self.jit_thrown_to_sentinel(match self.resolve_callable_named(prop, key) {
                Err(t) => t,
                Ok(_) => Thrown::join3("TypeError: ", crate::vm::helpers_numeric::guest_key_text(key), " is not a function"),
            });
        }
        let called = self.with_argv(base, arg_base, argc, |vm, argv| {
            vm.call_value(prop, this_v, argv)
        });
        match called {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// Whether `fid` is a generator, async function or async generator.
    #[cfg(jit_native)]
    #[inline]
    fn is_suspending_fid(&self, fid: u32) -> bool {
        let p = self.func(fid as usize);
        p.is_async || p.is_generator
    }

    /// The async or generator method the `CallMethod` at `packed_fip` calls on
    /// `recv`, from the site's entry (`jit_suspending_memo`) under the method
    /// cache's own guards; that cache holds only what a frame can call.
    #[cfg(jit_native)]
    #[inline]
    fn jit_suspending_method(&self, packed_fip: u64, recv: Value) -> Option<Value> {
        let m = self.jit_suspending_memo.get(crate::vm::method_memo_way(packed_fip))?;
        if m.packed_fip != packed_fip {
            return None;
        }
        if m.class != u32::MAX {
            return self
                .ic_class_method_guards_hold(recv, m.recv_shape, m.class, m.ver, m.epoch)
                .then(|| Value::from_bits(m.callee));
        }
        // An own data property: the shape says that slot `ver` holds it.
        let (_, map) = self.ic_recv_map(recv)?;
        if map.shape() != m.recv_shape {
            return None;
        }
        let v = map.val_at(m.ver as usize);
        self.is_suspending_fn(v).then_some(v)
    }

    /// Remember for `jit_suspending_method` that `recv.key` is `callee`, an
    /// async or generator method, when it is an own data property or a method
    /// of the receiver's class.
    #[cfg(jit_native)]
    #[inline(never)]
    fn jit_note_suspending_method(&mut self, packed_fip: u64, recv: Value, key: &str, callee: Value) {
        let Some((_, map)) = self.ic_recv_map(recv) else {
            return;
        };
        let recv_shape = map.shape();
        if recv_shape == crate::shape::DICT || !crate::vm::method_memo_enabled() {
            return;
        }
        let (class, ver, epoch) = match self.ic_walk(recv, key) {
            crate::vm::ic::Walked::OwnData { slot } => (u32::MAX, slot as u32, 0),
            crate::vm::ic::Walked::ClassMethod { class, callee: c } if c.bits() == callee.bits() => {
                (class, self.heap.version_of(class), self.class_proto_epoch)
            }
            _ => return,
        };
        if self.jit_suspending_memo.is_empty() {
            self.jit_suspending_memo =
                vec![crate::vm::MethodMemo::default(); crate::vm::METHOD_MEMO_WAYS].into_boxed_slice();
        }
        self.jit_suspending_memo[crate::vm::method_memo_way(packed_fip)] =
            crate::vm::MethodMemo { packed_fip, recv_shape, class, ver, epoch, callee: callee.bits() };
    }

    /// A plain compiled call of `cv` when it is an async function, a generator
    /// or a promise's resolve function, before the site's cache is asked.
    /// `None`: it is none of them.
    #[cfg(jit_native)]
    #[inline]
    fn jit_plain_suspending_call(&mut self, cv: Value, caller_base_ptr: *const u64, arg_base: u16, argc: u16) -> Option<u64> {
        if !cv.is_heap() || argc > 8 {
            return None;
        }
        // SAFETY: the arguments are in the caller's window.
        let args = unsafe { caller_base_ptr.add(arg_base as usize) };
        let (fid, closure) = match self.heap.get(cv.heap_index()) {
            HeapObj::Func(fid) => (*fid, NO_CLOSURE),
            HeapObj::Closure { func, .. } => (*func, cv.heap_index()),
            HeapObj::BoundResolver { .. } => return self.jit_resolver_call(cv, args, argc),
            _ => return None,
        };
        if !self.is_suspending_fid(fid) {
            return None;
        }
        Some(self.jit_start_suspending_args(fid, closure, cv, Value::UNDEFINED, args, argc as usize))
    }

    /// A compiled call of `fid` (`callee`), an async function or a generator,
    /// with the `argc` values, at most eight, at `args` in the caller's
    /// window: as `jit_start_suspending`, before the call site's cache is
    /// asked, which never holds one.
    #[cfg(jit_native)]
    #[inline(never)]
    fn jit_start_suspending_args(&mut self, fid: u32, closure: u32, callee: Value, this: Value, args: *const u64, argc: usize) -> u64 {
        // A safe point, as in `jit_cross_call_impl`.
        self.maybe_gc();
        let mut argv = [Value::UNDEFINED; 8];
        for (i, slot) in argv.iter_mut().enumerate().take(argc) {
            // SAFETY: the caller's window holds `argc` arguments at `args`.
            // One word at a time, as `get_arg` reads them.
            *slot = Value::from_bits(unsafe { std::ptr::read_volatile(args.add(i)) });
        }
        self.pending_gen_callee = callee;
        match self.alloc_suspending(fid, closure, this, &argv[..argc]) {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// A compiled call of a generator, async function or async generator
    /// (`callee`), as the interpreter makes it (`start_suspending_call`).
    #[cfg(jit_native)]
    #[inline(never)]
    fn jit_start_suspending(&mut self, callee: Value, this: Value, base: usize, arg_base: u16, argc: u16) -> u64 {
        let (fid, closure) = match self.heap.get(callee.heap_index()) {
            HeapObj::Func(fid) => (*fid, NO_CLOSURE),
            HeapObj::Closure { func, .. } => (*func, callee.heap_index()),
            _ => return crate::codegen::SELF_CALL_DEOPT,
        };
        match self.start_suspending_call(fid, closure, callee, this, base, arg_base, argc) {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The function VALUE whose compiled code owns the register window at
    /// `base` while it runs `func_id` — what the interpreter reads from the
    /// running frame (`Frame::callee`) for lexical lookups such as private
    /// brands. An OSR region and a frame-backed Tier-C body run ON the top frame;
    /// a frame-free Tier-C body carves its window above it and is named by the
    /// active Tier-C activation instead (the same identification the frame-free
    /// closure lane uses). `None` when neither provably matches.
    #[cfg(jit_native)]
    fn jit_running_callee(&self, func_id: u32, base: usize) -> Option<Value> {
        if let Some(frame) = self.frames.last() {
            if frame.func == func_id && frame.base == base {
                return Some(frame.callee);
            }
        }
        let act = self.jit_tierc_activation;
        if !act.active
            || act.callee == crate::vm::NO_CLOSURE
            || act.callee as usize >= self.heap.len()
        {
            return None;
        }
        let fid = match self.heap.get(act.callee) {
            HeapObj::Func(fid) => *fid,
            HeapObj::Closure { func, .. } => *func,
            _ => return None,
        };
        (fid == func_id).then(|| Value::heap(act.callee))
    }

    /// B82: inline the TARGET of `f.call(…)` / `f.apply(…)` at a region
    /// `CallMethod` site. `recv` is the `f` — the method RECEIVER, which is the
    /// underlying callable. Returns the result bits (or `CALL_THREW`) when the
    /// splice served the call, `None` to fall through to the unchanged generic
    /// fallback (`try_builtin_method` → the `call`/`apply` arm → `call_value`).
    ///
    /// GUARD SET (all re-checked per call — nothing is baked into machine code,
    /// so no invalidation protocol is needed):
    /// * `f` is a plain user function (`ic_plain_fn`: Func/Closure, not
    ///   generator/async — a Bound / native / class receiver declines) and not
    ///   an arrow (`lexical_this` — its captured `this` needs `setup_call`'s
    ///   rebinding).
    /// * No own `f.call`/`f.apply` shadow (`fn_props`), `f`'s [[Prototype]] is
    ///   the main `%Function.prototype%` (`proto_of` override declines), and
    ///   that prototype's own `call`/`apply` slot is still the pristine
    ///   `FN_CALL`/`FN_APPLY` native data property — the same three-step proof
    ///   `jit_has_own_call` uses. A monkey-patched `.call` therefore falls back
    ///   mid-loop with no compiled-code invalidation.
    /// * Realm gate mirroring `dispatch_builtin_method_inner`'s call/apply arm:
    ///   a createRealm-child function resolves these through its OWN realm's
    ///   prototype copies — decline.
    /// * OrdinaryCallBindThis is applied UP FRONT: a SLOPPY target with a
    ///   nullish or primitive `thisArg` needs the global substitution / boxing
    ///   — decline to the frame call rather than replicate it (a strict target
    ///   receives `thisArg` exactly as passed, so `return this` off-frame is
    ///   byte-identical).
    /// * `.apply`'s argArray must be nullish or a PLAIN dense Array (no
    ///   `arr_props` overlay, no virtual `array_js_len` length, no
    ///   `Array.prototype` index pollution, no holes, ≤ 32 elements) — anything
    ///   where CreateListFromArrayLike could observe a getter/trap/coercion
    ///   declines BEFORE any effect.
    /// * The target body itself is admitted by the SAME pass-1 whitelist the
    ///   method inliner uses (`method_body_inlinable`), and pass 2 declines on
    ///   any per-execution surprise before any side effect — so the fallback
    ///   frame call never double-runs anything.
    #[cfg(jit_native)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_fn_call_apply_inline(
        &mut self,
        caller_base_ptr: *const u64,
        func_id: u32,
        ip: usize,
        recv: Value,
        is_apply: bool,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> Option<u64> {
        if !crate::codegen::call_inline_enabled() {
            return None;
        }
        // `.apply(this[, arr])` takes at most 2 arguments.
        if is_apply && argc > 2 {
            return None;
        }
        let (fid, closure) = self.ic_plain_fn(recv)?;
        let (is_arrow, is_strict) = {
            let f = self.func(fid as usize);
            (f.lexical_this, f.is_strict)
        };
        if !self.realm_global_objs.is_empty() && self.get_function_realm(recv) != 0 {
            return None;
        }
        let idx = recv.heap_index();
        let name = if is_apply { "apply" } else { "call" };
        let skip_fn_props = if is_apply {
            self.fn_props_has_apply == 0
        } else {
            self.fn_props_has_call == 0
        };
        if !skip_fn_props
            && !self.fn_props.is_empty()
            && self
                .fn_props
                .get(&idx)
                .is_some_and(|m| m.pos(name).is_some())
        {
            return None;
        }
        let raw_proto = self.proto_of.raw_bits(idx);
        if raw_proto != 0 && raw_proto != Value::heap(self.fn_proto).bits() {
            return None;
        }
        // Pristine `%Function.prototype%.call`/`.apply`: the own SLOT index and
        // expected native bits are memoized behind `version_of(fn_proto)`; the
        // slot VALUE is still re-read every call so an in-place overwrite
        // (`Function.prototype.call = g`) falls back immediately.
        self.refresh_ci_pristine();
        let (slot, want_bits) = if is_apply {
            (self.ci_pristine.apply_slot, self.ci_pristine.apply_bits)
        } else {
            (self.ci_pristine.call_slot, self.ci_pristine.call_bits)
        };
        if slot == u32::MAX || want_bits == 0 {
            return None;
        }
        let pristine = match self.heap.get(self.fn_proto) {
            HeapObj::Object(m) => m.val_at(slot as usize).bits() == want_bits,
            _ => false,
        };
        if !pristine {
            return None;
        }
        // OrdinaryCallBindThis, applied before the body runs: arrow targets use
        // their lexical `this_val`, strict targets take `thisArg` raw, and
        // sloppy targets substitute `globalThis` for nullish `thisArg` while
        // declining non-nullish primitives (boxing stays on the frame call).
        let raw_this = if argc >= 1 {
            self.get(base, arg_base)
        } else {
            Value::UNDEFINED
        };
        let this_v = if is_arrow {
            match self.heap.get(idx) {
                HeapObj::Closure { this_val, .. } => *this_val,
                _ => Value::UNDEFINED,
            }
        } else if is_strict {
            raw_this
        } else if raw_this.is_nullish() {
            if self.global_this == 0 {
                Value::UNDEFINED
            } else {
                Value::heap(self.global_this)
            }
        } else if self.is_object_value(raw_this) {
            raw_this
        } else {
            return None;
        };
        if !is_apply {
            let args_at = if argc == 0 { arg_base } else { arg_base + 1 };
            let nargs = argc.saturating_sub(1);
            // Forwarded args are contiguous at `args_at` — the method
            // inliner's caller-window entry reads them in place.
            if nargs <= 3 {
                if let Some(bits) = self.try_method_inline(fid, this_v, base, args_at, nargs) {
                    crate::vm::helpers_misc::callstats::inline_hit(false);
                    return Some(bits);
                }
            }
            // Compiled target: dispatch straight into its windowed native entry,
            // skipping `jit_method_builtin_fallback`, `fn_call_apply_pristine`,
            // `call_native`, Vec arg allocation, and `call_value_plain`.
            if self.jit.fn_state(fid) == crate::codegen::FN_COMPILED {
                let at = base + args_at as usize;
                self.jit.hot.call_depth += 1;
                let res = self.call_compiled_windowed(
                    recv,
                    this_v,
                    WinArgs::Regs { at, argc: nargs },
                    fid,
                    closure,
                );
                self.jit.hot.call_depth -= 1;
                if let Some(res) = res {
                    return Some(match res {
                        Ok(v) => v.bits(),
                        Err(t) => self.jit_thrown_to_sentinel(t),
                    });
                }
                if self.jit.cross_needs_frame(fid) || self.jit.cross_lazy_ff(fid) {
                    let caller_regs = self.func(func_id as usize).reg_count.max(1);
                    let packed = nargs as u64 | (u64::from(caller_regs) << 16);
                    // SAFETY: the forwarded argument window lies in the caller's window.
                    let args = unsafe { caller_base_ptr.add(args_at as usize) };
                    let r = self.jit_cross_call_impl::<false>(
                        caller_base_ptr,
                        args,
                        packed,
                        recv.bits(),
                        Some(this_v),
                    );
                    if r != crate::codegen::SELF_CALL_DEOPT {
                        return Some(r);
                    }
                }
            }
            // Warm non-compiled or frame-backed plain JS function: push its
            // frame directly, skipping `try_builtin_method` + `FN_CALL` + `Vec`.
            return Some(self.jit_frame_call(fid, closure, this_v, base, args_at, nargs, ip, recv));
        }
        // `.apply`: materialize the forwarded args from the argArray.
        let arr = if argc >= 2 {
            self.get(base, arg_base + 1)
        } else {
            Value::UNDEFINED
        };
        let mut buf = [Value::UNDEFINED; Self::MI_MAX_REGS];
        let (nargs, truncated) = if arr.is_nullish() {
            (0, false)
        } else {
            if !arr.is_heap() || self.array_proto_has_index {
                return None;
            }
            let aidx = arr.heap_index();
            if !self.arr_props.is_empty() && self.arr_props.get(&aidx).is_some() {
                // An `arguments` object keeps its `length` there.
                return self.jit_apply_staged(recv, raw_this, arr, base, ip);
            }
            if !self.array_js_len.is_empty() && self.array_js_len.get(&aidx).is_some() {
                return None;
            }
            match self.heap.get(aidx) {
                HeapObj::Array(items) => {
                    // A HOLE element would take CreateListFromArrayLike through
                    // a proto-chain Get; ≤ 32 keeps the per-call scan bounded.
                    if items.len() > 32 || Value::any_hole(&items) {
                        return self.jit_apply_staged(recv, raw_this, arr, base, ip);
                    }
                    let n = items.len().min(Self::MI_MAX_REGS);
                    buf[..n].copy_from_slice(&items[..n]);
                    (n, items.len() > Self::MI_MAX_REGS)
                }
                _ => return None,
            }
        };
        if let Some(bits) = self.try_call_inline_argv(fid, this_v, &buf[..nargs]) {
            crate::vm::helpers_misc::callstats::inline_hit(true);
            return Some(bits);
        }
        if !truncated && self.jit.fn_state(fid) == crate::codegen::FN_COMPILED {
            self.jit.hot.call_depth += 1;
            let res = self.call_compiled_windowed(
                recv,
                this_v,
                WinArgs::Slice(&buf[..nargs]),
                fid,
                closure,
            );
            self.jit.hot.call_depth -= 1;
            if let Some(res) = res {
                return Some(match res {
                    Ok(v) => v.bits(),
                    Err(t) => self.jit_thrown_to_sentinel(t),
                });
            }
        }
        self.jit_apply_staged(recv, raw_this, arr, base, ip)
    }

    /// Materialize a `Thrown` from a region-helper-run operation exactly like
    /// `run_loop`'s Err path does (synthesize the Error object if no JS value
    /// is pending), then signal `CALL_THREW` so the region exits and the
    /// interpreter unwinds. Exempt from deopt accounting (a throw is not a
    /// region-quality signal).
    #[cfg(jit_native)]
    pub(crate) fn jit_thrown_to_sentinel(&mut self, t: Thrown) -> u64 {
        if self.pending_throw.is_none() {
            let v = self.alloc_error_from_message(&t.0);
            self.realm_adopt_error(v);
            self.pending_throw = Some(v);
        }
        self.osr_deopt_exempt = true;
        crate::codegen::CALL_THREW
    }

    /// Q7 S-ACC: if the getter `fid` is the trivial shape `return this.<field>`
    /// AND `<field>` is a plain own writable/non-accessor DATA slot of `recv`,
    /// serve the read DIRECTLY (no frame push, no `setup_call`, no `run_loop`) —
    /// returning the slot's Value bits. Returns `None` to fall back to the full
    /// frame call (any other body shape, a non-instance receiver, a missing /
    /// accessor / inherited field).
    ///
    /// SOUNDNESS: the trivial body `[GetProp{obj:0, name:N}, Return{src}]` reads
    /// exactly `this.<field>` with `this == recv`. We only take the fast path
    /// when `recv.<field>` is an OWN DATA slot (so the read is a pure slot load
    /// with no further accessor / proto-chain semantics — byte-identical to what
    /// the frame-called getter would compute). Reg numbers are irrelevant: the
    /// body's single observable effect is the field load it returns. No side
    /// effect, so no deopt/re-execution hazard. The outer own-shadow guard (G3b)
    /// is ALREADY enforced by `ic_get_prop` (the `ClassGetter` validate arm
    /// requires `own.is_none()`), which ran before this — so a same-name instance
    /// own-write correctly never reaches here.
    #[cfg(jit_native)]
    pub(crate) fn accessor_fast_get(&self, fid: u32, recv: Value) -> Option<u64> {
        // This helper executes the getter's bytecode semantics without entering
        // `run_loop`. Its callers do not own an exact nested-body charge, so a
        // metered VM must fall through to method-inline/frame execution, both of
        // which account for the getter body explicitly.
        #[cfg(feature = "instrument")]
        if self.jit.metered() {
            return None;
        }
        let field = self.simple_getter_field(fid)?;
        if !recv.is_heap() {
            return None;
        }
        let idx = recv.heap_index();
        if !self.ic_obj_ok(idx) {
            return None;
        }
        let m = match self.heap.get(idx) {
            HeapObj::Object(m) if !m.is_ctor => m,
            _ => return None,
        };
        let s = self.own_pos(m, field)?;
        // OWN, DATA (non-accessor) slot only — a nested accessor / inherited
        // field would need real semantics; defer those to the frame call.
        if m.attr_at(s).accessor {
            return None;
        }
        Some(m.val_at(s).bits())
    }

    /// Q7 S-ACC: if the setter `fid` is the trivial shape `this.<field> = arg`
    /// or `this.<field> = (arg | 0)` AND `<field>` is a plain own writable
    /// non-accessor DATA slot of `recv`, perform the write DIRECTLY (no frame).
    /// Returns `Some(0)` on a served write, or `None` to fall back to the frame
    /// call (any other shape, or a field that is missing / an accessor / non-
    /// writable / inherited — those need full `set_prop` semantics).
    ///
    /// SOUNDNESS: the body writes `this.<field>` with `this == recv`, optionally
    /// applying `ToInt32` (`x | 0`) to the value first. We serve it ONLY when the
    /// field is already an OWN WRITABLE DATA slot of `recv`, so the write is a
    /// pure in-place slot store — byte-identical to the frame-called setter. The
    /// slot value changes but the OBJECT SHAPE does not (no add/delete/redefine),
    /// so NO version bump is needed (mirrors the JIT SetProp IC fast write, which
    /// also stores in place without a bump). The outer own-shadow guard (G3b) is
    /// already enforced by `ic_set_prop`'s `ClassSetter` validate arm
    /// (`own.is_none()`), which ran before this.
    #[cfg(jit_native)]
    pub(crate) fn accessor_fast_set(&mut self, fid: u32, recv: Value, val: Value) -> Option<u64> {
        // As for the getter fast path, bypassing the setter frame would omit its
        // body from the instruction budget. Decline before the write so the
        // ordinary frame path performs and meters it exactly.
        #[cfg(feature = "instrument")]
        if self.jit.metered() {
            return None;
        }
        let (field, to_int32) = self.simple_setter_field(fid)?;
        if !recv.is_heap() {
            return None;
        }
        let idx = recv.heap_index();
        if !self.ic_obj_ok(idx) {
            return None;
        }
        // The stored value: optionally ToInt32 (`x | 0`). ToInt32 of a plain
        // number is unobservable (no user code), so it is safe off-frame; a
        // non-number value would need ToNumber (potentially observable
        // valueOf) — defer that to the frame call.
        let stored = if to_int32 {
            if !val.is_number() {
                return None;
            }
            let f = if val.is_int() {
                val.as_int() as f64
            } else {
                val.as_f64()
            };
            Value::int(crate::vm::helpers_num2::to_int32(f))
        } else {
            val
        };
        // Verify the field is an own writable data slot via the cached own_pos
        // lookup before taking the mutable borrow for the in-place write.
        let slot = match self.heap.get(idx) {
            HeapObj::Object(m) if !m.is_ctor && !m.class_proto => {
                let s = self.own_pos(m, field)?;
                if m.attr_at(s).accessor || !m.attr_at(s).writable {
                    return None;
                }
                s
            }
            _ => return None,
        };
        // Nursery barrier: the off-frame trivial-setter store bypasses every
        // barriered helper (this is the single Rust chokepoint for it — the
        // method-inline evaluator's `mi_super_set` commits through here too).
        self.heap.write_barrier_val(idx, stored);
        if let HeapObj::Object(m) = self.heap.get_mut(idx) {
            m.set_val_at(slot, stored); // in-place data store — shape unchanged
            Some(0)
        } else {
            None
        }
    }

    /// Maximum nested `super.m()` hops the off-frame method evaluator follows
    /// before deopting to the full frame call. Class hierarchies deeper than
    /// this are rare; the bound keeps the recursion (a plain Rust call per hop)
    /// trivially safe and bounds the validation cost.
    #[cfg(jit_native)]
    pub(crate) const METHOD_INLINE_MAX_SUPER: u32 = 6;

    /// Capacity of the off-frame method evaluator's STACK register window. A body
    /// with `reg_count` above this declines to the frame call. Trivial method
    /// bodies are tiny; the cap keeps the per-call stack array small and avoids
    /// any heap allocation on the hot path.
    #[cfg(jit_native)]
    pub(crate) const MI_MAX_REGS: usize = 24;
}

#[cfg(all(test, jit_native))]
mod own_method_preflight_tests {
    use super::*;

    fn install_legacy_call_method(program: &mut crate::bytecode::Program) -> (u32, usize, usize) {
        // The compiler fuses `o.random()` to `CallMethod` when every argument is
        // order-transparent (a zero-argument call trivially is), and otherwise
        // captures the property read before the arguments as `GetProp +
        // CallWithThis`. Accept the fused site directly; reconstitute it from
        // the captured pair only if the lowering is ever split again, so these
        // malformed-bytecode tests keep exercising the native preflight boundary
        // either way.
        if let Some((fid, ip, arg_base)) =
            program
                .functions
                .iter()
                .enumerate()
                .find_map(|(fid, proto)| {
                    proto
                        .code
                        .iter()
                        .enumerate()
                        .find_map(|(ip, instr)| match instr {
                            Instr::CallMethod { arg_base, .. } => {
                                Some((fid, ip, *arg_base as usize))
                            }
                            _ => None,
                        })
                })
        {
            return (fid as u32, ip, arg_base);
        }
        let (fid, ip, dst, obj, name, arg_base, argc) = program
            .functions
            .iter()
            .enumerate()
            .find_map(|(fid, proto)| {
                proto.code.windows(2).enumerate().find_map(|(ip, pair)| {
                    match (&pair[0], &pair[1]) {
                        (
                            Instr::GetProp {
                                dst: callee,
                                obj,
                                name,
                            },
                            Instr::CallWithThis {
                                dst,
                                callee: call_callee,
                                this_v,
                                arg_base,
                                argc,
                                ..
                            },
                        ) if callee == call_callee && obj == this_v => {
                            Some((fid, ip + 1, *dst, *obj, *name, *arg_base, *argc))
                        }
                        _ => None,
                    }
                })
            })
            .expect("captured method-call site");
        program.functions[fid].code[ip] = Instr::CallMethod {
            dst,
            obj,
            name,
            arg_base,
            argc,
        };
        (fid as u32, ip, arg_base as usize)
    }

    fn fixture() -> (Vm<'static>, u32, usize, usize) {
        let source = r#"
            function random() { return 1; }
            function call(o) { return o.random(); }
            var result = call({ random: random });
        "#;
        let ast = crate::front::parse_script(source).expect("source parses");
        let mut program = crate::compile::compile_program(&ast, source).expect("source compiles");
        let (fid, ip, arg_base) = install_legacy_call_method(&mut program);
        let program = Box::leak(Box::new(program));
        let reg_count = program.functions[fid as usize].reg_count.max(1) as usize;
        let mut vm = Vm::new(program);
        vm.regs = vec![Value::UNDEFINED; reg_count].into();
        (vm, fid, ip, arg_base)
    }

    #[test]
    fn malformed_helper_windows_and_sites_decline_without_dereference() {
        let (vm, fid, ip, arg_base) = fixture();
        let caller = vm.regs.as_ptr() as *const u64;
        let args = caller.wrapping_add(arg_base);
        let packed = ((fid as u64) << 32) | ip as u64;

        assert_eq!(
            vm.jit_cross_own_method_preflight(core::ptr::null(), args, packed),
            None
        );
        assert_eq!(
            vm.jit_cross_own_method_preflight(
                caller,
                (args as usize).wrapping_add(8) as *const u64,
                packed,
            ),
            None
        );
        assert_eq!(
            vm.jit_cross_own_method_preflight(caller, args, u64::MAX),
            None
        );
        assert_eq!(
            vm.jit_cross_own_method_preflight(
                caller,
                args,
                ((fid as u64) << 32) | u32::MAX as u64,
            ),
            None
        );
    }

    #[test]
    fn malformed_callmethod_registers_decline_before_reading_them() {
        let source = "function call(o) { return o.random(); }";
        let ast = crate::front::parse_script(source).expect("source parses");
        let mut program = crate::compile::compile_program(&ast, source).expect("source compiles");
        let (fid, ip, _) = install_legacy_call_method(&mut program);
        let fid = fid as usize;
        let Instr::CallMethod { obj, .. } = &mut program.functions[fid].code[ip] else {
            unreachable!()
        };
        *obj = u16::MAX;

        let program = Box::leak(Box::new(program));
        let reg_count = program.functions[fid].reg_count.max(1) as usize;
        let mut vm = Vm::new(program);
        vm.regs = vec![Value::UNDEFINED; reg_count].into();
        let caller = vm.regs.as_ptr() as *const u64;
        let packed = ((fid as u64) << 32) | ip as u64;
        assert_eq!(
            vm.jit_cross_own_method_preflight(caller, caller, packed),
            None
        );
    }
}
