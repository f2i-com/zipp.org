#![allow(unused_imports)]
use super::props::ClassLookup;
use super::*;
use crate::bytecode::{Instr, Program, UpvalSource};
use crate::heap::{
    AsyncGenState, AsyncStateData, ClassData, GenState, Handler, Heap, HeapObj, ObjMap,
    PromiseState, PropAttr, ReactionPair, Reactions,
};
use crate::value::Value;

env_off_switch! {
    /// `ZIPP_NO_JIT_IN_PLAIN=1`: compiled `in` on a plain object asks
    /// `has_property` again instead of the interpreter's key-as-it-lies arms
    /// (`has_property_jit`).
    #[cfg(jit_native)]
    #[inline]
    fn jit_in_plain_enabled() = "ZIPP_NO_JIT_IN_PLAIN"
}

/// What `Vm::plain_chain_get` found for a key on a chain of ordinary objects.
pub(crate) enum PlainGet {
    /// A data property's value.
    Data(Value),
    /// An accessor's getter, UNDEFINED for a setter-only one.
    Getter(Value),
    /// No level holds the key.
    Absent,
}

/// What `Vm::plain_string_key_has_detail` found for a flat string key on a
/// chain of ordinary objects.
enum PlainHas {
    /// Found as an own property on the receiver at this slot index.
    Own(usize),
    /// Found on an ancestor prototype or class member table in the chain.
    Proto,
    /// Found on a class instance's default prototype/class chain (`hops[..nhops]`
    /// are the visited prototype heap slots past the receiver to guard).
    ClassProto([u32; 8], u8),
    /// Proved absent along an ordinary (non-class) prototype chain; eligible
    /// for `keyed_memo_put_absent`.
    Absent,
    /// Proved absent along a class instance's prototype chain; eligible for
    /// `keyed_memo_put_class_has` when `nhops <= 8`.
    ClassAbsent([u32; 8], u8),
    /// Found along an ordinary ES5 custom-prototype chain (`hops[0]` is
    /// `proto_of[idx]`, all hops plain non-ctor non-class objects).
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    Es5Proto {
        hops: [u32; 8],
        nhops: u8,
        vals_ptr: u64,
        slot: u32,
        is_getter: bool,
    },
    /// Proved absent along an ordinary ES5 custom-prototype chain (`hops[0]` is
    /// `proto_of[idx]`, all hops plain non-ctor non-class objects).
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    Es5Absent([u32; 8], u8),
}

/// `Vm::private_memo`'s size, a power of two. Keyed by callee, a class's
/// every method and field initializer holds entries of its own.
pub(crate) const PRIVATE_MEMO_SLOTS: usize = 1024;

/// One answer of `Vm::resolve_private_in`: at the access site `site` (see
/// `private_site`), code running as the callee `head` names (its heap index
/// and slot version, `Vm::private_memo_key`) resolves its private name to
/// `(brand, kind, owner)`, and the name's id in `private_name_ids` is `id`.
/// A site never has every bit set, so `EMPTY` matches nothing.
#[derive(Clone, Copy)]
pub(crate) struct PrivateMemo {
    head: u64,
    site: u64,
    brand: u64,
    owner: u32,
    id: u32,
    kind: u8,
}

impl PrivateMemo {
    pub(crate) const EMPTY: PrivateMemo = PrivateMemo {
        head: 0,
        site: u64::MAX,
        brand: 0,
        owner: 0,
        id: 0,
        kind: 0,
    };
}

/// The access site of a private name: the function and the index of the
/// name among its string constants.
#[inline]
pub(crate) fn private_site(func_id: u32, name: u32) -> u64 {
    (u64::from(func_id) << 32) | u64::from(name)
}

/// The memo slot of a key: its callee's index (with the version folded in)
/// and the site's function and name, each by its own odd multiplier, read
/// from the high bits.
#[inline]
fn private_memo_index(head: u64, site: u64) -> usize {
    let h = ((head as u32) ^ (head >> 32) as u32).wrapping_mul(0x9E37_79B1)
        ^ ((site >> 32) as u32).wrapping_mul(0x85EB_CA77)
        ^ (site as u32).wrapping_mul(0xC2B2_AE3D);
    (h >> 22) as usize & (PRIVATE_MEMO_SLOTS - 1)
}

/// The name id of a brand's entry in an object's private list
/// (`Vm::private_fields`): `(brand, BRAND_ENTRY, undefined)` marks the brand
/// installed (PrivateBrandAdd). No private name is interned with it.
pub(crate) const BRAND_ENTRY: u32 = u32::MAX;

/// Whether an ordinary object's own property map holds the private elements
/// of `brand`, under keys no program can name (`Vm::priv_key`), as its other
/// properties are held: found by layout, cached, compiled and collected the
/// same way. The brands of a class evaluated once (`Vm::priv_map_brands`);
/// the others, and an object of any other kind, keep theirs in
/// `Vm::private_fields`.
#[inline(always)]
pub(crate) fn brand_in_map(brand: u64) -> bool {
    brand & 1 != 0
}

/// The most brands [`brand_in_map`] is true of.
pub(crate) const PRIV_MAP_BRANDS: u32 = 2048;

env_off_switch! {
    /// `ZIPP_NO_PRIV_MAP=1` keeps every private element in
    /// `Vm::private_fields` (same-binary A/B).
    fn priv_map_enabled() = "ZIPP_NO_PRIV_MAP"
}

/// Whether the private key `key` is one of `brand`'s.
fn priv_key_of_brand(key: &str, brand: u64) -> bool {
    key.strip_prefix("@@#")
        .and_then(|k| k.split_once(':'))
        .is_some_and(|(b, _)| b.parse() == Ok(brand))
}

/// Whether the private key `key` is the field with the name id `id`, of any
/// brand.
fn priv_key_of_name(key: &str, id: u32) -> bool {
    key.strip_prefix("@@#")
        .and_then(|k| k.split_once(':'))
        .is_some_and(|(_, n)| n.parse() == Ok(id))
}

const REGEX_CORE_CACHE_LEN: usize = 4096;

#[inline]
fn regex_core_cache_slot(source: &str, flags: &str) -> usize {
    let h = crate::heap::seeded_bytes_hash(source.as_bytes())
        ^ crate::heap::seeded_bytes_hash(flags.as_bytes()).rotate_left(17);
    (h as usize) & (REGEX_CORE_CACHE_LEN - 1)
}

impl<'p> Vm<'p> {
    /// Exact identity gate shared by user-visible bare-builtin bytecodes. The
    /// expected handles are setup-time main-realm permanent roots, so equality
    /// also rejects same-native-id functions allocated in another realm.
    #[inline]
    pub(crate) fn bare_builtin_is_intrinsic(&self, expected: u32, callee: Value) -> bool {
        expected != 0 && callee.is_heap() && callee.heap_index() == expected
    }

    #[inline]
    pub(crate) fn global_fn_is_intrinsic(
        &self,
        op: crate::bytecode::GlobalFn,
        callee: Value,
    ) -> bool {
        self.bare_builtin_is_intrinsic(self.global_fn_intrinsics[op.index()], callee)
    }

    #[inline]
    pub(crate) fn captured_regexp_method_is_intrinsic(
        &self,
        op: crate::bytecode::RegExpMethod,
        callee: Value,
    ) -> bool {
        self.bare_builtin_is_intrinsic(self.regexp_method_intrinsics[op.index()], callee)
    }

    /// Allocation-free exact Get for a hot captured RegExp/String method. This
    /// is used by generated GetProp code before argument evaluation: only a
    /// main-realm intrinsic data property can be returned directly. Every own
    /// shadow, accessor, foreign prototype, or replacement declines before an
    /// observable effect and is replayed by the interpreter.
    #[cfg(jit_native)]
    pub(crate) fn captured_regexp_method_get_intrinsic(
        &self,
        op: crate::bytecode::RegExpMethod,
        recv: Value,
    ) -> Option<Value> {
        let expected = *self.regexp_method_intrinsics.get(op.index())?;
        if expected == 0 || !recv.is_heap() {
            return None;
        }
        let name = match op {
            crate::bytecode::RegExpMethod::Test => "test",
            crate::bytecode::RegExpMethod::Exec => "exec",
            crate::bytecode::RegExpMethod::MatchAll => "matchAll",
            crate::bytecode::RegExpMethod::Replace => "replace",
            crate::bytecode::RegExpMethod::Match => "match",
        };
        let idx = recv.heap_index();
        let proto = match op {
            crate::bytecode::RegExpMethod::Test | crate::bytecode::RegExpMethod::Exec => {
                if !matches!(self.heap.get(idx), HeapObj::RegExp(_))
                    || self
                        .arr_props
                        .get(&idx)
                        .is_some_and(|props| props.pos(name).is_some())
                {
                    return None;
                }
                match self.proto_of.get_copied(idx) {
                    None => self.regexp_proto,
                    Some(value) if value.is_heap() => value.heap_index(),
                    _ => return None,
                }
            }
            crate::bytecode::RegExpMethod::MatchAll
            | crate::bytecode::RegExpMethod::Replace
            | crate::bytecode::RegExpMethod::Match => {
                if !self.heap.is_str_like(idx)
                    || self.active_realm_proto(self.str_proto) != self.str_proto
                {
                    return None;
                }
                self.str_proto
            }
        };
        let live = match self.heap.get(proto) {
            HeapObj::Object(map) => if proto == self.regexp_proto {
                self.regexp_proto_pos(map, name)
            } else {
                map.pos(name)
            }
            .and_then(|slot| (!map.attr_at(slot).accessor).then(|| map.val_at(slot))),
            _ => None,
        }?;
        (live.is_heap() && live.heap_index() == expected).then_some(live)
    }

    /// `key in obj` — does `obj` have the property `key`? Own object keys, a
    /// class instance's inherited methods/getters, array indices / `length`,
    /// Map/Set `size`, and class static members. `in` on a primitive throws
    /// in JS; here it's `false` (rare).
    /// `[[HasProperty]]` for a fixed string key — walks the prototype chain
    /// (unlike has_own_property). Allocates a transient key string; used by
    /// ToPropertyDescriptor, where an inherited/accessor field counts as present.
    pub(crate) fn has_property_str(&mut self, obj: Value, key: &str) -> bool {
        let k = self.alloc_str(key.to_string());
        self.has_property(obj, k)
    }

    /// Proxy-aware, THROWING `[[HasProperty]]` for a fixed string key — the
    /// fallible twin of `has_property_str`. ToPropertyDescriptor must use this:
    /// a descriptor that is itself a Proxy answers every field through its `has`
    /// trap, and the infallible walk (which cannot dispatch a trap) reported such
    /// a descriptor as entirely empty.
    pub(crate) fn has_property_str_dyn(&mut self, obj: Value, key: &str) -> Result<bool, Thrown> {
        let k = self.alloc_str(key.to_string());
        self.has_property_dyn(obj, k)
    }

    /// The key's text viewed IN PLACE: `Some` iff `key` is a flat string
    /// whose WTF-8 bytes are valid UTF-8 — byte-identical to what `key_of`
    /// would allocate. A rope / lone-surrogate / Symbol / non-string key is
    /// `None`; the caller falls back to `key_of`. So is a string `key_of`
    /// would escape ("@@…", see `escape_guest_key`).
    #[inline]
    pub(crate) fn flat_key_str(&self, key: Value) -> Option<&str> {
        if !key.is_heap() {
            return None;
        }
        match self.heap.get(key.heap_index()) {
            HeapObj::Str(s) if s.is_wellformed() && !s.as_bytes().starts_with(b"@@") => {
                Some(s.as_str_wf())
            }
            HeapObj::Symbol { prop_key, .. } if super::flat_key_sym_borrow_enabled() => {
                Some(prop_key.as_str())
            }
            _ => None,
        }
    }

    /// The array index a STRING key spells in canonical form — `"0"` or
    /// `[1-9][0-9]{0,9}` valued at most 2^32-2; `"05"`, `"+5"`, `" 5"` and
    /// `"4294967295"` are ordinary string keys. Decided on the key's bytes
    /// in place; a rope/surrogate/Symbol key is judged on its `key_of` text
    /// (which decides identically, and is rare — a for-in snapshot key is a
    /// flat string). `None` for a non-heap key: a numeric key is the
    /// caller's `array_index` fast path, and no other primitive's key text
    /// can spell a canonical index.
    #[inline]
    pub(crate) fn str_key_array_index(&self, key: Value) -> Option<usize> {
        if !key.is_heap() {
            return None;
        }
        match self.flat_key_str(key) {
            Some(k) => canonical_u32_key(k).map(|n| n as usize),
            None => canonical_u32_key(&self.key_of(key)).map(|n| n as usize),
        }
    }

    /// The canonical integer index `key` addresses on an array: a numeric
    /// Value (`array_index`), else a canonical numeric string. Replaces the
    /// `key_of` + `parse::<u32>` + `n.to_string() == k` spelling, which paid
    /// two String allocations per probe to re-derive text the key already
    /// carried; the answers are identical by construction.
    /// `ZIPP_NO_ARRKEY_FAST=1` restores the old spelling so the change is
    /// A/B-able and bisectable on one binary.
    #[inline]
    pub(crate) fn key_array_index(&self, key: Value) -> Option<usize> {
        if let Some(i) = array_index(key) {
            return Some(i);
        }
        if arrkey_fast_enabled() {
            return self.str_key_array_index(key);
        }
        let k = self.key_of(key);
        match k.parse::<u32>() {
            Ok(n) if n != u32::MAX && n.to_string() == k => Some(n as usize),
            _ => None,
        }
    }

