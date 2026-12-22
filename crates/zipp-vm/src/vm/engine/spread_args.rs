//! The argument list of `f(...list)`, and of `f.apply(t, list)` from compiled
//! code.
//!
//! The list of a call whose one argument is a spread is the Array itself when
//! its elements are what iterating it gives (`spread_list`). So the callee can
//! change the list it is being called with, and every call copies the elements
//! first to a place the collector sees for as long as the callee runs.
//! Compiled code copies them into the register file above the running window
//! (`stage_spread`), where a call finds its arguments anyway: the callee is
//! then entered as a call written out argument by argument enters it. Any
//! other call puts them on the host root stack (`with_spread_list`).
use super::*;

impl<'p> Vm<'p> {
    /// Whether an argument list can be `v` itself: an Array with the built-in
    /// iteration, no hole, and nothing beside its dense store that changes an
    /// element or the length.
    pub(crate) fn is_spread_list(&self, v: Value) -> bool {
        if !v.is_heap() {
            return false;
        }
        let idx = v.heap_index();
        let HeapObj::Array(items) = self.heap.get(idx) else {
            return false;
        };
        if (!self.array_js_len.is_empty() && self.array_js_len.has(idx))
            || (!self.arguments_objs.is_empty() && self.arguments_objs.contains_key(&idx))
            || (!self.arr_props.is_empty() && self.arr_props.contains_key(&idx))
        {
            return false;
        }
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        let built_in = if self.proto_of.raw_bits(idx) == 0 {
            self.builtin_array_iter_pristine()
        } else {
            self.builtin_iter_fast(v, false)
        };
        #[cfg(not(all(feature = "jit", target_arch = "x86_64")))]
        let built_in = self.builtin_iter_fast(v, false);
        built_in && !Value::any_hole(items)
    }

    /// `IterToArray` for [`ITER_LIST`](crate::bytecode::ITER_LIST): the argument
    /// list of `f(...v)`, `v` itself or an Array of what iterating it gives.
    pub(crate) fn spread_list(&mut self, v: Value) -> Result<Value, Thrown> {
        if self.is_spread_list(v) {
            return Ok(v);
        }
        let list = Value::heap(self.heap.alloc(HeapObj::Array(Vec::new())));
        // Nothing else holds the list while an iterator's code runs.
        let rooted = self.host_result_roots.len();
        self.host_result_roots.push(list);
        let r = self.array_append_op(list.heap_index(), v, true);
        self.host_result_roots.truncate(rooted);
        r.map(|()| list)
    }

    /// Run `call` with the elements of the argument list `list`, a hole as
    /// `undefined`, rooted while it runs. A long list is admitted first
    /// (`spread_arguments`).
    pub(crate) fn with_spread_list<T>(
        &mut self,
        list: Value,
        call: impl FnOnce(&mut Self, &[Value]) -> Result<T, Thrown>,
    ) -> Result<T, Thrown> {
        let args = self.spread_arguments(list.heap_index())?;
        let rooted = self.host_result_roots.len();
        self.host_result_roots.extend_from_slice(&args);
        let r = call(self, &args);
        self.host_result_roots.truncate(rooted);
        r
    }

    /// Copy the elements of the Array `list` above the window at `base`, a hole
    /// as `undefined`: the first one's register and how many there are. The
    /// caller cuts the register file back when the call is over (`unstage`).
    /// `None`, with nothing done, when they cannot be named from this window.
    pub(crate) fn stage_spread(&mut self, base: usize, list: Value) -> Option<(u16, u16)> {
        if !list.is_heap() {
            return None;
        }
        let HeapObj::Array(items) = self.heap.get(list.heap_index()) else {
            return None;
        };
        let n = items.len();
        let (arg_base, argc) = self.stage_room(base, n)?;
        let top = self.regs.len();
        self.regs.resize(top + n, Value::UNDEFINED);
        if let HeapObj::Array(items) = self.heap.get(list.heap_index()) {
            for (i, &v) in items.iter().enumerate() {
                if !v.is_hole() {
                    self.regs[top + i] = v;
                }
            }
        }
        Some((arg_base, argc))
    }

