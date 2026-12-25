// Split out of the former monolithic parent file by tools/split_rs.py.
// Pure code move: `use super::*` keeps the parent module's imports in
// scope, and items are widened to pub(crate) so the pieces still see
// each other. No logic changed.
#![allow(unused_imports)]
use super::*;

env_off_switch! {
    /// `ZIPP_NO_ENUM_KEYS_POOL=1`: skip the empty-shape shortcut and pooled
    /// snapshot buffer for `Object.keys` and `for-in`.
    fn enum_keys_pool_enabled() = "ZIPP_NO_ENUM_KEYS_POOL"
}

env_off_switch! {
    /// `ZIPP_NO_FORIN_LISTS=1`: every for-in makes a list of its own.
    fn for_in_lists_enabled() = "ZIPP_NO_FORIN_LISTS"
}

env_off_switch! {
    /// `ZIPP_NO_ENUM_HOIST=1` restores the per-dense-slot `array_index_override`
    /// probe that `object_enum_own` used to pay. See the comment at its call site
    /// for why hoisting it is sound; this exists purely so the change is A/B-able
    /// and bisectable on one binary.
    #[inline]
    fn enum_hoist_enabled() = "ZIPP_NO_ENUM_HOIST"
}

/// `Vm::key_str_cache`'s bounds: keys longer than this are not kept (a
/// property named by a long computed string is rarely enumerated twice), and
/// past this many entries new keys get fresh strings as before. 8,192 keys
/// of at most 64 bytes with their heap strings are under 2 MiB.
const KEY_STR_CACHE_MAX_BYTES: usize = 64;
const KEY_STR_CACHE_MAX_ENTRIES: usize = 8192;

/// `Vm::index_key_strs`' bound: arrays up to this length enumerate their
/// keys from it, a quarter of `key_str_cache` at most.
const INDEX_KEY_STRS_MAX: usize = 2048;

/// `Vm::key_value_front`'s size: a direct-mapped cache in front of
/// `key_str_cache` for keys of at most 16 bytes.
pub(crate) const KEY_VALUE_FRONT_SLOTS: usize = 256;

/// One entry of `Vm::key_value_front`: the key of `len` bytes, held
/// zero-padded in `w0`/`w1` (`ic::key_words`), and its string from
/// `key_str_cache`. `len == u32::MAX` matches no key.
#[derive(Clone, Copy)]
pub(crate) struct KeyValueFront {
    len: u32,
    w0: u64,
    w1: u64,
    value: Value,
}

impl KeyValueFront {
    pub(crate) const EMPTY: KeyValueFront = KeyValueFront { len: u32::MAX, w0: 0, w1: 0, value: Value::UNDEFINED };
}

