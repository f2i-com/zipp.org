//! Array callbacks that run inside the function that calls them.
//!
//! Tier O builds `list.map(x => ...)` as a loop over the elements with the
//! callback's own code in it (`opt::build`, `inline_callback`), for a callback
//! that changes nothing outside itself. This file has what that loop calls:
//! the look at the Array before it, and the making of the result after it.
//! Whatever the loop cannot do, it leaves to the call as it was, made from its
//! start: nothing that ran in the loop can be seen.

use super::array_ops::CbLane;
use super::helpers_misc::{arr_callback_lane, settle_arr_mirror_after_store};
use super::*;

/// The most elements of a loop that keeps a result for each: they are in
/// `Vm::cb_buf` until the Array is made.
pub(crate) const CB_BUF: usize = 64;

/// The most elements of any other loop. No collection runs in one. (Nor does
/// one run in a metered VM, whose code this tier does not make.)
const CB_SCAN: usize = 1024;

/// Whether the callback method `memo` (`arr_memo_id`) makes an Array.
pub(crate) fn makes_array(memo: u8) -> bool {
    matches!(arr_callback_lane(memo), Some(CbLane::Each(EachMode::Map | EachMode::Filter)))
}

/// The most elements its loop goes over.
pub(crate) fn most_elements(memo: u8) -> usize {
    if makes_array(memo) { CB_BUF } else { CB_SCAN }
}

/// `jit_cb_start`'s `kind`, above the method: `reduce` with no seed.
pub(crate) const CB_NO_SEED: u32 = 1 << 8;

/// How many elements the loop for the callback method `kind` (`arr_memo_id`)
/// of `recv` goes over, or -1 where the call must be made. The Array has an
/// entry the loop can read it by, no holes, and nothing of its own or of its
/// prototype's that the method would ask for.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
pub(crate) extern "efiapi" fn jit_cb_start(vm: *mut core::ffi::c_void, recv: u64, kind: u32) -> u64 {
    // SAFETY: exclusive view; compiled code holds no reference into the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.cb_start(Value::from_bits(recv), kind).map_or(u64::from(u32::MAX), |n| n as u64)
}

/// The Array of the first `n` values of `Vm::cb_buf`.
///
/// # Safety
/// As [`jit_cb_start`].
pub(crate) extern "efiapi" fn jit_cb_take(vm: *mut core::ffi::c_void, n: u32) -> u64 {
    // SAFETY: as above.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let kept = &vm.cb_buf[..(n as usize).min(CB_BUF)];
    #[cfg(not(feature = "safe-sandbox"))]
    {
        if kept.len() <= crate::heap::READY_ARRAY_CAP {
            if let Some(made) = vm.heap.alloc_array_ready(kept) {
                return Value::heap(made).bits();
            }
        }
        let out = vm.heap.take_arr_from_slice(kept);
        Value::heap(vm.heap.alloc_array_settled(out)).bits()
    }
    #[cfg(feature = "safe-sandbox")]
    Value::heap(vm.heap.alloc(HeapObj::Array(kept.to_vec()))).bits()
}

impl Vm<'_> {
    /// The function a callback from `from` is of. For a global, the one it
    /// holds now: a guess, which the loop checks before it starts.
    pub(crate) fn callback_fid(&self, from: crate::codegen::CallbackFrom) -> Option<u32> {
        let slot = match from {
            crate::codegen::CallbackFrom::Made(fid) => return Some(fid),
            crate::codegen::CallbackFrom::Global(slot) => slot,
        };
        let held = self.globals.get(slot as usize).filter(|v| v.is_heap())?;
        let (HeapObj::Func(fid) | HeapObj::Closure { func: fid, .. }) = *self.heap.get(held.heap_index()) else {
            return None;
        };
        (fid < crate::heap::FID_MIRROR_FUNC_MAX).then_some(fid)
    }

    fn cb_start(&mut self, recv: Value, kind: u32) -> Option<usize> {
        let memo = kind as u8;
        let (name, lane) = (arr_callback_name(memo)?, arr_callback_lane(memo)?);
        let idx = recv.is_heap().then(|| recv.heap_index())?;
        if self.heap.gc_requested()
            || self.gc_stress
            || !self.realm_global_objs.is_empty()
            || self.native_callee_realm.is_some()
            || self.proto_of.has(idx)
            || (!self.arguments_objs.is_empty() && self.arguments_objs.contains_key(&idx))
        {
            return None;
        }
        self.array_cb_lane_for(idx, lane)?;
        if !self.array_memo_is_intrinsic(memo as usize, name) {
            return None;
        }
        if makes_array(memo) && !self.array_species_proto_is_default() {
            return None;
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if !self.heap.arr_mirror_live(idx) {
            settle_arr_mirror_after_store(self, idx);
        }
        if !self.heap.arr_mirror_live(idx) {
            return None;
        }
        let HeapObj::Array(items) = self.heap.get(idx) else { return None };
        let n = items.len();
        (n <= most_elements(memo) && !(n == 0 && kind & CB_NO_SEED != 0) && !Value::any_hole(items)).then_some(n)
    }
}
