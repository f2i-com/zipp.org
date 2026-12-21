// Split out of the former monolithic parent file by tools/split_rs.py.
// Pure code move: `use super::*` keeps the parent module's imports in
// scope, and items are widened to pub(crate) so the pieces still see
// each other. No logic changed.
#![allow(unused_imports)]
use super::*;

impl<'p> Vm<'p> {
    /// Dispatch a resolved plain getter/setter from compiled code: when the
    /// accessor already has a compiled Tier-C/int body and requires no lexical
    /// or primitive-boxing `this` adjustment, execute it frame-free via
    /// `call_compiled_windowed` (avoiding `setup_call` + `Frame` push/pop);
    /// otherwise fall back to `jit_frame_call`.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn jit_accessor_call(
        &mut self,
        fid: u32,
        closure: u32,
        recv: Value,
        caller_base: usize,
        arg_base: u16,
        argc: u16,
        ip: usize,
        callee_v: Value,
    ) -> u64 {
        if self.jit.fn_state(fid) == crate::codegen::FN_COMPILED {
            let proto = self.func(fid as usize);
            if !proto.lexical_this
                && !proto.is_async
                && !proto.is_generator
                && (self.is_object_value(recv) || proto.is_strict)
            {
                self.jit.hot.call_depth += 1;
                let res = self.call_compiled_windowed(
                    callee_v,
                    recv,
                    WinArgs::Regs {
                        at: caller_base + arg_base as usize,
                        argc,
                    },
                    fid,
                    closure,
                );
                self.jit.hot.call_depth -= 1;
                if let Some(res) = res {
                    return match res {
                        Ok(v) => v.bits(),
                        Err(t) => self.jit_thrown_to_sentinel(t),
                    };
                }
            }
        }
        self.jit_frame_call(fid, closure, recv, caller_base, arg_base, argc, ip, callee_v)
    }

    /// Frame-call a resolved plain user function FROM NATIVE REGION CODE and
    /// run it to completion: the shared tail of the region call helpers and the
    /// property-slow helpers (getters/setters). Returns the result bits,
    /// `SELF_CALL_DEOPT` (setup failed without materializing a JS error — the
    /// interpreter re-executes the op), or `CALL_THREW` (`pending_throw` set;
    /// the region exits and the interpreter unwinds). `dst` = 0 is never
    /// written: `run_loop` returns the stop frame's value BEFORE delivering to
    /// `ret_dst`; the native caller stores/discards it itself.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn jit_frame_call(
        &mut self,
        fid: u32,
        closure: u32,
        this_v: Value,
        caller_base: usize,
        arg_base: u16,
        argc: u16,
        ip: usize,
        callee_v: Value,
    ) -> u64 {
        use crate::codegen::{CALL_THREW, SELF_CALL_DEOPT};
        if self
            .setup_call(
                fid,
                closure,
                this_v,
                caller_base,
                arg_base,
                argc,
                0,
                ip + 1,
                callee_v,
            )
            .is_err()
        {
            // MAX_FRAMES / regs overflow / this-boxing error. If a JS error
            // value was already materialized, unwind (never re-execute);
            // otherwise let the interpreter re-execute the op and surface the
            // identical error itself.
            return if self.pending_throw.is_some() {
                self.osr_deopt_exempt = true;
                CALL_THREW
            } else {
                SELF_CALL_DEOPT
            };
        }
        let stop = self.frames.len() - 1;
        self.jit.hot.call_depth += 1;
        let native = self.jit_frame_run_native(fid, stop);
        let r = match native {
            Some(r) => r,
            None => self.run_loop(stop),
        };
        self.jit.hot.call_depth -= 1;
        match r {
            Ok(v) => v.bits(),
            Err(_) => {
                // The callee threw and nothing below `stop` handled it:
                // `pending_throw` is set, the callee frames are unwound, and the
                // region must EXIT so the interpreter unwinds the region's own
                // frame (its try handlers were pushed before the loop). A throw
                // is not a region-quality signal — exempt the deopt counter.
                self.osr_deopt_exempt = true;
                CALL_THREW
            }
        }
    }

    /// Run the frame `jit_frame_call` just pushed for `fid` (at `stop`) on its
    /// compiled whole-function body directly, as `run_loop` would at the
    /// frame's first instruction but without entering the interpreter loop:
    /// a return pops the frame exactly as the interpreter's `Return` does; a
    /// bail resumes the interpreter at the bail instruction in that frame; a
    /// throw unwinds from it as `run_loop` does. `None` when the body cannot
    /// be entered here (not compiled, not eligible, a nested native
    /// recursion, or a declined entry), so the caller runs `run_loop`.
    ///
    /// Python programs used it first. A JavaScript frame call (a getter or
    /// setter a compiled loop reads, a region's call to a compiled function)
    /// went through `run_loop` to reach the same native entry, and the
    /// interpreter loop's entry, dispatch and exit were a third of a getter
    /// read's cost. `ZIPP_NO_JS_FRAME_NATIVE=1` restores that path for
    /// JavaScript. Nesting stays bounded by `jit_call_depth`, which
    /// `jit_frame_call` raises around this.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) fn jit_frame_run_native(&mut self, fid: u32, stop: usize) -> Option<Result<Value, Thrown>> {
        if (!self.jit.python_program() && !js_frame_native_enabled())
            || !self.jit_enabled
            || self.jit_recurse_depth != 0
            || !self.jit_func_eligible(fid)
            || self.jit.get(fid).is_none()
            || self.frames.len() != stop + 1
            || self.frames[stop].func != fid
        {
            return None;
        }
        let f = self.func(fid as usize);
        if f.is_generator || f.is_async {
            return None;
        }
        let base = self.frames[stop].base;
        let (v, bail) = self.try_run_jit(fid, base)?;
        if bail == crate::codegen::NO_BAIL {
            // The frame at `stop` is the top one again: this pop reaches it.
            let _ = self.pop_frame_with(v, stop);
            return Some(Ok(v));
        }
        let top = self.frames.len() - 1;
        self.frames[top].ip = bail as usize;
        #[cfg(not(target_arch = "wasm32"))]
        if crate::vm::dispatch::interp_stats::enabled() {
            crate::vm::dispatch::interp_stats::bump_region(fid, u32::MAX, bail);
        }
        if let Some(tv) = self.pending_throw {
            // `run_loop`'s own unwind for a throw out of its frame.
            if self.unwind_to_handler(tv, stop) {
                self.pending_throw = None;
                return Some(self.run_loop(stop));
            }
            return Some(Err(Thrown(String::new())));
        }
        Some(self.run_loop(stop))
    }

    /// The implementation behind `jit_get_prop_slow` / `jit_set_prop_slow`: a
    /// region's prop-miss helper found a resolution only the interpreter's
    /// per-site IC machinery can serve (an accessor needing a frame call, or a
    /// class-instance receiver). Consults `ic_get_prop` / `ic_set_prop` — the
    /// SAME caches the interpreter uses — and frame-calls plain getters and
    /// setters to completion. Returns the value bits (get) or 0 (set),
    /// `SELF_CALL_DEOPT` (no IC resolution — the interpreter re-executes the
    /// op), or `CALL_THREW`. Reentrancy contract: as `jit_region_call_impl`
    /// (the calling region re-derives r13/r14 after this helper).
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) fn jit_prop_slow_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed2: u64,
        is_set: bool,
    ) -> u64 {
        use crate::codegen::{CALL_THREW, SELF_CALL_DEOPT};
        use crate::vm::ic::{GetAct, SetAct};
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        let func_id = (packed_fip >> 32) as u32;
        let ip = (packed_fip as u32) as usize;
        let name = (packed2 >> 32) as u32;
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        let key: &str = &self.func(func_id as usize).string_constants[name as usize];
        if is_set {
            let obj_reg = ((packed2 >> 16) & 0xFFFF) as u16;
            let val_reg = (packed2 & 0xFFFF) as u16;
            let recv = self.get(base, obj_reg);
            let val = self.get(base, val_reg);
            #[cfg(not(feature = "safe-sandbox"))]
            if self.deferred_ns_nonempty == 0 && recv.is_heap() {
                let oi = recv.heap_index();
                if matches!(self.heap.get(oi), HeapObj::Func(_) | HeapObj::Closure { .. }) {
                    if val.is_heap() {
                        self.store_barrier(crate::heap::gcoracle::JIT_SET_PROP, oi, val);
                    }
                    if let Some((vals_ptr, slot, version)) =
                        self.set_fn_prop_plain_fast(oi, key, val)
                    {
                        let key_id = self.prop_key_id(func_id, name);
                        crate::vm::helpers_misc::dict_prop_memo_put(
                            self,
                            oi,
                            key_id,
                            version,
                            vals_ptr,
                            slot,
                            crate::vm::helpers_misc::is_plain_set_key(key)
                                && !crate::vm::fn_prop_affects_instanceof(key),
                        );
                        return 0;
                    }
                }
            }
            match self.ic_set_prop(func_id, ip, recv, key, val) {
                SetAct::Done => 0,
                SetAct::Setter {
                    fid,
                    closure,
                    setter,
                } => {
                    // An ARROW accessor binds `this` LEXICALLY — reg 0 is its
                    // captured `this_val`, not `recv`. Every path below hands it
                    // `recv` (`accessor_fast_set`, `try_method_inline`, and
                    // `jit_frame_call`'s explicit `this`), so
                    // `Object.defineProperty(p, "v", {get: () => this.f})` served
                    // `p.f` instead of the captured `this.f`. Deopt so
                    // `setup_call` rebinds, as the sibling call fast paths do.
                    if self.func(fid as usize).lexical_this {
                        return SELF_CALL_DEOPT;
                    }
                    // Q7 S-ACC: a trivial `this.field = arg|0` setter over an own
                    // writable data slot is served off-frame (no setup_call /
                    // run_loop) — the dominant cost of the rt loop.
                    if let Some(r) = self.accessor_fast_set(fid, recv, val) {
                        return r;
                    }
                    // S2 SUPER-ACC: a trivial setter body whose only effect is a
                    // `super.<name> = …` over an inherited trivial setter (e.g.
                    // `set v(x){ super.v = x }`) runs off-frame via the two-pass
                    // method-inline evaluator (pass 1 validates the WHOLE body before
                    // pass 2 commits the single super-set). `argc = 1`, the value in
                    // `val_reg`. `None` ⇒ a non-trivial body ⇒ frame-call below.
                    match self.try_method_inline(fid, recv, base, val_reg, 1) {
                        Some(CALL_THREW) | Some(SELF_CALL_DEOPT) => {
                            // A nested super target threw / declined mid-flight.
                            // CALL_THREW: a committed throw — propagate (region
                            // exits). SELF_CALL_DEOPT cannot escape try_method_inline
                            // (its arms convert it to None), but propagate defensively.
                            return CALL_THREW;
                        }
                        Some(_) => return 0, // served — the setter's return is discarded
                        None => {}           // not inlinable — fall through to frame call
                    }
                    let r = self.jit_accessor_call(fid, closure, recv, base, val_reg, 1, ip, setter);
                    if r == CALL_THREW || r == SELF_CALL_DEOPT {
                        r
                    } else {
                        0 // the setter's return value is discarded
                    }
                }
                SetAct::None => self.jit_set_prop_complete(func_id, ip, recv, key, val),
            }
        } else {
            let obj_reg = (packed2 & 0xFFFF) as u16;
            let recv = self.get(base, obj_reg);
            // Megamorphic class-getter & function side-table fast paths:
            #[cfg(not(feature = "safe-sandbox"))]
            if self.deferred_ns_nonempty == 0 && recv.is_heap() {
                let oi = recv.heap_index();
                let mir = self.heap.hot_mirror_of(oi);
                if mir.fid < crate::heap::FID_MIRROR_FUNC_MAX {
                    match self.fn_prop_read_or_absent_fast(oi, key) {
                        crate::vm::access::FnPropFastRead::Own {
                            bits,
                            vals_ptr,
                            slot,
                            writable,
                        } => {
                            let key_id = self.prop_key_id(func_id, name);
                            let ver = self.heap.version_of(oi);
                            crate::vm::helpers_misc::dict_prop_memo_put(
                                self,
                                oi,
                                key_id,
                                ver,
                                vals_ptr,
                                slot,
                                writable
                                    && crate::vm::helpers_misc::is_plain_set_key(key)
                                    && !crate::vm::fn_prop_affects_instanceof(key),
                            );
                            return bits;
                        }
                        crate::vm::access::FnPropFastRead::Absent => {
                            return Value::UNDEFINED.bits();
                        }
                        crate::vm::access::FnPropFastRead::Slow => {}
                    }
                } else if mir.shape != crate::shape::DICT
                    && (mir.fid & 0x8000_0000) != 0
                    && mir.fid != crate::heap::FID_MIRROR_NONE
                {
                    let key_id = self.prop_key_id(func_id, name);
                    if crate::vm::helpers_misc::shape_prop_memo_is_class_miss(
                        self, mir.shape, key_id,
                    ) {
                        if let Some(getter_bits) =
                            crate::vm::helpers_misc::class_prop_memo_get_getter(
                                self,
                                mir.fid & 0x7FFF_FFFF,
                                key_id,
                            )
                        {
                            let getter = Value::from_bits(getter_bits);
                            if let Some((fid, closure)) = self.ic_plain_fn(getter) {
                                if self.func(fid as usize).lexical_this {
                                    return SELF_CALL_DEOPT;
                                }
                                self.maybe_refresh_getter_route_epoch(fid);
                                let compile_getter = crate::vm::d3_getter_warm_enabled()
                                    && self.jit.tick_getter_tier_up(fid);
                                if !compile_getter {
                                    if let Some(bits) = self.accessor_fast_get(fid, recv) {
                                        return bits;
                                    }
                                    if let Some(bits) = self.try_method_inline(fid, recv, base, 0, 0) {
                                        return bits;
                                    }
                                    if let Some(v) = self.leaf_getter(fid, closure, recv) {
                                        return v.bits();
                                    }
                                }
                                return self.jit_accessor_call(
                                    fid, closure, recv, base, 0, 0, ip, getter,
                                );
                            }
                        }
                    }
                }
            }
            // An instance of a class that extends a built-in (`tokens.size`,
            // `tokens.value`, `nodes.length` on a subclass's own getter): the
            // chain's remembered answer names the getter, which is called
            // here. The site cache below never holds such a receiver, so the
            // read went on to the member walk: its preamble of receiver
            // kinds, the chain from the top, and a generic call.
            if recv.is_heap() {
                use crate::vm::props::ChainHit;
                match self.subclass_chain_hit(recv.heap_index(), key) {
                    Some(ChainHit::Data(v)) => return v.bits(),
                    Some(ChainHit::Absent) => return Value::UNDEFINED.bits(),
                    Some(ChainHit::Getter(g)) if g == Value::UNDEFINED => {
                        return Value::UNDEFINED.bits();
                    }
                    Some(ChainHit::Getter(g)) => {
                        if let Some((fid, closure)) = self.ic_plain_fn(g) {
                            if !self.func(fid as usize).lexical_this {
                                return self.jit_accessor_call(fid, closure, recv, base, 0, 0, ip, g);
                            }
                        } else if g.is_heap()
                            && matches!(self.heap.get(g.heap_index()), HeapObj::Native(_))
                            && !self.jit_complete_declines()
                        {
                            return match self.call_value(g, recv, &[]) {
                                Ok(v) => v.bits(),
                                Err(Thrown(msg)) => {
                                    let f = self.func(func_id as usize);
                                    let name: &str = if f.name.is_empty() { "<anonymous>" } else { &f.name };
                                    self.jit_thrown_to_sentinel(Thrown(format!("{msg} (in {name})")))
                                }
                            };
                        }
                    }
                    None => {}
                }
            }
            match self.ic_get_prop(func_id, ip, recv, key) {
                GetAct::Value(v) => v.bits(),
                GetAct::Accessor {
                    fid,
                    closure,
                    getter,
                } => {
                    // An ARROW accessor binds `this` LEXICALLY — reg 0 is its
                    // captured `this_val`, not `recv`. Every path below hands it
                    // `recv` (`accessor_fast_get`, `try_method_inline`, and
                    // `jit_frame_call`'s explicit `this`), so
                    // `Object.defineProperty(p, "v", {get: () => this.f})` served
                    // `p.f` instead of the captured `this.f`. Deopt so
                    // `setup_call` rebinds, as the sibling call fast paths do.
                    if self.func(fid as usize).lexical_this {
                        return SELF_CALL_DEOPT;
                    }
                    self.maybe_refresh_getter_route_epoch(fid);
                    let compile_getter = crate::vm::d3_getter_warm_enabled()
                        && self.jit.tick_getter_tier_up(fid);
                    if !compile_getter {
                        // Q7 S-ACC: a trivial `return this.field` getter over an own
                        // data slot is served off-frame (no setup_call / run_loop).
                        if let Some(bits) = self.accessor_fast_get(fid, recv) {
                            return bits;
                        }
                        // S2 SUPER-ACC: a trivial getter body containing a `super.<name>`
                        // read (e.g. `get v(){ return super.v * 2 }`) runs off-frame via
                        // the two-pass method-inline evaluator (`argc = 0`). It resolves
                        // the super read with the version-guarded `ic_super_get` and reads
                        // an inherited data slot / trivial super-getter field directly.
                        // `None` ⇒ a non-trivial body ⇒ frame-call below.
                        if let Some(bits) = self.try_method_inline(fid, recv, base, 0, 0) {
                            return bits;
                        }
                        // A leaf getter (straight-line arithmetic over own data
                        // reads, `leaf_scan`) runs frameless, as the interpreter's
                        // accessor reads run it.
                        if let Some(v) = self.leaf_getter(fid, closure, recv) {
                            return v.bits();
                        }
                    }
                    self.jit_accessor_call(fid, closure, recv, base, 0, 0, ip, getter)
                }
                GetAct::None => self.jit_get_prop_complete(func_id, recv, key),
            }
        }
    }

    /// A private name's brand check and a namespace still materialising read
    /// the interpreter's frame; a metered run charges as it goes. Everything
    /// else a compiled op can finish itself.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) fn jit_complete_declines(&self) -> bool {
        #[cfg(feature = "instrument")]
        if self.jit.metered() {
            return true;
        }
        !self.deferred_ns_state.is_empty() || !crate::codegen::jit_complete_enabled()
    }

    /// The end of the interpreter's `GetProp` for what no cache answered: any
    /// receiver, a getter or a proxy trap run to completion, a throw left
    /// pending. A method read off a primitive number or a typed array, a
    /// match's `.groups` and a regexp's `.lastIndex` bailed here on every
    /// iteration, and 64 bails evicted the region around them: the whole loop
    /// stayed interpreted for those reads.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    fn jit_get_prop_complete(&mut self, func_id: u32, o: Value, key: &str) -> u64 {
        if crate::vm::is_private_key(key) || self.jit_complete_declines() {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        if (key == "arguments" || key == "caller")
            && o.is_heap()
            && matches!(
                self.heap.get(o.heap_index()),
                HeapObj::Func(_) | HeapObj::Closure { .. }
            )
            && self.jit_tierc_activation.frame_free
        {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        // The interpreter's lanes for these, ahead of the member walk.
        if o.is_heap() {
            let idx = o.heap_index();
            if !matches!(self.heap.get(idx), HeapObj::Object(_)) {
                if self.proxy_parts(idx).is_none() {
                    if let Some(v) = self.shapeless_read(o, key) {
                        return v.bits();
                    }
                }
            } else if let Some(v) = self.ctor_own_data_read(o, key) {
                return v.bits();
            }
        }
        match self.get_prop(o, key) {
            Ok(v) => v.bits(),
            Err(Thrown(msg)) => {
                let f = self.func(func_id as usize);
                let name: &str = if f.name.is_empty() { "<anonymous>" } else { &f.name };
                let msg = format!("{msg} (in {name})");
                self.jit_thrown_to_sentinel(Thrown(msg))
            }
        }
    }

    /// The end of the interpreter's `SetProp` for what no cache answered:
    /// `arr.length = n`, `re.lastIndex = 0`, a setter on the chain, a proxy, a
    /// non-writable slot. As [`Self::jit_get_prop_complete`].
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    fn jit_set_prop_complete(&mut self, func_id: u32, ip: usize, o: Value, key: &str, v: Value) -> u64 {
        let f = self.func(func_id as usize);
        let Some(crate::bytecode::Instr::SetProp { strict: site_strict, .. }) = f.code.get(ip) else {
            return crate::codegen::SELF_CALL_DEOPT;
        };
        let strict = f.is_strict || *site_strict;
        if crate::vm::is_private_key(key) || self.jit_complete_declines() {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let proxy = o.is_heap() && matches!(self.heap.get(o.heap_index()), HeapObj::Proxy { .. });
        let stored = if proxy {
            self.set_prop_proxy(o, key, v, strict).map(|_| ())
        } else {
            self.set_prop(o, key, v, strict).map(|_| ())
        };
        match stored {
            Ok(()) => 0,
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// The ACCESSOR-way continuation (B114), behind `jit_get_prop_acc` /
    /// `jit_set_prop_acc`: a region probe matched an accessor-tagged way —
    /// receiver identity + receiver version (+ every hop version) all live —
    /// so the site's resolution for this receiver is KNOWN to be an accessor.
    ///
    /// With BAKED dispatch fields the way names the accessor fn directly: the
    /// helper re-reads the LIVE fn from the guarded holder slot and compares
    /// it to the baked bits (the B78-style value guard — swapping a getter or
    /// setter on an EXISTING accessor via `__defineGetter__` / an object-
    /// literal accessor merge writes `vals[slot]` / `attrs[slot].setter` with
    /// NO version bump), then serves it through the same ladder as
    /// `jit_prop_slow_impl`'s accessor arm: `accessor_fast_*` off-frame, the
    /// method-inline evaluator, then a real frame call. Skipping the
    /// `lexical_this` re-check is sound because a bits match names the SAME
    /// function object, and lexical-`this` fns are never baked at fill.
    ///
    /// Anything else — unbaked way, stale baked fn, exotic state — falls back
    /// to `jit_prop_slow_impl`, the EXACT route `PROP_VIA_IC` takes today, so
    /// behaviour is identical minus the miss-helper hop.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) fn jit_prop_acc_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed2: u64,
        entry: *const crate::codegen::IcEntry,
        is_set: bool,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        // Copy the way out FIRST: a frame call below can trigger a nested
        // region compile, and `reserve_ic_sites` GROWS `ic_table` — relocating
        // the element this pointer names (the emitted caller re-derives r14
        // for the same reason).
        // SAFETY: `entry` is the probe's way cursor — a live element of
        // `self.jit.ic_table` at call time.
        let e = unsafe { *entry };
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        if let Some(bits) =
            self.jit_prop_acc_baked(&e, caller_base_ptr, packed_fip, packed2, is_set)
        {
            return bits;
        }
        self.jit_prop_slow_impl(caller_base_ptr, packed_fip, packed2, is_set)
    }

    /// The baked arm of [`Vm::jit_prop_acc_impl`]: `Some(bits)` when the live
    /// accessor fn matched the baked one and was dispatched; `None` falls back
    /// to the full interpreter-IC continuation.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    fn jit_prop_acc_baked(
        &mut self,
        e: &crate::codegen::IcEntry,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed2: u64,
        is_set: bool,
    ) -> Option<u64> {
        use crate::codegen::IC_ACC_BAKED;
        if e.slot_nhops & IC_ACC_BAKED == 0 || !self.deferred_ns_state.is_empty() {
            return None;
        }
        let recv_idx = Value::from_bits(e.obj_bits).heap_index();
        // `ic_obj_ok` can only change for a slot the heap reused (which bumps
        // the version the probe just checked) — re-checked for parity with the
        // interpreter-IC hit path, not because a way can outlive it.
        if !self.ic_obj_ok(recv_idx) {
            return None;
        }
        let nh = ((e.slot_nhops >> 24) & 0x3F) as usize;
        let holder = if nh == 0 { recv_idx } else { e.hops[nh - 1].0 };
        let slot = (e.slot_nhops & 0x00FF_FFFF) as usize;
        // Live re-read from the guarded holder. The version guards prove the
        // slot still names the key it was filled for (any key add/remove/
        // redefine bumps — the same invariant every native data hit rests on);
        // the descriptor and fn value are re-read because the accessor-merge
        // write path mutates them WITHOUT a bump.
        let live = {
            let m = match self.heap.get(holder) {
                HeapObj::Object(m) if !m.is_ctor => m,
                _ => return None,
            };
            if m.key_get(slot).is_none() || !m.attr_at(slot).accessor {
                return None;
            }
            if is_set {
                m.attr_at(slot).setter
            } else {
                m.val_at(slot)
            }
        };
        if live.bits() != ((e.hops[3].0 as u64) | ((e.hops[3].1 as u64) << 32)) {
            return None; // swapped without a bump → full re-resolution
        }
        let (fid, closure) = e.hops[4];
        let regs_base = self.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
        Some(self.jit_acc_dispatch(fid, closure, live, base, packed_fip, packed2, is_set))
    }

    /// Run the accessor `live` (function `fid`, `closure`) of a compiled
    /// `GetProp` (`packed2` = `name << 32 | obj`) or `SetProp` (`name << 32 |
    /// obj << 16 | val`) on the receiver in its register: the value bits, 0
    /// for a completed store, `SELF_CALL_DEOPT` or `CALL_THREW`. The ladder
    /// of `jit_prop_slow_impl`'s accessor arms.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[allow(clippy::too_many_arguments)]
    fn jit_acc_dispatch(
        &mut self,
        fid: u32,
        closure: u32,
        live: Value,
        base: usize,
        packed_fip: u64,
        packed2: u64,
        is_set: bool,
    ) -> u64 {
        use crate::codegen::{CALL_THREW, SELF_CALL_DEOPT};
        let ip = (packed_fip as u32) as usize;
        if is_set {
            let obj_reg = ((packed2 >> 16) & 0xFFFF) as u16;
            let val_reg = (packed2 & 0xFFFF) as u16;
            let recv = self.get(base, obj_reg);
            let val = self.get(base, val_reg);
            // Same ladder as jit_prop_slow_impl's SetAct::Setter arm.
            if let Some(r) = self.accessor_fast_set(fid, recv, val) {
                return r;
            }
            match self.try_method_inline(fid, recv, base, val_reg, 1) {
                Some(CALL_THREW) | Some(SELF_CALL_DEOPT) => return CALL_THREW,
                Some(_) => return 0, // served — setter return discarded
                None => {}
            }
            let r = self.jit_accessor_call(fid, closure, recv, base, val_reg, 1, ip, live);
            if r == CALL_THREW || r == SELF_CALL_DEOPT {
                r
            } else {
                0
            }
        } else {
            let obj_reg = (packed2 & 0xFFFF) as u16;
            let recv = self.get(base, obj_reg);
            // Same ladder as jit_prop_slow_impl's GetAct::Accessor arm.
            if let Some(bits) = self.accessor_fast_get(fid, recv) {
                return bits;
            }
            if let Some(bits) = self.try_method_inline(fid, recv, base, 0, 0) {
                return bits;
            }
            self.maybe_refresh_getter_route_epoch(fid);
            // A leaf getter (straight-line arithmetic over own data reads)
            // runs frameless, as the slow path's accessor arm runs it.
            if let Some(v) = self.leaf_getter(fid, closure, recv) {
                return v.bits();
            }
            self.jit_accessor_call(fid, closure, recv, base, 0, 0, ip, live)
        }
    }

    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    fn maybe_refresh_getter_route_epoch(&mut self, fid: u32) {
        if self.global_route_epoch != 0
            && self.jit.get(fid).is_some()
            && !self.jit.cross_route_ok(fid, self.global_route_epoch)
            && self.jit_globals_still_routable(fid)
        {
            self.jit.refresh_cross_route_epoch(fid, self.global_route_epoch);
        }
    }

    /// The helper behind an accessor lane (`codegen::AccLane`) whose emitted
    /// guards held: the receiver's shape, its first prototype link and every
    /// hop's version are what the lane was planned with. The accessor is
    /// re-read from its holder (an accessor merge replaces it without a
    /// bump; an own one is per object) and run as an accessor-way hit runs
    /// it; anything unexpected takes the interpreter-cache slow path.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) fn jit_acc_lane_impl(
        &mut self,
        caller_base_ptr: *const u64,
        packed_fip: u64,
        packed2: u64,
        lane: &crate::codegen::AccLane,
        is_set: bool,
    ) -> u64 {
        use crate::codegen::SELF_CALL_DEOPT;
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return SELF_CALL_DEOPT;
        }
        if self.deferred_ns_state.is_empty() {
            let regs_base = self.regs.as_ptr() as *const u64;
            // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
            let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
            let obj_reg = if is_set {
                ((packed2 >> 16) & 0xFFFF) as u16
            } else {
                (packed2 & 0xFFFF) as u16
            };
            let recv = self.get(base, obj_reg);
            let own = lane.kind == crate::codegen::ACC_OWN;
            let holder = if own { recv.heap_index() } else { lane.holder };
            let s = lane.slot as usize;
            let live = match self.heap.get(holder) {
                HeapObj::Object(m) if !m.is_ctor && m.key_get(s).is_some() && m.attr_at(s).accessor => {
                    Some(if is_set { m.attr_at(s).setter } else { m.val_at(s) })
                }
                _ => None,
            };
            if let Some(live) = live {
                // An arrow accessor (lexical `this`) is the slow path's,
                // which deopts it: only the interpreter's call binds it.
                let callee = if own {
                    self.ic_plain_fn(live).filter(|&(fid, _)| !self.func(fid as usize).lexical_this)
                } else {
                    (live.bits() == lane.fn_bits).then_some((lane.fid, lane.closure))
                };
                if let Some((fid, closure)) = callee {
                    return self.jit_acc_dispatch(fid, closure, live, base, packed_fip, packed2, is_set);
                }
            }
        }
        self.jit_prop_slow_impl(caller_base_ptr, packed_fip, packed2, is_set)
    }

    /// Reserve enough register-file capacity that a full JIT self-recursion
    /// never reallocates `self.regs` (which would dangle native window
    /// pointers). Called before entering the top-level run.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) fn reserve_jit_regs(&mut self) {
        // The interpreter never holds raw pointers into the register Vec, so a
        // runtime-disabled JIT (`ZIPP_NOJIT=1` or an embedder policy) needs no
        // lifetime pin. Let its ordinary growth stay proportional to the
        // frames it actually executes instead of reserving up to 256 MiB.
        if !self.jit_enabled {
            return;
        }
        // Entry points may compose (`run()` followed by `run_module_entry()`).
        // Once native code has been enabled the recorded capacity is the
        // lifetime pin: never reserve again and move the allocation out from
        // under a pointer held by an in-flight native frame.
        if self.reg_capacity != 0 {
            return;
        }
        // The register file must NEVER reallocate while a native JIT frame holds
        // a raw pointer into it (the caller's window pointer lives in a callee-
        // saved register across the self-call helper). A realloc there dangles
        // it → memory corruption. So reserve the absolute worst case up front:
        // every possible frame (`MAX_FRAMES`) holding the largest window. Then
        // no growth site can ever exceed capacity (each is also guarded), so the
        // Vec is pinned for the VM's lifetime.
        //
        // Cost is bounded: capacity is clamped so the reserve can't exceed
        // ~256 MiB even for a pathological max_window; if the cap is hit, deep
        // recursion simply throws RangeError sooner (a `reg_capacity` field
        // records the real limit so the growth guards agree).
        let max_window = self
            .program
            .functions
            .iter()
            .map(|f| (f.reg_count as usize).max(1))
            .max()
            .unwrap_or(1);
        const MAX_REGS_BYTES: usize = 256 * 1024 * 1024; // 256 MiB ceiling
        let worst_case = max_window.saturating_mul(MAX_FRAMES);
        let capped = worst_case.min(MAX_REGS_BYTES / std::mem::size_of::<Value>());
        let target = self.regs.len() + capped;
        self.regs.reserve(target - self.regs.len());
        // Record the pinned capacity: growth sites must not exceed it (else the
        // Vec would realloc). Use the ACTUAL capacity Rust gave us (≥ requested).
        self.reg_capacity = self.regs.capacity();
        self.regs_end_raw = self.regs.as_ptr().wrapping_add(self.reg_capacity) as usize;
    }

    /// Allocate a string on the heap and return its boxed Value.
    pub fn alloc_str(&mut self, s: String) -> Value {
        Value::heap(self.heap.alloc_str(s))
    }

    /// Set the directory used to resolve a dynamic `import(specifier)` against the
    /// filesystem (the running script's directory). Without it, `import()` rejects.
    pub fn set_module_base_dir(&mut self, dir: Option<std::path::PathBuf>) {
        #[cfg(not(feature = "wasm-no-fs-loader"))]
        {
            self.module_base_dir = dir;
        }
        #[cfg(feature = "wasm-no-fs-loader")]
        {
            // All public runners share this setter. Ignoring their base keeps
            // the artifact's no-filesystem invariant centralized even if one
            // of those general zipp-vm entry points is linked accidentally.
            let _ = dir;
            self.module_base_dir = None;
        }
    }

    /// Permit only the already-compiled main program to execute. No recorder is
    /// attached and JIT policy is untouched; this is the release-PGO training
    /// boundary, not a sandbox or a metered execution mode.
    pub(crate) fn disable_external_code(&mut self) {
        self.external_code_disabled = true;
        // Dynamic import and ShadowRealm.importValue must not even resolve a
        // filesystem path. import_module has its own defensive gate as well.
        self.module_base_dir = None;
    }

    #[inline]
    pub(crate) fn require_external_code_enabled(&self) -> Result<(), Thrown> {
        if self.external_code_disabled {
            Err(Thrown::from_static(
                "EvalError: external code is disabled by the host",
            ))
        } else {
            Ok(())
        }
    }

    /// Set the canonical filesystem boundary and confined loader budgets.
    ///
    /// The boundary is fail-closed: the root must already exist and be a
    /// directory before any module loader is enabled. A confined VM accepts at
    /// most 256 canonical module files, 64 MiB of aggregate observed source,
    /// and 64 levels of loader recursion. Repeated reads share one path ledger.
    #[cfg(all(not(feature = "wasm-no-fs-loader"), any(feature = "instrument", test)))]
    pub(crate) fn set_module_root(
        &mut self,
        root: std::path::PathBuf,
        max_bytes: u64,
    ) -> Result<(), String> {
        if max_bytes == 0 || max_bytes == u64::MAX {
            return Err("module size limit must be in 1..u64::MAX".into());
        }
        let root = std::fs::canonicalize(&root)
            .map_err(|e| format!("invalid module import root '{}': {e}", root.display()))?;
        if !root.is_dir() {
            return Err(format!(
                "module import root '{}' is not a directory",
                root.display()
            ));
        }
        self.module_root = Some(root);
        self.module_max_bytes = Some(max_bytes);
        self.module_read_bytes.clear();
        self.module_total_bytes = 0;
        self.module_load_depth = 0;
        Ok(())
    }
}
