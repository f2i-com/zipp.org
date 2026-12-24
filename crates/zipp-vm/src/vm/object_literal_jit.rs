//! Tier-C helpers for the compiler-proved static object-literal prefix.
//!
//! These helpers deliberately implement only the two bytecodes whose fast
//! semantics are closed over VM-owned state: allocating a fresh ordinary
//! object and appending a compiler-proved-new static data property.  Any
//! malformed/stale input declines before mutation so the interpreter can
//! replay the exact bytecode.

#![allow(unused_imports)]
use super::*;

use crate::bytecode::FINALIZE_STAGE_SLOTS;

env_off_switch! {
    /// Same-binary ablation for the Tier-C object-literal lane.
    ///
    /// Latching once keeps environment access out of both compilation and native
    /// execution.  The feature is default-on; `ZIPP_NO_TIERC_OBJECT_LITERAL=1`
    /// restores the old whole-function rejection.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_object_literal_enabled() = "ZIPP_NO_TIERC_OBJECT_LITERAL"
}

env_off_switch! {
    /// Independent same-binary ablation for the exact planned-next absence proof
    /// in `jit_append_data_prop`. Off restores the historical unconditional
    /// `ObjMap::pos` probe without disabling Tier C or static-key plans themselves.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_planned_append_probe_enabled() = "ZIPP_NO_TIERC_PLANNED_APPEND_PROBE"
}

env_off_switch! {
    /// Independent ablation for fixed-block array literals in Tier C.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_new_array_enabled() = "ZIPP_NO_TIERC_NEW_ARRAY"
}

env_off_switch! {
    /// Independent ablation for the exact null/undefined subset of loose equality.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_loose_null_eq_enabled() = "ZIPP_NO_TIERC_LOOSE_NULL_EQ"
}

/// Call-free Tier-C implementation of the already-admitted adjacent
/// `x == null` subset. `ZIPP_NO_TIERC_LOOSE_NULL_INLINE=1` retains admission
/// but restores the incumbent `jit_loose_null_eq` call for isolated A/B.
/// `ZIPP_ICSTATS=1` also keeps the helper so its public HTMLDDA mechanism
/// counters remain complete.
#[cfg(jit_native)]
#[inline]
pub(crate) fn tierc_loose_null_inline_enabled() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = crate::env_var_os("ZIPP_NO_TIERC_LOOSE_NULL_INLINE").is_none()
                && !crate::icstats_enabled();
            STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
            on
        }
    }
}

env_off_switch! {
    /// Independent same-binary ablation for Tier C's primitive tagged-Int
    /// `String(value)` lane.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_int_string_enabled() = "ZIPP_NO_TIERC_INT_STRING"
}

#[cfg(jit_native)]
#[inline]
pub(crate) fn regs_window_valid(vm: &Vm<'_>, regs: *const u64, reg_count: usize) -> bool {
    if regs.is_null() {
        return false;
    }
    let vm_start = vm.regs.as_ptr() as usize;
    let Some(vm_bytes) = vm.regs.len().checked_mul(std::mem::size_of::<u64>()) else {
        return false;
    };
    let Some(vm_end) = vm_start.checked_add(vm_bytes) else {
        return false;
    };
    let win_start = regs as usize;
    let Some(win_bytes) = reg_count.checked_mul(std::mem::size_of::<u64>()) else {
        return false;
    };
    let Some(win_end) = win_start.checked_add(win_bytes) else {
        return false;
    };
    win_start >= vm_start
        && (win_start - vm_start) % std::mem::size_of::<u64>() == 0
        && win_end <= vm_end
}

/// Allocate the exact ordinary object produced by `Instr::NewObject`.
///
/// The native frame's live values remain in `vm.regs`, so the pre-allocation
/// safe point may collect.  `realm_born` is load-bearing: object literals
/// evaluated by child-realm/module code must inherit that realm's
/// `%Object.prototype%`, exactly like the interpreter arm.
///
/// `hint` is defensively bounded even though well-formed bytecode stores a
/// `u16`; a corrupt direct call cannot request an attacker-sized reserve.
/// Panics are caught inside the FFI boundary.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_new_object(vm: *mut core::ffi::c_void, hint: u32) -> u64 {
    if vm.is_null() || hint > u16::MAX as u32 {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
        let vm = unsafe { &mut *(vm as *mut Vm) };
        vm.maybe_gc();
        // An empty literal can take a recycled empty shell too. A zero hint
        // leaves its storage empty when the heap is not using ready objects.
        let idx = vm.heap.alloc_ctor_object(hint as usize, None);
        vm.realm_born(idx, vm.obj_proto);
        Value::heap(idx).bits()
    })
}

/// Allocate the ordinary object described by one immutable compiler key plan.
/// `packed = (func_id << 32) | plan_index`. All table checks precede the GC
/// safe point; malformed direct calls decline without observable effects.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_new_planned_object(
    vm: *mut core::ffi::c_void,
    packed: u64,
) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
        let vm = unsafe { &mut *(vm as *mut Vm) };
        let func_id = (packed >> 32) as u32 as usize;
        let plan_id = packed as u32 as usize;
        let func_count = vm.main_func_count.saturating_add(vm.eval_funcs.len());
        if func_id >= func_count || plan_id > u16::MAX as usize {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let Some(plan) = vm.func(func_id).static_key_plans.get(plan_id).cloned() else {
            return crate::codegen::SELF_CALL_DEOPT;
        };
        // Plans are compiler source-capped. Retain a defensive bytecode-level
        // bound so a hand-built FuncProto cannot force an unbounded reserve.
        if !plan.runtime_valid() || plan.len() > 256 {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        vm.maybe_gc();
        let idx = vm.heap.alloc_planned_object(plan);
        vm.realm_born(idx, vm.obj_proto);
        crate::heap::note_static_key_jit_object();
        Value::heap(idx).bits()
    })
}

