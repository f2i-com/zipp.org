// Split out of the former monolithic parent file by tools/split_rs.py.
// Pure code move: `use super::*` keeps the parent module's imports in
// scope, and items are widened to pub(crate) so the pieces still see
// each other. No logic changed.
#![allow(unused_imports)]
use super::*;

/// One `Vm::iter_proto_memo` entry: the last proof that the built-in
/// iterator prototype `proto`'s `next` is the pristine native (`proto_ver` is
/// its heap version + 1, 0 = no proof; `next_slot`/`next_bits` the value
/// proven) and, when `chain_len > 0`, that no `return` is reachable from it
/// (`chain` holds the ancestors examined and their heap versions).
/// The last proof that a generator's `next` is %GeneratorPrototype%'s
/// intrinsic (`Vm::gen_method_pristine`): its first prototype `first` (heap
/// version + 1, 0 = no proof), and the object `holder` whose own data slot
/// `slot` held the native `bits`, at version `holder_ver`.
#[derive(Clone, Copy, Default)]
pub(crate) struct GenNextProof {
    first: u32,
    first_ver: u32,
    holder: u32,
    holder_ver: u32,
    slot: u32,
    bits: u64,
}

/// The last proof that a generator's `@@iterator` is the intrinsic
/// (`Vm::gen_iterator_pristine`): as [`GenNextProof`], with the object
/// between the first prototype and the holder, %Iterator.prototype%.
#[cfg(jit_native)]
#[derive(Clone, Copy, Default)]
pub(crate) struct GenIterProof {
    /// (heap index, version) of the generator's prototype, of the one after
    /// it, and of the holder. No proof while the holder is 0.
    chain: [(u32, u32); 3],
    slot: u32,
    bits: u64,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct IterProtoProof {
    proto: u32,
    proto_ver: u32,
    next_slot: u32,
    next_bits: u64,
    chain: [(u32, u32); 3],
    chain_len: u8,
}

/// `Vm::array_iter_pristine`'s whole proof in its cheapest form, for JIT
/// builds (`Vm::array_iter_witness`): the heap versions of
/// %Array.prototype%, %ArrayIteratorPrototype% and the ancestors the proof
/// examined, and the addresses of the two own data slots it read
/// (`@@iterator` and `next`) with the bits they held. While every version
/// stands no key has been added to, deleted from or redefined on those
/// objects, so their value columns have not moved and the addresses still
/// name the slots (`Heap::bump_version`); an in-place overwrite changes the
/// bits read through them. `iter_slot` 0 = no proof. The memos above re-read
/// both slots through the maps on every check: an eighth of collections.ts.
#[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
#[derive(Clone, Copy, Default)]
pub(crate) struct ArrayIterWitness {
    pub(crate) holder_ver: u32,
    pub(crate) proto_ver: u32,
    pub(crate) chain: [(u32, u32); 3],
    pub(crate) chain_len: u8,
    pub(crate) iter_slot: usize,
    pub(crate) iter_bits: u64,
    pub(crate) next_slot: usize,
    pub(crate) next_bits: u64,
}

env_off_switch! {
    /// `ZIPP_NO_ARRAY_ITER_WITNESS=1` checks Array iteration through the memos
    /// alone again, without [`ArrayIterWitness`].
    #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
    #[inline]
    fn array_iter_witness_enabled() = "ZIPP_NO_ARRAY_ITER_WITNESS"
}

env_off_switch! {
    /// Copy a spread onto a nonempty literal one property at a time.
    #[cfg(not(feature = "safe-sandbox"))]
    fn spread_append_enabled() = "ZIPP_NO_SPREAD_APPEND"
}

/// Where a fill takes its pairs from, and how many places it has.
#[cfg(not(feature = "safe-sandbox"))]
enum PairSrc {
    Array(usize),
    /// A Map, whose deleted entries keep a hole for a key.
    Map(usize),
    No,
}

/// How many elements a pattern of `count` (`Instr::IterToArray`) reads one by
/// one: all of them, or those ahead of a `...rest`.
fn pattern_elements(count: u32) -> usize {
    if has_rest(count) { (u32::MAX - count) as usize } else { count as usize }
}

/// Whether a pattern of `count` ends in a `...rest`.
fn has_rest(count: u32) -> bool {
    count > i32::MAX as u32
}

impl<'p> Vm<'p> {
    /// `Object.assign(target, ...sources)`: copy each source's own enumerable
    /// keys (object keys, or an array's index strings) onto `target`; returns
    /// `target`. Primitive (incl. null/undefined) sources contribute nothing.
    /// `{ ...src }` into `target`, the object literal under construction:
    /// CopyDataProperties — each own enumerable property of `src`, in
    /// [[OwnPropertyKeys]] order, its value read by [[Get]] (a getter runs, a
    /// Proxy's traps fire) — with every value CREATED on the target as an own
    /// data property (CreateDataPropertyOrThrow). It used to go through
    /// `Object.assign`, whose [[Set]] let an inherited setter or read-only
    /// property intercept the copy, and an own `"__proto__"` key of the
    /// source (a `JSON.parse` result) replace the result's prototype.
    ///
    /// A plain source whose properties are all default data, onto an empty
    /// literal, is copied whole (`ObjMap::spread_copy`).
    pub(crate) fn object_spread(&mut self, target: Value, src: Value) -> Result<(), Thrown> {
        if src.is_nullish() {
            return Ok(());
        }
        let ti = target.heap_index();
        if src.is_heap() && src.heap_index() != ti {
            let si = src.heap_index();
            // Fetch both slots while the namespace and receiver guards run.
            #[cfg(all(any(target_arch = "x86_64", target_arch = "aarch64"), not(feature = "safe-sandbox")))]
            if crate::heap::small_spread_enabled() {
                self.heap.prefetch_slot(si);
                self.heap.prefetch_slot(ti);
            }
            let plain_src = !(si == self.global_this && self.global_this != 0)
                && (self.module_namespaces.is_empty() || !self.module_namespaces.contains_key(&si))
                && (self.deferred_ns_state.is_empty() || !self.deferred_ns_state.contains_key(&si));
            if plain_src {
                #[cfg(not(feature = "safe-sandbox"))]
                if self.ic_obj_ok(ti) {
                    let cache = &self.init_prop_cache;
                    let plans = &self.shape_key_plans;
                    if self.heap.spread_copy_into_plain(ti, si, |mut shape, keys| {
                        if !spread_append_enabled() || !crate::bytecode::plan_borrow_enabled() {
                            return None;
                        }
                        // Probe the entire chain before copying. Each hit adds one
                        // absent key to the current shape. The heap's final
                        // suffix rejects any hash collision in the chain, including
                        // a source key that should overwrite an existing property.
                        for key in keys {
                            let slot = crate::vm::helpers_misc::init_prop_cache_slot(shape, key);
                            let (before, after) = cache[slot];
                            if before != shape || after == crate::shape::DICT {
                                return None;
                            }
                            shape = after;
                        }
                        let plan = plans.get(shape as usize)?.as_ref()?;
                        // SAFETY: the VM's shape plans outlive its heap maps.
                        Some((shape, unsafe { crate::bytecode::PlanHandle::borrowed(plan) }))
                    }) {
                        return Ok(());
                    }
                }
                let copy = match (self.heap.get(si), self.heap.get(ti)) {
                    (HeapObj::Object(sm), HeapObj::Object(tm))
                        if !sm.is_ctor
                            && tm.is_empty()
                            && tm.extensible
                            && tm.class.is_none()
                            && !tm.class_proto =>
                    {
                        sm.spread_copy()
                    }
                    _ => None,
                };
                if let Some(copy) = copy {
                    self.charge_native_work(copy.vals_slice().len() as u64 * 16)?;
                    for &v in copy.vals_slice() {
                        if v.is_heap() {
                            self.heap.write_barrier_val(ti, v);
                        }
                    }
                    if let HeapObj::Object(tm) = self.heap.get_mut(ti) {
                        tm.assign_spread_copy(copy);
                    }
                    self.heap.bump_version(ti);
                    if self.ic_obj_ok(ti) {
                        self.heap.refresh_mirror(ti);
                    }
                    return Ok(());
                }
                // Fast direct copy for a NON-empty plain target (`{ a: 1, ...src }`,
                // `{ ...a, ...b }`): avoids `object_own_keys` (HeapObj::Array +
                // HeapObj::Str per key), `get_prop`, and temporary `ObjMap`.
                let direct = match (self.heap.get(si), self.heap.get(ti)) {
                    (HeapObj::Object(sm), HeapObj::Object(tm))
                        if tm.extensible
                            && tm.class.is_none()
                            && !tm.class_proto
                            && !tm.is_ctor =>
                    {
                        sm.direct_spread_snapshot()
                    }
                    _ => crate::heap::DirectSpread::Slow,
                };
                match direct {
                    crate::heap::DirectSpread::Empty => return Ok(()),
                    crate::heap::DirectSpread::Planned { all, vals, len, skip } => {
                        let keys = all.keys();
                        for i in (0..len).filter(|i| skip >> i & 1 == 0) {
                            self.init_data_prop_static_object(ti, keys[i].as_str(), vals[i]);
                        }
                        return Ok(());
                    }
                    crate::heap::DirectSpread::Owned { keys, vals, len, skip } => {
                        for i in (0..len).filter(|i| skip >> i & 1 == 0) {
                            self.init_data_prop_static_object(ti, keys[i].as_str(), vals[i]);
                        }
                        return Ok(());
                    }
                    crate::heap::DirectSpread::Slow => {}
                }
            }
        }
        // Everything else: the general CopyDataProperties (getters, proxies,
        // strings, arrays, symbols, index order), then each property defined.
        let m = self.with_host_roots(&[target], |vm| vm.copy_data_properties_rest(src, &[]))?;
        let n = m.live_len();
        for i in m.slots() {
            let v = m.val_at(i);
            if v.is_heap() {
                self.heap.write_barrier_val(ti, v);
            }
            if let HeapObj::Object(tm) = self.heap.get_mut(ti) {
                tm.define(m.key_at(i), v, crate::heap::PropAttr::data());
            }
        }
        if n > 0 {
            self.heap.bump_version(ti);
        }
        Ok(())
    }

    pub(crate) fn object_assign(&mut self, args: &[Value]) -> Result<Value, Thrown> {
        let arg0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        // target = ToObject(arg0): a primitive boxes (so `Object.assign("x")`
        // returns a String wrapper), null/undefined throw.
        self.require_object_coercible(arg0)?;
        let target = self.to_object(arg0)?;
        if let Some(r) = self.native_callee_realm {
            self.realm_box_proto(target, r);
        }
        // `target` can be a fresh wrapper (`Object.assign(1, src)`) and the
        // sources can be Values a caller holds only in Rust (an apply argument
        // list): keep them all traced while getters and traps run below.
        self.with_host_roots(&args[1..], |vm| {
            vm.push_host_root(target);
            vm.object_assign_into(target, &args[1..])
        })
    }

    /// The per-source loop of [`Vm::object_assign`]. Each property is written
    /// to `target` as soon as it is read — Object.assign step 3.a.iii.2 does
    /// Get then Set per key — so a getter-produced value is reachable from the
    /// (rooted) target before the next getter or trap can allocate.
    fn object_assign_into(&mut self, target: Value, sources: &[Value]) -> Result<Value, Thrown> {
        let tidx = target.heap_index();
        // A heap slot's KIND never changes under a rooted value, so the String
        // wrapper's read-only index/length rule is decided once, not per key.
        let string_target = matches!(self.heap.get(tidx), HeapObj::Boxed { kind: 0, .. });
        let mut added_any = false;
        for &src in sources {
            if !src.is_heap() {
                continue;
            }
            // A string source spreads as index→1-UNIT string, like an array —
            // the String exotic's own keys are unit positions; a surrogate half
            // is a REAL 1-unit lone-surrogate string.
            if let Some(n) = self.heap.str_units(src.heap_index()) {
                self.admit_keys(n)?;
            }
            let str_units: Option<Vec<u16>> = match self.heap.get(src.heap_index()) {
                HeapObj::Str(_) | HeapObj::Cons { .. } => Some(
                    crate::heap::wtf8_units_iter(
                        &self.heap.str_wtf8_cow(src.heap_index()).unwrap(),
                    )
                    .collect(),
                ),
                _ => None,
            };
            if let Some(units) = str_units {
                for (i, u) in units.into_iter().enumerate() {
                    self.instrument_drain_heap_check(i + 1)?;
                    let k = i.to_string();
                    let v = self.str_from_unit(u);
                    self.object_assign_set(target, tidx, string_target, &k, v)?;
                    added_any = true;
                }
                continue;
            }
            if !string_target && self.object_assign_plain(tidx, src.heap_index()) {
                added_any = true;
                continue;
            }
            // CopyDataProperties: ? from.[[OwnPropertyKeys]]() (integer, string,
            // THEN symbol — symbols INCLUDED), and per key ? [[GetOwnProperty]]
            // (skip absent / non-enumerable) then ? [[Get]]. object_own_keys +
            // proxy_gopd route through a Proxy's ownKeys/gopd traps and a getter
            // fires (its abrupt propagates), so a snapshot can't swallow them.
            let keys_v = self.object_own_keys(src)?;
            // The key Array keeps trap-made key strings (and the Symbols the
            // `@@` key spellings name) traced across the traps below.
            self.push_host_root(keys_v);
            let keys: Vec<Value> = match self.heap.get(keys_v.heap_index()) {
                HeapObj::Array(a) => a.clone(),
                _ => Vec::new(),
            };
            for k in keys {
                let ks = self.key_of(k);
                if !self.own_enumerable(src, &ks)? {
                    continue;
                }
                let v = self.get_member(src, &ks, src)?;
                self.object_assign_set(target, tidx, string_target, &ks, v)?;
                added_any = true;
            }
        }
        if added_any {
            self.heap.bump_version(tidx);
        }
        Ok(target)
    }

    /// One source of `Object.assign` that is a plain object holding only
    /// ordinary data properties (no symbol key, no accessor), into a plain
    /// extensible target: each Get is its slot and no Set can run code, so
    /// the copy is each key's Set made where it is — a store into the
    /// target's own writable data property, or the append of a key no level
    /// of the target's chain intercepts (`plain_add_chain_clear`). The order
    /// of those Sets is unobservable, and the target's index keys enumerate
    /// in index order whatever order they arrive in, so the source's slot
    /// order serves for its [[OwnPropertyKeys]] order; an empty target takes
    /// the source's whole store, as an object spread does. `false`, with
    /// nothing written, for
    /// anything else (a Proxy, a getter, a setter or a read-only property in
    /// the way, a class instance or prototype as the target, the global, a
    /// namespace, Object.prototype or Array.prototype): the general loop
    /// then performs it. The general path built every key's string, read a
    /// descriptor object for it and ran `set_prop`: a microsecond for
    /// `Object.assign({}, {a, b})`.
    fn object_assign_plain(&mut self, tidx: u32, sidx: u32) -> bool {
        if sidx == tidx
            || !assign_plain_enabled()
            || (tidx == self.global_this && self.global_this != 0)
            || self.is_indexed_proto_anchor(tidx)
            || !self.realm_global_objs.is_empty()
            || !self.deferred_ns_state.is_empty()
            || (!self.module_namespaces.is_empty()
                && (self.module_namespaces.contains_key(&tidx)
                    || self.module_namespaces.contains_key(&sidx)))
            || (!self.arr_props.is_empty() && self.arr_props.contains_key(&tidx))
        {
            return false;
        }
        let (HeapObj::Object(sm), HeapObj::Object(tm)) = (self.heap.get(sidx), self.heap.get(tidx)) else {
            return false;
        };
        if sm.is_ctor
            || !sm.no_accessors()
            || !tm.extensible
            || tm.class.is_some()
            || tm.class_proto
            || tm.is_ctor
            || sm.keys_iter().any(|k| k.starts_with("@@") || k == "__proto__")
        {
            return false;
        }
        // Into an ordinary object of default data properties whose prototype
        // is %Object.prototype%, with no setter and nothing read-only there
        // but `__proto__` (the version `plain_add_chain_clear` has recorded),
        // each Set is what an object spread does.
        if tm.attrs_all_data()
            && self.obj_proto != 0
            && self.proto_of.get_copied(tidx).is_none()
            && self.proto_of.get_copied(self.obj_proto).is_none()
            && self.plain_add_chain_clear(tidx, "")
            && self.heap.version_of(self.obj_proto) != u32::MAX
            && self.obj_proto_add_clear_ver.get() == self.heap.version_of(self.obj_proto)
        {
            return self.object_spread(Value::heap(tidx), Value::heap(sidx)).is_ok();
        }
        if !sm.attrs_all_data() {
            return false;
        }
        // Every key's Set must be an own store or an ordinary append.
        let target_empty = tm.is_empty();
        let sets_plain = sm.keys_iter().all(|k| {
            self.plain_add_chain_clear(tidx, k)
                && (target_empty
                    || match tm.pos(k) {
                        Some(i) => {
                            let a = tm.attr_at(i);
                            !a.accessor && a.writable && !tm.val_at(i).is_uninitialized()
                        }
                        None => true,
                    })
        });
        if !sets_plain {
            return false;
        }
        // (A spent budget is terminal: the next instruction reports it.)
        let n = match self.heap.get(sidx) {
            HeapObj::Object(sm) => sm.live_len(),
            _ => 0,
        };
        let _ = self.charge_native_work(n as u64 * 16);
        if target_empty {
            let copy = match self.heap.get(sidx) {
                HeapObj::Object(sm) => sm.spread_copy(),
                _ => None,
            };
            if let Some(copy) = copy {
                for &v in copy.vals_slice() {
                    if v.is_heap() {
                        self.heap.write_barrier_val(tidx, v);
                    }
                }
                if let HeapObj::Object(tm) = self.heap.get_mut(tidx) {
                    tm.assign_spread_copy(copy);
                }
                return true;
            }
        }
        let (keys, vals): (Vec<String>, Vec<Value>) = match self.heap.get(sidx) {
            HeapObj::Object(sm) => sm.iter().map(|(k, v, _)| (k.to_owned(), v)).unzip(),
            _ => return false,
        };
        for (k, v) in keys.into_iter().zip(vals) {
            if v.is_heap() {
                self.heap.write_barrier_val(tidx, v);
            }
            if let HeapObj::Object(tm) = self.heap.get_mut(tidx) {
                match tm.pos(&k) {
                    Some(i) => tm.set_val_at(i, v),
                    None => tm.push_data(k, v),
                }
            }
        }
        true
    }

    /// Set(to, key, value, true) — STRICT, per CopyDataProperties: a setter is
    /// invoked (and a throwing setter propagates), and a write rejected by the
    /// target's descriptor (non-writable data, setter-less accessor) or a
    /// frozen / sealed / non-extensible target throws a TypeError rather than
    /// silently no-op'ing.
    #[inline]
    fn object_assign_set(
        &mut self,
        target: Value,
        tidx: u32,
        string_target: bool,
        k: &str,
        v: Value,
    ) -> Result<(), Thrown> {
        if string_target {
            if let HeapObj::Boxed { kind: 0, value } = self.heap.get(tidx) {
                // A String wrapper's canonical index properties (and "length")
                // are read-only.
                let slen = self.heap_str_units(value.heap_index());
                let readonly = k == "length"
                    || k.parse::<usize>()
                        .ok()
                        .filter(|n| n.to_string() == k)
                        .map_or(false, |n| n < slen);
                if readonly {
                    return Err(Thrown::join3("TypeError: Cannot assign to read-only property '", &*k, "' of a String"));
                }
            }
        }
        self.set_prop(target, k, v, true)?;
        Ok(())
    }

