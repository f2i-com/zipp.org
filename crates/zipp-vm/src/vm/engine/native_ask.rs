//! Questions that compiled code asks of `Object.prototype` where a method
//! call stands: `o.hasOwnProperty(k)`, `hasOwn.call(o, k)` and
//! `toString.call(x)`.
//!
//! Each is a few loads and compares, and came to 16 to 90 ns with the state
//! written for a call and the call's own search for its callee. The answers
//! here run no code of the program, make nothing but the text of a tag met
//! for the first time, and collect nothing, so the call needs none of that.
//! `SELF_CALL_DEOPT`, with nothing done, is any case they do not cover.
use super::*;
use crate::codegen::SELF_CALL_DEOPT;
use crate::vm::native;
use crate::vm::props::ClassLookup;

const ASKS: usize = 32;

/// A layout (and class) of receivers with a known answer, and what proves it
/// still: that they find the `hasOwnProperty` that `Object.prototype` was made
/// with, or no `Symbol.toStringTag`.
#[derive(Clone, Copy)]
pub(crate) struct OwnAsk {
    shape: u32,
    /// The instances' class with its version, or 0.
    class: u32,
    class_ver: u32,
    epoch: u32,
    obj_proto_ver: u32,
    /// Where `Object.prototype` holds the function: storing another one there
    /// leaves the object's version alone.
    slot: u32,
}

impl OwnAsk {
    /// No object has this layout.
    const EMPTY: Self = OwnAsk { shape: u32::MAX, class: 0, class_ver: 0, epoch: 0, obj_proto_ver: 0, slot: 0 };

    #[inline]
    fn index(shape: u32, class: u32) -> usize {
        (shape ^ class.wrapping_mul(0x9E37_79B1) >> 16) as usize % ASKS
    }
}

impl<'p> Vm<'p> {
    /// Whether a Get of `hasOwnProperty` from the ordinary object or class
    /// instance `idx` finds the function that `Object.prototype` was made with.
    #[inline]
    fn has_own_is_boot(&mut self, idx: u32) -> bool {
        let Some((shape, class)) = self.ask_layout(idx) else {
            return false;
        };
        let known = |e: &OwnAsk| {
            self.ask_holds(e, shape, class)
                && matches!(self.heap.get(self.obj_proto), HeapObj::Object(top)
                    if top.val_get(e.slot as usize).is_some_and(|f| f.bits() == self.proto_has_own_bits))
        };
        self.own_asks.get(OwnAsk::index(shape, class)).is_some_and(known) || self.prove_has_own(idx, shape, class)
    }

    /// The layout of an ordinary object or class instance (its class, or 0)
    /// that has nothing else of its own to say.
    #[inline]
    fn ask_layout(&self, idx: u32) -> Option<(u32, u32)> {
        let HeapObj::Object(m) = self.heap.get(idx) else {
            return None;
        };
        (m.shape_guardable()
            && !m.is_ctor
            && !self.proto_of.has(idx)
            && (self.arr_props.is_empty() || !self.arr_props.has(idx)))
        .then(|| (m.shape(), m.class.unwrap_or(0)))
    }

    #[inline]
    fn ask_holds(&self, e: &OwnAsk, shape: u32, class: u32) -> bool {
        e.shape == shape
            && e.class == class
            && self.heap.version_of(self.obj_proto) == e.obj_proto_ver
            && (class == 0 || self.heap.version_of(class) == e.class_ver && self.class_proto_epoch == e.epoch)
    }

    /// The entry for a layout proved now.
    fn ask_entry(&self, shape: u32, class: u32, slot: u32) -> OwnAsk {
        OwnAsk {
            shape,
            class,
            class_ver: if class == 0 { 0 } else { self.heap.version_of(class) },
            epoch: self.class_proto_epoch,
            obj_proto_ver: self.heap.version_of(self.obj_proto),
            slot,
        }
    }

    /// `[object Object]`, for an object of a layout that was found to have
    /// that tag. One that a constructor made an error keeps its own, and the
    /// built-in prototypes have the tags of what they stand for.
    #[inline]
    fn plain_tag(&self, x: Value) -> Option<Value> {
        let idx = x.is_heap().then(|| x.heap_index())?;
        if idx < self.gc_floor || self.tag_asks.is_empty() || !self.error_stacks.is_empty() && self.error_stacks.has(idx) {
            return None;
        }
        let (shape, class) = self.ask_layout(idx)?;
        let e = &self.tag_asks[OwnAsk::index(shape, class)];
        self.ask_holds(e, shape, class).then_some(self.plain_tag)
    }

    /// Remember that `x` was found to have the tag `[object Object]`.
    #[cold]
    #[inline(never)]
    fn learn_plain_tag(&mut self, x: Value, text: Value) {
        let layout = x.is_heap().then(|| x.heap_index()).filter(|&i| i >= self.gc_floor).and_then(|i| self.ask_layout(i));
        let Some((shape, class)) = layout else {
            return;
        };
        // Its prototypes are those of its class, down to `Object.prototype`.
        if class != 0
            && !(self.class_chain_ends(class)
                && self.class_instance_live_proto(x.heap_index(), class) == Value::heap(self.obj_proto))
        {
            return;
        }
        if self.tag_asks.is_empty() {
            self.tag_asks = vec![OwnAsk::EMPTY; ASKS];
        }
        self.plain_tag = text;
        self.tag_asks[OwnAsk::index(shape, class)] = self.ask_entry(shape, class, 0);
    }