/// Allocate AND fully populate one `FinalizeObject` literal from a validated
/// native register window. `packed_plan = (func_id << 32) | plan_index`;
/// `packed_window = (reg_count << 32) | (val_base << 16) | count`.
///
/// Every table/window check precedes the GC safe point, and the staged values
/// live in `vm.regs` window slots (ordinary GC roots) until they are copied
/// into the fresh object, so the pre-allocation collection is safe. There is
/// no partially-initialized state: the object exists only once every field is
/// in place, so no later bail can observe an incomplete literal. Validation
/// failures decline as a pure prefix and the interpreter replays the exact
/// `FinalizeObject` bytecode.
#[cfg(jit_native)]
/// B182: the BAKED form of [`jit_finalize_object`], emitted when the site's
/// plan resolved at COMPILE time: `plan_ptr` is the address of the exact
/// `StaticKeyPlan` inside its function's `static_key_plans` table (stable
/// for the VM's life — a function holding a `FinalizeObject` keeps that
/// site's plan from its install on, `Vm::admit_static_key_plans`, and the
/// table is never changed after it), and `packed` carries the
/// emit-time `shape::add` fold (identical by construction to what
/// `finalize_shape` memoizes: same fold, same thread-local transition tree).
/// The general helper re-resolves, re-validates and memo-probes per call;
/// this form keeps only the checks whose inputs a compile cannot freeze
/// (window bounds, GC poll).
///
/// `packed = (shape << 32) | (val_base << 16) | count`; `reg_count` arrives
/// as the 5th (stack) argument.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_finalize_object_baked(
    vm: *mut core::ffi::c_void,
    regs: *const u64,
    plan_ptr: u64,
    packed: u64,
    reg_count: u32,
) -> u64 {
    if vm.is_null() || regs.is_null() || plan_ptr == 0 {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let shape = (packed >> 32) as u32;
    let val_base = (packed >> 16) as u16 as usize;
    let count = packed as u16 as usize;
    if count == 0
        || count > FINALIZE_STAGE_SLOTS
        || val_base
            .checked_add(count)
            .is_none_or(|end| end > reg_count as usize)
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
        let vm = unsafe { &mut *(vm as *mut Vm) };
        vm.maybe_gc();
        if !regs_window_valid(vm, regs, reg_count as usize) {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        // SAFETY: the emitter took this address from the live FuncProto's
        // plan table, which outlives every compiled body and never mutates
        // for a root program (see the fn doc); the debug assert pins the
        // len agreement a stale pointer could not satisfy by accident.
        let plan = unsafe { &*(plan_ptr as usize as *const crate::bytecode::StaticKeyPlan) };
        debug_assert!(plan.runtime_valid() && plan.len() == count);
        let mut buf = [Value::UNDEFINED; FINALIZE_STAGE_SLOTS];
        for offset in 0..count {
            let bits = unsafe { *regs.add(val_base + offset) };
            buf[offset] = Value::from_bits(bits);
        }
        // SAFETY: the plan is an entry of a root FuncProto's table (above),
        // which outlives the VM and its heap.
        let idx = unsafe { vm.heap.alloc_finalized_borrowed(plan, &buf[..count], shape) };
        vm.realm_born(idx, vm.obj_proto);
        crate::heap::note_static_key_jit_object();
        Value::heap(idx).bits()
    })
}

/// B257: the window slots a baked `FinalizeObject` READS — `regs[val_base ..
/// val_base + count]` — checked against `vm.regs` directly instead of the
/// whole declared window. That range is all the helper touches, and the
/// emitter proved `val_base + count <= reg_count` at compile time, so the
/// thin form carries no `reg_count` (the 5th, stack) argument. Returns the
/// first slot's address; `None` declines (only a malformed direct call can
/// fail this — the emitted site never does).
#[cfg(jit_native)]
#[inline]
fn window_read_range(
    vm: &Vm<'_>,
    regs: *const u64,
    val_base: usize,
    count: usize,
) -> Option<*const u64> {
    let vm_start = vm.regs.as_ptr() as usize;
    let win_start = regs as usize;
    if win_start < vm_start {
        return None;
    }
    let offset = win_start - vm_start;
    if offset % std::mem::size_of::<u64>() != 0 {
        return None;
    }
    // `count <= FINALIZE_STAGE_SLOTS` and `val_base < 2^16`: no overflow.
    let first = offset / std::mem::size_of::<u64>() + val_base;
    if first + count > vm.regs.len() {
        return None;
    }
    // SAFETY: `val_base` slots past `regs` lies inside `vm.regs`'s live
    // prefix by the check above.
    Some(unsafe { regs.add(val_base) })
}

/// B257: the THIN form of [`jit_finalize_object_baked`] — the same baked
/// plan pointer and shape fold, but the values reach the heap as a slice of
/// the register window itself (no 16-slot staging copy: the slab copy is
/// the only copy), only the read range is validated, and the `reg_count`
/// stack argument is gone. The GC poll precedes the read, the window is a
/// root and the collector is non-moving, so the slice is valid for exactly
/// the copy that consumes it. Emitted while `ZIPP_NO_THIN_ALLOC` is unset;
/// the latch restores the baked helper above.
///
/// `packed = (shape << 32) | (val_base << 16) | count`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_finalize_object_thin(
    vm: *mut core::ffi::c_void,
    regs: *const u64,
    plan_ptr: u64,
    packed: u64,
) -> u64 {
    if vm.is_null() || regs.is_null() || plan_ptr == 0 {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let shape = (packed >> 32) as u32;
    let val_base = (packed >> 16) as u16 as usize;
    let count = packed as u16 as usize;
    if count == 0 || count > FINALIZE_STAGE_SLOTS {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
        let vm = unsafe { &mut *(vm as *mut Vm) };
        vm.maybe_gc();
        let Some(src) = window_read_range(vm, regs, val_base, count) else {
            return crate::codegen::SELF_CALL_DEOPT;
        };
        // SAFETY: the plan address comes from the live root FuncProto table
        // (see `jit_finalize_object_baked`); the `count` slots at `src` are
        // initialized `Value`s inside `vm.regs` (`Value` is a transparent
        // `u64`), and nothing writes the window before the copy completes.
        let plan = unsafe { &*(plan_ptr as usize as *const crate::bytecode::StaticKeyPlan) };
        debug_assert!(plan.runtime_valid() && plan.len() == count);
        let vals = unsafe { std::slice::from_raw_parts(src as *const Value, count) };
        // SAFETY: the plan is an entry of a root FuncProto's table (above),
        // which outlives the VM and its heap.
        let idx = unsafe { vm.heap.alloc_finalized_borrowed(plan, vals, shape) };
        vm.realm_born(idx, vm.obj_proto);
        // The thin heap fold implies the static-key statistics are off; the
        // counter call is reachable (and needed) only otherwise.
        if !vm.heap.thin_alloc() {
            crate::heap::note_static_key_jit_object();
        }
        Value::heap(idx).bits()
    })
}

pub(crate) extern "efiapi" fn jit_finalize_object(
    vm: *mut core::ffi::c_void,
    regs: *const u64,
    packed_plan: u64,
    packed_window: u64,
) -> u64 {
    if vm.is_null() || regs.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let reg_count = (packed_window >> 32) as u32 as usize;
    let val_base = (packed_window >> 16) as u16 as usize;
    let count = packed_window as u16 as usize;
    if count == 0
        || count > 256
        || val_base
            .checked_add(count)
            .is_none_or(|end| end > reg_count)
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
        let vm = unsafe { &mut *(vm as *mut Vm) };
        let func_id = (packed_plan >> 32) as u32;
        let plan_idx = packed_plan as u32;
        let func_count = vm.main_func_count.saturating_add(vm.eval_funcs.len());
        if func_id as usize >= func_count || plan_idx > u16::MAX as u32 {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let Some(plan) = vm
            .func(func_id as usize)
            .static_key_plans
            .get(plan_idx as usize)
        else {
            return crate::codegen::SELF_CALL_DEOPT;
        };
        if !plan.runtime_valid() || plan.len() != count {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        vm.maybe_gc();
        if !regs_window_valid(vm, regs, reg_count) {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let mut buf = [Value::UNDEFINED; 256];
        for offset in 0..count {
            let bits = unsafe { *regs.add(val_base + offset) };
            buf[offset] = Value::from_bits(bits);
        }
        let shape = vm.finalize_shape(func_id, plan_idx as u16, plan);
        let idx = vm.alloc_finalized_site(plan, &buf[..count], shape);
        vm.realm_born(idx, vm.obj_proto);
        crate::heap::note_static_key_jit_object();
        Value::heap(idx).bits()
    })
}

/// Allocate a fixed-block array literal from a validated native register
/// window.  `packed = (reg_count << 32) | (arg_base << 16) | argc`.
///
/// The compiler emits `NewArray` only after placing the literal elements in a
/// contiguous register block.  Spread literals use later `ArrayAppend`
/// bytecodes and holey literals contain `LoadHole`; neither operation is
/// admitted by Tier C, so those functions stay on the interpreter path.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_new_array(
    vm: *mut core::ffi::c_void,
    regs: *const u64,
    packed: u64,
) -> u64 {
    if vm.is_null() || regs.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let reg_count = (packed >> 32) as u16 as usize;
    let arg_base = (packed >> 16) as u16 as usize;
    let argc = packed as u16 as usize;
    if argc > 1024 || arg_base.checked_add(argc).is_none_or(|end| end > reg_count) {
        return crate::codegen::SELF_CALL_DEOPT;
    }

    crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
        let vm = unsafe { &mut *(vm as *mut Vm) };
        vm.maybe_gc();

        // A generated caller passes the base of its live window inside
        // `vm.regs`.  Validate the entire declared window before the first
        // unsafe read so a malformed direct FFI call fails closed.
        if !regs_window_valid(vm, regs, reg_count) {
            return crate::codegen::SELF_CALL_DEOPT;
        }

        #[cfg(not(feature = "safe-sandbox"))]
        if argc <= crate::heap::READY_ARRAY_CAP && vm.obj_realm.is_empty() {
            // SAFETY: `regs_window_valid` verified `arg_base + argc <= reg_count`
            // inside `vm.regs`, and `Value` is a transparent `u64`.
            let src = unsafe { std::slice::from_raw_parts(regs.add(arg_base) as *const Value, argc) };
            if let Some(idx) = vm.heap.alloc_array_ready(src) {
                return Value::heap(idx).bits();
            }
        }

        let mut items = vm.heap.take_arr_buf(argc);
        for offset in 0..argc {
            let bits = unsafe { *regs.add(arg_base + offset) };
            items.push(Value::from_bits(bits));
        }
        // B257: an Array's mirror is CLEAR by construction; the settled path
        // skips the occupant re-read (the heap falls back to `alloc` when
        // the thin fold is off).
        let idx = vm.heap.alloc_array_settled(items);
        vm.realm_born(idx, vm.arr_proto);
        Value::heap(idx).bits()
    })
}