#[inline(always)]
fn key_value_front_index(w0: u64, w1: u64, len: usize) -> usize {
    let h = (w0 ^ w1.rotate_left(29) ^ len as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (h >> (64 - KEY_VALUE_FRONT_SLOTS.trailing_zeros())) as usize
}

/// `Vm::enum_key_cache`'s bound: the shape ids it has a slot for. Shapes
/// themselves are bounded (`shape::SHAPE_MAX`); an id past this would build
/// its list each time as before.
const ENUM_KEY_CACHE_MAX_SHAPES: usize = crate::shape::SHAPE_MAX + 1;

impl<'p> Vm<'p> {
    /// EnumerableOwnProperties (Object.keys / values / entries).
    ///
    /// Values and entries read each property with [[Get]], which can run a
    /// getter or a Proxy trap — guest code that allocates and reaches safe
    /// points. The result array is only allocated at the end, so every value
    /// and `[key, value]` pair produced so far (and a Proxy's key list) is
    /// parked on the host-root stack for the whole walk; `obj` itself may be a
    /// fresh ToObject wrapper.
    pub(crate) fn object_enum_own(&mut self, obj: Value, what: EnumWhat) -> Result<Value, Thrown> {
        if obj.is_heap() {
            let idx = obj.heap_index();
            if let Some(m) = self.plain_enum_map(idx) {
                if matches!(what, EnumWhat::Keys) && m.shape_guardable() {
                    let shape = m.shape();
                    if let Some(keys) = self.shaped_keys_array(idx, shape) {
                        return Ok(keys);
                    }
                }
                #[cfg(not(feature = "safe-sandbox"))]
                if let Some(v) = self.shaped_values_quick(idx, what) {
                    return Ok(v);
                }
                if let Some(v) = self.plain_data_enum(idx, what) {
                    return Ok(v);
                }
            }
            if let Some(v) = self.dense_array_enum(obj.heap_index(), what) {
                return Ok(v);
            }
        }
        self.with_host_roots(&[obj], |vm| vm.object_enum_own_inner(obj, what))
    }

    /// The enumerable own string keys of the plain object `idx`, whose layout
    /// is `shape`, as a new array.
    fn shaped_keys_array(&mut self, idx: u32, shape: u32) -> Option<Value> {
        // A few keys listed before for this shape go straight into a ready
        // array.
        #[cfg(not(feature = "safe-sandbox"))]
        if self.native_callee_realm.is_none() {
            let keys = Self::shape_enum_keys(&self.enum_key_cache, shape);
            if let Some(keys) = keys.filter(|k| k.len() <= crate::heap::READY_ARRAY_CAP) {
                if let Some(arr) = self.heap.alloc_array_ready(keys) {
                    return Some(Value::heap(arr));
                }
            }
        }
        let out = self.shaped_own_enum_keys(idx, shape, &[])?;
        Some(self.alloc_array_current_realm(out))
    }

    /// The keys listed before for `shape`.
    #[inline]
    fn shape_enum_keys(cache: &[Option<Box<[Value]>>], shape: u32) -> Option<&[Value]> {
        if shape == crate::shape::EMPTY {
            return Some(&[]);
        }
        cache.get(shape as usize)?.as_deref()
    }

    /// `Object.getOwnPropertyNames` of a plain object whose every property is
    /// a default data property, so that its names are the keys `Object.keys`
    /// lists; with `symbols`, `Reflect.ownKeys` of one with no Symbol key.
    /// `None` for any other object.
    pub(super) fn plain_own_names(&mut self, obj: Value, symbols: bool) -> Option<Value> {
        if !obj.is_heap() {
            return None;
        }
        let idx = obj.heap_index();
        if idx == self.arr_proto || idx == self.fn_proto {
            return None;
        }
        let m = self.plain_enum_map(idx)?;
        if m.may_deviate_attrs() || !m.shape_guardable() {
            return None;
        }
        let (shape, n) = (m.shape(), m.slots().len());
        if symbols && Self::shape_enum_keys(&self.enum_key_cache, shape).is_none_or(|keys| keys.len() != n) {
            // Listed for the first time, or with keys that are no strings.
            self.cache_enum_keys(idx, shape as usize)?;
            if Self::shape_enum_keys(&self.enum_key_cache, shape)?.len() != n {
                return None;
            }
        }
        self.shaped_keys_array(idx, shape)
    }

    /// `Object.values` / `entries` of a plain object of a few properties, all
    /// default data properties named by strings that are no indices (so that
    /// the slots are in the order of the listing), once its keys have been
    /// listed: into ready arrays.
    #[cfg(not(feature = "safe-sandbox"))]
    fn shaped_values_quick(&mut self, idx: u32, what: EnumWhat) -> Option<Value> {
        const CAP: usize = crate::heap::READY_ARRAY_CAP;
        let HeapObj::Object(m) = self.heap.get(idx) else {
            return None;
        };
        let n = m.slots().len();
        if n > CAP
            || m.may_deviate_attrs()
            || m.has_element_key()
            || !m.shape_guardable()
            || self.native_callee_realm.is_some()
        {
            return None;
        }
        let mut vals = [Value::UNDEFINED; CAP];
        for (i, v) in vals.iter_mut().enumerate().take(n) {
            *v = m.val_at(i);
            if v.is_uninitialized() {
                return None;
            }
        }
        let shape = m.shape();
        if Self::shape_enum_keys(&self.enum_key_cache, shape).is_none() {
            self.cache_enum_keys(idx, shape as usize)?;
        }
        let mut keys = [Value::UNDEFINED; CAP];
        let listed = Self::shape_enum_keys(&self.enum_key_cache, shape)?;
        if listed.len() != n {
            return None;
        }
        for (k, listed) in keys.iter_mut().zip(listed) {
            *k = *listed;
        }
        if matches!(what, EnumWhat::Entries) {
            for (k, v) in keys.into_iter().zip(&mut vals).take(n) {
                *v = Value::heap(self.heap.alloc_array_ready(&[k, *v])?);
            }
        }
        self.heap.alloc_array_ready(&vals[..n]).map(Value::heap)
    }

    /// `Object.getOwnPropertyDescriptor(obj, key)` for a flat string or a
    /// Symbol key of an ordinary object, whose properties are all in its map.
    /// `None`, with nothing done, for any other.
    pub(crate) fn plain_own_descriptor(&mut self, obj: Value, key: Value) -> Option<Value> {
        if !obj.is_heap() || !key.is_heap() {
            return None;
        }
        let idx = obj.heap_index();
        if idx == self.arr_proto || idx == self.fn_proto {
            return None;
        }
        let m = self.plain_enum_map(idx)?;
        let key = match self.heap.get(key.heap_index()) {
            HeapObj::Str(js) if js.is_wellformed() && !js.as_bytes().starts_with(b"@@") => js.as_str_wf(),
            HeapObj::Symbol { prop_key, .. } => prop_key.as_str(),
            _ => return None,
        };
        let Some(at) = self.own_pos(m, key) else {
            return Some(Value::UNDEFINED);
        };
        let (a, v) = (m.attr_at(at), m.val_at(at));
        if v.is_uninitialized() {
            return None;
        }
        Some(if a.accessor {
            self.make_accessor_descriptor(v, a.setter, a.enumerable, a.configurable)
        } else {
            self.make_data_descriptor(v, a.writable, a.enumerable, a.configurable)
        })
    }

    /// `Object.keys` / `values` of an Array whose own properties are its
    /// present dense elements alone: no side table (no named property, no
    /// `defineProperty`'d index, no sparse overlay), no compact match-result
    /// names, not an `arguments` object. Its keys are the indices of the
    /// elements that are not holes, as the shared index strings, and its
    /// values those elements; no getter can run, so nothing changes between
    /// the reads. The general Array arm formatted each index and looked its
    /// text up in `key_str_cache`: 14 ns a key against V8's 6. `None` for
    /// any other receiver, entries, and an array longer than the index table.
    fn dense_array_enum(&mut self, idx: u32, what: EnumWhat) -> Option<Value> {
        if matches!(what, EnumWhat::Entries)
            || (!self.arr_props.is_empty() && self.arr_props.contains_key(&idx))
            || (!self.regexp_result_props.is_empty() && self.regexp_result_props.contains_key(&idx))
            || (!self.arguments_objs.is_empty() && self.arguments_objs.contains_key(&idx))
        {
            return None;
        }
        let len = match self.heap.get(idx) {
            HeapObj::Array(items) => items.len(),
            _ => return None,
        };
        if matches!(what, EnumWhat::Keys) && !self.index_key_strs_upto(len) {
            return None;
        }
        self.charge_listed_keys(len);
        let out: Vec<Value> = match self.heap.get(idx) {
            HeapObj::Array(items) => {
                let present = items.iter().enumerate().filter(|(_, v)| !v.is_hole());
                match what {
                    EnumWhat::Keys => present.map(|(i, _)| self.index_key_strs[i]).collect(),
                    _ => present.map(|(_, v)| *v).collect(),
                }
            }
            _ => return None,
        };
        Some(self.alloc_array_current_realm(out))
    }

    /// Make `index_key_strs` cover the indices `0..len` with `key_str_cache`'s
    /// strings for their texts. `false` when it cannot: `len` past
    /// `INDEX_KEY_STRS_MAX`, or the cache full before an index's text got in
    /// (the strings it handed out stay valid either way).
    pub(crate) fn index_key_strs_upto(&mut self, len: usize) -> bool {
        if len > INDEX_KEY_STRS_MAX {
            return false;
        }
        while self.index_key_strs.len() < len {
            let k = self.index_key_strs.len().to_string();
            let v = self.alloc_key_str(k.clone());
            // Only a string `key_str_cache` holds may be kept: it is what
            // keeps the string alive.
            if self.cached_key_str(&k) != Some(v) {
                return false;
            }
            self.index_key_strs.push(v);
        }
        true
    }

    /// `Object.keys` / `values` / `entries` of a plain object whose every
    /// property is a default data property (enumerable, writable,
    /// configurable, no accessor): its own string keys in spec order, as
    /// key strings, and their slots' values, in one walk. No getter can run
    /// between the reads, so the general path's key snapshot and per-key
    /// descriptor re-read can only agree with it. That path copied every
    /// key, found each again by its text and read it with [[Get]]: a
    /// dictionary of 1,800 keys paid three hash lookups and a malloc a key,
    /// on every call. `None` for any other object.
    fn plain_data_enum(&mut self, idx: u32, what: EnumWhat) -> Option<Value> {
        let keys_wanted = !matches!(what, EnumWhat::Values);
        let mut misses: Vec<(usize, String)> = Vec::new();
        let mut keys: Vec<Value> = Vec::new();
        let mut vals: Vec<Value> = Vec::new();
        match self.heap.get(idx) {
            HeapObj::Object(m) if !m.may_deviate_attrs() && m.class.is_none() => {
                for i in spec_key_order_map(m) {
                    let k = m.key_at(i);
                    if is_hidden_key(k) {
                        continue;
                    }
                    let v = m.val_at(i);
                    if v.is_uninitialized() {
                        return None;
                    }
                    if keys_wanted {
                        match self.cached_key_str(k) {
                            Some(kv) => keys.push(kv),
                            None => {
                                misses.push((keys.len(), k.to_owned()));
                                keys.push(Value::UNDEFINED);
                            }
                        }
                    }
                    vals.push(v);
                }
            }
            _ => return None,
        }
        self.charge_listed_keys(vals.len());
        for (pos, k) in misses {
            keys[pos] = self.alloc_key_str(k);
        }
        let out = match what {
            EnumWhat::Keys => keys,
            EnumWhat::Values => vals,
            EnumWhat::Entries => {
                let mut pairs = Vec::with_capacity(keys.len());
                for (k, v) in keys.into_iter().zip(vals) {
                    #[cfg(not(feature = "safe-sandbox"))]
                    if self.native_callee_realm.is_none() {
                        if let Some(pair) = self.heap.alloc_array_ready(&[k, v]) {
                            pairs.push(Value::heap(pair));
                            continue;
                        }
                    }
                    pairs.push(self.alloc_array_current_realm(vec![k, v]));
                }
                pairs
            }
        };
        Some(self.alloc_array_current_realm(out))
    }

    /// Charge the walk of an object's own store for `n` keys or values. (A
    /// spent budget is terminal: the next instruction reports it.)
    fn charge_listed_keys(&mut self, n: usize) {
        let _ = self.charge_native_work((n as u64).saturating_mul(16));
    }

    /// Ordinary objects whose keys live entirely in their map. Constructors,
    /// slot-backed globals and module namespaces use the general enumeration.
    #[inline]
    fn plain_enum_map(&self, idx: u32) -> Option<&ObjMap> {
        match self.heap.get(idx) {
            HeapObj::Object(m) if !m.is_ctor
                && !(idx == self.global_this && self.global_this != 0)
                && (self.module_namespaces.is_empty() || !self.module_namespaces.contains_key(&idx))
                && (self.deferred_ns_state.is_empty() || !self.deferred_ns_state.contains_key(&idx)) =>
            {
                Some(m)
            }
            _ => None,
        }
    }

    /// Append to `out` the own enumerable string keys of the plain object
    /// `idx`, in spec order, as key strings (shared ones where
    /// `key_str_cache` holds them): what a for-in snapshot's own level
    /// yields. The list of an object in dictionary mode, which no cache can
    /// key.
    fn own_enum_keys_uncached(&mut self, idx: u32, out: &mut Vec<Value>) {
        // A key enumerated before has its string in `key_str_cache`: ask by
        // the key's text where it lies, and copy the text only for a key not
        // seen yet (`alloc_key_str` then caches it). Copying every key for
        // the asking was a malloc and a free per key per for-in.
        let mut misses: Vec<(usize, String)> = Vec::new();
        match self.heap.get(idx) {
            HeapObj::Object(m) => {
                for i in spec_key_order_map(&m) {
                    let k = m.key_at(i);
                    if is_hidden_key(k) || !m.attr_at(i).enumerable {
                        continue;
                    }
                    match self.key_str_cache.get(k) {
                        Some(&bits) => out.push(Value::from_bits(bits)),
                        None => {
                            misses.push((out.len(), k.to_owned()));
                            out.push(Value::UNDEFINED);
                        }
                    }
                }
            }
            _ => return,
        }
        self.charge_listed_keys(out.len());
        for (pos, k) in misses {
            out[pos] = self.alloc_key_str(k);
        }
    }

    /// Snapshot a plain object's enumerable own keys in spec order. Both
    /// Object.keys and for-in copy the same immutable list. Allocate the
    /// private for-in prefix and its keys together, even on a cache hit.
    fn shaped_own_enum_keys(&mut self, idx: u32, shape: u32, prefix: &[Value]) -> Option<Vec<Value>> {
        let slot = shape as usize;
        let keys: &[Value] = if shape == crate::shape::EMPTY && enum_keys_pool_enabled() {
            &[]
        } else if let Some(Some(keys)) = self.enum_key_cache.get(slot) {
            keys
        } else {
            self.cache_enum_keys(idx, slot)?;
            self.enum_key_cache[slot].as_ref()?
        };
        let len = prefix.len() + keys.len();
        let mut out = if enum_keys_pool_enabled() {
            self.heap.take_arr_buf(len)
        } else {
            Vec::with_capacity(len)
        };
        out.extend_from_slice(prefix);
        out.extend_from_slice(keys);
        Some(out)
    }

    fn cache_enum_keys(&mut self, idx: u32, slot: usize) -> Option<()> {
        if slot >= ENUM_KEY_CACHE_MAX_SHAPES {
            return None;
        }
        let HeapObj::Object(m) = self.heap.get(idx) else {
            return None;
        };
        let texts = Self::enumerable_names(m);
        let mut keys = Vec::with_capacity(texts.len());
        for k in texts {
            // Only strings held alive by key_str_cache may be published.
            // At capacity we can still reuse keys already in the table.
            if k.len() > KEY_STR_CACHE_MAX_BYTES {
                return None;
            }
            keys.push(if self.key_str_cache.len() < KEY_STR_CACHE_MAX_ENTRIES {
                self.alloc_key_str(k)
            } else {
                self.cached_key_str(&k)?
            });
        }
        if self.enum_key_cache.len() <= slot {
            self.enum_key_cache.resize_with(slot + 1, || None);
        }
        self.enum_key_cache[slot] = Some(keys.into_boxed_slice());
        Some(())
    }

    /// Is `k` (the canonical index `n`, when it is one below 2^32-1) still an
    /// own ENUMERABLE property of the array at `idx`? The Array arm of
    /// `object_enum_own` snapshots its keys once and asks this again before
    /// each value read, as EnumerableOwnProperties does — but only when the
    /// array HAS a side table, because without one no Get in that loop can run
    /// guest code (see the `recheck` hoist at its call site).
    pub(super) fn array_key_still_enumerable(&self, idx: u32, n: Option<usize>, k: &str) -> bool {
        if let Some(n) = n.filter(|n| *n < 4_294_967_295) {
            if let Some((attr, _)) = self.array_index_override(idx, n) {
                return attr.enumerable;
            }
            return matches!(self.heap.get(idx), HeapObj::Array(items)
                if items.get(n).is_some_and(|v| !v.is_hole()));
        }
        self.arr_props
            .get(&idx)
            .and_then(|m| m.pos(k).map(|i| m.attr_at(i).enumerable))
            .unwrap_or_else(|| self.regexp_result_prop(idx, k).is_some())
    }

    /// Snapshot visible enumerable string keys from a shape or property
    /// side table. Plain objects with getters need the live checks below.
    #[inline(never)]
    fn enumerable_names(map: &ObjMap) -> Vec<String> {
        let mut names = Vec::new();
        for i in spec_key_order_map(map) {
            let key = map.key_at(i);
            if map.attr_at(i).enumerable && !is_hidden_key(key) {
                names.push(key.to_owned());
            }
        }
        names
    }

    /// Emit one property after its descriptor check. Only values and entries
    /// can run a getter, so root their results before the next read.
    #[inline(never)]
    fn append_enum_member(
        &mut self,
        out: &mut Vec<Value>,
        obj: Value,
        key: String,
        what: EnumWhat,
    ) -> Result<(), Thrown> {
        if matches!(what, EnumWhat::Keys) {
            self.instrument_drain_heap_check(out.len() + 1)?;
            out.push(self.alloc_key_str(key));
            return Ok(());
        }
        self.instrument_drain_heap_check(out.len() + 1)?;
        let value = self.get_member(obj, &key, obj)?;
        let item = if matches!(what, EnumWhat::Entries) {
            let k = self.alloc_key_str(key);
            self.alloc_array_current_realm(vec![k, value])
        } else {
            value
        };
        self.push_host_root(item);
        out.push(item);
        Ok(())
    }

    /// Typed arrays and classes have already snapshotted both keys and values.
    #[inline(never)]
    fn enum_data_pairs(
        &mut self,
        pairs: Vec<(String, Value)>,
        what: EnumWhat,
    ) -> Result<Value, Thrown> {
        let mut out: Vec<Value> = Vec::with_capacity(pairs.len());
        for (k, v) in pairs {
            self.instrument_drain_heap_check(out.len() + 1)?;
            out.push(match what {
                EnumWhat::Keys => self.alloc_key_str(k),
                EnumWhat::Values => v,
                EnumWhat::Entries => {
                    let ks = self.alloc_key_str(k);
                    self.alloc_array_current_realm(vec![ks, v])
                }
            });
        }
        Ok(self.alloc_array_current_realm(out))
    }

    /// How many own properties `obj` holds in the store a key listing walks:
    /// its elements, a string's units, or its named properties.
    fn own_key_count(&self, obj: Value) -> usize {
        if !obj.is_heap() {
            return 0;
        }
        let idx = obj.heap_index();
        match self.heap.get(idx) {
            HeapObj::Object(m) => m.live_len(),
            HeapObj::Array(items) => items.len(),
            HeapObj::TypedArray { .. } => self.ta_len_kind(idx).0,
            HeapObj::Boxed { kind: 0, .. } | HeapObj::Str(_) | HeapObj::Cons { .. } => {
                self.string_exotic_chars(obj).map_or(0, |(_, n)| n)
            }
            _ => 0,
        }
    }

    /// Admit listing the own keys of `obj`: the names are held in host memory
    /// until the last is made, and each is a property lookup.
    pub(super) fn admit_own_keys(&mut self, obj: Value) -> Result<(), Thrown> {
        let n = self.own_key_count(obj);
        self.admit_keys(n)
    }

    fn object_enum_own_inner(&mut self, obj: Value, what: EnumWhat) -> Result<Value, Thrown> {
        self.defer_check_all(obj)?;
        // A namespace with a still-uninitialized export throws from the per-key
        // [[GetOwnProperty]] walk (Object.keys/values/entries + for-in).
        self.ns_tdz_check_all(obj)?;
        if obj.is_heap() {
            // Enumeration exposes the compact match-result names and their
            // insertion order; use the ordinary side-table implementation.
            self.materialize_regexp_result_props(obj.heap_index());
        }
        self.admit_own_keys(obj)?;
        // A Proxy enumerates via its ownKeys trap, keeping the STRING keys whose
        // [[GetOwnProperty]] (the gopd trap) reports enumerable.
        if let Some(keys) = self.proxy_own_keys(obj)? {
            // The trap's key strings are traced only through this list.
            for &k in &keys {
                self.push_host_root(k);
            }
            let mut out: Vec<Value> = Vec::new();
            for k in keys {
                if !(k.is_heap() && self.heap.is_str_like(k.heap_index())) {
                    continue; // Object.keys/values/entries skip Symbol keys
                }
                // `key_of`, not `display`: the gopd trap and the Get below take
                // the INTERNAL key form, so a guest key spelled "@@…" must
                // carry its escape (`escape_guest_key`) — the sibling proxy
                // walks in `descriptors.rs` do the same. `k` itself stays the
                // guest string this reports.
                let ks = self.key_of(k);
                let desc = match self.proxy_gopd(obj, &ks)? {
                    Some(d) => d,
                    None => Value::UNDEFINED,
                };
                if desc.is_undefined() {
                    continue;
                }
                let en = self.get_prop(desc, "enumerable")?;
                if !self.truthy(en) {
                    continue;
                }
                match what {
                    EnumWhat::Keys => out.push(k),
                    EnumWhat::Values => {
                        let v = self.get_member(obj, &ks, obj)?;
                        self.push_host_root(v);
                        out.push(v);
                    }
                    EnumWhat::Entries => {
                        let v = self.get_member(obj, &ks, obj)?;
                        let pair = self.alloc_array_current_realm(vec![k, v]);
                        self.push_host_root(pair);
                        out.push(pair);
                    }
                }
            }
            return Ok(self.alloc_array_current_realm(out));
        }
        // A TypedArray enumerates its integer indices `0..length` (all enumerable),
        // then any enumerable named own prop. Handled before the generic match
        // because reading each element needs `&mut self` (ta_element_get).
        if obj.is_heap() && matches!(self.heap.get(obj.heap_index()), HeapObj::TypedArray { .. }) {
            let idx = obj.heap_index();
            let len = self.ta_len_kind(idx).0;
            self.preflight_native_iteration_work(len as u64)?;
            let mut pairs: Vec<(String, Value)> = Vec::with_capacity(len);
            for i in 0..len {
                let v = self.ta_element_get(idx, i);
                pairs.push((i.to_string(), v));
            }
            if let Some(m) = self.arr_props.get(&idx) {
                for (i, k) in m.slot_keys() {
                    if m.attr_at(i).enumerable && !is_hidden_key(k) {
                        pairs.push((k.clone(), m.val_at(i)));
                    }
                }
            }
            return self.enum_data_pairs(pairs, what);
        }
        // An Array enumerates its dense indices `0..length` (skipping any special
        // index defineProperty made non-enumerable), then its enumerable named own
        // props. Handled before the generic match because reading an accessor index
        // or a special value needs `&mut self` (get_index / get_member).
        if obj.is_heap() && matches!(self.heap.get(obj.heap_index()), HeapObj::Array(_)) {
            let idx = obj.heap_index();
            let len = match self.heap.get(idx) {
                HeapObj::Array(items) => items.len(),
                _ => 0,
            };
            // Does ANY overlay key name an index inside the dense range? Asked
            // ONCE, over the overlay's own keys, instead of once per dense slot.
            //
            // `array_index_override` is a `pos()` hash probe on the overlay map,
            // and the loop below used to pay one for every slot in `0..len`. A
            // sparse array makes that quadratic-feeling in the worst way: writing
            // `a[i] = v` on a stride extends the DENSE vector until it stops
            // growing (measured: 1,040,001 slots for an array with 5,000 keys,
            // only 105 of them dense — the rest went to the overlay). Enumerating
            // it then cost 1.04M hash probes to discover 105 elements: 25ms, and
            // node does the whole thing in 0ms. It is the entire fixed cost of a
            // sparse `for…in` / `Object.keys`, independent of key count.
            //
            // When no overlay key parses to an index below `len`, every one of
            // those probes was going to return `None` by construction — which is
            // the overwhelmingly common shape, since the overlay exists precisely
            // to hold the indices that sit ABOVE the dense prefix. A
            // `defineProperty` on a dense index is what puts one below it, and
            // that case keeps the old per-slot probe exactly.
            //
            // `ZIPP_NO_ENUM_HOIST=1` forces the old per-slot probe, so the change
            // can be A/B'd with `tools/bench.py --ab-env` on ONE binary and any
            // behaviour question bisected against it without a rebuild.
            let dense_overlaid = !enum_hoist_enabled()
                || self.arr_props.get(&idx).is_some_and(|m| {
                    m.has_element_key()
                        && m
                            .keys_iter()
                            .any(|k| canonical_index_str(k).is_some_and(|n| n < len))
                });
            // Each key carries the canonical index it came from, so the value
            // read below needs no re-parse (and neither does the re-check).
            let mut ks: Vec<(Option<usize>, String)> = Vec::new();
            for i in 0..len {
                let overridden = if dense_overlaid {
                    self.array_index_override(idx, i)
                } else {
                    None
                };
                // A hole (an absent element) with no defineProperty'd override is not
                // an own property — skip it.
                if overridden.is_none()
                    && matches!(self.heap.get(idx), HeapObj::Array(items) if items[i].is_hole())
                {
                    continue;
                }
                if overridden.map_or(true, |(a, _)| a.enumerable) {
                    ks.push((Some(i), i.to_string()));
                }
            }
            if let Some(m) = self.arr_props.get(&idx) {
                // SPARSE-overlay index keys (>= the dense prefix) continue the
                // ascending index run BEFORE any named key — integer indices sort
                // first in spec own-key order. ("4294967295" and beyond are NOT
                // array indices; they stay named, in insertion order.)
                // `u32` (an index is below 2^32 - 1): its sort is the one the
                // other index sorts use.
                let mut sparse: Vec<u32> = Vec::new();
                for (j, k) in m.slot_keys() {
                    if !m.attr_at(j).enumerable || is_hidden_key(k) {
                        continue;
                    }
                    if let Some(n) = canonical_index_str(k).filter(|n| *n < 4_294_967_295) {
                        // An index key < the dense length is already covered by
                        // the dense range above.
                        if n >= len {
                            sparse.push(n as u32);
                        }
                    }
                }
                sparse.sort_unstable();
                ks.extend(sparse.into_iter().map(|n| (Some(n as usize), n.to_string())));
                for (j, k) in m.slot_keys() {
                    if !m.attr_at(j).enumerable || is_hidden_key(k) {
                        continue;
                    }
                    // Index keys were emitted (dense range / sparse run) above.
                    if canonical_index_str(k).is_some_and(|n| n < 4_294_967_295) {
                        continue;
                    }
                    // A canonical integer at or above 2^32-1 is a NAMED key, but
                    // it is still read positionally (unchanged classification).
                    let n = k.parse::<usize>().ok().filter(|n| n.to_string() == *k);
                    ks.push((n, k.clone()));
                }
            }
            // Without a side table every key above is a present dense element,
            // so no Get below can run guest code: nothing can delete a key,
            // shrink `length` or flip an attribute between reads, and the
            // per-key [[GetOwnProperty]] re-check can only ever answer yes.
            let recheck = self.arr_props.contains_key(&idx);
            let mut out: Vec<Value> = Vec::with_capacity(ks.len());
            for (n, k) in ks {
                self.instrument_drain_heap_check(out.len() + 1)?;
                if matches!(what, EnumWhat::Keys) {
                    let kv = self.alloc_key_str(k);
                    out.push(kv);
                    continue;
                }
                // EnumerableOwnProperties re-reads [[GetOwnProperty]] per key
                // before the Get: an earlier getter may have deleted the
                // element, shrunk `length`, or made the key non-enumerable, and
                // that key is then skipped rather than read as `undefined`.
                if recheck && !self.array_key_still_enumerable(idx, n, &k) {
                    continue;
                }
                let v = match n {
                    Some(n) => self.get_index(obj, Value::num(n as f64))?,
                    None => self.get_member(obj, &k, obj)?,
                };
                match what {
                    EnumWhat::Values => {
                        self.push_host_root(v);
                        out.push(v);
                    }
                    EnumWhat::Entries => {
                        let kv = self.alloc_key_str(k);
                        let pair = self.alloc_array_current_realm(vec![kv, v]);
                        self.push_host_root(pair);
                        out.push(pair);
                    }
                    EnumWhat::Keys => {}
                }
            }
            return Ok(self.alloc_array_current_realm(out));
        }
        // A String exotic (boxed `new String(s)` or a string primitive): its own
        // ENUMERABLE keys are the character indices `0..length` (the exotic chars;
        // `length` is non-enumerable so it is excluded), then any enumerable assigned
        // own prop on the wrapper. Handled before the generic match because reading a
        // character needs `&mut self` (get_index).
        if let Some((sval, len)) = self.string_exotic_chars(obj) {
            let mut out: Vec<Value> = Vec::with_capacity(len);
            for i in 0..len {
                self.instrument_drain_heap_check(i + 1)?;
                let kv = self.alloc_str(i.to_string());
                match what {
                    EnumWhat::Keys => out.push(kv),
                    EnumWhat::Values => {
                        let ch = self.get_index(sval, Value::num(i as f64))?;
                        out.push(ch);
                    }
                    EnumWhat::Entries => {
                        let ch = self.get_index(sval, Value::num(i as f64))?;
                        out.push(self.alloc_array_current_realm(vec![kv, ch]));
                    }
                }
            }
            // Enumerable own props assigned to the wrapper (`s.foo = …`): an
            // index past the string's length still sorts ahead of the named
            // keys, ascending (OrdinaryOwnPropertyKeys).
            let extra: Vec<String> = match self.arr_props.get(&obj.heap_index()) {
                Some(m) => Self::enumerable_names(m),
                None => Vec::new(),
            };
            if !extra.is_empty() {
                // The named props below can be accessors: the character
                // strings and pairs built so far must survive their getters.
                for &v in &out {
                    self.push_host_root(v);
                }
            }
            for k in extra {
                let v = self.get_member(obj, &k, obj)?;
                let kv = self.alloc_key_str(k);
                let item = match what {
                    EnumWhat::Keys => kv,
                    EnumWhat::Values => v,
                    EnumWhat::Entries => self.alloc_array_current_realm(vec![kv, v]),
                };
                self.push_host_root(item);
                out.push(item);
            }
            return Ok(self.alloc_array_current_realm(out));
        }
        // A plain Object: EnumerableOwnPropertyNames — snapshot the ordered own string
        // keys ([[OwnPropertyKeys]]) ONCE, then per key re-read the LIVE descriptor (so
        // a key a prior getter deleted or made non-enumerable is skipped) and, for
        // values/entries, read the value via Get (an accessor's getter runs and its
        // mutations are observed; a thrown getter propagates). Object.keys reads no
        // value, so it never triggers a getter.
        if obj.is_heap() {
            if let HeapObj::Object(m) = self.heap.get(obj.heap_index()) {
                let mut names: Vec<String> = spec_key_order_map(&m)
                    .into_iter()
                    .map(|i| m.key_at(i).to_owned())
                    .filter(|k| !is_hidden_key(k))
                    .collect();
                // The global object's slot-backed var/function bindings and
                // implicit globals are enumerable own properties, the main
                // program's and later scripts' alike (builtins stay
                // non-enumerable and excluded).
                let mut slot_names: std::collections::HashSet<String> =
                    std::collections::HashSet::new();
                if obj.heap_index() == self.global_this && self.global_this != 0 {
                    let mut add: Vec<String> = Vec::new();
                    for (i, n) in self.program.global_names.iter().enumerate() {
                        let iu = i as u32;
                        if !self.globals[i].is_uninitialized()
                            && !self.program.lexical_globals.contains(&iu)
                            && !self.builtin_globals.contains_key(n.as_str())
                            && !self.deleted_globals.contains(n.as_str())
                            && !is_hidden_key(n)
                            && n != crate::vm::native::ANNEXB_REF_ERROR_NAME
                            && n != crate::vm::native::HOST_CALL_NAME
                            && n != crate::vm::native::PY_TENSOR_NAME
                            && m.pos(n).is_none()
                        {
                            add.push(n.clone());
                        }
                    }
                    for n in self.eval_pool_property_names() {
                        if m.pos(n).is_none() {
                            add.push(n.to_string());
                        }
                    }
                    for n in add {
                        if slot_names.insert(n.clone()) {
                            names.push(n);
                        }
                    }
                }
                let mut out: Vec<Value> = Vec::with_capacity(names.len());
                for k in names {
                    let enumerable = slot_names.contains(&k)
                        || match self.heap.get(obj.heap_index()) {
                            HeapObj::Object(m) => {
                                m.pos(&k).map_or(false, |i| m.attr_at(i).enumerable)
                            }
                            _ => false,
                        };
                    if !enumerable {
                        continue;
                    }
                    self.append_enum_member(&mut out, obj, k, what)?;
                }
                return Ok(self.alloc_array_current_realm(out));
            }
        }
        // A callable (function / closure / bound / native): enumerate its own keys in
        // canonical [[OwnPropertyKeys]] order — length/name/prototype keep their
        // chronological-first slot even after a defineProperty override (see
        // object_own_property_names) — keeping only the enumerable ones. An intrinsic
        // length/name/prototype is non-enumerable unless a fn_props override made it
        // enumerable, so only fn_props-backed keys can appear; their order follows the
        // canonical key order, NOT raw fn_props insertion order.
        if obj.is_heap()
            && matches!(
                self.heap.get(obj.heap_index()),
                HeapObj::Func(_)
                    | HeapObj::Closure { .. }
                    | HeapObj::Bound { .. }
                    | HeapObj::Native(_)
                    | HeapObj::NativeClosure { .. }
                    | HeapObj::BoundResolver { .. }
                    | HeapObj::CombinatorResolver { .. }
            )
        {
            let idx = obj.heap_index();
            let names_v = self.object_own_property_names(obj)?;
            let names: Vec<String> = self
                .array_snapshot(names_v.heap_index())
                .into_iter()
                // (`key_of`: the names are guest text; the lookups below want
                // the internal key form.)
                .filter_map(|k| {
                    (k.is_heap() && self.heap.is_str_like(k.heap_index())).then(|| self.key_of(k))
                })
                .collect();
            let mut out: Vec<Value> = Vec::new();
            for k in names {
                let enumerable = self
                    .fn_props
                    .get(&idx)
                    .and_then(|m| m.pos(&k).map(|i| m.attr_at(i).enumerable))
                    .unwrap_or(false);
                if !enumerable {
                    continue;
                }
                self.append_enum_member(&mut out, obj, k, what)?;
            }
            return Ok(self.alloc_array_current_realm(out));
        }
        // Every REMAINING exotic (Map, Set, Date, Promise, ArrayBuffer, DataView, a
        // generator, a boxed Number/Boolean/Symbol wrapper, …) has no exotic own
        // properties of its own: the only ones it can have are those ASSIGNED to it,
        // and every such kind keeps them in the generic arr_props side table — the
        // store getOwnPropertyNames/getOwnPropertyDescriptor already read. Without
        // this the fallback below reported none, so `var m = new Map(); m.x = 1`
        // was invisible to Object.keys/values/entries, for-in and JSON.stringify
        // while `Object.getOwnPropertyNames(m)` and `m.hasOwnProperty("x")` both
        // saw it. Values go through Get so a defineProperty'd getter runs.
        // (A Class keeps its statics in ClassData, so it stays on the tail path.)
        if obj.is_heap() && !matches!(self.heap.get(obj.heap_index()), HeapObj::Class(_)) {
            let names: Vec<String> = match self.arr_props.get(&obj.heap_index()) {
                Some(m) => Self::enumerable_names(m),
                None => Vec::new(),
            };
            let mut out: Vec<Value> = Vec::with_capacity(names.len());
            for k in names {
                self.append_enum_member(&mut out, obj, k, what)?;
            }
            return Ok(self.alloc_array_current_realm(out));
        }
        // Every other heap receiver returned above. A class enumerates its
        // own public static fields, while a primitive here has no own keys.
        let mut pairs = Vec::new();
        if obj.is_heap() {
            if let HeapObj::Class(c) = self.heap.get(obj.heap_index()) {
                for i in spec_key_order_map(&c.statics) {
                    let k = c.statics.key_at(i);
                    if c.statics.attr_at(i).enumerable && !is_hidden_key(k) {
                        pairs.push((k.to_owned(), c.statics.val_at(i)));
                    }
                }
            }
        }
        self.enum_data_pairs(pairs, what)
    }

    /// EnumerateObjectProperties (for-in): the own + INHERITED enumerable string
    /// keys, walking the [[Prototype]] chain, with shadowing dedup — a key seen at a
    /// nearer level (enumerable OR not) hides the same key on farther prototypes.
    /// Symbol keys are excluded; built-in prototype methods are non-enumerable so
    /// they never appear. Returns a HeapObj::Array of string keys. (Object.keys/
    /// values/entries stay own-only via object_enum_own — only for-in walks up.)
    /// Is `idx` a prototype level that a `for-in` can stop at outright?
    ///
    /// True only when the level is a plain object, every own key is
    /// non-enumerable AND hidden-key-free bookkeeping is unnecessary because the
    /// level TERMINATES the chain (its own prototype is null). Both halves
    /// matter: a level with non-enumerable keys still SHADOWS the same names on
    /// farther prototypes, so stopping early is only sound when there is no
    /// farther prototype.
    ///
    /// Memoised against the heap version, so adding an enumerable property to
    /// `Object.prototype` — which `for-in` must then observe — invalidates it.
    fn for_in_level_barren(&mut self, idx: u32) -> bool {
        let ver = self.heap.version_of(idx);
        if self.for_in_barren.get(&idx) == Some(&ver) {
            return true;
        }
        // Must terminate the chain: an explicit proto entry means more levels.
        match self.proto_of.get_copied(idx) {
            Some(p) if p.is_heap() => return false,
            Some(_) => {}
            // No entry means the DEFAULT proto, which for a non-%Object.prototype%
            // object is %Object.prototype% itself — i.e. more chain.
            None if idx != self.obj_proto => return false,
            None => {}
        }
        // The exotic carriers keep the general path.
        if (idx == self.global_this && self.global_this != 0)
            || self.module_namespaces.contains_key(&idx)
            || !self.deferred_ns_state.is_empty()
        {
            return false;
        }
        let barren = match self.heap.get(idx) {
            HeapObj::Object(m) => m.attrs_iter().all(|a| !a.enumerable),
            _ => false,
        };
        if barren {
            self.for_in_barren.insert(idx, ver);
        }
        barren
    }

    /// Whether the class instance `idx` has only `Object.prototype` behind it:
    /// no class of the chain has made its prototype object, so that none has a
    /// key to show.
    fn for_in_class_bare(&mut self, idx: u32, class: u32) -> bool {
        let known = (class, self.heap.version_of(class), self.class_proto_epoch);
        let at = class as usize % self.for_in_classes.len();
        if self.for_in_classes[at] == known {
            return true;
        }
        let bare = self.class_chain_ends(class)
            && self.class_instance_live_proto(idx, class) == Value::heap(self.obj_proto);
        if bare {
            self.for_in_classes[at] = known;
        }
        bare
    }

    /// The list of the layout `shape`, made now, for one whose keys have been
    /// listed before.
    fn share_for_in_list(&mut self, shape: u32) -> Option<Value> {
        /// Lists of longer layouts, and more of them, stay each object's own.
        const MAX_KEYS: usize = 256;
        const MAX_LISTS: usize = 4096;
        if !for_in_lists_enabled() || self.forin_list_roots.len() >= MAX_LISTS {
            return None;
        }
        let keys = Self::shape_enum_keys(&self.enum_key_cache, shape)?;
        if keys.len() > MAX_KEYS {
            return None;
        }
        let mut out = vec![Value::UNDEFINED; crate::bytecode::FORIN_SNAPSHOT_PREFIX];
        out[0] = Value::int(shape as i32);
        out.extend_from_slice(keys);
        let list = self.heap.alloc(HeapObj::Array(out));
        if self.forin_lists.len() <= shape as usize {
            self.forin_lists.resize(shape as usize + 1, 0);
        }
        self.forin_lists[shape as usize] = list;
        self.forin_list_roots.push(Value::heap(list));
        Some(Value::heap(list))
    }

    /// On the default chain a barren Object.prototype leaves only own keys.
    /// No getter, trap or other guest code can run while building this list.
    pub(crate) fn plain_for_in_snapshot(&mut self, obj: Value) -> Option<Value> {
        use crate::bytecode::FORIN_SNAPSHOT_PREFIX;
        let idx = obj.heap_index();
        if self.obj_proto == 0 || idx == self.obj_proto || self.proto_of.has(idx) {
            return None;
        }
        let m = self.plain_enum_map(idx)?;
        let class = m.class;
        let shape = m.shape_guardable().then(|| m.shape());
        if class.is_some_and(|c| !self.for_in_class_bare(idx, c)) {
            return None;
        }
        let top = self.heap.version_of(self.obj_proto);
        if self.for_in_top_ver != top || top == 0 {
            if !self.for_in_level_barren(self.obj_proto) {
                return None;
            }
            self.for_in_top_ver = top;
        }
        // The layout's own list, or this object's listing makes it.
        if let Some(shape) = shape {
            if let Some(&list) = self.forin_lists.get(shape as usize).filter(|&&l| l != 0) {
                return Some(Value::heap(list));
            }
            if let Some(list) = self.share_for_in_list(shape) {
                return Some(list);
            }
        }
        let mut prefix = [Value::UNDEFINED; FORIN_SNAPSHOT_PREFIX];
        prefix[0] = obj;
        if crate::codegen::forin_version_fast_enabled() {
            // A delete or redefinition revokes the licence. Both anchor
            // pairs describe the only prototype in this chain.
            let anchor = Value::heap(self.obj_proto);
            let version = Value::int(self.heap.version_of(self.obj_proto) as i32);
            prefix[1] = Value::int(self.heap.version_of(idx) as i32);
            prefix[2] = anchor;
            prefix[3] = version;
            prefix[4] = anchor;
            prefix[5] = version;
        }
        let out = if let Some(shape) = shape {
            self.shaped_own_enum_keys(idx, shape, &prefix)?
        } else {
            // A dictionary has no cacheable shape but can still take the
            // version licence.
            let mut out = prefix.to_vec();
            self.own_enum_keys_uncached(idx, &mut out);
            out
        };
        Some(Value::heap(self.heap.alloc_array_settled(out)))
    }

    /// A present own data slot proves both that the key is still live and
    /// what an immediate computed read returns. Enumeration order is only a
    /// slot prediction. Verify the key against the current map on every trip.
    #[cfg(all(target_arch = "wasm32", feature = "safe-sandbox", feature = "meter-only", not(any(feature = "jit", test))))]
    pub(crate) fn for_in_data_read(&mut self, base: usize, code: &[Instr], index: usize) -> Option<()> {
        let [Instr::ForInLive { dst: live, obj: snapshot, key, recv },
             Instr::JumpIfFalse { cond, .. },
             Instr::GetIndex { dst, obj, key: read }, ..] = code else { return None };
        if live != cond || read != key || live == obj || live == key {
            return None;
        }
        let slot = index.checked_sub(crate::bytecode::FORIN_SNAPSHOT_PREFIX)?;
        let snapshot = self.get(base, *snapshot);
        let key = self.get(base, *key);
        let receiver = self.get(base, *obj);
        let listed = self.get(base, *recv);
        if !snapshot.is_heap() || !key.is_heap() {
            return None;
        }
        let HeapObj::Array(keys) = self.heap.get(snapshot.heap_index()) else { return None };
        // (A layout's list has its shape id there, and `recv` the object.)
        let of = keys.first().map(|&first| if first.is_int() { listed } else { first });
        if of != Some(receiver) || keys.get(index) != Some(&key) {
            return None;
        }
        let HeapObj::Str(text) = self.heap.get(key.heap_index()) else { return None };
        let (_, map) = self.ic_recv_map(receiver)?;
        if !text.is_wellformed() || text.as_bytes().starts_with(b"@@")
            || map.key_get(slot)? != text.as_str_wf() || map.is_accessor_at(slot)
        {
            return None;
        }
        let value = map.val_at(slot);
        if value.is_uninitialized() {
            return None;
        }
        // Leave every meter stop, including heap polls, to ordinary dispatch.
        if let Some(rec) = self.instr_rec.as_mut() {
            if rec.remaining.saturating_sub(rec.stop) <= 3 {
                return None;
            }
            rec.remaining -= 3;
        }
        self.set(base, *live, Value::bool(true));
        self.set(base, *dst, value);
        Some(())
    }

    pub(crate) fn for_in_keys(&mut self, obj: Value) -> Result<Value, Thrown> {
        if obj.is_heap() {
            if let Some(snapshot) = self.plain_for_in_snapshot(obj) {
                return Ok(snapshot);
            }
        }
        // Generic enumeration may re-enter guest code with keys held in
        // local vectors. Suspend GC across those calls.
        let _gc = self.gc_lock_guard();
        // An Array whose prototypes yield no key: its own enumerable keys are
        // the whole list and none can shadow another, so no shadow set. The
        // walk below built one from every key, listed twice, and from the
        // prototype's forty names besides: about 300ns a key over a sparse
        // array.
        if obj.is_heap() && self.for_in_array_own_only(obj.heap_index()) {
            let keys = self.object_enum_own(obj, EnumWhat::Keys)?;
            let mut out: Vec<Value> =
                vec![Value::UNDEFINED; crate::bytecode::FORIN_SNAPSHOT_PREFIX];
            out[0] = obj;
            if let HeapObj::Array(items) = self.heap.get(keys.heap_index()) {
                out.extend_from_slice(items);
            }
            self.for_in_array_licence(obj, &mut out);
            return Ok(Value::heap(self.heap.alloc(HeapObj::Array(out))));
        }
        // The key Array is engine-private. Prefix it with receiver/version and
        // the two default-prototype anchor/version pairs so `ForInLive` can prove
        // that THIS snapshot's keyset is still live without re-parsing/probing
        // the current key. Slot 1 stays Undefined when the narrow guard is
        // ineligible/off, making the old per-key path the fail-closed default.
        let mut out: Vec<Value> = vec![Value::UNDEFINED; crate::bytecode::FORIN_SNAPSHOT_PREFIX];
        out[0] = obj;
        // The shadow set (a nearer level's own key — enumerable or not — hides
        // the same name on farther prototypes) is built LAZILY: the dominant
        // chain shape (own keys, then prototypes whose properties are all
        // non-enumerable) never materialises it. `plain_levels` records the
        // fast levels already walked so the set can be reconstructed exactly
        // when a farther level first wants to emit (or goes exotic).
        let mut seen: Option<std::collections::HashSet<String>> = None;
        let mut plain_levels: Vec<u32> = Vec::new();
        let mut cur = obj;
        for _ in 0..100_000 {
            if !cur.is_heap() {
                break;
            }
            let idx = cur.heap_index();
            // FAST level: an ordinary plain object, whose own keys live in its
            // ObjMap alone — emit straight from the map, one key-string alloc
            // per YIELDED key. Exotic own-key carriers (Proxy / Array /
            // TypedArray / boxed String / Class statics) are other HeapObj
            // variants; the slot-backed global and module namespaces (live
            // bindings, TDZ checks) take the generic path below.
            let plain = matches!(self.heap.get(idx), HeapObj::Object(_))
                && !(idx == self.global_this && self.global_this != 0)
                && !(!self.module_namespaces.is_empty()
                    && self.module_namespaces.contains_key(&idx))
                && !(!self.deferred_ns_state.is_empty()
                    && self.deferred_ns_state.contains_key(&idx));
            if plain {
                // Slots to yield, in spec own-key order, while the map is borrowed.
                let (emit, visible) = match self.heap.get(idx) {
                    HeapObj::Object(m) => {
                        let mut emit: Vec<usize> = Vec::new();
                        let mut visible = false;
                        for i in spec_key_order_map(&m) {
                            if is_hidden_key(m.key_at(i)) {
                                continue;
                            }
                            visible = true;
                            if m.attr_at(i).enumerable {
                                emit.push(i);
                            }
                        }
                        (emit, visible)
                    }
                    _ => (Vec::new(), false),
                };
                self.charge_listed_keys(emit.len());
                if !emit.is_empty() && seen.is_none() && !plain_levels.is_empty() {
                    seen = Some(self.shadow_set_of(&plain_levels));
                }
                for i in emit {
                    // A key enumerated before has its string already: no
                    // copy of the key, no allocation. (The shadow set needs
                    // the text, so a walk that has one takes the long way.)
                    if seen.is_none() {
                        let cached = match self.heap.get(idx) {
                            HeapObj::Object(m) => {
                                m.key_get(i).and_then(|k| self.cached_key_str(k))
                            }
                            _ => None,
                        };
                        if let Some(kv) = cached {
                            out.push(kv);
                            continue;
                        }
                    }
                    let k = match self.heap.get(idx) {
                        HeapObj::Object(m) => match m.key_get(i) {
                            Some(k) => k.to_owned(),
                            None => continue,
                        },
                        _ => continue,
                    };
                    // (The shadow set holds internal keys, which is what the
                    // generic levels below compare.)
                    if let Some(s) = &mut seen {
                        if !s.insert(k.clone()) {
                            continue;
                        }
                    }
                    let kv = self.alloc_key_str(k);
                    out.push(kv);
                }
                // With the shadow set live, this level's NON-emitted own keys
                // must still hide farther same-named keys; without it, the
                // level is recorded for a later lazy build instead.
                match &mut seen {
                    Some(s) if visible => {
                        let ks: Vec<String> = match self.heap.get(idx) {
                            HeapObj::Object(m) => m
                                .keys_iter()
                                .filter(|k| !is_hidden_key(k))
                                .cloned()
                                .collect(),
                            _ => Vec::new(),
                        };
                        s.extend(ks);
                    }
                    Some(_) => {}
                    None => plain_levels.push(idx),
                }
                cur = self.object_get_prototype_of(cur);
                if cur == Value::NULL {
                    break;
                }
                // A terminal, wholly non-enumerable prototype contributes no
                // keys and can shadow nothing (there is nothing beyond it), so
                // the walk can stop. `%Object.prototype%` is that level for
                // almost every object, and re-deriving it per `for-in` was the
                // bulk of the ~151ns fixed cost.
                if cur.is_heap() && self.for_in_level_barren(cur.heap_index()) {
                    break;
                }
                continue;
            }
            // GENERIC level: the trap- and exotic-aware walk (object_enum_own
            // is Proxy-aware: ownKeys trap + per-key gopd check). Shadow
            // bookkeeping becomes eager from here on.
            if seen.is_none() {
                seen = Some(self.shadow_set_of(&plain_levels));
            }
            // A Proxy level: one [[OwnPropertyKeys]] (its `ownKeys` trap)
            // serves both the enumerable keys and the shadow set, then one
            // [[GetOwnProperty]] per string key, as V8 does. The two calls
            // below each ran the trap. (GC is locked for this whole walk.)
            if let Some(keys) = self.proxy_own_keys(cur)? {
                for k in keys {
                    if !(k.is_heap() && self.heap.is_str_like(k.heap_index())) {
                        continue;
                    }
                    let ks = self.key_of(k);
                    let desc = self.proxy_gopd(cur, &ks)?.unwrap_or(Value::UNDEFINED);
                    let enumerable = if desc.is_undefined() {
                        false
                    } else {
                        let en = self.get_prop(desc, "enumerable")?;
                        self.truthy(en)
                    };
                    if seen.as_mut().is_some_and(|s| s.insert(ks)) && enumerable {
                        out.push(k);
                    }
                }
                cur = self.object_get_prototype_of(cur);
                if cur == Value::NULL {
                    break;
                }
                continue;
            }
            let enum_keys = self.object_enum_own(cur, EnumWhat::Keys)?;
            let enum_snap = self.array_snapshot(enum_keys.heap_index());
            for k in &enum_snap {
                let ks = self.string_key(*k);
                if seen.as_mut().is_some_and(|s| s.insert(ks)) {
                    out.push(*k);
                }
            }
            // Record EVERY own string key at this level (incl. non-enumerable) so it
            // shadows the same key on farther prototypes.
            let all_names = self.object_own_property_names(cur)?;
            let all_snap = self.array_snapshot(all_names.heap_index());
            for k in &all_snap {
                let ks = self.string_key(*k);
                if let Some(s) = &mut seen {
                    s.insert(ks);
                }
            }
            cur = self.object_get_prototype_of(cur);
            if cur == Value::NULL {
                break;
            }
        }
        self.for_in_array_licence(obj, &mut out);
        Ok(Value::heap(self.heap.alloc(HeapObj::Array(out))))
    }

    /// Narrow V1 licence: a genuine non-arguments Array on the untouched
    /// %Array.prototype% -> %Object.prototype% chain. Receiver and both anchor
    /// versions cover every deletion, descriptor/keyset change and
    /// setPrototypeOf that can make a snapshotted key disappear. Exotic/custom
    /// chains retain the exact old liveness walk.
    fn for_in_array_licence(&self, obj: Value, out: &mut [Value]) {
        if crate::codegen::forin_version_fast_enabled()
            && obj.is_heap()
            && matches!(self.heap.get(obj.heap_index()), HeapObj::Array(_))
            && !self.arguments_objs.contains_key(&obj.heap_index())
            && !self.proto_of.contains_key(&obj.heap_index())
            && self.arr_proto != 0
            && self.obj_proto != 0
            && !self.proto_of.contains_key(&self.arr_proto)
            && !self.proto_of.contains_key(&self.obj_proto)
        {
            // Versions deliberately use an internal Int payload even above
            // i32::MAX: generated code compares their low u32 directly with the
            // heap's parallel versions array, and the Rust fallback constructs
            // the same representation. The prototype Values root both anchors.
            out[1] = Value::int(self.heap.version_of(obj.heap_index()) as i32);
            out[2] = Value::heap(self.arr_proto);
            out[3] = Value::int(self.heap.version_of(self.arr_proto) as i32);
            out[4] = Value::heap(self.obj_proto);
            out[5] = Value::int(self.heap.version_of(self.obj_proto) as i32);
        }
    }

    /// Whether a `for-in` over the Array at `idx` lists exactly its own
    /// enumerable keys: it has the default prototype, `%Array.prototype%`
    /// contributes no key, and `%Object.prototype%` beyond it is barren.
    /// Nothing farther yields a key, so none needs checking against the
    /// nearer levels' names.
    fn for_in_array_own_only(&mut self, idx: u32) -> bool {
        matches!(self.heap.get(idx), HeapObj::Array(_))
            && !self.arguments_objs.contains_key(&idx)
            && !self.proto_of.contains_key(&idx)
            && self.arr_proto != 0
            && self.obj_proto != 0
            && !self.proto_of.contains_key(&self.arr_proto)
            && self.for_in_level_silent(self.arr_proto)
            && self.for_in_level_barren(self.obj_proto)
    }

    /// Whether the plain-object prototype level `idx` has no enumerable own
    /// key, memoised against its heap version as `for_in_level_barren` is.
    fn for_in_level_silent(&mut self, idx: u32) -> bool {
        let ver = self.heap.version_of(idx);
        if self.for_in_silent.get(&idx) == Some(&ver) {
            return true;
        }
        let silent = match self.heap.get(idx) {
            HeapObj::Object(m) => m.attrs_iter().all(|a| !a.enumerable),
            _ => false,
        };
        if silent {
            self.for_in_silent.insert(idx, ver);
        }
        silent
    }

    /// Reconstruct the for-in shadow set from already-walked PLAIN levels:
    /// every visible own key (enumerable or not) of each recorded ObjMap.
    pub(crate) fn shadow_set_of(&self, plain_levels: &[u32]) -> std::collections::HashSet<String> {
        let mut s = std::collections::HashSet::new();
        for &pl in plain_levels {
            if let HeapObj::Object(m) = self.heap.get(pl) {
                for k in m.keys_iter() {
                    if !is_hidden_key(k) {
                        s.insert(k.clone());
                    }
                }
            }
        }
        s
    }

    /// Property key `k` as the guest STRING it spells: an escaped "@@…" key
    /// (`escape_guest_key`) reads back without its extra '@'.
    ///
    /// One heap string per key text, from `Vm::key_str_cache`, when the key
    /// is short and the cache has room; a fresh one otherwise, as before.
    /// JavaScript strings have no identity, so which is not observable.
    pub(crate) fn alloc_key_str(&mut self, k: String) -> Value {
        if let Some(&bits) = self.key_str_cache.get(k.as_str()) {
            return Value::from_bits(bits);
        }
        let cacheable = k.len() <= KEY_STR_CACHE_MAX_BYTES
            && self.key_str_cache.len() < KEY_STR_CACHE_MAX_ENTRIES;
        let value = if k.as_bytes().starts_with(b"@@@") {
            self.alloc_key_text(&k)
        } else if cacheable {
            Value::heap(self.heap.alloc_str_copy(&k))
        } else {
            return self.alloc_str(k);
        };
        if cacheable {
            // Held here and by every enumeration it serves: no in-place
            // append's own, so no grower may take it for an accumulator.
            self.heap.freeze_shared_str(value.heap_index());
            self.key_str_fresh.push(value.heap_index());
            self.key_str_cache.insert(k.into_boxed_str(), value.bits());
        }
        value
    }

    /// The guest string the internal key `k` (not a symbol's) spells, as a
    /// new string.
    pub(crate) fn alloc_key_text(&mut self, k: &str) -> Value {
        match crate::vm::helpers_numeric::surrogate_key_text(k) {
            Some(b) => self.alloc_wtf8(b),
            None => self.alloc_str(guest_key_text(k).to_string()),
        }
    }

    /// The cached string for a key, without building anything: the for-in
    /// snapshot asks this first, so a key seen before costs one lookup.
    #[inline]
    pub(crate) fn cached_key_str(&self, k: &str) -> Option<Value> {
        self.key_str_cache.get(k).map(|&b| Value::from_bits(b))
    }

    /// [`Self::cached_key_str`] through `key_value_front` for a key of at
    /// most 16 bytes: a Proxy trap takes its key through here on every
    /// access, and the table probe hashed and compared the key each time.
    /// The front holds only `key_str_cache`'s strings, which are never
    /// removed and are roots, so an entry never names a dead string.
    #[inline]
    pub(crate) fn cached_key_str_front(&self, k: &str) -> Option<Value> {
        let b = k.as_bytes();
        if b.len() > 16 {
            return self.cached_key_str(k);
        }
        let (w0, w1) = crate::vm::ic::key_words(b);
        let cell = &self.key_value_front[key_value_front_index(w0, w1, b.len())];
        let e = cell.get();
        if e.len == b.len() as u32 && e.w0 == w0 && e.w1 == w1 {
            return Some(e.value);
        }
        let value = self.cached_key_str(k)?;
        cell.set(KeyValueFront { len: b.len() as u32, w0, w1, value });
        Some(value)
    }

    /// Build a data property descriptor object `{value, writable, enumerable,
    /// configurable}` (for `Object.getOwnPropertyDescriptor`).
    pub(crate) fn make_data_descriptor(
        &mut self,
        value: Value,
        w: bool,
        e: bool,
        c: bool,
    ) -> Value {
        static PLAN: std::sync::OnceLock<crate::bytecode::StaticKeyPlan> = std::sync::OnceLock::new();
        let names = ["value", "writable", "enumerable", "configurable"];
        self.make_descriptor(0, &PLAN, names, [value, Value::bool(w), Value::bool(e), Value::bool(c)])
    }

    /// A descriptor object of `kind` (`Vm::descriptor_shapes`), made as an
    /// object literal is: from one key plan and the layout the four appends
    /// reach, as [`Vm::iter_result`] is.
    fn make_descriptor(
        &mut self,
        kind: usize,
        plan: &'static std::sync::OnceLock<crate::bytecode::StaticKeyPlan>,
        names: [&'static str; 4],
        vals: [Value; 4],
    ) -> Value {
        if !crate::bytecode::static_key_plans_enabled() {
            let mut m = ObjMap::new();
            for (name, v) in names.into_iter().zip(vals) {
                m.set(name, v);
            }
            return self.alloc_object_current_realm(m);
        }
        let plan = crate::bytecode::StaticKeyPlan::get_or_init_keys(plan, &names);
        let shape = *self.descriptor_shapes[kind].get_or_insert_with(|| {
            let data = crate::shape::attr_bits(true, true, true, false);
            names.iter().fold(crate::shape::EMPTY, |shape, name| crate::shape::add(shape, name, data))
        });
        let idx = self.heap.alloc_finalized_static(plan, &vals, shape);
        self.adopt_current_realm_object(idx)
    }

    /// Build an accessor descriptor object `{get, set, enumerable, configurable}`.
    pub(crate) fn make_accessor_descriptor(
        &mut self,
        get: Value,
        set: Value,
        e: bool,
        c: bool,
    ) -> Value {
        static PLAN: std::sync::OnceLock<crate::bytecode::StaticKeyPlan> = std::sync::OnceLock::new();
        let names = ["get", "set", "enumerable", "configurable"];
        self.make_descriptor(1, &PLAN, names, [get, set, Value::bool(e), Value::bool(c)])
    }
}
