//! Builtins that compiled code calls with a receiver or a list given:
//! `push.apply(a, list)`, `add.call(set, v)`, `String.fromCharCode.apply(null,
//! codes)`, and the same through a variable that holds `call` or `apply` bound
//! to the builtin (`const pushAll = Function.prototype.apply.bind(push)`).
//!
//! Each such call went through the general helper's receiver kinds, the root
//! stack and the dispatcher over every builtin, 55 to 150 ns around a step of
//! a few. `native_quick` answers the builtins that code of this kind repeats;
//! any other is called as before, without the detour that found it.
use super::*;
use crate::vm::native;

/// The longest list a call keeps the scratch buffer of.
const SCRATCH_KEEP: usize = 1024;

impl<'p> Vm<'p> {
    /// Builtin `callee_id` called with `this` and the arguments at `arg_base`,
    /// from compiled code. `None`, with nothing done but a collection, leaves
    /// the call to the general helper.
    pub(crate) fn jit_native_this_call(
        &mut self,
        callee_id: u16,
        this: Value,
        caller_base_ptr: *const u64,
        arg_base: u16,
        argc: u16,
    ) -> Option<u64> {
        let through = matches!(callee_id, native::FN_CALL | native::FN_APPLY);
        let id = if through { self.native_id(this)? } else { callee_id };
        if !(through || argc <= 2 && native_quick_has(id)) || !self.native_quick_ok() {
            return None;
        }
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return Some(crate::codegen::SELF_CALL_DEOPT);
        }
        self.maybe_gc();
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = unsafe { caller_base_ptr.offset_from(self.regs.as_ptr() as *const u64) } as usize;
        if through {
            return self.jit_native_call_apply(id, callee_id == native::FN_APPLY, base, arg_base, argc);
        }
        let mut args = [Value::UNDEFINED; 2];
        for (i, a) in args[..argc as usize].iter_mut().enumerate() {
            *a = self.get_arg(base, arg_base + i as u16);
        }
        let r = self.native_quick(id, this, &args[..argc as usize])?;
        Some(self.jit_native_result(r))
    }

    /// `f(...args)` where `f` is `target` bound to `this` and nothing else:
    /// the call, when `target` is `call` or `apply` and `this` a builtin.
    /// `None`, as above, for any other.
    pub(crate) fn jit_bound_native_call(
        &mut self,
        target: Value,
        this: Value,
        caller_base_ptr: *const u64,
        arg_base: u16,
        argc: u16,
    ) -> Option<u64> {
        match self.native_id(target)? {
            id @ (native::FN_CALL | native::FN_APPLY) => {
                self.jit_native_this_call(id, this, caller_base_ptr, arg_base, argc)
            }
            _ => None,
        }
    }

    /// `f.call(this, ...args)`, or with `apply` `f.apply(this, list)`, of
    /// builtin `id`, the arguments as written being at `arg_base`. `None`,
    /// with nothing done, for a list that only the general path can read.
    pub(crate) fn jit_native_call_apply(
        &mut self,
        id: u16,
        apply: bool,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> Option<u64> {
        if matches!(id, native::FN_CALL | native::FN_APPLY) {
            return None;
        }
        let this = if argc == 0 { Value::UNDEFINED } else { self.get(base, arg_base) };
        if !apply {
            if let 1..=3 = argc {
                let arg = |vm: &Self, i: u16| if i < argc { vm.get(base, arg_base + i) } else { Value::UNDEFINED };
                let (a0, a1) = (arg(self, 1), arg(self, 2));
                if let Some(v) = self.native_direct(id, this, a0, a1, argc - 1) {
                    return Some(v.bits());
                }
            }
            if let Some(it) = self.interp_array_values_call(id, this) {
                return Some(it.bits());
            }
            let r = self.with_argv(base, arg_base + 1, argc.saturating_sub(1), |vm, argv| {
                match vm.native_quick(id, this, argv) {
                    Some(r) => r,
                    None => vm.call_native(id, this, argv),
                }
            });
            return Some(self.jit_native_result(r));
        }
        let list = if argc < 2 { Value::UNDEFINED } else { self.get(base, arg_base + 1) };
        let mut args = std::mem::take(&mut self.apply_scratch);
        let r = if self.interp_apply_list_into(list, &mut args) || self.typed_apply_list_into(list, &mut args) {
            Some(match self.native_quick(id, this, &args) {
                Some(r) => r,
                None => self.call_native_held(id, this, &args),
            })
        } else {
            None
        };
        if args.capacity() <= SCRATCH_KEEP {
            args.clear();
            self.apply_scratch = args;
        }
        r.map(|r| self.jit_native_result(r))
    }

    /// `f.call` or `f.apply` as compiled code reads it, of a builtin `f`, at a
    /// site that keeps no cache of its own: the one on `Function.prototype`,
    /// when a Get finds it as it was made. The tables such sites share hold no
    /// builtin as a receiver, so each read was looked up.
    pub(crate) fn jit_native_call_apply_read(&mut self, f: Value, key: &str, site: u32) -> Option<u64> {
        let call = match key {
            "call" => true,
            "apply" => false,
            _ => return None,
        };
        self.native_id(f)?;
        if !self.jit.direct_miss_active(site) || !self.native_quick_ok() || self.active_realm.is_some() {
            return None;
        }
        self.refresh_ci_pristine();
        let bits = if call { self.ci_pristine.call_bits } else { self.ci_pristine.apply_bits };
        (bits != 0 && self.fn_call_apply_pristine(f, key)).then_some(bits)
    }

    /// Builtin `id`, the own method of `this` that a call names.
    pub(crate) fn jit_call_held_native(&mut self, id: u16, this: Value, base: usize, arg_base: u16, argc: u16) -> u64 {
        if let (1 | 2, true) = (argc, native_quick_has(id) && self.native_quick_ok()) {
            let mut args = [Value::UNDEFINED; 2];
            for (i, a) in args[..argc as usize].iter_mut().enumerate() {
                *a = self.get_arg(base, arg_base + i as u16);
            }
            if let Some(r) = self.native_quick(id, this, &args[..argc as usize]) {
                return self.jit_native_result(r);
            }
        }
        let r = self.call_native_regs(id, this, base, arg_base, argc);
        self.jit_native_result(r)
    }

    pub(crate) fn jit_native_result(&mut self, r: Result<Value, Thrown>) -> u64 {
        match r {
            Ok(v) => v.bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// Whether these calls are taken: with one realm a builtin is called as
    /// itself, and a metered run keeps the route it is charged for.
    #[inline]
    pub(crate) fn native_quick_ok(&self) -> bool {
        #[cfg(feature = "instrument")]
        if self.jit.metered() {
            return false;
        }
        crate::vm::native_quick_enabled() && self.realm_global_objs.is_empty() && self.realm_fns.is_empty()
    }

    #[inline]
    fn native_id(&self, f: Value) -> Option<u16> {
        if !f.is_heap() {
            return None;
        }
        match self.heap.get(f.heap_index()) {
            HeapObj::Native(id) => Some(*id),
            _ => None,
        }
    }

    /// The elements of a typed array of numbers as an argument list, when its
    /// `length` is the built-in one: false for anything else, and for a list
    /// longer than a call of this kind has.
    fn typed_apply_list_into(&mut self, list: Value, out: &mut Vec<Value>) -> bool {
        const MOST: usize = 1 << 14;
        out.clear();
        if !list.is_heap() || !matches!(self.heap.get(list.heap_index()), HeapObj::TypedArray { .. }) {
            return false;
        }
        let idx = list.heap_index();
        let Some(n) = self.ta_length_fast(idx).filter(|&n| n <= MOST) else {
            return false;
        };
        for i in 0..n {
            let v = self.ta_element_get(idx, i);
            if !v.is_number() {
                return false;
            }
            out.push(v);
        }
        true
    }

    /// Builtin `id` for `this` and the `n` arguments `a0`, `a1`, where it is
    /// one that programs keep in a variable and call through `call`
    /// (`has.call(set, v)`, `toString.call(x)`), and the receiver one it
    /// answers without running code of the program or making an object.
    /// `None`, with nothing done, for the rest. The caller has seen that
    /// builtins are called as themselves (`native_quick_ok`).
    #[inline]
    pub(crate) fn native_direct(&mut self, id: u16, this: Value, a0: Value, a1: Value, n: u16) -> Option<Value> {
        match id {
            native::PROTO_TO_STRING => {
                let mut own = [0u8; 48];
                let text = self.object_tag_text(this, &mut own)?;
                Some(match self.cached_key_str_front(text) {
                    Some(v) => v,
                    None => self.alloc_key_str(text.to_string()),
                })
            }
            native::PROTO_HAS_OWN => self.has_own_str_fast(this, a0).map(Value::bool),
            native::ARR_PUSH if n == 1 => self.push_plain(this, &[a0])?.ok(),
            native::SET_ADD | native::SET_HAS => {
                let idx = this.is_heap().then(|| this.heap_index())?;
                if !matches!(self.heap.get(idx), HeapObj::Set(_)) {
                    return None;
                }
                if id == native::SET_HAS {
                    return Some(Value::bool(self.coll_find(idx, a0).is_some()));
                }
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    self.set_add_fast(idx, normalize_zero(a0));
                    Some(this)
                }
                #[cfg(feature = "safe-sandbox")]
                None
            }
            native::MAP_GET | native::MAP_HAS | native::MAP_SET => {
                let idx = this.is_heap().then(|| this.heap_index())?;
                if !matches!(self.heap.get(idx), HeapObj::Map { .. }) {
                    return None;
                }
                if id == native::MAP_SET {
                    #[cfg(not(feature = "safe-sandbox"))]
                    {
                        self.map_set_fast(idx, normalize_zero(a0), a1);
                        return Some(this);
                    }
                    #[cfg(feature = "safe-sandbox")]
                    return None;
                }
                let at = self.coll_find(idx, a0);
                if id == native::MAP_HAS {
                    return Some(Value::bool(at.is_some()));
                }
                match (at, self.heap.get(idx)) {
                    (Some(i), HeapObj::Map { vals, .. }) => Some(vals[i]),
                    _ => Some(Value::UNDEFINED),
                }
            }
            _ => None,
        }
    }

    /// `Object.prototype.toString.call(x)`, for an `x` whose
    /// `Symbol.toStringTag` nothing answers or a short string on a prototype
    /// does: a primitive other than a Symbol or a BigInt, and an ordinary
    /// array, function, collection or object with no such property of its own.
    /// A text that is no constant is written to `own`.
    fn object_tag_text<'t>(&self, x: Value, own: &'t mut [u8; 48]) -> Option<&'t str> {
        use crate::vm::props::ChainHit;
        if x.is_undefined() || x.is_null() {
            return Some(if x.is_null() { "[object Null]" } else { "[object Undefined]" });
        }
        let (text, proto) = if x.is_number() {
            ("[object Number]", self.num_proto)
        } else if x.is_bool() {
            ("[object Boolean]", self.bool_proto)
        } else if x.is_heap() {
            let idx = x.heap_index();
            let (text, usual) = match self.heap.get(idx) {
                HeapObj::Str(_) | HeapObj::Cons { .. } => ("[object String]", self.str_proto),
                HeapObj::Array(_) if !self.arguments_objs.contains_key(&idx) => ("[object Array]", self.arr_proto),
                HeapObj::Date(_) => ("[object Date]", self.date_proto),
                HeapObj::Map { .. } => ("[object Object]", self.map_proto),
                HeapObj::Set(_) => ("[object Object]", self.set_proto),
                HeapObj::Promise { .. } => ("[object Object]", self.promise_proto),
                HeapObj::TypedArray { kind, .. } => {
                    let name = self.ta_tag(idx, *kind)?;
                    return Self::tag_text(name, own);
                }
                HeapObj::RegExp(_) => ("[object RegExp]", self.regexp_proto),
                HeapObj::Func(fid) | HeapObj::Closure { func: fid, .. } => {
                    let f = self.func(*fid as usize);
                    if f.is_generator || f.is_async || self.fn_props.contains_key(&idx) {
                        return None;
                    }
                    ("[object Function]", self.fn_proto)
                }
                HeapObj::Object(m) => {
                    if m.class_proto
                        || m.is_ctor
                        || !self.ic_obj_ok(idx)
                        || idx == self.obj_proto
                        || idx == self.fn_proto
                        || idx == self.num_proto
                        || idx == self.str_proto
                        || idx == self.bool_proto
                        || idx == self.arr_proto
                        || crate::vm::ic::own_pos_in(&self.own_slot_cache, m, "@@toStringTag").is_some()
                    {
                        return None;
                    }
                    let error = self.error_stacks.contains_key(&idx);
                    if let Some(class) = m.class {
                        if error {
                            return None;
                        }
                        // An instance: no class of its chain and no object
                        // past them has the property either.
                        let mut hops = [(0, 0); 8];
                        return self
                            .class_chain_proof(idx, class, "@@toStringTag", &mut hops, true)
                            .map(|_| "[object Object]");
                    }
                    (if error { "[object Error]" } else { "[object Object]" }, self.obj_proto)
                }
                _ => return None,
            };
            let object = matches!(self.heap.get(idx), HeapObj::Object(_));
            if !object && self.arr_props.contains_key(&idx) {
                return None;
            }
            match self.proto_of.get_copied(idx) {
                None => (text, usual),
                Some(p) if p.is_heap() => (text, p.heap_index()),
                Some(_) => return Some(text),
            }
        } else {
            return None;
        };
        let tag = match self.chain_cached(proto, "@@toStringTag")? {
            ChainHit::Absent => return Some(text),
            ChainHit::Data(tag) if tag.is_heap() => tag,
            _ => return None,
        };
        let HeapObj::Str(tag) = self.heap.get(tag.heap_index()) else {
            return None;
        };
        if !tag.is_ascii() {
            return None;
        }
        Self::tag_text(std::str::from_utf8(tag.as_bytes()).ok()?, own)
    }

    /// The name that the typed array `idx` answers `Symbol.toStringTag` with,
    /// when that finds the getter it was made with.
    fn ta_tag(&self, idx: u32, kind: u8) -> Option<&'static str> {
        use crate::vm::props::ChainHit;
        if !self.arr_props.is_empty() && self.arr_props.contains_key(&idx) {
            return None;
        }
        let proto = match self.proto_of.get_copied(idx) {
            Some(p) => p.is_heap().then(|| p.heap_index())?,
            None => *self.ta_protos.get(kind as usize)?,
        };
        match self.chain_cached(proto, "@@toStringTag")? {
            ChainHit::Getter(g) if self.native_id(g) == Some(native::TA_GET_TOSTRINGTAG) => {
                Some(native::TA_KINDS[kind as usize].0)
            }
            _ => None,
        }
    }

    fn tag_text<'t>(tag: &str, own: &'t mut [u8; 48]) -> Option<&'t str> {
        let mut n = 0;
        for part in ["[object ", tag, "]"] {
            own.get_mut(n..n + part.len())?.copy_from_slice(part.as_bytes());
            n += part.len();
        }
        std::str::from_utf8(&own[..n]).ok()
    }

    /// Builtin `id` for `this` and `args`, where it is one of a few whose
    /// steps are short and run no code of the program. `None`, with nothing
    /// done, for any other builtin and for what these do not cover.
    #[inline]
    fn native_quick(&mut self, id: u16, this: Value, args: &[Value]) -> Option<Result<Value, Thrown>> {
        match id {
            native::STR_FROM_CHAR_CODE => self.ascii_of_codes(args).map(Ok),
            native::ARR_PUSH => self.push_plain(this, args),
            native::SET_ADD | native::SET_HAS => {
                let idx = this.is_heap().then(|| this.heap_index())?;
                if !matches!(self.heap.get(idx), HeapObj::Set(_)) {
                    return None;
                }
                let name = if id == native::SET_ADD { "add" } else { "has" };
                self.set_method(idx, name, args).transpose()
            }
            native::MAP_GET | native::MAP_HAS | native::MAP_SET => {
                let idx = this.is_heap().then(|| this.heap_index())?;
                if !matches!(self.heap.get(idx), HeapObj::Map { .. }) {
                    return None;
                }
                let name = match id {
                    native::MAP_GET => "get",
                    native::MAP_HAS => "has",
                    _ => "set",
                };
                self.map_method(idx, name, args).transpose()
            }
            native::OBJ_IS => {
                let arg = |i: usize| args.get(i).copied().unwrap_or(Value::UNDEFINED);
                Some(Ok(Value::bool(self.same_value(arg(0), arg(1)))))
            }
            native::REFLECT_OWN_KEYS => match args {
                [o, ..] if self.is_object_value(*o) => Some(self.object_own_keys(*o)),
                _ => None,
            },
            native::REFLECT_GET_OWN_DESC => match args {
                [o, k, ..] => self.plain_own_descriptor(*o, *k).map(Ok),
                _ => None,
            },
            _ => None,
        }
    }

    /// `String.fromCharCode(...codes)` for a few ASCII codes.
    fn ascii_of_codes(&mut self, codes: &[Value]) -> Option<Value> {
        let mut text = [0u8; 23];
        let text = text.get_mut(..codes.len()).filter(|t| !t.is_empty())?;
        for (t, c) in text.iter_mut().zip(codes) {
            if !c.is_int() || c.as_int() as u32 >= 128 {
                return None;
            }
            *t = c.as_int() as u8;
        }
        if let [one] = text {
            return Some(Value::heap(u32::from(*one)));
        }
        Some(Value::heap(self.heap.alloc_js(crate::heap::JsStr::from_ascii_slice(text))))
    }

    /// `push` on an ordinary extensible array with nothing beside its dense
    /// store: no setter, frozen length or descriptor can see it.
    fn push_plain(&mut self, this: Value, args: &[Value]) -> Option<Result<Value, Thrown>> {
        let idx = this.is_heap().then(|| this.heap_index())?;
        let HeapObj::Array(items) = self.heap.get(idx) else {
            return None;
        };
        i32::try_from(items.len() + args.len()).ok()?;
        if self.array_proto_has_index
            || self.proto_of.has(idx)
            || self.arr_props.contains_key(&idx)
            || self.array_js_len.has(idx)
            || self.array_length_nonwritable.contains(&idx)
            || self.arguments_objs.contains_key(&idx)
        {
            return None;
        }
        if args.len() > 1 {
            if let Err(t) = self.reserve_array_store(idx, args.len()) {
                return Some(Err(t));
            }
        }
        for &a in args {
            self.heap.write_barrier_val(idx, a);
        }
        let n = self.heap.array_push_slice(idx, args)?;
        self.heap.repair_arr_mirror(idx);
        Some(Ok(Value::int(n as i32)))
    }
}

/// Whether [`Vm::native_quick`] knows builtin `id`.
#[inline]
fn native_quick_has(id: u16) -> bool {
    matches!(
        id,
        native::STR_FROM_CHAR_CODE
            | native::ARR_PUSH
            | native::SET_ADD
            | native::SET_HAS
            | native::MAP_GET
            | native::MAP_HAS
            | native::MAP_SET
            | native::OBJ_IS
            | native::REFLECT_OWN_KEYS
            | native::REFLECT_GET_OWN_DESC
    )
}