/// Allocate a dense `HeapObj::Array` initialized from `vals_ptr[0..count]` for
/// `Op::NewFlatArray` (Step 27B scalarized stack-of-literals slow path). Runs
/// under `gc_lock_guard` so unrooted stack `vals_ptr` entries cannot be swept.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_opt_new_flat_array(
    vm: *mut core::ffi::c_void,
    vals_ptr: *const u64,
    count: u32,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let n = count as usize;
    let _gc = vm.gc_lock_guard();
    let src: &[Value] = if n == 0 {
        &[]
    } else {
        // SAFETY: emitted caller writes `n` valid `Value` bit patterns onto its
        // stack scratch slot before calling.
        unsafe { std::slice::from_raw_parts(vals_ptr as *const Value, n) }
    };
    if n <= crate::heap::READY_ARRAY_CAP && vm.obj_realm.is_empty() {
        if let Some(idx) = vm.heap.alloc_array_ready(src) {
            return Value::heap(idx).bits();
        }
    }
    let mut items = vm.heap.take_arr_buf(n);
    items.extend_from_slice(src);
    let idx = vm.heap.alloc_array_settled(items);
    vm.realm_born(idx, vm.arr_proto);
    Value::heap(idx).bits()
}

/// Slow path for `Op::ArrPushFlat`: grows a scalarized flat stack array (or
/// handles old-generation write barriers / B6 oracle). Returns `0` on success,
/// `1` if `Array.prototype` gained an indexed property, a secondary realm became
/// active, or `len + count > i32::MAX` (with zero mutation on decline).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_opt_arr_push_flat(
    vm: *mut core::ffi::c_void,
    arr_bits: u64,
    vals_ptr: *const u64,
    count: u32,
) -> u64 {
    let arr = Value::from_bits(arr_bits);
    if !arr.is_heap() {
        return 1;
    }
    let arr_idx = arr.heap_index();
    let n = count as usize;
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if !vm.realm_global_objs.is_empty() || vm.array_proto_has_index {
        return 1;
    }
    let cur_len = match vm.heap.get(arr_idx) {
        crate::heap::HeapObj::Array(items) => items.len(),
        _ => return 1,
    };
    if cur_len.checked_add(n).is_none_or(|end| end > i32::MAX as usize) {
        return 1;
    }
    let src = unsafe { std::slice::from_raw_parts(vals_ptr as *const Value, n) };
    for &v in src {
        vm.heap.write_barrier_val(arr_idx, v);
        if vm.heap.array_push_val(arr_idx, v).is_none() {
            return 1;
        }
    }
    vm.heap.repair_arr_mirror(arr_idx);
    vm.heap.array_snapshot_epoch = vm.heap.array_snapshot_epoch.wrapping_add(1);
    0
}

/// Cold bail helper for `Op::ArrPushFlat`: materialize a single suppressed
/// fixed-shape object `Literal` from `vals_ptr[0..count]` under `gc_lock_guard`.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_opt_materialize_literal(
    vm: *mut core::ffi::c_void,
    plan_ptr: u64,
    packed_shape_count: u64,
    vals_ptr: *const u64,
) -> u64 {
    let shape = (packed_shape_count >> 32) as u32;
    let count = packed_shape_count as u16 as usize;
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let _gc = vm.gc_lock_guard();
    let plan = unsafe { &*(plan_ptr as usize as *const crate::bytecode::StaticKeyPlan) };
    debug_assert!(plan.runtime_valid() && plan.len() == count);
    let vals = unsafe { std::slice::from_raw_parts(vals_ptr as *const Value, count) };
    let idx = unsafe { vm.heap.alloc_finalized_borrowed(plan, vals, shape) };
    vm.realm_born(idx, vm.obj_proto);
    if !vm.heap.thin_alloc() {
        crate::heap::note_static_key_jit_object();
    }
    Value::heap(idx).bits()
}

/// Cold bail helper for `FrameState::virt_objs`: the instance `plan` stands
/// for, with the values at `vals_ptr`, as its construction would have made it
/// (`Vm::ctor_store_make`).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_opt_materialize_inst(
    vm: *mut core::ffi::c_void,
    plan: *const crate::codegen::NewLanePlan,
    count: u64,
    vals_ptr: *const u64,
) -> u64 {
    // SAFETY: compiled code passes its VM, a plan that outlives it and the
    // `count` values it staged.
    let (vm, plan) = unsafe { (&mut *(vm as *mut Vm), &*plan) };
    let vals = unsafe { std::slice::from_raw_parts(vals_ptr as *const Value, count as usize) };
    let _gc = vm.gc_lock_guard();
    let keys = vm.shape_key_plans[plan.shape as usize].clone().expect("a construction's shape has its key list");
    debug_assert_eq!(keys.len(), vals.len());
    // SAFETY: the VM's own plan for the shape, never removed or replaced.
    let idx = unsafe { vm.heap.alloc_finalized_borrowed(&keys, vals, plan.shape) };
    if let Some(class) = plan.class {
        if let crate::heap::HeapObj::Object(m) = vm.heap.get_mut(idx) {
            m.class = Some(class);
        }
        vm.heap.note_instance_class(idx, class);
    } else if let Some(proto) = plan.proto {
        vm.proto_of.insert(idx, Value::heap(proto));
    }
    Value::heap(idx).bits()
}