    /// Whether `src` has its own property `key` and it is enumerable, as
    /// [[GetOwnProperty]] tells (a Proxy's trap runs). An ordinary object's
    /// slot tells it with no descriptor object made.
    fn own_enumerable(&mut self, src: Value, key: &str) -> Result<bool, Thrown> {
        let si = src.heap_index();
        if let HeapObj::Object(m) = self.heap.get(si) {
            if !m.is_ctor
                && !(si == self.global_this && self.global_this != 0)
                && self.realm_global_objs.is_empty()
                && self.deferred_ns_state.is_empty()
                && !self.module_namespaces.contains_key(&si)
            {
                return Ok(self.rest_key_still_enumerable(src, key));
            }
        }
        let desc = match self.proxy_gopd(src, key)? {
            Some(d) => d,
            None => self.object_get_own_property_descriptor(src, key),
        };
        if desc.is_undefined() {
            return Ok(false);
        }
        let en = self.get_prop(desc, "enumerable")?;
        Ok(self.truthy(en))
    }

    /// CopyDataProperties for an object REST pattern (`{a, ...rest} = src`):
    /// trap-aware like `object_assign` (ownKeys → per-key [[GetOwnProperty]]
    /// → enumerable → [[Get]]), but skipping the destructured sibling keys
    /// WITHOUT calling gopd/get on them, collecting into a fresh map.
    ///
    /// The map is off-heap until the caller allocates it (with no safe point
    /// in between), so every value read into it stays parked on the host-root
    /// stack while the later getters and traps run.
    pub(crate) fn copy_data_properties_rest(
        &mut self,
        src: Value,
        excluded: &[String],
    ) -> Result<ObjMap, Thrown> {
        self.with_host_roots(&[src], |vm| vm.copy_data_properties_rest_inner(src, excluded))
    }

    fn copy_data_properties_rest_inner(
        &mut self,
        src: Value,
        excluded: &[String],
    ) -> Result<ObjMap, Thrown> {
        let mut m = ObjMap::new();
        if !src.is_heap() {
            return Ok(m);
        }
        // A string source spreads as index → 1-UNIT string (unit-position keys;
        // a surrogate half is a REAL 1-unit lone-surrogate string).
        if matches!(
            self.heap.get(src.heap_index()),
            HeapObj::Str(_) | HeapObj::Cons { .. }
        ) {
            self.admit_keys(self.heap_str_units(src.heap_index()))?;
            let units: Vec<u16> =
                crate::heap::wtf8_units_iter(&self.heap.str_wtf8_cow(src.heap_index()).unwrap())
                    .collect();
            for (i, u) in units.into_iter().enumerate() {
                let k = i.to_string();
                if excluded.iter().any(|e| *e == k) {
                    continue;
                }
                let v = self.str_from_unit(u);
                m.set(&k, v);
            }
            return Ok(m);
        }
        let keys_v = self.object_own_keys(src)?;
        self.push_host_root(keys_v);
        let keys: Vec<Value> = match self.heap.get(keys_v.heap_index()) {
            HeapObj::Array(a) => a.clone(),
            _ => Vec::new(),
        };
        for k in keys {
            let ks = self.key_of(k);
            if excluded.iter().any(|e| *e == ks) || !self.own_enumerable(src, &ks)? {
                continue;
            }
            let v = self.get_member(src, &ks, src)?;
            self.push_host_root(v);
            m.set(&ks, v);
        }
        Ok(m)
    }

    /// The ordinary-object arm of `ObjectRest`/`ObjectRestDyn`: Get each
    /// already-filtered own enumerable key (a getter's VALUE is copied, not
    /// the accessor, and a throw propagates) into an off-heap map. Values stay
    /// parked on the host-root stack until the caller's allocation, because a
    /// later getter can collect. CopyDataProperties re-reads each key's own
    /// descriptor at copy time, so a key an earlier getter deleted or made
    /// non-enumerable is skipped.
    pub(crate) fn object_rest_plain(
        &mut self,
        src: Value,
        keys: Vec<String>,
    ) -> Result<ObjMap, Thrown> {
        self.with_host_roots(&[src], |vm| {
            let mut m = ObjMap::new();
            for k in keys {
                if !vm.rest_key_still_enumerable(src, &k) {
                    continue;
                }
                let v = vm.get_prop(src, &k)?;
                vm.push_host_root(v);
                m.set(&k, v);
            }
            Ok(m)
        })
    }

    /// `Array.from(src[, mapFn])`: build an array from an array, a string's
    /// chars, or an array-like (`{length, 0:…}`), applying `mapFn(value, index)`
    /// when it is a function.
    /// Materialize a value's iteration elements: an array or set → its items, a
    /// string → its chars (as 1-char strings), a map → fresh `[key, value]` entry
    /// arrays. Throws a TypeError for a non-iterable. Allocations happen after the
    /// heap borrow is released (two phases).
    /// Whether `v` is a user-callable value (function or closure).
    /// A built-in constructor object invoked WITHOUT `new` — e.g. passed as a
    /// `map`/`filter` callback or called via `.call`/`.apply`. String/Number/
    /// Boolean coerce their argument to a primitive (matching the compiler's
    /// lowered direct-call form); every other core constructor constructs.
    pub(crate) fn call_ctor_as_function(
        &mut self,
        callee: Value,
        args: &[Value],
    ) -> Result<Value, Thrown> {
        // The dynamic-function constructors called WITHOUT `new` behave exactly
        // like `new <Ctor>(...)` — both compile and return a fresh function.
        let ci = callee.heap_index();
        if ci == self.function_ctor && self.function_ctor != 0 {
            return self.build_function(args);
        }
        if ci == self.gen_fn_ctor && self.gen_fn_ctor != 0 {
            return self.build_function_kind(args, 1);
        }
        if ci == self.async_fn_ctor && self.async_fn_ctor != 0 {
            return self.build_function_kind(args, 2);
        }
        if ci == self.asyncgen_fn_ctor && self.asyncgen_fn_ctor != 0 {
            return self.build_function_kind(args, 3);
        }
        if ci == self.suppressederror_ctor && self.suppressederror_ctor != 0 {
            return self.build_suppressed_error(args);
        }
        // `Symbol(desc)` / `BigInt(x)` reached as VALUES (a callback, `.call`, a
        // bound target — the direct forms are compile-lowered to MakeSymbol /
        // BigIntFrom): both call, neither constructs.
        if ci == self.symbol_ctor && self.symbol_ctor != 0 {
            let d = match args.first().copied() {
                None => Value::UNDEFINED,
                Some(v) if v == Value::UNDEFINED => Value::UNDEFINED,
                Some(v) => self.to_str_value(v)?,
            };
            return Ok(self.make_symbol(d));
        }
        if ci == self.bigint_ctor && self.bigint_ctor != 0 {
            let n = self.bigint_from(args.first().copied().unwrap_or(Value::UNDEFINED))?;
            return Ok(self.make_bigint_val(n));
        }
        // `RegExp(pattern)` WITHOUT `new` (22.2.4.1 steps 2-3): when
        // IsRegExp(pattern) holds and flags is undefined, `pattern.constructor`
        // SameValue the active function returns `pattern` itself. The direct
        // `RegExp(x)` form used to be compile-lowered to `NewRegExp` with
        // `is_construct: false`, which carries this step; since the lowering
        // routes it through the plain call, the step lives here as well.
        // (IsRegExp — a Get of `@@match` — precedes the `constructor` Get, as
        // the spec orders them; `test262/built-ins/RegExp/S15.10.3.1_A1_T*`.)
        // The build reuses that one IsRegExp answer: newTarget is RegExp
        // itself, whose `prototype` is non-writable, so constructing would only
        // repeat the `@@match` Get (kangax compat-table "Proxy, internal 'get'
        // calls: RegExp constructor").
        if ci == self.regexp_ctor && self.regexp_ctor != 0 {
            let pattern = args.first().copied().unwrap_or(Value::UNDEFINED);
            let flags = args.get(1).copied().unwrap_or(Value::UNDEFINED);
            let pattern_is_regexp = self.is_regexp(pattern)?;
            if pattern_is_regexp && flags == Value::UNDEFINED {
                let c = self.get_prop(pattern, "constructor")?;
                if self.same_value(c, callee) {
                    return Ok(pattern);
                }
            }
            return self.regexp_after_match(pattern, flags, pattern_is_regexp, None);
        }
        let proto = match self.heap.get(callee.heap_index()) {
            HeapObj::Object(m) => m
                .get("prototype")
                .filter(|p| p.is_heap())
                .map(|p| p.heap_index()),
            _ => None,
        };
        let a0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        if let Some(p) = proto {
            if p == self.str_proto && self.str_proto != 0 {
                return if args.is_empty() {
                    Ok(self.alloc_str(String::new()))
                } else if a0.is_heap()
                    && matches!(self.heap.get(a0.heap_index()), HeapObj::Symbol { .. })
                {
                    // String(symbol) yields its "Symbol(desc)" text, not a TypeError.
                    self.symbol_descriptive_value(a0)
                } else {
                    // The string VALUE, as the direct `String(x)` form gives it:
                    // `['\uD800'].map(String)` keeps the surrogate.
                    self.to_str_value(a0)
                };
            }
            if p == self.num_proto && self.num_proto != 0 {
                let n = if args.is_empty() {
                    0.0
                } else {
                    self.to_number_coerce(a0)?
                };
                return Ok(Value::num(n));
            }
            if p == self.bool_proto && self.bool_proto != 0 {
                return Ok(Value::bool(!args.is_empty() && self.truthy(a0)));
            }
            if p == self.date_proto && self.date_proto != 0 {
                // Date() as a function ignores its args and returns the string
                // form of the current time.
                let now = self.construct(callee, &[])?;
                let s = self.to_js_string(now)?;
                return Ok(self.alloc_str(s));
            }
            // Array/Object/RegExp construct identically when called as a plain
            // function: `Array(1,2)`===`new Array(1,2)`, `Object(x)`===ToObject(x),
            // `RegExp(p,f)`===`new RegExp(p,f)`. (String/Number/Boolean above
            // return PRIMITIVES, not wrappers, so they stay special-cased.)
            if (p == self.arr_proto && self.arr_proto != 0)
                || (p == self.obj_proto && self.obj_proto != 0)
                || (p == self.regexp_proto && self.regexp_proto != 0)
            {
                return self.construct(callee, args);
            }
        }
        // The error constructors also construct when called without `new`
        // (`TypeError(msg)` === `new TypeError(msg)`).
        if self.error_ctors.iter().any(|&c| c == ci && c != 0) {
            return self.construct(callee, args);
        }
        // Other core constructors (Map/Set/Promise/Temporal/…) require `new`;
        // calling them as a function is a TypeError. (Legacy call-without-new
        // forms like Array()/Object()/Error() are compiler-lowered elsewhere and
        // never reach here.)
        let name = match self.heap.get(callee.heap_index()) {
            HeapObj::Object(m) => m
                .get("name")
                .and_then(|n| self.heap.str_cow(n.heap_index()).map(|s| s.into_owned()))
                .unwrap_or_default(),
            _ => String::new(),
        };
        Err(Thrown::join3("TypeError: constructor ", &*name, " requires 'new'"))
    }

    /// GetWrappedValue: a primitive crosses the realm boundary as-is, a
    /// callable crosses as a FRESH WrappedFunction (no identity or property
    /// sharing), anything else is a TypeError.
    pub(crate) fn wrap_realm_value(&mut self, v: Value) -> Result<Value, Thrown> {
        if !v.is_heap() {
            return Ok(v);
        }
        if matches!(
            self.heap.get(v.heap_index()),
            HeapObj::Str(_)
                | HeapObj::Cons { .. }
                | HeapObj::Symbol { .. }
                | HeapObj::BigInt(_)
                | HeapObj::BigIntBig(_)
        ) {
            return Ok(v);
        }
        if self.is_callable(v) {
            return self.wrapped_function_create(v);
        }
        Err(Thrown::from_static(
            "TypeError: value crossing the ShadowRealm boundary is not a primitive or callable",
        ))
    }