    pub(crate) fn has_property(&self, mut obj: Value, key: Value) -> bool {
        // Borrow a flat string key once before walking the prototype chain so
        // ordinary/class objects never allocate a Rust `String` per chain hop.
        let mut owned_k: Option<String> = None;
        let flat_k: Option<&str> = self.flat_key_str(key);
        // The infallible/internal variant cannot surface the shared RangeError,
        // so keep its ordinary (non-Proxy) prototype traversal iterative. The
        // public `in`/Reflect.has path below is fallible and depth-guards every
        // dynamic/Proxy edge instead.
        'prototype_chain: loop {
            if !obj.is_heap() {
                return false;
            }
            let idx = obj.heap_index();
            match self.heap.get(idx) {
                HeapObj::Object(map) => {
                    let k: &str = match flat_k {
                        Some(s) => s,
                        None => owned_k.get_or_insert_with(|| self.key_of(key)).as_str(),
                    };
                    if map.get(k).is_some() {
                        return true;
                    }
                    // %Array.prototype% is an Array exotic: its `length` is a real
                    // own property (virtual, in arr_proto_len), so
                    // `"length" in Object.create(Array.prototype)` is true.
                    if k == "length" && idx == self.arr_proto && self.arr_proto != 0 {
                        return true;
                    }
                    // The global object's SLOT-backed own properties (script `var`s
                    // and function declarations, and the built-ins that never got an
                    // ObjMap entry). `globalThis.assert` read fine while
                    // `"assert" in globalThis` was false, because only the member-get
                    // and descriptor paths consulted the slot table
                    // (staging/sm/Reflect/set.js line 126).
                    if idx == self.global_this
                        && self.global_this != 0
                        && self.global_by_name(k).is_some()
                    {
                        return true;
                    }
                    // A class instance: its class chain's member tables answer for
                    // the levels that still match their prototype objects; past
                    // them (or for a key no table declares) the live chain does —
                    // `C.prototype.z = 1` / `delete C.prototype.m` are visible.
                    if let Some(cidx) = map.class {
                        let next = match self.class_member_lookup(idx, cidx, k) {
                            ClassLookup::Method(_) | ClassLookup::Accessor { .. } => return true,
                            ClassLookup::Live(p) => p,
                            ClassLookup::Miss => self.class_instance_live_proto(idx, cidx),
                        };
                        if !next.is_heap() {
                            return false;
                        }
                        obj = next;
                        continue 'prototype_chain;
                    }
                    // [[HasProperty]] continues up the prototype chain: an explicit
                    // `Object.create` proto, then the base Object.prototype (which
                    // carries toString/hasOwnProperty/valueOf/…). Mirrors get_member's
                    // proto resolution.
                    let proto = if let Some(p) = self.proto_of.get_copied(idx) {
                        p.is_heap().then_some(p)
                    } else {
                        self.default_object_proto(idx, map.is_ctor)
                    };
                    match proto {
                        Some(p) => {
                            obj = p;
                            continue 'prototype_chain;
                        }
                        None => return false,
                    }
                }
                HeapObj::Array(items) => {
                    let len = items.len();
                    // A canonical integer index: a numeric Value, or a canonical numeric
                    // string ("0", not "01"/"-1") — decided on the key's bytes in place
                    // (key_array_index; the old spelling allocated two Strings per probe,
                    // once per key per chain level of the for-in liveness re-check).
                    let int_index = self.key_array_index(key);
                    if let Some(i) = int_index {
                        // An in-range slot is present iff it is not a hole.
                        if i < len && !items[i].is_hole() {
                            return true;
                        }
                        // A hole OR an out-of-range index is not an own element, but it may
                        // be overridden (a defineProperty'd index in arr_props) or inherited
                        // from the prototype chain — [[HasProperty]] must keep walking (an
                        // out-of-range `i` was previously reported absent without this check).
                        // The overlay is keyed by the canonical decimal string, spelled into
                        // a stack buffer — never a per-probe String allocation.
                        if let Some(m) = self.arr_props.get(&idx) {
                            let mut buf = [0u8; 20];
                            if m.pos(crate::heap::index_key(&mut buf, i)).is_some() {
                                return true;
                            }
                        }
                        // Walk the ACTUAL [[Prototype]] (a setPrototypeOf custom proto
                        // carries inherited indices), else %Array.prototype%.
                        let proto = match self.proto_of.get_copied(idx) {
                            Some(p) => p,
                            None if self.arr_proto != 0 => Value::heap(self.arr_proto),
                            None => Value::NULL,
                        };
                        if !proto.is_heap() {
                            return false;
                        }
                        obj = proto;
                        continue 'prototype_chain;
                    }
                    // A non-index key: `length` is always own; else an arr_props named
                    // prop; else inherited. A flat string key's bytes are viewed in
                    // place — key_of allocated a fresh String per probe, per chain
                    // level (ZIPP_NO_ARRKEY_FAST=1 restores that).
                    let kbuf;
                    let k: &str = match arrkey_fast_enabled()
                        .then(|| self.flat_key_str(key))
                        .flatten()
                    {
                        Some(s) => s,
                        None => {
                            kbuf = self.key_of(key);
                            &kbuf
                        }
                    };
                    // (An arguments object's `length` is in the side table, until
                    // it is deleted.)
                    if k == "length" && !self.arguments_objs.contains_key(&idx) {
                        return true;
                    }
                    if self
                        .arr_props
                        .get(&idx)
                        .map_or(false, |m| m.pos(k).is_some())
                    {
                        return true;
                    }
                    if self.regexp_result_prop(idx, &k).is_some() {
                        return true;
                    }
                    // Inherited: the actual [[Prototype]] (custom via setPrototypeOf),
                    // else Array.prototype (push/map/…) then Object.prototype.
                    let proto = match self.proto_of.get_copied(idx) {
                        Some(p) => p,
                        None if self.arr_proto != 0 => Value::heap(self.arr_proto),
                        None => Value::NULL,
                    };
                    if !proto.is_heap() {
                        return false;
                    }
                    obj = proto;
                    continue 'prototype_chain;
                }
                HeapObj::Str(s) => {
                    return match array_index(key) {
                        Some(i) => i < s.units(),
                        None => self.display(key) == "length",
                    }
                }
                HeapObj::Cons { len, .. } => {
                    return match array_index(key) {
                        Some(i) => i < *len,
                        None => self.display(key) == "length",
                    }
                }
                // A TypedArray's integer-indexed exotic own properties (`0 in ta`),
                // then any named own prop (`ta.constructor` override in arr_props),
                // then the %TypedArray%.prototype chain (`"subarray" in ta`).
                HeapObj::TypedArray { .. } => {
                    let kbuf;
                    let k: &str = if crate::vm::zero_alloc_intrinsic_has_enabled() {
                        match flat_k {
                            Some(s) => s,
                            None => owned_k.get_or_insert_with(|| self.key_of(key)).as_str(),
                        }
                    } else {
                        kbuf = self.key_of(key);
                        &kbuf
                    };
                    // A CanonicalNumericIndexString is absorbed by the integer-indexed
                    // exotic [[HasProperty]]: present iff it's a VALID integer index,
                    // and never inherited from the prototype (so `TA.prototype[5]`
                    // does not make `5 in ta` true on a shorter array).
                    if self.is_canonical_numeric_index(k) {
                        return self.ta_valid_index(idx, k).is_some();
                    }
                    if self
                        .arr_props
                        .get(&idx)
                        .map_or(false, |m| m.pos(k).is_some())
                    {
                        return true;
                    }
                    match self.proto_of.get_copied(idx).filter(|p| p.is_heap()) {
                        Some(p) => {
                            obj = p;
                            continue 'prototype_chain;
                        }
                        None => return false,
                    }
                }
                // A class value: its own statics (data + `static get`/`set`),
                // `name`, `length` and `prototype`, then its live [[Prototype]] —
                // the parent class or function, else %Function.prototype%. A
                // private static is found by its class chain alone.
                HeapObj::Class(c) => {
                    let kbuf;
                    let k: &str = if crate::vm::zero_alloc_intrinsic_has_enabled() {
                        match flat_k {
                            Some(s) => s,
                            None => owned_k.get_or_insert_with(|| self.key_of(key)).as_str(),
                        }
                    } else {
                        kbuf = self.key_of(key);
                        &kbuf
                    };
                    if !is_private_key(k) {
                        if self.has_own_property(obj, k) {
                            return true;
                        }
                        let proto = match (self.proto_of.get_copied(idx), c.parent) {
                            (Some(p), _) => p,
                            (None, Some(p)) => Value::heap(p),
                            (None, None) if self.fn_proto != 0 => Value::heap(self.fn_proto),
                            (None, None) => Value::NULL,
                        };
                        if !proto.is_heap() {
                            return false;
                        }
                        obj = proto;
                        continue 'prototype_chain;
                    }
                    let mut cur = Some(idx);
                    while let Some(cidx) = cur {
                        match self.heap.get(cidx) {
                            HeapObj::Class(c) => {
                                if c.statics.get(k).is_some()
                                    || c.static_getters.iter().any(|(n, _)| n == k)
                                    || c.static_setters.iter().any(|(n, _)| n == k)
                                {
                                    return true;
                                }
                                cur = c.parent;
                            }
                            _ => break,
                        }
                    }
                    return false;
                }
                _ => {
                    let kbuf;
                    let k: &str = if crate::vm::zero_alloc_intrinsic_has_enabled() {
                        match flat_k {
                            Some(s) => s,
                            None => owned_k.get_or_insert_with(|| self.key_of(key)).as_str(),
                        }
                    } else {
                        kbuf = self.key_of(key);
                        &kbuf
                    };
                    // Exotic objects (boxed primitives, Date, Promise, RegExp, Weak*,
                    // …) keep their named own props in the arr_props side table.
                    if self
                        .arr_props
                        .get(&idx)
                        .map_or(false, |m| m.pos(k).is_some())
                    {
                        return true;
                    }
                    // A RegExp instance's `lastIndex` is an own data property held
                    // in the heap object itself (not arr_props) —
                    // `"lastIndex" in re` is true.
                    if k == "lastIndex" && matches!(self.heap.get(idx), HeapObj::RegExp(_)) {
                        return true;
                    }
                    // A callable's assigned own properties (`fn.x = …`) live in the
                    // SEPARATE fn_props side table — `"x" in fn` must see them too
                    // (mirrors get_own_property; read_descriptor relies on this for a
                    // Function-object descriptor).
                    if matches!(
                        self.heap.get(idx),
                        HeapObj::Func(_)
                            | HeapObj::Closure { .. }
                            | HeapObj::Bound { .. }
                            | HeapObj::Wrapped { .. }
                            | HeapObj::Native(_)
                            | HeapObj::NativeClosure { .. }
                            | HeapObj::BoundResolver { .. }
                            | HeapObj::CombinatorResolver { .. }
                    ) && self
                        .fn_props
                        .get(&idx)
                        .map_or(false, |m| m.pos(k).is_some())
                    {
                        return true;
                    }
                    // A function's synthesized own properties: `prototype` (ordinary
                    // functions + generators; not arrows/methods/async/bound/native),
                    // `name` and `length`, a legacy sloppy one's `caller`.
                    if (k == "prototype" && self.callable_has_prototype(obj))
                        || self.callable_has_intrinsic(obj, k)
                        || self.fn_has_legacy_caller_prop(idx, k)
                    {
                        return true;
                    }
                    // A boxed String wrapper exposes the wrapped string's chars +
                    // `length` as integer-indexed own properties.
                    if let HeapObj::Boxed { kind: 0, value } = self.heap.get(idx) {
                        let v = *value;
                        let clen = match self.heap.get(v.heap_index()) {
                            HeapObj::Str(s) => Some(s.units()),
                            HeapObj::Cons { len, .. } => Some(*len),
                            _ => None,
                        };
                        if let Some(n) = clen {
                            // The index may arrive as a NUMBER (`4 in str`) or as its
                            // canonical STRING form (`"4" in str`, and every
                            // `Reflect.has`, which passes ToPropertyKey's result).
                            // Only `array_index` was consulted, so the string form
                            // reported absent (staging/sm/Reflect/has.js).
                            let i = array_index(key).or_else(|| match k.parse::<u32>() {
                                Ok(u) if u != u32::MAX && u.to_string() == k => Some(u as usize),
                                _ => None,
                            });
                            if let Some(i) = i {
                                if i < n {
                                    return true;
                                }
                            }
                            if k == "length" {
                                return true;
                            }
                        }
                    }
                    // The prototype chain: an explicit `proto_of`, else the intrinsic
                    // prototype for this object's kind — so inherited methods/accessors
                    // are visible to `in` (`"toFixed" in Object(2.5)`, `"call" in fn`),
                    // mirroring get_member. Without this fallback `in` saw only own
                    // props on a boxed primitive / callable / Date / Promise / …
                    let proto = if let Some(p) = self.proto_of.get_copied(idx) {
                        p.is_heap().then_some(p)
                    } else {
                        let bp = match self.heap.get(idx) {
                            HeapObj::Func(_) | HeapObj::Closure { .. } => {
                                self.callable_dynfn_proto(idx).unwrap_or(self.fn_proto)
                            }
                            HeapObj::Bound { .. }
                            | HeapObj::Wrapped { .. }
                            | HeapObj::Native(_)
                            | HeapObj::NativeClosure { .. }
                            | HeapObj::BoundResolver { .. }
                            | HeapObj::CombinatorResolver { .. } => self.fn_proto,
                            HeapObj::Boxed { kind: 0, .. } => self.str_proto,
                            HeapObj::Boxed { kind: 1, .. } => self.num_proto,
                            HeapObj::Boxed { kind: 2, .. } => self.bool_proto,
                            HeapObj::Boxed { kind: 3, .. } => self.symbol_proto,
                            HeapObj::Boxed { kind: 4, .. } => self.bigint_proto,
                            HeapObj::Date(_) => self.date_proto,
                            HeapObj::Promise { .. } => self.promise_proto,
                            HeapObj::RegExp(_) => self.regexp_proto,
                            // Map/Set previously answered ONLY `"size"` from a
                            // dedicated arm, so neither their assigned own props
                            // (`m.x = 1`) nor their inherited methods (`"has" in m`)
                            // were visible to `in`/Reflect.has — and a for-in whose
                            // prototype is a Map dropped every inherited key (the
                            // per-iteration liveness re-check uses this walk).
                            HeapObj::Map { .. } => self.map_proto,
                            HeapObj::Set(_) => self.set_proto,
                            HeapObj::WeakMap { .. } => self.weakmap_proto,
                            HeapObj::WeakSet(_) => self.weakset_proto,
                            HeapObj::WeakRef(_) => self.weakref_proto,
                            HeapObj::TextCodec(c) if c.decoder => self.text_decoder_proto,
                            HeapObj::TextCodec(_) => self.text_encoder_proto,
                            HeapObj::FinalizationRegistry(_) => self.finreg_proto,
                            HeapObj::Generator(_) => self.gen_proto,
                            HeapObj::AsyncGenerator(_) => self.asyncgen_proto,
                            HeapObj::Iterator { proto, .. } => *proto,
                            HeapObj::IterHelper(_) => self.iterator_helper_proto,
                            _ => 0,
                        };
                        (bp != 0).then_some(Value::heap(bp))
                    };
                    match proto {
                        Some(p) => {
                            obj = p;
                            continue 'prototype_chain;
                        }
                        None => return false,
                    }
                }
            }
        }
    }

    /// The ORDERED lexical private-brand chain of the class body currently
    /// executing — resolved from the running frame's callee (a method/getter/setter
    /// VALUE, or the class value for the ctor/field-init/static block; both recorded
    /// in `method_brand` at MakeClass). `None` outside a class body.
    pub(crate) fn current_private_brands(&self) -> Option<&Vec<u64>> {
        self.private_brands_of(self.frames.last()?.callee)
    }

    /// The lexical private-brand chain of the class body whose code `callee` (a
    /// function VALUE recorded in `method_brand`) runs. `current_private_brands`
    /// asks this for the running frame; a frame-free JIT activation asks it for
    /// its own callee, because the top frame then belongs to a caller.
    /// A function defined INSIDE a class body shares that body's private
    /// scope: `method(){ const self = this; function inner(){ self.#m = 1; } }`
    /// is legal, and so is an arrow doing the same, because a private name is
    /// lexically scoped rather than tied to being a method. Copy the defining
    /// code's chain onto the new function value, so `resolve_private_in` finds
    /// the declaring class from inside it (the textual fall-back it used
    /// instead could not see a private ACCESSOR at all, and would have
    /// accepted another class's same-named private).
    /// Whether closures of `func_id` can ever read `method_brand` (directly or
    /// through a nested closure, class, decorator, `super`, `#private`, or direct
    /// `eval`). Cached per `func_id` in `self.func_needs_brands`.
    pub(crate) fn func_needs_private_brands(&mut self, func_id: u32) -> bool {
        self.func_needs_private_brands_depth(func_id, 0)
    }

    /// Whether `func_id` (or any nested function up to depth 4) can observe
    /// `new.target` (directly or via `DirectEval`). Used at JIT compile time
    /// to license inline `MakeArrow` allocation without `closure_new_target`.
    #[cfg(jit_native)]
    pub(crate) fn func_needs_new_target(&self, func_id: u32) -> bool {
        self.func_needs_new_target_depth(func_id, 0)
    }

    #[cfg(jit_native)]
    fn func_needs_new_target_depth(&self, func_id: u32, depth: u8) -> bool {
        let idx = func_id as usize;
        let func_count = self.main_func_count.saturating_add(self.eval_funcs.len());
        if idx >= func_count || depth >= 4 {
            return true;
        }
        use crate::bytecode::Instr;
        for instr in &self.func(idx).code {
            match *instr {
                Instr::LoadNewTarget { .. } | Instr::DirectEval { .. } => return true,
                Instr::MakeFunc { func_id: child, .. }
                | Instr::MakeClosure { func_id: child, .. }
                | Instr::MakeArrow { func_id: child, .. } => {
                    if self.func_needs_new_target_depth(child, depth + 1) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    fn func_needs_private_brands_depth(&mut self, func_id: u32, depth: u8) -> bool {
        let idx = func_id as usize;
        if idx >= self.funcs.len() {
            return true;
        }
        if idx >= self.func_needs_brands.len() {
            self.func_needs_brands.resize(self.funcs.len(), 0);
        }
        match self.func_needs_brands[idx] {
            1 => return false,
            2 => return true,
            _ => {}
        }
        if depth >= 4 {
            return true;
        }
        let mut needs = false;
        let mut nested: [u32; 8] = [0; 8];
        let mut nested_len = 0usize;
        {
            let fp = &self.funcs[idx];
            if fp.string_constants.iter().any(|s| is_private_key(s)) {
                needs = true;
            } else {
                use crate::bytecode::Instr;
                for instr in &fp.code {
                    match *instr {
                        Instr::LoadClassValue { .. }
                        | Instr::MakeClass { .. }
                        | Instr::DirectEval { .. }
                        | Instr::SetPrivate { .. }
                        | Instr::HasProp { brand: true, .. }
                        | Instr::DecKey { .. }
                        | Instr::DecElem { .. }
                        | Instr::DecClass { .. }
                        | Instr::DecInits { .. }
                        | Instr::DecField { .. }
                        | Instr::SuperCtorFetch { .. }
                        | Instr::SuperCtor { .. }
                        | Instr::SuperCtorSpread { .. }
                        | Instr::SuperBase { .. }
                        | Instr::SuperMethod { .. }
                        | Instr::SuperGet { .. }
                        | Instr::SuperGetComputed { .. }
                        | Instr::SuperGetRef { .. }
                        | Instr::SuperGetRefComputed { .. }
                        | Instr::SuperMethodComputed { .. }
                        | Instr::SuperSet { .. }
                        | Instr::SuperSetComputed { .. }
                        | Instr::SuperGetObj { .. }
                        | Instr::SuperGetObjComputed { .. }
                        | Instr::SuperSetObj { .. }
                        | Instr::SuperSetObjComputed { .. }
                        | Instr::SuperMethodObj { .. }
                        | Instr::SuperMethodObjComputed { .. }
                        | Instr::SuperMethodSpread { .. }
                        | Instr::SuperMethodComputedSpread { .. } => {
                            needs = true;
                            break;
                        }
                        Instr::MakeFunc { func_id: child, .. }
                        | Instr::MakeClosure { func_id: child, .. }
                        | Instr::MakeArrow { func_id: child, .. } => {
                            if nested_len < nested.len() {
                                nested[nested_len] = child;
                                nested_len += 1;
                            } else {
                                needs = true;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if !needs && nested_len > 0 {
            for &child in &nested[..nested_len] {
                if self.func_needs_private_brands_depth(child, depth + 1) {
                    needs = true;
                    break;
                }
            }
        }
        if idx < self.func_needs_brands.len() {
            self.func_needs_brands[idx] = if needs { 2 } else { 1 };
        }
        needs
    }

    /// `SetHomeObject`: the function at `f` belongs to `home`, an object
    /// literal whose `super` it is or a class whose static element it runs. A
    /// class hands it the scope its methods have.
    pub(crate) fn set_function_home(&mut self, f: u32, home: Value) {
        if home.is_heap() && matches!(self.heap.get(home.heap_index()), HeapObj::Class(_)) {
            let func_id = match self.heap.get(f) {
                HeapObj::Func(id) | HeapObj::Closure { func: id, .. } => *id,
                _ => return,
            };
            self.inherit_private_brands(home, f, func_id);
        } else {
            self.record_closure_home(f, home);
        }
    }

    pub(crate) fn inherit_private_brands(&mut self, defining: Value, closure: u32, func_id: u32) {
        if self.method_brand.is_empty() || !defining.is_heap() {
            return;
        }
        if !self.method_brand.has(defining.heap_index()) {
            return;
        }
        if !self.func_needs_private_brands(func_id) {
            return;
        }
        if let Some(chain) = self.method_brand.get(&defining.heap_index()).cloned() {
            self.method_brand.insert(closure, chain);
        }
    }

    pub(crate) fn private_brands_of(&self, callee: Value) -> Option<&Vec<u64>> {
        if !callee.is_heap() {
            return None;
        }
        self.method_brand.get(&callee.heap_index())
    }

    /// Whether `receiver` was constructed by a class evaluation carrying `brand`
    /// (or one of its ancestors) — i.e. the private brand is installed on it.
    /// Walks the instance's class chain collecting each ClassData.private_brand.
    pub(crate) fn instance_has_brand(&self, receiver: Value, brand: u64) -> bool {
        if !receiver.is_heap() {
            return false;
        }
        // A static private member's receiver IS the class value: walk its own
        // chain (the lenient textual paths accept ancestors; the precise
        // static check is private_receiver_ok's receiver==owner).
        if matches!(self.heap.get(receiver.heap_index()), HeapObj::Class(_)) {
            let mut cur = Some(receiver.heap_index());
            while let Some(cidx) = cur {
                match self.heap.get(cidx) {
                    HeapObj::Class(c) => {
                        if c.private_brand == brand {
                            return true;
                        }
                        cur = c.parent;
                    }
                    _ => break,
                }
            }
        }
        // An INSTANCE carries exactly the brands explicitly installed on it —
        // each class in the construction chain installs its own at ITS
        // InitializeInstanceElements point (base: ctor entry; derived: its
        // super() completion). Before that point the class's privates are NOT
        // yet on the instance (prod-private-*-before-super-return), even
        // though map.class already links to the class.
        self.has_brand_entry(receiver.heap_index(), brand)
    }

    /// Whether heap `idx`'s private list holds the brand entry of `brand`
    /// (`BRAND_ENTRY`), which `install_brand` adds.
    #[inline]
    pub(crate) fn has_brand_entry(&self, idx: u32, brand: u64) -> bool {
        if brand_in_map(brand) {
            if let HeapObj::Object(m) = self.heap.get(idx) {
                // A class without private methods marks nothing: its fields say.
                return self.priv_slot(m, brand, BRAND_ENTRY).is_some()
                    || m.keys_iter().any(|k| priv_key_of_brand(k, brand));
            }
        }
        self.private_fields
            .get(&idx)
            .is_some_and(|es| es.iter().any(|e| e.0 == brand && e.1 == BRAND_ENTRY))
    }

    /// Where heap `idx`'s private list holds the brand entry of `brand`:
    /// `pos` when it is there, which every instance of one class hierarchy
    /// shares (its classes install their brands in one order), else found
    /// by a scan. `None` when the brand is not installed.
    #[inline]
    #[cfg_attr(feature = "safe-sandbox", allow(dead_code))]
    pub(crate) fn brand_entry_at(&self, idx: u32, brand: u64, pos: u32) -> Option<usize> {
        if brand_in_map(brand) {
            if let HeapObj::Object(m) = self.heap.get(idx) {
                return self.priv_slot(m, brand, BRAND_ENTRY);
            }
        }
        let es = self.private_fields.get(&idx)?;
        if es.get(pos as usize).is_some_and(|e| e.0 == brand && e.1 == BRAND_ENTRY) {
            return Some(pos as usize);
        }
        es.iter().position(|e| e.0 == brand && e.1 == BRAND_ENTRY)
    }

    /// Every brand installed on an object the private lists still hold, into
    /// `set`: with the lexical chains' brands, the ones whose declared names
    /// the collector keeps.
    pub(crate) fn extend_installed_brands(&self, set: &mut rustc_hash::FxHashSet<u64>) {
        for es in self.private_fields.values() {
            set.extend(es.iter().filter(|e| e.1 == BRAND_ENTRY).map(|e| e.0));
        }
    }

    /// Whether [`Vm::brand_instance`] installs a brand on an instance of the
    /// class at heap `class`: it declares private methods or accessors. (Only
    /// the native tiers' store-only `new` asks.)
    #[cfg_attr(not(jit_native), allow(dead_code))]
    pub(crate) fn class_brands_instances(&self, class: u32) -> bool {
        if self.brand_private_names.is_empty() {
            return false;
        }
        if let HeapObj::Class(c) = self.heap.get(class) {
            return c.has_private_names && (c.brands_instances || !brand_in_map(c.private_brand));
        }
        self.method_brand
            .get(&class)
            .and_then(|c| c.first())
            .is_some_and(|own| self.brand_private_names.contains_key(own))
    }

    /// PrivateBrandAdd: install a class's own private brand on an instance at
    /// its InitializeInstanceElements point. Only classes that DECLARE private
    /// members brand (keeps the side map empty on the hot path).
    #[inline]
    pub(crate) fn brand_instance(&mut self, inst: Value, classval: Value) {
        // No class of the program declares a private name: nothing to
        // install, and the two table lookups below were run for every level
        // of every construction to find that out.
        if self.brand_private_names.is_empty() || !inst.is_heap() || !classval.is_heap() {
            return;
        }
        let ci = classval.heap_index();
        let own = match self.heap.get(ci) {
            HeapObj::Class(c) => {
                if !c.has_private_names
                    || (brand_in_map(c.private_brand)
                        && !c.brands_instances
                        && matches!(self.heap.get(inst.heap_index()), HeapObj::Object(_)))
                {
                    return;
                }
                c.private_brand
            }
            _ => match self.method_brand.get(&ci).and_then(|c| c.first()).copied() {
                Some(b) if self.brand_private_names.contains_key(&b) => b,
                _ => return,
            },
        };
        self.install_brand(inst.heap_index(), own);
    }

    /// The brand entry of `brand` on heap `idx`, unless it is there: the
    /// first of an instance's private entries, which makes its list with
    /// room for all of them (`private_slots_hint`).
    ///
    /// The brands were a list of their own per instance, so constructing an
    /// instance of a class with private fields allocated two, and grew the
    /// field list once or twice on the way: a twentieth of constructing a
    /// three-level hierarchy's instance.
    fn install_brand(&mut self, idx: u32, brand: u64) {
        if brand_in_map(brand) && matches!(self.heap.get(idx), HeapObj::Object(_)) {
            let marks = self
                .brand_private_names
                .get(&brand)
                .is_some_and(|names| names.iter().any(|&(_, k)| k & 8 == 0 && k & 7 != 0));
            if marks {
                self.private_field_set_id(Value::heap(idx), brand, BRAND_ENTRY, Value::UNDEFINED, true);
            }
            return;
        }
        let cap = if self.private_fields.has(idx) {
            0
        } else {
            self.private_slots_hint(idx)
        };
        #[cfg(feature = "instrument")]
        let reserved = self.private_fields_reserved(idx);
        self.heap.clear_leaf(idx);
        let es = self.private_fields.entry(idx).or_insert_with(|| Vec::with_capacity(cap));
        if !es.iter().any(|e| e.0 == brand && e.1 == BRAND_ENTRY) {
            es.push((brand, BRAND_ENTRY, Value::UNDEFINED));
        }
        #[cfg(feature = "instrument")]
        self.private_fields_admit_growth(idx, reserved);
    }

    /// What the private-field table reserves for itself and for heap `idx`'s
    /// list, in the bytes the heap audit counts for them
    /// (`private_side_table_resident_bytes`): three capacities and one. Read
    /// before and after an entry is added, the difference is what the add
    /// reserved, to the byte. `None` without a recorder, which is every
    /// unmetered run.
    #[cfg(feature = "instrument")]
    #[inline]
    fn private_fields_reserved(&self, idx: u32) -> Option<usize> {
        self.instr_rec.as_ref()?;
        let list = self
            .private_fields
            .get(&idx)
            .map_or(0, |m| m.capacity().saturating_mul(std::mem::size_of::<(u64, u32, Value)>()));
        Some(self.private_fields.flat_reserved_bytes().saturating_add(list))
    }

    /// Count what adding to heap `idx`'s private entries reserved since
    /// `before` was read (`private_fields_reserved`) against a metered VM's
    /// heap ceiling (`instrument_admit_external_bytes`).
    #[cfg(feature = "instrument")]
    #[inline]
    fn private_fields_admit_growth(&self, idx: u32, before: Option<usize>) {
        if let (Some(before), Some(after)) = (before, self.private_fields_reserved(idx)) {
            self.instrument_admit_external_bytes(after.saturating_sub(before));
        }
    }

    /// How many private entries a class instance at heap `idx` gets from its
    /// construction: for each class along its class's `parent` chain that
    /// declares private names, its brand and its instance fields. Counted
    /// once per class (`ClassData::private_slots`); 0 for anything else.
    fn private_slots_hint(&self, idx: u32) -> usize {
        let Some(class) = (match self.heap.get(idx) {
            HeapObj::Object(m) => m.class,
            _ => None,
        }) else {
            return 0;
        };
        let HeapObj::Class(c) = self.heap.get(class) else {
            return 0;
        };
        let known = c.private_slots.get();
        if known != 0 {
            return known as usize;
        }
        let mut n = 0u32;
        let mut cur = Some(class);
        for _ in 0..64 {
            let Some(ci) = cur else { break };
            let HeapObj::Class(level) = self.heap.get(ci) else {
                break;
            };
            let own = self.method_brand.get(&ci).and_then(|b| b.first());
            if let Some(names) = own.and_then(|b| self.brand_private_names.get(b)) {
                n += 1 + names.iter().filter(|(_, k)| *k == 0).count() as u32;
            }
            cur = level.parent;
        }
        c.private_slots.set(n.max(1));
        n as usize
    }

    /// Infallible extensibility of a plain heap target (no proxy traps): an
    /// Object's flag; string/symbol/bigint primitives are never extensible
    /// targets; everything else (Array/Class/Date/…) keeps its flag in the
    /// arr_props side table (where preventExtensions stores it).
    pub(crate) fn target_is_extensible(&self, v: Value) -> bool {
        if !v.is_heap() {
            return true;
        }
        match self.heap.get(v.heap_index()) {
            HeapObj::Object(m) => m.extensible,
            HeapObj::Str(_)
            | HeapObj::Cons { .. }
            | HeapObj::Symbol { .. }
            | HeapObj::BigInt(_)
            | HeapObj::BigIntBig(_) => false,
            _ => self
                .arr_props
                .get(&v.heap_index())
                .map_or(true, |m| m.extensible),
        }
    }

    /// Checked InitializeInstanceElements / PrivateBrandAdd / PrivateFieldAdd
    /// entry: adding `classval`'s private elements to `inst` (when the class
    /// declares any) throws TypeError if `inst` ALREADY carries this class's
    /// own brand (double initialization via return-override — spec
    /// PrivateMethodOrAccessorAdd/PrivateFieldAdd step "entry is not empty"),
    /// or if `inst` is non-extensible (nonextensible-applies-to-private).
    /// `is_override` gates the duplicate check: a NORMAL instance's map.class
    /// chain carries the constructing class's brand by construction (that is
    /// the pending initialization, not a completed one).
    pub(crate) fn private_init_checked(
        &mut self,
        inst: Value,
        classval: Value,
        is_override: bool,
    ) -> Result<(), Thrown> {
        // As `brand_instance`: with no declared private name anywhere there
        // is no brand to check or install.
        if self.brand_private_names.is_empty() || !inst.is_heap() || !classval.is_heap() {
            return Ok(());
        }
        let own = match self.heap.get(classval.heap_index()) {
            HeapObj::Class(c) => {
                if !c.has_private_names {
                    return Ok(());
                }
                c.private_brand
            }
            _ => match self
                .method_brand
                .get(&classval.heap_index())
                .and_then(|c| c.first())
            {
                Some(&b) => b,
                None => return Ok(()),
            },
        };
        // A brand without declared names is one `brand_instance` installs
        // nothing for.
        let Some(names) = self.brand_private_names.get(&own) else {
            return Ok(());
        };
        let has_instance_privates = names.iter().any(|(_, k)| k & 8 == 0);
        if has_instance_privates {
            if is_override && self.has_brand_entry(inst.heap_index(), own) {
                return Err(Thrown::from_static(
                    "TypeError: cannot initialize the same private elements twice on an object",
                ));
            }
            if let HeapObj::Object(m) = self.heap.get(inst.heap_index()) {
                if !m.extensible {
                    return Err(Thrown::from_static(
                        "TypeError: cannot define private elements on a non-extensible object",
                    ));
                }
            }
        }
        // `brand_instance`, with the brand and its names already looked up.
        self.install_brand(inst.heap_index(), own);
        Ok(())
    }

    /// The activation's EvalScope, CREATING it on the frame when the running
    /// function contains a sloppy function-context direct eval: closures made
    /// BEFORE the eval call must share the scope the eval later populates.
    pub(crate) fn ensure_frame_eval_scope(&mut self, frame_idx: usize) -> Option<u32> {
        if let Some(sc) = self.frame_eval_scope(frame_idx) {
            return Some(sc);
        }
        if self.func_has_sloppy_eval(self.frames[frame_idx].func as usize) {
            let s = self
                .heap
                .alloc(HeapObj::EvalScope(std::collections::HashMap::new()));
            self.frames[frame_idx].eval_scope = s;
            return Some(s);
        }
        None
    }

    /// Memoised: does this function's code contain a DirectEval whose var
    /// environment is a FUNCTION activation (sloppy, non-global var env)?
    fn func_has_sloppy_eval(&mut self, func_id: usize) -> bool {
        if func_id >= self.sloppy_eval_memo.len() {
            self.sloppy_eval_memo.resize(func_id + 1, 0);
        }
        match self.sloppy_eval_memo[func_id] {
            1 => false,
            2 => true,
            _ => {
                let has = self.func(func_id).eval_calls.iter().any(|c| {
                    !c.flags.has(crate::bytecode::EvalFlags::VAR_ENV_IS_GLOBAL)
                        && !c.flags.has(crate::bytecode::EvalFlags::STRICT_CALLER)
                });
                self.sloppy_eval_memo[func_id] = if has { 2 } else { 1 };
                has
            }
        }
    }

    /// The running activation's dynamic EvalScope: the frame's own, or the
    /// one stamped on its callee (closures created under an eval scope).
    pub(crate) fn frame_eval_scope(&self, frame_idx: usize) -> Option<u32> {
        let f = &self.frames[frame_idx];
        if f.eval_scope != u32::MAX {
            return Some(f.eval_scope);
        }
        if f.callee.is_heap() {
            return self.closure_eval_scope.get(&f.callee.heap_index()).copied();
        }
        None
    }

    /// The EvalScopes visible to a frame, INNERMOST FIRST: its own (or, failing
    /// that, the one stamped on its callee), then each enclosing scope reached
    /// through `eval_scope_parent`. These are nested variable environments, so a
    /// name must be resolved against all of them — a closure that runs its own
    /// direct eval has a scope of its own AND still sees the one it was created
    /// under.
    pub(crate) fn eval_scope_chain(&self, frame_idx: usize) -> impl Iterator<Item = u32> + '_ {
        let mut cur = self.frame_eval_scope(frame_idx);
        // Bounded: the parent links form a chain of activations, never a cycle,
        // but a corrupt one must not hang the engine.
        let mut budget = 64;
        std::iter::from_fn(move || {
            let sc = cur?;
            budget -= 1;
            cur = if budget > 0 {
                self.eval_scope_parent.get(&sc).copied()
            } else {
                None
            };
            Some(sc)
        })
    }

    /// Dynamic-first lookup for the LoadGlobalDyn family: the current
    /// activation's EvalScope binding for the slot's NAME, if any.
    pub(crate) fn eval_scope_lookup(&self, idx: u32) -> Option<Value> {
        let fi = self.frames.len().checked_sub(1)?;
        let name = self.global_slot_name(idx)?;
        for sc in self.eval_scope_chain(fi) {
            if let HeapObj::EvalScope(m) = self.heap.get(sc) {
                if let Some(v) = m.get(&name) {
                    return Some(*v);
                }
            }
        }
        None
    }

    /// Dynamic-first store: write an EXISTING EvalScope binding; false = fall
    /// back to the ordinary global store.
    pub(crate) fn eval_scope_store(&mut self, idx: u32, v: Value) -> bool {
        let Some(fi) = self.frames.len().checked_sub(1) else {
            return false;
        };
        let Some(name) = self.global_slot_name(idx) else {
            return false;
        };
        // Innermost binding of the name wins, exactly as the read does.
        let Some(target) = self.eval_scope_chain(fi).find(
            |&sc| matches!(self.heap.get(sc), HeapObj::EvalScope(m) if m.contains_key(&name)),
        ) else {
            return false;
        };
        // Nursery barrier: an EvalScope is a mutable heap object like a Cell.
        self.heap.write_barrier_val(target, v);
        if let HeapObj::EvalScope(m) = self.heap.get_mut(target) {
            if let Some(slot) = m.get_mut(&name) {
                *slot = v;
                return true;
            }
        }
        false
    }

    /// PrivateFieldFind: the field's value for the EXACT (instance, brand,
    /// name), or None (spec: empty -> TypeError at the access site).
    pub(crate) fn private_field_get(&self, inst: Value, brand: u64, key: &str) -> Option<Value> {
        self.private_field_get_id(inst, brand, *self.private_name_ids.get(key)?)
    }

    /// The map heap `idx` keeps the private elements of `brand` in: an
    /// ordinary object its own, and the class the brand is of its statics.
    /// `None`: the table on the side has them.
    #[inline]
    fn priv_map_of(&self, idx: u32, brand: u64) -> Option<&ObjMap> {
        if !brand_in_map(brand) {
            return None;
        }
        match self.heap.get(idx) {
            HeapObj::Object(m) => Some(&**m),
            HeapObj::Class(c) if c.private_brand == brand => Some(&c.statics),
            _ => None,
        }
    }

    /// Store `v` in slot `at` of that map.
    fn priv_map_store(&mut self, idx: u32, at: usize, v: Value) {
        if v.is_heap() {
            self.heap.write_barrier_val(idx, v);
        }
        // (As `class_static_data_write`: a call may have it as a constant.)
        #[cfg(jit_native)]
        if matches!(self.heap.get(idx), HeapObj::Class(c) if self.class_slot_called(c.statics.val_at(at))) {
            self.heap.bump_version(idx);
        }
        match self.heap.get_mut(idx) {
            HeapObj::Object(m) => m.set_val_at(at, v),
            HeapObj::Class(c) => c.statics.set_val_at(at, v),
            _ => {}
        }
    }

    /// The slot of its owner's statics a private static member's site in
    /// `func_id`'s code names, `key` being the name: a field's, or a method's.
    /// `None` when `class` is not the class that declares it, or was evaluated
    /// more than once, each with members of its own: the second evaluation
    /// steps the first one's version (`exec_make_class`).
    #[cfg(jit_native)]
    pub(crate) fn priv_static_slot(&self, func_id: u32, class: u32, key: &str) -> Option<u32> {
        let (brand, kind) = self.priv_chains.get(&func_id)?.iter().find_map(|b| {
            let names = self.brand_private_names.get(b)?;
            names.iter().find(|(n, _)| n == key).map(|&(_, k)| (*b, k))
        })?;
        let HeapObj::Class(c) = self.heap.get(class) else {
            return None;
        };
        if c.private_brand != brand || !brand_in_map(brand) || self.class_repeated(c.class_id) {
            return None;
        }
        let slot = match kind {
            8 => self.priv_slot(&c.statics, brand, *self.private_name_ids.get(key)?)?,
            9 => c.statics.pos(key)?,
            _ => return None,
        };
        u32::try_from(slot).ok()
    }

    /// `private_field_get` with the name's id in `private_name_ids` known.
    #[inline]
    pub(crate) fn private_field_get_id(&self, inst: Value, brand: u64, id: u32) -> Option<Value> {
        if !inst.is_heap() {
            return None;
        }
        if let Some(m) = self.priv_map_of(inst.heap_index(), brand) {
            return self.priv_slot(m, brand, id).map(|s| m.val_at(s));
        }
        let fields = self.private_fields.get(&inst.heap_index())?;
        fields
            .iter()
            .find(|&&(b, n, _)| b == brand && n == id)
            .map(|&(_, _, v)| v)
    }

    /// Heap `idx`'s private field `(brand, id)`, looked for at `pos` of its
    /// list first (where its class's instances keep it): its position there
    /// and its value.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) fn private_field_at(&self, idx: u32, brand: u64, id: u32, pos: u32) -> Option<(usize, Value)> {
        if let Some(m) = self.priv_map_of(idx, brand) {
            return self.priv_slot(m, brand, id).map(|s| (s, m.val_at(s)));
        }
        let fields = self.private_fields.get(&idx)?;
        if let Some(&(b, n, v)) = fields.get(pos as usize) {
            if b == brand && n == id {
                return Some((pos as usize, v));
            }
        }
        let at = fields.iter().position(|&(b, n, _)| b == brand && n == id)?;
        Some((at, fields[at].2))
    }

    /// Write the private field of heap `idx` that [`Self::private_field_at`]
    /// found at `at`.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) fn private_field_write(&mut self, idx: u32, brand: u64, at: usize, v: Value) {
        if self.priv_map_of(idx, brand).is_some() {
            self.priv_map_store(idx, at, v);
            return;
        }
        // No holder barrier: the collector roots private field values; a
        // minor takes the young ones from this record (`record_young_value`).
        if let Some(fields) = self.private_fields.get_mut(&idx) {
            fields[at].2 = v;
        }
        self.heap.record_young_value(v);
    }

    /// The key an instance's own map holds the private field `name` under, as
    /// the code of `holder` (a class or one of its functions) names it.
    /// `None` for a name that is no instance field, or of a class whose
    /// instances keep theirs elsewhere (`brand_in_map`).
    #[cfg_attr(not(jit_native), allow(dead_code))]
    pub(crate) fn priv_field_key(&mut self, holder: u32, name: &str) -> Option<std::rc::Rc<str>> {
        let brand = self.method_brand.get(&holder)?.iter().copied().find_map(|b| {
            let kinds = || self.brand_private_names.get(&b).into_iter().flatten().filter(|(n, _)| n == name);
            kinds().next()?;
            Some((b, kinds().all(|&(_, k)| k == 0)))
        });
        let (brand, _) = brand.filter(|&(b, field)| field && brand_in_map(b))?;
        let id = self.private_name_id(name);
        Some(self.priv_key(brand, id))
    }

    /// The key that marks an instance of the class at heap `class` with its
    /// brand (`Self::brand_instance`): `Some(None)` when the class marks
    /// nothing, `None` when its instances keep their marks elsewhere.
    #[allow(clippy::option_option)]
    #[cfg_attr(not(jit_native), allow(dead_code))]
    pub(crate) fn priv_mark_key(&mut self, class: u32) -> Option<Option<std::rc::Rc<str>>> {
        let HeapObj::Class(c) = self.heap.get(class) else {
            return None;
        };
        if !c.has_private_names {
            return Some(None);
        }
        let (brand, marks) = (c.private_brand, c.brands_instances);
        if !brand_in_map(brand) {
            return None;
        }
        Some(marks.then(|| self.priv_key(brand, BRAND_ENTRY)))
    }

    /// The slot of `(brand, id)` in the map of an ordinary object.
    #[inline]
    fn priv_slot(&self, m: &ObjMap, brand: u64, id: u32) -> Option<usize> {
        self.own_pos(m, self.priv_keys.get(&(brand, id))?)
    }

    /// The key an ordinary object's map holds `(brand, id)` under, which is
    /// one no string and no symbol of a program has (`is_priv_key`).
    pub(crate) fn priv_key(&mut self, brand: u64, id: u32) -> std::rc::Rc<str> {
        self.priv_keys
            .entry((brand, id))
            .or_insert_with(|| {
                if id == BRAND_ENTRY {
                    format!("@@#{brand}:").into()
                } else {
                    format!("@@#{brand}:{id}").into()
                }
            })
            .clone()
    }

    /// Whether the instance has the private field `(brand, key)`.
    pub(crate) fn private_field_has(&self, inst: Value, brand: u64, key: &str) -> bool {
        self.private_field_get(inst, brand, key).is_some()
    }

    /// The interned id of the private name `key`, made on first use.
    pub(crate) fn private_name_id(&mut self, key: &str) -> u32 {
        if let Some(&id) = self.private_name_ids.get(key) {
            return id;
        }
        let id = self.private_name_ids.len() as u32;
        self.private_name_ids.insert(key.into(), id);
        id
    }

    /// PrivateFieldAdd (`add=true`: upsert — field-init stores) or
    /// PrivateFieldSet (`add=false`: only an EXISTING entry). Returns whether
    /// the write happened.
    pub(crate) fn private_field_set(
        &mut self,
        inst: Value,
        brand: u64,
        key: &str,
        v: Value,
        add: bool,
    ) -> bool {
        if !inst.is_heap() {
            return false;
        }
        let id = if add {
            self.private_name_id(key)
        } else {
            match self.private_name_ids.get(key) {
                Some(&id) => id,
                None => return false,
            }
        };
        self.private_field_set_id(inst, brand, id, v, add)
    }

    /// `private_field_set` with the name's id in `private_name_ids` known.
    pub(crate) fn private_field_set_id(
        &mut self,
        inst: Value,
        brand: u64,
        id: u32,
        v: Value,
        add: bool,
    ) -> bool {
        if !inst.is_heap() {
            return false;
        }
        let idx = inst.heap_index();
        if let Some(m) = self.priv_map_of(idx, brand) {
            let slot = self.priv_slot(m, brand, id);
            if let Some(slot) = slot {
                self.priv_map_store(idx, slot, v);
            } else if add {
                let key = self.priv_key(brand, id);
                if matches!(self.heap.get(idx), HeapObj::Object(_)) {
                    self.append_own_data(idx, &key, v);
                } else {
                    self.heap.write_barrier_val(idx, v);
                    if let HeapObj::Class(c) = self.heap.get_mut(idx) {
                        c.statics.set(&key, v);
                    }
                    self.heap.bump_version(idx);
                }
            }
            return add || slot.is_some();
        }
        #[cfg(feature = "instrument")]
        let reserved = if add {
            self.private_fields_reserved(inst.heap_index())
        } else {
            None
        };
        let m = if add {
            self.heap.clear_leaf(inst.heap_index());
            self.private_fields.entry(inst.heap_index()).or_default()
        } else {
            match self.private_fields.get_mut(&inst.heap_index()) {
                Some(m) => m,
                None => return false,
            }
        };
        if let Some(e) = m.iter_mut().find(|e| e.0 == brand && e.1 == id) {
            e.2 = v;
            self.heap.record_young_value(v);
            return true;
        }
        if !add {
            return false;
        }
        m.push((brand, id, v));
        self.heap.record_young_value(v);
        #[cfg(feature = "instrument")]
        self.private_fields_admit_growth(inst.heap_index(), reserved);
        true
    }

    /// PrivateFieldAdd at a field initializer's cached site
    /// (`Vm::ic_private_add_fill`), the name resolved: what
    /// `private_set_slow` makes of the add for an extensible ordinary object
    /// that carries the brand and lacks the field. `false`, with nothing
    /// done, for any other receiver, which takes that path.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) fn private_field_add_hit(&mut self, idx: u32, brand: u64, id: u32, v: Value) -> bool {
        if !matches!(self.heap.get(idx), HeapObj::Object(m) if m.extensible) {
            return false;
        }
        if brand_in_map(brand) {
            // Its class's initializers run on an instance made just now.
            return self.private_field_get_id(Value::heap(idx), brand, id).is_none()
                && self.private_field_set_id(Value::heap(idx), brand, id, v, true);
        }
        #[cfg(feature = "instrument")]
        let reserved = self.private_fields_reserved(idx);
        // The brand's entry and the field's absence, in one pass from the
        // end: a class's fields follow its brand's entry (`install_brand`
        // runs before its initializers), so the entries past that one are
        // all a duplicate could be, and an instance's latest class is the
        // one initializing it.
        let Some(m) = self.private_fields.get_mut(&idx) else {
            return false;
        };
        let mut branded = false;
        for e in m.iter().rev() {
            if e.0 == brand {
                if e.1 == id {
                    return false;
                }
                if e.1 == BRAND_ENTRY {
                    branded = true;
                    break;
                }
            }
        }
        if !branded {
            return false;
        }
        m.push((brand, id, v));
        self.heap.record_young_value(v);
        #[cfg(feature = "instrument")]
        self.private_fields_admit_growth(idx, reserved);
        true
    }

    /// Lenient any-brand lookup for the textual-fallback paths (the accessing
    /// chain was unresolvable — e.g. a class defined in a static initializer).
    pub(crate) fn private_field_scan(&self, inst: Value, key: &str) -> Option<Value> {
        if !inst.is_heap() {
            return None;
        }
        let id = *self.private_name_ids.get(key)?;
        let own = match self.heap.get(inst.heap_index()) {
            HeapObj::Object(m) => Some(&**m),
            HeapObj::Class(c) => Some(&c.statics),
            _ => None,
        };
        if let Some((i, m)) = own.and_then(|m| Some((m.slot_keys().find(|(_, k)| priv_key_of_name(k, id))?.0, m))) {
            return Some(m.val_at(i));
        }
        let m = self.private_fields.get(&inst.heap_index())?;
        m.iter().find(|&&(_, n, _)| n == id).map(|&(_, _, v)| v)
    }

    pub(crate) fn private_field_scan_has(&self, inst: Value, key: &str) -> bool {
        self.private_field_scan(inst, key).is_some()
    }

    /// Any-brand write-if-present for the textual-fallback paths.
    pub(crate) fn private_field_scan_set(&mut self, inst: Value, key: &str, v: Value) -> bool {
        if !inst.is_heap() {
            return false;
        }
        let Some(&id) = self.private_name_ids.get(key) else {
            return false;
        };
        let at = match self.heap.get(inst.heap_index()) {
            HeapObj::Object(m) => m.slot_keys().find(|(_, k)| priv_key_of_name(k, id)).map(|(i, _)| i),
            HeapObj::Class(c) => c.statics.slot_keys().find(|(_, k)| priv_key_of_name(k, id)).map(|(i, _)| i),
            _ => None,
        };
        if let Some(at) = at {
            self.priv_map_store(inst.heap_index(), at, v);
            return true;
        }
        let Some(m) = self.private_fields.get_mut(&inst.heap_index()) else {
            return false;
        };
        let Some(e) = m.iter_mut().find(|e| e.1 == id) else {
            return false;
        };
        e.2 = v;
        self.heap.record_young_value(v);
        true
    }

    /// `resolve_private_in(ctx, key)` for the private name `key` that the
    /// access site `site` names (`private_site`), remembered in
    /// `Vm::private_memo` with the name's id in `private_name_ids`:
    /// `(brand, kind, owner, id)`.
    ///
    /// The search compares `key` with the private names of each class on the
    /// accessing chain, on every `this.#x`, and its answer depends only on
    /// the chain and the name. The chain is the running callee's, fixed when
    /// the callee is made (`method_brand`), so the memo is keyed by the callee
    /// itself (`private_memo_key`): its heap index and slot version, which a
    /// reuse of the slot bumps. That spared the chain's own lookup on every
    /// hit (a side-table walk and the chain's buffer), a fifteenth of class
    /// construction with private fields. A brand's declared names are fixed
    /// when its class is made, and kept while a live chain holds the brand,
    /// as the running one does. What can change is `brand_owner`: the
    /// declaring class can die while one of its methods lives on, which makes
    /// the search answer `None`; the collector clears the memo whenever it
    /// drops an entry there.
    ///
    /// The search is out of line: as one call, every `this.#x` paid its
    /// prologue and epilogue.
    #[inline]
    pub(crate) fn resolve_private_site(
        &mut self,
        ctx: Value,
        site: u64,
        key: &str,
    ) -> Option<(u64, u8, u32, u32)> {
        let head = self.private_memo_key(ctx)?;
        let slot = private_memo_index(head, site);
        if let Some(e) = self.private_memo.get(slot) {
            if e.head == head && e.site == site {
                return Some((e.brand, e.kind, e.owner, e.id));
            }
        }
        self.resolve_private_site_miss(ctx, head, slot, site, key)
    }

    /// [`Self::resolve_private_site`]'s search, and the memo's fill.
    #[inline(never)]
    fn resolve_private_site_miss(
        &mut self,
        ctx: Value,
        head: u64,
        slot: usize,
        site: u64,
        key: &str,
    ) -> Option<(u64, u8, u32, u32)> {
        self.private_brands_of(ctx)?.first()?;
        let (brand, kind, owner) = self.resolve_private_in(ctx, key)?;
        let id = self.private_name_id(key);
        let func_id = (site >> 32) as u32;
        if brand_in_map(brand) && !self.priv_chains.contains_key(&func_id) {
            if let Some(chain) = self.private_brands_of(ctx) {
                let chain = chain.clone().into_boxed_slice();
                self.priv_chains.insert(func_id, chain);
            }
        }
        if self.private_memo.is_empty() {
            self.private_memo = vec![PrivateMemo::EMPTY; PRIVATE_MEMO_SLOTS];
        }
        self.private_memo[slot] = PrivateMemo {
            head,
            site,
            brand,
            owner,
            id,
            kind,
        };
        Some((brand, kind, owner, id))
    }

    /// `obj.#x`, read at the `GetProp` at `ip` naming `key` (`name`), once
    /// its site's way-0 hit declined: `Some` value, or `None` when only the
    /// textual check answered and the read goes on as an ordinary one.
    ///
    /// PrivateFieldGet brand check: reading a private member (`obj.#x`) from
    /// an object whose class did not declare it is a TypeError
    /// (has_property_str walks instance own fields + private methods/getters
    /// on the class chain). PrivateFieldGet present iff the element exists
    /// textually AND (when the accessing class's brand chain is resolvable)
    /// the receiver carries the declaring class's brand — the textual half
    /// rejects a wholly-absent member, the brand half rejects a same-named
    /// member of a DIFFERENT class evaluation.
    ///
    /// Out of the dispatch loop: the way-0 hit answers the hot reads, and
    /// inline this was some eighty of that loop's lines.
    #[inline(never)]
    pub(crate) fn private_get_slow(
        &mut self,
        func_id: u32,
        ip: usize,
        name: u32,
        o: Value,
        key: &str,
    ) -> Result<Option<Value>, Thrown> {
        let ctx = self.frames.last().map_or(Value::UNDEFINED, |f| f.callee);
        self.private_get_slow_in(ctx, func_id, ip, name, o, key)
    }

    /// [`Self::private_get_slow`] for code running as `ctx`: compiled code,
    /// whose running callee is not the top frame's (`jit_private_prop_ic`).
    pub(crate) fn private_get_slow_in(
        &mut self,
        ctx: Value,
        func_id: u32,
        ip: usize,
        name: u32,
        o: Value,
        key: &str,
    ) -> Result<Option<Value>, Thrown> {
        let r = self.private_get_found(ctx, func_id, ip, name, o, key);
        if r.is_err() {
            self.priv_unfit.insert((func_id, ip as u32));
        }
        r
    }

    fn private_get_found(
        &mut self,
        ctx: Value,
        func_id: u32,
        ip: usize,
        name: u32,
        o: Value,
        key: &str,
    ) -> Result<Option<Value>, Thrown> {
        let site = private_site(func_id, name);
        if let Some((b, kind, owner, pid)) = self.resolve_private_site(ctx, site, key) {
            // Declaring-class-resolved, KIND-aware access (spec PrivateGet):
            // a method or accessor checks the receiver's brand, then
            // dispatches on the DECLARING class's member kind. A field needs
            // no brand check of its own: its entry exists for this brand on
            // this receiver only once the brand is installed, and a missing
            // one is the same TypeError below.
            if kind & 7 != 0 {
                if !self.private_receiver_ok(o, b, kind, owner) {
                    return Err(Thrown::join3("TypeError: Cannot read private member ", guest_key_text(key), " from an object whose class did not declare it"));
                }
                let r = if kind & 1 != 0 {
                    let m = self
                        .private_member_from_owner(owner, key, (kind & 8) | 1)
                        .unwrap_or(Value::UNDEFINED);
                    // An instance method: the site's way 0 remembers it.
                    #[cfg(not(feature = "safe-sandbox"))]
                    if kind & 8 == 0 && m.is_heap() {
                        self.ic_private_method_fill(func_id, ip, ctx, b, m, o);
                    }
                    m
                } else if kind & 2 != 0 {
                    let g = self
                        .private_member_from_owner(owner, key, (kind & 8) | 2)
                        .unwrap_or(Value::UNDEFINED);
                    self.call_value(g, o, &[])?
                } else {
                    // Setter-only accessor: no [[Get]].
                    return Err(Thrown::join3("TypeError: '", guest_key_text(key), "' was defined without a getter"));
                };
                return Ok(Some(r));
            }
            // Private FIELD: PrivateFieldFind in the side table (empty ->
            // TypeError). Found, the site's way 0 remembers it for the own hit.
            return match self.private_field_get_id(o, b, pid) {
                Some(v) => {
                    #[cfg(not(feature = "safe-sandbox"))]
                    self.ic_private_fill(func_id, ip, ctx, b, pid, o);
                    #[cfg(feature = "safe-sandbox")]
                    let _ = ip;
                    Ok(Some(v))
                }
                None => Err(Thrown::join3("TypeError: Cannot read private member ", guest_key_text(key), " from an object whose class did not declare it")),
            };
        }
        let textual = self.has_property_str(o, key) || self.private_field_scan_has(o, key);
        let present = match self.private_brand_ok(o, key) {
            Some(b) => textual && b,
            None => textual,
        };
        if !present {
            return Err(Thrown::join3("TypeError: Cannot read private member ", guest_key_text(key), " from an object whose class did not declare it"));
        }
        Ok(self.private_field_scan(o, key))
    }

    /// `obj.#x = v` through a `SetProp` naming `key` (`name`): a field
    /// initializer's add, or a compound or update write, once the site's
    /// way-0 hit declined. `true` when a private element took the write;
    /// `false` sends it on as an ordinary one. Out of the dispatch loop, as
    /// [`Self::private_get_slow`] is.
    #[inline(never)]
    pub(crate) fn private_set_slow(
        &mut self,
        func_id: u32,
        ip: usize,
        name: u32,
        o: Value,
        key: &str,
        v: Value,
    ) -> Result<bool, Thrown> {
        let ctx = self.frames.last().map_or(Value::UNDEFINED, |f| f.callee);
        self.private_set_slow_in(ctx, func_id, ip, name, o, key, v)
    }

    /// [`Self::private_set_slow`] for code running as `ctx`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn private_set_slow_in(
        &mut self,
        ctx: Value,
        func_id: u32,
        ip: usize,
        name: u32,
        o: Value,
        key: &str,
        v: Value,
    ) -> Result<bool, Thrown> {
        let r = self.private_set_found(ctx, func_id, ip, name, o, key, v);
        if r.is_err() {
            self.priv_unfit.insert((func_id, ip as u32));
        }
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn private_set_found(
        &mut self,
        ctx: Value,
        func_id: u32,
        ip: usize,
        name: u32,
        o: Value,
        key: &str,
        v: Value,
    ) -> Result<bool, Thrown> {
        let site = private_site(func_id, name);
        if let Some((b2, kind, owner, pid)) = self.resolve_private_site(ctx, site, key) {
            // PrivateFieldSet on a field already present: its entry for this
            // brand exists on this receiver only once the brand is installed,
            // and private fields ignore integrity levels, so the store needs
            // no other check.
            if kind & 7 == 0 && self.private_field_set_id(o, b2, pid, v, false) {
                #[cfg(not(feature = "safe-sandbox"))]
                self.ic_private_fill(func_id, ip, ctx, b2, pid, o);
                return Ok(true);
            }
            // (Only an initializer writes a field that is not there: a class
            // whose brand marks nothing on its instances needs no check.)
            let initializer = kind & 15 == 0
                && brand_in_map(b2)
                && o.is_heap()
                && matches!(self.heap.get(o.heap_index()), HeapObj::Object(_));
            if !initializer && !self.private_receiver_ok(o, b2, kind, owner) {
                return Err(Thrown::join3("TypeError: Cannot write private member ", guest_key_text(key), " to an object whose class did not declare it"));
            }
            if kind & 7 == 0 {
                // PrivateFieldAdd: the field initializer's first store, the
                // entry known absent. Adding a NEW entry to a non-extensible
                // object is a TypeError, checked AT ADD time — the
                // initializer itself may have sealed the instance (`#g =
                // (Object.preventExtensions(this), v)`).
                if o.is_heap() && !self.target_is_extensible(o) {
                    return Err(Thrown::from_static("TypeError: cannot define private elements on a non-extensible object"));
                }
                self.private_field_set_id(o, b2, pid, v, true);
                #[cfg(not(feature = "safe-sandbox"))]
                if kind & 8 == 0 {
                    self.ic_private_add_fill(func_id, ip, ctx, b2, pid, o);
                }
            } else if kind & 4 != 0 {
                let s = self
                    .private_member_from_owner(owner, key, (kind & 8) | 4)
                    .unwrap_or(Value::UNDEFINED);
                self.call_value(s, o, &[v])?;
            } else if kind & 2 != 0 {
                return Err(Thrown::join3("TypeError: '", guest_key_text(key), "' was defined without a setter"));
            } else {
                return Err(Thrown::join2("TypeError: Cannot assign to private method ", guest_key_text(key)));
            }
            return Ok(true);
        }
        #[cfg(feature = "safe-sandbox")]
        let _ = ip;
        // A STATIC private field initializer runs inline in the DEFINING
        // frame (this_override), so the chain is unresolvable there — derive
        // the brand from the receiver class itself.
        if o.is_heap() && matches!(self.heap.get(o.heap_index()), HeapObj::Class(_)) {
            if let Some(own) = self
                .method_brand
                .get(&o.heap_index())
                .and_then(|c| c.first())
                .copied()
            {
                let declares = self
                    .brand_private_names
                    .get(&own)
                    .is_some_and(|ns| ns.iter().any(|(n, k)| n == key && *k == 8));
                if declares {
                    // PrivateFieldAdd on the class object: the initializer
                    // may have sealed it (preventExtensions(C) before the add).
                    if !self.private_field_has(o, own, key) && !self.target_is_extensible(o) {
                        return Err(Thrown::from_static("TypeError: cannot define private elements on a non-extensible object"));
                    }
                    self.private_field_set(o, own, key, v, true);
                    return Ok(true);
                }
            }
        }
        // Unresolvable chain: write an EXISTING table entry (any brand)
        // before falling back to a textual prop.
        Ok(self.private_field_scan_set(o, key, v))
    }

    /// `SetPrivate` (PrivateSet, a user `this.#x = v`) once the site's way-0
    /// hit declined: brand-check first, the private element must be present
    /// on the receiver, else a TypeError (mirrors the GetProp brand check).
    /// Private writes are always strict. Out of the dispatch loop, as
    /// [`Self::private_get_slow`] is.
    #[inline(never)]
    pub(crate) fn private_set_strict(
        &mut self,
        func_id: u32,
        ip: usize,
        name: u32,
        o: Value,
        key: &str,
        v: Value,
    ) -> Result<(), Thrown> {
        let ctx = self.frames.last().map_or(Value::UNDEFINED, |f| f.callee);
        self.private_set_strict_in(ctx, func_id, ip, name, o, key, v)
    }

    /// [`Self::private_set_strict`] for code running as `ctx`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn private_set_strict_in(
        &mut self,
        ctx: Value,
        func_id: u32,
        ip: usize,
        name: u32,
        o: Value,
        key: &str,
        v: Value,
    ) -> Result<(), Thrown> {
        let site = private_site(func_id, name);
        if let Some((b, kind, owner, pid)) = self.resolve_private_site(ctx, site, key) {
            // Declaring-class-resolved, KIND-aware write (spec PrivateSet). A
            // field's entry must EXIST, which is also its brand check: the
            // entry for this brand is on this receiver only once the brand is
            // installed. A method or accessor checks the receiver's brand.
            if kind & 7 == 0 {
                if !self.private_field_set_id(o, b, pid, v, false) {
                    self.priv_unfit.insert((func_id, ip as u32));
                    return Err(Thrown::join3("TypeError: Cannot write private member ", guest_key_text(key), " to an object whose class did not declare it"));
                }
                #[cfg(not(feature = "safe-sandbox"))]
                self.ic_private_fill(func_id, ip, ctx, b, pid, o);
            } else if !self.private_receiver_ok(o, b, kind, owner) {
                return Err(Thrown::join3("TypeError: Cannot write private member ", guest_key_text(key), " to an object whose class did not declare it"));
            } else if kind & 4 != 0 {
                let s = self
                    .private_member_from_owner(owner, key, (kind & 8) | 4)
                    .unwrap_or(Value::UNDEFINED);
                self.call_value(s, o, &[v])?;
            } else if kind & 2 != 0 {
                // Getter-only accessor: no [[Set]].
                return Err(Thrown::join3("TypeError: '", guest_key_text(key), "' was defined without a setter"));
            } else {
                // A private METHOD is not writable.
                return Err(Thrown::join2("TypeError: Cannot assign to private method ", guest_key_text(key)));
            }
            return Ok(());
        }
        #[cfg(feature = "safe-sandbox")]
        let _ = ip;
        let textual = self.has_property_str(o, key) || self.private_field_scan_has(o, key);
        let present = match self.private_brand_ok(o, key) {
            Some(b) => textual && b,
            None => textual,
        };
        if !present {
            return Err(Thrown::join3("TypeError: Cannot write private member ", guest_key_text(key), " to an object whose class did not declare it"));
        }
        if !self.private_field_scan_set(o, key, v) {
            self.set_prop(o, key, v, true)?;
        }
        Ok(())
    }

    /// What `resolve_private_site` remembers for `site` under `ctx`'s chain,
    /// if anything; never resolves. For a caller that can then skip spelling
    /// the name, which only a miss needs.
    #[inline(never)]
    pub(crate) fn private_memo_hit(&self, ctx: Value, site: u64) -> Option<(u64, u8, u32, u32)> {
        if self.private_memo.is_empty() {
            return None;
        }
        let head = self.private_memo_key(ctx)?;
        let e = self.private_memo[private_memo_index(head, site)];
        (e.head == head && e.site == site).then_some((e.brand, e.kind, e.owner, e.id))
    }

    /// `private_memo`'s key for code running as the callee `ctx`: its heap
    /// index and the slot's version, which a reuse of the slot bumps, so a
    /// live callee, and the brand chain it was made with, owns its entries.
    #[inline]
    pub(crate) fn private_memo_key(&self, ctx: Value) -> Option<u64> {
        if !ctx.is_heap() {
            return None;
        }
        let i = ctx.heap_index();
        Some((u64::from(i) << 32) | u64::from(self.heap.version_of(i)))
    }

    /// Forget every remembered private resolution (see
    /// `resolve_private_site`): a class's `brand_owner` entry was dropped.
    pub(crate) fn clear_private_memo(&mut self) {
        self.private_memo.fill(PrivateMemo::EMPTY);
        self.private_epoch = self.private_epoch.wrapping_add(1);
    }

    /// Declaring-class private resolution (kind-aware): walk the brand chain
    /// of `ctx`, the ACCESSING code (see `private_brands_of`), innermost
    /// first; for the first brand that DECLARES `key`, return (brand, kind,
    /// declaring-class heap idx). `None` when the chain is unresolvable, the
    /// name is foreign to the chain, or the declaring class value is unknown
    /// — the caller keeps its textual path. kind bits: 1 = method, 2 =
    /// getter, 4 = setter; 0 = field.
    pub(crate) fn resolve_private_in(&self, ctx: Value, key: &str) -> Option<(u64, u8, u32)> {
        let chain = self.private_brands_of(ctx)?;
        for &b in chain.iter() {
            if let Some(names) = self.brand_private_names.get(&b) {
                if let Some(kind) = names.iter().find(|(n, _)| n == key).map(|&(_, k)| k) {
                    let owner = *self.brand_owner.get(&b)?;
                    return Some((b, kind, owner));
                }
            }
        }
        None
    }

    /// A private member's VALUE from its DECLARING class. `want`: 1 = method,
    /// 2 = getter, 4 = setter (each searches the instance + static lists; a
    /// class cannot declare the same private name twice, so order is moot).
    pub(crate) fn private_member_from_owner(
        &self,
        owner: u32,
        key: &str,
        want: u8,
    ) -> Option<Value> {
        let HeapObj::Class(c) = self.heap.get(owner) else {
            return None;
        };
        let from = |list: &[(String, Value)]| list.iter().find(|(n, _)| n == key).map(|&(_, v)| v);
        let is_static = want & 8 != 0;
        match want & 7 {
            1 => {
                if is_static {
                    c.statics.get(key)
                } else {
                    from(&c.methods)
                }
            }
            2 => from(if is_static {
                &c.static_getters
            } else {
                &c.getters
            }),
            4 => from(if is_static {
                &c.static_setters
            } else {
                &c.setters
            }),
            _ => None,
        }
    }

    /// Spec-side brand check for a RESOLVED private member: a STATIC member's
    /// brand lives on the declaring class VALUE itself (PrivateBrandAdd(F, F) —
    /// not on subclasses, not on instances); an INSTANCE member's brand lives
    /// on constructed instances (map.class chain or return-override extras) —
    /// never on the class value.
    pub(crate) fn private_receiver_ok(&self, recv: Value, b: u64, kind: u8, owner: u32) -> bool {
        if !recv.is_heap() {
            return false;
        }
        if kind & 8 != 0 {
            return recv.heap_index() == owner;
        }
        if matches!(self.heap.get(recv.heap_index()), HeapObj::Class(_)) {
            // A class value reads an INSTANCE private only if it was itself
            // branded as a return-override instance.
            return self.has_brand_entry(recv.heap_index(), b);
        }
        self.instance_has_brand(recv, b)
    }

    /// Brand-aware private presence for accessing private name `key`:
    /// `Some(true/false)` when the accessing class body's brand chain is
    /// resolvable, `None` when not (the caller keeps its textual check).
    ///
    /// Resolution is name-precise: walk the lexical chain INNERMOST-first and, for
    /// the first brand whose class actually DECLARES `key`, require the receiver to
    /// carry THAT specific brand (so a `#x` declared in an enclosing/shadowing
    /// class resolves to the right class, not merely "some class in scope"). If no
    /// chain brand is known to declare `key` (e.g. the name set is incomplete),
    /// fall back to the lenient any-brand check — never tighter than the chain, so
    /// this can only ADD precision, never reject a previously-accepted access.
    pub(crate) fn private_brand_ok(&self, receiver: Value, key: &str) -> Option<bool> {
        self.private_brand_ok_in(self.frames.last()?.callee, receiver, key)
    }

    /// `private_brand_ok` against the brand chain of `ctx`.
    pub(crate) fn private_brand_ok_in(
        &self,
        ctx: Value,
        receiver: Value,
        key: &str,
    ) -> Option<bool> {
        let chain = self.private_brands_of(ctx)?;
        for &b in chain.iter() {
            if self
                .brand_private_names
                .get(&b)
                .is_some_and(|names| names.iter().any(|(n, _)| n == key))
            {
                return Some(self.instance_has_brand(receiver, b));
            }
        }
        // The name is FOREIGN to the entire lexical chain: the access sits in a
        // context whose chain is incomplete (e.g. a class defined inside a
        // STATIC FIELD INITIALIZER runs in the defining frame, so its methods'
        // chains miss the outer class's brand). Defer to the caller's textual
        // fallback rather than rejecting — names DECLARED by a chain brand keep
        // the precise per-evaluation check above.
        if !chain.iter().any(|&b| {
            self.brand_private_names
                .get(&b)
                .is_some_and(|names| !names.is_empty())
        }) || chain.iter().all(|&b| {
            self.brand_private_names
                .get(&b)
                .map_or(true, |names| !names.iter().any(|(n, _)| n == key))
        }) {
            return None;
        }
        Some(chain.iter().any(|&b| self.instance_has_brand(receiver, b)))
    }

    /// PrivateMethodCall's reference half for `recv.#m(...)` (a private `key`),
    /// accessed from the class body whose brand chain `ctx` names: the brand
    /// check (TypeError when the receiver's class did not declare `key`), then
    /// the callee — the declaring class's method, a getter's result, or a
    /// private field's value. `Ok(None)` when no chain brand resolves `key` and
    /// the receiver passes the textual presence check without a private field
    /// value; the caller then takes its ordinary property lookup.
    ///
    /// The interpreter's `CallMethod` passes the running frame's callee, and
    /// its access site (`private_site`) so the resolution is remembered, and
    /// its own position (`fill_at`), where an instance method is remembered
    /// in the site's way 0 as a read's is (`ic_private_method_fill`). The
    /// JIT region-call fallback passes the callee of the code that is
    /// actually running: it used to look `#m` up as a plain property, so one
    /// class could call another class's same-named `#m`.
    pub(crate) fn private_method_callee(
        &mut self,
        ctx: Value,
        recv: Value,
        key: &str,
        site: Option<u64>,
        #[cfg_attr(feature = "safe-sandbox", allow(unused_variables))] fill_at: Option<(u32, usize)>,
    ) -> Result<Option<Value>, Thrown> {
        let resolved = match site {
            Some(site) => self
                .resolve_private_site(ctx, site, key)
                .map(|(b, kind, owner, _)| (b, kind, owner)),
            None => self.resolve_private_in(ctx, key),
        };
        if let Some((b, kind, owner)) = resolved {
            // Declaring-class-resolved, KIND-aware (FIX-3).
            if !self.private_receiver_ok(recv, b, kind, owner) {
                return Err(Thrown::join3("TypeError: Cannot invoke private method ", guest_key_text(key), " on an object whose class did not declare it"));
            }
            let f = if kind & 1 != 0 {
                let m = self
                    .private_member_from_owner(owner, key, (kind & 8) | 1)
                    .unwrap_or(Value::UNDEFINED);
                #[cfg(not(feature = "safe-sandbox"))]
                if let Some((func_id, ip)) = fill_at {
                    if kind & 8 == 0 && m.is_heap() {
                        self.ic_private_method_fill(func_id, ip, ctx, b, m, recv);
                    }
                }
                m
            } else if kind & 2 != 0 {
                let g = self
                    .private_member_from_owner(owner, key, (kind & 8) | 2)
                    .unwrap_or(Value::UNDEFINED);
                self.call_value(g, recv, &[])?
            } else if kind & 4 != 0 {
                return Err(Thrown::join3("TypeError: '", guest_key_text(key), "' was defined without a getter"));
            } else {
                match self.private_field_get(recv, b, key) {
                    Some(v) => v,
                    None => {
                        return Err(Thrown::join3("TypeError: Cannot invoke private method ", guest_key_text(key), " on an object whose class did not declare it"));
                    }
                }
            };
            return Ok(Some(f));
        }
        let textual = self.has_property_str(recv, key) || self.private_field_scan_has(recv, key);
        let present = match self.private_brand_ok_in(ctx, recv, key) {
            Some(b) => textual && b,
            None => textual,
        };
        if !present {
            return Err(Thrown::join3("TypeError: Cannot invoke private method ", guest_key_text(key), " on an object whose class did not declare it"));
        }
        Ok(self.private_field_scan(recv, key))
    }

    /// `key in obj` for a flat string `key` and a plain object `idx`, read off
    /// the key string where it lies: the answer `has_property_dyn`'s
    /// plain-object arm gives, level for level, when every level of the chain
    /// takes that arm. That arm spelled the key afresh with `key_of` at the
    /// receiver and again at each prototype it recursed into, so a miss on a
    /// dictionary paid two allocations and two copies of the key.
    ///
    /// `None` leaves it to that arm: a Symbol or `@@`-escaped key, a string
    /// with a lone surrogate (`key_of` spells it lossily), a deferred
    /// namespace anywhere, and any level that is not an ordinary object, is a
    /// class instance (its member tables answer), the global object (its
    /// slot-backed properties) or `%Array.prototype%` (its exotic `length`).
    fn plain_string_key_has_detail(&self, idx: u32, key: Value) -> Option<PlainHas> {
        if !key.is_heap() || !self.deferred_ns_state.is_empty() {
            return None;
        }
        let HeapObj::Str(js) = self.heap.get(key.heap_index()) else {
            return None;
        };
        let b = js.as_bytes();
        if !js.is_wellformed() || b.starts_with(b"@@") {
            return None;
        }
        let key = js.as_str_wf();
        // The key's table hash, made at the first indexed level and used at
        // every other: a miss through the default chain hashed the key at
        // the receiver, its prototype and %Object.prototype% in turn.
        let mut tag = None;
        let mut saw_class = false;
        let mut recv_clean_class = false;
        #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
        let mut recv_es5_plain = false;
        let mut hops = [0u32; 8];
        let mut nhops: u8 = 0;
        let mut cur = idx;
        for depth in 0..64 {
            if (cur == self.global_this && self.global_this != 0)
                || (cur == self.arr_proto && self.arr_proto != 0)
            {
                return None;
            }
            if depth > 0 {
                if (nhops as usize) < hops.len() {
                    hops[nhops as usize] = cur;
                    nhops += 1;
                } else {
                    nhops = u8::MAX;
                }
            }
            let HeapObj::Object(m) = self.heap.get(cur) else {
                return None;
            };
            #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
            if depth == 0 {
                recv_es5_plain = !m.is_ctor
                    && m.class.is_none()
                    && m.shape() != crate::shape::DICT
                    && self.ic_obj_ok(cur)
                    && self.proto_of.get_copied(cur).is_some_and(|p| p.is_heap());
            } else if recv_es5_plain
                && (m.is_ctor || m.class.is_some() || !self.ic_obj_ok(cur))
            {
                recv_es5_plain = false;
            }
            // A shaped level answers from the (shape, key) memo.
            let at = if m.is_indexed() && m.shape() == crate::shape::DICT {
                m.pos_tagged(
                    key,
                    *tag.get_or_insert_with(|| crate::heap::prop_tag_from_hash(js.seeded_hash())),
                )
            } else {
                self.own_pos(m, key)
            };
            if let Some(slot) = at {
                return Some(if depth == 0 {
                    PlainHas::Own(slot)
                } else if recv_clean_class && nhops <= 8 {
                    PlainHas::ClassProto(hops, nhops)
                } else {
                    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
                    if recv_es5_plain && nhops <= 8 && (slot as usize) < m.vals_len() {
                        let is_getter = m.is_accessor_at(slot);
                        let val = m.val_at(slot);
                        let es5_ok = if is_getter {
                            self.ic_plain_fn(val)
                                .is_some_and(|(fid, _)| !self.func(fid as usize).lexical_this)
                        } else {
                            !val.is_uninitialized()
                        };
                        if es5_ok {
                            return Some(PlainHas::Es5Proto {
                                hops,
                                nhops,
                                vals_ptr: m.vals_ptr_raw() as u64,
                                slot: slot as u32,
                                is_getter,
                            });
                        }
                    }
                    PlainHas::Proto
                });
            }
            if let Some(cidx) = m.class {
                saw_class = true;
                if depth == 0 && !m.is_ctor && !self.class_inst_has_proto(cur) {
                    recv_clean_class = true;
                }
                let next = match self.class_member_lookup(cur, cidx, key) {
                    ClassLookup::Method(_) | ClassLookup::Accessor { .. } => {
                        return Some(if recv_clean_class && nhops <= 8 {
                            PlainHas::ClassProto(hops, nhops)
                        } else {
                            PlainHas::Proto
                        });
                    }
                    ClassLookup::Live(p) => p,
                    ClassLookup::Miss => self.class_instance_live_proto(cur, cidx),
                };
                if next.is_heap() {
                    cur = next.heap_index();
                    continue;
                }
                return Some(if recv_clean_class && nhops <= 8 {
                    PlainHas::ClassAbsent(hops, nhops)
                } else {
                    PlainHas::ClassAbsent([0; 8], u8::MAX)
                });
            }
            cur = match self.proto_of.get_copied(cur) {
                Some(p) if p.is_heap() => p.heap_index(),
                Some(_) => {
                    return Some(if saw_class {
                        if recv_clean_class && nhops <= 8 {
                            PlainHas::ClassAbsent(hops, nhops)
                        } else {
                            PlainHas::ClassAbsent([0; 8], u8::MAX)
                        }
                    } else {
                        #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
                        if recv_es5_plain && nhops > 0 && nhops <= 8 {
                            return Some(PlainHas::Es5Absent(hops, nhops));
                        }
                        PlainHas::Absent
                    });
                }
                // A built-in constructor's chain runs through functions.
                None if m.is_ctor => return None,
                None if self.obj_proto != 0 && cur != self.obj_proto => self.obj_proto,
                None => {
                    return Some(if saw_class {
                        if recv_clean_class && nhops <= 8 {
                            PlainHas::ClassAbsent(hops, nhops)
                        } else {
                            PlainHas::ClassAbsent([0; 8], u8::MAX)
                        }
                    } else {
                        #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
                        if recv_es5_plain && nhops > 0 && nhops <= 8 {
                            return Some(PlainHas::Es5Absent(hops, nhops));
                        }
                        PlainHas::Absent
                    });
                }
            };
        }
        None
    }

    #[cfg(jit_native)]
    fn plain_string_key_has(&self, idx: u32, key: Value) -> Option<bool> {
        self.plain_string_key_has_detail(idx, key)
            .map(|r| !matches!(r, PlainHas::Absent | PlainHas::ClassAbsent(..)))
    }

    /// Plain-object + flat-string `key in obj` with `keyed_slot_memo` lookup
    /// and fill (used by `jit_has_property` and `has_property_dyn`).
    #[inline]
    pub(crate) fn plain_string_key_has_memo(&mut self, idx: u32, key: Value) -> Option<bool> {
        if !key.is_heap() {
            return None;
        }
        let kidx = key.heap_index();
        if let Some(found) = self.keyed_memo_has(idx, kidx) {
            return Some(found);
        }
        let detail = self.plain_string_key_has_detail(idx, key)?;
        Some(match detail {
            PlainHas::Own(slot) => {
                if idx != self.global_this && idx != self.arr_proto {
                    self.keyed_memo_put(idx, kidx, slot);
                }
                true
            }
            PlainHas::Proto => true,
            PlainHas::ClassProto(hops, nhops) => {
                if (nhops as usize) <= hops.len() {
                    self.keyed_memo_put_class_has(idx, kidx, &hops[..nhops as usize], true);
                }
                true
            }
            PlainHas::Absent => {
                self.keyed_memo_put_absent(idx, kidx);
                false
            }
            PlainHas::ClassAbsent(hops, nhops) => {
                if (nhops as usize) <= hops.len() {
                    self.keyed_memo_put_class_has(idx, kidx, &hops[..nhops as usize], false);
                }
                false
            }
            #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
            PlainHas::Es5Proto {
                hops,
                nhops,
                vals_ptr,
                slot,
                is_getter,
            } => {
                if (nhops as usize) <= hops.len() && nhops > 0 && self.realm_global_objs.is_empty() {
                    let key_id = if let HeapObj::Str(js) = self.heap.get(kidx) {
                        let s = js.as_str_wf().to_owned();
                        self.prop_key_id_str(&s)
                    } else {
                        0
                    };
                    if key_id != 0 {
                        let first_proto = hops[0];
                        if is_getter {
                            crate::vm::helpers_misc::es5_proto_memo_put_getter(
                                self,
                                first_proto,
                                key_id,
                                &hops[..nhops as usize],
                                vals_ptr,
                                slot,
                            );
                        } else {
                            crate::vm::helpers_misc::es5_proto_memo_put(
                                self,
                                first_proto,
                                key_id,
                                &hops[..nhops as usize],
                                vals_ptr,
                                slot,
                            );
                        }
                        self.keyed_memo_put_es5_has(idx, kidx, key_id);
                    }
                }
                true
            }
            #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
            PlainHas::Es5Absent(hops, nhops) => {
                if (nhops as usize) <= hops.len() && nhops > 0 && self.realm_global_objs.is_empty() {
                    let key_id = if let HeapObj::Str(js) = self.heap.get(kidx) {
                        let s = js.as_str_wf().to_owned();
                        self.prop_key_id_str(&s)
                    } else {
                        0
                    };
                    if key_id != 0 {
                        let first_proto = hops[0];
                        crate::vm::helpers_misc::es5_proto_memo_put(
                            self,
                            first_proto,
                            key_id,
                            &hops[..nhops as usize],
                            0,
                            u32::MAX,
                        );
                        self.keyed_memo_put_es5_has(idx, kidx, key_id);
                    }
                }
                false
            }
        })
    }

    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn jit_plain_has_memo(&mut self, idx: u32, key: Value) -> Option<bool> {
        if !jit_in_plain_enabled() {
            return None;
        }
        self.plain_string_key_has_memo(idx, key)
    }

    /// `Reflect.get(target, key, receiver)` for a flat string `key` where
    /// `target` and its chain are ordinary objects: what [[Get]] finds, read
    /// through the key where it lies. A data property's value, which no
    /// receiver changes; an accessor's getter, which the caller calls with
    /// the receiver; or nothing, at an explicit null prototype or the end of
    /// the default chain. A trap forwarding with `Reflect.get(t, k, recv)`
    /// spelled the key afresh as a String for every read, and an inherited
    /// getter read that way (`Reflect.get(proto, "x", obj)`) did the same.
    ///
    /// `None` leaves it to the general path. The levels are those of
    /// [`Vm::plain_string_key_miss`]: an exotic or live-slot object
    /// (`ic_obj_ok`), a class instance and a constructor's map decline. So do
    /// a Symbol, an `@@`-spelled key, a lone surrogate, `__proto__`, and an
    /// uninitialized slot. The target alone may be an array with nothing in a
    /// side table, for a present element or its `length`.
    pub(crate) fn plain_chain_get(&self, target: Value, key: Value) -> Option<PlainGet> {
        if !target.is_heap() || !key.is_heap() || !self.deferred_ns_state.is_empty() {
            return None;
        }
        let HeapObj::Str(js) = self.heap.get(key.heap_index()) else {
            return None;
        };
        if !js.is_wellformed() || js.as_bytes().starts_with(b"@@") {
            return None;
        }
        self.plain_chain_get_str(target, js.as_str_wf())
    }

    /// [`Vm::plain_chain_get`] for a key the caller holds as text.
    pub(crate) fn plain_chain_get_str(&self, target: Value, key: &str) -> Option<PlainGet> {
        if !target.is_heap() || !self.deferred_ns_state.is_empty() || key == "__proto__" {
            return None;
        }
        // One table hash for the whole walk, as `plain_string_key_has`.
        let mut tag = None;
        let mut cur = target.heap_index();
        for depth in 0..64 {
            if !self.ic_obj_ok(cur) {
                return None;
            }
            let m = match self.heap.get(cur) {
                HeapObj::Object(m) if !m.is_ctor && m.class.is_none() => m,
                _ if depth == 0 => return self.plain_array_own_data_get(cur, key).map(PlainGet::Data),
                _ => return None,
            };
            let at = if m.is_indexed() && m.shape() == crate::shape::DICT {
                m.pos_tagged(key, *tag.get_or_insert_with(|| crate::heap::prop_tag_of(key)))
            } else {
                self.own_pos(m, key)
            };
            if let Some(slot) = at {
                let v = m.val_at(slot);
                if m.attr_at(slot).accessor {
                    return Some(PlainGet::Getter(v));
                }
                return (!v.is_uninitialized()).then_some(PlainGet::Data(v));
            }
            cur = match self.proto_of.get_copied(cur) {
                Some(p) if p.is_heap() => p.heap_index(),
                // An explicit null prototype: a true miss.
                Some(_) => return Some(PlainGet::Absent),
                None if self.obj_proto != 0 && cur != self.obj_proto => self.obj_proto,
                None => return Some(PlainGet::Absent),
            };
        }
        None
    }

    /// [`Vm::plain_chain_get`] for an array with nothing in a side table: a
    /// present element or its `length`. `None` for anything else: an
    /// arguments object (its elements are mapped to its frame, its `length`
    /// is its own), a hole (the read goes on to the chain), any other kind of
    /// object, any other key. Out of line, so the ordinary-object path
    /// compiles as it did.
    #[inline(never)]
    fn plain_array_own_data_get(&self, idx: u32, key: &str) -> Option<Value> {
        let HeapObj::Array(items) = self.heap.get(idx) else {
            return None;
        };
        if self.arguments_objs.contains_key(&idx) || (!self.arr_props.is_empty() && self.arr_props.contains_key(&idx)) {
            return None;
        }
        if key == "length" {
            return Some(len_value(self.js_array_len(idx)));
        }
        let v = *items.get(crate::heap::canonical_array_index_key(key)? as usize)?;
        (!v.is_hole()).then_some(v)
    }

    /// Proxy-aware [[HasProperty]] (`in` / Reflect.has). Mirrors `has_property`
    /// but is `&mut` so it can dispatch a `has` trap — both when `obj` itself is a
    /// Proxy AND when a Proxy sits in the prototype chain (e.g.
    /// `Object.create(proxy)`), which the immutable `has_property` cannot do.
    /// Whether a `has` trap may answer `false` for the flat string `key`
    /// without its invariant applying, read from a plain `target`'s map: the
    /// target has no own `key`, or has a configurable one and is extensible.
    /// `false` (check the descriptor) for anything else. The check spelled
    /// the key as a String and built a descriptor object to read back.
    fn proxy_has_false_unconstrained(&self, target: Value, key: Value) -> bool {
        if !target.is_heap() || !key.is_heap() {
            return false;
        }
        let ti = target.heap_index();
        if (ti == self.global_this && self.global_this != 0)
            || (ti == self.arr_proto && self.arr_proto != 0)
            || (!self.module_namespaces.is_empty() && self.module_namespaces.contains_key(&ti))
            || !self.deferred_ns_state.is_empty()
        {
            return false;
        }
        let HeapObj::Str(js) = self.heap.get(key.heap_index()) else {
            return false;
        };
        if !js.is_wellformed() || js.as_bytes().starts_with(b"@@") {
            return false;
        }
        let HeapObj::Object(m) = self.heap.get(ti) else {
            return false;
        };
        if m.is_ctor {
            return false;
        }
        match self.own_pos(m, js.as_str_wf()) {
            None => true,
            Some(i) => m.attr_at(i).configurable && m.extensible,
        }
    }

    pub(crate) fn has_property_dyn(&mut self, obj: Value, key: Value) -> Result<bool, Thrown> {
        if !obj.is_heap() {
            return Ok(false);
        }
        let idx = obj.heap_index();
        // The standalone WASM embedder cannot create deferred namespaces.
        // Keep this direct trigger under the same gate as defer_check; one
        // surviving call otherwise retains the entire filesystem loader.
        #[cfg(not(feature = "wasm-no-fs-loader"))]
        if !self.deferred_ns_state.is_empty() && self.deferred_ns_state.contains_key(&idx) {
            let ks = self.key_of(key);
            if Self::defer_key_triggers(&ks) {
                self.defer_ns_trigger(idx)?;
            }
        }
        // A Proxy: dispatch the `has` trap (with the post-trap invariant), or
        // forward to the target's [[HasProperty]] when there is no trap.
        if let Some((target, handler, revoked)) = self.proxy_parts(idx) {
            if revoked {
                return Err(Thrown::from_static(
                    "TypeError: Cannot perform 'has' on a revoked proxy",
                ));
            }
            return match self.proxy_trap(handler, "has")? {
                Some(trap) => {
                    // A string key is the trap's argument as it stands (it
                    // is what `key_to_value(key_of(key))` spells back).
                    let kv = if key.is_heap()
                        && matches!(
                            self.heap.get(key.heap_index()),
                            HeapObj::Str(_) | HeapObj::Cons { .. }
                        ) {
                        key
                    } else {
                        let ks = self.key_of(key);
                        self.key_to_value(&ks)
                    };
                    let res = self.call_value(trap, handler, &[target, kv])?;
                    let present = self.truthy(res);
                    // A `false` result is illegal when the target has the own
                    // property non-configurable, or the target is non-extensible.
                    if !present && !self.proxy_has_false_unconstrained(target, key) {
                        let ks = self.key_of(key);
                        if self.proxy_target_must_keep(target, &ks)?.is_some() {
                            return Err(Thrown::from_static(
                                "TypeError: proxy 'has' returned false for a non-configurable / non-extensible-target own property",
                            ));
                        }
                    }
                    Ok(present)
                }
                None => self.with_native_recursion_guard(|vm| vm.has_property_dyn(target, key)),
            };
        }
        // A plain object: own data property or an inherited method/getter/setter
        // on the class chain; else walk the [[Prototype]] (which may be a Proxy)
        // via has_property_dyn, using has_property's proto resolution. Each
        // `self.heap.get` borrow is scoped so the recursive &mut call is free.
        if matches!(self.heap.get(idx), HeapObj::Object(_)) {
            if key.is_heap() {
                self.heap.flatten(key.heap_index());
                if let Some(found) = self.plain_string_key_has_memo(idx, key) {
                    return Ok(found);
                }
            }
            // An array-index number (`n in counts`), found by number.
            if let Some(i) = crate::vm::array_index(key) {
                if let Some(found) = self.plain_index_key_has(idx, i, false) {
                    return Ok(found);
                }
            }
            let k = self.key_of(key);
            if matches!(self.heap.get(idx), HeapObj::Object(m) if m.get(&k).is_some()) {
                return Ok(true);
            }
            // %Array.prototype%'s exotic `length` (virtual own prop) — mirrors
            // has_property's Object arm.
            if k == "length" && idx == self.arr_proto && self.arr_proto != 0 {
                return Ok(true);
            }
            // The global object's slot-backed own properties — mirrors
            // `has_property`'s Object arm (see the comment there).
            if idx == self.global_this && self.global_this != 0 && self.global_by_name(&k).is_some()
            {
                return Ok(true);
            }
            let class = match self.heap.get(idx) {
                HeapObj::Object(m) => m.class,
                _ => None,
            };
            let proto = if let Some(cidx) = class {
                // A class instance: the member tables answer while they still
                // describe their prototype objects, the live chain otherwise
                // (see `has_property`). PRIVATE members are not observable via
                // the ordinary [[HasProperty]] (`in` / Reflect.has): a "#..."
                // key skips the tables. (has_property_str keeps them — the
                // legacy textual private brand checks rely on it.)
                let next = if is_private_key(&k) {
                    self.class_instance_live_proto(idx, cidx)
                } else {
                    match self.class_member_lookup(idx, cidx, &k) {
                        ClassLookup::Method(_) | ClassLookup::Accessor { .. } => return Ok(true),
                        ClassLookup::Live(p) => p,
                        ClassLookup::Miss => self.class_instance_live_proto(idx, cidx),
                    }
                };
                next.is_heap().then_some(next)
            } else if let Some(p) = self.proto_of.get_copied(idx) {
                p.is_heap().then_some(p)
            } else {
                let is_ctor = matches!(self.heap.get(idx), HeapObj::Object(m) if m.is_ctor);
                self.default_object_proto(idx, is_ctor)
            };
            return match proto {
                Some(p) => self.with_native_recursion_guard(|vm| vm.has_property_dyn(p, key)),
                None => Ok(false),
            };
        }
        // An ARRAY with a custom prototype chain can have a Proxy in it whose
        // 'has' trap must fire with the right (target, key) arguments
        // (has/call-in-prototype-index) — the immutable walk treats it as
        // inert. Check the own properties (dense index / length / arr_props),
        // then recurse dynamically up the ACTUAL chain.
        if matches!(self.heap.get(idx), HeapObj::Array(_)) {
            // NUMERIC-key fast path: resolve the index straight off the Value —
            // `key_of` would allocate a fresh key String per probe, which
            // dominated the hot hole-aware `i in arr` iteration. The canonical
            // key is spelled into a stack buffer only for the (rare) side-table
            // check, and the answers are identical to the general path below
            // (key_of of a canonical numeric Value IS the decimal of `i`).
            if let Some(i) = array_index(key) {
                if matches!(self.heap.get(idx), HeapObj::Array(items) if i < items.len() && !items[i].is_hole())
                {
                    return Ok(true);
                }
                if let Some(m) = self.arr_props.get(&idx) {
                    let mut buf = [0u8; 20];
                    if m.pos(crate::heap::index_key(&mut buf, i)).is_some() {
                        return Ok(true);
                    }
                }
                let proto = match self.proto_of.get_copied(idx) {
                    Some(p) => p,
                    None if self.arr_proto != 0 => Value::heap(self.arr_proto),
                    None => Value::NULL,
                };
                // Default-chain MISS shortcut: the receiver chains to the PLAIN
                // %Array.prototype% → %Object.prototype% (neither re-prototyped),
                // no integer index was ever defined on either (every such write
                // sets `array_proto_has_index` — note_array_proto_index), and
                // %Array.prototype%'s dense store is empty (a direct
                // `Array.prototype[i] = x` lands there) — the index is
                // definitively absent: skip the recursive walk and its
                // per-probe key-string allocations (the hot hole-aware
                // `i in arr` loop spends its time there).
                if !self.array_proto_has_index
                    && proto.is_heap()
                    && proto.heap_index() == self.arr_proto
                    && !self.proto_of.contains_key(&self.arr_proto)
                    && !self.proto_of.contains_key(&self.obj_proto)
                    && matches!(self.heap.get(self.arr_proto), HeapObj::Array(items) if items.is_empty())
                {
                    return Ok(false);
                }
                return match proto.is_heap() {
                    true => self.with_native_recursion_guard(|vm| vm.has_property_dyn(proto, key)),
                    false => Ok(false),
                };
            }
            // The same canonical-index decision as `has_property`'s Array arm,
            // on the key's bytes in place (ZIPP_NO_ARRKEY_FAST=1 restores the
            // key_of + parse + to_string spelling); the key TEXT is needed only
            // for the named arr_props probe on the non-index side.
            let own = if let Some(i) = self.key_array_index(key) {
                matches!(self.heap.get(idx), HeapObj::Array(items) if i < items.len() && !items[i].is_hole())
                    || self.arr_props.get(&idx).map_or(false, |m| {
                        let mut buf = [0u8; 20];
                        m.pos(crate::heap::index_key(&mut buf, i)).is_some()
                    })
            } else {
                let kbuf;
                let k: &str = match arrkey_fast_enabled()
                    .then(|| self.flat_key_str(key))
                    .flatten()
                {
                    Some(s) => s,
                    None => {
                        kbuf = self.key_of(key);
                        &kbuf
                    }
                };
                (k == "length" && !self.arguments_objs.contains_key(&idx))
                    || self
                        .arr_props
                        .get(&idx)
                        .map_or(false, |m| m.pos(k).is_some())
                    || self.regexp_result_prop(idx, k).is_some()
            };
            if own {
                return Ok(true);
            }
            let proto = match self.proto_of.get_copied(idx) {
                Some(p) => p,
                None if self.arr_proto != 0 => Value::heap(self.arr_proto),
                None => Value::NULL,
            };
            return match proto.is_heap() {
                true => self.with_native_recursion_guard(|vm| vm.has_property_dyn(proto, key)),
                false => Ok(false),
            };
        }
        // A TypedArray with a USER prototype chain can have a Proxy in it whose
        // 'has' trap must fire (the immutable walk below treats it as inert):
        // absorb canonical numeric indices, check arr_props own props, then
        // recurse dynamically up the chain.
        if matches!(self.heap.get(idx), HeapObj::TypedArray { .. }) {
            let k = self.key_of(key);
            if self.is_canonical_numeric_index(&k) {
                return Ok(self.ta_valid_index(idx, &k).is_some());
            }
            if self
                .arr_props
                .get(&idx)
                .map_or(false, |m| m.pos(&k).is_some())
            {
                return Ok(true);
            }
            return match self.proto_of.get_copied(idx).filter(|p| p.is_heap()) {
                Some(p) => self.with_native_recursion_guard(|vm| vm.has_property_dyn(p, key)),
                None => Ok(false),
            };
        }
        // Another kind of object (a class, a function, a Map, …) carries no
        // Proxy in its built-in prototype chain, but one it was given can.
        let given = self.proto_of.get_copied(idx).or(match self.heap.get(idx) {
            HeapObj::Class(c) => c.parent.map(Value::heap),
            _ => None,
        });
        if let Some(p) = given {
            let k = self.key_of(key);
            if self.has_own_property(obj, &k) {
                return Ok(true);
            }
            return match p.is_heap() {
                true => self.with_native_recursion_guard(|vm| vm.has_property_dyn(p, key)),
                false => Ok(false),
            };
        }
        // Otherwise the exact immutable walk suffices.
        Ok(self.has_property(obj, key))
    }

    /// The [[Prototype]] of the object `idx` that has none recorded and is no
    /// class instance: %Function.prototype% for a built-in constructor (a
    /// callable object, `is_ctor`), else %Object.prototype%, whose own is null.
    fn default_object_proto(&self, idx: u32, is_ctor: bool) -> Option<Value> {
        if is_ctor && self.fn_proto != 0 && idx != self.fn_proto {
            return Some(Value::heap(self.fn_proto));
        }
        (self.obj_proto != 0 && idx != self.obj_proto).then(|| Value::heap(self.obj_proto))
    }

    /// Whether `key`, a flat string, names an element array `idx` holds or its
    /// `length`: the array has it, so nothing above it on the chain is asked.
    /// `false` settles nothing. A proxy's `get` trap that asks `key in target`
    /// before each read, over an array of a subclass, asked the general walk
    /// for every step of an iteration. An `arguments` object, whose `length`
    /// can be deleted, is left to that walk.
    #[cfg(jit_native)]
    pub(crate) fn array_holds_str_key(&self, idx: u32, key: u32) -> bool {
        let (HeapObj::Array(items), HeapObj::Str(k)) = (self.heap.get(idx), self.heap.get(key)) else {
            return false;
        };
        if !crate::vm::arr_str_has_enabled()
            || (!self.arguments_objs.is_empty() && self.arguments_objs.contains_key(&idx))
        {
            return false;
        }
        match k.as_bytes() {
            b"length" => true,
            [d @ b'0'..=b'9'] => items.get(usize::from(d - b'0')).is_some_and(|v| !v.is_hole()),
            [b'1'..=b'9', rest @ ..] if rest.len() < 9 && rest.iter().all(u8::is_ascii_digit) => {
                let i = k.as_bytes().iter().fold(0usize, |n, d| n * 10 + usize::from(d - b'0'));
                items.get(i).is_some_and(|v| !v.is_hole())
            }
            _ => false,
        }
    }

    /// READ-ONLY, infallible `in` for the JIT region helper (`jit_has_property`).
    /// Returns `Some(present)` when the answer is computable WITHOUT running user
    /// code (no Proxy `has` trap, no object-key ToString coercion) and WITHOUT a
    /// TypeError, so it matches the interpreter's `in` (HasProp, brand=false) arm
    /// bit-for-bit; returns `None` (deopt) for every case the interpreter would
    /// handle by throwing or by re-entering user code, so the region bails and the
    /// interpreter re-executes the op with full semantics.
    ///
    /// Deopt cases (the interpreter path that the helper declines to replicate):
    ///   - RHS not an Object — `in` throws a TypeError.
    ///   - key is a heap value that is NOT a flat string (an object/Symbol key:
    ///     `coerce_index_key` runs ToString / ToPrimitive = user code, or maps a
    ///     Symbol to its key form). A Number or String/Cons key needs none.
    ///   - the receiver, or ANY node on its prototype chain, is a Proxy (the `has`
    ///     trap is user code) or carries deferred-namespace state (a getter-like
    ///     trigger). Proxies are vanishingly rare in hot `i in arr` loops.
    /// Everything else is a pure read-only chain walk, so it delegates to the
    /// infallible `has_property` — identical to what `has_property_dyn` computes
    /// for a non-Proxy chain. `has_property` is `&self`: it performs no VM-heap
    /// allocation (only a transient Rust `key_of` String for the rare arr_props
    /// overlay probe), so no GC safe point and no pinned-pointer concern.
    #[cfg(jit_native)]
    pub(crate) fn has_property_jit(&self, obj: Value, key: Value) -> Option<bool> {
        // Fast single-pass plain-object + flat-string path: `plain_string_key_has`
        // rejects non-Object receivers, Proxies, class instances, deferred
        // namespaces, `#`-private keys, `@@`-escaped keys, and non-flat/lone-
        // surrogate strings at every chain level, avoiding the redundant
        // `str_wtf8_cow` + 64-level Proxy pre-walk below.
        if obj.is_heap() && key.is_heap() && jit_in_plain_enabled() {
            if let Some(found) = self.plain_string_key_has(obj.heap_index(), key) {
                return Some(found);
            }
        }
        // RHS must be an Object (else `in` throws).
        if !self.is_object_value(obj) {
            return None;
        }
        // ── absent integer index on a pristine dense array ──────────────────
        // `i in holey` where `i` is a HOLE or out of range. This is the hot half
        // of a hole-aware scan (`if (i in a) …`) and the region JIT routes every
        // such probe here: the inline in `codegen/region_mem.rs` answers `true`
        // call-free for a PRESENT element but cannot invent a `false`, because an
        // absent index may still be inherited.
        //
        // It is provably absent when nothing in the chain can supply an index:
        // `array_proto_has_index` is the existing protector (set the moment an
        // integer-like key is defined on Array.prototype/Object.prototype), the
        // receiver has no own side table, and its prototype is the intrinsic.
        // Answering here skips the 64-level Proxy walk below AND the generic
        // `has_property`, whose `arr_props` probe formats the index into a fresh
        // String on every call. Measured: that probe was 26 ns/element against
        // node's 0.9, and 55% of sparse-array's entire gap to node.
        //
        // W19 (M3): THE OVERLAY ARM. The guard above used to include
        // `!array_elements_overlaid(idx)`, which refused the shortcut at the
        // RECEIVER level: one sparse element anywhere sent EVERY probe on that
        // array — including the ones landing inside its dense prefix — down the
        // generic walk. Measured on sparse-array's `sp` (a 1,047,501-slot dense
        // prefix plus 39,161 overlay entries): `i in sp` cost 88.4 ns against
        // node's 29.5, and an in-prefix probe cost 81.9 ns against 84.0 ns past
        // it — indistinguishable, i.e. the dense half was paying the sparse
        // price. `hasOwn.call(sp, i)` on the SAME receiver cost 36.8 ns, because
        // it routes through `has_own_index_fast`, which answers the overlay
        // directly. This arm gives `in` that same answer:
        //   * a dense in-range non-hole slot is an own element → `true`
        //     (`in` needs no chain walk once an own property is found);
        //   * otherwise, when a side table can shadow an element, ONE `pos`
        //     probe on the canonical index key — `index_key` formats into a
        //     `[0u8; 20]` stack buffer, so this allocates nothing — and its
        //     presence IS the answer for every descriptor shape, accessor and
        //     non-enumerable included, exactly as the shipped `hasOwn` path
        //     already answers it (construct/iterate.rs:404-414);
        //   * otherwise absent, which is the pre-wave answer unchanged.
        // A `!extensible` (sealed/frozen) array reaches the probe too and gets
        // the same correct answer, since `overlays_elements` folds integrity in.
        // Excluded, as before: a `setPrototypeOf`'d receiver and every arguments
        // object (both recorded in `proto_of`), a Proxy or a non-Array receiver
        // (not a `HeapObj::Array`, so the 64-level walk below still runs), and a
        // negative key (an ordinary named property such as "-1", which must
        // retain the full chain walk below).
        if !self.array_proto_has_index && key.is_int() && obj.is_heap() {
            let idx = obj.heap_index();
            if !self.proto_of.contains_key(&idx) {
                if let HeapObj::Array(items) = self.heap.get(idx) {
                    let k = key.as_int();
                    let overlaid = self.array_elements_overlaid(idx);
                    if k >= 0 {
                        let ku = k as usize;
                        let dense_hit = items.get(ku).is_some_and(|v| !v.is_hole());
                        if !overlaid {
                            if !dense_hit {
                                return Some(false);
                            }
                        } else if crate::codegen::index_in_overlay_enabled() {
                            if dense_hit {
                                return Some(true);
                            }
                            return Some(match self.arr_props.get(&idx) {
                                Some(m) => m.element_pos(ku).is_some(),
                                None => false,
                            });
                        }
                    }
                }
            }
        }
        // A heap key that is not a string or Symbol would need ToPropertyKey
        // coercion (user code) — interpreter only. Numbers, Strings, Cons, and
        // Symbols are property keys verbatim (no user code, no allocation).
        if key.is_heap()
            && !matches!(
                self.heap.get(key.heap_index()),
                HeapObj::Str(_) | HeapObj::Cons { .. } | HeapObj::Symbol { .. }
            )
        {
            return None;
        }
        // A Proxy anywhere in the chain (or a deferred namespace) dispatches user
        // code / a trigger — let the interpreter run it. The walk mirrors
        // has_property/has_property_dyn's proto resolution (explicit proto_of, then
        // the intrinsic prototype for the receiver's kind), capped defensively.
        let mut cur = obj.heap_index();
        for _ in 0..64 {
            if matches!(self.heap.get(cur), HeapObj::Proxy { .. })
                || (!self.deferred_ns_state.is_empty() && self.deferred_ns_state.contains_key(&cur))
            {
                return None;
            }
            let proto = if let Some(p) = self.proto_of.get_copied(cur) {
                if p.is_heap() {
                    p.heap_index()
                } else {
                    0
                }
            } else {
                match self.heap.get(cur) {
                    HeapObj::Object(m) => match m.class {
                        // Another walk's link: the class's prototype object.
                        Some(class) => match self.class_instance_live_proto(cur, class) {
                            p if p.is_heap() => p.heap_index(),
                            _ => 0,
                        },
                        None => self.default_object_proto(cur, m.is_ctor).map_or(0, |p| p.heap_index()),
                    },
                    HeapObj::Class(c) => c.parent.unwrap_or(self.fn_proto),
                    HeapObj::Array(_) | HeapObj::Cons { .. } => self.arr_proto,
                    HeapObj::TypedArray { .. } => 0, // no intrinsic in proto_of → end
                    HeapObj::Func(_)
                    | HeapObj::Closure { .. }
                    | HeapObj::Bound { .. }
                    | HeapObj::Native(_)
                    | HeapObj::NativeClosure { .. }
                    | HeapObj::BoundResolver { .. }
                    | HeapObj::CombinatorResolver { .. } => self.fn_proto,
                    HeapObj::Boxed { kind: 0, .. } => self.str_proto,
                    HeapObj::Boxed { kind: 1, .. } => self.num_proto,
                    HeapObj::Boxed { kind: 2, .. } => self.bool_proto,
                    HeapObj::Date(_) => self.date_proto,
                    HeapObj::Promise { .. } => self.promise_proto,
                    HeapObj::RegExp(_) => self.regexp_proto,
                    _ => 0,
                }
            };
            if proto == 0 || proto == cur {
                break;
            }
            cur = proto;
        }
        // A plain object and an array-index key (flat strings already returned
        // above via `plain_string_key_has`).
        if jit_in_plain_enabled() && matches!(self.heap.get(obj.heap_index()), HeapObj::Object(_)) {
            let idx = obj.heap_index();
            if let Some(i) = array_index(key) {
                if let Some(found) = self.plain_index_key_has(idx, i, false) {
                    return Some(found);
                }
            }
        }
        Some(self.has_property(obj, key))
    }

    /// Internal throws preserve the entire text of an unrecognised error.
    pub(crate) fn alloc_error_from_message(&mut self, raw: &str) -> Value {
        self.alloc_internal_error(raw, false)
    }

    /// A rejection (e.g. import()) strips even an unrecognised prefix and
    /// maps it, and AggregateError, to a base Error.
    pub(crate) fn error_from_thrown(&mut self, msg: &str) -> Value {
        self.alloc_internal_error(msg, true)
    }

    fn alloc_internal_error(&mut self, raw: &str, rejection: bool) -> Value {
        // The separator is two ASCII bytes, hence both slice boundaries
        // are UTF-8 boundaries even in a host-supplied message.
        let bytes = raw.as_bytes();
        let (kind, message) = match bytes.windows(2).position(|pair| pair == b": ") {
            Some(i) => {
                let rest = &raw[i + 2..];
                match native::ERROR_NAMES.iter().position(|n| n.as_bytes() == &bytes[..i]) {
                    Some(k) if !rejection || k < 7 => (k as u8, rest),
                    _ if rejection => (0, rest),
                    _ => (0, raw),
                }
            }
            None => (0, raw),
        };
        let mi = self.heap.alloc_str_copy(message);
        self.alloc_error(kind, Some(mi), true)
    }

    pub(crate) fn make_error(&mut self, kind: u8, msg: Option<Value>) -> Value {
        let msg_idx = match msg {
            Some(m) if m != Value::UNDEFINED => Some(self.to_str_idx(m)),
            _ => None,
        };
        self.alloc_error(kind, msg_idx, false)
    }

    fn alloc_error(&mut self, kind: u8, msg_idx: Option<u32>, internal: bool) -> Value {
        // Only the non-enumerable own message has a shared key. The name is
        // inherited, and subsequent additions (cause, errors) extend this map.
        let map = match msg_idx {
            Some(mi) => self.heap.alloc_error_message_map(Value::heap(mi)),
            None => ObjMap::new(),
        };
        let k = (kind as usize).min(7);
        let obj = self.heap.alloc(HeapObj::Object(Box::new(map)));
        let p = self.error_protos[k];
        if p != 0 {
            self.proto_of.insert(obj, Value::heap(p));
        }
        self.capture_error_stack(obj, Value::UNDEFINED, internal);
        Value::heap(obj)
    }

    /// InstallErrorCause (ES2022): an `options` object with a `cause` (HasProperty:
    /// proto chain + a Proxy `has` trap, observable) gives the error a
    /// non-enumerable own `cause` data property.
    ///
    /// The `has` trap and the `cause` getter are guest code, and a freshly made
    /// error is still only a Rust local here, so it stays rooted across them.
    pub(crate) fn install_error_cause(&mut self, err: Value, options: Value) -> Result<(), Thrown> {
        if !self.is_object_value(options) {
            return Ok(());
        }
        // For ordinary data properties one lookup answers both HasProperty
        // and Get, including a present property whose value is undefined.
        let cause = match self.plain_chain_get_str(options, "cause") {
            Some(PlainGet::Absent) => return Ok(()),
            Some(PlainGet::Data(v)) => v,
            _ => {
                let found = self.with_host_roots(&[err, options], |vm| {
                    let key = vm.alloc_str("cause".to_string());
                    if vm.has_property_dyn(options, key)? {
                        vm.get_prop(options, "cause").map(Some)
                    } else {
                        Ok(None)
                    }
                })?;
                let Some(v) = found else { return Ok(()) };
                v
            }
        };
        // A trap or getter may have promoted the error.
        self.heap.write_barrier_val(err.heap_index(), cause);
        if let HeapObj::Object(m) = self.heap.get_mut(err.heap_index()) {
            m.define("cause", cause, PropAttr::ERROR_DATA);
        }
        Ok(())
    }

    /// AggregateError(errors, …): install the `errors` data property — a
    /// non-enumerable, writable, configurable own array built from
    /// IterableToList(errorsArg) (spec 20.5.7.1 steps 4-5). `iterate_to_vec` runs the
    /// argument's iterator (user code) under a GC lock, so `err` stays live across it.
    pub(crate) fn install_agg_errors(
        &mut self,
        err: Value,
        errors_arg: Value,
    ) -> Result<(), Thrown> {
        // The iteration runs guest code while `err` can still be a Rust local.
        let list = self.with_host_roots(&[err], |vm| vm.iterate_to_vec(errors_arg))?;
        // CreateArrayFromList allocates in the CONSTRUCTOR's realm — the errors
        // array of `new otherRealm.AggregateError([e])` carries the other realm's
        // %Array.prototype% (staging/sm/Error/AggregateError.js line 85).
        let arr = self.alloc_array_current_realm(list);
        self.heap.write_barrier_val(err.heap_index(), arr);
        if let HeapObj::Object(m) = self.heap.get_mut(err.heap_index()) {
            m.define("errors", arr, PropAttr::ERROR_DATA);
        }
        // A `cause` getter that ran before this may have let a minor promote
        // the error; the fresh array is then an old->young store.
        self.heap.write_barrier_val(err.heap_index(), arr);
        Ok(())
    }

    /// Build the `arguments` object for a (non-arrow) function activation. The
    /// element store is still a dense Array (so `arguments[i]`/`.length` stay fast),
    /// but it is given the spec-mandated ordinary shape:
    ///   - [[Prototype]] = %Object.prototype% (arguments is NOT an Array — it must
    ///     not inherit Array.prototype methods);
    ///   - own @@iterator = %Array.prototype.values% { w:t, e:f, c:t };
    ///   - own `callee`: a sloppy function gets a data property = the function
    ///     { w:t, e:f, c:t }; a strict function gets the %ThrowTypeError% poison-pill
    ///     accessor { e:f, c:f } (the unmapped-arguments callee).
    /// (The exotic-vs-ordinary `length` distinction is left as-is for now.)
    /// `mapinfo` = `Some((frame_idx, base, param_count))` for a MAPPED
    /// arguments object (sloppy callee, simple parameter list): the upcoming
    /// frame's position/window, recorded so `arguments[i]` aliases the formal
    /// registers while that frame is live. `None` = unmapped (snapshot).
    pub(crate) fn build_arguments_object(
        &mut self,
        args: Vec<Value>,
        callee: Value,
        // Strictness no longer changes the shape directly — every UNMAPPED
        // arguments object (strict, or sloppy with non-simple params) gets the
        // %ThrowTypeError% callee; kept for call-site readability.
        _is_strict: bool,
        mapinfo: Option<(usize, usize, usize)>,
    ) -> Value {
        let obj_proto = self.obj_proto;
        let array_values = self.default_array_iter;
        // The canonical %ThrowTypeError% (set up at init); a createRealm-child
        // function's strict arguments object gets the CHILD's per-realm
        // singleton (stable within the realm, distinct across realms). Fall
        // back to a fresh thrower only in the unlikely event a strict
        // arguments object is built pre-setup. EVERY unmapped arguments object
        // gets the poison pill — strict functions AND sloppy ones with a
        // non-simple parameter list (CreateUnmappedArgumentsObject step 8).
        let unmapped = mapinfo.is_none();
        let thrower = if unmapped {
            let r = if self.realm_global_objs.is_empty() {
                0
            } else {
                self.get_function_realm(callee)
            };
            if r != 0 {
                self.realm_throw_type_error(r)
            } else if self.throw_type_error != Value::UNDEFINED {
                self.throw_type_error
            } else {
                Value::heap(
                    self.heap
                        .alloc(HeapObj::Native(native::FN_THROW_TYPE_ERROR)),
                )
            }
        } else {
            Value::UNDEFINED
        };
        let argc = args.len();
        let idx = self.heap.alloc(HeapObj::Array(args));
        let map = mapinfo.map(|(frame_idx, base, param_count)| crate::vm::ArgsMap {
            frame_idx,
            base,
            mapped_count: param_count.min(argc),
            unmapped: 0,
            unmapped_hi: Vec::new(),
            state: u32::MAX,
            cells: Vec::new(),
        });
        self.arguments_objs.insert(idx, map);
        if obj_proto != 0 {
            self.note_array_custom_proto(idx, false);
            self.proto_of.insert(idx, Value::heap(obj_proto));
        }
        // `length` is an ORDINARY data property of an arguments object
        // (writable, non-enumerable, configurable — it can hold any value and
        // be deleted), not the Array exotic length. Every Array-length special
        // case is guarded with !arguments_objs.contains.
        let (callee_val, callee_attr) = if unmapped {
            let poison = PropAttr {
                writable: false,
                enumerable: false,
                configurable: false,
                accessor: true,
                setter: thrower,
            };
            (thrower, poison)
        } else {
            let data = PropAttr {
                writable: true,
                enumerable: false,
                configurable: true,
                accessor: false,
                setter: Value::UNDEFINED,
            };
            (callee, data)
        };
        let props = ObjMap::arguments_side_table(
            Value::num(argc as f64),
            array_values,
            callee_val,
            callee_attr,
        );
        // A fresh index has no side-table entry yet (the slot's previous
        // occupant's was pruned when it was freed).
        self.arr_props.insert(idx, props);
        Value::heap(idx)
    }

    /// Whether the use `kind` (`bytecode::ARGS_KEY`…) of a list of the
    /// arguments, with the other operand `f`, is one an `arguments` object
    /// would answer the same (`Instr::ArgsObject`). A pure read.
    #[inline]
    pub(crate) fn args_list_will_do(&self, kind: u8, f: Value) -> bool {
        match kind {
            // An index in the list is an own element of both; one past its end
            // is looked for in the prototypes, which have none.
            crate::bytecode::ARGS_KEY => f.is_int() && f.as_int() >= 0 && !self.array_proto_has_index,
            crate::bytecode::ARGS_APPLY => self.fn_call_apply_pristine(f, "apply"),
            crate::bytecode::ARGS_ITER => self.array_iter_pristine(),
            crate::bytecode::ARGS_SLICE => {
                f.is_heap()
                    && matches!(self.heap.get(f.heap_index()), HeapObj::Native(id) if *id == native::ARRAY_SLICE)
                    && self.realm_global_objs.is_empty()
                    && !self.array_proto_has_index
                    && self.array_species_proto_is_default()
                    && self.fn_call_apply_pristine(f, "call")
            }
            _ => false,
        }
    }

    /// Whether the running activation of `func_id` has parameters that are
    /// elements of an `arguments` object [`Self::make_args_object`] made. Its
    /// compiled code takes them for its own, so a loop of it stays
    /// interpreted.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn params_shared(&self, func_id: u32) -> bool {
        self.frames.last().is_some_and(|f| f.args_obj != u32::MAX && f.func == func_id)
            && self.func(func_id as usize).rest_all
    }

    /// `Instr::ArgsObject` where the use can tell: the real object of the
    /// frame's arguments takes the place of the list of them in `args`. No
    /// one else has seen the list.
    #[cold]
    #[inline(never)]
    pub(crate) fn make_args_object(&mut self, frame_idx: usize, args: u16) {
        let (func, base, callee) = {
            let fr = &self.frames[frame_idx];
            (fr.func as usize, fr.base, fr.callee)
        };
        let at = base + args as usize;
        let list = self.regs[at];
        if !list.is_heap() || self.arguments_objs.contains_key(&list.heap_index()) {
            return;
        }
        let HeapObj::Array(items) = self.heap.get(list.heap_index()) else {
            return;
        };
        let items = items.to_vec();
        let (strict, simple, params) = {
            let p = self.func(func);
            (p.is_strict, p.simple_params, p.param_count as usize)
        };
        let mapinfo = (!strict && simple).then_some((frame_idx, base, params));
        let obj = self.build_arguments_object(items, callee, strict, mapinfo);
        self.regs[at] = obj;
        if mapinfo.is_some() {
            self.frames[frame_idx].args_obj = obj.heap_index();
        }
    }

    /// Re-link a resumed generator/async activation's MAPPED `arguments`
    /// object (recorded in `gen_args_obj` at allocation) to the frame just
    /// pushed at `frame_idx`/`base`, so its [[ParameterMap]] aliases the live
    /// register window again for this resumption. While suspended, the parked
    /// window answers (`args_formal`).
    #[inline]
    pub(crate) fn relink_mapped_args(&mut self, state_idx: u32, frame_idx: usize, base: usize) {
        if !self.gen_args_obj.is_empty() {
            self.relink_mapped_args_of(state_idx, frame_idx, base);
        }
    }

    #[cold]
    #[inline(never)]
    fn relink_mapped_args_of(&mut self, state_idx: u32, frame_idx: usize, base: usize) {
        if let Some(&aidx) = self.gen_args_obj.get(&state_idx) {
            self.link_mapped_args(aidx, frame_idx, base);
        }
    }

    /// Link MAPPED `arguments` object `aidx` to the frame at `frame_idx`, its
    /// function's, with its window at `base`.
    pub(crate) fn link_mapped_args(&mut self, aidx: u32, frame_idx: usize, base: usize) {
        if let Some(Some(m)) = self.arguments_objs.get_mut(&aidx) {
            m.frame_idx = frame_idx;
            m.base = base;
            if let Some(f) = self.frames.get_mut(frame_idx) {
                f.args_obj = aidx;
            }
        }
    }

    /// Where formal `i` of the arguments object `idx` is, if that is mapped to
    /// one still and it outlives the store's copy.
    fn args_formal(&self, idx: u32, i: usize) -> Option<FormalAt> {
        let m = self.arguments_objs.get(&idx)?.as_ref()?;
        if i >= m.mapped_count || m.is_unmapped(i) {
            return None;
        }
        if self.frames.get(m.frame_idx).is_some_and(|f| f.args_obj == idx && f.base == m.base) {
            return Some(FormalAt::Reg(m.base + 1 + i));
        }
        if m.state != u32::MAX && self.parked_regs(m.state).is_some_and(|r| r.len() > 1 + i) {
            return Some(FormalAt::Parked(m.state, 1 + i));
        }
        m.cells.get(i).filter(|c| c.is_heap()).map(|&c| FormalAt::Cell(c))
    }

    /// The register window parked in the suspended activation `idx`.
    fn parked_regs(&self, idx: u32) -> Option<&Vec<Value>> {
        let (state, regs) = match self.heap.get(idx) {
            HeapObj::Generator(g) => (g.state, &g.regs),
            HeapObj::AsyncState(a) => (a.state, &a.regs),
            HeapObj::AsyncGenerator(g) => (g.state, &g.regs),
            _ => return None,
        };
        matches!(state, GenState::Suspended(_)).then_some(regs)
    }

    /// Whether the activation `idx` is suspended.
    pub(crate) fn args_state_parked(&self, idx: u32) -> bool {
        self.parked_regs(idx).is_some()
    }

    /// What is in the register of the formal at `at`: its value, or its cell.
    fn args_formal_raw(&self, at: &FormalAt) -> Value {
        match *at {
            FormalAt::Reg(r) => self.regs[r],
            FormalAt::Parked(g, r) => self.parked_regs(g).map_or(Value::UNDEFINED, |w| w[r]),
            FormalAt::Cell(c) => c,
        }
    }

    /// Mapped-arguments [[Get]]: if `idx` is a mapped arguments object and `i`
    /// a still-mapped formal index, the formal's register (through its cell
    /// when captured) IS the current value. `None` = not mapped / severed /
    /// the frame has ended and no closure has the formal → ordinary
    /// (dense-store) semantics apply.
    pub(crate) fn args_mapped_get(&self, idx: u32, i: usize) -> Option<Value> {
        let v = self.args_formal_raw(&self.args_formal(idx, i)?);
        if v.is_heap() && matches!(self.heap.get(v.heap_index()), HeapObj::Cell) {
            return Some(self.heap.cell_get(v.heap_index()));
        }
        Some(v)
    }

    /// Mapped-arguments [[Set]] companion: write the formal's register
    /// (through its cell) when `idx`/`i` is mapped still. The caller still
    /// performs the ordinary store into the dense slot / side table, keeping
    /// the escape store in sync. Returns whether the alias write happened.
    pub(crate) fn args_mapped_set(&mut self, idx: u32, i: usize, val: Value) -> bool {
        let Some(at) = self.args_formal(idx, i) else {
            return false;
        };
        let cur = self.args_formal_raw(&at);
        if cur.is_heap() {
            // Nursery barrier: a mapped-arguments write through a captured
            // CELL bypasses `Heap::cell_set` (which carries the usual one) —
            // but it must still write through the B189 cell-value mirror, so
            // the payload store itself goes through the heap's dedicated
            // barrier-free entry point.
            self.heap.write_barrier_val(cur.heap_index(), val);
            if self.heap.cell_write_no_barrier(cur.heap_index(), val) {
                return true;
            }
        }
        match at {
            FormalAt::Reg(r) => self.regs[r] = val,
            FormalAt::Parked(g, r) => {
                self.heap.clear_leaf(g);
                self.heap.write_barrier_val(g, val);
                let regs = match self.heap.get_mut(g) {
                    HeapObj::Generator(g) => &mut g.regs,
                    HeapObj::AsyncState(a) => &mut a.regs,
                    HeapObj::AsyncGenerator(g) => &mut g.regs,
                    _ => return false,
                };
                regs[r] = val;
            }
            FormalAt::Cell(_) => return false,
        }
        true
    }

    /// The frame of the mapped arguments object `idx` ends: its elements take
    /// the formals' last values, and those a closure has stay mapped, to
    /// their cells.
    #[cold]
    #[inline(never)]
    pub(crate) fn args_frame_ends(&mut self, idx: u32) {
        self.args_sync_dense(idx);
        let Some(Some(m)) = self.arguments_objs.get(&idx) else {
            return;
        };
        let mapped_count = m.mapped_count;
        let mut cells = Vec::new();
        for i in 0..mapped_count {
            let v = self.args_formal(idx, i).map_or(Value::UNDEFINED, |at| self.args_formal_raw(&at));
            if v.is_heap() && matches!(self.heap.get(v.heap_index()), HeapObj::Cell) {
                cells.resize(i, Value::UNDEFINED);
                cells.push(v);
            }
        }
        for &c in &cells {
            self.heap.write_barrier_val(idx, c);
        }
        self.heap.clear_leaf(idx);
        if let Some(Some(m)) = self.arguments_objs.get_mut(&idx) {
            m.cells = cells;
        }
    }

    /// The activation `state` was just parked with the mapped arguments object
    /// `args`: every resumption links the two again (`relink_mapped_args`).
    pub(crate) fn args_follow_state(&mut self, state: u32, args: u32) {
        self.gen_args_obj.insert(state, args);
        self.heap.clear_leaf(args);
        self.heap.write_barrier_val(args, Value::heap(state));
        if let Some(Some(m)) = self.arguments_objs.get_mut(&args) {
            m.state = state;
        }
    }

    /// Sever formal `i` from `idx`'s [[ParameterMap]] (map.Delete: a deleted
    /// index, an accessor redefine, or a writable:false redefine) — reads and
    /// writes permanently revert to the ordinary property. When `flush`, the
    /// live formal value is copied into the dense slot first so the ordinary
    /// property keeps the latest aliased value.
    pub(crate) fn args_unmap(&mut self, idx: u32, i: usize, flush: bool) {
        let cur = if flush {
            self.args_mapped_get(idx, i)
        } else {
            None
        };
        if let Some(Some(m)) = self.arguments_objs.get_mut(&idx) {
            // (An index past the formals was never mapped: nothing to record,
            // and no bitset sized by an arbitrary index.)
            if i < m.mapped_count {
                m.set_unmapped(i);
            }
        }
        if let Some(v) = cur {
            // Nursery barrier: the flushed formal may be young; the arguments
            // object may be old.
            self.heap.write_barrier_val(idx, v);
            if let HeapObj::Array(items) = self.heap.get_mut(idx) {
                if i < items.len() {
                    items[i] = v;
                }
            }
        }
    }

    /// `Object.freeze` of an arguments object: no element is a formal any more.
    pub(crate) fn args_unmap_all(&mut self, idx: u32) {
        self.args_sync_dense(idx);
        if let Some(Some(m)) = self.arguments_objs.get_mut(&idx) {
            m.mapped_count = 0;
        }
    }

    /// Refresh a mapped arguments object's dense slots from the formal
    /// registers (still-mapped indices only). Called before BULK dense reads
    /// (spread / IterToArray fast paths) that bypass the per-index mapped
    /// [[Get]] hooks; a no-op for everything else.
    pub(crate) fn args_sync_dense(&mut self, idx: u32) {
        let count = match self.arguments_objs.get(&idx) {
            Some(Some(m)) => m.mapped_count,
            _ => return,
        };
        for i in 0..count {
            if let Some(v) = self.args_mapped_get(idx, i) {
                // Nursery barrier (see `args_unmap`).
                self.heap.write_barrier_val(idx, v);
                if let HeapObj::Array(items) = self.heap.get_mut(idx) {
                    if i < items.len() {
                        items[i] = v;
                    }
                }
            }
        }
    }

    /// Allocate a fresh unique `Symbol` with description `desc` (a string Value or
    /// UNDEFINED) and a unique internal prop_key (`@@sym:N`). Recorded in
    /// `symbol_keys` so the symbol can be reflected from an own property key;
    /// the collector drops the entry with a symbol that never was one.
    pub(crate) fn make_symbol(&mut self, desc: Value) -> Value {
        self.symbol_counter += 1;
        let prop_key = format!("@@sym:{}", self.symbol_counter);
        let v = Value::heap(self.heap.alloc(HeapObj::Symbol {
            desc,
            prop_key: crate::heap::SymbolKey::new(prop_key.clone()),
        }));
        self.symbol_keys.insert(prop_key, v);
        self.symbols_fresh.push(v.heap_index());
        v
    }

    /// Allocate a symbol with a FIXED prop_key (well-known `@@iterator` etc., or a
    /// `Symbol.for` registry key) — so distinct call sites share the same key.
    pub(crate) fn make_named_symbol(&mut self, desc: Value, prop_key: &str) -> Value {
        let v = Value::heap(self.heap.alloc(HeapObj::Symbol {
            desc,
            prop_key: crate::heap::SymbolKey::named(prop_key),
        }));
        self.symbol_keys.insert(prop_key.to_string(), v);
        self.symbols_fresh.push(v.heap_index());
        v
    }

    /// Coerce a Value used as a PROPERTY KEY to its string form: a Symbol → its
    /// internal `prop_key` (`@@iterator` / `@@sym:N`), anything else → `display`.
    pub(crate) fn key_of(&self, key: Value) -> String {
        if key.is_heap() {
            if let HeapObj::Symbol { prop_key, .. } = self.heap.get(key.heap_index()) {
                return prop_key.to_string();
            }
        }
        self.string_key(key)
    }

    /// The internal property key for the primitive `key`, which is not a
    /// Symbol: its text, escaped where that is the spelling of a symbol's key
    /// or is not UTF-8 (`escape_guest_key`).
    pub(crate) fn string_key(&self, key: Value) -> String {
        if key.is_heap() {
            if let Some(b) = self.heap.str_exact_if_not_wellformed(key.heap_index()) {
                return super::helpers_numeric::surrogate_key(&b);
            }
        }
        escape_guest_key(self.display(key))
    }

    /// `ToPropertyKey(key)` (7.1.19): a Symbol maps to its registry key; anything
    /// else is `ToString`-coerced (invoking `toString`/`valueOf` on an object and
    /// throwing TypeError for a Symbol-returning conversion). Unlike [`key_of`]
    /// this runs user coercion, so it is `&mut self` and fallible — use it for a
    /// caller-supplied property-name argument (e.g. `Object.defineProperty`).
    pub(crate) fn to_property_key(&mut self, key: Value) -> Result<String, Thrown> {
        // ToPropertyKey: ToPrimitive(key, hint String) FIRST — a Symbol result
        // (from a plain Symbol, or an object whose @@toPrimitive/toString returns a
        // Symbol) is the property key (its "@@…" form); any other primitive is
        // ToString'd. (Without the ToPrimitive step, an object key resolving to a
        // Symbol would wrongly throw "Cannot convert a Symbol value to a string".)
        let prim = self.to_primitive_string(key)?;
        if prim.is_heap() {
            if let HeapObj::Symbol { prop_key, .. } = self.heap.get(prim.heap_index()) {
                return Ok(prop_key.to_string());
            }
            self.charge_text_scan(prim.heap_index());
            if let Some(b) = self.heap.str_exact_if_not_wellformed(prim.heap_index()) {
                return Ok(super::helpers_numeric::surrogate_key(&b));
            }
        }
        self.to_js_string(prim).map(escape_guest_key)
    }

    /// The BigInt value `v`: the immediate for a small value (value.rs), a
    /// heap BigInt otherwise. The one producer of BigInts in the i128 range,
    /// which keeps them canonical.
    #[inline]
    pub(crate) fn make_bigint(&mut self, v: i128) -> Value {
        match Value::small_bigint(v) {
            Some(x) => x,
            None => Value::heap(self.heap.alloc(HeapObj::BigInt(v))),
        }
    }

    /// `ToBigInt(v)` (used by `BigInt(x)`, asIntN/asUintN, and `==`). A non-integer
    /// number → RangeError; symbol/null/undefined/object → TypeError; a bad numeric
    /// string → SyntaxError.
    pub(crate) fn to_bigint(&mut self, v: Value) -> Result<BigVal, Thrown> {
        if let Some(n) = self.bigint_val(v) {
            return Ok(n);
        }
        if v.is_bool() {
            return Ok(BigVal::Small(if v.as_bool() { 1 } else { 0 }));
        }
        // ToBigInt of a Number is a TypeError — a Number is only accepted by the
        // BigInt() constructor's NumberToBigInt step (see `bigint_from`). This covers
        // a boxed Number and an object whose ToPrimitive yields a Number (via the
        // object branch below), not just a bare numeric literal.
        if v.is_number() {
            return Err(Thrown::from_static(
                "TypeError: Cannot convert a Number to a BigInt",
            ));
        }
        if v.is_heap() && self.heap.is_str_like(v.heap_index()) {
            let s = self.heap.str_cow(v.heap_index()).unwrap().into_owned();
            // StringToBigInt trims StrWhiteSpace: U+FEFF counts, U+0085 does not
            // (`BigInt("\u{85}1")` is a SyntaxError, `BigInt("\u{FEFF}1")` is 1n).
            let t = s.trim_matches(crate::vm::helpers_numeric::str_white_space);
            if t.is_empty() {
                return Ok(BigVal::Small(0));
            }
            // (About four bits a digit.)
            self.charge_bigint_text((t.len() as u64).saturating_mul(4), 10)?;
            return parse_bigint_str(t)
                .ok_or_else(|| Thrown::join3("SyntaxError: Cannot convert ", t, " to a BigInt"));
        }
        // ToBigInt step 1: an object is first taken through ToPrimitive(number)
        // (honouring Symbol.toPrimitive / valueOf / toString), then re-dispatched.
        // to_primitive_number always yields a primitive or throws, so this recurses
        // at most once into a non-object branch above.
        if self.is_object_value(v) {
            let prim = self.to_primitive_number(v)?;
            return self.to_bigint(prim);
        }
        Err(Thrown::from_static(
            "TypeError: Cannot convert this value to a BigInt",
        ))
    }

    /// The `BigInt(value)` constructor coercion (NOT the abstract ToBigInt): the
    /// value is taken through ToPrimitive(number); an integral Number is accepted
    /// via NumberToBigInt (a non-integral Number is a RangeError), and any other
    /// primitive falls through to the strict ToBigInt (Boolean/String/BigInt).
    pub(crate) fn bigint_from(&mut self, v: Value) -> Result<BigVal, Thrown> {
        let prim = if self.is_object_value(v) {
            self.to_primitive_number(v)?
        } else {
            v
        };
        if prim.is_number() {
            let d = prim.as_f64();
            if !d.is_finite() || d.fract() != 0.0 {
                return Err(Thrown::from_static(
                    "RangeError: The number is not a safe integer and cannot be converted to a BigInt",
                ));
            }
            // Safely within i128 → fast tier; near/beyond the boundary → exact
            // num-bigint conversion (an f64 integer is always exact), then
            // canonicalize (`BigInt(1e300)` is a real beyond-i128 BigInt now).
            if d.abs() < (1i128 << 126) as f64 {
                return Ok(BigVal::Small(d as i128));
            }
            use num_traits::FromPrimitive;
            let b = num_bigint::BigInt::from_f64(d)
                .ok_or_else(|| Thrown::from_static("RangeError: Cannot convert to a BigInt"))?;
            return Ok(BigVal::from_num(b));
        }
        self.to_bigint(prim)
    }

    /// RegExpCreate(P, F) (22.2.3.1): RegExpAlloc + RegExpInitialize, which
    /// coerces the pattern with ToString and nothing else. There is no
    /// IsRegExp, so no `@@match` read, and a RegExp pattern is its ToString
    /// (`"/a/g"`), not its source. String.prototype.match, search and matchAll
    /// build theirs this way, after their own one `@@match`/`@@matchAll` Get.
    pub(crate) fn regexp_create(&mut self, p: Value, f: Value) -> Result<Value, Thrown> {
        self.regexp_alloc(p, f, None, None)
    }

    /// Admit one newly-compiled immutable RegExp program before it is wrapped
    /// in an `Arc` or retained by a heap object/cache entry.
    pub(crate) fn preflight_regex_program(&mut self, regex: &regress::Regex) -> Result<(), Thrown> {
        let bytes = regex.resident_bytes();
        if bytes > MAX_REGEX_PROGRAM_BYTES {
            return Err(Thrown::from_static(
                "RangeError: compiled regular expression exceeds the sandbox limit",
            ));
        }
        #[cfg(feature = "instrument")]
        self.instrument_preflight_external_heap_growth(bytes)
            .map_err(|message| Thrown(message.into()))?;
        // The program is about to be retained: let it ask for a collection.
        self.heap.note_external_bytes(bytes);
        Ok(())
    }

    /// Snapshot the pattern before RegExpAlloc reads newTarget.prototype.
    /// The constructor supplies IsRegExp's answer. Annex B compile uses only
    /// the internal slots, so it passes false without consulting @@match.
    pub(crate) fn regexp_after_match(
        &mut self,
        p: Value,
        f: Value,
        matched: bool,
        target: Option<(Value, Value)>,
    ) -> Result<Value, Thrown> {
        let real = match p.is_heap().then(|| self.heap.get(p.heap_index())) {
            Some(HeapObj::RegExp(re)) => Some(std::sync::Arc::clone(&re.core)),
            _ => None,
        };
        if matched && real.is_none() {
            // A RegExp-like object's getters can return fresh objects. Keep
            // both live through the prototype getter and subsequent coercions.
            let source = self.get_prop(p, "source")?;
            return self.with_host_roots(&[source], |vm| {
                let flags = if f.is_undefined() { vm.get_prop(p, "flags")? } else { f };
                vm.push_host_root(flags);
                vm.regexp_alloc(source, flags, None, target)
            });
        }
        self.regexp_alloc(p, f, real, target)
    }

    fn regexp_alloc(
        &mut self,
        mut p: Value,
        f: Value,
        real: Option<std::sync::Arc<crate::heap::RegExpCore>>,
        target: Option<(Value, Value)>,
    ) -> Result<Value, Thrown> {
        // A prototype getter may recompile the original RegExp. Its core and
        // any exact lone-surrogate source must belong to the same snapshot.
        let mut exact = real.as_ref()
            .and_then(|_| self.regexp_exact_source.get(&p.heap_index()).cloned());
        let over = match target {
            Some((cv, nt)) => self.newtarget_proto_override(nt, cv, self.regexp_proto)?,
            None => None,
        };
        // RegExpInitialize converts the source before the flags. Keep lone
        // surrogates intact even when ToPrimitive returned the pattern.
        if real.is_none() && p.is_heap() {
            if !self.heap.is_str_like(p.heap_index()) {
                p = self.to_str_value(p)?;
            }
            exact = self.heap.str_exact_if_not_wellformed(p.heap_index());
        }
        let result = self.build_regexp_snapshot(p, f, real, exact)?;
        Ok(self.set_ctor_proto(result, over))
    }

    /// `new RegExp(p, f)` (`is_construct`), `RegExp(p, f)`, and a regular
    /// expression literal: the `NewRegExp` instruction, shared by the
    /// interpreter and compiled code (`jit_new_regexp_ic`).
    pub(crate) fn new_regexp_value(
        &mut self,
        p: Value,
        f: Value,
        is_construct: bool,
    ) -> Result<Value, Thrown> {
        // IsRegExp(pattern) (ctor step 1) reads `@@match` once, for
        // both the shortcut below and the build.
        let pattern_is_regexp = self.is_regexp(p)?;
        // `RegExp(re)` (NOT `new`) with no flags returns `re`
        // unchanged when re's `constructor` is RegExp (ctor step 2.b).
        if !is_construct && f.is_undefined() && self.regexp_ctor != 0 && pattern_is_regexp {
            let c = self.get_prop(p, "constructor")?;
            if self.same_value(c, Value::heap(self.regexp_ctor)) {
                return Ok(p);
            }
        }
        self.regexp_after_match(p, f, pattern_is_regexp, None)
    }

    fn build_regexp_snapshot(
        &mut self,
        p: Value,
        f: Value,
        real_regexp: Option<std::sync::Arc<crate::heap::RegExpCore>>,
        exact_bytes: Option<Vec<u8>>,
    ) -> Result<Value, Thrown> {
        // Fast path 1: `new RegExp(re)` with no override flags — reuse the
        // existing `Arc<RegExpCore>` directly (zero string clones, zero flag
        // revalidation, shares the compiled regex, ASCII twin, and pure-literal
        // searcher).
        if f.is_undefined() {
            if let Some(core) = real_regexp {
                #[cfg(feature = "safe-sandbox")]
                {
                    let exact_len = exact_bytes.as_ref().map_or(0, Vec::len);
                    if core.source.len().max(exact_len) > self.sandbox_caps.regex_pattern_bytes {
                        return Err(Thrown::from_static(
                            "RangeError: regular expression pattern exceeds the sandbox limit",
                        ));
                    }
                }
                let idx = self.heap.alloc(HeapObj::RegExp(crate::heap::RegExpData::new(core, Value::int(0))));
                if let Some(b) = exact_bytes {
                    self.regexp_exact_source.insert(idx, b);
                }
                self.install_regexp_proto(idx);
                return Ok(Value::heap(idx));
            }
        }
        // Fast path 2: direct-mapped `Arc<RegExpCore>` cache hit for flat
        // well-formed string pattern/flags without allocating `source`, `flags`,
        // `rflags`, or a new `RegExpCore`.
        if exact_bytes.is_none() && !self.regex_core_cache.is_empty() {
            if real_regexp.is_none()
                && p.is_heap()
                && matches!(self.heap.get(p.heap_index()), HeapObj::Cons { .. })
            {
                self.heap.flatten(p.heap_index());
            }
            if f.is_heap() && matches!(self.heap.get(f.heap_index()), HeapObj::Cons { .. }) {
                self.heap.flatten(f.heap_index());
            }
            let borrowed_src: Option<&str> = if let Some(ref core) = real_regexp {
                Some(&core.source)
            } else if p.is_undefined() {
                Some("")
            } else if p.is_heap() {
                match self.heap.get(p.heap_index()) {
                    HeapObj::Str(js) if js.is_wellformed() => Some(js.as_str_wf()),
                    _ => None,
                }
            } else {
                None
            };
            let borrowed_fl: Option<&str> = if f.is_undefined() {
                Some(real_regexp.as_deref().map_or("", |c| &*c.flags))
            } else if f.is_heap() {
                match self.heap.get(f.heap_index()) {
                    HeapObj::Str(js) if js.is_wellformed() => Some(js.as_str_wf()),
                    _ => None,
                }
            } else {
                None
            };
            if let (Some(src), Some(fl)) = (borrowed_src, borrowed_fl) {
                let slot = regex_core_cache_slot(src, fl);
                if let Some(core) = self.regex_core_cache[slot]
                    .as_ref()
                    .filter(|c| &*c.source == src && &*c.flags == fl)
                {
                    #[cfg(feature = "safe-sandbox")]
                    if src.len() > self.sandbox_caps.regex_pattern_bytes {
                        return Err(Thrown::from_static(
                            "RangeError: regular expression pattern exceeds the sandbox limit",
                        ));
                    }
                    let core = std::sync::Arc::clone(core);
                    let idx = self.heap.alloc(HeapObj::RegExp(crate::heap::RegExpData::new(core, Value::int(0))));
                    self.install_regexp_proto(idx);
                    return Ok(Value::heap(idx));
                }
            }
        }
        let (source, inherited) = if let Some(core) = real_regexp {
            (core.source.to_string(), Some(core.flags.to_string()))
        } else if p.is_undefined() {
            (String::new(), None)
        } else {
            (self.to_js_string(p)?, None)
        };
        let flags = if f.is_undefined() {
            inherited.unwrap_or_default()
        } else {
            self.to_js_string(f)?
        };
        #[cfg(feature = "safe-sandbox")]
        {
            // 16 KiB unless the host moved it (`SandboxCaps::regex_pattern_bytes`).
            let exact_len = exact_bytes.as_ref().map_or(0, Vec::len);
            if source.len().max(exact_len) > self.sandbox_caps.regex_pattern_bytes {
                return Err(Thrown::from_static(
                    "RangeError: regular expression pattern exceeds the sandbox limit",
                ));
            }
        }
        // Validate: only g/i/m/s/u/y/d/v, each at most once (8-bit mask, no heap
        // HashSet), and build the `regress` flag subset on the stack.
        const FL_G: u8 = 1 << 0;
        const FL_I: u8 = 1 << 1;
        const FL_M: u8 = 1 << 2;
        const FL_S: u8 = 1 << 3;
        const FL_U: u8 = 1 << 4;
        const FL_Y: u8 = 1 << 5;
        const FL_V: u8 = 1 << 6;
        const FL_D: u8 = 1 << 7;
        let mut seen = 0u8;
        let mut rflags_buf = [0u8; 5];
        let mut rflags_len = 0usize;
        for b in flags.bytes() {
            let bit = match b {
                b'g' => FL_G,
                b'i' => FL_I,
                b'm' => FL_M,
                b's' => FL_S,
                b'u' => FL_U,
                b'y' => FL_Y,
                b'v' => FL_V,
                b'd' => FL_D,
                _ => {
                    return Err(Thrown::join3(
                        "SyntaxError: Invalid flags supplied to RegExp constructor '",
                        &*flags,
                        "'",
                    ));
                }
            };
            if seen & bit != 0 {
                return Err(Thrown::join3(
                    "SyntaxError: Invalid flags supplied to RegExp constructor '",
                    &*flags,
                    "'",
                ));
            }
            seen |= bit;
            if matches!(b, b'i' | b'm' | b's' | b'u' | b'v') {
                rflags_buf[rflags_len] = b;
                rflags_len += 1;
            }
        }
        // `u` (Unicode) and `v` (UnicodeSets) select mutually-exclusive grammars;
        // enabling both is a SyntaxError (ParsePattern). (Literal `/x/uv` is caught
        // earlier by the parser; this guards the `new RegExp(p, "uv")` path.)
        if seen & (FL_U | FL_V) == (FL_U | FL_V) {
            return Err(Thrown::join3(
                "SyntaxError: Invalid flags supplied to RegExp constructor '",
                &*flags,
                "'",
            ));
        }
        let rflags = std::str::from_utf8(&rflags_buf[..rflags_len]).unwrap_or("");
        // The PATTERN CHARACTERS fed to the regress parser. In `u`/`v` mode the
        // pattern is a sequence of code points; otherwise the spec grammar reads
        // UTF-16 CODE UNITS — an astral literal is its two surrogate halves,
        // each its own pattern character, so `/𠮷/` (non-u) is the 2-unit
        // sequence `𠮷` and matches over UCS-2 subject units (group NAMES
        // recombine pairs — see `nonunicode_pattern_chars`). The exact-bytes
        // form (lone-surrogate pattern string) feeds the surrogates verbatim;
        // `.source` stays lossy (display only).
        let unicode_mode = seen & (FL_U | FL_V) != 0;
        // Check direct-mapped core cache after coercion too (catches ropes/objects).
        let core = if exact_bytes.is_none()
            && !self.regex_core_cache.is_empty()
            && self.regex_core_cache[regex_core_cache_slot(&source, &flags)]
                .as_ref()
                .is_some_and(|c| &*c.source == source.as_str() && &*c.flags == flags.as_str())
        {
            std::sync::Arc::clone(
                self.regex_core_cache[regex_core_cache_slot(&source, &flags)]
                    .as_ref()
                    .unwrap(),
            )
        } else {
            // Compile, through the (source, flags) cache: @@matchAll/@@split
            // construct a species clone per call, so hot loops re-build the same
            // pattern — share the immutable compiled program instead.
            // Lone-surrogate patterns (exact bytes ≠ lossy source) bypass it.
            let cache_key = exact_bytes
                .is_none()
                .then(|| (source.clone(), rflags.to_string(), false));
            let regex: std::sync::Arc<regress::Regex> = match cache_key
                .as_ref()
                .and_then(|k| self.regex_compile_cache.get(k))
            {
                Some(rc) => rc.clone(),
                None => {
                    let compile_cps: Vec<u32> = match (&exact_bytes, unicode_mode) {
                        (Some(b), true) => crate::heap::wtf8_code_points(b).collect(),
                        (Some(b), false) => super::proxy_regexp::nonunicode_pattern_chars(
                            &crate::heap::wtf8_units_iter(b).collect::<Vec<u16>>(),
                        ),
                        (None, true) => source.chars().map(u32::from).collect(),
                        (None, false) => super::proxy_regexp::nonunicode_pattern_chars(
                            &source.encode_utf16().collect::<Vec<u16>>(),
                        ),
                    };
                    // The program cap is passed down so the emitter stops as soon
                    // as the program outgrows it, rather than finishing a program
                    // only for the preflight to refuse it (issue #58).
                    let limits = regress::CompileLimits {
                        max_program_bytes: MAX_REGEX_PROGRAM_BYTES,
                    };
                    let r = regress::Regex::from_unicode_with_limits(
                        compile_cps.iter().copied(),
                        rflags,
                        limits,
                    )
                    .map_err(|e| match e {
                        regress::CompileError::ProgramTooLarge => Thrown::from_static(
                            "RangeError: compiled regular expression exceeds the sandbox limit",
                        ),
                        regress::CompileError::Syntax(e) => Thrown::join(&[
                            "SyntaxError: Invalid regular expression: /",
                            &source,
                            "/: ",
                            &e.to_string(),
                        ]),
                    })?;
                    self.preflight_regex_program(&r)?;
                    let rc = std::sync::Arc::new(r);
                    if let Some(k) = cache_key {
                        #[cfg(feature = "safe-sandbox")]
                        const REGEX_CACHE_LIMIT: usize = 256;
                        #[cfg(not(feature = "safe-sandbox"))]
                        const REGEX_CACHE_LIMIT: usize = 512;
                        if self.regex_compile_cache.len() >= REGEX_CACHE_LIMIT {
                            self.regex_compile_cache.clear();
                        }
                        self.regex_compile_cache.insert(k, rc.clone());
                    }
                    rc
                }
            };
            let built = crate::heap::RegExpCore::new(regex, source.into(), flags.into());
            if exact_bytes.is_none() {
                if self.regex_core_cache.is_empty() {
                    self.regex_core_cache = vec![None; REGEX_CORE_CACHE_LEN];
                }
                let slot = regex_core_cache_slot(&built.source, &built.flags);
                self.regex_core_cache[slot] = Some(std::sync::Arc::clone(&built));
            }
            built
        };
        let idx = self.heap.alloc(HeapObj::RegExp(crate::heap::RegExpData::new(core, Value::int(0))));
        // Lone-surrogate pattern: record the EXACT [[OriginalSource]] bytes in
        // the side table (the struct's `source: String` is lossy) so the
        // `source` getter / `toString` round-trip the surrogates. The heap
        // slot is fresh — no stale entry to clear on the None path.
        if let Some(b) = exact_bytes {
            self.regexp_exact_source.insert(idx, b);
        }
        self.install_regexp_proto(idx);
        Ok(Value::heap(idx))
    }

    /// The object a regex literal's evaluation makes (`NewRegExp`, whose
    /// pattern and flags are the site's string constants). Each evaluation
    /// is a new object, as the spec requires, but everything about it but
    /// `lastIndex` is the same every time: the first builds it through the
    /// constructor's path and keeps its core for the site, and the rest
    /// share it (one reference count, no parse of the flags, no string
    /// copies, no cache lookup). After a few evaluations the site builds the
    /// byte-optimized twin once, in the shared core, which a fresh object
    /// per evaluation would never live long enough to earn.
    pub(crate) fn new_regexp_literal(
        &mut self,
        site: u64,
        p: Value,
        f: Value,
    ) -> Result<Value, Thrown> {
        const TWIN_AFTER: u32 = 8;
        if let Some(t) = self.regexp_literal_sites.get_mut(&site) {
            if t.pattern_bits == p.bits() && t.flags_bits == f.bits() {
                t.uses = t.uses.saturating_add(1);
                let want_twin = t.uses == TWIN_AFTER;
                let data = crate::heap::RegExpData::new(t.core.clone(), Value::int(0));
                let idx = self.heap.alloc(HeapObj::RegExp(data));
                self.install_regexp_proto(idx);
                if want_twin {
                    self.ensure_regexp_ascii_twin(idx);
                }
                return Ok(Value::heap(idx));
            }
        }
        let v = self.new_regexp_value(p, f, true)?;
        let idx = v.heap_index();
        // A lone-surrogate pattern keeps its exact source in a side table
        // per object; such a site builds every object in full.
        if self.regexp_exact_source.is_empty() || !self.regexp_exact_source.contains_key(&idx) {
            if let HeapObj::RegExp(re) = self.heap.get(idx) {
                let site_data = RegExpLiteralSite {
                    pattern_bits: p.bits(),
                    flags_bits: f.bits(),
                    core: re.core.clone(),
                    uses: 1,
                };
                if self.regexp_literal_sites.len() >= 4096 {
                    self.regexp_literal_sites.clear();
                }
                self.regexp_literal_sites.insert(site, site_data);
            }
        }
        Ok(v)
    }

    /// The core `RegExpLitProbe` and `RegExpLitTest` share for the literal of
    /// function `func_id` whose pattern and flags are its constants `pat`
    /// and `flg`, once the probe has built it (`Some(None)`: a literal the
    /// shortcut never serves). Keyed by those constant indices, which name
    /// the literal's text for as long as the function exists. The strings a
    /// `LoadConst` makes of them do not: a long one is made afresh at each
    /// load, and a freed one's heap slot can hold another string next.
    #[inline]
    fn regexp_literal_entry(
        &self,
        func_id: u32,
        pat: u32,
        flg: u32,
    ) -> Option<&Option<std::sync::Arc<crate::heap::RegExpCore>>> {
        self.regexp_literal_cores.get(&(func_id, pat, flg))
    }

    /// The core, built: the literal compiled through the constructor's path
    /// (`new_regexp_value`) and its object dropped. `None`, cached as such,
    /// for a lone-surrogate pattern, whose exact source lives beside each
    /// object in full. A failed build (a resource limit: the pattern was
    /// checked when it compiled) throws, as the literal's evaluation would.
    fn regexp_literal_core_build(
        &mut self,
        func_id: u32,
        pat: u32,
        flg: u32,
    ) -> Result<Option<std::sync::Arc<crate::heap::RegExpCore>>, Thrown> {
        let p = self.resolve_const_slot(func_id, pat);
        let f = self.resolve_const_slot(func_id, flg);
        let v = self.new_regexp_value(p, f, true)?;
        let idx = v.heap_index();
        let core = if self.regexp_exact_source.is_empty() || !self.regexp_exact_source.contains_key(&idx) {
            match self.heap.get(idx) {
                HeapObj::RegExp(re) => Some(re.core.clone()),
                _ => None,
            }
        } else {
            None
        };
        if self.regexp_literal_cores.len() >= 4096 {
            self.regexp_literal_cores.clear();
        }
        self.regexp_literal_cores.insert((func_id, pat, flg), core.clone());
        Ok(core)
    }

    /// The half of `RegExpLitProbe` that needs no core: no child realm
    /// exists, and %RegExp.prototype% holds the intrinsic `test` as a data
    /// property. A fresh object of a literal then has no own property but
    /// `lastIndex` and that prototype, so the Get of `test` on it is a read
    /// nobody can see, and nothing before the call could tell it from none.
    fn regexp_literal_test_pristine(&self) -> bool {
        if !self.realm_global_objs.is_empty() {
            return false;
        }
        let expected = self.regexp_method_intrinsics[crate::bytecode::RegExpMethod::Test.index()];
        if expected == 0 {
            return false;
        }
        match self.heap.get(self.regexp_proto) {
            HeapObj::Object(map) => self.regexp_proto_pos(map, "test").is_some_and(|slot| {
                let v = map.val_at(slot);
                !map.attr_at(slot).accessor && v.is_heap() && v.heap_index() == expected
            }),
            _ => false,
        }
    }

    /// `RegExpLitProbe`'s answer from what is known already, or `None` when
    /// the literal's core must first be built (`regexp_literal_test_probe`,
    /// which compiled code reaches through the interpreter).
    pub(crate) fn regexp_literal_test_probe_known(
        &self,
        func_id: u32,
        pat: u32,
        flg: u32,
    ) -> Option<bool> {
        #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
        if crate::vm::rx_lit_test_vehicle_enabled()
            && self.realm_global_objs.is_empty()
            && self.regexp_lit_has_vehicle(func_id, pat, flg)
            && self.regexp_proto_test_slot_pinned()
        {
            return Some(true);
        }
        if !self.regexp_literal_test_pristine() {
            return Some(false);
        }
        self.regexp_literal_entry(func_id, pat, flg).map(Option::is_some)
    }

    /// `RegExpLitProbe`: whether `/re/.test(..)` may leave the literal's
    /// object unmade. The first time the answer could be yes the literal's
    /// core is built here, where the literal is evaluated.
    pub(crate) fn regexp_literal_test_probe(
        &mut self,
        func_id: u32,
        pat: u32,
        flg: u32,
    ) -> Result<bool, Thrown> {
        match self.regexp_literal_test_probe_known(func_id, pat, flg) {
            Some(yes) => Ok(yes),
            None => Ok(self.regexp_literal_core_build(func_id, pat, flg)?.is_some()),
        }
    }

    /// `RegExpLitTest`: the intrinsic `RegExp.prototype.test` (the probe
    /// proved the Get) called with `arg` on a fresh object of the literal.
    /// RegExpExec's Get of `exec` is the first point the object could be
    /// seen, so while `exec` is the intrinsic data property the literal's
    /// core runs on the vehicle (`regexp_literal_vehicle`) at `lastIndex` 0,
    /// as a fresh object's, and whatever the run writes there dies as the
    /// object would have. Otherwise the object is made and the method's
    /// steps continue on it, as `REGEXP_TEST` takes them, with the string
    /// ToString already made: ToString runs once.
    pub(crate) fn regexp_literal_test(
        &mut self,
        func_id: u32,
        pat: u32,
        flg: u32,
        arg: Value,
    ) -> Result<Value, Thrown> {
        // A primitive's ToString runs no code, so the proof may come first.
        if !self.is_object_value(arg) {
            if let Some(r) = self.regexp_literal_test_fast(func_id, pat, flg, arg)? {
                return Ok(r);
            }
        }
        let s = self.to_str_value(arg)?;
        // An object's ToString may have replaced `exec`: prove it after.
        if let Some(r) = self.regexp_literal_test_fast(func_id, pat, flg, s)? {
            return Ok(r);
        }
        let this = self.with_host_roots(&[s], |vm| vm.regexp_literal_object(func_id, pat, flg))?;
        let exec = self.with_host_roots(&[this, s], |vm| vm.get_prop(this, "exec"))?;
        if self.is_callable(exec) {
            let res = self.with_host_roots(&[this, s], |vm| vm.call_value(exec, this, &[s]))?;
            if res != Value::NULL && !self.is_object_value(res) {
                return Err(Thrown::from_static(
                    "TypeError: RegExp exec method returned something other than an Object or null",
                ));
            }
            return Ok(Value::bool(res != Value::NULL));
        }
        let r = self.with_host_roots(&[this, s], |vm| vm.regexp_exec_impl(this.heap_index(), s, false))?;
        Ok(Value::bool(r != Value::NULL))
    }

    /// A fresh object of the literal, as its evaluation makes one: from the
    /// cached core, or, when the cache let it go, built in full.
    fn regexp_literal_object(&mut self, func_id: u32, pat: u32, flg: u32) -> Result<Value, Thrown> {
        if let Some(Some(core)) = self.regexp_literal_entry(func_id, pat, flg) {
            let core = core.clone();
            let idx = self.heap.alloc(HeapObj::RegExp(crate::heap::RegExpData::new(core, Value::int(0))));
            self.install_regexp_proto(idx);
            return Ok(Value::heap(idx));
        }
        let p = self.resolve_const_slot(func_id, pat);
        let f = self.resolve_const_slot(func_id, flg);
        self.new_regexp_value(p, f, true)
    }

    /// [`Self::regexp_literal_test`] on the vehicle, for a primitive
    /// `input`, when `exec` is still the intrinsic data property of the main
    /// %RegExp.prototype% and the literal's core is cached; `None`, having
    /// done nothing, otherwise. (The compiled code's direct lane, which
    /// declines what this declines and an object input.)
    pub(crate) fn regexp_literal_test_fast(
        &mut self,
        func_id: u32,
        pat: u32,
        flg: u32,
        input: Value,
    ) -> Result<Option<Value>, Thrown> {
        if !self.realm_global_objs.is_empty() {
            return Ok(None);
        }
        let exec_ok = match self.heap.get(self.regexp_proto) {
            HeapObj::Object(m) => {
                self.regexp_proto_slot_is_intrinsic(m, "exec", false, crate::vm::native::REGEXP_EXEC)
            }
            _ => false,
        };
        if !exec_ok {
            return Ok(None);
        }
        let Some(re) = self.regexp_literal_vehicle(func_id, pat, flg) else {
            return Ok(None);
        };
        let r = self.regexp_exec_impl(re, input, false)?;
        Ok(Some(Value::bool(r != Value::NULL)))
    }

    /// The VM's hidden RegExp that a literal's `test` runs on in place of the
    /// object it would have made (`regexp_literal_test_fast`), given the
    /// literal's core and `lastIndex` 0; `None` when that core is not
    /// cached. An ordinary main-realm RegExp with no own properties, made on
    /// first use, rooted by the collector, and never handed to a program.
    fn regexp_literal_vehicle(&mut self, func_id: u32, pat: u32, flg: u32) -> Option<u32> {
        let core = std::sync::Arc::as_ptr(self.regexp_literal_entry(func_id, pat, flg)?.as_ref()?);
        let v = self.regexp_vehicle;
        if v != 0 {
            let same = matches!(self.heap.get(v),
                HeapObj::RegExp(re) if std::sync::Arc::as_ptr(&re.core) == core);
            let swap = if same {
                None
            } else {
                self.regexp_literal_entry(func_id, pat, flg).cloned().flatten()
            };
            if let HeapObj::RegExp(re) = self.heap.get_mut(v) {
                if let Some(c) = swap {
                    *re = crate::heap::RegExpData::new(c, re.last_index);
                }
                re.last_index = Value::int(0);
            }
            return Some(v);
        }
        let core = self.regexp_literal_entry(func_id, pat, flg)?.clone()?;
        let idx = self.heap.alloc(HeapObj::RegExp(crate::heap::RegExpData::new(core, Value::int(0))));
        self.install_regexp_proto(idx);
        self.regexp_vehicle = idx;
        Some(idx)
    }

    /// Materialize a fresh `RegExp` object for an elided inline literal on the
    /// slow fallback path (`jit_materialize_regexp_lit`).
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    #[inline]
    pub(crate) fn regexp_literal_object_fresh(
        &mut self,
        func_id: u32,
        pat: u32,
        flg: u32,
    ) -> Result<Value, Thrown> {
        self.regexp_literal_object(func_id, pat, flg)
    }

    /// Look up (or lazily populate) a hidden main-realm `HeapObj::RegExp`
    /// vehicle for `(func_id, pat, flg)` in the direct-mapped 256-slot cache,
    /// resetting `last_index` to `0` if dirty. Zero `FxHashMap` probe, zero
    /// `Arc` refcount churn, and zero heap allocation on hit. Returns `Ok(None)`
    /// for child realms or lone-surrogate exact-source literals.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    #[inline]
    pub(crate) fn regexp_lit_cached_vehicle(
        &mut self,
        func_id: u32,
        pat: u32,
        flg: u32,
    ) -> Result<Option<u32>, Thrown> {
        if !self.realm_global_objs.is_empty() {
            return Ok(None);
        }
        let slot = Self::regexp_lit_cache_slot(func_id, pat, flg);
        if let Some(&e) = self.regexp_lit_cache.get(slot) {
            if e.vehicle != 0 && e.func_id == func_id && e.pat == pat && e.flg == flg {
                if e.vehicle == u32::MAX {
                    return Ok(None);
                }
                if matches!(
                    self.heap.get(e.vehicle),
                    HeapObj::RegExp(r) if r.last_index != Value::int(0)
                ) {
                    self.heap.set_regexp_last_index(e.vehicle, Value::int(0));
                }
                return Ok(Some(e.vehicle));
            }
        }
        self.regexp_lit_cached_vehicle_miss(slot, func_id, pat, flg)
    }

    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    #[inline(always)]
    fn regexp_lit_cache_slot(func_id: u32, pat: u32, flg: u32) -> usize {
        ((func_id.wrapping_mul(0x9e37_79b1) ^ pat.wrapping_mul(0x85eb_ca77) ^ flg.wrapping_mul(0xc2b2_ae35)) as usize)
            & 255
    }

    /// Whether [`Self::regexp_lit_cached_vehicle`] holds a stand-in for this
    /// literal now, which proves its core was built.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    #[inline(always)]
    fn regexp_lit_has_vehicle(&self, func_id: u32, pat: u32, flg: u32) -> bool {
        self.regexp_lit_cache.get(Self::regexp_lit_cache_slot(func_id, pat, flg)).is_some_and(|e| {
            e.vehicle != 0 && e.vehicle != u32::MAX && e.func_id == func_id && e.pat == pat && e.flg == flg
        })
    }

    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    #[cold]
    #[inline(never)]
    fn regexp_lit_cached_vehicle_miss(
        &mut self,
        slot: usize,
        func_id: u32,
        pat: u32,
        flg: u32,
    ) -> Result<Option<u32>, Thrown> {
        if self.regexp_lit_cache.is_empty() {
            self.regexp_lit_cache = vec![crate::vm::RegExpLitCacheSlot::default(); 256];
        }
        let core_opt = match self.regexp_literal_entry(func_id, pat, flg) {
            Some(entry) => entry.clone(),
            None => self.regexp_literal_core_build(func_id, pat, flg)?,
        };
        let Some(core) = core_opt else {
            self.regexp_lit_cache[slot] = crate::vm::RegExpLitCacheSlot {
                func_id,
                pat,
                flg,
                vehicle: u32::MAX,
            };
            return Ok(None);
        };
        let prev = self.regexp_lit_cache[slot].vehicle;
        let idx = if prev != 0 && prev != u32::MAX {
            if let HeapObj::RegExp(re) = self.heap.get_mut(prev) {
                *re = crate::heap::RegExpData::new(core, re.last_index);
                re.last_index = Value::int(0);
                prev
            } else {
                let i = self.heap.alloc(HeapObj::RegExp(crate::heap::RegExpData::new(core, Value::int(0))));
                self.install_regexp_proto(i);
                i
            }
        } else {
            let i = self.heap.alloc(HeapObj::RegExp(crate::heap::RegExpData::new(core, Value::int(0))));
            self.install_regexp_proto(i);
            i
        };
        self.regexp_lit_cache[slot] = crate::vm::RegExpLitCacheSlot {
            func_id,
            pat,
            flg,
            vehicle: idx,
        };
        Ok(Some(idx))
    }

    /// A new RegExp's [[Prototype]], as RegExpAlloc gives it.
    fn install_regexp_proto(&mut self, idx: u32) {
        // RegExpAlloc is OrdinaryCreateFromConstructor(%RegExp%, "%RegExp.prototype%"),
        // and %RegExp% is the CURRENT Realm Record's — so a literal evaluated by
        // createRealm-child code (`other.eval("/foo/")`) inherits the CHILD's
        // %RegExp.prototype%. Without it `re.constructor === RegExp` in the main
        // realm and `RegExp(re)` hands the foreign object straight back (ctor step
        // 2.b). The native-side image comes first (a realm-COPIED @@split/@@matchAll
        // building a species clone is the current realm even with no child frame).
        if self.regexp_proto != 0 {
            let home = self.native_home(self.regexp_proto);
            let proto = if home != self.regexp_proto {
                home
            } else {
                self.active_realm_proto(self.regexp_proto)
            };
            // Leave `proto_of` empty in the main realm: every reader defaults
            // `None` on `HeapObj::RegExp` to `self.regexp_proto`, and keeping
            // `proto_of` absent lets `emit_inline_kind_proto_prop` serve
            // `re.test`/`re.exec` reads inline and skips per-RegExp table churn.
            if proto != self.regexp_proto {
                self.regexp_custom_state |= 1;
                self.proto_of.insert(idx, Value::heap(proto));
            }
        }
    }

    // ── Temporal.Duration ──
}

impl<'p> Vm<'p> {
    /// The value of a call of the intrinsic global function `op` (`Number`,
    /// `String`, `Boolean`, `parseInt`, `parseFloat`, `isNaN`, `isFinite`)
    /// with the `argc` arguments at `arg_base` of the window at `base`: the
    /// `GlobalFn` instruction once its callee is known to be the intrinsic
    /// (`global_fn_is_intrinsic`). Shared by the interpreter and compiled
    /// code (`jit_global_fn_ic`).
    /// The text of `v` where it lies, when `v` is a flat well-formed string.
    #[inline]
    fn plain_text(&self, v: Value) -> Option<&str> {
        match v.is_heap().then(|| self.heap.get(v.heap_index())) {
            Some(HeapObj::Str(js)) if js.is_wellformed() => Some(js.as_str_wf()),
            _ => None,
        }
    }

    pub(crate) fn global_fn_value(
        &mut self,
        op: crate::bytecode::GlobalFn,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> Result<Value, Thrown> {
        use crate::bytecode::GlobalFn as G;
        use super::helpers_numeric::{parse_float, parse_int};
        let a0 = if argc >= 1 {
            self.get(base, arg_base)
        } else {
            Value::UNDEFINED
        };
        // One to nine digits, or an Int, are the number they spell to all
        // three of these (in base ten).
        if matches!(op, G::Number | G::ParseFloat)
            || op == G::ParseInt && (argc < 2 || {
                let radix = self.get(base, arg_base + 1);
                radix.is_undefined() || radix.is_int() && matches!(radix.as_int(), 0 | 10)
            })
        {
            if a0.is_int() {
                return Ok(a0);
            }
            if let Some(n) = a0.is_heap().then(|| self.heap.str_digits(a0.heap_index())).flatten() {
                return Ok(Value::int(n));
            }
        }
        let v = match op {
            G::Number => {
                if argc == 0 {
                    Value::num(0.0)
                } else {
                    Value::num(self.to_number_coerce(a0)?)
                }
            }
            G::String => {
                if argc == 0 {
                    self.alloc_str(String::new())
                } else if a0.is_heap()
                    && matches!(
                        self.heap.get(a0.heap_index()),
                        HeapObj::Symbol { .. }
                    )
                {
                    // `String(symbol)` is allowed (unlike ToString,
                    // which throws) and yields "Symbol(desc)".
                    self.symbol_descriptive_value(a0)?
                } else {
                    // Proper ToString: routes objects/functions
                    // through their `toString` (so a function yields
                    // its real source via Function.prototype.toString).
                    // Identity for strings (exact WTF-8 content).
                    self.to_str_value(a0)?
                }
            }
            G::Boolean => Value::bool(argc >= 1 && self.truthy(a0)),
            G::ParseInt => {
                // ToString(string) FIRST (observable toString, abrupt),
                // then radix = ToInt32(ToNumber(radix)) (NaN/±Infinity
                // → 0 = default base).
                let s = match self.plain_text(a0) {
                    Some(_) => None,
                    None => Some(self.to_js_string(a0)?),
                };
                // ToInt32 WRAPS mod 2^32; Rust's `as i32` on a
                // float saturates, which turned
                // `parseInt("0x10", 1e308)` into an
                // out-of-range radix (NaN) instead of 0.
                let radix = if argc >= 2 {
                    let rv = self.get(base, arg_base + 1);
                    let r = self.to_number_strict(rv)?;
                    crate::vm::helpers_num2::to_int32(r)
                } else {
                    0
                };
                let text = s.as_deref().or_else(|| self.plain_text(a0)).unwrap_or_default();
                let (n, len) = (parse_int(text, radix), text.len());
                self.charge_native_work(len as u64 / 8)?;
                Value::num(n)
            }
            G::ParseFloat => {
                let s = match self.plain_text(a0) {
                    Some(_) => None,
                    None => Some(self.to_js_string(a0)?),
                };
                let text = s.as_deref().or_else(|| self.plain_text(a0)).unwrap_or_default();
                let (n, len) = (parse_float(text), text.len());
                self.charge_native_work(len as u64 / 8)?;
                Value::num(n)
            }
            // isNaN/isFinite are `Number::isNaN/isFinite(? ToNumber(x))`:
            // ToNumber coerces objects (@@toPrimitive/valueOf/toString)
            // and propagates abrupt completions (a throwing valueOf or
            // a Symbol/BigInt argument → TypeError), so use strict ToNumber.
            G::IsNaN => Value::bool(self.to_number_strict(a0)?.is_nan()),
            G::IsFinite => Value::bool(self.to_number_strict(a0)?.is_finite()),
            G::BigInt if a0.is_int() => self.make_bigint(a0.as_int() as i128),
            G::BigInt => {
                let n = self.bigint_from(a0)?;
                self.make_bigint_val(n)
            }
        };
        Ok(v)
    }
}