/// Cold bail helper for `Func::virt_obj_stacks`: expand a flat stride-`count`
/// `HeapObj::Array` (`[f0, f1, ...]`) in place into finalized objects
/// (`[{k0: f0, k1: f1}, ...]`) preserving its exact `heap_index`.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_opt_materialize_obj_stack(
    vm: *mut core::ffi::c_void,
    arr_bits: u64,
    plan_ptr: u64,
    packed_shape_count: u64,
) {
    let arr = Value::from_bits(arr_bits);
    if !arr.is_heap() {
        return;
    }
    let arr_idx = arr.heap_index();
    let shape = (packed_shape_count >> 32) as u32;
    let count = packed_shape_count as u16 as usize;
    debug_assert!((1..=4).contains(&count));
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let _gc = vm.gc_lock_guard();
    let raw_len = match vm.heap.get(arr_idx) {
        crate::heap::HeapObj::Array(items) => items.len(),
        _ => return,
    };
    debug_assert_eq!(raw_len % count, 0, "flat object stack length not a multiple of stride");
    let obj_count = raw_len / count;
    let plan = unsafe { &*(plan_ptr as usize as *const crate::bytecode::StaticKeyPlan) };
    debug_assert!(plan.runtime_valid() && plan.len() == count);
    let mut chunk = [Value::UNDEFINED; 4];
    for k in 0..obj_count {
        let base = k * count;
        if let crate::heap::HeapObj::Array(items) = vm.heap.get(arr_idx) {
            chunk[..count].copy_from_slice(&items[base..base + count]);
        }
        let oidx = unsafe { vm.heap.alloc_finalized_borrowed(plan, &chunk[..count], shape) };
        vm.realm_born(oidx, vm.obj_proto);
        if !vm.heap.thin_alloc() {
            crate::heap::note_static_key_jit_object();
        }
        let ov = Value::heap(oidx);
        vm.heap.write_barrier_val(arr_idx, ov);
        if let crate::heap::HeapObj::Array(items) = vm.heap.get_mut(arr_idx) {
            items[k] = ov;
        }
    }
    if let crate::heap::HeapObj::Array(items) = vm.heap.get_mut(arr_idx) {
        items.truncate(obj_count);
    }
    vm.heap.repair_arr_mirror(arr_idx);
    vm.heap.array_snapshot_epoch = vm.heap.array_snapshot_epoch.wrapping_add(1);
}

/// Exact `String(value)` for a tagged Int.
///
/// The live-value guard precedes every possible effect, so any other value
/// returns `SELF_CALL_DEOPT` and the interpreter resumes at the original
/// `GlobalFn String` bytecode.  Decimal values 0..99 reuse the heap's immutable
/// pinned string prefix (single ASCII digits or the existing two-digit table);
/// all other i32 values take a GC safe point and allocate one flat ASCII
/// primitive string.  A panic after that safe point may follow committed GC or
/// allocation state, so the FFI boundary is fail-stop rather than replaying.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_int_string(
    vm: *mut core::ffi::c_void,
    value_bits: u64,
    callee_bits: u64,
) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let callee = Value::from_bits(callee_bits);
    if !vm.global_fn_is_intrinsic(crate::bytecode::GlobalFn::String, callee) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let value = Value::from_bits(value_bits);
    // A primitive string is its own ToString.
    if value.is_heap() && matches!(vm.heap.get(value.heap_index()), HeapObj::Str(_) | HeapObj::Cons { .. }) {
        return value_bits;
    }
    // A double: Number::toString, as the interpreter's `String(x)` gives it.
    // `addParsed`'s `String(v)` of a parsed float bailed here on every call
    // and left the rest of the call to the interpreter.
    if value.is_double() {
        let n = value.as_f64();
        return crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
            // As below: the argument is immediate and every other live Value
            // is in the frame's window, so a collection here is safe.
            vm.maybe_gc();
            let text = crate::heap::JsStr::from_ascii(crate::vm::helpers_num2::fmt_f64(n).into_bytes());
            Value::heap(vm.heap.alloc_js(text)).bits()
        });
    }
    if !value.is_int() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let n = value.as_int();
    if (0..=9).contains(&n) {
        return Value::heap((b'0' as i32 + n) as u32).bits();
    }
    if (10..=99).contains(&n) {
        return Value::heap(crate::heap::INTERN_PAD2_START + n as u32).bits();
    }

    crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
        // The argument is immediate and every other live Value remains in the
        // native frame's vm.regs window, so collection is safe before copying
        // the stack-local decimal bytes into the new heap string.
        vm.maybe_gc();
        let (digits, start) = super::coerce::fmt_i32_buf(n);
        let text = crate::heap::JsStr::from_ascii(digits[start..].to_vec());
        Value::heap(vm.heap.alloc_js(text)).bits()
    })
}

/// Exact read-only implementation of Abstract Equality when at least one live
/// operand is nullish.  That subset cannot coerce or execute user code; its only
/// special case is the engine's rooted `[[IsHTMLDDA]]` exotic.  If neither
/// operand is currently nullish, decline before effects.
#[cfg(jit_native)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) extern "efiapi" fn jit_loose_null_eq(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
        let vm = unsafe { &*(vm as *const Vm) };
        let a = Value::from_bits(a_bits);
        let b = Value::from_bits(b_bits);
        if !a.is_nullish() && !b.is_nullish() {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let equal = (a.is_nullish() && b.is_nullish())
            || (a.is_heap() && b.is_nullish() && vm.is_htmldda_index(a.heap_index()))
            || (b.is_heap() && a.is_nullish() && vm.is_htmldda_index(b.heap_index()));
        Value::bool(equal).bits()
    })
}

/// Pure, side-effect-free Abstract Equality (`==` when `ne == 0`, `!=` when
/// `ne != 0`) for Tier C: handles nullish, `[[IsHTMLDDA]]`, object-vs-object
/// identity, and all primitive-vs-primitive comparisons (including strings,
/// numbers, booleans, Symbols, and BigInts) without invoking JS user code.
/// Declines ONLY object-vs-non-nullish-primitive (which may invoke observable
/// `ToPrimitive` / `valueOf` / `toString`) before any effects.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_loose_eq(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
    ne: u64,
) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let a = Value::from_bits(a_bits);
    let b = Value::from_bits(b_bits);
    let flip = ne != 0;
    if let Some(eq) = vm.loose_eq_nullish(a, b) {
        return Value::bool(eq ^ flip).bits();
    }
    let (a_obj, b_obj) = (vm.is_eq_object(a), vm.is_eq_object(b));
    if a_obj != b_obj {
        // Object vs non-nullish primitive: may invoke user ToPrimitive.
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if a_obj {
        // Object vs Object is pure reference equality.
        return Value::bool((a_bits == b_bits) ^ flip).bits();
    }
    // Both operands are non-nullish primitives: `loose_eq` performs zero
    // user-visible calls and never throws.
    match vm.loose_eq(a, b) {
        Ok(eq) => Value::bool(eq ^ flip).bits(),
        Err(_) => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Pure `~a` fallback for Tier C when `a` is off the inline `load_toint32`
/// fast path: handles arbitrary doubles (NaN, ±Inf, outside i32), null,
/// undefined, booleans, and string primitives without allocating or invoking
/// user JS. Declines BigInt, Symbol, and objects to the interpreter.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_bit_not_slow(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let a = Value::from_bits(a_bits);
    let n = if a.is_number() {
        a.as_f64()
    } else if a.is_nullish() {
        0.0
    } else if a.is_bool() {
        if a.as_bool() { 1.0 } else { 0.0 }
    } else if a.is_heap() && vm.heap.is_str_like(a.heap_index()) {
        match vm.to_number(a) {
            Ok(v) => v,
            Err(_) => return crate::codegen::SELF_CALL_DEOPT,
        }
    } else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    Value::int(!to_int32(n)).bits()
}

/// Pure unary `+a` fallback for Tier C when `a` is not already a Number:
/// handles null, undefined, booleans, and string primitives without invoking
/// user JS or throwing. Declines BigInt, Symbol, and objects to the interpreter.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_to_num_slow(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let a = Value::from_bits(a_bits);
    if a.is_number() {
        return a_bits;
    }
    if a.is_null() {
        return Value::num(0.0).bits();
    }
    if a.is_undefined() {
        return Value::num(f64::NAN).bits();
    }
    if a.is_bool() {
        return Value::num(if a.as_bool() { 1.0 } else { 0.0 }).bits();
    }
    if a.is_heap() && vm.heap.is_str_like(a.heap_index()) {
        return match vm.to_number_strict(a) {
            Ok(v) => Value::num(v).bits(),
            Err(_) => crate::codegen::SELF_CALL_DEOPT,
        };
    }
    crate::codegen::SELF_CALL_DEOPT
}