    /// WrappedFunctionCreate + CopyNameAndLength: snapshot the target's
    /// `length` (own-property check, then Get; only a Number counts) and
    /// `name` (Get; only a String counts) — ANY abrupt completion during the
    /// copy (revoked-proxy HasProperty, throwing getter) is a TypeError. The
    /// wrapper's prototype is the caller realm's %Function.prototype%.
    pub(crate) fn wrapped_function_create(&mut self, target: Value) -> Result<Value, Thrown> {
        // `target` lives only in this Rust frame while the CopyNameAndLength
        // Gets below may run USER GETTERS (arbitrary allocating JS): suspend
        // GC for the whole create so it cannot be collected mid-flight.
        let _gc = self.gc_lock_guard();
        // ANY abrupt completion (throwing getter, revoked-proxy probe) maps to
        // a caller-realm TypeError — incl. dropping the realm-side pending
        // error OBJECT, which must not cross the boundary.
        macro_rules! copy_step {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(_) => {
                        self.pending_throw.take();
                        return Err(Thrown::from_static(
                            "TypeError: WrappedFunction: copying target name/length failed",
                        ));
                    }
                }
            };
        }
        let mut length = 0.0;
        let has_len = copy_step!(self.has_own_property_dyn(target, "length"));
        if has_len {
            let lv = copy_step!(self.get_prop(target, "length"));
            if lv.is_number() {
                let n = lv.as_f64();
                // max(ToIntegerOrInfinity(targetLen), 0); +Inf stays.
                length = if n.is_nan() { 0.0 } else { n.trunc().max(0.0) };
            }
        }
        let nv = copy_step!(self.get_prop(target, "name"));
        let name = if nv.is_heap() && self.heap.is_str_like(nv.heap_index()) {
            self.display(nv)
        } else {
            String::new()
        };
        let idx = self.heap.alloc(HeapObj::Wrapped {
            target,
            name,
            length,
        });
        // The wrapper is created in the CALLER realm — the realm of the
        // `evaluate` function running now (a realm copy wraps with ITS realm's
        // %Function.prototype%; the main realm's is the identity).
        let home = self.native_home(self.fn_proto);
        self.proto_of.insert(idx, Value::heap(home));
        if let Some(r) = self.native_callee_realm {
            self.obj_realm.insert(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_OBJ_REALM, idx, r);
        }
        Ok(Value::heap(idx))
    }

    #[inline]
    pub(crate) fn is_callable(&self, v: Value) -> bool {
        #[cfg(feature = "jit")]
        if crate::vm::array_cb_fast_path_enabled()
            && v.is_heap()
            && self.heap.hot_mirror_of(v.heap_index()).fid < crate::heap::FID_MIRROR_FUNC_MAX
        {
            return true;
        }
        if !v.is_heap() {
            return false;
        }
        // An [[IsHTMLDDA]] exotic (`document.all`) is callable (returns undefined).
        if self.is_htmldda_index(v.heap_index()) {
            return true;
        }
        match self.heap.get(v.heap_index()) {
            HeapObj::Func(_)
            | HeapObj::Closure { .. }
            | HeapObj::Bound { .. }
            | HeapObj::Wrapped { .. }
            | HeapObj::Native(_)
            | HeapObj::NativeClosure { .. } => true,
            // The native resolve/reject functions (new Promise executor args,
            // capability functions) and combinator elements are functions.
            HeapObj::BoundResolver { .. } | HeapObj::CombinatorResolver { .. } => true,
            // A class constructor IS callable (typeof is "function"): it can be
            // bound (`C.bind()`) and passed where a function is expected. Calling
            // one without `new` still throws (the Call op / call_value route a
            // Class to resolve_callable, which rejects it) — per spec that throw
            // is "class constructor cannot be invoked without 'new'".
            HeapObj::Class(_) => true,
            // A built-in constructor object (String/Number/Array/…) is callable
            // (typeof is "function"); so is %Function.prototype% itself (a
            // built-in function that accepts any args and returns undefined).
            HeapObj::Object(m) => {
                m.is_ctor || (self.fn_proto != 0 && v.heap_index() == self.fn_proto)
            }
            // A Proxy is callable iff its target was — the [[Call]] slot is
            // fixed at creation, and REVOCATION does not change callability.
            HeapObj::Proxy { callable, .. } => *callable,
            _ => false,
        }
    }

    /// `obj.hasOwnProperty(key)` — own data/accessor property, array index/length,
    /// or string index/length.
    /// `hasOwnProperty` for an ARRAY receiver with a NUMERIC key, answered
    /// without ever spelling the index. `None` means "not this shape — use the
    /// general path".
    ///
    /// The general path is `to_property_key` (which allocates a `String` for
    /// the index) followed by `has_own_property` (which parses it straight
    /// back), and that round trip IS the cost of the probe: a
    /// `hasOwn.call(a, i)` loop over a 1000-element array measured 204ms
    /// against node's 16ms, while `i in a` over the same array — which never
    /// spells the key — was 17ms.
    ///
    /// Mirrors the `HeapObj::Array` arm of `has_own_property` exactly: a hole is
    /// an absent element, and the `arr_props` side table can still carry an
    /// index the dense storage does not.
    pub(crate) fn has_own_index_fast(&self, obj: Value, key: Value) -> Option<bool> {
        if !obj.is_heap() {
            return None;
        }
        let idx = obj.heap_index();
        let items = match self.heap.get(idx) {
            HeapObj::Array(items) => items,
            // A plain object's own index key, found by number.
            HeapObj::Object(_) => {
                let i = crate::vm::array_index(key)?;
                return self.plain_index_key_has(idx, i, true);
            }
            _ => return None,
        };
        // A non-integral or negative key spells something `has_own_property`'s
        // `parse::<usize>()` would reject; leave those to the general path
        // rather than duplicate the rejection.
        let i = crate::vm::array_index(key)?;
        if i < items.len() && !items[i].is_hole() {
            return Some(true);
        }
        match self.arr_props.get(&idx) {
            Some(m) => {
                let mut buf = [0u8; 20];
                Some(m.pos(crate::heap::index_key(&mut buf, i)).is_some())
            }
            None => Some(false),
        }
    }

    /// [`Self::has_own_property`] for an ordinary object and a flat string
    /// key, with the key's bytes read in place: `obj.hasOwnProperty("a")`
    /// built the key's text as a `String` (and freed it) on every call, most
    /// of the call's cost. `None` for anything else (a symbol or rope key, an
    /// escaped `@@` spelling, the global object, %Array.prototype% with its
    /// exotic own `length`, a module namespace, whose uninitialized binding
    /// must throw, an exotic receiver).
    pub(crate) fn has_own_str_fast(&self, obj: Value, key: Value) -> Option<bool> {
        if !obj.is_heap() || !key.is_heap() {
            return None;
        }
        let idx = obj.heap_index();
        if idx == self.arr_proto
            || (idx == self.global_this && self.global_this != 0)
            || (!self.module_namespaces.is_empty() && self.module_namespaces.contains_key(&idx))
            || !self.deferred_ns_state.is_empty()
        {
            return None;
        }
        let HeapObj::Object(m) = self.heap.get(idx) else {
            return None;
        };
        // A flat string's own record says whether it is well-formed, which
        // is what viewing it as `&str` needs; validating its bytes again was
        // a tenth of the call.
        let HeapObj::Str(js) = self.heap.get(key.heap_index()) else {
            return None;
        };
        if !js.is_wellformed() || js.as_bytes().starts_with(b"@@") {
            return None;
        }
        Some(self.own_pos(m, js.as_str_wf()).is_some())
    }

    pub(crate) fn has_own_property(&self, obj: Value, key: &str) -> bool {
        // (Real private fields live in the side table and are invisible here;
        // a PUBLIC computed "#..." string key is an ordinary reflectable prop.)
        if !obj.is_heap() {
            return false;
        }
        // %Array.prototype%'s exotic own length.
        if key == "length" && self.arr_proto != 0 && obj.heap_index() == self.arr_proto {
            return true;
        }
        match self.heap.get(obj.heap_index()) {
            HeapObj::Object(m) => {
                m.pos(key).is_some()
                    // globalThis own properties are the reserved global bindings.
                    || (obj.heap_index() == self.global_this
                        && self.global_this != 0
                        && self.global_by_name(key).is_some())
            }
            HeapObj::Array(items) => {
                // An ARGUMENTS object's `length` is an ordinary (deletable)
                // arr_props prop — covered by the arr_props clause below.
                (key == "length" && !self.arguments_objs.contains_key(&obj.heap_index()))
                    // A hole is an absent element — not an own property.
                    || // A canonical index only: `"02"` parses to 2 but is an ordinary
                    // string key, and no element answers it.
                    canonical_index_str(key).is_some_and(|i| i < items.len() && !items[i].is_hole())
                    || self.arr_props.get(&obj.heap_index()).map_or(false, |m| m.pos(key).is_some())
                    || self.regexp_result_prop(obj.heap_index(), key).is_some()
            }
            HeapObj::Str(s) => {
                key == "length" || canonical_index_str(key).is_some_and(|i| i < s.units())
            }
            HeapObj::Cons { len, .. } => {
                key == "length" || canonical_index_str(key).is_some_and(|i| i < *len)
            }
            // A class value: own statics (data + `static get`/`set`) + name/length
            // + the synthesized `prototype` (a class always has one).
            HeapObj::Class(c) => {
                // Private STATICS live textually in the statics map but are
                // not reflectable own properties.
                !is_private_key(key)
                    && (c.statics.pos(key).is_some()
                        || c.static_getters.iter().any(|(n, _)| n == key)
                        || c.static_setters.iter().any(|(n, _)| n == key)
                        || self.callable_has_intrinsic(obj, key)
                        || (key == "prototype" && self.callable_has_prototype(obj)))
            }
            // Functions/closures + the native resolve/reject + combinator element
            // functions: assigned own props (`fn.x`) + the synthesized name/length.
            HeapObj::Func(_)
            | HeapObj::Closure { .. }
            | HeapObj::Bound { .. }
            | HeapObj::Wrapped { .. }
            | HeapObj::Native(_)
            | HeapObj::NativeClosure { .. }
            | HeapObj::BoundResolver { .. }
            | HeapObj::CombinatorResolver { .. } => {
                self.fn_props.get(&obj.heap_index()).map_or(false, |m| m.pos(key).is_some())
                    || self.callable_has_intrinsic(obj, key)
                    || (key == "prototype" && self.callable_has_prototype(obj))
                    // A legacy sloppy function OWNS `caller`/`arguments`.
                    || self.fn_has_legacy_caller_prop(obj.heap_index(), key)
            }
            // An integer-indexed exotic object: a CanonicalNumericIndexString
            // is an own property exactly when it is a valid integer index (in
            // range of a live buffer: "-0", "1.5" and an index past the end
            // or on a detached buffer are not); every other key is an
            // ordinary named property in the side table.
            HeapObj::TypedArray { .. } => {
                if self.is_canonical_numeric_index(key) {
                    return self.ta_valid_index(obj.heap_index(), key).is_some();
                }
                self.arr_props
                    .get(&obj.heap_index())
                    .map_or(false, |m| m.pos(key).is_some())
            }
            // Exotic objects (boxed primitives, Date, Promise, RegExp, Weak*, …)
            // keep their named own props in the arr_props side table; a boxed String
            // also owns the wrapped string's chars + `length`.
            _ => {
                if self
                    .arr_props
                    .get(&obj.heap_index())
                    .map_or(false, |m| m.pos(key).is_some())
                {
                    return true;
                }
                // A RegExp owns `lastIndex` (a writable data property).
                if key == "lastIndex"
                    && matches!(self.heap.get(obj.heap_index()), HeapObj::RegExp(_))
                {
                    return true;
                }
                if let HeapObj::Boxed { kind: 0, value } = self.heap.get(obj.heap_index()) {
                    let clen = match self.heap.get(value.heap_index()) {
                        HeapObj::Str(s) => Some(s.units()),
                        HeapObj::Cons { len, .. } => Some(*len),
                        _ => None,
                    };
                    if let Some(n) = clen {
                        if key == "length" {
                            return true;
                        }
                        if let Ok(i) = key.parse::<usize>() {
                            if i.to_string() == key && i < n {
                                return true;
                            }
                        }
                    }
                }
                false
            }
        }
    }

    /// `[[GetOwnProperty]] is not undefined` honouring a Proxy — `Object.hasOwn` /
    /// `Object.prototype.hasOwnProperty` on a Proxy consult its
    /// `getOwnPropertyDescriptor` trap (or its target) rather than reporting `false`.
    /// Non-proxies fall back to the ordinary own-property check.
    pub(crate) fn has_own_property_dyn(&mut self, obj: Value, key: &str) -> Result<bool, Thrown> {
        self.defer_check(obj, key)?;
        // HasOwnProperty is [[GetOwnProperty]]-based: an uninitialized
        // namespace export throws (unlike the `in` operator's [[HasProperty]]).
        self.ns_tdz_check(obj, key)?;
        if obj.is_heap() {
            if let Some(desc) = self.proxy_gopd(obj, key)? {
                return Ok(desc != Value::UNDEFINED);
            }
        }
        Ok(self.has_own_property(obj, key))
    }

    /// `[[GetOwnProperty]](key).[[Enumerable]]` honouring a Proxy — the gopd trap
    /// is user JS, so the infallible `own_is_enumerable` (&self) can't reach it.
    /// A trap that reports the property absent (`undefined` descriptor) is `false`,
    /// not a deref of nothing.
    pub(crate) fn own_is_enumerable_dyn(&mut self, obj: Value, key: &str) -> Result<bool, Thrown> {
        if obj.is_heap() && self.proxy_parts(obj.heap_index()).is_some() {
            return Ok(match self.proxy_gopd(obj, key)? {
                Some(desc) if desc != Value::UNDEFINED => {
                    let e = self.get_prop(desc, "enumerable")?;
                    self.truthy(e)
                }
                _ => false,
            });
        }
        Ok(self.own_is_enumerable(obj, key))
    }

    /// `obj.propertyIsEnumerable(key)` — true if `key` is an own enumerable
    /// property. Array indices are enumerable; `length` is not.
    pub(crate) fn own_is_enumerable(&self, obj: Value, key: &str) -> bool {
        if !obj.is_heap() {
            return false;
        }
        match self.heap.get(obj.heap_index()) {
            HeapObj::Object(m) => {
                if let Some(i) = m.pos(key) {
                    m.attr_at(i).enumerable
                } else if obj.heap_index() == self.global_this && self.global_this != 0 {
                    // A slot-backed binding is as enumerable as the
                    // descriptor it presents: var/function declarations and
                    // implicit globals are, builtins and NaN/Infinity/
                    // undefined are not.
                    self.global_slot_binding_descriptor(key)
                        .is_some_and(|(_, a)| a.enumerable)
                } else {
                    false
                }
            }
            HeapObj::Array(items) => {
                key.parse::<usize>().map_or(false, |i| i < items.len())
                    || self
                        .arr_props
                        .get(&obj.heap_index())
                        .and_then(|m| m.pos(key).map(|i| m.attr_at(i).enumerable))
                        .unwrap_or(false)
                    || self.regexp_result_prop(obj.heap_index(), key).is_some()
            }
            // A TypedArray: a canonical in-bounds integer index is an own enumerable
            // element; a non-canonical defineProperty'd key lives in arr_props.
            HeapObj::TypedArray { .. } => {
                self.ta_valid_index(obj.heap_index(), key).is_some()
                    || self
                        .arr_props
                        .get(&obj.heap_index())
                        .and_then(|m| m.pos(key).map(|i| m.attr_at(i).enumerable))
                        .unwrap_or(false)
            }
            // A function's assigned own properties live in `fn_props`.
            HeapObj::Func(_)
            | HeapObj::Closure { .. }
            | HeapObj::Bound { .. }
            | HeapObj::Native(_)
            | HeapObj::NativeClosure { .. }
            | HeapObj::BoundResolver { .. }
            | HeapObj::CombinatorResolver { .. } => self
                .fn_props
                .get(&obj.heap_index())
                .and_then(|m| m.pos(key).map(|i| m.attr_at(i).enumerable))
                .unwrap_or(false),
            // A class's own (static) properties live in `ClassData.statics`.
            HeapObj::Class(c) => {
                !is_private_key(key)
                    && c.statics
                        .pos(key)
                        .map_or(false, |i| c.statics.attr_at(i).enumerable)
            }
            // A String wrapper's char indices are own ENUMERABLE props; `length` is
            // non-enumerable; an assigned own prop lives in the arr_props side table.
            // A raw string PRIMITIVE takes the same path — the callers ToObject it
            // first, and ToObject("s") is a String exotic object with those indices.
            HeapObj::Boxed { kind: 0, .. } | HeapObj::Str(_) | HeapObj::Cons { .. } => {
                if key == "length" {
                    false
                } else if self
                    .string_exotic_chars(obj)
                    .and_then(|(_, len)| canonical_index_str(key).map(|i| i < len))
                    .unwrap_or(false)
                {
                    true
                } else {
                    self.arr_props
                        .get(&obj.heap_index())
                        .and_then(|m| m.pos(key).map(|i| m.attr_at(i).enumerable))
                        .unwrap_or(false)
                }
            }
            _ => false,
        }
    }

    /// `proto.isPrototypeOf(obj)` — is `proto` anywhere in `obj`'s prototype chain?
    pub(crate) fn is_prototype_of(&mut self, proto: Value, obj: Value) -> bool {
        let mut cur = self.object_get_prototype_of(obj);
        for _ in 0..10_000 {
            if !cur.is_heap() {
                return false;
            }
            if cur == proto {
                return true;
            }
            cur = self.object_get_prototype_of(cur);
        }
        false
    }

    /// Resolve an iterable's iterator: a plain object with a `@@iterator` method
    /// (a custom iterable) yields `obj[@@iterator]()`; everything else (arrays,
    /// strings, Map/Set, generators) iterates directly and passes through.
    /// May a built-in iterable `v` be walked positionally (IterNext, spread,
    /// destructuring) instead of through its iterator? `m` is the `@@iterator`
    /// method GetIterator already read — once, as the spec reads it. True when
    /// the protocol would be unobservable: `m` is the kind's intrinsic default
    /// method, the matching %XIteratorPrototype%.next is the pristine native,
    /// and — when the consumer can stop early and IteratorClose (`closes`:
    /// for-of, destructuring; a spread always drains) — no `return` method is
    /// reachable from that prototype. Anything else takes the protocol.
    pub(crate) fn builtin_iter_pristine(&self, v: Value, m: Value, closes: bool) -> bool {
        if !v.is_heap() {
            return false;
        }
        let (default, slot) = match self.heap.get(v.heap_index()) {
            HeapObj::Array(_) if self.args_length_by_get(v.heap_index()) => return false,
            HeapObj::Array(_) => (self.default_array_iter, 0),
            HeapObj::TypedArray { .. } => (self.default_ta_iter, 0),
            HeapObj::Set(_) => (self.default_set_iter, 1),
            HeapObj::Map { .. } => (self.default_map_iter, 2),
            HeapObj::Str(_) | HeapObj::Cons { .. } | HeapObj::Boxed { kind: 0, .. } => {
                (self.default_string_iter, 3)
            }
            _ => return false,
        };
        if !m.is_heap() || m.bits() != default.bits() {
            return false;
        }
        self.iter_proto_pristine(slot, closes)
    }

    /// The prototype half of [`Vm::builtin_iter_pristine`] for memo slot
    /// `slot` (0 %ArrayIteratorPrototype%, 1 Set, 2 Map, 3 String): its `next`
    /// is the pristine native and, with `closes`, no `return` is reachable
    /// from it. Served from `iter_proto_memo` while every recorded heap
    /// version and the live `next` bits still match — a key add, delete,
    /// redefinition or prototype change bumps a version, and an in-place
    /// overwrite of `next` changes its bits — else re-proven and re-recorded.
    #[inline]
    fn iter_proto_pristine(&self, slot: usize, closes: bool) -> bool {
        let e = self.iter_proto_memo[slot].get();
        let hit = e.proto_ver != 0
            && e.proto_ver == self.heap.version_of(e.proto).wrapping_add(1)
            && matches!(self.heap.get(e.proto), HeapObj::Object(p)
                if p.val_get(e.next_slot as usize).is_some_and(|v| v.bits() == e.next_bits))
            && (!closes
                || (e.chain_len > 0
                    && e.chain[..e.chain_len as usize]
                        .iter()
                        .all(|&(i, ver)| self.heap.version_of(i) == ver)));
        hit || self.iter_proto_prove(slot, closes)
    }

    /// The memo miss of [`Vm::iter_proto_pristine`]: prove the slot's
    /// prototype from scratch and record the proof.
    #[cold]
    fn iter_proto_prove(&self, slot: usize, closes: bool) -> bool {
        let proto = [
            self.array_iter_proto,
            self.set_iter_proto,
            self.map_iter_proto,
            self.string_iter_proto,
        ][slot];
        // Every %XIteratorPrototype%.next is an ITER_NEXT native (one per
        // prototype, identical behaviour), so any of them counts as pristine.
        let next_slot = match self.heap.get(proto) {
            HeapObj::Object(p) => p.pos("next").filter(|&i| {
                let n = p.val_at(i);
                !p.attr_at(i).accessor
                    && n.is_heap()
                    && matches!(self.heap.get(n.heap_index()),
                        HeapObj::Native(id) if *id == crate::vm::native::ITER_NEXT)
            }),
            _ => None,
        };
        let Some(next_slot) = next_slot else {
            return false;
        };
        let mut proof = IterProtoProof {
            proto,
            proto_ver: self.heap.version_of(proto).wrapping_add(1),
            next_slot: next_slot as u32,
            next_bits: match self.heap.get(proto) {
                HeapObj::Object(p) => p.val_at(next_slot).bits(),
                _ => 0,
            },
            ..IterProtoProof::default()
        };
        let returnless = self.iter_proto_returnless(proto, &mut proof);
        self.iter_proto_memo[slot].set(proof);
        !closes || returnless
    }

    /// No `return` method is reachable from the built-in iterator prototype
    /// `proto`, so IteratorClose on its iterators is a no-op: neither it nor
    /// any object up its chain (%Iterator.prototype%, %Object.prototype%) has
    /// an own `return`. An exotic or class-linked object in the chain answers
    /// false — its lookup could be observable. A proof records the chain's
    /// ancestors and their heap versions in `proof`.
    fn iter_proto_returnless(&self, proto: u32, proof: &mut IterProtoProof) -> bool {
        let mut cur = proto;
        let mut chain = [(0u32, 0u32); 3];
        let mut len = 0usize;
        for depth in 0..=chain.len() {
            match self.heap.get(cur) {
                HeapObj::Object(m) if m.class.is_none() && !m.is_ctor => {
                    if m.pos("return").is_some() {
                        return false;
                    }
                }
                _ => return false,
            }
            if depth > 0 {
                chain[len] = (cur, self.heap.version_of(cur));
                len += 1;
            }
            cur = match self.proto_of.get_copied(cur) {
                Some(p) if p.is_heap() => p.heap_index(),
                Some(_) => break,
                None if cur == self.obj_proto => break,
                None => self.obj_proto,
            };
            if depth == chain.len() {
                // Deeper than any built-in chain: not worth proving.
                return false;
            }
        }
        proof.chain = chain;
        proof.chain_len = len as u8;
        true
    }

    /// Whether `proto`, a built-in iterator's [[Prototype]], is one of the
    /// four %XIteratorPrototype%s with its intrinsic `next` still in place: a
    /// `.next()` call on such an iterator is then exactly the `ITER_NEXT`
    /// native (`it.next()` resolves `next` through the prototype chain alone).
    pub(crate) fn builtin_iter_next_pristine(&self, proto: u32) -> bool {
        let slot = if proto == self.array_iter_proto {
            0
        } else if proto == self.set_iter_proto {
            1
        } else if proto == self.map_iter_proto {
            2
        } else if proto == self.string_iter_proto {
            3
        } else {
            return false;
        };
        proto != 0 && self.iter_proto_pristine(slot, false)
    }

    /// Whether `g.<name>()` (`next`, `return` or `throw`) on the generator
    /// `idx` resolves to %GeneratorPrototype%'s intrinsic: no own property of
    /// that name, and the first object on its chain that has one — the
    /// generator function's `prototype` object, then %GeneratorPrototype%
    /// itself — holds the matching native as a data property. A method call
    /// or a `for-of` step that runs the generator directly is only right
    /// then; a replaced `next` is called (Node calls it; this did not).
    /// `@@iterator` is the same question one level further up: inherited
    /// from %Iterator.prototype%, whose intrinsic returns its receiver.
    pub(crate) fn gen_method_pristine(&self, idx: u32, name: &str) -> bool {
        use crate::vm::native::{GEN_NEXT, GEN_RETURN, GEN_THROW, ITER_SELF};
        let id = match name {
            "next" => GEN_NEXT,
            "return" => GEN_RETURN,
            "throw" => GEN_THROW,
            "@@iterator" => ITER_SELF,
            _ => return false,
        };
        if !self.arr_props.is_empty()
            && self.arr_props.get(&idx).is_some_and(|m| m.pos(name).is_some())
        {
            return false;
        }
        let first = match self.proto_of.get_copied(idx) {
            Some(p) if p.is_heap() => p.heap_index(),
            Some(_) => return false,
            None => self.gen_proto,
        };
        // `next`, the per-step question, from the memo of its last proof:
        // the first prototype and the holder unchanged (versions) and the
        // holder's `next` still the same value (an in-place overwrite moves
        // no version).
        let memo_mask = if crate::vm::async_runtime::gen_fast_pipeline_enabled() {
            15
        } else {
            3
        };
        // `return`, which every loop left early asks, has a memo of its own.
        let (memo_cell, memoized) = match id {
            GEN_RETURN => (&self.gen_return_memo[first as usize & 3], true),
            _ => (&self.gen_next_memo[first as usize & memo_mask], id == GEN_NEXT),
        };
        let memo = memo_cell.get();
        if memoized
            && memo.first_ver != 0
            && memo.first == first
            && self.heap.version_of(first).wrapping_add(1) == memo.first_ver
            && self.heap.version_of(memo.holder) == memo.holder_ver
            && matches!(self.heap.get(memo.holder), HeapObj::Object(m)
                if m.val_get(memo.slot as usize).is_some_and(|v| v.bits() == memo.bits))
        {
            return true;
        }
        let mut cur = first;
        // The function's `prototype` object, %GeneratorPrototype%, and
        // %Iterator.prototype% at most; anything deeper is not the default
        // chain.
        for depth in 0..3 {
            let HeapObj::Object(m) = self.heap.get(cur) else {
                return false;
            };
            if m.is_ctor || m.class.is_some() {
                return false;
            }
            if let Some(i) = m.pos(name) {
                let v = m.val_at(i);
                let ok = !m.attr_at(i).accessor
                    && v.is_heap()
                    && matches!(self.heap.get(v.heap_index()), HeapObj::Native(n) if *n == id);
                // A proof made within two levels names everything it read.
                if ok && memoized && depth < 2 {
                    memo_cell.set(GenNextProof {
                        first,
                        first_ver: self.heap.version_of(first).wrapping_add(1),
                        holder: cur,
                        holder_ver: self.heap.version_of(cur),
                        slot: i as u32,
                        bits: v.bits(),
                    });
                }
                return ok;
            }
            cur = match self.proto_of.get_copied(cur) {
                Some(p) if p.is_heap() => p.heap_index(),
                _ => return false,
            };
        }
        false
    }

    /// `g.next` of the generator `idx`, where that is the intrinsic.
    pub(crate) fn gen_next_read(&self, idx: u32) -> Option<Value> {
        if !matches!(self.heap.get(idx), HeapObj::Generator(_))
            || !self.realm_global_objs.is_empty()
            || !self.gen_method_pristine(idx, "next")
        {
            return None;
        }
        // The proof left its memo, which names the value.
        let first = match self.proto_of.get_copied(idx) {
            Some(p) => p.heap_index(),
            None => self.gen_proto,
        };
        let memo_mask = if crate::vm::async_runtime::gen_fast_pipeline_enabled() { 15 } else { 3 };
        let memo = self.gen_next_memo[first as usize & memo_mask].get();
        (memo.first_ver != 0 && memo.first == first).then(|| Value::from_bits(memo.bits))
    }

    /// [`Self::gen_method_pristine`] of `@@iterator`, which every loop over a
    /// generator asks as it starts, with a memo of its last proof.
    #[cfg(not(jit_native))]
    pub(crate) fn gen_iterator_pristine(&self, idx: u32) -> bool {
        self.gen_method_pristine(idx, "@@iterator")
    }

    /// [`Self::gen_method_pristine`] of `@@iterator`, which every loop over a
    /// generator asks as it starts, with a memo of its last proof.
    #[cfg(jit_native)]
    pub(crate) fn gen_iterator_pristine(&self, idx: u32) -> bool {
        let first = match self.proto_of.get_copied(idx) {
            Some(p) if p.is_heap() => p.heap_index(),
            Some(_) => return false,
            None => self.gen_proto,
        };
        let memo_cell = &self.gen_iter_memo[first as usize & 15];
        let memo = memo_cell.get();
        let own = !self.arr_props.is_empty() && self.arr_props.contains_key(&idx);
        if memo.chain[2].0 != 0
            && !own
            && memo.chain[0].0 == first
            && memo.chain.iter().all(|&(o, ver)| self.heap.version_of(o) == ver)
            && matches!(self.heap.get(memo.chain[2].0), HeapObj::Object(m)
                if m.val_get(memo.slot as usize).is_some_and(|v| v.bits() == memo.bits))
        {
            return true;
        }
        if !self.gen_method_pristine(idx, "@@iterator") {
            return false;
        }
        let next = |o: u32| self.proto_of.get_copied(o).filter(|p| p.is_heap()).map(|p| p.heap_index());
        if let Some(mid) = next(first) {
            if let Some(holder) = next(mid) {
                if let HeapObj::Object(m) = self.heap.get(holder) {
                    // The proof above found it in one of the three.
                    let nearer = |o: u32| matches!(self.heap.get(o), HeapObj::Object(m) if m.pos("@@iterator").is_some());
                    if let (Some(slot), false) = (m.pos("@@iterator"), nearer(first) || nearer(mid)) {
                        memo_cell.set(GenIterProof {
                            chain: [first, mid, holder].map(|o| (o, self.heap.version_of(o))),
                            slot: slot as u32,
                            bits: m.val_at(slot).bits(),
                        });
                    }
                }
            }
        }
        true
    }

    /// For-of's [`Vm::builtin_iter_pristine`] proof for an Array receiver
    /// (the Tier-C GetIterator helper): %ArrayIteratorPrototype%'s `next` is
    /// pristine and no `return` is reachable from it.
    #[cfg(jit_native)]
    pub(crate) fn array_iter_proto_pristine(&self) -> bool {
        self.iter_proto_pristine(0, true)
    }

    /// [`Vm::builtin_iter_pristine`] without running GetIterator's
    /// `@@iterator` Get, for the cases where that Get cannot be observed: an
    /// array, Map or Set with no own properties and its default
    /// [[Prototype]], or a primitive string, whose intrinsic prototype still
    /// holds the default method as a DATA property. True means the positional
    /// walk may stand in for the iterator; false only that the caller must
    /// read `@@iterator` and ask `builtin_iter_pristine` (always correct).
    #[inline]
    /// Whether iterating a fresh Array is unobservable: `[@@iterator]` on
    /// %Array.prototype% is the built-in data method, `next` on
    /// %ArrayIteratorPrototype% is pristine and there is no `return` for a
    /// close to call. [`Self::builtin_iter_fast`]'s answer for an Array with
    /// no own properties and the default prototype; it reads nothing a
    /// program can observe (no getter runs).
    pub(crate) fn array_iter_pristine(&self) -> bool {
        if !self.realm_global_objs.is_empty() {
            return false;
        }
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        if self.array_iter_witness_holds() {
            return true;
        }
        let ok = self.iter_holder_pristine(0, self.arr_proto, self.default_array_iter, true);
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        if ok {
            self.record_array_iter_witness();
        }
        ok
    }

    /// Whether [`ArrayIterWitness`]'s proof still stands: every version it
    /// recorded, then the two slots' bits, read only once the versions have
    /// proven the value columns unmoved.
    #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
    #[inline(always)]
    fn array_iter_witness_holds(&self) -> bool {
        if !array_iter_witness_enabled() {
            return false;
        }
        // SAFETY: read in place rather than copied out of the cell: the only
        // write (`record_array_iter_witness`) never overlaps this read, the
        // VM being single-threaded and nothing below re-entering it.
        let w = unsafe { &*self.array_iter_witness.as_ptr() };
        w.iter_slot != 0
            && self.heap.version_of(self.arr_proto) == w.holder_ver
            && self.heap.version_of(self.array_iter_proto) == w.proto_ver
            && w.chain[..w.chain_len as usize]
                .iter()
                .all(|&(i, ver)| self.heap.version_of(i) == ver)
            // SAFETY: both slots belong to the intrinsic prototypes, which the
            // collector never frees (`gc_floor`), and the versions they were
            // read at still stand, so no key add, delete or redefinition has
            // reallocated either value column since the addresses were taken.
            && unsafe { *(w.iter_slot as *const u64) } == w.iter_bits
            && unsafe { *(w.next_slot as *const u64) } == w.next_bits
    }

    /// Record [`ArrayIterWitness`] from the memos a full proof (`closes`)
    /// has just made or confirmed for %Array.prototype% and
    /// %ArrayIteratorPrototype%. Nothing is recorded unless both are ordinary
    /// objects holding the proven slots.
    #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
    fn record_array_iter_witness(&self) {
        if !array_iter_witness_enabled() {
            return;
        }
        let (hver, at) = self.iter_method_memo[0].get();
        let p = self.iter_proto_memo[0].get();
        if hver == 0 || p.proto_ver == 0 || p.chain_len == 0 || p.proto != self.array_iter_proto {
            return;
        }
        let (HeapObj::Object(h), HeapObj::Object(ap)) =
            (self.heap.get(self.arr_proto), self.heap.get(self.array_iter_proto))
        else {
            return;
        };
        let (Some(iter_v), Some(next_v)) = (h.val_get(at as usize), ap.val_get(p.next_slot as usize)) else {
            return;
        };
        let size = std::mem::size_of::<Value>();
        self.array_iter_witness.set(ArrayIterWitness {
            holder_ver: self.heap.version_of(self.arr_proto),
            proto_ver: self.heap.version_of(self.array_iter_proto),
            chain: p.chain,
            chain_len: p.chain_len,
            iter_slot: h.vals_ptr_raw() as usize + at as usize * size,
            iter_bits: iter_v.bits(),
            next_slot: ap.vals_ptr_raw() as usize + p.next_slot as usize * size,
            next_bits: next_v.bits(),
        });
    }

    /// Snapshot the current [`ArrayIterWitness`] for inline JIT `GetIterator`
    /// fast paths when the boot `%Array.prototype%` / `%ArrayIteratorPrototype%`
    /// iterator protocol is pristine.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    pub(crate) fn array_iter_witness_snap(&self) -> Option<crate::codegen::ArrayIterWitnessSnap> {
        if !self.realm_global_objs.is_empty() || self.arr_proto == 0 || self.array_iter_proto == 0 {
            return None;
        }
        if !self.array_iter_witness_holds() {
            if !self.iter_holder_pristine(0, self.arr_proto, self.default_array_iter, true) {
                return None;
            }
            self.record_array_iter_witness();
            if !self.array_iter_witness_holds() {
                return None;
            }
        }
        let w = self.array_iter_witness.get();
        if w.iter_slot == 0 || w.next_slot == 0 || w.chain_len as usize > w.chain.len() {
            return None;
        }
        Some(crate::codegen::ArrayIterWitnessSnap {
            arr_proto: self.arr_proto,
            array_iter_proto: self.array_iter_proto,
            holder_ver: w.holder_ver,
            proto_ver: w.proto_ver,
            chain: w.chain,
            chain_len: w.chain_len,
            iter_slot: w.iter_slot as u64,
            iter_bits: w.iter_bits,
            next_slot: w.next_slot as u64,
            next_bits: w.next_bits,
        })
    }

    pub(crate) fn builtin_iter_fast(&self, v: Value, closes: bool) -> bool {
        if !v.is_heap() || !self.realm_global_objs.is_empty() {
            return false;
        }
        let idx = v.heap_index();
        let arr_fast = crate::vm::builtin_iter_arr_fast_enabled();
        #[cfg(jit_native)]
        let (slot, holder, default, live_arr_mirror) =
            if arr_fast && self.heap.arr_mirror_live(idx) {
                (0, self.arr_proto, self.default_array_iter, true)
            } else {
                match self.heap.get(idx) {
                    HeapObj::Array(_) => (0, self.arr_proto, self.default_array_iter, false),
                    HeapObj::Set(_) => (1, self.set_proto, self.default_set_iter, false),
                    HeapObj::Map { .. } => (2, self.map_proto, self.default_map_iter, false),
                    // A primitive has no own properties and always %String.prototype%.
                    HeapObj::Str(_) | HeapObj::Cons { .. } => {
                        (3, self.str_proto, self.default_string_iter, false)
                    }
                    _ => return false,
                }
            };
        #[cfg(not(jit_native))]
        let (slot, holder, default, live_arr_mirror) = match self.heap.get(idx) {
            HeapObj::Array(_) => (0, self.arr_proto, self.default_array_iter, false),
            HeapObj::Set(_) => (1, self.set_proto, self.default_set_iter, false),
            HeapObj::Map { .. } => (2, self.map_proto, self.default_map_iter, false),
            // A primitive has no own properties and always %String.prototype%.
            HeapObj::Str(_) | HeapObj::Cons { .. } => {
                (3, self.str_proto, self.default_string_iter, false)
            }
            _ => return false,
        };
        // An own property (an own `@@iterator`, or any the side table holds)
        // needs the real Get. A replaced `[[Prototype]]` (e.g. a DOM `NodeList`
        // subclassing `Array`) still qualifies when the prototype chain reaches
        // `holder` through plain objects with no `@@iterator` override.
        if slot != 3 {
            let has_arr_prop = !self.arr_props.is_empty()
                && if crate::vm::slot_page_bloom_enabled() {
                    self.arr_props.has_bloom(idx)
                } else {
                    self.arr_props.has(idx)
                };
            if has_arr_prop {
                if let Some(m) = self.arr_props.get(&idx) {
                    if m.pos("@@iterator").is_some()
                        || (closes && m.pos("return").is_some())
                        || (!live_arr_mirror && slot == 0 && m.overlays_elements())
                    {
                        return false;
                    }
                }
            }
            let first_proto_opt = if arr_fast {
                let raw = self.proto_of.raw_bits(idx);
                (raw != 0).then(|| Value::from_bits(raw))
            } else {
                self.proto_of.get(&idx).copied()
            };
            if let Some(first_proto) = first_proto_opt {
                if !first_proto.is_heap() {
                    return false;
                }
                let first_idx = first_proto.heap_index();
                let mut reached = false;
                if first_idx == holder {
                    reached = true;
                } else {
                    let first_ver = self.heap.version_of(first_idx);
                    if arr_fast {
                        let slot_i = (first_idx as usize) & 3;
                        let (p_idx, p_ver, p_holder) = self.array_subproto_iter_memo[slot_i].get();
                        if p_idx == first_idx
                            && p_ver == first_ver
                            && p_holder == holder
                            && self.proto_of.raw_bits(first_idx) == Value::heap(holder).bits()
                        {
                            reached = true;
                        }
                    } else {
                        for cell in &self.array_subproto_iter_memo {
                            let (p_idx, p_ver, p_holder) = cell.get();
                            if p_idx == first_idx
                                && p_ver == first_ver
                                && p_holder == holder
                                && self.proto_of.get(&first_idx) == Some(&Value::heap(holder))
                            {
                                reached = true;
                                break;
                            }
                        }
                    }
                }
                if !reached {
                    let mut cur = first_idx;
                    let mut hops = 0u32;
                    for _ in 0..8 {
                        if cur == holder {
                            reached = true;
                            break;
                        }
                        let HeapObj::Object(map) = self.heap.get(cur) else {
                            return false;
                        };
                        if map.pos("@@iterator").is_some() {
                            return false;
                        }
                        let Some(&next) = self.proto_of.get(&cur) else {
                            return false;
                        };
                        if !next.is_heap() {
                            return false;
                        }
                        cur = next.heap_index();
                        hops += 1;
                    }
                    if !reached {
                        return false;
                    }
                    if hops == 1 {
                        let first_ver = self.heap.version_of(first_idx);
                        let slot_i = (first_idx as usize) & 3;
                        self.array_subproto_iter_memo[slot_i].set((first_idx, first_ver, holder));
                    }
                }
            }
        }
        // An Array's holder half from the witness, which proves the stricter
        // `closes` condition and so either.
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        if slot == 0 && self.array_iter_witness_holds() {
            return true;
        }
        let ok = self.iter_holder_pristine(slot, holder, default, closes);
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        if ok
            && slot == 0
            && (closes
                || (crate::vm::spread_array_fast_enabled()
                    && self.iter_holder_pristine(0, holder, default, true)))
        {
            self.record_array_iter_witness();
        }
        ok
    }

    /// Prototype-level check that a fresh plain `Array` (default prototype,
    /// no own `arr_props`) has unmodified `Array.prototype[Symbol.iterator]`
    /// and `%ArrayIteratorPrototype%.next` (`builtin_iter_fast(..., true)`).
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn builtin_array_iter_pristine(&self) -> bool {
        if !self.realm_global_objs.is_empty() {
            return false;
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if self.array_iter_witness_holds() {
            return true;
        }
        let ok = self.iter_holder_pristine(0, self.arr_proto, self.default_array_iter, true);
        #[cfg(not(feature = "safe-sandbox"))]
        if ok {
            self.record_array_iter_witness();
        }
        ok
    }

    /// The prototype-level half of [`Self::builtin_iter_fast`]: `holder`'s own
    /// `@@iterator` is the default data method (memoized by its version) and
    /// the kind's iterator prototype is pristine.
    fn iter_holder_pristine(&self, slot: usize, holder: u32, default: Value, closes: bool) -> bool {
        let (ver, at) = self.iter_method_memo[slot].get();
        let hit = ver != 0
            && ver == self.heap.version_of(holder).wrapping_add(1)
            && matches!(self.heap.get(holder), HeapObj::Object(p)
                if p.val_get(at as usize).is_some_and(|v| v.bits() == default.bits()));
        if !hit {
            // Prove the holder's own `@@iterator` is the default DATA method;
            // its slot then stays valid for as long as its version does.
            let at = match self.heap.get(holder) {
                HeapObj::Object(p) => p
                    .pos("@@iterator")
                    .filter(|&i| !p.attr_at(i).accessor && p.val_at(i).bits() == default.bits()),
                _ => None,
            };
            let Some(at) = at else {
                return false;
            };
            self.iter_method_memo[slot]
                .set((self.heap.version_of(holder).wrapping_add(1), at as u32));
        }
        self.iter_proto_pristine(slot, closes)
    }

    /// The String iterator's values for the string (or String wrapper) `v`,
    /// at most `max` of them: one string per code point — a surrogate pair is
    /// one two-unit string, a lone surrogate its own one-unit string (never
    /// U+FFFD), ASCII from the interned single-character table. `None` when
    /// `v` is not a string.
    pub(crate) fn string_iter_values(
        &mut self,
        v: Value,
        max: usize,
    ) -> Result<Option<Vec<Value>>, Thrown> {
        if !v.is_heap() {
            return Ok(None);
        }
        let si = match self.heap.get(v.heap_index()) {
            HeapObj::Str(_) | HeapObj::Cons { .. } => v.heap_index(),
            HeapObj::Boxed { kind: 0, value } if value.is_heap() => value.heap_index(),
            _ => return Ok(None),
        };
        let most = self.heap.str_units(si).unwrap_or(0).min(max);
        self.charge_native_work((most as u64).saturating_mul(16))?;
        self.admit_bulk(most, std::mem::size_of::<u32>())?;
        let cps: Vec<u32> = match self.heap.str_wtf8_cow(si) {
            Some(bytes) => crate::heap::wtf8_code_points(&bytes).take(max).collect(),
            None => return Ok(None),
        };
        let mut out = self.bulk_vec(cps.len())?;
        for (i, cp) in cps.into_iter().enumerate() {
            self.instrument_drain_heap_check(i + 1)?;
            out.push(self.str_from_cp(cp));
        }
        Ok(Some(out))
    }

    /// GetIterator that ALWAYS returns a real iterator OBJECT by invoking
    /// `v[@@iterator]()` — unlike `get_iterator`, which fast-paths arrays/strings/
    /// Map/Set to the raw value (driven positionally by `IterNext`). `yield*`
    /// delegation needs a genuine iterator so it can call `.next`/`.throw`/`.return`
    /// on it (an Array Iterator has `.next` but no `.throw`/`.return`, exactly as the
    /// spec requires).
    ///
    /// A generator whose `@@iterator` is still %Iterator.prototype%'s is its
    /// own iterator: `yield* inner()` read that method through the generic
    /// property path and called the native, a twentieth of a recursive
    /// `yield*` walk.
    pub(crate) fn get_iterator_direct(&mut self, v: Value) -> Result<Value, Thrown> {
        if v.is_heap()
            && matches!(self.heap.get(v.heap_index()), HeapObj::Generator(_))
            && self.gen_iterator_pristine(v.heap_index())
        {
            return Ok(v);
        }
        self.with_host_roots(&[v], |vm| {
            let m = vm.get_prop(v, "@@iterator")?;
            if !vm.is_callable(m) {
                return Err(Thrown::join3("TypeError: ", &vm.display(v), " is not iterable"));
            }
            let it = vm.call_value(m, v, &[])?;
            if !vm.is_object_value(it) {
                return Err(Thrown::from_static("TypeError: iterator is not an object"));
            }
            Ok(it)
        })
    }

    /// GetIterator(obj, sync): `method = GetMethod(obj, @@iterator)`, then
    /// `Call(method, obj)`. A missing / non-callable `@@iterator` is a TypeError
    /// HERE, not later — the callers used to precede this with a separate
    /// `CheckIterable` opcode, which performed a SECOND observable
    /// `Get(@@iterator)` (sm/destructuring/order.js counts them).
    pub(crate) fn get_iterator(&mut self, v: Value) -> Result<Value, Thrown> {
        if v.is_heap() {
            let idx = v.heap_index();
            // A %RegExpStringIterator% is only an identity iterator while its
            // live @@iterator data method is the pristine ITER_SELF native.
            // The scalar outer-region guard resumes at this operation on a
            // miss, so the unchanged interpreter fallback must observe an own
            // override, prototype accessor, replacement, or deletion exactly
            // once rather than silently taking the generic Iterator shortcut.
            if self.regexp_string_iters.contains_key(&idx)
                && matches!(self.heap.get(idx), HeapObj::Iterator { .. })
            {
                if self
                    .regexp_string_iter_intrinsic_method(
                        v,
                        "@@iterator",
                        crate::vm::native::ITER_SELF,
                    )
                    .is_some()
                {
                    return Ok(v);
                }
                return self.get_iterator_direct(v);
            }
            match self.heap.get(v.heap_index()) {
                // An array, string, TypedArray, Map or Set: IterNext walks the
                // value itself (positionally) while that is unobservable — the
                // @@iterator GetIterator reads is the kind's intrinsic, its
                // %XIteratorPrototype%.next is pristine, and no `return` is
                // reachable for a `break` to call. A replaced @@iterator (an own
                // one, a subclass's, a patched prototype's) or a patched `next` /
                // added `return` goes through the real protocol instead.
                HeapObj::Array(_)
                | HeapObj::Str(_)
                | HeapObj::Cons { .. }
                | HeapObj::TypedArray { .. }
                | HeapObj::Map { .. }
                | HeapObj::Set(_) => {
                    if self.builtin_iter_fast(v, true) {
                        return Ok(v);
                    }
                    let m = self.get_prop(v, "@@iterator")?;
                    if self.builtin_iter_pristine(v, m, true) && !self.has_own_property(v, "return") {
                        return Ok(v);
                    }
                    if self.is_callable(m) {
                        let it = self.call_value(m, v, &[])?;
                        if !self.is_object_value(it) {
                            return Err(Thrown::from_static("TypeError: iterator is not an object"));
                        }
                        return self.stepped_iterator(it);
                    }
                    // @@iterator deleted/poisoned (undefined / non-callable):
                    // GetIterator throws rather than falling back to the
                    // positional walk.
                    return Err(Thrown::join3("TypeError: ", &self.display(v), " is not iterable"));
                }
                // Iterator objects the engine drives directly; a generator
                // only while its `@@iterator` is the intrinsic (a patched
                // one is called, below).
                HeapObj::Generator(_) if self.gen_iterator_pristine(idx) => return Ok(v),
                HeapObj::AsyncGenerator(_) | HeapObj::Iterator { .. } | HeapObj::IterHelper(_) => {
                    return Ok(v)
                }
                // Everything else that is an object — a plain object, a Proxy, but
                // also a Date / RegExp / Error / function / boxed primitive — goes
                // through the real protocol. Restricting this to Object|Proxy left
                // `for (c of new String("ab"))` reporting "not iterable" even though
                // %String.prototype%[@@iterator] is right there.
                _ => {
                    if self.is_object_value(v) {
                        let m = self.get_prop(v, "@@iterator")?;
                        if self.is_callable(m) {
                            let it = self.call_value(m, v, &[])?;
                            // GetIterator step 5: a non-object iterator is a TypeError.
                            if !self.is_object_value(it) {
                                return Err(Thrown::from_static("TypeError: iterator is not an object"));
                            }
                            return self.stepped_iterator(it);
                        }
                    }
                }
            }
        }
        Err(Thrown::join3("TypeError: ", &self.display(v), " is not iterable"))
    }

    /// The iterator `it` a program's own `@@iterator` gave, for `IterNext`. One
    /// that is itself an Array, a TypedArray, a Map or a Set is stepped by its
    /// `next` like any other, where `IterNext` walks those: it goes in the
    /// wrapper `Iterator.from` puts around such an object.
    fn stepped_iterator(&mut self, it: Value) -> Result<Value, Thrown> {
        if !self.walked_by_position(it) {
            return Ok(it);
        }
        let next = self.with_host_roots(&[it], |vm| vm.get_prop(it, "next"))?;
        self.wrap_iterator(it, next)
    }

    /// Whether `it`, as a loop's iterator, is a built-in iterable `IterNext`
    /// walks. `GetIterator` left it as itself only while no `return` is
    /// reachable from its iterator, so there is nothing to close.
    #[inline]
    pub(crate) fn walked_by_position(&self, it: Value) -> bool {
        it.is_heap()
            && matches!(
                self.heap.get(it.heap_index()),
                HeapObj::Array(_)
                    | HeapObj::Str(_)
                    | HeapObj::Cons { .. }
                    | HeapObj::TypedArray { .. }
                    | HeapObj::Map { .. }
                    | HeapObj::Set(_)
            )
    }

    /// `IterClose` of a loop's iterator.
    pub(crate) fn loop_iterator_close(&mut self, it: Value) -> Result<(), Thrown> {
        if self.walked_by_position(it) {
            return Ok(());
        }
        self.iterator_close(it)
    }

    /// GetIterator(v, async): the iterator and whether it is a SYNC one, which
    /// the steps wrap as CreateAsyncFromSyncIterator does. That is what
    /// `get_iterator` gives when `v` has no `@@asyncIterator`, so a built-in
    /// iterable that iterates as made comes back as itself.
    pub(crate) fn get_async_iterator(&mut self, v: Value) -> Result<(Value, bool), Thrown> {
        if v.is_nullish() {
            return Err(Thrown::join3("TypeError: ", &self.display(v), " is not iterable"));
        }
        // GetMethod: undefined/null ⇒ absent (fall back to the sync iterator);
        // present-but-not-callable ⇒ TypeError (do NOT fall back: reading
        // @@iterator could run a getter the spec must not trigger).
        let am = self.get_member(v, "@@asyncIterator", v)?;
        if am.is_nullish() {
            return self.get_iterator(v).map(|it| (it, true));
        }
        if !self.is_callable(am) {
            return Err(Thrown::from_static(
                "TypeError: [Symbol.asyncIterator] is not a function",
            ));
        }
        let it = self.call_value(am, v, &[])?;
        if !self.is_object_value(it) {
            return Err(Thrown::from_static(
                "TypeError: [Symbol.asyncIterator]() returned a non-object",
            ));
        }
        Ok((self.stepped_iterator(it)?, false))
    }

    /// Normalize a destructuring source to a positionally-indexable value: a
    /// generator or a custom iterable (object with `@@iterator`) is drained into a
    /// fresh array — LAZILY, at most `max` elements (so `let [a,b] = infinite`
    /// pulls 2, not forever); a string becomes an array of its first `max`
    /// code points; an array / Map / Set / TypedArray whose iteration is
    /// unobservable passes through unchanged. A value with no callable
    /// `@@iterator` is a TypeError.
    pub(crate) fn iter_to_array(&mut self, v: Value, max: u32) -> Result<Value, Thrown> {
        let from = self.iter_to_array_as_is(v, max)?;
        if !from.is_heap() || !self.pattern_reads_prototype(from.heap_index(), max) {
            return Ok(from);
        }
        // A hole's value is a prototype's, read once. Past the end there is
        // none: the iterator is done, and what the pattern takes is `undefined`.
        let (idx, takes) = (from.heap_index(), pattern_elements(max));
        let most = if has_rest(max) { usize::MAX } else { takes };
        let len = self.js_array_len(idx).min(most);
        self.preflight_materialized_array(len)?;
        let mut elems = self.array_elements_by_get(idx, len, |vm, i| i < most && i < vm.js_array_len(idx))?;
        elems.resize(elems.len().max(takes), Value::UNDEFINED);
        Ok(self.alloc_array_current_realm(elems))
    }

    /// Whether a pattern of `count` (`Instr::IterToArray`) reads elements that
    /// the Array `idx` has not got, and a prototype may have.
    pub(crate) fn pattern_reads_prototype(&self, idx: u32, count: u32) -> bool {
        use crate::bytecode::{ITER_LIST, ITER_PROBE};
        (self.array_proto_has_index || self.proto_of.has(idx))
            && !(ITER_LIST..=ITER_PROBE | 0x7FFF).contains(&count)
            && match self.heap.get(idx) {
                HeapObj::Array(items) => {
                    let takes = pattern_elements(count);
                    let read = if has_rest(count) { items.len() } else { takes.min(items.len()) };
                    items.len() < takes || self.js_array_len(idx) != items.len() || Value::any_hole(&items[..read])
                }
                _ => false,
            }
    }

    fn iter_to_array_as_is(&mut self, v: Value, max: u32) -> Result<Value, Thrown> {
        if (crate::bytecode::ITER_PROBE..=crate::bytecode::ITER_PROBE | 0x7FFF).contains(&max) {
            return Ok(Value::bool(self.array_iter_pristine()));
        }
        if max == crate::bytecode::ITER_LIST {
            return self.spread_list(v);
        }
        // Array destructuring uses GetIterator(value), which first does
        // RequireObjectCoercible — so null/undefined throw a TypeError even for an
        // empty pattern (`[] = null`), before any element is read.
        if v == Value::NULL || v == Value::UNDEFINED {
            return Err(Thrown::join3("TypeError: ", &self.display(v), " is not iterable"));
        }
        // A non-iterable PRIMITIVE — a number or boolean (non-heap), or a Symbol /
        // BigInt (heap primitives) — has no `@@iterator`, so GetIterator throws.
        // (Strings are heap and ARE iterable; see the built-in arm below.)
        if !v.is_heap() {
            return Err(Thrown::join3("TypeError: ", &self.display(v), " is not iterable"));
        }
        if matches!(
            self.heap.get(v.heap_index()),
            HeapObj::Symbol { .. } | HeapObj::BigInt(_) | HeapObj::BigIntBig(_)
        ) {
            return Err(Thrown::from_static("TypeError: value is not iterable"));
        }
        enum DestructureIter {
            Positional,
            /// A Map's or Set's entries, read off the backing store: `map[0]`
            /// is the property "0", not the first entry, so the positional
            /// walk cannot stand in for the iterator here.
            Collection,
            Existing,
            Method(Value),
        }
        let drain = match self.heap.get(v.heap_index()) {
            // A generator with a patched `@@iterator` calls it (below).
            HeapObj::Generator(_) if self.gen_iterator_pristine(v.heap_index()) => {
                DestructureIter::Existing
            }
            // An ITERATOR OBJECT is iterable through the protocol and nothing
            // else — `%ArrayIteratorPrototype%[Symbol.iterator]` returns `this`.
            // Without this arm it fell to the positional fast path below, which
            // reads `it[0]`, `it[1]`, … off the ITERATOR, so
            // `var [p, q] = [10, 20].values()` bound two `undefined`s. Arrays,
            // Sets, strings and generators all worked, which is why it survived:
            // the broken shape is the one nobody writes by hand.
            HeapObj::Iterator { .. } | HeapObj::IterHelper(_) => DestructureIter::Existing,
            // An array, string (or String wrapper), Map, Set or TypedArray: the
            // positional walk stands in for the iterator only while that is
            // unobservable (`builtin_iter_pristine`, including "no `return` for
            // the closing step to call"); otherwise drain through the method
            // GetIterator already read. Destructuring a string walks CODE
            // POINTS — indexing it by code unit split `const [a, b] = "😀"`
            // into two lone surrogates — so a string becomes an array of its
            // first `max` code points here.
            HeapObj::Array(_)
            | HeapObj::Str(_)
            | HeapObj::Cons { .. }
            | HeapObj::Boxed { kind: 0, .. }
            | HeapObj::Map { .. }
            | HeapObj::Set(_)
            | HeapObj::TypedArray { .. } => {
                let fast = self.builtin_iter_fast(v, true);
                let it = if fast {
                    Value::UNDEFINED // unread: the Get is unobservable
                } else {
                    // (A getter is user code too, as below.)
                    if self.iter_pair.is(v) {
                        self.iter_pair = Default::default();
                    }
                    self.get_prop(v, "@@iterator")?
                };
                if fast || self.builtin_iter_pristine(v, it, true) {
                    if let Some(cps) = self.string_iter_values(v, max as usize)? {
                        return Ok(self.alloc_array_current_realm(cps));
                    }
                    // Array destructuring's GetIterator reaches
                    // %TypedArray%.prototype.values, whose ValidateTypedArray
                    // throws for a detached or out-of-bounds view (a
                    // fixed-length view over a shrunk resizable buffer). The
                    // positional walk must surface the same TypeError instead
                    // of reading undefineds.
                    if matches!(self.heap.get(v.heap_index()), HeapObj::TypedArray { .. })
                        && self.ta_effective_len(v.heap_index()).is_none()
                    {
                        return Err(Thrown::from_static(
                            "TypeError: TypedArray is detached or out of bounds",
                        ));
                    }
                    // An arguments object made shorter than its elements keeps
                    // those as properties, which the walk would read:
                    // `arguments.length = 0; const [a] = arguments`.
                    let idx = v.heap_index();
                    if self.arguments_objs.contains_key(&idx)
                        && !self.arr_props.get(&idx).is_some_and(|m| m.is_pristine_arguments_table())
                    {
                        let elems = self.spread_array_elements(idx)?;
                        return Ok(self.alloc_array_current_realm(elems));
                    }
                    if matches!(
                        self.heap.get(v.heap_index()),
                        HeapObj::Map { .. } | HeapObj::Set(_)
                    ) {
                        DestructureIter::Collection
                    } else {
                        DestructureIter::Positional
                    }
                } else if self.is_callable(it) {
                    DestructureIter::Method(it) // call the already-observed method
                } else {
                    // @@iterator was deleted or poisoned (undefined / non-callable):
                    // GetIterator throws a TypeError rather than silently falling
                    // back to positional indexing.
                    return Err(Thrown::join3("TypeError: ", &self.display(v), " is not iterable"));
                }
            }
            // Every other object — a plain object, a Proxy, a function, a Date,
            // … and the Intl %Segments% / %SegmentIterator% objects, which carry
            // a `@@iterator` like an ordinary object — is iterable exactly when
            // it has a callable `@@iterator`. A missing one is GetIterator's
            // TypeError: `const [] = {}` and `const [a] = {0: 1, length: 1}`
            // throw rather than reading indices off a non-iterable.
            _ => {
                let it = self.get_prop(v, "@@iterator")?;
                if self.is_callable(it) {
                    DestructureIter::Method(it)
                } else {
                    return Err(Thrown::join3("TypeError: ", &self.display(v), " is not iterable"));
                }
            }
        };
        // User code may keep an array it is handed.
        if self.iter_pair.is(v) && !matches!(drain, DestructureIter::Positional) {
            self.iter_pair = Default::default();
        }
        let iter = match drain {
            DestructureIter::Positional => return Ok(v),
            // The [key, value] pairs of a Map or the values of a Set, in
            // insertion order with deleted slots skipped, at most `max` of them.
            DestructureIter::Collection => {
                // One pass over the backing store; a Map's fresh [key, value]
                // pairs are allocated after it, outside the heap borrow.
                let lim = max as usize;
                let dead = self.coll_dead_prefix(v.heap_index());
                let (mut out, pairs): (Vec<Value>, Vec<(Value, Value)>) =
                    match self.heap.get(v.heap_index()) {
                        HeapObj::Set(items) => {
                            let items = &items[dead.min(items.len())..];
                            let live = items.iter().copied().filter(|x| !x.is_hole());
                            (live.take(lim).collect(), Vec::new())
                        }
                        HeapObj::Map { keys, vals } => {
                            let from = dead.min(keys.len());
                            let live = keys[from..].iter().copied().zip(vals[from..].iter().copied());
                            let live = live.filter(|(k, _)| !k.is_hole());
                            (Vec::new(), live.take(lim).collect())
                        }
                        _ => (Vec::new(), Vec::new()),
                    };
                self.instrument_drain_heap_check(out.len())?;
                for (k, val) in pairs {
                    out.push(Value::heap(self.heap.alloc(HeapObj::Array(vec![k, val]))));
                    self.instrument_drain_heap_check(out.len())?;
                }
                return Ok(Value::heap(self.heap.alloc(HeapObj::Array(out))));
            }
            DestructureIter::Existing => v,
            // GetIterator reads @@iterator once and calls that captured method.
            // Re-reading it here is observable when it is an accessor and can
            // also select a different method from the one already validated.
            DestructureIter::Method(method) => {
                let iter = self.call_value(method, v, &[])?;
                if !self.is_object_value(iter) {
                    return Err(Thrown::from_static("TypeError: iterator is not an object"));
                }
                iter
            }
        };
        self.with_host_roots(&[iter], |vm| vm.drain_pattern_iterator(iter, max as usize))
    }

    /// The first `lim` values of a binding pattern's iterator (which the
    /// caller roots) as a fresh Array, closing it when it is not exhausted.
    /// The values are collected in the result Array itself, a held list, so
    /// the garbage a step makes is reclaimed as the drain goes.
    fn drain_pattern_iterator(&mut self, iter: Value, lim: usize) -> Result<Value, Thrown> {
        let is_gen = matches!(self.heap.get(iter.heap_index()), HeapObj::Generator(_))
            && self.gen_method_pristine(iter.heap_index(), "next");
        let out = self.held_list(Vec::new());
        // GetIterator reads `next` once, before any step.
        let next = if is_gen { Value::UNDEFINED } else { self.get_prop(iter, "next")? };
        self.host_root_slot(next);
        let mut n = 0usize;
        let mut iter_done = false;
        while n < lim {
            if is_gen {
                // Stepped below, as a value.
            } else if let Some(step) = self.iter_value_step(iter, next)? {
                let Some(value) = step else {
                    iter_done = true;
                    break;
                };
                self.held_push(out, value);
                n += 1;
                self.instrument_drain_heap_check(n)?;
                continue;
            }
            let res = if is_gen {
                // The step as a value, without the result object (see
                // `drain_iterator_steps`).
                match self.generator_next_step(iter.heap_index())? {
                    Some(crate::vm::async_runtime::GenStep::Yield(v)) => {
                        self.held_push(out, v);
                        n += 1;
                        self.instrument_drain_heap_check(n)?;
                        continue;
                    }
                    Some(crate::vm::async_runtime::GenStep::Done(_)) => {
                        iter_done = true;
                        break;
                    }
                    Some(crate::vm::async_runtime::GenStep::Raw(r)) => r,
                    None => Value::UNDEFINED,
                }
            } else {
                if !self.is_callable(next) {
                    return Err(Thrown::from_static("TypeError: iterator.next is not a function"));
                }
                self.call_value(next, iter, &[])?
            };
            // IteratorNext step 4: a non-Object result is a TypeError. Without it
            // `done`/`value` were read off a primitive as undefined, so `var [a] =
            // it` bound undefined instead of throwing — and with a `...rest` (no
            // element bound) `max` is unbounded, so the never-done loop spun until
            // it exhausted memory.
            if !self.is_object_value(res) {
                return Err(Thrown::from_static("TypeError: iterator result is not an object"));
            }
            let Some(value) = self.iter_step_value(res)? else {
                iter_done = true;
                break;
            };
            self.held_push(out, value);
            n += 1;
            self.instrument_drain_heap_check(n)?;
        }
        // IteratorClose (normal completion): destructuring took the fixed number of
        // elements it needed; if the iterator isn't exhausted, close it. With a
        // `...rest` present `max` is unbounded so the loop ran to `done` and we skip.
        if !iter_done {
            // Lenient close: the eager drain runs before the pattern's per-element
            // defaults/targets, so a non-callable `return` must not pre-empt a
            // later default-expression throw (which is the value the spec keeps).
            self.iterator_close_inner(iter, false)?;
        }
        Ok(Value::heap(out))
    }

    /// IteratorClose(iterator, normal): call the iterator's `return()` once if it
    /// has one, requiring an Object result (TypeError otherwise). Skips generators
    /// (driven directly via generator_method, not a prototype `return`) and
    /// non-objects. Shared by destructuring and `for-of` break.
    /// GetIterator(iterable) via @@iterator — returns a REAL iterator object (not
    /// `get_iterator`'s array fast-path, which can't be stepped by iterator_step).
    /// Used by the Map/Set constructors' AddEntriesFromIterable.
    pub(crate) fn get_iterator_object(&mut self, iterable: Value) -> Result<Value, Thrown> {
        self.with_host_roots(&[iterable], |vm| {
            let m = vm.get_prop(iterable, "@@iterator")?;
            if !vm.is_callable(m) {
                return Err(Thrown::join3("TypeError: ", &vm.display(iterable), " is not iterable"));
            }
            vm.call_value(m, iterable, &[])
        })
    }

    pub(crate) fn iterator_close(&mut self, iter: Value) -> Result<(), Thrown> {
        self.iterator_close_inner(iter, true)
    }

    /// IteratorClose on an ALREADY-failing path (IfAbruptCloseIterator): any
    /// throw from `return()` is swallowed AND the original failure's
    /// `pending_throw` VALUE is preserved, so the close's own error cannot
    /// clobber the identity of the error being propagated.
    pub(crate) fn iterator_close_quiet(&mut self, iter: Value) {
        let saved = self.pending_throw.take();
        // Once removed from pending_throw the original exception may have no
        // traced owner. A return getter/callback can allocate before we restore it.
        self.with_host_roots(&[iter, saved.unwrap_or(Value::UNDEFINED)], |vm| {
            let _ = vm.iterator_close(iter);
            vm.pending_throw = saved;
        });
    }

    /// `Object.fromEntries(iterable)` = AddEntriesFromIterable: RequireObjectCoercible,
    /// GetIterator, then step-by-step — per entry read [0]/[1] via [[Get]] and add the
    /// property IMMEDIATELY. Any abrupt while processing an entry closes the iterator
    /// (keeping the original thrown value), per IfAbruptCloseIterator.
    pub(crate) fn object_from_entries(&mut self, src: Value) -> Result<Value, Thrown> {
        self.require_object_coercible(src)?;
        #[cfg(not(feature = "safe-sandbox"))]
        if let Some(made) = self.object_from_plain_entries(src)? {
            return Ok(made);
        }
        // get_iterator_object (not get_iterator) so an array yields a real, steppable
        // iterator object rather than the dense fast-path value.
        let iter = self.get_iterator_object(src)?;
        self.with_host_roots(&[iter], |vm| vm.object_from_entries_steps(iter))
    }

    /// The steps of [`Self::object_from_entries`]. The property values live in
    /// a held list until the object that will own them exists; the entry and
    /// its key have a root slot each while the next read runs.
    fn object_from_entries_steps(&mut self, iter: Value) -> Result<Value, Thrown> {
        let values = self.held_list(Vec::new());
        let slot = self.host_root_slot(Value::UNDEFINED);
        let key_slot = self.host_root_slot(Value::UNDEFINED);
        let mut map = ObjMap::new();
        macro_rules! close_and_throw {
            ($e:expr) => {{
                self.iterator_close_quiet(iter);
                return Err($e);
            }};
        }
        let mut native_work = 0u64;
        loop {
            let entry = match self.iterator_step(iter)? {
                Some(e) => e,
                None => break,
            };
            native_work = native_work.saturating_add(1);
            if let Err(e) = self.bound_native_loop(native_work) {
                close_and_throw!(e);
            }
            if !self.is_object_value(entry) {
                let msg = self.alloc_str("Iterator value is not an entry object".to_string());
                let te = self.make_error(1, Some(msg));
                self.pending_throw = Some(te);
                close_and_throw!(Thrown::from_static(
                    "TypeError: Iterator value is not an entry object"
                ));
            }
            self.host_result_roots[slot] = entry;
            let k = match self.get_index(entry, Value::int(0)) {
                Ok(k) => k,
                Err(e) => close_and_throw!(e),
            };
            self.host_result_roots[key_slot] = k;
            let v = match self.get_index(entry, Value::int(1)) {
                Ok(v) => v,
                Err(e) => close_and_throw!(e),
            };
            if v.is_heap() {
                self.held_push(values, v);
            }
            let pk = match self.to_property_key(k) {
                Ok(pk) => pk,
                Err(e) => close_and_throw!(e),
            };
            map.set(&pk, v);
        }
        Ok(self.alloc_object_current_realm(map))
    }

    /// Fill the empty Set `set` with the `len` elements of the plain array
    /// `from`, when there are too few for an index to be kept of them: the
    /// store is made once, whole. False, with nothing done, for more.
    #[cfg(not(feature = "safe-sandbox"))]
    fn set_fill_small(&mut self, set: u32, from: u32, len: usize) -> bool {
        if len >= crate::vm::collections::INDEX_THRESHOLD
            || !matches!(self.heap.get(set), HeapObj::Set(items) if items.is_empty())
        {
            return false;
        }
        let mut items = self.heap.take_arr_buf(len);
        for i in 0..len {
            let HeapObj::Array(a) = self.heap.get(from) else { break };
            let v = crate::vm::helpers_num2::normalize_zero(a[i]);
            if v.is_heap() && matches!(self.heap.get(v.heap_index()), HeapObj::Cons { .. }) {
                self.heap.flatten(v.heap_index());
            }
            if crate::vm::collections::svz_position(&self.heap, &items, v).is_none() {
                items.push(v);
            }
        }
        self.heap.clear_leaf(set);
        for &v in &items {
            self.store_barrier(crate::heap::gcoracle::COLL_INSERT, set, v);
        }
        if let HeapObj::Set(to) = self.heap.get_mut(set) {
            *to = items;
        }
        true
    }

    /// The entries of `src`, whose iteration is the built-in one, when each
    /// is a pair that can be read where it lies.
    #[cfg(not(feature = "safe-sandbox"))]
    fn plain_pairs(&self, src: u32) -> PairSrc {
        let arr_proto_bits = Value::heap(self.arr_proto).bits();
        match self.heap.get(src) {
            HeapObj::Array(items) if self.arguments_objs.is_empty() || !self.arguments_objs.has(src) => {
                let all_pairs = items.iter().all(|&entry| {
                    if !entry.is_heap() {
                        return false;
                    }
                    let eidx = entry.heap_index();
                    if (!self.arr_props.is_empty() && self.arr_props.has(eidx))
                        || (!self.arguments_objs.is_empty() && self.arguments_objs.has(eidx))
                    {
                        return false;
                    }
                    if !self.proto_of.is_empty() {
                        let pb = self.proto_of.raw_bits(eidx);
                        if pb != 0 && pb != arr_proto_bits {
                            return false;
                        }
                    }
                    matches!(
                        self.heap.get(eidx),
                        HeapObj::Array(p) if p.len() >= 2 && !p[0].is_hole() && !p[1].is_hole()
                    )
                });
                if all_pairs {
                    PairSrc::Array(items.len())
                } else {
                    PairSrc::No
                }
            }
            HeapObj::Map { keys, .. } => PairSrc::Map(keys.len()),
            _ => PairSrc::No,
        }
    }

    /// Entry `i` of a source `plain_pairs` accepted.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn plain_pair(&self, src: u32, i: usize) -> Option<(Value, Value)> {
        match self.heap.get(src) {
            HeapObj::Array(a) => match self.heap.get(a[i].heap_index()) {
                HeapObj::Array(p) => Some((p[0], p[1])),
                _ => None,
            },
            HeapObj::Map { keys, vals } => Some((keys[i], vals[i])),
            _ => None,
        }
    }

    /// `Object.fromEntries` of an array of pairs or a Map with nothing to run
    /// on the way: every key a string that names no element. `None`, with
    /// nothing done, for any other source.
    #[cfg(not(feature = "safe-sandbox"))]
    fn object_from_plain_entries(&mut self, src: Value) -> Result<Option<Value>, Thrown> {
        const LONGEST: usize = 64;
        if !self.builtin_iter_fast(src, true) {
            return Ok(None);
        }
        let sidx = src.heap_index();
        let len = match self.plain_pairs(sidx) {
            PairSrc::Array(len) | PairSrc::Map(len) => len,
            PairSrc::No => return Ok(None),
        };
        let named = |vm: &Self, k: Value| {
            matches!(k.is_heap().then(|| vm.heap.get(k.heap_index())), Some(HeapObj::Str(js))
                if js.is_wellformed()
                    && js.as_bytes().len() <= LONGEST
                    && !js.as_bytes().first().is_some_and(|b| b.is_ascii_digit())
                    && !js.as_bytes().starts_with(b"@@"))
        };
        if !(0..len).all(|i| self.plain_pair(sidx, i).is_some_and(|(k, _)| k.is_hole() || named(self, k))) {
            return Ok(None);
        }
        self.admit_collection_fill(len)?;
        let made = self.heap.alloc_empty_object_pooled();
        for i in 0..len {
            let Some((k, v)) = self.plain_pair(sidx, i) else { break };
            if k.is_hole() {
                continue;
            }
            let HeapObj::Str(js) = self.heap.get(k.heap_index()) else { break };
            let (mut buf, n) = ([0u8; LONGEST], js.as_bytes().len());
            buf[..n].copy_from_slice(js.as_bytes());
            let Ok(key) = std::str::from_utf8(&buf[..n]) else { break };
            self.init_data_prop_static_object(made, key, v);
        }
        Ok(Some(Value::heap(made)))
    }

    /// Bound, charge and admit a fill of a Set or Map from the `count` entries
    /// of a pristine source, which runs inside one instruction.
    #[cfg(not(feature = "safe-sandbox"))]
    fn admit_collection_fill(&mut self, count: usize) -> Result<(), Thrown> {
        // An entry and its place in the hash index.
        const ENTRY_BYTES: usize = 32;
        self.admit_lookups(count as u64)?;
        self.admit_bulk(count, ENTRY_BYTES)
    }

    /// AddEntriesFromIterable using a collection's OBSERVABLE adder (Map/WeakMap
    /// `set` for `pair`, Set/WeakSet `add` otherwise): the adder is read once and
    /// called per entry, so a custom/overridden adder and its validation (e.g.
    /// CanBeHeldWeakly for a WeakMap, which now accepts non-registered symbols) run,
    /// and any abrupt closes the iterator keeping the original thrown value.
    pub(crate) fn add_entries_via_adder(
        &mut self,
        coll: Value,
        iterable: Value,
        pair: bool,
    ) -> Result<(), Thrown> {
        // Bulk fast path for `new Set(denseArray|set)` and `new Map(densePairs|map)`
        // when the receiver's `add`/`set` method and the source's iterator protocol
        // are pristine: skips `get_member`, iterator allocation, `iterator_step`,
        // `get_index`, and per-element `call_value`/`call_native`.
        #[cfg(not(feature = "safe-sandbox"))]
        if coll.is_heap() && iterable.is_heap() {
            let cidx = coll.heap_index();
            let sidx = iterable.heap_index();
            if cidx != sidx {
                if !pair
                    && matches!(self.heap.get(cidx), HeapObj::Set(_))
                    && self.collection_method_is_intrinsic_id(cidx, 3, "add", 3)
                    && self.builtin_iter_fast(iterable, true)
                {
                    enum SetSrc {
                        Arr(usize),
                        Set(usize),
                        Slow,
                    }
                    let src_kind = match self.heap.get(sidx) {
                        HeapObj::Array(items)
                            if (self.arguments_objs.is_empty()
                                || !self.arguments_objs.has(sidx))
                                && !items.iter().any(|v| v.is_hole()) =>
                        {
                            SetSrc::Arr(items.len())
                        }
                        HeapObj::Set(items) => SetSrc::Set(items.len()),
                        _ => SetSrc::Slow,
                    };
                    match src_kind {
                        SetSrc::Arr(len) => {
                            if len > 0 {
                                self.admit_collection_fill(len)?;
                                if self.set_fill_small(cidx, sidx, len) {
                                    return Ok(());
                                }
                                if let HeapObj::Set(dst) = self.heap.get_mut(cidx) {
                                    if dst.is_empty() && len > 4 {
                                        dst.reserve(len);
                                    }
                                }
                                for i in 0..len {
                                    let v = match self.heap.get(sidx) {
                                        HeapObj::Array(a) => a[i],
                                        _ => break,
                                    };
                                    self.set_add_fast(
                                        cidx,
                                        crate::vm::helpers_num2::normalize_zero(v),
                                    );
                                }
                            }
                            return Ok(());
                        }
                        SetSrc::Set(len) => {
                            if len > 0 {
                                self.admit_collection_fill(len)?;
                                if let HeapObj::Set(dst) = self.heap.get_mut(cidx) {
                                    if dst.is_empty() && len > 4 {
                                        dst.reserve(len);
                                    }
                                }
                                for i in 0..len {
                                    let v = match self.heap.get(sidx) {
                                        HeapObj::Set(a) => a[i],
                                        _ => break,
                                    };
                                    if !v.is_hole() {
                                        self.set_add_fast(
                                            cidx,
                                            crate::vm::helpers_num2::normalize_zero(v),
                                        );
                                    }
                                }
                            }
                            return Ok(());
                        }
                        SetSrc::Slow => {}
                    }
                } else if pair
                    && matches!(self.heap.get(cidx), HeapObj::Map { .. })
                    && self.collection_method_is_intrinsic_id(cidx, 1, "set", 4)
                    && self.builtin_iter_fast(iterable, true)
                {
                    match self.plain_pairs(sidx) {
                        PairSrc::Array(len) => {
                            if len > 0 {
                                self.admit_collection_fill(len)?;
                                if let HeapObj::Map { keys, vals } = self.heap.get_mut(cidx) {
                                    if keys.is_empty() && len > 4 {
                                        keys.reserve(len);
                                        vals.reserve(len);
                                    }
                                }
                                for i in 0..len {
                                    let (k, v) = match self.heap.get(sidx) {
                                        HeapObj::Array(a) => match self.heap.get(a[i].heap_index())
                                        {
                                            HeapObj::Array(p) => (p[0], p[1]),
                                            _ => break,
                                        },
                                        _ => break,
                                    };
                                    self.map_set_fast(
                                        cidx,
                                        crate::vm::helpers_num2::normalize_zero(k),
                                        v,
                                    );
                                }
                            }
                            return Ok(());
                        }
                        PairSrc::Map(len) => {
                            if len > 0 {
                                self.admit_collection_fill(len)?;
                                if let HeapObj::Map { keys, vals } = self.heap.get_mut(cidx) {
                                    if keys.is_empty() && len > 4 {
                                        keys.reserve(len);
                                        vals.reserve(len);
                                    }
                                }
                                for i in 0..len {
                                    let (k, v) = match self.heap.get(sidx) {
                                        HeapObj::Map { keys, vals } => (keys[i], vals[i]),
                                        _ => break,
                                    };
                                    if !k.is_hole() {
                                        self.map_set_fast(
                                            cidx,
                                            crate::vm::helpers_num2::normalize_zero(k),
                                            v,
                                        );
                                    }
                                }
                            }
                            return Ok(());
                        }
                        PairSrc::No => {}
                    }
                }
            }
        }
        let adder_name = if pair { "set" } else { "add" };
        // Held from here: a getter can answer for the adder, and a caller's
        // new collection has no other root yet.
        self.with_host_roots(&[coll, iterable], |vm| {
            let adder = vm.get_member(coll, adder_name, coll)?;
            if !vm.is_callable(adder) {
                return Err(Thrown::join3("TypeError: ", &*adder_name, " is not a function"));
            }
            vm.push_host_root(adder);
            let iter = vm.get_iterator_object(iterable)?;
            vm.push_host_root(iter);
            vm.add_entries_steps(coll, adder, iter, pair)
        })
    }

    /// The steps of [`Self::add_entries_via_adder`]; the caller roots the
    /// collection, its adder and the iterator, and each step's entry and key
    /// have a root slot while the entry's next property is read.
    fn add_entries_steps(
        &mut self,
        coll: Value,
        adder: Value,
        iter: Value,
        pair: bool,
    ) -> Result<(), Thrown> {
        let slot = self.host_root_slot(Value::UNDEFINED);
        let key_slot = self.host_root_slot(Value::UNDEFINED);
        macro_rules! close_and_throw {
            ($e:expr) => {{
                self.iterator_close_quiet(iter);
                return Err($e);
            }};
        }
        let mut native_work = 0u64;
        loop {
            let entry = match self.iterator_step(iter)? {
                Some(e) => e,
                None => break,
            };
            native_work = native_work.saturating_add(1);
            if let Err(e) = self.bound_native_loop(native_work) {
                close_and_throw!(e);
            }
            if pair {
                if !self.is_object_value(entry) {
                    let msg = self.alloc_str("Iterator value is not an entry object".to_string());
                    let te = self.make_error(1, Some(msg));
                    self.pending_throw = Some(te);
                    close_and_throw!(Thrown::from_static(
                        "TypeError: Iterator value is not an entry object"
                    ));
                }
                self.host_result_roots[slot] = entry;
                let k = match self.get_index(entry, Value::int(0)) {
                    Ok(k) => k,
                    Err(e) => close_and_throw!(e),
                };
                self.host_result_roots[key_slot] = k;
                let v = match self.get_index(entry, Value::int(1)) {
                    Ok(v) => v,
                    Err(e) => close_and_throw!(e),
                };
                if let Err(e) = self.call_value(adder, coll, &[k, v]) {
                    close_and_throw!(e);
                }
            } else if let Err(e) = self.call_value(adder, coll, &[entry]) {
                close_and_throw!(e);
            }
        }
        Ok(())
    }

    /// IteratorClose 7.4.x. `strict` selects GetMethod semantics for the `return`
    /// method: when true (for-of/for-await break+normal, Iterator helpers), a
    /// PRESENT but non-callable `return` is a TypeError; when false (the eager
    /// destructuring drain in `iter_to_array`, which closes BEFORE the per-element
    /// defaults/targets run — so it cannot know the spec completion type yet), a
    /// non-callable `return` is skipped, preserving the original behaviour so a
    /// later default-expression throw is the value that propagates (the spec's
    /// "if completion is a throw completion, return completion").
    pub(crate) fn iterator_close_inner(&mut self, iter: Value, strict: bool) -> Result<(), Thrown> {
        if !iter.is_heap() {
            return Ok(());
        }
        // A generator's `return` resumes the suspended body with a RETURN completion
        // so any `finally` spanning the yield runs (GeneratorResume semantics) — not
        // a no-op. The {value,done} result is discarded. Only while a Get of
        // `return` finds the intrinsic: an own or prototype override is the
        // GetMethod below's, as for any iterator.
        match self.heap.get(iter.heap_index()) {
            HeapObj::Generator(_) if self.gen_method_pristine(iter.heap_index(), "return") => {
                return self.generator_close(iter.heap_index());
            }
            // A built-in iterable GetIterator left as itself is walked
            // positionally only after `builtin_iter_pristine` proved no
            // `return` reachable from its %XIteratorPrototype%, so closing it
            // is a no-op. Looking `return` up on the ITERABLE instead reached
            // `Array.prototype.return` / `String.prototype.return`, which no
            // real array or string iterator inherits.
            // …but only for the ITERABLE itself. A user `@@iterator` may hand
            // back an array (or string / TypedArray / Map / Set) carrying its
            // own `next`/`return` as an iterator object, and that `return` is
            // a real one a `break` must call.
            HeapObj::Array(_)
            | HeapObj::Str(_)
            | HeapObj::Cons { .. }
            | HeapObj::TypedArray { .. }
            | HeapObj::Map { .. }
            | HeapObj::Set(_)
                if !self.has_own_property(iter, "return") =>
            {
                return Ok(())
            }
            _ => {}
        }
        let r = self.with_host_roots(&[iter], |vm| {
            let ret = vm.get_prop(iter, "return")?;
            if ret.is_nullish() {
                return Ok(None);
            }
            if !vm.is_callable(ret) {
                if strict {
                    return Err(Thrown::from_static(
                        "TypeError: iterator return() is not callable",
                    ));
                }
                return Ok(None);
            }
            vm.call_value(ret, iter, &[]).map(Some)
        })?;
        let Some(r) = r else {
            return Ok(());
        };
        if !self.is_object_value(r) {
            return Err(Thrown::from_static(
                "TypeError: iterator return() result is not an object",
            ));
        }
        Ok(())
    }

    /// An array's elements as ITERATION produces them, which is not the same as
    /// its backing store.
    ///
    /// The array iterator reads each index with `Get`, so a hole is not carried
    /// through as a hole: it resolves against the prototype chain (`undefined`
    /// unless someone installed an indexed property on `Array.prototype`) and
    /// the consumer stores it with CreateDataProperty. Cloning the dense store
    /// verbatim instead propagates the hole SENTINEL, and the result is a sparse
    /// array where the spec requires a dense one — observable through `in`,
    /// `hasOwnProperty`, and every method that skips holes, which is why
    /// `[...Array(3)].map((_, i) => i)` returned three holes rather than
    /// `[0,1,2]`.
    ///
    /// The scan is the whole cost in the common case: a dense array (no hole
    /// anywhere) clones and returns, exactly as before.
    pub(crate) fn spread_array_elements(&mut self, arr_idx: u32) -> Result<Vec<Value>, Thrown> {
        // A VIRTUAL array's store is only a prefix of it: iterate its JS
        // length, each index by Get (an overlay element, a hole's inherited
        // value, or `undefined`). Cloning the store spread `new Array(2e6)` as
        // an empty array.
        if self.array_is_virtual(arr_idx) {
            let len = self.js_array_len(arr_idx);
            self.preflight_materialized_array(len)?;
            return self.array_elements_by_get(arr_idx, len, |_, i| i < len);
        }
        // An index redefined in the side table (an accessor above all)
        // overrides its dense slot, which still holds the old value: every
        // index by Get, against the length as each step of the iterator reads
        // it (a getter may grow or shrink the array).
        if self.arr_props.get(&arr_idx).is_some_and(|m| m.has_element_key()) {
            let len = self.js_array_len(arr_idx);
            self.preflight_materialized_array(len)?;
            return self.array_elements_by_get(arr_idx, len, |vm, i| i < vm.js_array_len(arr_idx));
        }
        if crate::vm::spread_arr_pool_enabled() {
            let dense_len = match self.heap.get(arr_idx) {
                HeapObj::Array(items) if !Value::any_hole(items) => Some(items.len()),
                HeapObj::Array(_) => None,
                _ => return Ok(Vec::new()),
            };
            if let Some(len) = dense_len {
                if len == 0 {
                    return Ok(Vec::new());
                }
                if len <= crate::heap::ARR_POOL_MAX_CAP {
                    let mut out = self.heap.take_arr_buf(len);
                    if let HeapObj::Array(items) = self.heap.get(arr_idx) {
                        out.extend_from_slice(items);
                    }
                    return Ok(out);
                }
            }
        }
        let len = match self.heap.get(arr_idx) {
            HeapObj::Array(items) => items.len(),
            _ => return Ok(Vec::new()),
        };
        self.charge_native_work(len as u64)?;
        let mut items = self.bulk_vec(len)?;
        if let HeapObj::Array(from) = self.heap.get(arr_idx) {
            items.extend_from_slice(from);
        }
        if !Value::any_hole(&items) {
            return Ok(items);
        }
        // Nothing in the chain has an index: a hole reads as `undefined`.
        if !self.array_proto_has_index
            && !self.proto_of.contains_key(&arr_idx)
            && self.realm_global_objs.is_empty()
        {
            for v in items.iter_mut().filter(|v| v.is_hole()) {
                *v = Value::UNDEFINED;
            }
            return Ok(items);
        }
        // An inherited getter can change the array, so its later elements are
        // read after it ran, as above.
        self.array_elements_by_get(arr_idx, items.len(), |vm, i| i < vm.js_array_len(arr_idx))
    }

    /// An array's elements read by Get, index by index while `more` says
    /// there is one: `len` is what the caller admitted, and a longer walk (a
    /// getter grew the array) is admitted as it goes. A getter runs user code
    /// between two elements, so they collect in a held list.
    fn array_elements_by_get(
        &mut self,
        arr_idx: u32,
        len: usize,
        more: impl Fn(&Self, usize) -> bool,
    ) -> Result<Vec<Value>, Thrown> {
        let arr = Value::heap(arr_idx);
        self.with_host_roots(&[arr], |vm| {
            let mut admitted = len;
            let out = vm.held_list(Vec::with_capacity(len.min(4096)));
            let mut i = 0;
            while more(vm, i) {
                if i >= admitted {
                    admitted = admitted.saturating_mul(2).max(i + 1);
                    vm.preflight_materialized_array(admitted)?;
                }
                let v = vm.get_index(arr, Value::num(i as f64))?;
                vm.held_push(out, v);
                i += 1;
            }
            Ok(vm.held_take(out))
        })
    }

    /// Drain an iterator with collection RUNNING: the values collected so far
    /// live in a rooted internal accumulator array, the iterator and its
    /// `next` in root slots, and each step's result object in a scratch slot
    /// while its `done` and `value` are read (either may be a getter). Holding
    /// the GC lock for the drain instead kept every step's result object alive
    /// until the drain ended — gigabytes for a drain near the materialization
    /// cap. `next` is `None` for a generator, which is resumed directly.
    fn drain_iterator_rooted(&mut self, iter: Value, next: Option<Value>) -> Result<Vec<Value>, Thrown> {
        let acc = self.heap.alloc(HeapObj::Array(Vec::new()));
        let base = self.host_result_roots.len();
        self.host_result_roots.extend_from_slice(&[
            iter,
            next.unwrap_or(Value::UNDEFINED),
            Value::heap(acc),
            Value::UNDEFINED,
        ]);
        let r = self.drain_iterator_steps(iter, next, acc, base + 3);
        let out = match self.heap.get_mut(acc) {
            HeapObj::Array(items) => std::mem::take(items),
            _ => Vec::new(),
        };
        self.host_result_roots.truncate(base);
        r.map(|()| out)
    }

    fn drain_iterator_steps(
        &mut self,
        iter: Value,
        next: Option<Value>,
        acc: u32,
        scratch: usize,
    ) -> Result<(), Thrown> {
        let mut n = 0usize;
        loop {
            // The accumulator is about to double.
            if n >= 8192 && n.is_power_of_two() {
                self.admit_bulk(n * 2, std::mem::size_of::<Value>())?;
            }
            let made = match next {
                Some(f) => self.iter_value_step(iter, f)?,
                None => None,
            };
            if let Some(step) = made {
                let Some(value) = step else { return Ok(()) };
                if let HeapObj::Array(items) = self.heap.get_mut(acc) {
                    items.push(value);
                }
                self.heap.write_barrier_val(acc, value);
                n += 1;
                if n > crate::vm::MAX_MATERIALIZED_ARRAY_LEN {
                    return Err(Thrown::from_static(
                        "RangeError: iterator produced more values than the engine's limit",
                    ));
                }
                self.instrument_drain_heap_check(n)?;
                continue;
            }
            let res = match next {
                Some(f) => {
                    let res = self.call_value(f, iter, &[])?;
                    // IteratorNext step 3: a non-object result is a TypeError.
                    if !self.is_object_value(res) {
                        return Err(Thrown::from_static(
                            "TypeError: iterator.next() returned a non-object",
                        ));
                    }
                    res
                }
                // A generator with the intrinsic `next` (the caller's
                // proof): its step as a value, without the result object
                // `next` would make and the two reads of it. Spreading a
                // generator made and read one per element.
                None => match self.generator_next_step(iter.heap_index())? {
                    Some(crate::vm::async_runtime::GenStep::Yield(value)) => {
                        if let HeapObj::Array(items) = self.heap.get_mut(acc) {
                            items.push(value);
                        }
                        self.heap.write_barrier_val(acc, value);
                        n += 1;
                        if n > crate::vm::MAX_MATERIALIZED_ARRAY_LEN {
                            return Err(Thrown::from_static(
                                "RangeError: iterator produced more values than the engine's limit",
                            ));
                        }
                        self.instrument_drain_heap_check(n)?;
                        continue;
                    }
                    Some(crate::vm::async_runtime::GenStep::Done(_)) => return Ok(()),
                    Some(crate::vm::async_runtime::GenStep::Raw(r)) => r,
                    None => Value::UNDEFINED,
                },
            };
            self.host_result_roots[scratch] = res;
            let done = self.get_prop(res, "done")?;
            if self.truthy(done) {
                return Ok(());
            }
            let value = self.get_prop(res, "value")?;
            if let HeapObj::Array(items) = self.heap.get_mut(acc) {
                items.push(value);
            }
            self.heap.write_barrier_val(acc, value);
            n += 1;
            if n > crate::vm::MAX_MATERIALIZED_ARRAY_LEN {
                return Err(Thrown::from_static(
                    "RangeError: iterator produced more values than the engine's limit",
                ));
            }
            self.instrument_drain_heap_check(n)?;
        }
    }

    pub(crate) fn iterate_to_vec(&mut self, v: Value) -> Result<Vec<Value>, Thrown> {
        // No GC lock here: the drains root their working set.
        // GetIterator hands back the value itself only for a built-in iterable
        // whose iteration is unobservable; everything else is an iterator.
        let it = self.get_iterator(v)?;
        self.iterator_to_vec(it)
    }

    /// IterableToList with the `@@iterator` method `m` already read — a
    /// spread site reads it once to choose between its inline built-in paths
    /// and this protocol drain, and GetIterator must not read it again.
    pub(crate) fn iterate_with_method(&mut self, v: Value, m: Value) -> Result<Vec<Value>, Thrown> {
        if !self.is_callable(m) {
            return Err(Thrown::join3("TypeError: ", &self.display(v), " is not iterable"));
        }
        let it = self.call_value(m, v, &[])?;
        if !self.is_object_value(it) {
            return Err(Thrown::from_static("TypeError: iterator is not an object"));
        }
        if matches!(self.heap.get(it.heap_index()), HeapObj::Generator(_)) {
            return self.iterator_to_vec(it);
        }
        // A method's result is always stepped through its `next` — even one
        // that happens to be an array or another built-in iterable.
        let next = self.with_host_roots(&[it], |vm| vm.get_prop(it, "next"))?;
        if !self.is_callable(next) {
            return Err(Thrown::from_static("TypeError: iterator.next is not a function"));
        }
        self.drain_via_next(it, next)
    }

    /// IteratorStep/IteratorValue until done, with the iterator record's
    /// `next` already read. Callers must NOT hold the GC lock: the drain
    /// accumulates into a rooted array so a long iteration stays collectable.
    fn drain_via_next(&mut self, it: Value, next: Value) -> Result<Vec<Value>, Thrown> {
        self.drain_iterator_rooted(it, Some(next))
    }

    /// Drain `v` — an iterator, or a built-in iterable GetIterator left as
    /// itself — into a Vec. The `next()` drains root their accumulator, and
    /// so does the one positional walk that can run user code.
    fn iterator_to_vec(&mut self, v: Value) -> Result<Vec<Value>, Thrown> {
        // A generator is drained eagerly via repeated next() (spread / Array.from
        // produce a buffer; an infinite generator hangs here, matching V8).
        if v.is_heap()
            && matches!(self.heap.get(v.heap_index()), HeapObj::Generator(_))
            && self.gen_method_pristine(v.heap_index(), "next")
        {
            return self.drain_iterator_rooted(v, None);
        }
        // A user iterator object (one with a `next()` method) or a built-in
        // Iterator: drain it. `HeapObj::Intl` is in the list for
        // %SegmentIterator% — the same reason `IterNext` carries it — because
        // without it `[...segmenter.segment(s)]` fell past this drain to the
        // positional plan below and reported the iterator "not iterable", even
        // though `for-of` over the same object worked. A generator whose `next`
        // was replaced is drained through it here too.
        if v.is_heap()
            && matches!(
                self.heap.get(v.heap_index()),
                HeapObj::Object(_)
                    | HeapObj::Proxy { .. }
                    | HeapObj::Iterator { .. }
                    | HeapObj::IterHelper(_)
                    | HeapObj::Intl { .. }
                    | HeapObj::Generator(_)
            )
        {
            let next = self.with_host_roots(&[v], |vm| vm.get_prop(v, "next"))?;
            if self.is_callable(next) {
                return self.drain_via_next(v, next);
            }
        }
        self.builtin_positional_elements(v)
    }

    /// `...rest` of a binding array pattern: every element of the value
    /// `iter_to_array` normalized — a fresh array, or a built-in whose
    /// iteration it already proved unobservable. That GetIterator is the
    /// pattern's one (a default initializer that patched the iterator
    /// prototype since must not be seen), so no `@@iterator` is read here.
    pub(crate) fn destructure_rest(&mut self, v: Value, start: usize) -> Result<Value, Thrown> {
        let mut elems = self.positional_iteration_elements(v)?;
        let start = start.min(elems.len());
        // The snapshot is private. Keep its allocation for short lists
        // and large tails, but don't pin a large buffer for a small tail.
        let rest = if start == elems.len() {
            Vec::new()
        } else if elems.capacity() <= 16 || start <= elems.len() / 2 {
            elems.drain(..start);
            elems
        } else {
            elems.split_off(start)
        };
        Ok(Value::heap(self.heap.alloc(HeapObj::Array(rest))))
    }

    /// The elements of a built-in iterable whose pristine protocol the caller
    /// has ALREADY proven, walked positionally — no second `@@iterator` read
    /// (which a getter would see). A detached or out-of-bounds TypedArray view
    /// still raises the TypeError its iterator would.
    pub(crate) fn positional_iteration_elements(&mut self, v: Value) -> Result<Vec<Value>, Thrown> {
        self.builtin_positional_elements(v)
    }

    /// The elements a built-in iterable yields through its pristine iterator,
    /// read positionally. Only an Array's walk can run user code (a hole's
    /// inherited getter); `spread_array_elements` roots what it has read.
    fn builtin_positional_elements(&mut self, v: Value) -> Result<Vec<Value>, Thrown> {
        // A string splits by CODE POINT, exactly — a lone surrogate is its own
        // one-unit string, as the String iterator yields it, not the U+FFFD
        // the lossy `char` view substituted.
        if let Some(cps) = self.string_iter_values(v, usize::MAX)? {
            return Ok(cps);
        }
        enum Plan {
            Vals(Vec<Value>),
            Pairs(Vec<(Value, Value)>),
            /// Deferred: materializing an array's elements can run a prototype
            /// getter for a hole, so it must happen outside the heap borrow.
            ArrayAt(u32),
            /// %ArrayIteratorPrototype%.next over a TypedArray: its CURRENT
            /// length (a length-tracking view follows its resizable buffer),
            /// and a TypeError once detached or out of bounds.
            TypedAt(u32),
        }
        if v.is_heap() {
            // A rope's code points are read off its flattened WTF-8 bytes.
            self.heap.flatten(v.heap_index());
        }
        let plan = if v.is_heap() {
            match self.heap.get(v.heap_index()) {
                HeapObj::Array(_) => Plan::ArrayAt(v.heap_index()),
                HeapObj::TypedArray { .. } => Plan::TypedAt(v.heap_index()),
                // A Set's tombstoned (deleted) slots are skipped, the dead
                // prefix in one move.
                HeapObj::Set(items) => {
                    let from = self.coll_dead_prefix(v.heap_index()).min(items.len());
                    Plan::Vals(items[from..].iter().copied().filter(|v| !v.is_hole()).collect())
                }
                HeapObj::Map { keys, vals } => {
                    let from = self.coll_dead_prefix(v.heap_index()).min(keys.len());
                    Plan::Pairs(
                        keys[from..]
                            .iter()
                            .copied()
                            .zip(vals[from..].iter().copied())
                            .filter(|(k, _)| !k.is_hole())
                            .collect(),
                    )
                }
                _ => {
                    return Err(Thrown::join3("TypeError: ", &self.display(v), " is not iterable"))
                }
            }
        } else {
            return Err(Thrown::join3("TypeError: ", &self.display(v), " is not iterable"));
        };
        Ok(match plan {
            Plan::Vals(v) => v,
            Plan::ArrayAt(idx) => self.spread_array_elements(idx)?,
            Plan::TypedAt(ta) => {
                let Some(n) = self.ta_effective_len(ta) else {
                    return Err(Thrown::from_static(
                        "TypeError: TypedArray is detached or out of bounds",
                    ));
                };
                self.admit_native_work((n as u64).saturating_mul(8))?;
                let mut out = self.bulk_vec(n)?;
                out.extend((0..n).map(|i| self.ta_element_get(ta, i)));
                out
            }
            Plan::Pairs(ps) => ps
                .into_iter()
                .map(|(k, v)| Value::heap(self.heap.alloc(HeapObj::Array(vec![k, v]))))
                .collect(),
        })
    }

    pub(crate) fn array_from(
        &mut self,
        this_ctor: Value,
        src: Value,
        mapfn: Value,
        this_arg: Value,
    ) -> Result<Value, Thrown> {
        // A given (non-undefined) mapfn must be callable; null/undefined source is
        // not coercible to an object (ToObject throws).
        if mapfn != Value::UNDEFINED && !self.is_callable(mapfn) {
            return Err(Thrown::from_static(
                "TypeError: Array.from mapfn is not a function",
            ));
        }
        if src.is_nullish() {
            return Err(Thrown::from_static(
                "TypeError: Array.from requires an array-like or iterable object",
            ));
        }
        let mapping = mapfn != Value::UNDEFINED;
        let is_array_global = if crate::vm::spread_array_fast_enabled()
            && self.array_ctor != 0
            && self.native_callee_realm.is_none()
            && this_ctor.is_heap()
            && this_ctor.heap_index() == self.array_ctor
        {
            true
        } else {
            let arr_proto_here = self.native_home(self.arr_proto);
            this_ctor.is_heap()
                && matches!(self.heap.get(this_ctor.heap_index()), HeapObj::Object(m)
                    if m.get("prototype").is_some_and(|p| p.is_heap() && p.heap_index() == arr_proto_here))
        };
        let custom_ctor = !is_array_global && self.is_constructor(this_ctor);
        // Fast unmapped shallow-clone for plain dense Arrays (including DOM
        // Array subclasses like `NodeList`/`NamedNodeMap` whose `@@iterator`
        // inherits pristine `%Array.prototype%[@@iterator]`) and `Set`s:
        // skips `get_prop("@@iterator")`, `host_result_roots`, and per-element
        // loop overhead in favour of one pooled bulk copy.
        if !mapping
            && !custom_ctor
            && self.obj_realm.is_empty()
            && self.native_callee_realm.is_none()
            && src.is_heap()
            && self.builtin_iter_fast(src, false)
        {
            let sidx = src.heap_index();
            let count = match self.heap.get(sidx) {
                HeapObj::Array(items) => items.len(),
                HeapObj::Set(items) => items.len(),
                _ => 0,
            };
            self.admit_bulk(count, std::mem::size_of::<Value>())?;
            match self.heap.get(sidx) {
                HeapObj::Array(_)
                    if (self.array_js_len.is_empty() || !self.array_js_len.has(sidx))
                        && (self.arguments_objs.is_empty() || !self.arguments_objs.has(sidx)) =>
                {
                    if let Some(dst) = self.heap.clone_dense_array_pooled(sidx) {
                        return Ok(Value::heap(dst));
                    }
                }
                HeapObj::Set(_) => {
                    if let Some(dst) = self.heap.clone_set_to_array_pooled(sidx) {
                        return Ok(Value::heap(dst));
                    }
                }
                #[cfg(not(feature = "safe-sandbox"))]
                HeapObj::Str(_) | HeapObj::Cons { .. } => {
                    self.heap.flatten(sidx);
                    let ascii_len = match self.heap.get(sidx) {
                        HeapObj::Str(js) if js.is_ascii() => Some(js.as_bytes().len()),
                        _ => None,
                    };
                    if let Some(len) = ascii_len {
                        let mut elems = if len <= crate::heap::ARR_POOL_MAX_CAP {
                            self.heap.take_arr_buf(len)
                        } else {
                            self.bulk_vec(len)?
                        };
                        if let HeapObj::Str(js) = self.heap.get(sidx) {
                            elems.extend(js.as_bytes().iter().map(|&b| Value::heap(b as u32)));
                        }
                        return Ok(Value::heap(self.heap.alloc_array_settled(elems)));
                    }
                }
                _ => {}
            }
        }
        // Direct zero-wrapper drain for `Array.from(str.matchAll(re))`.
        if !mapping
            && !custom_ctor
            && self.obj_realm.is_empty()
            && self.native_callee_realm.is_none()
            && !self.regexp_string_iters.is_empty()
            && (!crate::vm::proxy_regexp::matchall_drain_fast_enabled()
                || (src.is_heap()
                    && matches!(self.heap.get(src.heap_index()), HeapObj::Iterator { .. })))
        {
            if let Some(res) = self.regexp_string_iter_drain_to_vec(src) {
                let elems = res?;
                return Ok(Value::heap(self.heap.alloc_array_settled(elems)));
            }
        }
        // usingIterator = GetMethod(items, @@iterator): one observable Get; a
        // non-callable non-nullish @@iterator is a TypeError.
        let using_iter = self.get_prop(src, "@@iterator")?;
        if !using_iter.is_nullish() && !self.is_callable(using_iter) {
            return Err(Thrown::from_static("TypeError: @@iterator is not a function"));
        }
        if self.is_callable(using_iter) {
            // Iterator path, in spec order: A = Construct(C) — NO arguments —
            // BEFORE the iterator is obtained; then drive next() manually with
            // mapfn interleaved per element (its mutations of the source are
            // observed) and IteratorClose on an abrupt mapfn/define.
            if !custom_ctor && self.array_from_steps_itself(src, using_iter) {
                return self.array_from_dense(src.heap_index(), mapfn, this_arg);
            }
            return self.with_host_roots(&[src, using_iter], |vm| {
                let dest = if custom_ctor {
                    Some(vm.construct(this_ctor, &[])?)
                } else {
                    None
                };
                vm.push_host_root(dest.unwrap_or(Value::UNDEFINED));
                let iter = vm.call_value(using_iter, src, &[])?;
                if !vm.is_object_value(iter) {
                    return Err(Thrown::from_static("TypeError: iterator is not an object"));
                }
                vm.push_host_root(iter);
                let next_fn = vm.get_prop(iter, "next")?;
                vm.array_from_iterator(dest, iter, next_fn, mapfn, this_arg)
            });
        }
        // NOTE: reaching here means GetMethod(items, @@iterator) was UNDEFINED, so
        // the array-like path below is the only one the spec allows — even for a
        // String/Set/Map/TypedArray/generator. There used to be an internal
        // positional drain here for those kinds, from a time when their prototypes
        // carried no visible @@iterator; they all expose a real one now, so the
        // drain could only ever fire once a test had DELETED @@iterator, which is
        // precisely when it must not:
        //   delete String.prototype[Symbol.iterator];
        //   Array.from("𝄞")   // ["\uD834","\uDD1E"], not ["\u{1D11E}"]
        //   Array.from(new Set([1,2]))   // [] — a Set has no `length`
        // (staging/sm/Array/from_string.js).
        //
        // Array-like path: arrayLike = ToObject(items); len = ToLength(Get(O,
        // 'length')); elements are read live and DEFINED on the result
        // (CreateDataPropertyOrThrow — a non-extensible receiver or a
        // non-configurable index throws; a writable:false one is redefined).
        let obj = self.to_object(src)?;
        let ctor = custom_ctor.then_some(this_ctor);
        self.with_host_roots(&[obj], |vm| vm.array_from_array_like(ctor, obj, mapfn, this_arg))
    }

    /// `Array.from`'s array-like path: `obj`'s `length` and indices read by
    /// Get, mapped, and defined on `new ctor(length)` or on a fresh Array. The
    /// caller roots `obj`; the elements so far live in a held list.
    fn array_from_array_like(
        &mut self,
        ctor: Option<Value>,
        obj: Value,
        mapfn: Value,
        this_arg: Value,
    ) -> Result<Value, Thrown> {
        let mapping = mapfn != Value::UNDEFINED;
        let len_v = self.get_prop(obj, "length")?;
        let n_i = self.to_integer_or_zero(len_v)?;
        let n = if n_i > 0 {
            (n_i as u64).min((1u64 << 53) - 1)
        } else {
            0
        };
        // A custom Array.from constructor may return an ordinary object, so
        // neither the dense-array ceiling nor the VM heap poll bounds the
        // property-by-property loop below.  Reject hostile array-like lengths
        // before they become one uninterruptible native operation.  Keep the
        // value as u64 until after this check: narrowing first would wrap on
        // wasm32 and could turn 2^32 into a zero-length operation.
        self.preflight_native_iteration_work(n)?;
        let n = usize::try_from(n)
            .map_err(|_| Thrown::from_static("RangeError: array-like length exceeds the engine limit"))?;
        if let Some(ctor) = ctor {
            let a = self.construct(ctor, &[Value::num(n as f64)])?;
            self.push_host_root(a);
            for i in 0..n {
                let v = self.get_index(obj, Value::num(i as f64))?;
                let mapped = if mapping {
                    self.call_value(mapfn, this_arg, &[v, Value::num(i as f64)])?
                } else {
                    v
                };
                self.create_data_property_or_throw(a, i as u64, mapped)?;
            }
            self.set_prop(a, "length", Value::num(n as f64), true)?;
            return Ok(a);
        }
        self.preflight_materialized_array(n)?;
        let out = self.held_list(Vec::with_capacity(n.min(4096)));
        // A compiled mapping function runs over one reused window, as an
        // array builtin's callback does (`Array.from({ length: n }, f)`).
        let (native, win) = if mapping {
            self.open_cb_window(mapfn, this_arg)
        } else {
            (None, self.regs.len())
        };
        let mut failed = None;
        for i in 0..n {
            let step = self.get_index(obj, Value::num(i as f64)).and_then(|v| {
                if mapping {
                    self.run_cb_elem(&native, win, mapfn, &[v, Value::num(i as f64)], this_arg)
                } else {
                    Ok(v)
                }
            });
            match step {
                Ok(mapped) => self.held_push(out, mapped),
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }
        self.regs.truncate(win);
        match failed {
            Some(e) => Err(e),
            None => {
                let out = self.held_take(out);
                Ok(self.alloc_array_current_realm(out))
            }
        }
    }

    /// Whether `Array.from(src)` can step `src` itself instead of driving an
    /// iterator object: a real Array with no element overlay, no mapped
    /// `arguments` and no virtual length, whose `@@iterator` Get yielded the
    /// intrinsic and whose iterator prototype still has the intrinsic `next`
    /// (read once, when the iterator would be made). The same proof
    /// `Promise.all` steps an array under.
    fn array_from_steps_itself(&self, src: Value, using_iter: Value) -> bool {
        src.is_heap()
            && matches!(self.heap.get(src.heap_index()), HeapObj::Array(_))
            && self.array_steps_dense(src.heap_index())
            && using_iter.bits() == self.default_array_iter.bits()
            && match self.heap.get(self.array_iter_proto) {
                HeapObj::Object(p) => p.get("next") == Some(self.default_array_iter_next),
                _ => false,
            }
    }

    /// Whether the Array at `idx` answers an index read from its dense store
    /// alone, right now.
    #[inline]
    fn array_steps_dense(&self, idx: u32) -> bool {
        !self.array_elements_overlaid(idx)
            && !self.arguments_objs.contains_key(&idx)
            && !self.array_js_len.contains_key(&idx)
    }

    /// `Array.from(array[, mapfn])` for a source [`Self::array_from_steps_itself`]
    /// admits, building a plain Array: the intrinsic array iterator's steps
    /// taken here, on the live array, with no iterator object, no result
    /// object per step and no `next` call.
    ///
    /// Each step is the iterator's: past the live length it is done;
    /// otherwise the element is read with [[Get]] (a hole, or an array the
    /// mapping function has since given an accessor or a virtual length,
    /// takes the generic read). The iterator object is unobservable until
    /// the mapping function throws, when `IteratorClose` looks `return` up
    /// on it: a real one is made then and closed, so a `return` someone put
    /// on the iterator prototypes is still found and called.
    ///
    /// The driven protocol cost a `next` call, a result object and two
    /// property reads per element: eight times what Node pays for
    /// `Array.from(arr, f)`.
    fn array_from_dense(&mut self, src: u32, mapfn: Value, this_arg: Value) -> Result<Value, Thrown> {
        let mapping = mapfn != Value::UNDEFINED;
        let acc = self.heap.alloc(HeapObj::Array(Vec::new()));
        // Collection runs: the source, the function and its `this`, the
        // accumulator and the current element are roots.
        let base = self.host_result_roots.len();
        self.host_result_roots.extend_from_slice(&[
            Value::heap(src),
            mapfn,
            this_arg,
            Value::heap(acc),
            Value::UNDEFINED,
        ]);
        let (native, win) = if mapping {
            self.open_cb_window(mapfn, this_arg)
        } else {
            (None, self.regs.len())
        };
        let mut k: usize = 0;
        let outcome = loop {
            let direct = match self.heap.get(src) {
                HeapObj::Array(items) if self.array_steps_dense(src) => {
                    if k >= items.len() {
                        break Ok(());
                    }
                    Some(items[k]).filter(|v| !v.is_hole())
                }
                _ => None,
            };
            let value = match direct {
                Some(v) => v,
                None => {
                    if k >= self.js_array_len(src) {
                        break Ok(());
                    }
                    // The iterator's own Get: its throw is `next`'s, which
                    // leaves the iterator done, so nothing is closed.
                    match self.get_index(Value::heap(src), Value::num(k as f64)) {
                        Ok(v) => v,
                        Err(e) => break Err(e),
                    }
                }
            };
            self.host_result_roots[base + 4] = value;
            // An abrupt step after the element was produced closes the
            // iterator: made now, since nothing could see it before.
            macro_rules! close_and_throw {
                ($e:expr) => {{
                    let iter = Value::heap(self.heap.alloc(HeapObj::Iterator {
                        items: Vec::new(),
                        index: k + 1,
                        proto: self.array_iter_proto,
                        live: Some((src, 1)),
                    }));
                    self.host_result_roots[base + 4] = iter;
                    self.iterator_close_quiet(iter);
                    break Err($e);
                }};
            }
            let mapped = if mapping {
                match self.run_cb_elem(&native, win, mapfn, &[value, Value::num(k as f64)], this_arg) {
                    Ok(v) => v,
                    Err(e) => close_and_throw!(e),
                }
            } else {
                value
            };
            if k >= crate::vm::MAX_MATERIALIZED_ARRAY_LEN {
                break Err(Thrown::from_static(
                    "RangeError: iterator produced more values than the engine's limit",
                ));
            }
            if let Err(e) = self.reserve_array_store(acc, 1) {
                close_and_throw!(e);
            }
            if let HeapObj::Array(items) = self.heap.get_mut(acc) {
                items.push(mapped);
            }
            self.heap.write_barrier_val(acc, mapped);
            if let Err(e) = self.instrument_drain_heap_check(k + 1) {
                close_and_throw!(e);
            }
            k += 1;
        };
        self.regs.truncate(win);
        let result = outcome.map(|()| {
            let out = match self.heap.get_mut(acc) {
                HeapObj::Array(items) => std::mem::take(items),
                _ => Vec::new(),
            };
            self.alloc_array_current_realm(out)
        });
        self.host_result_roots.truncate(base);
        result
    }

    /// `Array.from`'s iterator loop, with collection running: the
    /// receiver-constructed `dest`, the iterator, `next`, the mapping function
    /// and its `this`, the dense accumulator and the current step's result and
    /// value live in root slots (see `drain_iterator_rooted`).
    fn array_from_iterator(
        &mut self,
        dest: Option<Value>,
        iter: Value,
        next_fn: Value,
        mapfn: Value,
        this_arg: Value,
    ) -> Result<Value, Thrown> {
        let acc = self.heap.alloc(HeapObj::Array(Vec::new()));
        let base = self.host_result_roots.len();
        self.host_result_roots.extend_from_slice(&[
            dest.unwrap_or(Value::UNDEFINED),
            iter,
            next_fn,
            mapfn,
            this_arg,
            Value::heap(acc),
            Value::UNDEFINED,
            Value::UNDEFINED,
        ]);
        let r = self
            .array_from_iterator_steps(dest, iter, next_fn, mapfn, this_arg, acc, base + 6)
            .and_then(|k| match dest {
                Some(a) => {
                    self.set_prop(a, "length", Value::num(k as f64), true)?;
                    Ok(a)
                }
                // No constructor receiver → ArrayCreate(0) in the realm of the
                // `from` built-in running now: `var f = other.Array.from; f([1])`
                // yields an array whose prototype is the OTHER realm's.
                None => {
                    let out = match self.heap.get_mut(acc) {
                        HeapObj::Array(items) => std::mem::take(items),
                        _ => Vec::new(),
                    };
                    Ok(self.alloc_array_current_realm(out))
                }
            });
        self.host_result_roots.truncate(base);
        r
    }

    /// The steps of [`Self::array_from_iterator`]; returns the element count.
    #[allow(clippy::too_many_arguments)]
    fn array_from_iterator_steps(
        &mut self,
        dest: Option<Value>,
        iter: Value,
        next_fn: Value,
        mapfn: Value,
        this_arg: Value,
        acc: u32,
        scratch: usize,
    ) -> Result<usize, Thrown> {
        let mapping = mapfn != Value::UNDEFINED;
        let is_intrinsic_next = iter.is_heap()
            && next_fn.is_heap()
            && matches!(
                self.heap.get(next_fn.heap_index()),
                HeapObj::Native(n) if *n == crate::vm::native::ITER_NEXT
            );
        let (native_cb, win) = if mapping && dest.is_none() {
            self.open_cb_window(mapfn, this_arg)
        } else {
            (None, self.regs.len())
        };
        let mut k: usize = 0;
        let outcome = loop {
            if is_intrinsic_next && self.heap.gc_requested() {
                self.maybe_gc();
            }
            let k_value = if is_intrinsic_next {
                let it_idx = iter.heap_index();
                let direct = if let Some(step) = self.regexp_string_iter_step(it_idx) {
                    Some(step)
                } else if let Some(step) = self.array_iter_step(it_idx) {
                    Some(step)
                } else {
                    match self.collection_iter_step(it_idx) {
                        Ok(Some(pair)) => Some(Ok(pair)),
                        Ok(None) => None,
                        Err(e) => Some(Err(e)),
                    }
                };
                match direct {
                    Some(Ok((_, true))) => break Ok(k),
                    Some(Ok((v, false))) => v,
                    Some(Err(e)) => break Err(e),
                    None => {
                        let result = match self.call_value(next_fn, iter, &[]) {
                            Ok(v) => v,
                            Err(e) => break Err(e),
                        };
                        if !self.is_object_value(result) {
                            break Err(Thrown::from_static(
                                "TypeError: iterator result is not an object",
                            ));
                        }
                        self.host_result_roots[scratch] = result;
                        let done = match self.get_prop(result, "done") {
                            Ok(v) => v,
                            Err(e) => break Err(e),
                        };
                        if self.truthy(done) {
                            break Ok(k);
                        }
                        match self.get_prop(result, "value") {
                            Ok(v) => v,
                            Err(e) => break Err(e),
                        }
                    }
                }
            } else if let Some(step) = match self.iter_value_step(iter, next_fn) {
                Ok(step) => step,
                Err(e) => break Err(e),
            } {
                match step {
                    Some(v) => v,
                    None => break Ok(k),
                }
            } else {
                let result = match self.call_value(next_fn, iter, &[]) {
                    Ok(v) => v,
                    Err(e) => break Err(e),
                };
                if !self.is_object_value(result) {
                    break Err(Thrown::from_static(
                        "TypeError: iterator result is not an object",
                    ));
                }
                self.host_result_roots[scratch] = result;
                let done = match self.get_prop(result, "done") {
                    Ok(v) => v,
                    Err(e) => break Err(e),
                };
                if self.truthy(done) {
                    break Ok(k);
                }
                match self.get_prop(result, "value") {
                    Ok(v) => v,
                    Err(e) => break Err(e),
                }
            };
            self.host_result_roots[scratch + 1] = k_value;
            // IteratorClose(iteratorRecord, throwCompletion) discards ANY
            // completion the close produces — including the one from
            // GetMethod(iterator, "return") — and rethrows the original. The
            // thrown VALUE lives in `pending_throw`, so it has to be banked
            // across the close: without that, a `return` accessor that itself
            // throws overwrote it and `Array.from` reported "return getter
            // throws" instead of the defineProperty failure that actually
            // aborted the loop (staging/sm/Array/from-iterator-close.js).
            macro_rules! close_and_throw {
                ($e:expr) => {{
                    self.iterator_close_quiet(iter);
                    break Err($e);
                }};
            }
            let mapped = if mapping {
                let res = if dest.is_none() {
                    self.run_cb_elem(&native_cb, win, mapfn, &[k_value, Value::num(k as f64)], this_arg)
                } else {
                    self.call_value(mapfn, this_arg, &[k_value, Value::num(k as f64)])
                };
                match res {
                    Ok(v) => v,
                    Err(e) => close_and_throw!(e),
                }
            } else {
                k_value
            };
            self.host_result_roots[scratch + 1] = mapped;
            match dest {
                Some(a) => {
                    if let Err(e) =
                        self.preflight_native_iteration_work((k as u64).saturating_add(1))
                    {
                        close_and_throw!(e);
                    }
                    if let Err(e) = self.create_data_property_or_throw(a, k as u64, mapped) {
                        close_and_throw!(e);
                    }
                }
                None => {
                    if k >= crate::vm::MAX_MATERIALIZED_ARRAY_LEN {
                        break Err(Thrown::from_static(
                            "RangeError: iterator produced more values than the engine's limit",
                        ));
                    }
                    if let Err(e) = self.reserve_array_store(acc, 1) {
                        close_and_throw!(e);
                    }
                    if let HeapObj::Array(items) = self.heap.get_mut(acc) {
                        items.push(mapped);
                    }
                    self.heap.write_barrier_val(acc, mapped);
                    if let Err(e) = self.instrument_drain_heap_check(k + 1) {
                        close_and_throw!(e);
                    }
                }
            }
            k += 1;
        };
        self.regs.truncate(win);
        outcome
    }
}

env_off_switch! {
    /// `ZIPP_NO_ASSIGN_PLAIN=1` sends every `Object.assign` source through the
    /// general loop again (`Vm::object_assign_plain`'s same-binary A/B).
    fn assign_plain_enabled() = "ZIPP_NO_ASSIGN_PLAIN"
}