    #[cold]
    #[inline(never)]
    fn prove_has_own(&mut self, idx: u32, shape: u32, class: u32) -> bool {
        const NAME: &str = "hasOwnProperty";
        let (HeapObj::Object(m), HeapObj::Object(top)) = (self.heap.get(idx), self.heap.get(self.obj_proto)) else {
            return false;
        };
        let Some(slot) = top.pos(NAME) else {
            return false;
        };
        let boot = !top.is_accessor_at(slot) && top.val_at(slot).bits() == self.proto_has_own_bits;
        if !boot || idx == self.obj_proto || !self.ic_obj_ok(idx) || m.pos(NAME).is_some() {
            return false;
        }
        if class != 0
            && !(matches!(self.class_member_lookup(idx, class, NAME), ClassLookup::Miss)
                && self.class_chain_ends(class)
                && self.class_instance_live_proto(idx, class) == Value::heap(self.obj_proto))
        {
            return false;
        }
        if self.own_asks.is_empty() {
            self.own_asks = vec![OwnAsk::EMPTY; ASKS];
        }
        self.own_asks[OwnAsk::index(shape, class)] = self.ask_entry(shape, class, slot as u32);
        true
    }

    /// The boot `hasOwnProperty` of `this` for `key`, where that is read in
    /// place.
    #[inline]
    fn has_own_asked(&self, this: Value, key: Value) -> u64 {
        match self.has_own_str_fast(this, key).or_else(|| self.has_own_index_fast(this, key)) {
            Some(b) => Value::bool(b).bits(),
            None => SELF_CALL_DEOPT,
        }
    }

    /// `recv.hasOwnProperty(key)`.
    pub(crate) fn ask_has_own(&mut self, recv: Value, key: Value) -> u64 {
        if !recv.is_heap() || !self.native_quick_ok() || !self.has_own_is_boot(recv.heap_index()) {
            return SELF_CALL_DEOPT;
        }
        self.has_own_asked(recv, key)
    }

    /// Whether `f.call` of a builtin `f` is the one `Function.prototype` was
    /// made with.
    #[inline]
    fn call_is_boot(&mut self, f_bits: u64) -> bool {
        self.refresh_ci_pristine();
        self.ci_pristine.call_bits != 0
            && self.active_realm.is_none()
            && self.fn_call_apply_pristine(Value::from_bits(f_bits), "call")
    }
}

/// `recv.hasOwnProperty(key)`.
pub(crate) extern "efiapi" fn jit_ask_has_own(vm: *mut core::ffi::c_void, recv: u64, key: u64) -> u64 {
    // SAFETY: the running code's own VM, which nothing else borrows; no
    // program code runs and nothing is collected.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.ask_has_own(Value::from_bits(recv), Value::from_bits(key))
}

/// `f.call(this, key)` where `f` is the boot `hasOwnProperty`, with `f.call`
/// read here (`GET`) or proved by the caller.
pub(crate) extern "efiapi" fn jit_ask_has_own_call<const GET: bool>(
    vm: *mut core::ffi::c_void,
    this: u64,
    key: u64,
) -> u64 {
    // SAFETY: as above.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if !vm.native_quick_ok() || GET && !vm.call_is_boot(vm.proto_has_own_bits) {
        return SELF_CALL_DEOPT;
    }
    vm.has_own_asked(Value::from_bits(this), Value::from_bits(key))
}

/// `f.call(this)` where `f` is the boot `Object.prototype.toString`.
pub(crate) extern "efiapi" fn jit_ask_tag<const GET: bool>(
    vm: *mut core::ffi::c_void,
    this: u64,
    _none: u64,
) -> u64 {
    // SAFETY: as above.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if !vm.native_quick_ok() || GET && !vm.call_is_boot(vm.proto_to_string_bits) {
        return SELF_CALL_DEOPT;
    }
    let this = Value::from_bits(this);
    if let Some(tag) = vm.plain_tag(this) {
        return tag.bits();
    }
    let Some(tag) = vm.native_direct(native::PROTO_TO_STRING, this, Value::UNDEFINED, Value::UNDEFINED, 0) else {
        return SELF_CALL_DEOPT;
    };
    if this.is_heap()
        && matches!(vm.heap.get(this.heap_index()), HeapObj::Object(_))
        && !vm.error_stacks.has(this.heap_index())
        && vm.cached_key_str("[object Object]") == Some(tag)
    {
        vm.learn_plain_tag(this, tag);
    }
    tag.bits()
}

/// `recv.hasOwnProperty`, read apart from its call.
pub(crate) extern "efiapi" fn jit_ask_has_own_read(vm: *mut core::ffi::c_void, recv: u64) -> u64 {
    // SAFETY: as above.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let recv = Value::from_bits(recv);
    if !recv.is_heap() || !vm.native_quick_ok() || !vm.has_own_is_boot(recv.heap_index()) {
        return SELF_CALL_DEOPT;
    }
    vm.proto_has_own_bits
}