/// Read the active callee for Tier-C `Instr::LoadCallee` from
/// `Vm::jit_tierc_activation` (which is always installed because `LoadCallee`
/// is excluded from `activation_free`). Declines cleanly if no callee/closure
/// handle is recorded (so the interpreter synthesizes a fresh Func if needed).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_load_callee(vm: *mut core::ffi::c_void) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let vm = unsafe { &*(vm as *const Vm) };
    let act = vm.jit_tierc_activation;
    if !act.active {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if act.callee != NO_CLOSURE {
        Value::heap(act.callee).bits()
    } else if act.closure != NO_CLOSURE {
        Value::heap(act.closure).bits()
    } else {
        crate::codegen::SELF_CALL_DEOPT
    }
}

/// Read the active activation's `[[NewTarget]]` for Tier-C / Tier-O
/// `Instr::LoadNewTarget` (Step 51C). Bodies containing `LoadNewTarget` are
/// excluded from `activation_free`, `ctor_body_framefree`, and frame-free
/// cross-entries (`proto_has_new_target`), so every call either runs under a
/// real `Frame` or inside a matching `derived_ctor_stack` entry. Declines
/// cleanly otherwise.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_load_new_target(vm: *mut core::ffi::c_void) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let vm = unsafe { &*(vm as *const Vm) };
    let act = vm.jit_tierc_activation;
    if !act.active || (act.frame_free && vm.active_derived_ctor().is_none()) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    vm.frame_new_target().bits()
}

/// Append one compiler-proved-new static data property.
///
/// `packed_name = (func_id << 32) | string_constant_index`.  All fallible
/// identity/table checks happen before the write, making `SELF_CALL_DEOPT` a
/// pure prefix.  Only an exact plain `HeapObj::Object` is mutated; exotic
/// receivers go back to the interpreter's generic `set_prop` path.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_append_data_prop(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    packed_name: u64,
    val_bits: u64,
) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
        let vm = unsafe { &mut *(vm as *mut Vm) };
        let obj = Value::from_bits(obj_bits);
        if !obj.is_heap() {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let obj_idx = obj.heap_index();
        if obj_idx as usize >= vm.heap.len() || !matches!(vm.heap.get(obj_idx), HeapObj::Object(_))
        {
            return crate::codegen::SELF_CALL_DEOPT;
        }

        let func_id = (packed_name >> 32) as u32;
        let name = packed_name as u32 as usize;
        // Unified ids are dense over main functions followed by `eval_funcs`.
        // The module loader appends every imported module proto to that SAME
        // `eval_funcs` table before native planning (and separately records its
        // ranges in `module_func_ranges`), so this bound intentionally accepts
        // loader-added modules as well as eval/new-Function code.
        let func_count = vm.main_func_count.saturating_add(vm.eval_funcs.len());
        if func_id as usize >= func_count {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let key = {
            let func = vm.func(func_id as usize);
            let Some(key) = func.string_constants.get(name) else {
                return crate::codegen::SELF_CALL_DEOPT;
            };
            key.as_str()
        };
        let val = Value::from_bits(val_bits);
        if val.is_heap() && val.heap_index() as usize >= vm.heap.len() {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let HeapObj::Object(map) = vm.heap.get(obj_idx) else {
            return crate::codegen::SELF_CALL_DEOPT;
        };
        // A valid immutable plan plus its exact visible prefix proves the next
        // key absent. Keep the lookup for owned objects, failed/mismatched
        // plans, and the same-binary comparator so malformed duplicate/reorder
        // bytecode retains its pure exact-IP interpreter replay.
        let exact_planned_next =
            tierc_planned_append_probe_enabled() && map.planned_next_static_key(key);
        if !exact_planned_next && map.pos(key).is_some() {
            return crate::codegen::SELF_CALL_DEOPT;
        }

        // A value expression may have re-entered and promoted the still-rooted
        // literal before this append.  Preserve an old-object -> young-value
        // edge just like every other VM mutation choke point.
        let before_shape = map.shape();
        let cache_slot = if before_shape != crate::shape::DICT {
            let h = (before_shape.wrapping_mul(0x9E37_79B1))
                ^ ((packed_name as u32).wrapping_mul(0x85EB_CA77))
                ^ (((packed_name >> 32) as u32).wrapping_mul(0xC2B2_AE35));
            Some((h as usize) & (vm.static_append_shape_cache.len() - 1))
        } else {
            None
        };
        let cached_after = cache_slot
            .and_then(|s| {
                let (bs, pn, after) = vm.static_append_shape_cache[s];
                (bs == before_shape && pn == packed_name && after != 0).then_some(after)
            })
            .unwrap_or(0);
        vm.heap.write_barrier_val(obj_idx, val);
        let HeapObj::Object(map) = vm.heap.get_mut(obj_idx) else {
            // Revalidated defensively after the barrier.  The barrier cannot
            // mutate the heap object, so this remains a pure decline.
            return crate::codegen::SELF_CALL_DEOPT;
        };
        let after_shape = map.push_static_data_cached(key, val, cached_after);
        if cached_after == 0 && after_shape != crate::shape::DICT {
            if let Some(s) = cache_slot {
                vm.static_append_shape_cache[s] = (before_shape, packed_name, after_shape);
            }
        }
        vm.heap.bump_version(obj_idx);
        0
    })
}

/// Tier C's `DefineField` — a class field defined on an instance being
/// constructed (`x = init`, and TypeScript's `x;`): the common case,
/// CreateDataPropertyOrThrow appending a writable, enumerable, configurable
/// data property to an ordinary extensible object that lacks the key, done
/// here (`Vm::define_field_append`, the interpreter's own fast path). Every
/// other case — an existing key, a Proxy, a non-extensible or exotic
/// receiver — is the full definition, so the helper declines before any
/// effect and the interpreter replays the instruction.
///
/// Without it a constructor or field initializer holding a `DefineField`
/// was never compiled, so constructing a class that declares its fields ran
/// several times slower than one assigning them in its constructor.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_define_field(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    packed_name: u64,
    val_bits: u64,
) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
        let vm = unsafe { &mut *(vm as *mut Vm) };
        let obj = Value::from_bits(obj_bits);
        if !obj.is_heap() || obj.heap_index() as usize >= vm.heap.len() {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let func_id = (packed_name >> 32) as u32;
        let name = packed_name as u32 as usize;
        let func_count = vm.main_func_count.saturating_add(vm.eval_funcs.len());
        if func_id as usize >= func_count {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let func: &crate::bytecode::FuncProto = vm.func(func_id as usize);
        let Some(key) = func.string_constants.get(name) else {
            return crate::codegen::SELF_CALL_DEOPT;
        };
        let key: &str = key.as_str();
        let val = Value::from_bits(val_bits);
        if val.is_heap() && val.heap_index() as usize >= vm.heap.len() {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        // The interpreter's fast path: a pure decline (nothing done) or a
        // complete append.
        if vm.define_field_append(obj, key, val) {
            0
        } else {
            crate::codegen::SELF_CALL_DEOPT
        }
    })
}