    /// The register `n` staged arguments start at, counted from `base`.
    fn stage_room(&mut self, base: usize, n: usize) -> Option<(u16, u16)> {
        let top = self.regs.len();
        let arg_base = top.checked_sub(base)?;
        if arg_base + n > u16::MAX as usize || self.regs_would_overflow(top + n) {
            return None;
        }
        Some((arg_base as u16, n as u16))
    }

    /// Drop the arguments staged at `arg_base`.
    #[inline]
    pub(crate) fn unstage(&mut self, base: usize, arg_base: u16) {
        self.regs.truncate(base + arg_base as usize);
    }

    /// `target.apply(this, list)` from compiled code, `apply` proved to be the
    /// intrinsic: the call itself, when `target` is a plain function of the one
    /// realm there is and `list` can be read without running code
    /// (`interp_apply_list_into`; an `arguments` object as it was made, above
    /// all). `None`, with nothing done, for anything else.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) fn jit_apply_staged(
        &mut self,
        target: Value,
        this: Value,
        list: Value,
        base: usize,
        ip: usize,
    ) -> Option<u64> {
        let (fid, closure) = self.staged_callee(target)?;
        let mut args = std::mem::take(&mut self.apply_scratch);
        let staged = if self.interp_apply_list_into(list, &mut args) {
            self.stage_room(base, args.len())
        } else {
            None
        };
        if staged.is_some() {
            let top = self.regs.len();
            self.regs.resize(top + args.len(), Value::UNDEFINED);
            for (i, &v) in args.iter().enumerate() {
                self.regs[top + i] = v;
            }
        }
        args.clear();
        self.apply_scratch = args;
        let (arg_base, argc) = staged?;
        Some(self.jit_call_staged(target, fid, closure, this, base, arg_base, argc, ip))
    }

    /// `target(...list)` with `this`, from compiled code: the call itself when
    /// `target` is a plain function of the one realm there is. `None`, with
    /// nothing done, for any other callee and for a list too long to stage.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) fn jit_spread_call(
        &mut self,
        target: Value,
        this: Value,
        list: Value,
        base: usize,
        ip: usize,
    ) -> Option<u64> {
        let (fid, closure) = self.staged_callee(target)?;
        let (arg_base, argc) = self.stage_spread(base, list)?;
        Some(self.jit_call_staged(target, fid, closure, this, base, arg_base, argc, ip))
    }

    /// A callee [`Self::jit_call_staged`] can enter.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    fn staged_callee(&self, target: Value) -> Option<(u32, u32)> {
        if self.realm_global_objs.is_empty() {
            self.plain_fn_entry(target)
        } else {
            None
        }
    }

    /// Call `target` over the arguments staged at `arg_base`, and drop them.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[allow(clippy::too_many_arguments)]
    fn jit_call_staged(
        &mut self,
        target: Value,
        fid: u32,
        closure: u32,
        this: Value,
        base: usize,
        arg_base: u16,
        argc: u16,
        ip: usize,
    ) -> u64 {
        let bits = 'call: {
            // A body with a frame-free entry runs over a fresh window, as a
            // builtin's callback does; anything else gets its frame.
            if let Some(this) = self.frame_free_this(fid, target, this) {
                let at = base + arg_base as usize;
                self.jit.hot.call_depth += 1;
                let r = self.call_compiled_windowed(target, this, WinArgs::Regs { at, argc }, fid, closure);
                self.jit.hot.call_depth -= 1;
                if let Some(r) = r {
                    break 'call match r {
                        Ok(v) => v.bits(),
                        Err(t) => self.jit_thrown_to_sentinel(t),
                    };
                }
            }
            self.jit_frame_call(fid, closure, this, base, arg_base, argc, ip, target)
        };
        self.unstage(base, arg_base);
        bits
    }
}