#[cfg(all(test, jit_native))]
mod tests {
    use super::*;

    fn vm(source: &str) -> Vm<'static> {
        let ast = crate::front::parse_script(source).expect("source parses");
        let program = Box::leak(Box::new(
            crate::compile::compile_program(&ast, source).expect("source compiles"),
        ));
        let mut vm = Vm::new(program);
        vm.run().expect("program runs");
        vm
    }

    #[test]
    fn vm_built_literals_elide_default_attrs() {
        let vm = vm(
            "var arr = []; for (var i = 0; i < 200; i++) arr.push({a: i, b: i, c: i, d: i}); globalThis.keep = arr;",
        );
        let mut objects = 0usize;
        let mut deviating = 0usize;
        for idx in 0..vm.heap.len() as u32 {
            if let HeapObj::Object(m) = vm.heap.get(idx) {
                // Boot objects (prototypes, constructors) install
                // non-enumerable properties and are legitimately explicit;
                // the retained `{a,b,c,d}` user literals must stay elided.
                if m.live_len() == 4 && m.key_at(0) == "a" && m.key_at(3) == "d" {
                    objects += 1;
                    if m.may_deviate_attrs() {
                        deviating += 1;
                    }
                }
            }
        }
        assert!(
            objects >= 200,
            "expected the retained literals on the heap, saw {objects}"
        );
        assert_eq!(
            deviating, 0,
            "all-default 4-key literals must stay elided ({deviating}/{objects} deviate)"
        );
    }

    fn named_slot(vm: &Vm<'_>, wanted: &str) -> (u32, u32) {
        let count = vm.main_func_count + vm.eval_funcs.len();
        for func_id in 0..count {
            if let Some(name) = vm
                .func(func_id)
                .string_constants
                .iter()
                .position(|name| name == wanted)
            {
                return (func_id as u32, name as u32);
            }
        }
        panic!("static property name not found: {wanted:?}");
    }

    fn planned_site(vm: &Vm<'_>, wanted_func: &str) -> (u32, u16) {
        let count = vm.main_func_count + vm.eval_funcs.len();
        for func_id in 0..count {
            let func = vm.func(func_id);
            if func.name != wanted_func {
                continue;
            }
            if let Some(plan) = func.code.iter().find_map(|instr| match *instr {
                Instr::NewPlannedObject { plan, .. } => Some(plan),
                _ => None,
            }) {
                return (func_id as u32, plan);
            }
        }
        panic!("planned object site not found in {wanted_func:?}");
    }

    fn packed_name(vm: &Vm<'_>, func_id: u32, wanted: &str) -> u64 {
        let name = vm
            .func(func_id as usize)
            .string_constants
            .iter()
            .position(|name| name == wanted)
            .unwrap_or_else(|| panic!("planned property name not found: {wanted:?}"));
        ((func_id as u64) << 32) | name as u64
    }

    /// A literal one field past `OBJECT_FINALIZE_MAX_FIELDS`, so the compiler
    /// keeps the historical `NewPlannedObject` + per-field append lowering the
    /// per-op helper tests exercise.
    const WIDE_LITERAL: &str = "{a:1,b:2,f2:0,f3:0,f4:0,f5:0,f6:0,f7:0,f8:0,f9:0,f10:0,f11:0,f12:0,f13:0,f14:0,f15:0,f16:0}";

    fn malformed_program(keys: Vec<String>) -> &'static crate::bytecode::Program {
        let source = format!("var result={WIDE_LITERAL};");
        let ast = crate::front::parse_script(&source).expect("source parses");
        let mut program = crate::compile::compile_program(&ast, &source).expect("source compiles");
        let plan = program.functions[0]
            .code
            .iter()
            .find_map(|instr| match *instr {
                Instr::NewPlannedObject { plan, .. } => Some(plan as usize),
                _ => None,
            })
            .expect("top-level planned literal");
        program.functions[0].static_key_plans[plan] = crate::bytecode::StaticKeyPlan::new(keys);
        Box::leak(Box::new(program))
    }

    fn malformed_append_result(names: [&str; 2]) -> (Vec<String>, Vec<Value>) {
        let source = format!("var result={WIDE_LITERAL};");
        let ast = crate::front::parse_script(&source).expect("source parses");
        let mut program = crate::compile::compile_program(&ast, &source).expect("source compiles");
        let indices = names.map(|wanted| {
            program.functions[0]
                .string_constants
                .iter()
                .position(|name| name == wanted)
                .unwrap_or_else(|| panic!("missing name constant {wanted:?}")) as u32
        });
        // Rewire only the literal's FIRST TWO appends; the tail keeps its
        // original unique names so the malformed prefix is the whole probe.
        let mut next = 0usize;
        for instr in &mut program.functions[0].code {
            if let Instr::AppendDataProp { name, .. } = instr {
                if next < 2 {
                    *name = indices[next];
                }
                next += 1;
            }
        }
        assert!(next >= 2, "expected at least two append ops, saw {next}");

        let program = Box::leak(Box::new(program));
        let mut vm = Vm::new(program);
        vm.jit_enabled = false;
        vm.run().expect("malformed append sequence stays safe");
        let slot = vm.global_slot_of_name("result").expect("result global");
        let value = vm.globals[slot as usize];
        let HeapObj::Object(map) = vm.heap.get(value.heap_index()) else {
            panic!("result was not a plain object")
        };
        map.verify_shape().expect("malformed sequence shape");
        (map.keys_iter().cloned().collect(), map.vals_slice().to_vec())
    }

    #[test]
    fn malformed_duplicate_and_oversize_plans_fail_before_allocation_in_both_tiers() {
        for keys in [vec!["a".into(), "a".into()], vec!["x".into(); 257]] {
            let program = malformed_program(keys);
            let mut interpreter = Vm::new(program);
            let err = interpreter.run().expect_err("invalid interpreter plan");
            assert!(err.0.contains("invalid static key plan"), "got {err:?}");

            let mut native = Vm::new(program);
            let before = native.heap.len();
            let ptr = &mut native as *mut Vm as *mut core::ffi::c_void;
            assert_eq!(
                jit_new_planned_object(ptr, 0),
                crate::codegen::SELF_CALL_DEOPT
            );
            assert_eq!(native.heap.len(), before, "invalid helper plan allocated");
        }
    }

    #[test]
    fn malformed_plan_index_is_an_interpreter_error_not_an_index_panic() {
        let source = format!("var result={WIDE_LITERAL};");
        let ast = crate::front::parse_script(&source).expect("source parses");
        let mut program = crate::compile::compile_program(&ast, &source).expect("source compiles");
        let allocation = program.functions[0]
            .code
            .iter_mut()
            .find(|instr| matches!(instr, Instr::NewPlannedObject { .. }))
            .expect("planned allocation op");
        let Instr::NewPlannedObject { plan, .. } = allocation else {
            unreachable!()
        };
        *plan = u16::MAX;
        let program = Box::leak(Box::new(program));
        let mut vm = Vm::new(program);
        let err = vm.run().expect_err("invalid plan index must fail closed");
        assert!(err.0.contains("invalid static key plan"), "got {err:?}");
    }

    #[test]
    fn malformed_append_name_is_an_interpreter_error_not_an_index_panic() {
        let source = format!("var result={WIDE_LITERAL};");
        let ast = crate::front::parse_script(&source).expect("source parses");
        let mut program = crate::compile::compile_program(&ast, &source).expect("source compiles");
        let append = program.functions[0]
            .code
            .iter_mut()
            .find(|instr| matches!(instr, Instr::AppendDataProp { .. }))
            .expect("append op");
        let Instr::AppendDataProp { name, .. } = append else {
            unreachable!()
        };
        *name = u32::MAX;
        let program = Box::leak(Box::new(program));
        let mut vm = Vm::new(program);
        let err = vm.run().expect_err("invalid name must fail closed");
        assert!(
            err.0.contains("invalid static property name"),
            "got {err:?}"
        );
    }

    /// The one-step lowering's own malformed-bytecode defenses: an invalid
    /// plan index, a count that disagrees with the authoritative plan, and a
    /// register block escaping the u16 window all fail closed as
    /// InternalErrors before any allocation.
    #[test]
    fn malformed_finalize_object_fails_closed_before_allocation() {
        for patch in [0u8, 1, 2] {
            let source = "var result={a:1,b:2};";
            let ast = crate::front::parse_script(source).expect("source parses");
            let mut program =
                crate::compile::compile_main_program(&ast, source).expect("source compiles");
            let finalize = program.functions[0]
                .code
                .iter_mut()
                .find(|instr| matches!(instr, Instr::FinalizeObject { .. }))
                .expect("one-step literal op");
            let Instr::FinalizeObject {
                plan,
                val_base,
                count,
                ..
            } = finalize
            else {
                unreachable!()
            };
            match patch {
                0 => *plan = u16::MAX,
                1 => *count = 7,
                _ => *val_base = u16::MAX,
            }
            let program = Box::leak(Box::new(program));
            let mut vm = Vm::new(program);
            let err = vm.run().expect_err("malformed finalize must fail closed");
            assert!(err.0.contains("invalid static key plan"), "got {err:?}");
            // The failed program's global must never observe a partial object:
            // validation precedes allocation in the interpreter arm.
            let slot = vm.global_slot_of_name("result").expect("result global");
            assert_eq!(vm.globals[slot as usize], Value::UNDEFINED);
        }
    }

    #[test]
    fn duplicate_and_reordered_planned_bytecode_never_create_duplicate_slots() {
        // Duplicate first key: the second append overwrites in place, then the
        // untouched tail materializes through the owned path.
        let (keys, vals) = malformed_append_result(["a", "a"]);
        assert_eq!(keys.len(), 16, "one duplicate collapsed: {keys:?}");
        assert_eq!(keys[0], "a");
        assert_eq!(keys[1], "f2");
        assert_eq!(vals[0], Value::int(2));

        // Reordered prefix: both keys land once, in the malformed order.
        let (keys, vals) = malformed_append_result(["b", "a"]);
        assert_eq!(keys.len(), 17, "no key may be lost or duplicated: {keys:?}");
        assert_eq!(
            &keys[..3],
            ["b".to_string(), "a".to_string(), "f2".to_string()]
        );
        assert_eq!(&vals[..2], [Value::int(1), Value::int(2)]);
    }

    #[test]
    fn native_planned_append_duplicate_deopts_and_reorder_materializes_safely() {
        let mut vm = vm("function planned(v) { return { a:v, b:v }; } var ready=true;");
        let (func_id, plan) = planned_site(&vm, "planned");
        let a = packed_name(&vm, func_id, "a");
        let b = packed_name(&vm, func_id, "b");
        let vm_ptr = &mut vm as *mut Vm as *mut core::ffi::c_void;
        let alloc = ((func_id as u64) << 32) | plan as u64;

        let duplicate_bits = jit_new_planned_object(vm_ptr, alloc);
        assert_ne!(duplicate_bits, crate::codegen::SELF_CALL_DEOPT);
        assert_eq!(
            jit_append_data_prop(vm_ptr, duplicate_bits, a, Value::int(1).bits()),
            0
        );
        assert_eq!(
            jit_append_data_prop(vm_ptr, duplicate_bits, a, Value::int(9).bits()),
            crate::codegen::SELF_CALL_DEOPT,
            "a duplicate must decline before its barrier/commit"
        );
        let duplicate_idx = Value::from_bits(duplicate_bits).heap_index();
        let HeapObj::Object(map) = vm.heap.get(duplicate_idx) else {
            panic!("planned helper did not allocate an object")
        };
        assert_eq!(map.keys_iter().cloned().collect::<Vec<_>>(), ["a".to_string()]);
        assert_eq!(map.vals_slice(), &[Value::int(1)]);

        // Exact-IP interpreter replay owns malformed duplicate semantics.
        vm.heap.write_barrier_val(duplicate_idx, Value::int(9));
        let HeapObj::Object(map) = vm.heap.get_mut(duplicate_idx) else {
            unreachable!()
        };
        map.push_static_data("a", Value::int(9));
        assert_eq!(map.keys_iter().cloned().collect::<Vec<_>>(), ["a".to_string()]);
        assert_eq!(map.vals_slice(), &[Value::int(9)]);

        let reordered_bits = jit_new_planned_object(vm_ptr, alloc);
        assert_ne!(reordered_bits, crate::codegen::SELF_CALL_DEOPT);
        assert_eq!(
            jit_append_data_prop(vm_ptr, reordered_bits, b, Value::int(2).bits()),
            0,
            "an absent out-of-order key materializes through push_static_data"
        );
        assert_eq!(
            jit_append_data_prop(vm_ptr, reordered_bits, a, Value::int(1).bits()),
            0
        );
        assert_eq!(
            jit_append_data_prop(vm_ptr, reordered_bits, b, Value::int(7).bits()),
            crate::codegen::SELF_CALL_DEOPT
        );
        let reordered_idx = Value::from_bits(reordered_bits).heap_index();
        vm.heap.write_barrier_val(reordered_idx, Value::int(7));
        let HeapObj::Object(map) = vm.heap.get_mut(reordered_idx) else {
            unreachable!()
        };
        map.push_static_data("b", Value::int(7));
        assert_eq!(map.keys_iter().cloned().collect::<Vec<_>>(), ["b".to_string(), "a".to_string()]);
        assert_eq!(map.vals_slice(), &[Value::int(7), Value::int(1)]);
        map.verify_shape().expect("native malformed append shape");
    }

    #[test]
    fn planned_allocation_validates_ids_survives_gc_and_appends_exact_keys() {
        let mut vm = vm("function planned(v) { return { a:v, 1:v, tail:v }; } var ready=true;");
        let (func_id, plan) = planned_site(&vm, "planned");
        let vm_ptr = &mut vm as *mut Vm as *mut core::ffi::c_void;
        let before = vm.heap.len();
        assert_eq!(
            jit_new_planned_object(vm_ptr, (u32::MAX as u64) << 32),
            crate::codegen::SELF_CALL_DEOPT
        );
        assert_eq!(
            jit_new_planned_object(vm_ptr, ((func_id as u64) << 32) | u16::MAX as u64),
            crate::codegen::SELF_CALL_DEOPT
        );
        assert_eq!(vm.heap.len(), before, "invalid plan ids are pure declines");

        vm.gc_stress = true;
        vm.heap.set_jit_slow_flag(crate::heap::JIT_SLOW_GC_STRESS, true);
        let bits = jit_new_planned_object(vm_ptr, ((func_id as u64) << 32) | plan as u64);
        assert_ne!(bits, crate::codegen::SELF_CALL_DEOPT);
        let object = Value::from_bits(bits);
        for (key, value) in [("a", 11), ("1", 12), ("tail", 13)] {
            let name = vm
                .func(func_id as usize)
                .string_constants
                .iter()
                .position(|candidate| candidate == key)
                .expect("planned key has a matching name constant") as u32;
            let packed_name = ((func_id as u64) << 32) | name as u64;
            assert_eq!(
                jit_append_data_prop(vm_ptr, bits, packed_name, Value::int(value).bits()),
                0
            );
        }
        let HeapObj::Object(map) = vm.heap.get(object.heap_index()) else {
            panic!("planned helper did not allocate a plain object")
        };
        assert_eq!(
            map.keys_iter().cloned().collect::<Vec<_>>(),
            ["a".to_string(), "1".to_string(), "tail".to_string()]
        );
        assert_eq!(map.element_pos(1), Some(1));
        map.verify_shape().expect("JIT planned append shape");
    }

    #[test]
    fn helper_builds_exact_plain_object_and_declines_before_bad_appends() {
        let mut vm = vm("function literal(v) { return { boundedKey: v }; }");
        let vm_ptr = &mut vm as *mut Vm as *mut core::ffi::c_void;
        let object_bits = jit_new_object(vm_ptr, 2);
        assert_ne!(object_bits, crate::codegen::SELF_CALL_DEOPT);
        let object = Value::from_bits(object_bits);
        assert!(matches!(
            vm.heap.get(object.heap_index()),
            HeapObj::Object(_)
        ));

        let (func_id, name) = named_slot(&vm, "boundedKey");
        let packed = ((func_id as u64) << 32) | name as u64;
        assert_eq!(
            jit_append_data_prop(vm_ptr, object_bits, packed, Value::int(37).bits()),
            0
        );
        let HeapObj::Object(map) = vm.heap.get(object.heap_index()) else {
            unreachable!()
        };
        assert_eq!(map.live_len(), 1);
        assert_eq!(map.key_at(0), "boundedKey");
        assert_eq!(map.val_at(0), Value::int(37));

        let before = map.live_len();
        let bad_name = ((func_id as u64) << 32) | u32::MAX as u64;
        assert_eq!(
            jit_append_data_prop(vm_ptr, object_bits, bad_name, Value::int(9).bits()),
            crate::codegen::SELF_CALL_DEOPT
        );
        let HeapObj::Object(map) = vm.heap.get(object.heap_index()) else {
            unreachable!()
        };
        assert_eq!(map.live_len(), before, "a declined append must be a pure prefix");
    }

    #[test]
    fn allocation_hint_is_bounded_before_heap_mutation() {
        let mut vm = vm("function literal(v) { return { x: v }; }");
        let before = vm.heap.len();
        let vm_ptr = &mut vm as *mut Vm as *mut core::ffi::c_void;
        assert_eq!(
            jit_new_object(vm_ptr, u32::MAX),
            crate::codegen::SELF_CALL_DEOPT
        );
        assert_eq!(vm.heap.len(), before);
    }

    #[test]
    fn fixed_array_validates_window_and_preserves_values() {
        let mut vm = vm("function probe() { return 0; }");
        vm.regs = vec![
            Value::UNDEFINED,
            Value::int(11),
            Value::TRUE,
            Value::int(99),
        ]
        .into();
        let vm_ptr = &mut vm as *mut Vm as *mut core::ffi::c_void;
        let regs = vm.regs.as_ptr() as *const u64;
        let packed = (4u64 << 32) | (1u64 << 16) | 2;
        let bits = jit_new_array(vm_ptr, regs, packed);
        let array = Value::from_bits(bits);
        let HeapObj::Array(items) = vm.heap.get(array.heap_index()) else {
            panic!("helper did not allocate an array")
        };
        assert_eq!(items, &[Value::int(11), Value::TRUE]);

        let before = vm.heap.len();
        let bad_range = (4u64 << 32) | (3u64 << 16) | 2;
        assert_eq!(
            jit_new_array(vm_ptr, regs, bad_range),
            crate::codegen::SELF_CALL_DEOPT
        );
        assert_eq!(vm.heap.len(), before);
    }

    #[test]
    fn int_string_is_exact_interned_bounded_and_pure_on_decline() {
        let mut vm = vm("function probe() { return 0; }");
        let string_callee =
            Value::heap(vm.global_fn_intrinsics[crate::bytecode::GlobalFn::String.index()]).bits();
        let vm_ptr = &mut vm as *mut Vm as *mut core::ffi::c_void;

        for (n, expected) in [(0, "0"), (9, "9"), (10, "10"), (63, "63"), (99, "99")] {
            let value =
                Value::from_bits(jit_int_string(vm_ptr, Value::int(n).bits(), string_callee));
            assert_eq!(vm.display(value), expected);
            let expected_slot = if n < 10 {
                (b'0' as i32 + n) as u32
            } else {
                crate::heap::INTERN_PAD2_START + n as u32
            };
            assert_eq!(value.heap_index(), expected_slot);
        }

        vm.gc_stress = true;
        vm.heap.set_jit_slow_flag(crate::heap::JIT_SLOW_GC_STRESS, true);
        for (n, expected) in [
            (-1, "-1"),
            (100, "100"),
            (i32::MIN, "-2147483648"),
            (i32::MAX, "2147483647"),
        ] {
            let value =
                Value::from_bits(jit_int_string(vm_ptr, Value::int(n).bits(), string_callee));
            assert_eq!(vm.display(value), expected);
        }

        let before = vm.heap.len();
        assert_eq!(
            jit_int_string(vm_ptr, Value::TRUE.bits(), string_callee),
            crate::codegen::SELF_CALL_DEOPT
        );
        assert_eq!(
            jit_int_string(vm_ptr, Value::int(1).bits(), Value::UNDEFINED.bits()),
            crate::codegen::SELF_CALL_DEOPT,
            "a replaced/non-callable String callee must decline"
        );
        assert_eq!(
            vm.heap.len(),
            before,
            "guard decline must be allocation-free"
        );
    }

    #[test]
    fn loose_null_subset_includes_undefined_and_htmldda_only() {
        let mut vm = vm("var ready = true;");
        let vm_ptr = &mut vm as *mut Vm as *mut core::ffi::c_void;
        let eq = |a: Value, b: Value| jit_loose_null_eq(vm_ptr, a.bits(), b.bits());
        assert_eq!(eq(Value::NULL, Value::UNDEFINED), Value::TRUE.bits());
        assert_eq!(eq(Value::NULL, Value::int(0)), Value::FALSE.bits());
        assert_eq!(
            eq(Value::int(0), Value::int(0)),
            crate::codegen::SELF_CALL_DEOPT
        );
        let htmldda = Value::heap(vm.htmldda_idx);
        assert_ne!(vm.htmldda_idx, u32::MAX);
        assert!(vm.is_htmldda.contains(&vm.htmldda_idx));
        assert_eq!(eq(htmldda, Value::NULL), Value::TRUE.bits());
    }
}
