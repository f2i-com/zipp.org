#![allow(unused_imports)]
use super::*;
use crate::bytecode::{Instr, Program, UpvalSource};
use crate::heap::{
    AsyncGenState, AsyncStateData, ClassData, GenState, Handler, Heap, HeapObj, ObjMap,
    PromiseState, PropAttr, ReactionPair, Reactions,
};
use crate::value::Value;

/// High bit of a heap index marks a "string constant pending interning" slot
/// in a `LoadConst` Value (see `resolve_const`). Real heap indices never set
/// this bit (the heap would need 2^31 objects).
pub const STRING_CONST_BIT: u32 = 0x8000_0000;

/// Per-function: which global slot the function's name binds to, if any. The
/// compiler stores it in `param_count`'s sibling — but to keep `FuncProto`
/// simple we encode it via a convention: a function whose name is hoisted to a
/// global has that slot recorded in a side table. For v1 the compiler sets it
/// through `FuncProto`-adjacent metadata; we read it here.
pub(crate) fn function_global_slot(f: &crate::bytecode::FuncProto) -> Option<u32> {
    f.name_global
}

/// Maximum native self-recursion depth before the JIT self-call helper deopts
/// to the interpreter (which continues on its EXPLICIT frame stack and enforces
/// MAX_FRAMES → catchable RangeError). This MUST stay well below what the native
/// Rust stack can hold, because each native self-call nests
/// `jit_self_call → JitFn::run → call helper → jit_self_call_impl → JitFn::run`
/// on the OS stack. 256 levels is safe on a default stack; deeper legal recursion
/// transparently continues on the interpreter (correct, just not JIT-accelerated
/// past the limit), and runaway recursion deopts → interpreter → RangeError,
/// never a segfault. `jit_self_recurse_max` is what applies.
#[cfg(jit_native)]
pub(crate) const JIT_SELF_RECURSE_MAX: u32 = 256;

/// The limit of a VM made on this thread now, which the compiled guard holds
/// as a constant. A host that has declared its stack (`set_native_stack_bytes`)
/// has four such calls for each level of any other kind: one takes about 100
/// bytes, and the level it is counted against has 64 KiB.
#[cfg(jit_native)]
pub(crate) fn jit_self_recurse_max() -> u32 {
    match native_call_cap() {
        JIT_CALL_CAP_DEFAULT => JIT_SELF_RECURSE_MAX,
        cap => JIT_SELF_RECURSE_MAX.max(4 * cap),
    }
}

/// Byte offset of `jit_recurse_depth` within `Vm`, for the JIT's inline
/// native→native self-call: the compiled code reads/bumps the counter directly
/// through the `vm` pointer (rdi) rather than crossing into Rust per recursive
/// call. Computed at compile time (verified to match the live field address
/// during bring-up).
#[cfg(jit_native)]
pub(crate) const JIT_RECURSE_DEPTH_OFFSET: usize =
    core::mem::offset_of!(Vm<'static>, jit_recurse_depth);

/// Catch a Rust unwind before it crosses the native JIT ABI, but never turn it
/// into the interpreter's replay sentinel. Callers use this boundary only once
/// an implementation may allocate, mutate VM/JS state, or run user code. A
/// legitimate pre-effect decline is an ordinary `Ok(SELF_CALL_DEOPT)` return
/// from the closure and therefore remains unchanged.
#[cfg(jit_native)]
#[inline(always)]
pub(crate) fn catch_effectful_jit_u64<F>(effectful: F) -> u64
where
    F: FnOnce() -> u64,
{
    // Zero-cost unwind guard: on the normal non-panicking path `AbortOnUnwind`
    // is a ZST forgotten with zero instructions (eliminating `catch_unwind`'s
    // `__rust_try` indirect call and Windows SEH `_NLG_Return2` setup across
    // all 41 effectful JIT helpers), while any panic still aborts fail-stop
    // before crossing the JIT ABI.
    struct AbortOnUnwind;
    impl Drop for AbortOnUnwind {
        #[cold]
        #[inline(never)]
        fn drop(&mut self) {
            std::process::abort();
        }
    }
    let guard = AbortOnUnwind;
    let bits = effectful();
    core::mem::forget(guard);
    bits
}

#[cfg(all(test, jit_native))]
mod effectful_panic_boundary_tests {
    use super::catch_effectful_jit_u64;

    const CHILD_ENV: &str = "ZIPP_TEST_EFFECTFUL_JIT_PANIC_CHILD";
    const MARKER_ENV: &str = "ZIPP_TEST_EFFECTFUL_JIT_PANIC_MARKER";

    /// Child half: persist a host-observable effect, then unwind. Returning from
    /// the boundary would overwrite it with `replay`; the correct fail-stop path
    /// terminates the process while the durable `effect` marker remains.
    #[test]
    fn effectful_boundary_abort_child() {
        if crate::env_var_os(CHILD_ENV).is_none() {
            return;
        }
        let marker = std::path::PathBuf::from(
            crate::env_var_os(MARKER_ENV).expect("parent supplies the marker path"),
        );
        let _ = catch_effectful_jit_u64(|| {
            std::fs::write(&marker, b"effect").expect("persist pre-panic effect");
            panic!("effectful JIT boundary test panic");
        });
        std::fs::write(&marker, b"replay").expect("record an unsafe replay return");
    }

    #[test]
    fn effectful_boundary_aborts_after_observable_effect() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let marker = std::env::temp_dir().join(format!(
            "zipp-effectful-jit-panic-{}-{nonce}.marker",
            std::process::id()
        ));
        assert!(!marker.exists(), "unique marker path unexpectedly exists");

        let exe = std::env::current_exe().expect("unit-test binary path");
        let out = std::process::Command::new(exe)
            .args(["effectful_boundary_abort_child", "--nocapture"])
            .env(CHILD_ENV, "1")
            .env(MARKER_ENV, &marker)
            .output()
            .expect("spawn effectful panic child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let marker_bytes = std::fs::read(&marker);
        let _ = std::fs::remove_file(&marker);

        assert!(
            !out.status.success(),
            "effectful panic returned to native replay:\n{stdout}\n{stderr}"
        );
        assert!(
            stderr.contains("effectful JIT boundary test panic"),
            "child failed before the injected unwind:\n{stdout}\n{stderr}"
        );
        assert_eq!(
            marker_bytes.expect("child must persist the pre-panic effect"),
            b"effect",
            "caught unwind returned past an observable effect"
        );
    }

    #[test]
    fn effectful_boundary_preserves_normal_deopt_return() {
        assert_eq!(
            catch_effectful_jit_u64(|| crate::codegen::SELF_CALL_DEOPT),
            crate::codegen::SELF_CALL_DEOPT
        );
    }
}

/// Win64 helper for the slow/finish path of the JIT's inline native→native
/// self-call (see `jit_self_call_at_impl`). The native fast path tracks register
/// windows by raw pointer, so it passes its window base EXPLICITLY in
/// `caller_base_ptr` (the native `rbx`). `packed` carries `func_id` in the low 24
/// bits and `argc` in the high 8. Returns the result bits or `SELF_CALL_DEOPT`
/// (the activation threw — `pending_throw` is set, the native chain unwinds, and
/// the top-level interpreter re-raises it). ABI: rcx=vm, rdx=caller_base_ptr,
/// r8=args_ptr, r9=packed.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `caller_base_ptr` is the caller's window base
/// within `vm.regs`; `args` points to `argc` valid `Value` bits.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_self_call_at(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    args: *const u64,
    packed: u32,
) -> u64 {
    let func_id = packed & 0x00FF_FFFF;
    let argc = (packed >> 24) as usize;
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_self_call_at_impl(func_id, caller_base_ptr, args, argc)
    })
}

/// Depth cap for native-region → JS calls (`jit_call_method_ic` / `jit_call_ic`).
/// Each level nests `try_run_osr → native region → helper → run_loop` on the
/// Rust stack (unlike ordinary interpreter calls, which are flat frames), so
/// recursion THROUGH region call sites must be bounded well below what the OS
/// stack holds. Past the cap the helper deopts: the interpreter executes the
/// call as a flat frame (correct, just not region-accelerated at that depth).
/// The most any host can ask for, which sizes the activation root stack; what
/// a run gets is [`native_call_cap`].
#[cfg(jit_native)]
pub(crate) const JIT_REGION_CALL_MAX: u32 = 2048;

/// The cap with no word from the host: each level is a few KB, so a thread's
/// default stack holds it. Plain recursion in the interpreter is flat frames
/// and needs no stack of its own, so a smaller host must not crash for it.
#[cfg(jit_native)]
const JIT_CALL_CAP_DEFAULT: u32 = 64;

/// What one level of native calls may take of a stack the host has declared.
#[cfg(jit_native)]
const JIT_STACK_PER_CALL: usize = 64 * 1024;

// A stack is a thread's: an agent's worker declares its own, whatever the
// thread that started it declared.
#[cfg(jit_native)]
thread_local! {
    static JIT_CALL_CAP: std::cell::Cell<u32> = const { std::cell::Cell::new(JIT_CALL_CAP_DEFAULT) };
}

/// This thread's stack holds at least `bytes`: compiled code in a VM made on it
/// may recurse that much deeper before it falls back to interpreted frames.
/// Recursion past 64 levels ran interpreted, whatever the program, without
/// this.
///
/// It also bounds native re-entry by the stack itself, on every target: a VM
/// made on this thread throws the catchable RangeError for a nested run loop,
/// a native callback entry or a meta-operation recursion edge once it would
/// start below [`declared_stack_floor`]. Without that, only the re-entry depth
/// caps applied, and a target whose levels are larger than `bytes / cap` (the
/// Arm build's run loop, nested 4096 deep by `staging/sm/extensions/
/// recursion.js`) overflowed the stack and aborted.
pub fn set_native_stack_bytes(bytes: usize) {
    #[cfg(jit_native)]
    {
        let cap = (bytes / JIT_STACK_PER_CALL).clamp(JIT_CALL_CAP_DEFAULT as usize, JIT_REGION_CALL_MAX as usize);
        JIT_CALL_CAP.with(|c| c.set(cap as u32));
    }
    // What stays unused below the floor: the last level's own frames, the
    // RangeError's construction, a collection and the handler that catches it,
    // none of which pass a check. An eighth of the stack, at least 1 MiB, and
    // at most half of it.
    let reserve = (bytes / 8).max(1 << 20).min(bytes / 2);
    let floor = if bytes == 0 { 0 } else { stack_addr().saturating_sub(bytes - reserve) };
    STACK_FLOOR.with(|f| f.set(floor));
}

// As the call cap: a stack is a thread's.
thread_local! {
    static STACK_FLOOR: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The stack floor declared on this thread (0: none, no stack check).
pub(crate) fn declared_stack_floor() -> usize {
    STACK_FLOOR.with(|f| f.get())
}

/// An address in the caller's stack frame, for the floor check. Stacks grow
/// down on every target the engine builds for (x86-64, AArch64, Armv7 and
/// WebAssembly's shadow stack).
#[inline(always)]
pub(crate) fn stack_addr() -> usize {
    let probe = 0u8;
    core::hint::black_box(&probe) as *const u8 as usize
}

/// Compile on this thread for a VM on one whose cap is `cap`: compiled code
/// holds the cap as a constant.
#[cfg(jit_native)]
pub(crate) fn set_native_call_cap(cap: u32) {
    JIT_CALL_CAP.with(|c| c.set(cap));
}

/// How deep native calls go in a VM made on this thread now.
#[cfg(jit_native)]
pub(crate) fn native_call_cap() -> u32 {
    JIT_CALL_CAP.with(|c| c.get())
}

/// Win64 helper for a generic `obj.m(args…)` (`CallMethod`) inside a compiled
/// OSR region. Consults the SAME per-site inline cache the interpreter uses
/// (`ic_call_method`, keyed by `(func_id, ip)`), frame-calls the resolved plain
/// user function to completion, and returns the result Value bits. Returns
/// `SELF_CALL_DEOPT` when nothing has happened yet (IC miss / megamorphic /
/// native callee / depth cap → the interpreter re-executes this op), or
/// `CALL_THREW` when the call ran and threw (`pending_throw` is set; the OSR
/// caller unwinds — the op must NOT re-execute). ABI: rcx=vm, rdx=caller window
/// base (the region's rbx), r8=(func_id<<32)|ip, r9=(name<<32)|(obj<<16)|arg_base,
/// 5th stack arg = argc.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `caller_base_ptr` is the running frame's window
/// base within `vm.regs` (whose buffer is pinned — `reserve_jit_regs`).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_call_method_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_call_impl(caller_base_ptr, packed_fip, packed_args, argc as u16, 1)
    })
}

/// Win64 helper for a compiled `array[index](args...)` (`CallMethodComputed`).
/// This is a PURE-PREFIX specialization: it accepts only a canonical numeric
/// index selecting a present, non-overridden own dense-Array element whose live
/// value is a plain Func/Closure. It then frame-calls that function with
/// `this = array`. Mapped arguments, holes, indexed descriptors/accessors,
/// inherited values, natives/bound/proxies and non-callables return
/// `SELF_CALL_DEOPT` before any observable action, so the interpreter safely
/// replays the complete lookup/call. `CALL_THREW` means the selected function
/// ran and threw and must not be replayed.
///
/// ABI: rcx=vm, rdx=caller window, r8=(func_id<<32)|ip,
/// r9=(obj_reg<<32)|(key_reg<<16)|arg_base, 5th stack arg=argc.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_call_method_computed_dense(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    argc: u32,
) -> u64 {
    let bits = catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_call_computed_dense_impl(
            caller_base_ptr,
            packed_fip,
            packed_args,
            argc as u16,
        )
    });
    computedcallstats::observe(bits != crate::codegen::SELF_CALL_DEOPT);
    bits
}

/// Read-only native-entry proof for one arm of the INTEGER dense computed-call
/// splice. `packed` is `(receiver_version << 32) | dense_index`; success returns
/// `(callee_version << 1) | 1`, while every miss returns zero. Encoding the
/// success bit separately keeps every `u32` heap version representable (there
/// is no sentinel value that can collide after counter wrap).
///
/// The helper runs only before the region has executed. It validates exact
/// receiver identity/version, an own present non-overridden dense element, and
/// the exact live plain Func/Closure bits. The emitted entry guard compares the
/// returned callee version too, covering GC slot reuse (ABA). It neither runs
/// user code nor allocates, so a miss can replay the region from its header.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_dense_computed_leaf_guard(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    packed: u64,
    callee_bits: u64,
) -> u64 {
    // Zero-cost unwind guard: on normal non-panicking paths no SEH frame setup
    // runs; any impossible invariant panic aborts fail-stop before crossing FFI.
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        let recv = Value::from_bits(recv_bits);
        if !recv.is_heap() {
            return 0;
        }
        let recv_idx = recv.heap_index();
        if recv_idx as usize >= vm.heap.len() {
            return 0;
        }
        let recv_ver = (packed >> 32) as u32;
        let index = packed as u32 as usize;
        if vm.heap.version_of(recv_idx) != recv_ver
            || vm.arguments_objs.contains_key(&recv_idx)
            || vm.array_elements_overlaid(recv_idx)
            || vm.array_index_override(recv_idx, index).is_some()
        {
            return 0;
        }
        let callee = match vm.heap.get(recv_idx) {
            HeapObj::Array(items) => match items.get(index).copied() {
                Some(v) if !v.is_hole() && v.bits() == callee_bits => v,
                _ => return 0,
            },
            _ => return 0,
        };
        if vm.ic_plain_fn(callee).is_none() {
            return 0;
        }
        ((vm.heap.version_of(callee.heap_index()) as u64) << 1) | 1
    })
}

/// Guarded direct captured `RegExp.prototype.exec` / `test` helper. The
/// emitter uses it only for those two static names and only while
/// `ZIPP_NO_RX_CALL_DIRECT` is absent. `op = 0` selects exec, `op = 1` test.
///
/// `SELF_CALL_DEOPT` means the shared pristine-method proof declined before an
/// observable operation, so generated code falls through to the unchanged
/// exact `jit_call_with_this_ic` path. A served call returns its Value bits; a JS throw
/// becomes `CALL_THREW` with `pending_throw` populated and must never be
/// re-executed. The implementation may allocate or run user code through input
/// ToString / `lastIndex.valueOf`, so callers perform the full post-call pinned
/// pointer and TypedArray-snapshot refetch.
///
/// ABI: rcx=vm, rdx=receiver bits, r8=input bits, r9d=op,
/// [rsp+32]=captured callee bits.
///
/// # Safety
/// `vm` is the live `Vm`; operands are raw Value bits from the running frame.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_call_direct(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    input_bits: u64,
    op: u32,
    callee_bits: u64,
) -> u64 {
    if op > 2 {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        let res = if op == 2 {
            vm.regexp_call_direct_exec_bool(
                Value::from_bits(callee_bits),
                Value::from_bits(recv_bits),
                Value::from_bits(input_bits),
            )
        } else {
            vm.regexp_call_direct(
                Value::from_bits(callee_bits),
                Value::from_bits(recv_bits),
                Value::from_bits(input_bits),
                op == 1,
                true,
            )
        };
        match res {
            Ok(Some(v)) => v.bits(),
            Ok(None) => crate::codegen::SELF_CALL_DEOPT,
            Err(t) => vm.jit_thrown_to_sentinel(t),
        }
    })
}

/// Guarded direct primitive-string `matchAll(RegExp)` / `replace(RegExp,
/// string or function)` captured-method helper. `op = 0` selects matchAll (one argument),
/// `op = 1` selects replace (two arguments).
///
/// `SELF_CALL_DEOPT` is a pure guard decline and generated code falls through
/// to the exact captured `jit_call_with_this_ic` site. Once the intrinsic is
/// entered, a JS throw is committed as `CALL_THREW` with `pending_throw` set;
/// it must never be replayed.  Both served operations allocate and may trigger
/// GC; the emitter performs the full pinned/TypedArray snapshot refetch.
///
/// ABI: rcx=vm, rdx=receiver bits, r8=&args[0], r9d=op,
/// [rsp+32]=captured callee bits.
///
/// # Safety
/// `vm` is the live `Vm`; `args` points into the running, pinned register
/// window and contains at least one Value for matchAll or two for replace.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_string_regexp_call_direct(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    args: *const u64,
    op: u32,
    callee_bits: u64,
) -> u64 {
    let method = match op {
        0 => crate::bytecode::RegExpMethod::MatchAll,
        1 => crate::bytecode::RegExpMethod::Replace,
        2 => crate::bytecode::RegExpMethod::Match,
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    if args.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        let arg0 = Value::from_bits(*args);
        let replacement = if op == 1 {
            Value::from_bits(*args.add(1))
        } else {
            Value::UNDEFINED
        };
        match vm.string_regexp_call_direct(
            Value::from_bits(callee_bits),
            Value::from_bits(recv_bits),
            arg0,
            replacement,
            method,
            true,
        ) {
            Ok(Some(v)) => v.bits(),
            Ok(None) => crate::codegen::SELF_CALL_DEOPT,
            Err(t) => vm.jit_thrown_to_sentinel(t),
        }
    })
}

/// Win64 helper for the Tier C CROSS-CALL fast path (B83): a compiled body's
/// `Call` site whose live callee is itself a Tier-C-compiled plain function is
/// dispatched native→native — no `ic_call` probe, no `setup_call` frame push,
/// no nested `run_loop` on the clean path (see `jit_cross_call_impl`). Returns
/// the result bits, `SELF_CALL_DEOPT` (not eligible — the emitted site falls
/// through to the unchanged `call_ic` helper), or `CALL_THREW`. ABI: rcx=vm,
/// rdx=caller window base (rbx), r8=&args[0] (the staged contiguous args),
/// r9=(caller_reg_count<<16)|argc, 5th stack arg = the callee's Value bits.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `caller_base_ptr` is the running frame's window
/// base within `vm.regs` (pinned buffer); `args` points to `argc` valid Values.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_cross_call(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    args: *const u64,
    packed: u64,
    callee_bits: u64,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_cross_call_impl::<false>(caller_base_ptr, args, packed, callee_bits, None)
    })
}

/// Exact rotating same-prototype lexical-arrow/two-argument cross call. The
/// emitted site packs `(expected_fid << 32) | (caller_regs << 16) |
/// callee_regs`; the const-specialized core still resolves the live closure and
/// live Tier-C entry before any effect.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_cross_call_same_proto2(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    args: *const u64,
    packed: u64,
    callee_bits: u64,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_cross_call_impl::<true>(caller_base_ptr, args, packed, callee_bits, None)
    })
}

/// Guarded intrinsic for the hot
/// `Object.prototype.hasOwnProperty.call(array, numeric_key)` shape.
///
/// Both property reads that lead to the call are proved pristine before the
/// array probe runs: the method receiver must be the native `hasOwnProperty`
/// function with no own `call` shadow and the effective prototype must be the
/// main `%Function.prototype%`, whose own `call` slot must still be the native
/// `%Function.prototype%.call`. Every miss returns `SELF_CALL_DEOPT` before
/// coercion, getters, proxy traps, or any other observable effect, so the
/// emitter can run the unchanged generic CallMethod path.
///
/// ABI: rcx=vm, rdx=callable bits, r8=thisArg bits, r9=key bits.
///
/// # Safety
/// `vm` is the live `Vm`; the remaining operands are raw Value bits from the
/// running frame's register file.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_has_own_call(
    vm: *mut core::ffi::c_void,
    callable_bits: u64,
    this_bits: u64,
    key_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let callable = Value::from_bits(callable_bits);
    if !callable.is_heap()
        || !matches!(
            vm.heap.get(callable.heap_index()),
            HeapObj::Native(id) if *id == native::PROTO_HAS_OWN
        )
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }

    let callable_idx = callable.heap_index();
    if vm
        .fn_props
        .get(&callable_idx)
        .is_some_and(|m| m.pos("call").is_some())
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if vm
        .proto_of
        .get(&callable_idx)
        .is_some_and(|&p| p != Value::heap(vm.fn_proto))
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }

    let pristine_call = match vm.heap.get(vm.fn_proto) {
        HeapObj::Object(m) => m.pos("call").is_some_and(|slot| {
            !m.attr_at(slot).accessor
                && m.val_at(slot).is_heap()
                && matches!(
                    vm.heap.get(m.val_at(slot).heap_index()),
                    HeapObj::Native(id) if *id == native::FN_CALL
                )
        }),
        _ => false,
    };
    if !pristine_call {
        return crate::codegen::SELF_CALL_DEOPT;
    }

    has_own_call_proven(vm, this_bits, key_bits)
}

/// `hasOwnProperty.call(this, key)` once the call is proved to be the
/// intrinsic's: an index key of an Array or ordinary object, else a flat
/// string key of an ordinary object, both read in place and neither running
/// user code or allocating. These are the native's own two fast answers
/// (`PROTO_HAS_OWN`), in its order; anything else (a rope or symbol key, a
/// primitive or exotic receiver, a key needing ToPropertyKey) declines with
/// `SELF_CALL_DEOPT` before any observable action, and the generic call runs
/// the native. The string half is the common spelling in library code
/// (`hasOwnProperty.call(attribs, name)`), which used to decline every time.
#[cfg(jit_native)]
#[inline]
fn has_own_call_proven(vm: &mut Vm, this_bits: u64, key_bits: u64) -> u64 {
    let (this, key) = (Value::from_bits(this_bits), Value::from_bits(key_bits));
    let answer = match vm.has_own_index_fast(this, key) {
        Some(answer) => Some(answer),
        None => vm.has_own_str_fast(this, key),
    };
    match answer {
        Some(answer) => {
            callstats::hasown_hit();
            Value::bool(answer).bits()
        }
        None => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Win64 entry to [`has_own_call_proven`] once `%Function.prototype%.call` and
/// `Object.prototype.hasOwnProperty` identity have already been proved inline
/// (by `emit_fn_call_dyn_stub` or D3 `MethodIntr::FnCall(2)`).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_has_own_call_proven(
    vm: *mut core::ffi::c_void,
    this_bits: u64,
    key_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    has_own_call_proven(vm, this_bits, key_bits)
}

/// Win64 helper for `s.indexOf(t)` inside a compiled region — a JIT INTRINSIC,
/// the same shape that already puts `charCodeAt` and `.length` at node parity
/// while every other string method pays ~47ns of call plumbing (jit_call_method_ic
/// -> jit_region_call_impl -> try_builtin_method -> dispatch_builtin_method ->
/// string_method) to reach ~5ns of actual work.
///
/// Handles an ASCII receiver and one well-formed string argument. Returns the Int Value bits of
/// the result; anything else returns the deopt sentinel and the region bails to
/// the interpreter at this ip, which runs the full method unchanged.
///
/// # Safety
/// `vm` is the live `Vm`; the operands are raw Value bits from the reg file.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_index_of(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    needle_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // B191: serve only while `indexOf` is still the boot intrinsic on
    // %String.prototype% — a shadow routes to the generic Get.
    if !vm.index_of_is_intrinsic() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let (r, n) = (Value::from_bits(recv_bits), Value::from_bits(needle_bits));
    if !r.is_heap() || !n.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // A rope receiver must be materialised before its bytes can be read.
    vm.heap.flatten(r.heap_index());
    match (vm.heap.get(r.heap_index()), vm.heap.get(n.heap_index())) {
        (HeapObj::Str(_), HeapObj::Str(_)) => vm
            .search_flat_strings(crate::vm::string_ops::Search::IndexOf, r.heap_index(), n.heap_index(), None)
            .map_or(crate::codegen::SELF_CALL_DEOPT, Value::bits),
        _ => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Win64 helper for `s.substring(a[, b])` / `s.slice(a[, b])` inside a compiled
/// region — the same JIT-intrinsic shape as `jit_str_index_of`. `mode & 1`
/// selects the two different clamping rules (`slice` counts a negative index
/// from the end and yields "" when start >= end; `substring` clamps negatives to
/// 0 and SWAPS a reversed pair); `mode & 2` means the end argument is absent and
/// therefore defaults to the receiver length.
///
/// Whole and empty ranges need only the string's UTF-16 length. In ASCII the
/// unit offsets of any other are its byte offsets; elsewhere they are sought.
/// An argument needing coercion declines to the interpreter.
///
/// # Safety
/// `vm` is the live `Vm`; the operands are raw Value bits from the reg file.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_substring(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    packed_args: u64,
    mode: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // `substring`/`slice` share this helper; mode bit 0 says which.
    if !vm.str_slice_is_intrinsic(mode & 1 != 0) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    str_substring_proven(vm, recv_bits, packed_args, mode)
}

/// [`jit_str_substring`] for a call whose callee is already known to be the
/// boot `String.prototype.slice` / `.substring`: a captured callee the
/// emitted code compared with those bits (`emit_captured_method_lane`), or
/// one `jit_captured_method` proved. Calling that function on the receiver is
/// the call, whatever the prototype holds by now, so the proof by name is
/// not asked again. A non-string receiver or an argument that could run
/// guest code still declines with nothing done.
///
/// # Safety
/// As [`jit_str_substring`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_substring_direct(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    packed_args: u64,
    mode: u64,
) -> u64 {
    // SAFETY: generated code passes its exclusive live VM pointer.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    str_substring_proven(vm, recv_bits, packed_args, mode)
}

/// The body of [`jit_str_substring`] past its proof.
#[cfg(jit_native)]
#[inline(always)]
fn str_substring_proven(vm: &mut Vm, recv_bits: u64, packed_args: u64, mode: u64) -> u64 {
    let r = Value::from_bits(recv_bits);
    if !r.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let a = Value::from_bits(unsafe { *(packed_args as *const u64) });
    // Only argc initialized slots exist in the register window.
    let b = if mode & 2 != 0 {
        Value::UNDEFINED
    } else {
        Value::from_bits(unsafe { *((packed_args as *const u64).add(1)) })
    };
    let Some(bounds) = str_slice_indices(a, b) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    // The loop's safe point, as in `jit_concat`: `"abc".substring(i)` in a
    // compiled loop that makes no call ran one collection in a million and a
    // half results. The receiver and arguments sit in the caller's register
    // window, which the collector traces, and the call sites re-derive r13
    // afterwards for the result's allocation; a collection moves nothing
    // else they hold.
    vm.maybe_gc();
    str_slice_result(vm, r.heap_index(), bounds, mode & 1 != 0, true)
}

/// Accept exact integral doubles as well as tagged integers. A multiplication
/// in the compiled memory path can produce either. Undefined end clamps to
/// the length, even for a negative start.
#[cfg(jit_native)]
#[inline]
fn str_slice_indices(a: Value, b: Value) -> Option<(i64, i64)> {
    let index = |v: Value, default: i64| {
        if v.is_int() {
            Some(v.as_int() as i64)
        } else if v == Value::UNDEFINED {
            Some(default)
        } else if v.is_number() {
            let d = v.as_f64();
            (d.fract() == 0.0 && d.abs() < 9.007_199_254_740_992e15).then_some(d as i64)
        } else {
            None
        }
    };
    Some((index(a, 0)?, index(b, i64::MAX)?))
}

/// All three lanes have already checked the callee and handled their GC policy.
/// Whole slices need no flattening or byte conversion. A result that is
/// already there is found here; making one is [`str_slice_made`]'s, out of
/// line, so that finding one saves no registers for it.
#[cfg(jit_native)]
#[inline(always)]
fn str_slice_result(
    vm: &mut Vm,
    idx: u32,
    (mut x, mut y): (i64, i64),
    is_slice: bool,
    flatten: bool,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    // A direct whole-string request needs only a brand check. The mirror
    // proves a nonempty flat string without touching the larger heap record.
    if x == 0 && y == i64::MAX && vm.heap.is_flat_str_mirror(idx as usize) {
        return Value::heap(idx).bits();
    }
    let (len, ascii) = match vm.heap.get(idx) {
        HeapObj::Str(s) => (s.units() as i64, s.is_ascii()),
        HeapObj::Cons { len, .. } => (*len as i64, false),
        _ => return SELF_CALL_DEOPT,
    };
    if is_slice {
        if x < 0 {
            x += len;
        }
        if y < 0 {
            y += len;
        }
    }
    x = x.clamp(0, len);
    y = y.clamp(0, len);
    if !is_slice && x > y {
        core::mem::swap(&mut x, &mut y);
    }
    if x >= y {
        return Value::heap(crate::heap::INTERN_EMPTY).bits();
    }
    if x == 0 && y == len {
        return Value::heap(idx).bits();
    }
    let range = x as usize..y as usize;
    if ascii {
        if let Some(held) = vm.heap.ascii_piece_held(idx, range.clone()) {
            return Value::heap(held).bits();
        }
    }
    str_slice_made(vm, idx, range, flatten)
}

/// The part `range` of the string in `idx`, in units, neither empty nor the
/// whole. A rope is flattened first, or left to the caller (`!flatten`).
#[cfg(jit_native)]
#[inline(never)]
fn str_slice_made(vm: &mut Vm, idx: u32, range: std::ops::Range<usize>, flatten: bool) -> u64 {
    if matches!(vm.heap.get(idx), HeapObj::Cons { .. }) {
        if !flatten {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        vm.heap.flatten(idx);
    }
    match vm.heap.get(idx) {
        HeapObj::Str(s) if s.is_ascii() => vm.ascii_slice_value(idx, range).bits(),
        HeapObj::Str(_) => vm.unit_slice_value(idx, range.start, range.end).bits(),
        _ => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Zero-GC D3 helper body for `str.slice(a[, b])` and `str.substring(a[, b])`.
/// Declines on GC demand, multi-realm execution, overridden methods and
/// partial slices of ropes. Never runs a collection.
#[cfg(jit_native)]
#[inline(always)]
fn d3_str_sub_impl(
    vm: &mut Vm,
    recv_bits: u64,
    arg0_bits: u64,
    arg1_bits: u64,
    is_slice: bool,
) -> u64 {
    if vm.heap.gc_requested() || vm.gc_stress || !vm.realm_global_objs.is_empty() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if !vm.str_slice_is_intrinsic(is_slice) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let r = Value::from_bits(recv_bits);
    if !r.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let Some(bounds) = str_slice_indices(Value::from_bits(arg0_bits), Value::from_bits(arg1_bits)) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    str_slice_result(vm, r.heap_index(), bounds, is_slice, false)
}

/// D3 zero-GC Win64 helper for `str.slice(a[, b])` (`arg1_bits = UNDEFINED` for 1-arg).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_d3_str_slice(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    arg0_bits: u64,
    arg1_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    d3_str_sub_impl(vm, recv_bits, arg0_bits, arg1_bits, true)
}

/// D3 zero-GC Win64 helper for `str.substring(a[, b])` (`arg1_bits = UNDEFINED` for 1-arg).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_d3_str_substring(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    arg0_bits: u64,
    arg1_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    d3_str_sub_impl(vm, recv_bits, arg0_bits, arg1_bits, false)
}

/// Win64 helper for the 1-argument Map/Set lookups — `m.get(k)`, `m.has(k)`,
/// `s.has(v)`. `op` selects: 0 = Map.get, 1 = Map.has, 2 = Set.has.
///
/// These exist to unblock COMPILATION, not just to be fast. map-set-heavy
/// compiled nothing at all: the call-mix gate declines a region whose calls
/// always fall back to the generic helper, so all eight of its loop regions were
/// rejected and the bench ran fully interpreted (JIT 890ms == interpreter 876ms).
/// A method only earns a place on the gate's whitelist once it has a dedicated
/// helper, which is what this is.
///
/// Lookup itself was already O(1) (`coll_find` builds a `CollIndex` past a
/// threshold); what this removes is the dispatch chain, exactly as for the
/// string intrinsics. Anything that is not the expected collection kind returns
/// the deopt sentinel and the interpreter runs the real method.
///
/// # Safety
/// `vm` is the live `Vm`; operands are raw Value bits from the reg file.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_coll_lookup(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    key_bits: u64,
    op: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let recv = Value::from_bits(recv_bits);
    if !recv.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let idx = recv.heap_index();
    match (vm.heap.get(idx), op) {
        (crate::heap::HeapObj::WeakMap { .. }, 0) => {
            if !vm.weak_collection_method_is_intrinsic(idx, "get", crate::vm::native::WM_GET) {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            let key = Value::from_bits(key_bits);
            if key.is_heap() && key.heap_index() as usize >= vm.heap.len() {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            return vm.weak_lookup_proven_fast(idx, key, 0);
        }
        (crate::heap::HeapObj::WeakMap { .. }, 1 | 3) => {
            if !vm.weak_collection_method_is_intrinsic(idx, "has", crate::vm::native::WM_HAS) {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            let key = Value::from_bits(key_bits);
            if key.is_heap() && key.heap_index() as usize >= vm.heap.len() {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            return vm.weak_lookup_proven_fast(idx, key, 1);
        }
        (crate::heap::HeapObj::WeakSet(_), 2 | 3) => {
            if !vm.weak_collection_method_is_intrinsic(idx, "has", crate::vm::native::WS_HAS) {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            let key = Value::from_bits(key_bits);
            if key.is_heap() && key.heap_index() as usize >= vm.heap.len() {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            return vm.weak_lookup_proven_fast(idx, key, 2);
        }
        (crate::heap::HeapObj::Map { .. }, 0) => {
            if !vm.collection_method_is_intrinsic_id(idx, 0, "get", 4)
                && !vm.collection_sub_method_is_intrinsic(idx, "get", 4)
            {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            return coll_lookup_proven(vm, idx, key_bits, 0);
        }
        (crate::heap::HeapObj::Map { .. }, 1 | 3) => {
            if !vm.collection_method_is_intrinsic_id(idx, 2, "has", 4)
                && !vm.collection_sub_method_is_intrinsic(idx, "has", 4)
            {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            return coll_lookup_proven(vm, idx, key_bits, 1);
        }
        (crate::heap::HeapObj::Set(_), 2 | 3) => {
            if !vm.collection_method_is_intrinsic_id(idx, 2, "has", 3)
                && !vm.collection_sub_method_is_intrinsic(idx, "has", 3)
            {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            return coll_lookup_proven(vm, idx, key_bits, 2);
        }
        _ => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// The Map/Set lookups compiled code calls once a captured callee's bits ARE
/// the boot intrinsic's (`Vm::coll_boot_bits`, compared inline by
/// `emit_captured_method_lane`): `callee.[[Call]](recv, [key])` for
/// %Map.prototype.get% (`op` 0), %Map.prototype.has% (1) or
/// %Set.prototype.has% (2). The bits are the whole proof of WHICH function
/// runs (the natives sit in pinned slots below the GC floor, as for the
/// `push`/`charCodeAt` lane), and running it needs only a receiver of its
/// brand: any other declines (`SELF_CALL_DEOPT`), so the generic call raises
/// the TypeError. What `recv.get` would resolve to now does not matter: the
/// call invokes the value captured before the arguments. Runs no user code.
///
/// # Safety
/// `vm` is the live `Vm`; operands are raw Value bits from the reg file.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_coll_lookup_direct(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    key_bits: u64,
    op: u64,
) -> u64 {
    let recv = Value::from_bits(recv_bits);
    if vm.is_null() || !recv.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: generated code passes its exclusive live VM pointer.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = recv.heap_index();
    if idx as usize >= vm.heap.len() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if op >= 3 {
        let key = Value::from_bits(key_bits);
        if key.is_heap() && key.heap_index() as usize >= vm.heap.len() {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        return match (vm.heap.get(idx), op) {
            // `size` (`emit_coll_size`), its key a constant.
            (HeapObj::Map { .. } | HeapObj::Set(_), 3) => {
                let ans = crate::vm::helpers_numeric::len_value(vm.coll_live_len(idx)).bits();
                if crate::vm::coll_lookup_memo_enabled() && idx < (1 << 30) {
                    coll_lookup_memo_put(vm, idx, 3, key_bits, 0, ans);
                }
                ans
            }
            (HeapObj::WeakMap { .. }, 3) => {
                // A fresh key cannot be in any weak collection. Avoid writing a
                // negative memo entry that an immediate set would invalidate.
                // Check the receiver brand above before returning a miss.
                if !key.is_heap() || !vm.heap.is_weak_key(key.heap_index()) {
                    return Value::UNDEFINED.bits();
                }
                let ans = vm.weak_lookup_proven_fast(idx, key, 0);
                if crate::vm::coll_lookup_memo_enabled()
                    && crate::vm::weakmap_get_memo_enabled()
                    && ans != Value::UNDEFINED.bits()
                    && idx < (1 << 30)
                    && vm.heap.hot_mirror_of(key.heap_index()).vals != 0
                {
                    coll_lookup_memo_put(vm, idx, 3, key_bits, 0, ans);
                }
                ans
            }
            (HeapObj::WeakMap { .. }, 4) => vm.weak_lookup_proven_fast(idx, key, 1),
            (HeapObj::WeakSet(_), 5) => vm.weak_lookup_proven_fast(idx, key, 2),
            _ => crate::codegen::SELF_CALL_DEOPT,
        };
    }
    // Skip populating the 4096-slot (128 KB) `coll_lookup_memo` for oversized
    // collections (> 8192 slots) whose bulk unique probes cannot fit in the
    // memo and would otherwise thrash cache lines and evict small hot sets.
    const COLL_LOOKUP_MEMO_MAX_ENTRIES: usize = 8192;
    let memo_ok = match (vm.heap.get(idx), op) {
        (HeapObj::Map { keys, .. }, 0 | 1) => keys.len() <= COLL_LOOKUP_MEMO_MAX_ENTRIES,
        (HeapObj::Set(items), 2) => items.len() <= COLL_LOOKUP_MEMO_MAX_ENTRIES,
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    let ans = coll_lookup_proven(vm, idx, key_bits, op);
    if crate::vm::coll_lookup_memo_enabled()
        && idx < (1 << 30)
        && (memo_ok || !crate::vm::coll_memo_size_cap_enabled())
    {
        let key = Value::from_bits(key_bits);
        if key.is_heap() {
            let kidx = key.heap_index();
            if let Some((key_a, key_b)) = vm.heap.packed_ascii_mirror(kidx) {
                coll_lookup_memo_put(vm, idx, op as u32, key_a, key_b, ans);
            } else if crate::vm::coll_memo_str_long_enabled()
                && (kidx as usize) < vm.heap.len()
                && matches!(vm.heap.get(kidx), HeapObj::Str(_))
            {
                // Freeze so `StrAppendInPlace` cannot mutate this slot in place;
                // GC slot reuse bumps `versions[kidx]` and major GC clears the memo.
                if let HeapObj::Str(s) = vm.heap.get_mut(kidx) {
                    s.freeze_shared();
                }
                let key_b = u64::from(vm.heap.version_of(kidx)) | (1u64 << 32);
                coll_lookup_memo_put(vm, idx, op as u32, key_bits, key_b, ans);
            } else if (kidx as usize) < vm.heap.len() && vm.heap.hot_mirror_of(kidx).vals != 0 {
                // `HeapObj::Object` uses pointer-identity SameValueZero (`key_bits`,
                // bit 63 = 0, disjoint from packed ASCII strings and `TAG_INT_HI`).
                // Skip caching negative misses (`undefined`/`false`) on object keys:
                // patterns like `if (!cache.get(el)) cache.set(el, ...)` or
                // `if (!seen.has(el)) seen.add(el)` immediately mutate the collection
                // (invalidating its version) and would otherwise evict hot string sets.
                let is_neg = if op == 0 {
                    ans == Value::UNDEFINED.bits()
                } else {
                    ans == Value::FALSE.bits()
                };
                if !is_neg {
                    coll_lookup_memo_put(vm, idx, op as u32, key_bits, 0, ans);
                }
            }
        } else if key.is_int() {
            coll_lookup_memo_put(vm, idx, op as u32, key_bits, 0, ans);
        }
    }
    ans
}

env_off_switch! {
    /// Route guarded WeakMap.set through the general weak collection helper.
    #[cfg(jit_native)]
    fn guarded_weakmap_set_enabled() = "ZIPP_NO_GUARDED_WEAKMAP_SET"
}

/// Both captured and live method calls arrive here after proving the WeakMap
/// receiver and its intrinsic. Ordinary object keys have a non-null vals mirror,
/// so avoid a cold heap object read. Symbols still need the registry check.
#[cfg(jit_native)]
#[inline(always)]
fn weakmap_set_checked(vm: &mut Vm, recv: Value, key_bits: u64, val_bits: u64) -> u64 {
    let key = Value::from_bits(key_bits);
    let val = Value::from_bits(val_bits);
    let hlen = vm.heap.len();
    if !key.is_heap()
        || key.heap_index() as usize >= hlen
        || (val.is_heap() && val.heap_index() as usize >= hlen)
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let khm = vm.heap.hot_mirror_of(key.heap_index());
    let key_ok = (khm.fid != crate::heap::FID_MIRROR_NONE && khm.fid != crate::heap::FID_MIRROR_STR)
        || khm.vals != 0
        || vm.can_be_held_weakly(key);
    if !key_ok {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    vm.weak_set_proven_fast(recv.heap_index(), recv, key, val)
}

/// [`jit_coll_lookup_direct`]'s twin for mutations compiled code calls
/// directly once the captured callee's bits equal the boot intrinsic:
/// 0 = Map.set, 2 = Set.add, 3 = Map.delete, 4 = Set.delete,
/// 5 = WeakMap.set, 6 = WeakMap.delete, 7 = WeakSet.add, 8 = WeakSet.delete.
/// None of these intrinsics can run user code; invalid weak keys decline
/// before mutating so the generic path raises the exact TypeError.
///
/// # Safety
/// `vm` is the live `Vm`; operands are raw Value bits from the reg file.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_coll_mutate_direct(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    key_bits: u64,
    val_bits: u64,
    op: u64,
) -> u64 {
    let recv = Value::from_bits(recv_bits);
    if vm.is_null() || !recv.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if op >= 5 {
        if op == 5 {
            let vm = unsafe { &mut *(vm as *mut Vm) };
            let idx = recv.heap_index();
            if idx as usize >= vm.heap.len()
                || !matches!(vm.heap.get(idx), HeapObj::WeakMap { .. })
            {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            return weakmap_set_checked(vm, recv, key_bits, val_bits);
        }
        let id = match op {
            6 => crate::vm::native::WM_DELETE,
            7 => crate::vm::native::WS_ADD,
            8 => crate::vm::native::WS_DELETE,
            _ => return crate::codegen::SELF_CALL_DEOPT,
        };
        return jit_weak_coll(vm, recv_bits, key_bits, val_bits, id);
    }
    // SAFETY: generated code passes its exclusive live VM pointer.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = recv.heap_index();
    if idx as usize >= vm.heap.len() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let branded = matches!(
        (vm.heap.get(idx), op),
        (HeapObj::Map { .. }, 0 | 3) | (HeapObj::Set(_), 2 | 4)
    );
    if !branded {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    coll_mutate_proven(vm, idx, key_bits, val_bits, op)
}

/// [`jit_coll_lookup`]'s lookup itself, for a caller that has already proved
/// the method is the intrinsic and the receiver `idx` the collection its `op`
/// names (a Map for 0 and 1, a Set for 2): `jit_coll_lookup` after its own
/// proof, and [`jit_captured_method`], whose captured callee IS the intrinsic,
/// which is all the call it stands for invokes. Runs no user code.
#[cfg(jit_native)]
#[inline]
fn coll_lookup_proven(vm: &mut Vm, idx: u32, key_bits: u64, op: u64) -> u64 {
    vm.coll_lookup_proven_fast(idx, Value::from_bits(key_bits), op)
}

/// Win64 helper for guarded `Map.prototype.set` / `clear` in Tier C.
/// `op`: 0 = set(key, value), 1 = clear().  Every live receiver/prototype/
/// descriptor check completes before mutation; an own shadow, custom or child
/// realm prototype, accessor, deletion, replacement, malformed Value, or wrong
/// arity route returns `SELF_CALL_DEOPT` so ordinary Get+Call runs exactly once.
///
/// The admitted intrinsics cannot invoke user code. Once a mutation
/// begins, an unwind is fail-stop to prevent replaying a committed write.
///
/// # Safety
/// `vm` is the live VM and the remaining arguments are raw Value bits supplied
/// by generated code.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_coll_mutate(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    key_bits: u64,
    val_bits: u64,
    op: u64,
) -> u64 {
    // op: 0 = Map.set(k, v), 1 = Map.clear(), 2 = Set.add(v),
    //     3 = Map.delete(k), 4 = Set.delete(v) (B183 widened the set/add/
    //     delete family — none of the five can invoke user code).
    if vm.is_null() || op > 4 {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let recv = Value::from_bits(recv_bits);
    if !recv.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: generated code passes its exclusive live VM pointer.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = recv.heap_index();
    if idx as usize >= vm.heap.len() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // A WeakMap / WeakSet receiver of the same call: see `jit_coll_lookup`.
    if let Some((id, name)) = match (vm.heap.get(idx), op) {
        (HeapObj::WeakMap { .. }, 0) => Some((crate::vm::native::WM_SET, "set")),
        (HeapObj::WeakMap { .. }, 3) => Some((crate::vm::native::WM_DELETE, "delete")),
        (HeapObj::WeakSet(_), 2) => Some((crate::vm::native::WS_ADD, "add")),
        (HeapObj::WeakSet(_), 4) => Some((crate::vm::native::WS_DELETE, "delete")),
        _ => None,
    } {
        if !vm.weak_collection_method_is_intrinsic(idx, name, id) {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        if id == crate::vm::native::WM_SET && guarded_weakmap_set_enabled() {
            return weakmap_set_checked(vm, recv, key_bits, val_bits);
        }
        return jit_weak_coll(vm as *mut Vm as *mut core::ffi::c_void, recv_bits, key_bits, val_bits, id);
    }
    // A site's `clear()` is op 1 whatever it is called on: the receiver says
    // whether it is a Map's or a Set's. A Set's went on to the general call
    // (the kind proof below declined it), three times the cost of the lane.
    let op = if op == 1 && matches!(vm.heap.get(idx), HeapObj::Set(_)) { COLL_MUTATE_SET_CLEAR } else { op };
    let (name, kind) = coll_mutate_name(op);
    let nid = match op {
        0 => 1usize, // set
        1 | COLL_MUTATE_SET_CLEAR => 5, // clear
        2 => 3,      // add
        3 | 4 => 4,  // delete
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    if !vm.collection_method_is_intrinsic_id(idx, nid, name, kind)
        && !vm.collection_sub_method_is_intrinsic(idx, name, kind)
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    coll_mutate_proven(vm, idx, key_bits, val_bits, op)
}

/// `Set.prototype.clear()` in [`coll_mutate_proven`]: no site passes it,
/// [`jit_coll_mutate`] makes it of a site's op 1 on a Set receiver.
#[cfg(jit_native)]
const COLL_MUTATE_SET_CLEAR: u64 = 5;

/// [`jit_coll_mutate`]'s method name and receiver kind for `op`.
#[cfg(jit_native)]
#[inline]
fn coll_mutate_name(op: u64) -> (&'static str, u8) {
    match op {
        0 => ("set", 4u8),
        1 => ("clear", 4),
        2 => ("add", 3),
        3 => ("delete", 4),
        COLL_MUTATE_SET_CLEAR => ("clear", 3),
        _ => ("delete", 3),
    }
}

env_off_switch! {
    /// Use the general method dispatcher for proven Map.set and Set.add.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    fn direct_coll_insert_enabled() = "ZIPP_NO_DIRECT_COLL_INSERT"
}

/// [`jit_coll_mutate`]'s mutation itself, for a caller that has already
/// proved the method is the intrinsic and the receiver `idx` the collection
/// `op` names (see [`coll_lookup_proven`]). Runs no user code.
#[cfg(jit_native)]
fn coll_mutate_proven(vm: &mut Vm, idx: u32, key_bits: u64, val_bits: u64, op: u64) -> u64 {
    let key = Value::from_bits(key_bits);
    let val = Value::from_bits(val_bits);
    if (key.is_heap() && key.heap_index() as usize >= vm.heap.len())
        || (val.is_heap() && val.heap_index() as usize >= vm.heap.len())
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    catch_effectful_jit_u64(|| {
        // The caller checked the receiver brand and intrinsic. Use the
        // same insertion and barrier code as map_method and set_method.
        #[cfg(not(feature = "safe-sandbox"))]
        if matches!(op, 0 | 2) && direct_coll_insert_enabled() {
            let key = normalize_zero(key);
            if op == 0 {
                vm.map_set_fast(idx, key, val);
            } else {
                vm.set_add_fast(idx, key);
            }
            return Value::heap(idx).bits();
        }
        let (name, kind) = coll_mutate_name(op);
        let args = [key, val];
        let args = match op {
            0 => &args[..2],
            1 | COLL_MUTATE_SET_CLEAR => &args[..0],
            _ => &args[..1],
        };
        let result = if kind == 4 {
            vm.map_method(idx, name, args)
        } else {
            vm.set_method(idx, name, args)
        };
        match result {
            Ok(Some(result)) => result.bits(),
            Ok(None) | Err(_) => std::process::abort(),
        }
    })
}

/// Selectors for [`jit_captured_method`]: the member name a split call's
/// callee was captured under, for the names whose fused `CallMethod` lowering
/// has a dedicated intrinsic helper. The receiver kind is read at run time, so
/// one selector covers `Map.prototype.has` and `Set.prototype.has`.
#[cfg(jit_native)]
pub(crate) mod captured_op {
    pub(crate) const GET: u32 = 0;
    pub(crate) const HAS: u32 = 1;
    pub(crate) const SET: u32 = 2;
    pub(crate) const ADD: u32 = 3;
    pub(crate) const DELETE: u32 = 4;
    pub(crate) const INDEX_OF: u32 = 5;
    pub(crate) const SUBSTRING: u32 = 6;
    pub(crate) const SLICE: u32 = 7;
    pub(crate) const CALL: u32 = 8;
    /// A String / Array method of `jit_str_method`'s lanes: the selector
    /// carries the String slot in bits 16-23 and the Array slot in 24-31
    /// (0xff for a kind the name is not served for).
    pub(crate) const LANE: u32 = 9;
    /// A DataView accessor of `jit_dv_method_call`'s lanes: the selector
    /// carries its `DV_PROTO_METHODS` entry in bits 16-23.
    pub(crate) const DV: u32 = 10;
    /// `String.prototype.match(re)` on a primitive string + pristine RegExp.
    pub(crate) const MATCH: u32 = 11;

    /// The selector for a `recv.name(args)` site of this arity, if any. (A
    /// zero-argument call such as `m.clear()` is always fused: it has no
    /// argument to order against the callee Get.)
    pub(crate) fn from_name(name: &str, argc: u16) -> Option<u32> {
        if let Some(slot) = crate::vm::typedarray::dataview_proto_slot(name).filter(|_| (1..=3).contains(&argc)) {
            return Some(DV | ((slot as u32) << 16));
        }
        Some(match (name, argc) {
            ("get", 1) => GET,
            ("has", 1) => HAS,
            ("set", 2) => SET,
            ("add", 1) => ADD,
            ("delete", 1) => DELETE,
            ("indexOf", 1) => INDEX_OF,
            ("substring", 1 | 2) => SUBSTRING,
            ("slice", 1 | 2) => SLICE,
            ("call", 2) => CALL,
            ("match", 1) => MATCH,
            _ => {
                let s = super::str_lane_memo(name, argc);
                let a = super::arr_lane_memo(name, argc);
                if s.is_none() && a.is_none() {
                    return None;
                }
                LANE | (u32::from(s.unwrap_or(0xff)) << 16) | (u32::from(a.unwrap_or(0xff)) << 24)
            }
        })
    }
}

/// Win64 helper for the spec-order lowering of a builtin member call —
/// `GetProp callee = recv.name; <args>; CallWithThis callee, recv` — whose
/// fused `CallMethod` form has a dedicated intrinsic helper (`jit_coll_lookup`,
/// `jit_coll_mutate`, `jit_str_index_of`, `jit_str_substring`,
/// `jit_has_own_call`). The captured form reached only the generic
/// `jit_call_with_this_ic` tail: `call_value` on a native callee, with the
/// builtin dispatch chain behind it, where the fused form ran one helper.
///
/// EvaluateCall invokes the CAPTURED Value, so identity is the proof: the
/// lane serves only when `callee_bits` is exactly what a Get of that name on
/// this receiver resolves to right now, proven to be the boot intrinsic
/// (`collection_intrinsic_bits`, `proto_intrinsic_bits`, `fn_call_apply_bits`).
/// Running that intrinsic's helper on the captured receiver is then
/// `callee.[[Call]](recv, args)`. An override installed before the capture, an
/// own shadow, an intrinsic of another name or realm, or an override installed
/// BY the arguments (captured intrinsic in hand, prototype slot changed) all
/// fail the comparison.
///
/// Every decline returns `SELF_CALL_DEOPT` before any observable action and
/// the emitted site falls through to the unchanged generic call — a pure
/// prefix, never a region deopt. `packed` is `(argc << 8) | selector`; `args`
/// points at the contiguous argument window.
///
/// # Safety
/// `vm` is the live `Vm`; `args` addresses `argc` initialized Values in the
/// running frame's pinned register window.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_captured_method(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    args: *const u64,
    callee_bits: u64,
    packed: u32,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    let op = packed & 0xFF;
    let argc = ((packed >> 8) & 0xFF) as usize;
    let recv = Value::from_bits(recv_bits);
    if vm.is_null() || args.is_null() || !recv.is_heap() {
        return SELF_CALL_DEOPT;
    }
    let idx = recv.heap_index();
    // SAFETY: `argc` initialized slots, read only when the arity admits them.
    let arg = |i: usize| unsafe { args.add(i).read_volatile() };
    // The identity proof borrows the VM exclusively; that borrow ends before
    // the dedicated helper re-derives its own from the raw pointer.
    enum Lane {
        Lookup(u64),
        Mutate(u64),
        Weak(u16),
        IndexOf,
        Substring(u64),
        HasOwnCall,
        /// `jit_str_method`'s String (`false`) or Array (`true`) half, by slot.
        Builtin(bool, u8),
        /// A DataView accessor, by its `DV_PROTO_METHODS` entry.
        DataView(u32),
        /// Pristine `String.prototype.match(re)`.
        StrMatch,
    }
    let lane = {
        // SAFETY: generated code passes its exclusive live VM pointer.
        let vm = unsafe { &mut *(vm as *mut Vm) };
        if idx as usize >= vm.heap.len() {
            return SELF_CALL_DEOPT;
        }
        match op {
            captured_op::GET
            | captured_op::HAS
            | captured_op::SET
            | captured_op::ADD
            | captured_op::DELETE => {
                let kind: u8 = match vm.heap.get(idx) {
                    HeapObj::Map { .. } => 4,
                    HeapObj::Set(_) => 3,
                    HeapObj::WeakMap { .. } => 6,
                    HeapObj::WeakSet(_) => 5,
                    _ => return SELF_CALL_DEOPT,
                };
                if kind >= 5 {
                    // A WeakMap / WeakSet. Its methods are natives with ids of
                    // their own, so the captured callee's id names the intrinsic
                    // outright (with no child realm, every native is the main
                    // realm's): calling it on the receiver is the call. A DOM
                    // binding reads its wrapper-to-node WeakMap on every property
                    // access, and this lane ran none of it: the generic call
                    // tail cost 35-40 ns a `get` where a Map's took a few.
                    let want = match (op, kind, argc) {
                        (captured_op::GET, 6, 1) => crate::vm::native::WM_GET,
                        (captured_op::HAS, 6, 1) => crate::vm::native::WM_HAS,
                        (captured_op::SET, 6, 2) => crate::vm::native::WM_SET,
                        (captured_op::DELETE, 6, 1) => crate::vm::native::WM_DELETE,
                        (captured_op::ADD, 5, 1) => crate::vm::native::WS_ADD,
                        (captured_op::HAS, 5, 1) => crate::vm::native::WS_HAS,
                        (captured_op::DELETE, 5, 1) => crate::vm::native::WS_DELETE,
                        _ => return SELF_CALL_DEOPT,
                    };
                    let callee = Value::from_bits(callee_bits);
                    if !vm.realm_global_objs.is_empty()
                        || !callee.is_heap()
                        || callee.heap_index() as usize >= vm.heap.len()
                        || !matches!(vm.heap.get(callee.heap_index()), HeapObj::Native(id) if *id == want)
                    {
                        return SELF_CALL_DEOPT;
                    }
                    Lane::Weak(want)
                } else {
                // The dedicated helpers' op numbering (see `jit_coll_lookup`
                // and `jit_coll_mutate`); a triple without one declines.
                let (name, lane) = match (op, kind, argc) {
                    (captured_op::GET, 4, 1) => ("get", Lane::Lookup(0)),
                    (captured_op::HAS, 4, 1) => ("has", Lane::Lookup(1)),
                    (captured_op::HAS, 3, 1) => ("has", Lane::Lookup(2)),
                    (captured_op::SET, 4, 2) => ("set", Lane::Mutate(0)),
                    (captured_op::ADD, 3, 1) => ("add", Lane::Mutate(2)),
                    (captured_op::DELETE, 4, 1) => ("delete", Lane::Mutate(3)),
                    (captured_op::DELETE, 3, 1) => ("delete", Lane::Mutate(4)),
                    _ => return SELF_CALL_DEOPT,
                };
                if vm.collection_intrinsic_bits(idx, name, kind) != Some(callee_bits) {
                    return SELF_CALL_DEOPT;
                }
                lane
                }
            }
            captured_op::INDEX_OF | captured_op::SLICE if matches!(vm.heap.get(idx), HeapObj::Array(_)) => {
                let name = if op == captured_op::INDEX_OF { "indexOf" } else { "slice" };
                let Some(memo) = arr_lane_memo(name, argc as u16) else {
                    return SELF_CALL_DEOPT;
                };
                if vm.proto_intrinsic_bits(name, true) != Some(callee_bits) {
                    return SELF_CALL_DEOPT;
                }
                Lane::Builtin(true, memo)
            }
            captured_op::LANE => {
                // The receiver's kind picks the slot; the captured callee must be
                // that kind's boot intrinsic of the name, which the half then
                // proves is what a Get on this receiver resolves to.
                let is_str = vm.heap.is_str_like(idx);
                let memo = ((packed >> if is_str { 16 } else { 24 }) & 0xFF) as u8;
                if is_str && memo == 0xff && (packed >> 24) as u8 == ARR_LANE_AT && argc == 1 && str_at_lane_enabled() {
                    if vm.proto_intrinsic_bits("at", false) != Some(callee_bits) {
                        return SELF_CALL_DEOPT;
                    }
                    return str_unit_string(vm as *mut Vm as *mut core::ffi::c_void, recv_bits, arg(0), true);
                }
                let name = if is_str { str_lane_name(memo) } else { arr_lane_name(memo) };
                let Some(name) = name else {
                    return SELF_CALL_DEOPT;
                };
                if vm.proto_intrinsic_bits(name, !is_str) != Some(callee_bits) {
                    return SELF_CALL_DEOPT;
                }
                Lane::Builtin(!is_str, memo)
            }
            captured_op::INDEX_OF | captured_op::SUBSTRING | captured_op::SLICE => {
                if !matches!(vm.heap.get(idx), HeapObj::Str(_) | HeapObj::Cons { .. }) {
                    return SELF_CALL_DEOPT;
                }
                let (name, lane) = match (op, argc) {
                    (captured_op::INDEX_OF, 1) => ("indexOf", Lane::IndexOf),
                    (captured_op::SUBSTRING, 1 | 2) => {
                        ("substring", Lane::Substring(((argc == 1) as u64) << 1))
                    }
                    (captured_op::SLICE, 1 | 2) => {
                        ("slice", Lane::Substring(1 | (((argc == 1) as u64) << 1)))
                    }
                    _ => return SELF_CALL_DEOPT,
                };
                if vm.proto_intrinsic_bits(name, false) != Some(callee_bits) {
                    return SELF_CALL_DEOPT;
                }
                lane
            }
            captured_op::CALL => {
                // The lane serves `hasOwnProperty.call(o, k)` and nothing else,
                // and every two-argument `f.call(a, b)` site is handed to it.
                // The receiver's kind is one load, so it is asked first: the
                // `%Function.prototype%.call` proof came before it and was
                // over half of what an ordinary `f.call(obj, x)` cost. The
                // callee in hand is `call` itself or it is not: what a Get
                // would find now does not matter to the call.
                if argc != 2
                    || !matches!(vm.heap.get(idx), HeapObj::Native(id) if *id == native::PROTO_HAS_OWN)
                    || callee_bits != vm.fn_call_native_bits
                    || !vm.realm_global_objs.is_empty()
                {
                    return SELF_CALL_DEOPT;
                }
                Lane::HasOwnCall
            }
            // `dv.setUint32(pos, v, le)` with its callee captured ahead of the
            // arguments: the captured value must be the boot accessor of that
            // entry, after which the accessor lane (which proves the view
            // pristine and declines before any observable action) is the call.
            captured_op::DV => {
                let slot = (packed >> 16) & 0xFF;
                if !matches!(vm.heap.get(idx), HeapObj::DataView { .. })
                    || vm.dataview_intrinsic_bits(slot as usize) != Some(callee_bits)
                {
                    return SELF_CALL_DEOPT;
                }
                Lane::DataView(slot)
            }
            captured_op::MATCH => {
                if argc != 1
                    || !matches!(vm.heap.get(idx), HeapObj::Str(_) | HeapObj::Cons { .. })
                    || vm.proto_intrinsic_bits("match", false) != Some(callee_bits)
                {
                    return SELF_CALL_DEOPT;
                }
                Lane::StrMatch
            }
            _ => return SELF_CALL_DEOPT,
        }
    };
    match lane {
        // The lane above proved the captured callee is the intrinsic for this
        // receiver's kind: the call runs it, so the dedicated helpers' own
        // re-proof of the same method (a second `collection_method_is_intrinsic`
        // with nothing run in between) is skipped.
        Lane::Lookup(o) => {
            // SAFETY: generated code passes its exclusive live VM pointer; the
            // proof's borrow has ended.
            let vm = unsafe { &mut *(vm as *mut Vm) };
            coll_lookup_proven(vm, idx, arg(0), o)
        }
        Lane::Mutate(o) => {
            // SAFETY: as above.
            let vm = unsafe { &mut *(vm as *mut Vm) };
            coll_mutate_proven(vm, idx, arg(0), if argc >= 2 { arg(1) } else { 0 }, o)
        }
        Lane::Weak(id) => jit_weak_coll(vm, recv_bits, arg(0), if argc >= 2 { arg(1) } else { 0 }, id),
        Lane::IndexOf => jit_str_index_of(vm, recv_bits, arg(0)),
        // The lane proved the captured callee is the intrinsic: its helper's
        // own proof of the same method by name is not asked again.
        Lane::Substring(mode) => jit_str_substring_direct(vm, recv_bits, args as u64, mode),
        Lane::HasOwnCall => {
            // SAFETY: as above. The captured callee is the boot
            // `%Function.prototype%.call` and the receiver `hasOwnProperty`.
            let vm = unsafe { &mut *(vm as *mut Vm) };
            has_own_call_proven(vm, arg(0), arg(1))
        }
        Lane::DataView(slot) => jit_dv_method_call(vm, recv_bits, args, slot | ((argc as u32) << 8)),
        Lane::StrMatch => jit_str_match_regex_proven(vm, recv_bits, arg(0)),
        Lane::Builtin(is_arr, memo) => {
            if argc > 4 {
                return SELF_CALL_DEOPT;
            }
            // Copied out before the VM is borrowed: the registers live in the VM.
            let mut buf = [Value::UNDEFINED; 4];
            for (k, slot) in buf.iter_mut().enumerate().take(argc) {
                *slot = Value::from_bits(arg(k));
            }
            // SAFETY: as above.
            let vm = unsafe { &mut *(vm as *mut Vm) };
            if !vm.realm_global_objs.is_empty() {
                return SELF_CALL_DEOPT;
            }
            if is_arr {
                arr_lane_call(vm, recv, memo, &buf[..argc])
            } else {
                // proto_intrinsic_bits already checked both the callee and the slot.
                str_lane_call(vm, recv, memo, &buf[..argc], true)
            }
        }
    }
}

/// The WeakMap / WeakSet arm of [`jit_captured_method`]: `weakmap_method` /
/// `weakset_method` on a receiver whose brand and captured callee the caller
/// proved. Only `set` / `add` can throw (a key that cannot be held weakly), so
/// that is checked before anything is written and declines to the generic
/// call, which raises the TypeError; the methods run no user code.
#[cfg(jit_native)]
fn jit_weak_coll(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    key_bits: u64,
    val_bits: u64,
    id: u16,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    // SAFETY: generated code passes its exclusive live VM pointer.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let recv = Value::from_bits(recv_bits);
    let key = Value::from_bits(key_bits);
    let val = Value::from_bits(val_bits);
    if (key.is_heap() && key.heap_index() as usize >= vm.heap.len())
        || (val.is_heap() && val.heap_index() as usize >= vm.heap.len())
    {
        return SELF_CALL_DEOPT;
    }
    if !recv.is_heap() {
        return SELF_CALL_DEOPT;
    }
    let idx = recv.heap_index();
    match id {
        crate::vm::native::WM_GET => {
            if matches!(vm.heap.get(idx), HeapObj::WeakMap { .. }) {
                return vm.weak_lookup_proven_fast(idx, key, 0);
            }
            return SELF_CALL_DEOPT;
        }
        crate::vm::native::WM_HAS => {
            if matches!(vm.heap.get(idx), HeapObj::WeakMap { .. }) {
                return vm.weak_lookup_proven_fast(idx, key, 1);
            }
            return SELF_CALL_DEOPT;
        }
        crate::vm::native::WS_HAS => {
            if matches!(vm.heap.get(idx), HeapObj::WeakSet(_)) {
                return vm.weak_lookup_proven_fast(idx, key, 2);
            }
            return SELF_CALL_DEOPT;
        }
        crate::vm::native::WM_SET => {
            if matches!(vm.heap.get(idx), HeapObj::WeakMap { .. }) && vm.can_be_held_weakly(key) {
                return vm.weak_set_proven_fast(idx, recv, key, val);
            }
            return SELF_CALL_DEOPT;
        }
        crate::vm::native::WM_DELETE => {
            return vm
                .weakmap_method(recv, "delete", &[key])
                .map_or(SELF_CALL_DEOPT, |v| v.bits());
        }
        crate::vm::native::WS_DELETE => {
            return vm
                .weakset_method(recv, "delete", &[key])
                .map_or(SELF_CALL_DEOPT, |v| v.bits());
        }
        crate::vm::native::WS_ADD if vm.can_be_held_weakly(key) => {
            return vm
                .weakset_method(recv, "add", &[key])
                .map_or(SELF_CALL_DEOPT, |v| v.bits());
        }
        _ => return SELF_CALL_DEOPT,
    }
}

/// Win64 helper for guarded primitive-string `toUpperCase()` in Tier C.
/// Prototype replacement/accessors and child-realm prototype images decline
/// before GC or allocation.  The existing `string_method` owns the exact
/// WTF-8/Unicode case mapping; this helper only supplies the native-tier guard
/// and safe-point protocol.
///
/// # Safety
/// `vm` is the live VM; `recv_bits` came from its native register window.
#[cfg(jit_native)]
#[inline(always)]
fn jit_str_ascii_case_impl(vm: *mut core::ffi::c_void, recv_bits: u64, upper: bool) -> u64 {
    if vm.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let recv = Value::from_bits(recv_bits);
    if !recv.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: generated code passes its exclusive live VM pointer.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = recv.heap_index();
    let (memo_slot, method_name) = if upper {
        (19, "toUpperCase")
    } else {
        (20, "toLowerCase")
    };
    if idx as usize >= vm.heap.len() || !vm.string_memo_is_intrinsic(memo_slot, method_name) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // Charged as the interpreter's own call is (`ascii_case_map_str`).
    vm.charge_text_scan(idx);
    // Zero-allocation ASCII fast path (no GC safe point needed): unchanged
    // strings, single-byte ASCII, and cached short strings.
    let ascii_alloc_len = match vm.heap.get(idx) {
        HeapObj::Str(js) if js.is_ascii() => {
            let b = js.as_bytes();
            let changes = if upper {
                b.iter().any(u8::is_ascii_lowercase)
            } else {
                b.iter().any(u8::is_ascii_uppercase)
            };
            if !changes {
                return recv_bits;
            }
            if b.len() == 1 {
                let ch = if upper {
                    b[0].to_ascii_uppercase()
                } else {
                    b[0].to_ascii_lowercase()
                };
                return Value::heap(ch as u32).bits();
            }
            if b.len() <= 32 {
                let cache_tag: u8 = if upper { 2 } else { 1 };
                let cache_slot = ((idx as usize) ^ if upper { 131 } else { 0 }) & 255;
                let src_ver = vm.heap.version_of(idx);
                let e = vm.ascii_case_cache[cache_slot];
                if e.4 == cache_tag
                    && e.0 == idx
                    && e.1 == src_ver
                    && (e.2 as usize) < vm.heap.len()
                    && vm.heap.version_of(e.2) == e.3
                    && matches!(vm.heap.get(e.2), HeapObj::Str(_))
                {
                    return Value::heap(e.2).bits();
                }
            }
            Some(b.len())
        }
        HeapObj::Str(_) | HeapObj::Cons { .. } => None,
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    if let Some(len) = ascii_alloc_len {
        return catch_effectful_jit_u64(|| {
            vm.maybe_gc();
            match vm.ascii_case_map_alloc(idx, len, upper) {
                Ok(result) => result.bits(),
                Err(_) => crate::codegen::SELF_CALL_DEOPT,
            }
        });
    }
    catch_effectful_jit_u64(|| {
        vm.maybe_gc();
        match vm.string_method(idx, method_name, &[]) {
            Ok(Some(result)) => result.bits(),
            // A result over the length limit or the heap ceiling: the
            // interpreter runs the call again and raises its error.
            Ok(None) | Err(_) => crate::codegen::SELF_CALL_DEOPT,
        }
    })
}

#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_upper_case(vm: *mut core::ffi::c_void, recv_bits: u64) -> u64 {
    jit_str_ascii_case_impl(vm, recv_bits, true)
}

/// Guarded primitive-string `toLowerCase()` fast helper (mirror of
/// [`jit_str_upper_case`]): zero-allocation ASCII fast path for already-
/// lowercase DOM tag names (`"div"`, `"p"`, `"span"`, …), single-byte ASCII,
/// and cached short strings without entering `maybe_gc` or `string_method`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_lower_case(vm: *mut core::ffi::c_void, recv_bits: u64) -> u64 {
    jit_str_ascii_case_impl(vm, recv_bits, false)
}

/// Win64 helper for a generic `f(args…)` (`Call`) inside a compiled OSR region:
/// the plain-call sibling of [`jit_call_method_ic`] (consults `ic_call`,
/// `this = undefined`). r9 = (callee_reg<<16)|arg_base; same protocol otherwise.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_call_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_call_impl(caller_base_ptr, packed_fip, packed_args, argc as u16, 0)
    })
}

/// [`jit_call_ic`] that first makes the call native to native
/// (`jit_cross_call_impl`, the B83 route), for the fallback of a plain
/// `Call` site's inlined leaf: the inline guards the callee it saw when the
/// site compiled, and a program that makes a new closure of the same code
/// per round (records.ts's `rnd`, one per `makeOrders` call) or calls
/// another function there sent every later call through the windowed call.
/// Anything the cross call declines before an effect (a callee with no Tier
/// C entry, a native, a frame it needs) takes the IC route as before.
/// `ZIPP_NO_CALL_CROSS=1` takes it always. ABI and protocol as
/// [`jit_call_ic`].
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_call_ic_cross(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        // Not counted for a recompile (`Jit::note_call_fallback`): a plain
        // call's leaf most often misses on a callback made anew per call of
        // its caller, which the recompiled body served worse without the
        // inline (sort-variants.js's `lowerBound(a, x, cmp)`, +0.6%).
        if let Some(r) = vm.jit_plain_native_call(caller_base_ptr, packed_fip, packed_args, argc as u16) {
            return r;
        }
        if crate::codegen::call_cross_enabled() {
            let callee_reg = (packed_args >> 16) as u16 as usize;
            let arg_base = packed_args as u16 as usize;
            let func_id = (packed_fip >> 32) as u32;
            let caller_regs = u64::from(vm.func(func_id as usize).reg_count.max(1));
            let packed = u64::from(argc) | (caller_regs << 16);
            let (callee_bits, this) = vm.jit_unbound_callee(*caller_base_ptr.add(callee_reg));
            let r = vm.jit_cross_call_impl::<false>(
                caller_base_ptr,
                caller_base_ptr.add(arg_base),
                packed,
                callee_bits,
                this,
            );
            if r != crate::codegen::SELF_CALL_DEOPT {
                return r;
            }
        }
        vm.jit_region_call_impl(caller_base_ptr, packed_fip, packed_args, argc as u16, 0)
    })
}

/// Content-keyed memo wrapper around [`jit_call_ic_cross`] for non-escaping,
/// call-only 1-arg calls to statically verified pure closure factories (`Step 29A`,
/// `ZIPP_NO_OPT_PURE_FACTORY_MEMO`).
///
/// Only caches plain dense `HeapObj::Array` arguments (`len <= 128`, no holes,
/// no `arr_props`, default prototype) whose elements are primitives or `Str`s,
/// when `Function.prototype` / `Array.prototype` / `Object.prototype` and every
/// referenced global slot match the proof snapshot. Cache entries are rooted
/// across minor GC and dropped on every major GC (zero permanent retention).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_call_pure_factory_memo(
    vm_ptr: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    argc: u32,
) -> u64 {
    const MAX_MEMO_ENTRIES: usize = 16;
    const MAX_ARRAY_LEN: usize = 128;
    catch_effectful_jit_u64(|| {
    if argc != 1 || !crate::vm::opt_pure_factory_memo_enabled() {
        return jit_call_ic_cross(vm_ptr, caller_base_ptr, packed_fip, packed_args, argc);
    }
    let callee_reg = (packed_args >> 16) as u16 as usize;
    let arg_base = packed_args as u16 as usize;
    let (fid, arg_idx, snap): (u32, u32, Box<[u64]>) = unsafe {
        let vm = &mut *(vm_ptr as *mut Vm);
        if !vm.realm_global_objs.is_empty() || !vm.fn_proto_chain_clean() {
            return jit_call_ic_cross(vm_ptr, caller_base_ptr, packed_fip, packed_args, argc);
        }
        let callee = Value::from_bits(*caller_base_ptr.add(callee_reg));
        let arg = Value::from_bits(*caller_base_ptr.add(arg_base));
        if !callee.is_heap() || !arg.is_heap() {
            return jit_call_ic_cross(vm_ptr, caller_base_ptr, packed_fip, packed_args, argc);
        }
        let HeapObj::Func(fid) = *vm.heap.get(callee.heap_index()) else {
            return jit_call_ic_cross(vm_ptr, caller_base_ptr, packed_fip, packed_args, argc);
        };
        if !vm.pure_factory_proof_live(fid) {
            return jit_call_ic_cross(vm_ptr, caller_base_ptr, packed_fip, packed_args, argc);
        }
        let arg_idx = arg.heap_index();
        if !vm.heap.arr_mirror_live(arg_idx)
            || vm.proto_of.get_copied(arg_idx).is_some()
            || (!vm.arr_props.is_empty() && vm.arr_props.has(arg_idx))
        {
            return jit_call_ic_cross(vm_ptr, caller_base_ptr, packed_fip, packed_args, argc);
        }
        let HeapObj::Array(items) = vm.heap.get(arg_idx) else {
            return jit_call_ic_cross(vm_ptr, caller_base_ptr, packed_fip, packed_args, argc);
        };
        if items.len() > MAX_ARRAY_LEN {
            return jit_call_ic_cross(vm_ptr, caller_base_ptr, packed_fip, packed_args, argc);
        }
        // Fast probe: prioritize same `(fid, arg_idx)` then equal-content slices.
        if let Some(pos) = vm
            .pure_factory_memo
            .iter()
            .position(|e| {
                e.fid == fid
                    && e.arg_idx == arg_idx
                    && e.elems.len() == items.len()
                    && e.elems
                        .iter()
                        .zip(items.iter())
                        .all(|(&b, &v)| b == v.bits())
            })
            .or_else(|| {
                vm.pure_factory_memo.iter().position(|e| {
                    e.fid == fid
                        && e.elems.len() == items.len()
                        && e.elems
                            .iter()
                            .zip(items.iter())
                            .all(|(&b, &v)| b == v.bits())
                })
            })
        {
            let res = vm.pure_factory_memo[pos].result.bits();
            if pos > 0 {
                vm.pure_factory_memo.swap(0, pos);
            }
            return res;
        }
        // Miss: only cache arrays whose elements are all non-hole primitives or `Str`s.
        let all_prim_or_str = items.iter().all(|&v| {
            !v.is_hole()
                && !v.is_uninitialized()
                && (!v.is_heap() || matches!(vm.heap.get(v.heap_index()), HeapObj::Str(_)))
        });
        if !all_prim_or_str {
            return jit_call_ic_cross(vm_ptr, caller_base_ptr, packed_fip, packed_args, argc);
        }
        let snap: Box<[u64]> = items.iter().map(|v| v.bits()).collect();
        (fid, arg_idx, snap)
    };
    let r = jit_call_ic_cross(vm_ptr, caller_base_ptr, packed_fip, packed_args, argc);
    if r == crate::codegen::SELF_CALL_DEOPT || r == crate::codegen::CALL_THREW {
        return r;
    }
    unsafe {
        let vm = &mut *(vm_ptr as *mut Vm);
        let rv = Value::from_bits(r);
        if rv.is_heap()
            && matches!(
                vm.heap.get(rv.heap_index()),
                HeapObj::Closure { .. } | HeapObj::Func(_)
            )
            && (vm.heap.version_of(rv.heap_index()) & crate::heap::VERSION_FN_PROPS) == 0
            && vm.realm_global_objs.is_empty()
            && vm.fn_proto_chain_clean()
            && vm.pure_factory_info_matches(fid)
        {
            if vm.pure_factory_memo.len() >= MAX_MEMO_ENTRIES {
                vm.pure_factory_memo.pop();
            }
            vm.pure_factory_memo.insert(
                0,
                crate::vm::PureFactoryEntry {
                    fid,
                    arg_idx,
                    elems: snap,
                    result: rv,
                },
            );
        }
    }
    r
    })
}

/// Win64 helper for a Tier C generic op's first double (`ArithFb::Notify`,
/// `Jit::note_first_double`): no allocation and no user code.
///
/// # Safety
/// `vm` is the running VM.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_arith_first_double(vm: *mut core::ffi::c_void, func_id: u32, ip: u32) {
    // SAFETY: exclusive view; the body calling it holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.jit.note_first_double(func_id, ip);
}

/// Win64 helper for a Tier C double-only op whose operand is not a number,
/// called on its way to the bail (`Jit::note_float_bail`): no allocation
/// and no user code.
///
/// # Safety
/// `vm` is the running VM.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_float_bail(vm: *mut core::ffi::c_void, func_id: u32, ip: u32) {
    // SAFETY: exclusive view; the bailing body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.jit.note_float_bail(func_id, ip);
}

/// Win64 helper for a Tier C index operation about to bail
/// (`Jit::note_index_bail`): no allocation and no user code.
///
/// An Array under a number is not counted. It got here for being sparse, and
/// a program that fills a sparse array usually enumerates it next: the loop
/// reductions for that (`enum_stream`) run in the interpreter, which a body
/// that no longer bails would not come back to.
///
/// # Safety
/// `vm` is the running VM, `base` the bailing body's register window.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_index_bail(
    vm: *mut core::ffi::c_void,
    func_id: u32,
    ip: u32,
    base: *const u64,
) {
    // SAFETY: exclusive view; the bailing body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let (Instr::GetIndex { obj, key, .. } | Instr::SetIndex { obj, key, .. }) =
        vm.func(func_id as usize).code[ip as usize]
    else {
        return;
    };
    // SAFETY: both are registers of the running body's window.
    let (o, k) = unsafe { (*base.add(obj as usize), *base.add(key as usize)) };
    let (o, k) = (Value::from_bits(o), Value::from_bits(k));
    if k.is_number() && o.is_heap() && matches!(vm.heap.get(o.heap_index()), HeapObj::Array(_)) {
        return;
    }
    vm.jit.note_index_bail(func_id, ip);
}

/// Win64 helper of a Tier O deopt stub, called after it has written the
/// frame state into the window (`codegen::opt`): count the deopt, which may
/// evict the body. No allocation and no user code.
///
/// # Safety
/// `vm` is the running VM and `window` the body's register window.
#[cfg(jit_native)]
pub(crate) unsafe extern "efiapi" fn jit_opt_deopt(
    vm: *mut core::ffi::c_void,
    window: *const u64,
    ip: u32,
    func_and_gen: u64,
) {
    let (func_id, body_gen) = ((func_and_gen >> 32) as u32, func_and_gen as u32);
    // SAFETY: exclusive view; the deopting body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if crate::codegen::opt_bigint_enabled() {
        // SAFETY: the caller's contract.
        unsafe { vm.jit_note_bigint_deopt(window, func_id, ip) };
    }
    if crate::jitlog_enabled() && vm.jit.opt_first_deopt(func_id, ip) {
        let code = &vm.func(func_id as usize).code;
        let raw_ip = crate::codegen::site_ip(ip);
        let tag = if ip != u32::MAX && (ip & (1u32 << 30)) != 0 {
            " (GuardFid)"
        } else if ip != u32::MAX && (ip & (1u32 << 29)) != 0 {
            " (SpecI32)"
        } else {
            ""
        };
        match code.get(raw_ip as usize) {
            Some(i) => eprintln!("[jit] Tier O fn{func_id} deopts at ip {raw_ip}{tag}: {i:?}"),
            None => eprintln!("[jit] Tier O fn{func_id} deopts at its entry"),
        }
    }
    if vm.jit.note_opt_deopt(func_id, ip, body_gen) {
        vm.arm_deopt_loops(func_id, crate::codegen::site_ip(ip) as usize);
    }
}

/// Win64 helper a Tier C body's prologue calls on the entry that ends its
/// count (`Jit::opt_tier_up`). No allocation and no user code; the body
/// runs on.
///
/// # Safety
/// `vm` is the running VM.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_opt_tier_up(vm: *mut core::ffi::c_void, func_id: u32) {
    // SAFETY: exclusive view; the entering body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.jit.opt_tier_up(func_id);
}

/// Win64 helper of a Tier O body leaving for the interpreter to route a
/// `break` or a return through a `finally` (`Jit::note_opt_route_exit`);
/// `leaves` is 1 for a return this body cannot route at all. No allocation
/// and no user code.
///
/// # Safety
/// `vm` is the running VM.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_opt_route_exit(vm: *mut core::ffi::c_void, func_id: u32, body_gen: u32, leaves: u32) {
    // SAFETY: exclusive view; the leaving body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.jit.note_opt_route_exit(func_id, body_gen, leaves != 0);
}

/// Win64 helper for Tier O's `a % b` on two Numbers (raw f64 bits) its
/// integer lane does not answer: the IEEE remainder of the dividend's sign,
/// as the interpreter's `%`. Pure.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_opt_fmod(a: u64, b: u64) -> u64 {
    crate::vm::helpers_num2::js_rem(f64::from_bits(a), f64::from_bits(b)).to_bits()
}

/// Win64 helper for Tier O's `GetProp` that its lanes did not answer:
/// [`jit_get_prop_slow`], then the read counted for the body's replan
/// (`Jit::note_opt_slow_read`): a function compiled before its caches knew
/// the site's shapes is compiled again once they do.
///
/// # Safety
/// As [`jit_get_prop_slow`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_opt_get_prop_slow(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed2: u64,
) -> u64 {
    let r = jit_get_prop_slow(vm, caller_base_ptr, packed_fip, packed2);
    // SAFETY: exclusive view after the read; the body holds no borrow.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let (fid, ip) = ((packed_fip >> 32) as u32, packed_fip as u32);
    if vm.jit.opt_slow_read_due(fid, ip) {
        let known = vm.ic_cell_own_pair(fid, ip as usize).is_some()
            || vm.ic_own_data_ways(fid, ip as usize).len() >= 2
            || vm.ic_class_getter_read(fid, ip as usize).is_some();
        if known {
            vm.jit.opt_replan(fid, ip);
        }
    }
    r
}

/// Win64 helpers for `o[k]` (`op` 0) and `o[k] = v` (1) that Tier O's lanes,
/// or Tier C's helpers at a site that bailed before (`INDEX_FB_FULL`), did
/// not answer: the interpreter's whole `GetIndex` / `SetIndex`
/// (getters, setters, proxies, key coercion), with the call protocol.
/// `packed_args` = `obj | key << 16 | val << 32 | op << 56`; a write
/// returns 0.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_opt_index_full(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        if vm.at_call_cap() || vm.jit_complete_declines() {
            vm.osr_deopt_exempt = true;
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let regs_base = vm.regs.as_ptr() as *const u64;
        // SAFETY: caller_base_ptr lies within self.regs' pinned buffer.
        let base = caller_base_ptr.offset_from(regs_base) as usize;
        let o = vm.get(base, packed_args as u16);
        let k = vm.get(base, (packed_args >> 16) as u16);
        let r = if packed_args >> 56 == 0 {
            // `jit_get_index` has had no answer, so an ordinary object's named
            // property is mostly an accessor: `get_prop` finds that at once.
            let named = (o.is_heap()
                && k.is_heap()
                && matches!(vm.heap.get(o.heap_index()), HeapObj::Object(_)))
            .then(|| vm.get_prop_short_key(o, k.heap_index()))
            .flatten();
            let res = named.unwrap_or_else(|| vm.get_index(o, k));
            if res.is_ok() {
                vm.record_keyed_get_ic((packed_fip >> 32) as u32, packed_fip as u32, o, k);
            }
            res.map(|v| v.bits())
        } else {
            let v = vm.get(base, (packed_args >> 32) as u16);
            let strict = vm.func((packed_fip >> 32) as usize).is_strict;
            let res = vm.set_index(o, k, v, strict);
            if res.is_ok() {
                vm.record_keyed_set_ic((packed_fip >> 32) as u32, packed_fip as u32, o, k);
            }
            res.map(|_| 0)
        };
        r.unwrap_or_else(|t| vm.jit_thrown_to_sentinel(t))
    })
}

/// Win64 helper for `new F(args…)` (`New`) in a compiled region or Tier C
/// body: `construct` on the callee and the arguments in the caller's window,
/// exactly as the interpreter's `New` runs it. r9 = (callee_reg<<16)|arg_base;
/// the result/deopt/throw protocol is [`jit_call_ic`]'s, and so is the call
/// site's refetch (a constructor runs user code).
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_new_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_new_impl(caller_base_ptr, packed_fip, packed_args, argc as u16)
    })
}

/// More ready objects of slab class `kind`, or ready arrays
/// (`Heap::ready_more`), for an allocation in line that ran out: 1 when there
/// are some. Collects nothing, so no value need be rooted across it.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_ready_more(vm: *mut core::ffi::c_void, kind: u32) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    u64::from(vm.heap.ready_more(kind))
}

/// Non-GC Win64 helper for Tier O `new Map()` when `callee == map_ctor`,
/// `gc_requested == 0`, and `obj_realm` is empty: thin settled allocation with
/// `GEN_LEAF` and `HotMirror::MAP`, skipping `catch_effectful_jit_u64`,
/// `write_state`, and `at_call_cap`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_alloc_empty_map_nogc(vm: *mut core::ffi::c_void) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    Value::heap(vm.heap.alloc_map_settled()).bits()
}

/// Non-GC Win64 helper for Tier O `new Set()` (twin of `jit_alloc_empty_map_nogc`).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_alloc_empty_set_nogc(vm: *mut core::ffi::c_void) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    Value::heap(vm.heap.alloc_set_settled()).bits()
}

/// Win64 helper for `throw v` (`Throw`) in a Tier C body: `v` becomes the
/// pending exception, as the interpreter's arm makes it, and the body then
/// bails at the `Throw`, so every entry unwinds from there exactly as it does
/// after a call that threw. A throw is not a deopt signal.
///
/// # Safety
/// `vm` is the running VM.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_throw(vm: *mut core::ffi::c_void, v: u64) {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.pending_throw = Some(Value::from_bits(v));
    vm.osr_deopt_exempt = true;
}

/// [`jit_cold_op_ic`]'s code for a whole `Instr::MathOp`.
#[cfg(jit_native)]
pub(crate) const COLD_OP_MATH: u32 = 22;

/// Win64 helper for an object rest (`let {a, ...rest} = o`, `op` 0) and a
/// spread `Math` call (`Math.max(...xs)`, 1) in a Tier C body: the
/// interpreter's arm for the op (`Vm::jit_cold_op_impl`). A getter and a
/// replaced `Math` method are user code, so the call protocol applies.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_cold_op_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    op: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_cold_op_impl(op, caller_base_ptr, packed_fip, packed_args)
    })
}

/// Pure Win64 helper for `Instr::SuperCtorFetch` slow path in Tier C (when
/// the class was evaluated more than once or `mi_class_epoch` moved): resolves
/// the live superclass value without GC, allocation, or pinned-reg refetch.
///
/// # Safety
/// `vm` is a valid `*mut Vm` and the calling code holds no borrow of it.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_super_ctor_fetch(
    vm: *mut core::ffi::c_void,
    home_class_id: u32,
) -> u64 {
    // SAFETY: as documented; read-only lookup, no allocation or JS call.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.super_ctor_fetch(home_class_id).bits()
}

/// Dedicated Win64 helper for `Instr::SuperCtor` in Tier C: carries `ctor`,
/// `home_class_id`, `arg_base`, and `argc` directly in registers (no bytecode
/// re-decode) and polls GC only when `gc_requested()`.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_super_ctor_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_super_ctor_impl(caller_base_ptr, packed_fip, packed_args, argc as u16)
    })
}

/// Cold Win64 completion helper for `<stub:super_ctor>` when the natively called
/// parent constructor returned cleanly (`bail == NO_BAIL`) with a non-`undefined`
/// return value, a derived return-override, or a missing `super()` call.
///
/// # Safety
/// `vm` is a valid `*mut Vm`, `caller_base_ptr` lies in `vm.regs`, and `plan_ptr`
/// points to a valid `SuperCtorPlan`. For derived parents, `<stub:super_ctor>`
/// has already decremented `vm.derived_ctor_stack.depth`, leaving the child's
/// `DerivedCtorState` intact at `slots[depth]`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_super_ctor_post_ret(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    ret_bits: u64,
    plan_ptr: *const crate::codegen::SuperCtorPlan,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let plan = unsafe { *plan_ptr };
    let regs_base = vm.regs.as_ptr() as *const u64;
    let base = unsafe { caller_base_ptr.offset_from(regs_base) } as usize;
    let this = vm.get(base, 0);
    let ret = Value::from_bits(ret_bits);
    let produced = if plan.is_derived != 0 {
        let child = vm.derived_ctor_stack.slots[vm.derived_ctor_stack.len()];
        if vm.is_object_value(ret) {
            ret
        } else if ret != Value::UNDEFINED {
            return vm.jit_thrown_to_sentinel(Thrown::from_static(
                "TypeError: Derived constructors may only return object or undefined",
            ));
        } else if child.super_done == 0 {
            return vm.jit_thrown_to_sentinel(Thrown::from_static(
                "ReferenceError: Must call super constructor in derived class before returning from derived constructor",
            ));
        } else if child.super_this_override.is_heap() {
            child.super_this_override
        } else {
            this
        }
    } else if vm.is_object_value(ret) {
        ret
    } else {
        this
    };
    let top = vm
        .derived_ctor_stack
        .last_mut()
        .expect("active derived ctor in jit_super_ctor_post_ret");
    top.super_done = 1;
    if produced.is_heap() && produced != this {
        top.super_this_override = produced;
        vm.set(base, 0, produced);
    }
    vm.get(base, 0).bits()
}

/// Cold Win64 bail/throw helper for `<stub:super_ctor>` when the natively called
/// parent constructor returned `bail != NO_BAIL`. On `bail == 0` with no pending
/// throw, nothing ran so returns `SELF_CALL_DEOPT` for fallback replay; on
/// `bail > 0`, resumes the parent over its live window and completes the caller's
/// `super()` activation without replaying the parent.
///
/// # Safety
/// Same as [`jit_super_ctor_post_ret`]; `<stub:super_ctor>` has already restored
/// the caller's `TiercActivationState`, `root_depth`, `jit_call_depth`, and (for
/// derived parents) decremented `derived_ctor_stack.depth`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_super_ctor_post_bail(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    new_base_ptr: *const u64,
    bail: u32,
    plan_ptr: *const crate::codegen::SuperCtorPlan,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        let plan = *plan_ptr;
        let regs_base = vm.regs.as_ptr() as *const u64;
        let base = caller_base_ptr.offset_from(regs_base) as usize;
        let win = new_base_ptr.offset_from(regs_base) as usize;
        if vm.pending_throw.is_some() && !vm.has_lazy_handlers(win) {
            if vm.regs.len() > win {
                vm.regs.truncate(win);
            }
            return crate::codegen::CALL_THREW;
        }
        if vm.pending_throw.is_none() && bail == 0 {
            vm.drop_lazy_handlers(win);
            if vm.regs.len() > win {
                vm.regs.truncate(win);
            }
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let this = vm.get(base, 0);
        let callee = Value::from_bits(plan.ctor_fn_bits);
        let produced_res: Result<Value, Thrown> = if plan.is_derived != 0 {
            let child_state = vm.derived_ctor_stack.slots[vm.derived_ctor_stack.len()];
            vm.resume_frame_window_derived(
                callee,
                plan.parent_fid,
                plan.parent_closure,
                win,
                bail as usize,
                child_state,
            )
            .and_then(|out| {
                if vm.is_object_value(out.ret) {
                    Ok(out.ret)
                } else if out.ret != Value::UNDEFINED {
                    Err(Thrown::from_static(
                        "TypeError: Derived constructors may only return object or undefined",
                    ))
                } else if !out.super_done {
                    Err(Thrown::from_static(
                        "ReferenceError: Must call super constructor in derived class before returning from derived constructor",
                    ))
                } else if out.super_this.is_heap() {
                    Ok(out.super_this)
                } else {
                    Ok(this)
                }
            })
        } else {
            vm.finish_compiled_windowed(
                callee,
                plan.parent_fid,
                plan.parent_closure,
                crate::vm::engine::WINDOWED_BAILED,
                ((bail as u64) << 32) | (win as u64),
            )
            .map(|ret| if vm.is_object_value(ret) { ret } else { this })
        };
        match produced_res {
            Ok(produced) => {
                let top = vm
                    .derived_ctor_stack
                    .last_mut()
                    .expect("active derived ctor in jit_super_ctor_post_bail");
                top.super_done = 1;
                if produced.is_heap() && produced != this {
                    top.super_this_override = produced;
                    vm.set(base, 0, produced);
                }
                vm.get(base, 0).bits()
            }
            Err(t) => vm.jit_thrown_to_sentinel(t),
        }
    })
}

/// Cold Win64 completion helper for `<stub:new_class>` when the natively called
/// constructor returned cleanly (`bail == NO_BAIL`) with a non-`undefined`
/// return value, a derived return-override, or a missing `super()` call.
/// `derived_cv_bits` is `cv.bits()` for derived constructors (`kind == 2`) or
/// `0` for base constructors (`kind == 1`).
///
/// # Safety
/// `vm` is a valid `*mut Vm`. For derived constructors, `<stub:new_class>` has
/// already decremented `vm.derived_ctor_stack.depth`, leaving the child's
/// `DerivedCtorState` intact at `slots[depth]`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_new_class_post_ret(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    ret_bits: u64,
    derived_cv_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let obj = Value::from_bits(obj_bits);
    let ret = Value::from_bits(ret_bits);
    if derived_cv_bits != 0 {
        let child = vm.derived_ctor_stack.slots[vm.derived_ctor_stack.len()];
        if vm.is_object_value(ret) {
            return ret.bits();
        }
        if ret != Value::UNDEFINED {
            vm.osr_deopt_exempt = true;
            return vm.jit_thrown_to_sentinel(Thrown::from_static(
                "TypeError: Derived constructors may only return object or undefined",
            ));
        }
        if child.super_done == 0 {
            vm.osr_deopt_exempt = true;
            return vm.jit_thrown_to_sentinel(Thrown::from_static(
                "ReferenceError: Must call super constructor in derived class before returning from derived constructor",
            ));
        }
        if child.super_this_override.is_heap() {
            vm.brand_instance(child.super_this_override, Value::from_bits(derived_cv_bits));
            return child.super_this_override.bits();
        }
        obj.bits()
    } else if vm.is_object_value(ret) {
        ret.bits()
    } else {
        obj.bits()
    }
}

/// Cold Win64 bail/throw helper for `<stub:new_class>` when the natively called
/// constructor returned `bail != NO_BAIL`. On `bail == 0` with no pending throw
/// (nothing ran), truncates the window and returns `SELF_CALL_DEOPT` for
/// `jit_new_ic` replay; on `bail > 0` or a throw inside a lazy handler bracket,
/// resumes over the live window and finishes the `new` expression without
/// replaying the constructor.
///
/// # Safety
/// `vm` is a valid `*mut Vm`, `new_base_ptr` lies in `vm.regs` at the open
/// callee window (with `obj` rooted at slot 0), and `<stub:new_class>` has
/// already restored the caller's `TiercActivationState`, `root_depth`,
/// `jit_call_depth`, and (for derived ctors) decremented `derived_ctor_stack.depth`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_new_class_post_bail(
    vm: *mut core::ffi::c_void,
    new_base_ptr: *const u64,
    bail_and_kind: u64,
    ctor_fn_bits: u64,
    fid_and_closure: u64,
    cv_bits: u64,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        let regs_base = vm.regs.as_ptr() as *const u64;
        let win = new_base_ptr.offset_from(regs_base) as usize;
        let bail = bail_and_kind as u32;
        let kind = (bail_and_kind >> 32) as u8;
        if vm.pending_throw.is_some() && !vm.has_lazy_handlers(win) {
            if vm.regs.len() > win {
                vm.regs.truncate(win);
            }
            return crate::codegen::CALL_THREW;
        }
        if vm.pending_throw.is_none() && bail == 0 {
            vm.drop_lazy_handlers(win);
            if vm.regs.len() > win {
                vm.regs.truncate(win);
            }
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let obj = vm.get(win, 0);
        let rooted = vm.host_result_roots.len();
        vm.host_result_roots.push(obj);
        let callee = Value::from_bits(ctor_fn_bits);
        let ctor_fid = fid_and_closure as u32;
        let closure = (fid_and_closure >> 32) as u32;
        let res: Result<Value, Thrown> = if kind == 2 {
            let child_state = vm.derived_ctor_stack.slots[vm.derived_ctor_stack.len()];
            vm.resume_frame_window_derived(
                callee,
                ctor_fid,
                closure,
                win,
                bail as usize,
                child_state,
            )
            .and_then(|out| {
                if vm.is_object_value(out.ret) {
                    Ok(out.ret)
                } else if out.ret != Value::UNDEFINED {
                    Err(Thrown::from_static(
                        "TypeError: Derived constructors may only return object or undefined",
                    ))
                } else if !out.super_done {
                    Err(Thrown::from_static(
                        "ReferenceError: Must call super constructor in derived class before returning from derived constructor",
                    ))
                } else if out.super_this.is_heap() {
                    vm.brand_instance(out.super_this, Value::from_bits(cv_bits));
                    Ok(out.super_this)
                } else {
                    vm.learn_ctor_field_hint(ctor_fid, obj);
                    Ok(obj)
                }
            })
        } else {
            vm.finish_compiled_windowed(
                callee,
                ctor_fid,
                closure,
                crate::vm::engine::WINDOWED_BAILED,
                ((bail as u64) << 32) | (win as u64),
            )
            .map(|ret| {
                if vm.is_object_value(ret) {
                    ret
                } else {
                    vm.learn_ctor_field_hint(ctor_fid, obj);
                    obj
                }
            })
        };
        vm.host_result_roots.truncate(rooted);
        match res {
            Ok(v) => v.bits(),
            Err(t) => {
                vm.osr_deopt_exempt = true;
                vm.jit_thrown_to_sentinel(t)
            }
        }
    })
}

/// Pure Win64 helper for `Instr::ThisCheck` in Tier C: checks `this_tdz`
/// (returning `SELF_CALL_DEOPT` so the interpreter throws the ReferenceError)
/// and resolves `super_this` return-override mappings. Never allocates or runs
/// user code; returns `val_bits` immediately when both side-tables are empty.
///
/// # Safety
/// `vm` is a valid `*mut Vm` and the calling code holds no borrow of it.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_this_check_ic(
    vm: *mut core::ffi::c_void,
    val_bits: u64,
) -> u64 {
    // SAFETY: as documented; read-only side-table lookup, no allocation or JS call.
    let vm = unsafe { &*(vm as *const Vm) };
    let v = Value::from_bits(val_bits);
    if v.is_heap() {
        let hi = v.heap_index();
        if !vm.this_tdz.is_empty() && vm.this_tdz.contains(&hi) {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        if !vm.super_this.is_empty() {
            if let Some(&produced) = vm.super_this.get(&hi) {
                return produced.bits();
            }
        }
    }
    val_bits
}

/// Fast Win64 helper for `Instr::InitDataPropDyn { obj, key, val }` in Tier C:
/// commits own data property creation on an ordinary `HeapObj::Object` without
/// `maybe_gc`, `jit_call_depth`, bytecode re-decode, or pinned-register refetch,
/// borrowing flat string / Symbol keys and preserving shared `StaticKeyPlan`s.
/// Returns `0` on commit (including non-heap no-op), or `SELF_CALL_DEOPT` when
/// `obj` is a non-Object heap value requiring `set_prop`.
///
/// # Safety
/// `vm` is a valid `*mut Vm` and the calling code holds no borrow of it.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_init_data_prop_dyn(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    key_bits: u64,
    val_bits: u64,
) -> u64 {
    // SAFETY: as documented; pure ordinary-object mutation, no user JS calls.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let o = Value::from_bits(obj_bits);
    if !o.is_heap() {
        return 0;
    }
    let oi = o.heap_index();
    if !matches!(vm.heap.get(oi), HeapObj::Object(_)) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    vm.init_data_prop_dyn_object(oi, Value::from_bits(key_bits), Value::from_bits(val_bits));
    0
}

/// The most keys an object may hold for `jit_set_index` to add one more from
/// its next shape's shared plan. A larger object is on its way to being a
/// dictionary, whose shapes would each want a plan of all their keys.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
const PLAIN_ADD_PLAN_KEYS: usize = 8;

/// Entries of `KeyedLiterals::made` (a power of two).
const KEYED_LITERAL_SLOTS: usize = 256;

/// Entries of `KeyedLiterals::tried` (a power of two).
const KEYED_LITERAL_SITES: usize = 64;

/// Slow builds after which a `FinalizeObjectKeyed` site records no more of
/// what it makes: its keys keep changing (`{ [name]: value }`).
const KEYED_LITERAL_MISS_CAP: u32 = 32;

/// One shape a `FinalizeObjectKeyed` site made: the site (function and ip,
/// plus one, so zero is no site), the shape and the number of keys.
#[derive(Clone, Copy, Default)]
pub(crate) struct KeyedLiteralMade {
    site: u64,
    shape: u32,
    count: u32,
}

/// What `FinalizeObjectKeyed` sites made (`Vm::keyed_literals`). `made` is
/// asked by site and first key, at a place and its neighbour, so a site with
/// a few sets of keys has one entry a set, and two sites that meet at a place
/// both stay. `tried` counts each site's slow builds.
pub(crate) struct KeyedLiterals {
    made: [KeyedLiteralMade; KEYED_LITERAL_SLOTS],
    tried: [(u64, u32); KEYED_LITERAL_SITES],
}

#[inline(always)]
fn keyed_literal_slot(site: u64, first_key: u64) -> usize {
    let h = (site ^ first_key.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (h >> 40) as usize & (KEYED_LITERAL_SLOTS - 1)
}

#[inline(always)]
fn keyed_literal_site_slot(site: u64) -> usize {
    (site.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 44) as usize & (KEYED_LITERAL_SITES - 1)
}

#[inline(always)]
fn init_prop_cache_slot_hashed(before: u32, key_hash: u64) -> usize {
    let h = (before as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ key_hash;
    ((h >> 32) ^ h) as usize & 1023
}

#[inline(always)]
pub(crate) fn init_prop_cache_slot(before: u32, key: &str) -> usize {
    init_prop_cache_slot_hashed(before, crate::heap::seeded_bytes_hash(key.as_bytes()))
}

impl<'p> Vm<'p> {
    /// Fast cached default-data append (`before -> after`) for an already-known
    /// absent key on plain `HeapObj::Object` at `oi`. Caller has already run the
    /// write barrier and verified `before != DICT`.
    #[inline]
    pub(crate) fn try_append_data_cached(
        &mut self,
        oi: u32,
        before: u32,
        old_len: usize,
        key: &str,
        v: Value,
    ) -> bool {
        let slot = init_prop_cache_slot(before, key);
        let (cb, ca) = self.init_prop_cache[slot];
        if cb == before && ca != 0 {
            #[cfg(not(feature = "safe-sandbox"))]
            if let Some(plan) = self.shape_key_plans.get(ca as usize).and_then(Option::as_ref) {
                if plan.len() == old_len + 1 && plan.keys()[old_len].as_str() == key {
                    let pkey = plan.keys()[old_len].as_str();
                    self.heap.ensure_slab_room_for_push(oi);
                    if let HeapObj::Object(map) = self.heap.get_mut(oi) {
                        if map.slot_len() == old_len {
                            let borrow = crate::bytecode::plan_borrow_enabled();
                            // SAFETY: VM's shape plans outlive the heap's maps.
                            unsafe {
                                map.append_data_planned(pkey, v, ca, plan, borrow);
                            }
                            self.heap.bump_version(oi);
                            #[cfg(feature = "jit")]
                            if self.ic_obj_ok(oi) {
                                self.heap.refresh_mirror(oi);
                            }
                            return true;
                        }
                    }
                }
            }
            #[cfg(feature = "safe-sandbox")]
            if let Some(plan) = self
                .shape_key_plans
                .get(ca as usize)
                .and_then(Option::as_ref)
                .cloned()
            {
                if plan.len() == old_len + 1 && plan.keys()[old_len].as_str() == key {
                    if let HeapObj::Object(map) = self.heap.get_mut(oi) {
                        if map.slot_len() == old_len {
                            map.append_data_shaped(key, v, ca, Some(plan));
                            self.heap.bump_version(oi);
                            #[cfg(feature = "jit")]
                            if self.ic_obj_ok(oi) {
                                self.heap.refresh_mirror(oi);
                            }
                            return true;
                        }
                    }
                }
            }
        }
        let after = crate::shape::add(
            before,
            key,
            crate::shape::attr_bits(true, true, true, false),
        );
        if after == crate::shape::DICT {
            return false;
        }
        if let Some(plan) = shape_key_plan(self, after) {
            if plan.len() == old_len + 1 {
                let pkey = plan.keys()[old_len].as_str();
                #[cfg(not(feature = "safe-sandbox"))]
                self.heap.ensure_slab_room_for_push(oi);
                let committed = match self.heap.get_mut(oi) {
                    HeapObj::Object(map) if map.slot_len() == old_len => {
                        #[cfg(not(feature = "safe-sandbox"))]
                        {
                            let borrow = crate::bytecode::plan_borrow_enabled();
                            // SAFETY: VM's shape plans outlive the heap's maps.
                            unsafe {
                                map.append_data_planned(pkey, v, after, &plan, borrow);
                            }
                        }
                        #[cfg(feature = "safe-sandbox")]
                        {
                            map.append_data_shaped(pkey, v, after, Some(plan.clone()));
                        }
                        true
                    }
                    _ => false,
                };
                if committed {
                    self.init_prop_cache[slot] = (before, after);
                    self.heap.bump_version(oi);
                    #[cfg(feature = "jit")]
                    if self.ic_obj_ok(oi) {
                        self.heap.refresh_mirror(oi);
                    }
                    return true;
                }
            }
        }
        false
    }

    /// Commit `InitDataPropDyn` (`{ [k]: v }`) onto an ordinary `HeapObj::Object`
    /// at heap slot `oi`, borrowing flat UTF-8 string / Symbol keys without
    /// cloning and reusing shared `shape_key_plans` when appending shaped keys.
    pub(crate) fn init_data_prop_dyn_object(&mut self, oi: u32, k: Value, v: Value) {
        enum Action {
            OverwriteData(usize),
            AppendCached(u32, usize, u32),
            AppendShaped(u32, usize, usize),
            Slow,
        }
        let action = if k.is_heap() {
            let kidx = k.heap_index();
            self.charge_text_scan(kidx);
            let borrowed_key: Option<(&str, u64)> = match self.heap.get(kidx) {
                HeapObj::Str(js) if js.is_wellformed() && !js.as_bytes().starts_with(b"@@") => {
                    Some((js.as_str_wf(), js.seeded_hash()))
                }
                HeapObj::Symbol { prop_key, .. } => {
                    Some((prop_key.as_str(), crate::heap::seeded_bytes_hash(prop_key.as_bytes())))
                }
                _ => None,
            };
            if let Some((ks, khash)) = borrowed_key {
                match self.heap.get(oi) {
                    HeapObj::Object(m) => {
                        let before = m.shape();
                        let old_len = m.slot_len();
                        if before != crate::shape::DICT {
                            let slot = init_prop_cache_slot_hashed(before, khash);
                            let (cb, ca) = self.init_prop_cache[slot];
                            if cb == before && ca != 0 {
                                if let Some(plan) =
                                    self.shape_key_plans.get(ca as usize).and_then(Option::as_ref)
                                {
                                    if plan.len() == old_len + 1
                                        && plan.keys()[old_len].as_str() == ks
                                    {
                                        Action::AppendCached(ca, old_len, before)
                                    } else {
                                        let existing = if old_len == 0 {
                                            None
                                        } else {
                                            crate::vm::ic::own_pos_in(&self.own_slot_cache, m, ks)
                                        };
                                        match existing {
                                            Some(i) if !m.may_deviate_attrs() => {
                                                Action::OverwriteData(i)
                                            }
                                            Some(_) => Action::Slow,
                                            None => {
                                                let after = crate::shape::add(
                                                    before,
                                                    ks,
                                                    crate::shape::attr_bits(true, true, true, false),
                                                );
                                                if after != crate::shape::DICT {
                                                    Action::AppendShaped(after, old_len, slot)
                                                } else {
                                                    Action::Slow
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    Action::Slow
                                }
                            } else {
                                let existing = if old_len == 0 {
                                    None
                                } else {
                                    crate::vm::ic::own_pos_in(&self.own_slot_cache, m, ks)
                                };
                                match existing {
                                    Some(i) if !m.may_deviate_attrs() => Action::OverwriteData(i),
                                    Some(_) => Action::Slow,
                                    None => {
                                        let after = crate::shape::add(
                                            before,
                                            ks,
                                            crate::shape::attr_bits(true, true, true, false),
                                        );
                                        if after != crate::shape::DICT {
                                            Action::AppendShaped(after, old_len, slot)
                                        } else {
                                            Action::Slow
                                        }
                                    }
                                }
                            }
                        } else {
                            let pos = if m.is_indexed() {
                                m.pos_tagged(ks, crate::heap::prop_tag_from_hash(khash))
                            } else {
                                m.pos(ks)
                            };
                            match pos {
                                Some(i) if !m.may_deviate_attrs() => Action::OverwriteData(i),
                                _ => Action::Slow,
                            }
                        }
                    }
                    _ => Action::Slow,
                }
            } else {
                Action::Slow
            }
        } else {
            Action::Slow
        };
        self.store_barrier(crate::heap::gcoracle::DEFINE_PROP, oi, v);
        match action {
            Action::OverwriteData(i) => {
                if let HeapObj::Object(m) = self.heap.get_mut(oi) {
                    m.set_val_at(i, v);
                }
                self.heap.init_overwrite_version(oi);
                return;
            }
            Action::AppendCached(after, old_len, _before) => {
                #[cfg(not(feature = "safe-sandbox"))]
                if let Some(plan) = self.shape_key_plans.get(after as usize).and_then(Option::as_ref)
                {
                    let pkey = plan.keys()[old_len].as_str();
                    self.heap.ensure_slab_room_for_push(oi);
                    if let HeapObj::Object(map) = self.heap.get_mut(oi) {
                        if map.slot_len() == old_len {
                            let borrow = crate::bytecode::plan_borrow_enabled();
                            // SAFETY: VM's shape plans outlive the heap's maps.
                            unsafe {
                                map.append_data_planned(pkey, v, after, plan, borrow);
                            }
                            self.heap.bump_version(oi);
                            if self.ic_obj_ok(oi) {
                                self.heap.refresh_mirror(oi);
                            }
                            return;
                        }
                    }
                }
                #[cfg(feature = "safe-sandbox")]
                if let Some(plan) = self
                    .shape_key_plans
                    .get(after as usize)
                    .and_then(Option::as_ref)
                    .cloned()
                {
                    let pkey = plan.keys()[old_len].as_str();
                    if let HeapObj::Object(map) = self.heap.get_mut(oi) {
                        if map.slot_len() == old_len {
                            map.append_data_shaped(pkey, v, after, Some(plan.clone()));
                            self.heap.bump_version(oi);
                            if self.ic_obj_ok(oi) {
                                self.heap.refresh_mirror(oi);
                            }
                            return;
                        }
                    }
                }
            }
            Action::AppendShaped(after, old_len, slot) => {
                let before = match self.heap.get(oi) {
                    HeapObj::Object(m) => m.shape(),
                    _ => crate::shape::DICT,
                };
                if let Some(plan) = shape_key_plan(self, after) {
                    if plan.len() == old_len + 1 {
                        let key = plan.keys()[old_len].as_str();
                        #[cfg(not(feature = "safe-sandbox"))]
                        self.heap.ensure_slab_room_for_push(oi);
                        let committed = match self.heap.get_mut(oi) {
                            HeapObj::Object(map) if map.slot_len() == old_len => {
                                #[cfg(not(feature = "safe-sandbox"))]
                                {
                                    let borrow = crate::bytecode::plan_borrow_enabled();
                                    // SAFETY: VM's shape plans outlive the heap's maps.
                                    unsafe {
                                        map.append_data_planned(key, v, after, &plan, borrow);
                                    }
                                }
                                #[cfg(feature = "safe-sandbox")]
                                {
                                    map.append_data_shaped(key, v, after, Some(plan.clone()));
                                }
                                true
                            }
                            _ => false,
                        };
                        if committed {
                            self.init_prop_cache[slot] = (before, after);
                            self.heap.bump_version(oi);
                            if self.ic_obj_ok(oi) {
                                self.heap.refresh_mirror(oi);
                            }
                            return;
                        }
                    }
                }
            }
            Action::Slow => {}
        }
        let ks = self.key_of(k);
        if let HeapObj::Object(m) = self.heap.get_mut(oi) {
            m.define(&ks, v, crate::heap::PropAttr::data());
        }
        self.heap.bump_version(oi);
        if self.ic_obj_ok(oi) {
            self.heap.refresh_mirror(oi);
        }
    }

    /// The text of a literal's computed key that names the property as it
    /// stands: a flat well-formed string that is no internal key's spelling,
    /// or a symbol's own key. `init_data_prop_dyn_object` borrows exactly
    /// these; any other key (a number, a rope, a string with a lone
    /// surrogate) is converted first.
    #[inline]
    fn literal_key_text(&self, k: Value) -> Option<&str> {
        if !k.is_heap() {
            return None;
        }
        match self.heap.get(k.heap_index()) {
            HeapObj::Str(js) if js.is_wellformed() && !js.as_bytes().starts_with(b"@@") => {
                Some(js.as_str_wf())
            }
            HeapObj::Symbol { prop_key, .. } => Some(prop_key.as_str()),
            _ => None,
        }
    }

    /// [`Vm::literal_key_text`] of a constant, for Tier O
    /// (`OptCallees::const_key_texts`).
    #[cfg(jit_native)]
    pub(crate) fn const_key_text(&self, bits: u64) -> Option<Box<str>> {
        self.literal_key_text(Value::from_bits(bits)).map(Into::into)
    }

    /// The shapes the `FinalizeObjectKeyed` at `ip` of `func_id` has made
    /// with `count` keys, each with the address of its plan, for Tier O to
    /// make the literal whole when its keys are constants
    /// (`OptCallees::keyed_lits`). The address is of a copy boxed in
    /// `keyed_literal_pins` and never dropped: compiled code keeps it, and
    /// an entry of `shape_key_plans` moves when the table grows. The copy
    /// shares the plan's key list, so what borrows from either borrows the
    /// same allocation.
    #[cfg(jit_native)]
    pub(crate) fn keyed_literal_plans(&mut self, func_id: u32, ip: u32, count: u16) -> Vec<(u32, u64)> {
        let site = (((func_id as u64) << 32) | ip as u64).wrapping_add(1);
        let mut out: Vec<(u32, u64)> = Vec::new();
        let Some(lit) = self.keyed_literals.as_deref() else {
            return out;
        };
        for e in lit.made.iter() {
            if e.site != site || e.count != count as u32 || out.iter().any(|&(s, _)| s == e.shape) {
                continue;
            }
            let Some(plan) = self.shape_key_plans.get(e.shape as usize).and_then(Option::as_ref) else {
                continue;
            };
            if plan.len() != count as usize {
                continue;
            }
            let pin = self.keyed_literal_pins.entry(e.shape).or_insert_with(|| Box::new(plan.clone()));
            out.push((e.shape, &**pin as *const crate::bytecode::StaticKeyPlan as u64));
        }
        out
    }

    /// What tells one first key of a literal from another for the memo's
    /// place (`keyed_literal_slot`): a string's content hash, a symbol's
    /// heap index. `None` for a key `literal_key_text` has no text for.
    #[inline]
    fn literal_key_print(&self, k: Value) -> Option<u64> {
        if !k.is_heap() {
            return None;
        }
        match self.heap.get(k.heap_index()) {
            HeapObj::Str(js) if js.is_wellformed() && !js.as_bytes().starts_with(b"@@") => {
                Some(js.seeded_hash())
            }
            HeapObj::Symbol { .. } => Some(k.heap_index() as u64 | 1 << 63),
            _ => None,
        }
    }

    /// `FinalizeObjectKeyed`: the object of a literal's `count` staged keys
    /// (registers `key_base..`) and values (`key_base + count..`), defined in
    /// order as `InitDataPropDyn` defines each.
    ///
    /// A site's keys are most often the same every time, symbols and names a
    /// module declares once, and then so is the shape they make. The site
    /// remembers that shape. When each key it is given now spells the key
    /// the shape has at that place, the defines would make that shape again
    /// (they start from the empty shape, and the shape tree gives one answer
    /// for one run of keys), so the object is made whole from the shape's
    /// plan, as `FinalizeObject` makes a literal of static keys. The keys are
    /// compared by their text, never by which heap object holds them: a
    /// string a loop appends to keeps its place in the heap.
    pub(crate) fn finalize_object_keyed(
        &mut self,
        func_id: u32,
        ip: u32,
        base: usize,
        key_base: u16,
        count: u16,
    ) -> Value {
        let n = count as usize;
        let site = (((func_id as u64) << 32) | ip as u64).wrapping_add(1);
        // A site that gave up (its keys keep changing) builds at once.
        if let Some(lit) = self.keyed_literals.as_deref() {
            let tried = lit.tried[keyed_literal_site_slot(site)];
            if tried.0 == site && tried.1 >= KEYED_LITERAL_MISS_CAP {
                return self.finalize_object_keyed_build(base, key_base, count).0;
            }
        }
        let first = self.literal_key_print(self.get(base, key_base));
        let slot = keyed_literal_slot(site, first.unwrap_or(0));
        if n <= crate::bytecode::FINALIZE_STAGE_SLOTS && first.is_some() {
            if let Some(lit) = self.keyed_literals.as_deref() {
                for way in [slot, slot ^ 1] {
                    let e = lit.made[way];
                    if e.site != site || e.count != count as u32 {
                        continue;
                    }
                    let Some(plan) = self.shape_key_plans.get(e.shape as usize).and_then(Option::as_ref) else {
                        continue;
                    };
                    let keys = plan.keys();
                    if keys.len() != n
                        || !(0..n).all(|i| {
                            self.literal_key_text(self.get(base, key_base + i as u16))
                                == Some(keys[i].as_str())
                        })
                    {
                        continue;
                    }
                    let mut buf = [Value::UNDEFINED; crate::bytecode::FINALIZE_STAGE_SLOTS];
                    for (i, v) in buf[..n].iter_mut().enumerate() {
                        *v = self.get(base, key_base + count + i as u16);
                    }
                    // SAFETY: the VM's shape plans outlive the heap's maps,
                    // as for `append_data_planned` below.
                    #[cfg(not(feature = "safe-sandbox"))]
                    let idx = unsafe { self.heap.alloc_finalized_borrowed(plan, &buf[..n], e.shape) };
                    #[cfg(feature = "safe-sandbox")]
                    let idx = self.heap.alloc_finalized(plan, &buf[..n], e.shape);
                    self.realm_born(idx, self.obj_proto);
                    return Value::heap(idx);
                }
            }
        }
        self.finalize_object_keyed_slow(site, slot, first.is_some(), base, key_base, count)
    }

    /// The object of a `FinalizeObjectKeyed` block one define at a time:
    /// `NewObject`'s allocation, then `InitDataPropDyn`'s define a member.
    #[inline]
    fn finalize_object_keyed_build(&mut self, base: usize, key_base: u16, count: u16) -> (Value, u32) {
        let oi = self.heap.alloc_ctor_object(count as usize, None);
        // OrdinaryObjectCreate uses the current realm's %Object.prototype%.
        self.realm_born(oi, self.obj_proto);
        for i in 0..count {
            let k = self.get(base, key_base + i);
            let v = self.get(base, key_base + count + i);
            self.init_data_prop_dyn_object(oi, k, v);
        }
        (Value::heap(oi), oi)
    }

    /// [`Vm::finalize_object_keyed`] one define at a time, and the site's
    /// memo of the shape that made when the keys can be compared again: all
    /// of them borrowed texts, no two the same, and a plan for the shape.
    #[inline(never)]
    fn finalize_object_keyed_slow(
        &mut self,
        site: u64,
        slot: usize,
        first_text: bool,
        base: usize,
        key_base: u16,
        count: u16,
    ) -> Value {
        let n = count as usize;
        let (obj, oi) = self.finalize_object_keyed_build(base, key_base, count);
        let texts = first_text
            && (0..count).all(|i| self.literal_key_text(self.get(base, key_base + i)).is_some());
        // A site whose keys keep changing stops recording.
        let lit = self.keyed_literals.get_or_insert_with(|| {
            Box::new(KeyedLiterals {
                made: [KeyedLiteralMade::default(); KEYED_LITERAL_SLOTS],
                tried: [(0, 0); KEYED_LITERAL_SITES],
            })
        });
        let tried = &mut lit.tried[keyed_literal_site_slot(site)];
        if tried.0 != site {
            *tried = (site, 0);
        }
        if tried.1 >= KEYED_LITERAL_MISS_CAP {
            return obj;
        }
        tried.1 += 1;
        // What can be compared again: every key a borrowed text, no two the
        // same, default attributes, and a plan for the shape they made.
        let shape = match self.heap.get(oi) {
            HeapObj::Object(m)
                if texts
                    && n <= crate::bytecode::FINALIZE_STAGE_SLOTS
                    && m.slot_len() == n
                    && !m.may_deviate_attrs() =>
            {
                m.shape()
            }
            _ => return obj,
        };
        if shape == crate::shape::DICT || !shape_key_plan(self, shape).is_some_and(|p| p.len() == n) {
            return obj;
        }
        if let Some(lit) = self.keyed_literals.as_deref_mut() {
            // This place if it is free or this site's, else its neighbour
            // on the same terms, else this place.
            let free = |e: &KeyedLiteralMade| e.site == 0 || e.site == site;
            let way = if free(&lit.made[slot]) || !free(&lit.made[slot ^ 1]) {
                slot
            } else {
                slot ^ 1
            };
            lit.made[way] = KeyedLiteralMade {
                site,
                shape,
                count: count as u32,
            };
        }
        obj
    }

    /// Commit `InitDataProp` (`{ key: v }`) onto an ordinary `HeapObj::Object`
    /// at heap slot `oi`, reusing shared `shape_key_plans` when appending shaped
    /// keys so non-finalized object literals (e.g. after spread/computed keys)
    /// avoid `PropKeys::make_owned`, key string cloning, and `ObjMap::define`.
    pub(crate) fn init_data_prop_static_object(&mut self, oi: u32, key: &str, v: Value) {
        self.heap.write_barrier_val(oi, v);
        let (before, old_len, may_dev) = match self.heap.get(oi) {
            HeapObj::Object(m) => (m.shape(), m.slot_len(), m.may_deviate_attrs()),
            _ => {
                if let HeapObj::Object(m) = self.heap.get_mut(oi) {
                    m.define(key, v, crate::heap::PropAttr::data());
                }
                self.heap.bump_version(oi);
                return;
            }
        };
        if before != crate::shape::DICT {
            // Fast path: check cached `(before, key) -> after` transition first!
            // A hit proves `key` is absent from `before` (shapes have unique keys),
            // bypassing both `own_pos_in` and `shape::add`.
            let slot = init_prop_cache_slot(before, key);
            let (cb, ca) = self.init_prop_cache[slot];
            if cb == before && ca != 0 {
                #[cfg(not(feature = "safe-sandbox"))]
                if let Some(plan) = self.shape_key_plans.get(ca as usize).and_then(Option::as_ref) {
                    if plan.len() == old_len + 1 && plan.keys()[old_len].as_str() == key {
                        let pkey = plan.keys()[old_len].as_str();
                        self.heap.ensure_slab_room_for_push(oi);
                        if let HeapObj::Object(map) = self.heap.get_mut(oi) {
                            if map.slot_len() == old_len {
                                let borrow = crate::bytecode::plan_borrow_enabled();
                                // SAFETY: VM's shape plans outlive the heap's maps.
                                unsafe {
                                    map.append_data_planned(pkey, v, ca, plan, borrow);
                                }
                                self.heap.bump_version(oi);
                                #[cfg(feature = "jit")]
                                if self.ic_obj_ok(oi) {
                                    self.heap.refresh_mirror(oi);
                                }
                                return;
                            }
                        }
                    }
                }
                #[cfg(feature = "safe-sandbox")]
                if let Some(plan) = self
                    .shape_key_plans
                    .get(ca as usize)
                    .and_then(Option::as_ref)
                    .cloned()
                {
                    if plan.len() == old_len + 1 && plan.keys()[old_len].as_str() == key {
                        if let HeapObj::Object(map) = self.heap.get_mut(oi) {
                            if map.slot_len() == old_len {
                                map.append_data_shaped(key, v, ca, Some(plan));
                                self.heap.bump_version(oi);
                                #[cfg(feature = "jit")]
                                if self.ic_obj_ok(oi) {
                                    self.heap.refresh_mirror(oi);
                                }
                                return;
                            }
                        }
                    }
                }
            }
            let existing = if old_len == 0 {
                None
            } else {
                match self.heap.get(oi) {
                    HeapObj::Object(m) => {
                        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
                        {
                            crate::vm::ic::own_pos_in(&self.own_slot_cache, m, key)
                        }
                        #[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
                        {
                            m.pos(key)
                        }
                    }
                    _ => None,
                }
            };
            match existing {
                Some(i) if !may_dev => {
                    if let HeapObj::Object(m) = self.heap.get_mut(oi) {
                        m.set_val_at(i, v);
                    }
                    self.heap.init_overwrite_version(oi);
                    return;
                }
                None => {
                    if self.try_append_data_cached(oi, before, old_len, key, v) {
                        return;
                    }
                }
                Some(_) => {}
            }
        } else {
            let existing = match self.heap.get(oi) {
                HeapObj::Object(m) => m.pos(key),
                _ => None,
            };
            if let Some(i) = existing {
                if !may_dev {
                    if let HeapObj::Object(m) = self.heap.get_mut(oi) {
                        m.set_val_at(i, v);
                    }
                    self.heap.init_overwrite_version(oi);
                    return;
                }
            }
        }
        if let HeapObj::Object(m) = self.heap.get_mut(oi) {
            m.define(key, v, crate::heap::PropAttr::data());
        }
        self.heap.bump_version(oi);
        #[cfg(feature = "jit")]
        if self.ic_obj_ok(oi) {
            self.heap.refresh_mirror(oi);
        }
    }
}

/// Win64 helpers for array destructuring, array spread and a spread call in a
/// compiled region: `IterToArray` (`packed_args` = `src | count << 16`),
/// `ArrayAppend` (`arr | val << 16 | spread << 32`; the array's own bits come
/// back, stored over its register unchanged) and `CallSpread`
/// (`callee | args << 16`). Each runs the interpreter's code for the op; an
/// iterator, a getter or the callee is user code, so the call protocol
/// applies (a throw bails with the exception pending, the site refetches).
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_iter_to_array_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_spread_op_impl::<0>(caller_base_ptr, packed_fip, packed_args)
    })
}

/// Win64 helper for a compiled loop's back-edge once a collection is
/// requested: the interpreter's back-edge safe point (`maybe_gc`). While a
/// helper thread makes code it also looks whether some is finished: a loop
/// calling only compiled functions passes no other place that does. A loop
/// whose allocations all went through helpers that do not poll (a native
/// method's result, its capture strings) and whose calls were inlined had no
/// safe point at all: the heap grew by every object the loop made (4M slots
/// for a million `exec`s against the interpreter's 66K) and each allocation
/// appended to cold memory. Every live Value is in the register file, the
/// globals or a side table, as at the call helpers that already poll; the
/// caller refetches its pinned bases after the call.
///
/// # Safety
/// `vm` is a valid `*mut Vm` and the calling code holds no borrow of it.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_loop_gc_poll(vm: *mut core::ffi::c_void) {
    // SAFETY: as documented; the poll runs no user code.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if vm.heap.loop_poll.code {
        vm.jit.opt_poll();
        vm.jit_code_coming();
    }
    vm.maybe_gc();
}

/// Win64 helper for `IterToArray`'s probe (`bytecode::ITER_PROBE`): whether
/// Array iteration is the built-in one, as a boolean Value. Reads memoized
/// prototype slots only; no allocation and no user code, so no call protocol.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_iter_probe(vm: *mut core::ffi::c_void) -> u64 {
    // SAFETY: read-only view; the running code holds no conflicting borrow.
    let vm = unsafe { &*(vm as *const Vm) };
    Value::bool(vm.array_iter_pristine()).bits()
}

/// `Instr::ArgsObject`'s question for compiled code (`Vm::args_list_will_do`),
/// as a boolean Value. A pure read, so no call protocol.
///
/// # Safety
/// `vm` is a valid `*mut Vm` and `f_bits` a Value the running code holds.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_args_list_will_do(vm: *mut core::ffi::c_void, kind: u32, f_bits: u64) -> u64 {
    // SAFETY: read-only view; the running code holds no conflicting borrow.
    let vm = unsafe { &*(vm as *const Vm) };
    Value::bool(vm.args_list_will_do(kind as u8, Value::from_bits(f_bits))).bits()
}

/// Win64 helper for `RegExpLitProbe`: `Vm::regexp_literal_test_probe_known`
/// as a boolean Value, a pure read (no allocation, no user code), so no
/// call protocol. `SELF_CALL_DEOPT`, having done nothing, when the
/// literal's core must first be built: the interpreter replays the probe.
///
/// ABI: rcx=vm, edx=func_id, r8d=pattern constant, r9d=flags constant.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_lit_probe(
    vm: *mut core::ffi::c_void,
    func_id: u32,
    pat: u32,
    flg: u32,
) -> u64 {
    // SAFETY: read-only view; the running code holds no conflicting borrow.
    let vm = unsafe { &*(vm as *const Vm) };
    match vm.regexp_literal_test_probe_known(func_id, pat, flg) {
        Some(yes) => Value::bool(yes).bits(),
        None => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Win64 helper for `RegExpLitTest`'s direct lane: the literal's `test` on
/// the vehicle (`Vm::regexp_literal_test_fast`) for a primitive argument,
/// whose ToString runs no code. `SELF_CALL_DEOPT`, having done nothing,
/// for an object argument or whatever that declines; the emitter then
/// calls `jit_regexp_lit_test_ic`. A throw once the match has begun is
/// committed as `CALL_THREW`, `pending_throw` set, never to be replayed.
/// The match may allocate, so callers refetch pinned pointers after it.
///
/// ABI: rcx=vm, edx=func_id, r8=`pattern | flags << 32` (constant
/// indices), r9=argument bits.
///
/// # Safety
/// `vm` is the live `Vm`; operands are raw Value bits from the running frame.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_lit_test(
    vm: *mut core::ffi::c_void,
    func_id: u32,
    consts: u64,
    arg_bits: u64,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        let arg = Value::from_bits(arg_bits);
        if vm.is_object_value(arg) {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if arg.is_heap() && rx_lit_test_vehicle_enabled() {
            if let Some(bits) = regexp_lit_test_direct(vm, func_id, consts as u32, (consts >> 32) as u32, arg) {
                return bits;
            }
        }
        match vm.regexp_literal_test_fast(func_id, consts as u32, (consts >> 32) as u32, arg) {
            Ok(Some(v)) => v.bits(),
            Ok(None) => crate::codegen::SELF_CALL_DEOPT,
            Err(t) => vm.jit_thrown_to_sentinel(t),
        }
    })
}

/// The literal's `test` of a string by the route a RegExp held in a variable
/// takes (`d3_regexp_bool_core`), on the literal's own cached stand-in
/// (`Vm::regexp_lit_cached_vehicle`) where `Vm::regexp_literal_test_fast`
/// looks the literal up by key, twice when two literals alternate. `None`,
/// having changed nothing a program can see, when that route does not serve
/// the pattern or the prototype.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[inline(always)]
fn regexp_lit_test_direct(vm: &mut Vm, func_id: u32, pat: u32, flg: u32, arg: Value) -> Option<u64> {
    if !regexp_call_direct_enabled() {
        return None;
    }
    // A failed build throws from the other route, as it always has.
    let re_idx = vm.regexp_lit_cached_vehicle(func_id, pat, flg).ok()??;
    let HeapObj::RegExp(re) = vm.heap.get(re_idx) else { return None };
    let fbits = re.core.flag_bits;
    if fbits & (crate::vm::proxy_regexp::ITFB_GLOBAL | crate::vm::proxy_regexp::ITFB_STICKY) != 0 {
        return None;
    }
    if matches!(vm.heap.get(arg.heap_index()), HeapObj::Cons { .. }) {
        vm.heap.flatten(arg.heap_index());
    }
    if !matches!(vm.heap.get(arg.heap_index()), HeapObj::Str(_)) || !vm.regexp_exec_fast_ok(re_idx) {
        return None;
    }
    let bits = d3_regexp_bool_core(vm, re_idx, arg, fbits, Value::FALSE.bits());
    (bits != crate::codegen::SELF_CALL_DEOPT).then_some(bits)
}

/// Win64 helper for `RegExpLitTest` past its direct lane, `packed_args` =
/// `arg | pattern << 16 | flags << 40` (constant indices below 2^24, which
/// the emitter checks): the interpreter's arm
/// (`Vm::regexp_literal_test`), with the call protocol (the argument's
/// ToString and a replaced `exec` are user code).
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_lit_test_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_regexp_lit_test_impl(caller_base_ptr, packed_fip, packed_args)
    })
}

/// Win64 helper for `IterToArray` of a plain Array whose iteration is the
/// built-in one: the array itself, as `iter_to_array`'s positional arm
/// answers, with none of the call protocol (no allocation, no user code).
/// `SELF_CALL_DEOPT`, having done nothing, for anything else, which then
/// takes `jit_iter_to_array_ic`.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_iter_to_array_plain(
    vm: *mut core::ffi::c_void,
    src_bits: u64,
    count: u32,
) -> u64 {
    let src = Value::from_bits(src_bits);
    if !src.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: read-only view; the running code holds no conflicting borrow.
    let vm = unsafe { &*(vm as *const Vm) };
    let idx = src.heap_index();
    // A mapped `arguments` object's dense slots are refreshed by the general
    // route before they are read; it takes that route.
    if matches!(vm.heap.get(idx), HeapObj::Array(_))
        && (vm.arguments_objs.is_empty() || !vm.arguments_objs.contains_key(&idx))
        && vm.builtin_iter_fast(src, true)
        && !vm.pattern_reads_prototype(idx, count)
    {
        return src_bits;
    }
    crate::codegen::SELF_CALL_DEOPT
}

/// [`jit_iter_to_array_plain`] for an argument list (`bytecode::ITER_LIST`):
/// the Array itself when its elements are the list as they stand
/// (`Vm::is_spread_list`), else `SELF_CALL_DEOPT`, having done nothing.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_spread_list_plain(vm: *mut core::ffi::c_void, src_bits: u64) -> u64 {
    // SAFETY: exclusive view; the running code holds no conflicting borrow.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let src = Value::from_bits(src_bits);
    if vm.is_spread_list(src) {
        // The call reads the list through its mirror entry (`<stub:spread_dyn>`),
        // which an Array the interpreter made has not got yet.
        if !vm.heap.arr_mirror_live(src.heap_index()) {
            settle_arr_mirror_after_store(vm, src.heap_index());
        }
        return src_bits;
    }
    crate::codegen::SELF_CALL_DEOPT
}

/// The address of the plain-Array helper an `IterToArray` of `count` tries
/// before `jit_iter_to_array_ic`, `count` its third argument.
#[cfg(jit_native)]
pub(crate) fn iter_to_array_plain_helper(count: u32) -> i64 {
    if count == crate::bytecode::ITER_LIST {
        jit_spread_list_plain as *const () as i64
    } else {
        jit_iter_to_array_plain as *const () as i64
    }
}

/// Win64 helper for a non-spread `ArrayAppend` (`[a, ...b, x]`'s `x`): push
/// onto the literal under construction, as the interpreter's arm does. No
/// user code and no heap allocation, so no call protocol: returns the
/// array's bits, or `SELF_CALL_DEOPT` for anything but an Array.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_array_append_plain(
    vm: *mut core::ffi::c_void,
    arr_bits: u64,
    val_bits: u64,
) -> u64 {
    let arr = Value::from_bits(arr_bits);
    if !arr.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: exclusive view; the array's Vec is not cached across the call.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = arr.heap_index();
    if !matches!(vm.heap.get(idx), HeapObj::Array(_)) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // The interpreter's holder-grain barrier (see `Vm::array_append_op`).
    vm.heap.write_barrier(idx);
    vm.heap.array_push_val(idx, Value::from_bits(val_bits));
    arr_bits
}

/// Win64 helper for a spread `ArrayAppend` (`[...xs]`): bulk-extends `arr`
/// directly from a dense hole-free `Array` (including clean 1-hop `Array`
/// subclasses such as `NodeList`) or pristine `Set` without `catch_effectful_jit_u64`,
/// `maybe_gc`, or `call_depth` overhead. Returns `SELF_CALL_DEOPT` with zero
/// side effects on any decline, falling back to `jit_array_append_ic`.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_array_append_spread_plain(
    vm: *mut core::ffi::c_void,
    arr_bits: u64,
    val_bits: u64,
) -> u64 {
    let arr = Value::from_bits(arr_bits);
    let val = Value::from_bits(val_bits);
    if !arr.is_heap() || !val.is_heap() || !crate::vm::spread_array_fast_enabled() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: exclusive view; no heap slot allocation or JS execution runs here.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let aidx = arr.heap_index();
    let sidx = val.heap_index();
    if aidx == sidx || !matches!(vm.heap.get(aidx), HeapObj::Array(_)) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let is_dense_arr = vm.heap.arr_mirror_live(sidx)
        || (matches!(vm.heap.get(sidx), HeapObj::Array(_))
            && (vm.array_js_len.is_empty() || !vm.array_js_len.has(sidx))
            && (vm.arguments_objs.is_empty() || !vm.arguments_objs.has(sidx)));
    if is_dense_arr {
        if vm.arr_props.is_empty() || !vm.arr_props.has_bloom(sidx) {
            let raw_proto = vm.proto_of.raw_bits(sidx);
            let proto_ok = raw_proto == 0
                || vm.try_cache_arr_sub_proto(Value::from_bits(raw_proto));
            if proto_ok
                && vm.builtin_array_iter_pristine()
                && vm.extend_from_array(aidx, sidx).unwrap_or(false)
            {
                return arr_bits;
            }
        }
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if super::engine::set_spread_enabled()
        && matches!(vm.heap.get(sidx), HeapObj::Set(_))
        && vm.builtin_iter_fast(val, false)
    {
        let dead = vm.coll_dead_prefix(sidx);
        if vm.extend_from_set(aidx, sidx, dead).unwrap_or(false) {
            return arr_bits;
        }
    }
    crate::codegen::SELF_CALL_DEOPT
}

/// See [`jit_iter_to_array_ic`].
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_array_append_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_spread_op_impl::<1>(caller_base_ptr, packed_fip, packed_args)
    })
}

/// See [`jit_iter_to_array_ic`].
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_call_spread_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_spread_op_impl::<2>(caller_base_ptr, packed_fip, packed_args)
    })
}

/// Win64 helper for the key-list instructions in a compiled region:
/// `ObjectKeys` / `ObjectValues` / `ObjectEntries` (`Object.keys(o)` and
/// friends, ops 0-2, `packed_args` = `obj | callee << 16 | this << 32`),
/// `ForInKeys` (op 3, the for-in key snapshot, `obj`) and `LenOf` (op 4,
/// `obj`), the op in bits 56..64. Each runs the interpreter's code for the
/// instruction; a replaced `Object.keys`, a Proxy trap or a getter is user
/// code, so the call protocol applies.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_obj_enum_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    _packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_obj_enum_impl(caller_base_ptr, packed_args)
    })
}

/// Win64 helper for `GlobalFn` (`Number(x)`, `Boolean(x)`, `parseInt(s, r)`,
/// `parseFloat(s)`, `isNaN(x)`, `isFinite(x)` and `String(x)`) in a Tier C
/// body, `packed_args` = `callee | arg_base << 16 | argc << 32 | op << 48`:
/// the interpreter's value (`Vm::global_fn_value`), with the call protocol
/// (coercion runs `valueOf`/`toString`). A callee that is no longer the
/// intrinsic declines with nothing done, for the interpreter's call.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_global_fn_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_global_fn_impl(caller_base_ptr, packed_fip, packed_args)
    })
}

/// Win64 helper for a private name in compiled code: a read `o.#x`
/// (`GetProp`, op 0), a write `o.#x = v` (`SetPrivate`, op 1) and a field
/// initializer's add (`SetProp`, op 2). `packed_args` = `obj | val << 16 |
/// name << 32 | op << 56`. A read returns the value; a write returns `val`'s
/// own bits, stored back over its register unchanged.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_private_prop_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    // The site's way-0 field first, in this small frame: inlined beside the
    // general path, every access paid that path's ten xmm saves and restores
    // and eight pushes, a third of the helper's instructions.
    #[cfg(not(feature = "safe-sandbox"))]
    {
        // SAFETY: as the general path's.
        let hit = unsafe { (*(vm as *mut Vm)).jit_private_way0_hit(caller_base_ptr, packed_fip, packed_args) };
        if let Some(bits) = hit {
            return bits;
        }
    }
    jit_private_prop_general(vm, caller_base_ptr, packed_fip, packed_args)
}

#[cfg(jit_native)]
#[inline(never)]
fn jit_private_prop_general(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_private_prop_impl(caller_base_ptr, packed_fip, packed_args)
    })
}

/// Win64 helper for `NewRegExp` (a regular expression literal, `RegExp(p,
/// f)` or `new RegExp(p, f)`) in a Tier C body, `packed_args` = `pattern |
/// flags << 16 | is_construct << 32`: the interpreter's value
/// (`Vm::new_regexp_value`), with the call protocol (`@@match`, `source`,
/// `flags` and a pattern's `toString` are user code).
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_new_regexp_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_new_regexp_impl(caller_base_ptr, packed_fip, packed_args)
    })
}

/// Win64 helper for three object-literal instructions in compiled code:
/// `ObjectSpread` (`{ ...src }`, op 0, `packed_args` = `target | src << 16`),
/// `InitDataProp` (a literal's named data property after a spread or a
/// computed key, op 1, `obj | val << 16 | name << 32`) and
/// `FinalizeObjectKeyed` (a literal whose first key is computed, op 2,
/// `key_base | count << 16`), the op in bits 56..64. Each runs the
/// interpreter's code; the spread's getters (and a Proxy's traps) are user
/// code, so the call protocol applies. The literal's own bits come back,
/// stored over its register: unchanged for the first two, the new object
/// for the third.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_obj_init_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_obj_init_impl(caller_base_ptr, packed_fip, packed_args)
    })
}

/// Set in `jit_load_class_value_ic`'s `packed_args` by a Tier C body, whose
/// activation, not the top frame, says which code is running.
#[cfg(jit_native)]
pub(crate) const LOAD_CLASS_FROM_TIER_C: u64 = 1 << 63;

/// Win64 helper for `LoadClassValue` (a method naming its own class, as in
/// `return new Vec(...)` inside `class Vec`) in a compiled region or Tier C
/// body: the class value of the class id in `packed_args`'s low bits for the
/// running code (`class_value_for`), through a decorator's replacement, as
/// the interpreter's arm reads it. Before the class value exists (its TDZ)
/// the ReferenceError is thrown through the call protocol.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_load_class_value_ic(
    vm: *mut core::ffi::c_void,
    _caller_base_ptr: *const u64,
    _packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        let class_id = packed_args as u32;
        let fid = (_packed_fip >> 32) as u32;
        // A repeated class is resolved through the running callee's brand
        // chain (`class_value_for`): a Tier C body (which sets
        // `LOAD_CLASS_FROM_TIER_C`) through its activation's callee, a loop
        // region through this function's own top frame, and anything else
        // declines to the interpreter.
        let resolved = if !vm.class_repeated(class_id) {
            vm.class_value_for(class_id)
        } else if packed_args & LOAD_CLASS_FROM_TIER_C != 0 {
            match vm.jit_tierc_callee_of(fid) {
                Some(callee) => vm.class_value_for_callee(class_id, callee),
                None => return crate::codegen::SELF_CALL_DEOPT,
            }
        } else if vm.frames.last().is_some_and(|f| f.func == fid) {
            vm.class_value_for(class_id)
        } else {
            return crate::codegen::SELF_CALL_DEOPT;
        };
        match resolved {
            Some(v) => match vm.heap.get(v.heap_index()) {
                HeapObj::Class(c) => match &c.dec {
                    Some(d) if d.replacement.is_heap() => d.replacement.bits(),
                    _ => v.bits(),
                },
                _ => v.bits(),
            },
            None => vm.jit_thrown_to_sentinel(Thrown::from_static("ReferenceError: class binding accessed before initialization")),
        }
    })
}

/// Win64 helper for `SuperGet` (`super.name`) in a Tier C body, `packed_args`
/// = `home_class_id | name << 32` (`Vm::jit_super_get_impl`). An inherited
/// getter is user code, so the call protocol applies.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_super_get_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_super_get_impl(caller_base_ptr, packed_fip, packed_args)
    })
}

/// Win64 helper for `#x in obj` (`HasProp` with `brand`) in a Tier C body,
/// `packed_args` = `obj | key << 16` (`Vm::jit_private_in_impl`).
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_private_in_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_private_in_impl(caller_base_ptr, packed_fip, packed_args)
    })
}

/// Win64 helper for the iterator-protocol instructions in a compiled region,
/// outside the scalar matchAll plan: `GetIterator` (op 0, `packed_args` =
/// `src`), `IterPrime` (1, `iter`), `IterClose` (2, `iter`), `IterCloseQuiet`
/// (3, `iter`) and `IterCloseFinally` (4, `iter | kind_reg << 16`), the op in
/// bits 56..64. Each runs the interpreter's arm: `@@iterator`, a user
/// iterator's `next` getter and its `return()` are user code, so the call
/// protocol applies. The close forms hand back the iterator's own bits.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_iter_op_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_iter_op_impl(caller_base_ptr, packed_fip, packed_args)
    })
}

/// Win64 helper for a `StaticFn` (`Object.assign`, `String.fromCharCode`,
/// `Array.of`, `Object.fromEntries`, the `Promise` statics,
/// `Object.defineProperty` and its siblings) in a compiled region or Tier C
/// body: the interpreter's arm for the instruction at `packed_fip`, read
/// from the function's bytecode. A replaced static is called, and several
/// intrinsics run user code (getters, setters, thenables, a Proxy's
/// traps), so the call protocol applies.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_static_fn_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    _packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_static_fn_impl(caller_base_ptr, packed_fip)
    })
}

/// Win64 helper for `ArrayCtor` (`Array(...)`, `new Array(...)`, and the
/// engine's own array creation) in a compiled region: the interpreter's arm
/// (`packed_args` = `callee | arg_base << 16 | is_construct << 32`, callee
/// `0xFFFF` for none). A replaced `Array` is user code: the call protocol.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_array_ctor_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    _packed_fip: u64,
    packed_args: u64,
    argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_array_ctor_impl(caller_base_ptr, packed_args, argc as u16)
    })
}

/// Win64 helper for `ToStr` (a template literal's `${v}`) in a compiled region
/// or Tier C body: `Vm::to_concat_piece` on register `packed_args & 0xFFFF`.
/// An object's `toString`/`valueOf` (or `@@toPrimitive`) is user code, so the
/// call protocol applies: a throw bails, the call site refetches afterwards.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_to_str_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    _packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_to_str_impl(caller_base_ptr, packed_args)
    })
}

/// Win64 helper for `InstanceOfDyn` (`v instanceof c`) in a compiled region
/// or Tier C body: `Vm::instance_of_op` on the two registers r9 names,
/// `(ctor_reg<<16)|val_reg`. A `@@hasInstance` method, a prototype getter or
/// a Proxy trap can run user code, so the call protocol applies: a throw
/// bails, and the call site refetches afterwards.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_instanceof_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    _argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_region_instanceof_impl(caller_base_ptr, packed_fip, packed_args)
    })
}

/// Win64 helper for a captured-reference `CallWithThis`: resolve the exact
/// callable held in `callee_reg` through the ordinary call IC, and invoke it
/// with the exact value held in `this_reg`. No property name or receiver shape
/// participates in target selection. r9 packs
/// `(this_reg<<32)|(callee_reg<<16)|arg_base`; the result/deopt/throw protocol
/// is identical to [`jit_call_ic`].
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_call_with_this_ic(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        let reg = |r: u64| *caller_base_ptr.add(r as u16 as usize);
        let this = Value::from_bits(reg(packed_args >> 32));
        let args = caller_base_ptr.add(packed_args as u16 as usize);
        if let Some(bits) = vm.jit_promise_then_call(this, reg(packed_args >> 16), args, argc) {
            return bits;
        }
        vm.jit_region_call_impl(caller_base_ptr, packed_fip, packed_args, argc as u16, 2)
    })
}

env_off_switch! {
    /// `ZIPP_NO_NATIVE_CALL_OWN_FAST=1`: disables direct dispatch for
    /// `Array.prototype.*.call(arr, ...)` and `String.prototype.*.call(str, ...)`
    /// in `jit_call_with_this_cross`.
    #[cfg(jit_native)]
    #[inline]
    fn native_call_own_fast_enabled() = "ZIPP_NO_NATIVE_CALL_OWN_FAST"
}

/// A captured map followed by a proven short-array exit (Tier O).
/// The member name is only a hint. Check the captured function itself, and
/// leave custom receivers, realms and pending GC to the ordinary call.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_map_length_exit(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    argc: u32,
) -> u64 {
    #[cfg(not(feature = "safe-sandbox"))]
    if argc == 1 && arr_callback_direct_enabled() {
        // SAFETY: same ABI and pinned register window as jit_call_with_this_cross.
        let result = catch_effectful_jit_u64(|| unsafe {
            use crate::codegen::SELF_CALL_DEOPT as DECLINE;
            let recv = Value::from_bits(*caller_base_ptr.add((packed_args >> 32) as u16 as usize));
            let callee = Value::from_bits(*caller_base_ptr.add((packed_args >> 16) as u16 as usize));
            let cb = Value::from_bits(*caller_base_ptr.add(packed_args as u16 as usize));
            let vm = &mut *(vm as *mut Vm);
            if !recv.is_heap() || !callee.is_heap() || vm.heap.gc_requested() || vm.gc_stress
                || vm.at_call_cap() || vm.jit.metered()
            {
                return DECLINE;
            }
            let idx = recv.heap_index();
            if !vm.heap.arr_mirror_live(idx) || vm.proto_of.has(idx)
                || (!vm.arguments_objs.is_empty() && vm.arguments_objs.contains_key(&idx))
                || !matches!(*vm.heap.get(callee.heap_index()),
                    HeapObj::Native(id) if vm.captured_own_method(id, true) == Some("map"))
                || vm.array_cb_lane(idx, "map").is_none()
            {
                return DECLINE;
            }
            super::builtins::builtin_stats_count(vm, recv, "map");
            match vm.array_each_plain::<true>(idx, cb, super::EachMode::Map, Value::UNDEFINED) {
                Ok(Some(v)) => v.bits(),
                Ok(None) => DECLINE,
                Err(t) => vm.jit_thrown_to_sentinel(t),
            }
        });
        if result != crate::codegen::SELF_CALL_DEOPT {
            return result;
        }
    }
    jit_call_with_this_cross(vm, caller_base_ptr, packed_fip, packed_args, argc)
}

/// [`jit_call_with_this_ic`] that first makes the call native to native
/// (`jit_cross_call_impl`, the B83 route, with the captured receiver as
/// `this`), for the general route of a compiled `CallWithThis` site: the
/// callee its leaf inline or emitted arms do not name (collections.ts's
/// `this.cmp(a, b)` in a queue built with a second comparator after the
/// first one's phase compiled the site) went through the windowed call.
/// The receiver must be an ordinary object, which binds as itself for a
/// strict and a sloppy callee alike (an arrow ignores it); any other
/// receiver, and everything the cross call declines before an effect, take
/// the IC route. `ZIPP_NO_CWT_CROSS=1` takes it always. ABI and protocol as
/// [`jit_call_with_this_ic`].
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_call_with_this_cross(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed_args: u64,
    argc: u32,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        let this_reg = (packed_args >> 32) as u16 as usize;
        let callee_reg = (packed_args >> 16) as u16 as usize;
        let arg_base = packed_args as u16;
        let this = Value::from_bits(*caller_base_ptr.add(this_reg));
        let callee_bits = *caller_base_ptr.add(callee_reg);
        let callee = Value::from_bits(callee_bits);
        if let Some(bits) = vm.jit_promise_then_call(this, callee_bits, caller_base_ptr.add(arg_base as usize), argc) {
            return bits;
        }
        // Direct captured Array/String builtin fast path (`arr.map(fn)`,
        // `arr.filter(fn)`, `arr.forEach(fn)`, `s.split(...)` called via
        // `CallWithThis`): skips `note_call_fallback` + `jit_region_call_impl`
        // dispatch cascade and enters `captured_own_call` directly.
        if this.is_heap() && callee.is_heap() {
            if let HeapObj::Native(nid) = *vm.heap.get(callee.heap_index()) {
                let is_arr = match vm.heap.get(this.heap_index()) {
                    HeapObj::Array(_) => Some(true),
                    HeapObj::Str(_) => Some(false),
                    HeapObj::Generator(_) if nid == crate::vm::native::GEN_NEXT && vm.realm_global_objs.is_empty() => {
                        if vm.at_call_cap() {
                            vm.osr_deopt_exempt = true;
                            return crate::codegen::SELF_CALL_DEOPT;
                        }
                        vm.maybe_gc();
                        let sent = if argc == 0 {
                            Value::UNDEFINED
                        } else {
                            Value::from_bits(*caller_base_ptr.add(arg_base as usize))
                        };
                        return vm.jit_gen_next(this.heap_index(), sent);
                    }
                    _ => None,
                };
                if let Some(is_arr) = is_arr {
                    if let Some(own) = vm.captured_own_method(nid, is_arr) {
                        if vm.at_call_cap() {
                            vm.osr_deopt_exempt = true;
                            return crate::codegen::SELF_CALL_DEOPT;
                        }
                        vm.maybe_gc();
                        let regs_base = vm.regs.as_ptr() as *const u64;
                        let base = caller_base_ptr.offset_from(regs_base) as usize;
                        match vm.captured_own_call(this, own, is_arr, base, arg_base, argc as u16) {
                            Ok(Some(v)) => return v.bits(),
                            Ok(None) => {}
                            Err(t) => return vm.jit_thrown_to_sentinel(t),
                        }
                    }
                }
            }
            // Direct `NativeFn.call(recv, ...args)` for captured boot Array/String
            // methods (e.g. `replace.call(str, re, fn)`, `reduce.call(arr, fn, init)`):
            // skips `Function.prototype.call` + `call_value` + `call_native`.
            if native_call_own_fast_enabled()
                && callee_bits == vm.fn_call_native_bits
                && argc >= 1
            {
                if let HeapObj::Native(nid) = *vm.heap.get(this.heap_index()) {
                    let args = caller_base_ptr.add(arg_base as usize);
                    let real_this = Value::from_bits(*args);
                    if argc <= 3 && vm.native_quick_ok() {
                        let arg = |i: u32| if i < argc { Value::from_bits(*args.add(i as usize)) } else { Value::UNDEFINED };
                        if let Some(v) = vm.native_direct(nid, real_this, arg(1), arg(2), argc as u16 - 1) {
                            return v.bits();
                        }
                    }
                    if real_this.is_heap() {
                        let is_arr = match vm.heap.get(real_this.heap_index()) {
                            HeapObj::Array(_) => Some(true),
                            HeapObj::Str(_) | HeapObj::Cons { .. } => Some(false),
                            _ => None,
                        };
                        if let Some(is_arr) = is_arr {
                            if let Some(own) = vm.captured_own_method(nid, is_arr) {
                                if !matches!(
                                    own,
                                    "toString" | "valueOf" | "toLocaleString" | "toJSON"
                                ) {
                                    if vm.at_call_cap() {
                                        vm.osr_deopt_exempt = true;
                                        return crate::codegen::SELF_CALL_DEOPT;
                                    }
                                    vm.maybe_gc();
                                    let real_argc = (argc - 1) as usize;
                                    let regs_base = vm.regs.as_ptr() as *const u64;
                                    let base = caller_base_ptr.offset_from(regs_base) as usize;
                                    let rest_start = base + arg_base as usize + 1;
                                    if !is_arr {
                                        if own == "replace"
                                            && real_argc == 2
                                            && super::proxy_regexp::string_regexp_call_direct_enabled()
                                        {
                                            let arg0 = vm.regs[rest_start];
                                            let arg1 = vm.regs[rest_start + 1];
                                            match vm.string_regexp_call_direct(
                                                this,
                                                real_this,
                                                arg0,
                                                arg1,
                                                crate::bytecode::RegExpMethod::Replace,
                                                true,
                                            ) {
                                                Ok(Some(v)) => return v.bits(),
                                                Ok(None) => {}
                                                Err(t) => return vm.jit_thrown_to_sentinel(t),
                                            }
                                        }
                                        super::builtins::builtin_stats_count(vm, real_this, own);
                                        let mut stackbuf = [Value::UNDEFINED; 8];
                                        let heapbuf: Vec<Value>;
                                        let rest: &[Value] = if real_argc <= stackbuf.len() {
                                            for i in 0..real_argc {
                                                stackbuf[i] = vm.regs[rest_start + i];
                                            }
                                            &stackbuf[..real_argc]
                                        } else {
                                            heapbuf = (0..real_argc)
                                                .map(|i| vm.regs[rest_start + i])
                                                .collect();
                                            &heapbuf
                                        };
                                        let res = if matches!(
                                            own,
                                            "replace"
                                                | "replaceAll"
                                                | "split"
                                                | "match"
                                                | "search"
                                                | "matchAll"
                                        ) {
                                            vm.string_symbol_method(real_this, own, rest).map(Some)
                                        } else {
                                            vm.string_method(real_this.heap_index(), own, rest)
                                        };
                                        match res {
                                            Ok(Some(v)) => return v.bits(),
                                            Ok(None) => {}
                                            Err(t) => return vm.jit_thrown_to_sentinel(t),
                                        }
                                    } else {
                                        let idx = real_this.heap_index();
                                        let copy_safe = !matches!(own, "slice" | "concat")
                                            || ((vm.arr_props.is_empty() || !vm.arr_props.has(idx))
                                                && (vm.proto_of.is_empty()
                                                    || vm.proto_of.raw_bits(idx) == 0
                                                    || vm.proto_of.raw_bits(idx)
                                                        == Value::heap(vm.arr_proto).bits()));
                                        if copy_safe {
                                            super::builtins::builtin_stats_count(
                                                vm, real_this, own,
                                            );
                                            let mut stackbuf = [Value::UNDEFINED; 8];
                                            let heapbuf: Vec<Value>;
                                            let rest: &[Value] = if real_argc <= stackbuf.len() {
                                                for i in 0..real_argc {
                                                    stackbuf[i] = vm.regs[rest_start + i];
                                                }
                                                &stackbuf[..real_argc]
                                            } else {
                                                heapbuf = (0..real_argc)
                                                    .map(|i| vm.regs[rest_start + i])
                                                    .collect();
                                                &heapbuf
                                            };
                                            let res = if let Some(lane) = vm.array_cb_lane(idx, own)
                                            {
                                                vm.array_cb_run(idx, lane, rest)
                                            } else {
                                                vm.array_method(idx, own, rest)
                                            };
                                            match res {
                                                Ok(Some(v)) => return v.bits(),
                                                Ok(None) => {}
                                                Err(t) => return vm.jit_thrown_to_sentinel(t),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        // A builtin with its receiver given (`add.call(set, v)`, a captured
        // `push`): no recompile finds a lane for one, so it is not counted.
        if callee.is_heap() {
            if let HeapObj::Native(nid) = *vm.heap.get(callee.heap_index()) {
                if let Some(r) = vm.jit_native_this_call(nid, this, caller_base_ptr, arg_base, argc as u16) {
                    return r;
                }
            }
        }
        // The site's planned lanes missed: past a threshold the body is
        // recompiled from the cache as it is now.
        vm.jit.note_call_fallback((packed_fip >> 32) as u32, packed_fip as u32);
        if crate::codegen::cwt_cross_enabled()
            && this.is_heap()
            && matches!(
                vm.heap.get(this.heap_index()),
                HeapObj::Object(_) | HeapObj::Array(_)
            )
        {
            let func_id = (packed_fip >> 32) as u32;
            let caller_regs = u64::from(vm.func(func_id as usize).reg_count.max(1));
            let packed = u64::from(argc) | (caller_regs << 16);
            let r = vm.jit_cross_call_impl::<false>(
                caller_base_ptr,
                caller_base_ptr.add(arg_base as usize),
                packed,
                callee_bits,
                Some(this),
            );
            if r != crate::codegen::SELF_CALL_DEOPT {
                return r;
            }
        }
        vm.jit_region_call_impl(caller_base_ptr, packed_fip, packed_args, argc as u16, 2)
    })
}

/// Win64 helper: full `===` for a region `Eq`/`Ne` whose operands are
/// non-interned heap values (multi-char strings, objects, BigInts…). Read-only
/// and side-effect-free — never deopts, never runs user code. Returns 0/1.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_strict_eq(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let va = Value::from_bits(a_bits);
    let vb = Value::from_bits(b_bits);
    let eq = crate::vm::collections::strict_eq(&vm.heap, va, vb);
    if va.is_heap() && vb.is_heap() {
        // Pin flat strings (length-only for inline SSO / non-ASCII, raw byte
        // ptr for heap-backed ASCII — zero allocation) so subsequent compares
        // hit the inline length/byte fast path in `emit_strict_eq_stub`.
        vm.heap.pin_ascii_str_mirror(va.heap_index(), false);
        vm.heap.pin_ascii_str_mirror(vb.heap_index(), false);
    }
    eq as u64
}

/// Win64 helper: a relational op on two strings, `op` 0 to 3 for `<`, `<=`,
/// `>`, `>=`. Returns 0/1, or 2 when they are not both strings, which the
/// interpreter owns (ToPrimitive and the rest). Reads the heap, and never
/// allocates on it or runs user code.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_relational(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
    op: u32,
) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    let va = Value::from_bits(a_bits);
    let vb = Value::from_bits(b_bits);
    let order = if let Some(o) = vm.bigint_ref_cmp(va, vb) {
        o
    } else if let Some(o) = vm.str_relational(va, vb) {
        o
    } else if let Some(x) = vm.bigint_val(va) {
        if vb.is_number() {
            match x.cmp_f64(vb.as_f64()) {
                Some(o) => o,
                None => return 0,
            }
        } else {
            return 2;
        }
    } else if let Some(y) = vm.bigint_val(vb) {
        if va.is_number() {
            match y.cmp_f64(va.as_f64()) {
                Some(o) => o.reverse(),
                None => return 0,
            }
        } else {
            return 2;
        }
    } else {
        return 2;
    };
    let answer = match op {
        0 => order.is_lt(),
        1 => order.is_le(),
        2 => order.is_gt(),
        _ => order.is_ge(),
    };
    answer as u64
}

/// Win64 helper: full JS truthiness for a region `Not` / `JumpIfFalse/True`
/// whose operand isn't Int/Bool (doubles incl. NaN/±0, heap values incl. empty
/// strings and [[IsHTMLDDA]], null/undefined). Read-only; returns 0/1.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_truthy(vm: *mut core::ffi::c_void, bits: u64) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    vm.truthy(Value::from_bits(bits)) as u64
}

/// Read-only Win64 helper for a non-directly-routable `LoadGlobalOrUndefined`
/// (e.g. `typeof window !== 'undefined'`). Returns the live global value or
/// `Value::UNDEFINED` when proven absent on `globalThis` and its plain
/// prototype chain, or `SELF_CALL_DEOPT` if an own/inherited property or Proxy
/// requires interpreter resolution (allocates nothing, runs no user code).
#[cfg(jit_native)]
#[inline]
fn global_proto_chain_clean_for(vm: &Vm, name: &str) -> bool {
    let mut cur = vm.global_this;
    for _ in 0..16 {
        let next = match vm.proto_of.get_copied(cur) {
            Some(p) if p.is_heap() => p.heap_index(),
            Some(_) => return true,
            None if vm.obj_proto == 0 || cur == vm.obj_proto => return true,
            None => vm.obj_proto,
        };
        match vm.heap.get(next) {
            HeapObj::Object(pm) if !pm.is_ctor && pm.class.is_none() => {
                if pm.pos(name).is_some() {
                    return false;
                }
            }
            _ => return false,
        }
        cur = next;
    }
    false
}

#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_load_global_or_undef(
    vm: *mut core::ffi::c_void,
    idx: u32,
) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    let Some(&v) = vm.globals.get(idx as usize) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    if !v.is_uninitialized() {
        if vm.global_route_epoch != 0 && vm.global_real_own_route(idx) {
            if let Some(name) = vm.global_slot_name_ref(idx) {
                if vm.global_name_is_lexical(name) {
                    return v.bits();
                }
                if vm.global_this != 0 {
                    if let HeapObj::Object(gm) = vm.heap.get(vm.global_this) {
                        if let Some(pos) = gm.pos(name) {
                            if !gm.is_accessor_at(pos) {
                                return gm.val_at(pos).bits();
                            }
                        }
                    }
                }
            }
            return crate::codegen::SELF_CALL_DEOPT;
        }
        return v.bits();
    }
    let Some(name) = vm.global_slot_name_ref(idx) else {
        return Value::UNDEFINED.bits();
    };
    if vm.global_this == 0 {
        return Value::UNDEFINED.bits();
    }
    let HeapObj::Object(gm) = vm.heap.get(vm.global_this) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    if let Some(pos) = gm.pos(name) {
        if !vm.global_name_is_lexical(name) && !gm.is_accessor_at(pos) {
            return gm.val_at(pos).bits();
        }
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if global_proto_chain_clean_for(vm, name) {
        return Value::UNDEFINED.bits();
    }
    crate::codegen::SELF_CALL_DEOPT
}

/// Read-only Win64 helper for a non-directly-routable `LoadGlobal` (e.g. a
/// `globalThis.X` own data property, a virtual global like `undefined`/`NaN`,
/// or the untaken `&& defaultView === window` branch beside `typeof window !== 'undefined'`).
/// Returns the resolved value without bailing when pure/read-only, else
/// `SELF_CALL_DEOPT` so the interpreter runs getters, Proxy traps, or throws
/// `ReferenceError`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_load_global_slow(
    vm: *mut core::ffi::c_void,
    idx: u32,
) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    let Some(&v) = vm.globals.get(idx as usize) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    if !v.is_uninitialized() {
        if vm.global_route_epoch == 0 || !vm.global_real_own_route(idx) {
            return v.bits();
        }
        if let Some(name) = vm.global_slot_name_ref(idx) {
            if vm.global_name_is_lexical(name) {
                return v.bits();
            }
            if vm.global_this != 0 {
                if let HeapObj::Object(gm) = vm.heap.get(vm.global_this) {
                    if let Some(pos) = gm.pos(name) {
                        if !gm.is_accessor_at(pos) {
                            return gm.val_at(pos).bits();
                        }
                    }
                }
            }
        }
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let Some(name) = vm.global_slot_name_ref(idx) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    if vm.global_name_is_lexical(name) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if vm.global_this != 0 {
        let HeapObj::Object(gm) = vm.heap.get(vm.global_this) else {
            return crate::codegen::SELF_CALL_DEOPT;
        };
        if let Some(pos) = gm.pos(name) {
            if !gm.is_accessor_at(pos) {
                return gm.val_at(pos).bits();
            }
            return crate::codegen::SELF_CALL_DEOPT;
        }
        if !global_proto_chain_clean_for(vm, name) {
            return crate::codegen::SELF_CALL_DEOPT;
        }
    }
    if let Some(val) = vm.global_by_name(name) {
        return val.bits();
    }
    crate::codegen::SELF_CALL_DEOPT
}

/// Win64 helper: the `PROP_VIA_IC` continuation for a region `GetProp` whose
/// miss helper found an accessor or a class-instance receiver. Consults the
/// interpreter's per-site property IC (`ic_get_prop`) and frame-calls a plain
/// getter to completion. Returns the value bits, `SELF_CALL_DEOPT` (no IC
/// resolution — the interpreter re-executes the op), or `CALL_THREW`. The
/// calling region re-derives r13/r14 afterwards (user code may have run).
/// ABI: rcx=vm, rdx=caller window base, r8=(func_id<<32)|ip, r9=(name<<32)|obj_reg.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_get_prop_slow(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed2: u64,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_prop_slow_impl(caller_base_ptr, packed_fip, packed2, false)
    })
}

/// The `SetProp` sibling of [`jit_get_prop_slow`] (setter frame call; returns
/// 0 when the store completed). r9=(name<<32)|(obj_reg<<16)|val_reg.
///
/// # Safety
/// As [`jit_call_method_ic`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_set_prop_slow(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed2: u64,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_prop_slow_impl(caller_base_ptr, packed_fip, packed2, true)
    })
}

/// Win64 helper: an ACCESSOR-way HIT for a region `GetProp` (B114). The probe
/// matched a way tagged `IC_ACC_TAG` — receiver identity, receiver version and
/// every hop version are live — so the resolution is KNOWN to be an accessor:
/// dispatch the getter directly, skipping `jit_get_prop_miss`'s 8-way-miss +
/// rediscovery round trip. `entry` (5th argument, on the stack) is the matched
/// way's address inside `vm.jit.ic_table`. Returns the value bits,
/// `SELF_CALL_DEOPT`, or `CALL_THREW`; the calling region re-derives r13/r14
/// afterwards (user code may have run). Other args as [`jit_get_prop_slow`].
///
/// # Safety
/// As [`jit_call_method_ic`]; `entry` points at a live `IcEntry` of
/// `vm.jit.ic_table` (the probe's way cursor).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_get_prop_acc(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed2: u64,
    entry: *const crate::codegen::IcEntry,
) -> u64 {
    icstats::acc_hit(false);
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_prop_acc_impl(caller_base_ptr, packed_fip, packed2, entry, false)
    })
}

/// The `SetProp` sibling of [`jit_get_prop_acc`] (setter dispatch; returns 0
/// when the store completed). r9 = (name<<32)|(obj_reg<<16)|val_reg.
///
/// # Safety
/// As [`jit_get_prop_acc`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_set_prop_acc(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed2: u64,
    entry: *const crate::codegen::IcEntry,
) -> u64 {
    icstats::acc_hit(true);
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_prop_acc_impl(caller_base_ptr, packed_fip, packed2, entry, true)
    })
}

/// Win64 helper: a compiled `GetProp`'s accessor lane (`codegen::AccLane`)
/// whose emitted guards held — receiver shape, first prototype link, hop
/// versions (`Vm::jit_acc_lane_impl`). `lane` (5th argument, on the stack)
/// is the lane, leaked with its function's plan. Returns the value bits,
/// `SELF_CALL_DEOPT` or `CALL_THREW`; the caller re-derives r13/r14 after.
///
/// # Safety
/// As [`jit_get_prop_acc`]; `lane` points at a leaked `AccLane`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_acc_lane_get(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed2: u64,
    lane: *const crate::codegen::AccLane,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_acc_lane_impl(caller_base_ptr, packed_fip, packed2, &*lane, false)
    })
}

/// The `SetProp` sibling of [`jit_acc_lane_get`]: 0 when the store
/// completed. `packed2` = `name << 32 | obj << 16 | val`.
///
/// # Safety
/// As [`jit_acc_lane_get`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_acc_lane_set(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    packed_fip: u64,
    packed2: u64,
    lane: *const crate::codegen::AccLane,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_acc_lane_impl(caller_base_ptr, packed_fip, packed2, &*lane, true)
    })
}

env_off_switch! {
    /// Win64 helper: the INLINE-CACHE MISS path for a JIT'd `GetProp`. The native
    /// fast path (identity + version check, direct `vals[slot]` read) only calls this
    /// when its cache misses. Looks up `obj.<key>`, and on the fast-path-eligible case
    /// (a plain Object that HAS the key) fills inline-cache slot `site` with
    /// `(obj_bits, vals.as_ptr(), version, slot)` so subsequent accesses are call-free.
    /// Returns the property bits, or `SELF_CALL_DEOPT` (non-Object → interpreter
    /// re-executes at this ip; arrays/strings/`.length`/null/undefined handled there).
    /// A missing key on an Object returns `undefined` WITHOUT caching (rare).
    /// `packed = (func_id << 32) | name_idx`.
    ///
    /// # Safety
    /// `vm` is a valid `*mut Vm`.
    /// Win64 helper for a JIT'd dense-array element read `a[i]` (`GetIndex`).
    /// Returns the element's Value bits; `undefined` bits for an in-bounds-checks-fail
    /// (negative or `>= len`) index, matching JS `a[oob] === undefined`; or
    /// `SELF_CALL_DEOPT` for a non-array receiver or a non-int key (string indexing,
    /// `arr["foo"]`, etc.) so the interpreter re-executes this op. Read-only — no
    /// caching needed (a dense array's element address is a direct `vals[i]`).
    ///
    /// # Safety
    /// `vm` is a valid `*mut Vm`.
    #[cfg(jit_native)]
    #[inline]
    fn jit_sparse_get_enabled() = "ZIPP_NO_JIT_SPARSE_GET"
}

env_off_switch! {
    /// B256 same-binary switch: `ZIPP_NO_ARRAY_STORE_NOBUMP=1` makes every JIT'd
    /// dense-Array element store advance the array snapshot epoch again (the
    /// pre-B256 route through `Heap::get_mut`).
    #[cfg(jit_native)]
    #[inline]
    fn array_store_nobump_enabled() = "ZIPP_NO_ARRAY_STORE_NOBUMP"
}

/// Read one absent Array index through the exact default intrinsic chain.
/// `None` means the shape can run user code or has a custom chain and the JIT
/// must replay in the interpreter; `Some(undefined)` is a proven chain miss.
#[cfg(jit_native)]
#[inline]
fn jit_default_array_proto_index(vm: &Vm<'_>, i: usize) -> Option<Value> {
    if vm.arr_proto == 0
        || vm.obj_proto == 0
        || vm.proto_of.contains_key(&vm.arr_proto)
        || vm.proto_of.contains_key(&vm.obj_proto)
    {
        return None;
    }
    for proto in [vm.arr_proto, vm.obj_proto] {
        let HeapObj::Object(m) = vm.heap.get(proto) else {
            return None;
        };
        // Built-in prototype anchors are ordinary, classless objects. Keep the
        // guard explicit so this helper never silently skips an engine-extended
        // class lookup if their representation changes later.
        if m.class.is_some() {
            return None;
        }
        if let Some(p) = m.element_pos(i) {
            if m.attr_at(p).accessor {
                return None; // invoking the getter is observable user code
            }
            return Some(m.val_at(p));
        }
    }
    Some(Value::UNDEFINED)
}

env_off_switch! {
    /// Same-binary switch: `ZIPP_NO_CLASS_SET_MEMO=1` makes a compiled store
    /// of a name the receiver's class declares run the miss helper's whole
    /// walk before the general path, as before the memo.
    #[cfg(jit_native)]
    #[inline]
    fn class_set_memo_enabled() = "ZIPP_NO_CLASS_SET_MEMO"
}

env_off_switch! {
    /// Same-binary switch: `ZIPP_NO_DIRECT_SETTER=1` makes a compiled store a
    /// class's setter answers go through the general path each time, instead
    /// of calling the setter found last time.
    #[cfg(jit_native)]
    #[inline]
    fn direct_setter_enabled() = "ZIPP_NO_DIRECT_SETTER"
}

/// The way of `Vm::class_set_memo`: the shared store stub's setter probe
/// (`emit_mega_set_prop_stub`) computes the same.
#[cfg(jit_native)]
#[inline(always)]
fn class_set_memo_slot(shape: u32, mirror_fid: u32, key_id: u32) -> usize {
    let h = shape.wrapping_add(mirror_fid).wrapping_mul(0x9E37_79B1) ^ key_id.wrapping_mul(0xC2B2_AE35);
    (h >> (32 - crate::vm::CLASS_SET_MEMO_SLOTS.ilog2())) as usize
}

/// Whether `obj.key = v` on the class instance `idx` is known to be a store
/// its class chain answers: `el.className = v` where a class up the chain
/// declares `set className`, `attr.value = v`, an instance field that shadows
/// a method. Such a store is `set_prop`'s (it runs the setter, or adds the
/// shadowing property), and the miss helper found that out last, after the
/// site's add way, two shape memos, the own-key lookup and a walk of every
/// class level's member table (`class_add_proof`, a fifth of a trivial
/// setter's call and more for a class five levels deep).
///
/// The memo holds what that walk concluded, for an instance of this shape
/// (so: these own keys, `key` not among them) and this class, stamped with
/// the class's version and the epoch every change to a class prototype
/// advances. Here it is a hint in the safe direction: a hit only returns
/// `PROP_VIA_IC` sooner, which is always a correct answer for a store. The
/// shared store stub, which asks the same first, calls the setter.
#[cfg(jit_native)]
#[inline]
fn class_set_memo_hit(vm: &Vm, idx: u32, key_id: u32) -> bool {
    if vm.class_set_memo.is_empty() || key_id == 0 {
        return false;
    }
    let HeapObj::Object(m) = vm.heap.get(idx) else {
        return false;
    };
    let Some(class) = m.class else {
        return false;
    };
    let shape = m.shape();
    if shape == crate::shape::DICT || m.class_proto {
        return false;
    }
    let mirror_fid = crate::heap::class_mirror_fid(class);
    let e = &vm.class_set_memo[class_set_memo_slot(shape, mirror_fid, key_id)];
    e.shape == shape
        && e.mirror_fid == mirror_fid
        && e.key_id == key_id
        && e.class_ver == vm.heap.version_of(class)
        && e.epoch == vm.class_proto_epoch
}

/// Record for [`class_set_memo_hit`] that the class chain of `class`
/// declares `key`, of id `key_id`, for instances of `shape` such as `idx`.
/// With the setter that makes it one the store can call: one the site cache
/// would hold (`IcEntry::ClassSetter`), whose `this` is the receiver.
#[cfg(jit_native)]
#[cold]
#[inline(never)]
fn class_set_memo_put(vm: &mut Vm, idx: u32, shape: u32, class: u32, key: &str, key_id: u32) {
    let mirror_fid = crate::heap::class_mirror_fid(class);
    if key_id == 0 || shape == crate::shape::DICT || mirror_fid == crate::heap::FID_MIRROR_NONE {
        return;
    }
    let setter = vm
        .ic_class_setter(idx, class, key)
        .filter(|&s| direct_setter_enabled() && vm.ic_plain_fn(s).is_some_and(|(fid, _)| !vm.func(fid as usize).lexical_this))
        .map_or(0, |s| s.bits());
    if vm.class_set_memo.is_empty() {
        vm.class_set_memo = vec![Default::default(); crate::vm::CLASS_SET_MEMO_SLOTS];
        vm.class_set_memo_raw = vm.class_set_memo.as_ptr() as u64;
    }
    vm.class_set_memo[class_set_memo_slot(shape, mirror_fid, key_id)] = crate::vm::ClassSetMemo {
        shape,
        mirror_fid,
        key_id,
        class_ver: vm.heap.version_of(class),
        epoch: vm.class_proto_epoch,
        _pad: 0,
        setter,
    };
}

env_off_switch! {
    /// Same-binary switch: `ZIPP_NO_JIT_STRKEY_LANE=1` makes compiled `o[k]`
    /// with a string key leave the region again on an own miss, on a key that is
    /// new, and on a key that is still a rope.
    #[cfg(jit_native)]
    #[inline]
    fn jit_strkey_lane_enabled() = "ZIPP_NO_JIT_STRKEY_LANE"
}

/// `o[k]` where the flat string `key` is not among the plain object `idx`'s
/// own keys (`map` is its map): what the prototype chain answers, when that
/// is a data property or nothing. `None` leaves it to the interpreter.
///
/// `counts[w] || 0` misses for every word it has not seen. Each miss left the
/// compiled region, 32 of them evicted it and the function ran interpreted
/// from then on: a word count was 4.4 times Node's time.
///
/// The walk is `jit_get_prop_miss`'s for a named key, link for link and guard
/// for guard (a class instance, a constructor's map, an exotic or live-slot
/// link and an accessor all decline; an explicit null prototype and the end
/// of the default chain are a miss). What only a computed key can spell is
/// declined before it: `__proto__`, a private-looking `#` name, the empty
/// string, and anything that begins like an index (a digit or `-`), as that
/// helper's store side declines them.
#[cfg(jit_native)]
fn jit_string_key_miss(vm: &Vm<'_>, idx: u32, map: &ObjMap, key: &str) -> Option<(Value, bool)> {
    if !jit_strkey_lane_enabled() {
        return None;
    }
    vm.plain_string_key_miss(idx, map, key)
}

/// `obj[k]`, with the string or symbol `k` in heap slot `kidx`, by the memos that serve
/// `obj.k`: for a name the receiver does not own and that a class, a
/// prototype chain or a function answers. The second miss of a string gives
/// it a key id (`Vm::keyed_id_memo`), which `<stub:keyed_get>` then probes
/// for, so a table of handlers, a set made with `Object.create(other)` or a
/// method picked by name reads as fast as a named property. An own property
/// and an absence on a plain object without a chain are `keyed_slot_memo`'s.
/// `None` leaves the read to the caller: what the memos do not take, and the
/// names a computed key can spell and a named one cannot (`__proto__` among
/// them, whose lookup is not a plain one).
#[cfg(jit_native)]
#[inline(never)]
fn keyed_get_by_id(vm: &mut Vm, obj: Value, kidx: u32) -> Option<Value> {
    if !crate::vm::keyed_by_id_enabled() || !vm.deferred_ns_state.is_empty() {
        return None;
    }
    let k = match vm.heap.get(kidx) {
        HeapObj::Str(js) if js.is_wellformed() => {
            let k = js.as_str_wf();
            if k == "__proto__"
                || !k.as_bytes().first().is_some_and(|b| !(b.is_ascii_digit() || matches!(b, b'-' | b'@')))
            {
                return None;
            }
            k
        }
        // A symbol's key text never changes.
        HeapObj::Symbol { prop_key, .. } => prop_key.as_str(),
        _ => return None,
    };
    if k.len() > 64 {
        return None;
    }
    let oidx = obj.heap_index();
    match vm.heap.get(oidx) {
        HeapObj::Object(m) => {
            if (m.class.is_none() && !vm.proto_of.get_copied(oidx).is_some_and(|p| p.is_heap()))
                || vm.own_pos(m, k).is_some()
            {
                return None;
            }
        }
        HeapObj::Class(_) | HeapObj::Func(_) | HeapObj::Closure { .. } => {}
        _ => return None,
    }
    if vm.keyed_id_memo.is_empty() {
        let empty = crate::vm::KeyedIdMemo { key: u32::MAX, ver: 0, id: 0, declined: 0 };
        vm.keyed_id_memo = vec![empty; crate::vm::KEYED_ID_MEMO_SLOTS];
        vm.keyed_id_memo_raw = vm.keyed_id_memo.as_ptr() as u64;
    }
    let slot = kidx as usize & (crate::vm::KEYED_ID_MEMO_SLOTS - 1);
    let ver = vm.heap.version_of(kidx);
    let mut e = vm.keyed_id_memo[slot];
    if e.key != kidx || e.ver != ver {
        vm.keyed_id_memo[slot] = crate::vm::KeyedIdMemo { key: kidx, ver, id: 0, declined: 0 };
        return None;
    }
    if e.id == 0 {
        // SAFETY: naming a key touches no heap string.
        let k: &str = unsafe { &*(k as *const str) };
        if vm.prop_key_map.len() >= crate::vm::KEYED_ID_MAX_NAMES && !vm.prop_key_map.contains_key(k) {
            return None;
        }
        e.id = vm.prop_key_id_str(k);
        // From here the version proves the bytes.
        vm.heap.freeze_shared_str(kidx);
        vm.keyed_id_memo[slot] = e;
    } else if e.declined >= 8 {
        // Mostly an accessor's name: one try in 64 finds out if it still is.
        vm.keyed_id_memo[slot].declined = if e.declined >= 71 { 7 } else { e.declined + 1 };
        return None;
    }
    let k = match vm.heap.get(kidx) {
        HeapObj::Str(js) => js.as_str_wf(),
        HeapObj::Symbol { prop_key, .. } => prop_key.as_str(),
        _ => return None,
    };
    // SAFETY: the walk writes the memos and mirrors only. The string is
    // frozen, and nothing is allocated or freed in the heap while it runs.
    let k: &str = unsafe { &*(k as *const str) };
    let (bits, _) = mega_get_prop_by_key(vm, obj, e.id, k);
    if bits == crate::codegen::SELF_CALL_DEOPT {
        vm.keyed_id_memo[slot].declined = e.declined + 1;
        return None;
    }
    vm.keyed_id_memo[slot].declined = 0;
    Some(Value::from_bits(bits))
}

#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_get_index(
    vm: *mut core::ffi::c_void,
    arr_bits: u64,
    key_bits: u64,
) -> u64 {
    let arr = Value::from_bits(arr_bits);
    let key = Value::from_bits(key_bits);
    if !arr.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // The common read first: a present element of a dense Array at an int
    // key. With no side table on the array (no element override, no
    // `defineProperty`'d index) and no arguments mapping, the element is its
    // own data property and shadows the chain: the Array arm below answers
    // the same after its lookups.
    if key.is_int() {
        let raw = vm;
        // SAFETY: read-only view; the running code holds no conflicting borrow.
        let vm = unsafe { &*(raw as *const Vm) };
        let aidx = arr.heap_index();
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        {
            let i = key.as_int();
            if i >= 0 {
                let slot = vm.ta_read_cache[crate::vm::ta_read_cache_slot(aidx)];
                if slot.ta_idx == aidx && slot.epoch == vm.ab_detach_epoch {
                    let iu = i as usize;
                    return if iu < slot.len {
                        // SAFETY: `slot` is valid for `ab_detach_epoch` and `iu < slot.len`.
                        unsafe { slot.read_in_bounds(iu) }.bits()
                    } else {
                        Value::UNDEFINED.bits()
                    };
                }
            }
        }
        // A typed array's element, ahead of the tests below, which are all for
        // other receivers: they were two thirds of a read's 137 instructions.
        if let HeapObj::TypedArray {
            buffer,
            kind,
            byte_offset,
            length,
        } = vm.heap.get(aidx)
        {
            let i = key.as_int();
            if i >= 0 && !native::TA_KINDS[*kind as usize].2 {
                #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                {
                    let _ = (buffer, byte_offset, length);
                    // SAFETY: the shared `vm` view above is not used again.
                    let vm_mut = unsafe { &mut *(raw as *mut Vm) };
                    return vm_mut
                        .ta_interp_numeric_get_idx(aidx, i as usize)
                        .map_or(crate::codegen::SELF_CALL_DEOPT, Value::bits);
                }
                #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
                {
                    let view = crate::vm::typedarray::TaInterpNumericView::from_matched_non_bigint(
                        aidx,
                        *buffer,
                        *kind,
                        *byte_offset,
                        *length,
                    );
                    return vm
                        .ta_interp_numeric_get_view(view, i as usize)
                        .map_or(crate::codegen::SELF_CALL_DEOPT, Value::bits);
                }
            }
        } else if let HeapObj::Array(items) = vm.heap.get(aidx) {
            let k = key.as_int();
            let plain_arr = (vm.arr_props.is_empty() || !vm.arr_props.has(aidx))
                && (vm.arguments_objs.is_empty() || !vm.arguments_objs.has(aidx));
            if k >= 0 {
                let i = k as usize;
                if plain_arr {
                    if let Some(&v) = items.get(i) {
                        if !v.is_hole() {
                            #[cfg(jit_native)]
                            if (vm.array_js_len.is_empty() || !vm.array_js_len.has(aidx))
                                && (vm.array_length_nonwritable.is_empty()
                                    || !vm.array_length_nonwritable.contains(&aidx))
                            {
                                // SAFETY: the shared view above is not used again.
                                let vm = unsafe { &mut *(raw as *mut Vm) };
                                vm.heap.repair_arr_mirror(aidx);
                            }
                            return v.bits();
                        }
                    } else if !vm.array_proto_has_index && vm.proto_of.raw_bits(aidx) == 0 {
                        return Value::UNDEFINED.bits();
                    }
                }
            } else if plain_arr
                && vm.proto_of.raw_bits(aidx) == 0
                && vm.arr_proto != 0
                && vm.obj_proto != 0
                && !vm.proto_of.contains_key(&vm.arr_proto)
                && !vm.proto_of.contains_key(&vm.obj_proto)
            {
                // Negative integer key on a plain Array (e.g. `arr[-1]`): an
                // ordinary string property like `"-1"`, provably `undefined`
                // when absent from `%Array.prototype%` and `%Object.prototype%`.
                let mut buf = [0u8; 16];
                let k_str: &str = if k == -1 {
                    "-1"
                } else {
                    let mut n = (k as i64).unsigned_abs();
                    let mut pos = buf.len();
                    while n > 0 {
                        pos -= 1;
                        buf[pos] = b'0' + (n % 10) as u8;
                        n /= 10;
                    }
                    pos -= 1;
                    buf[pos] = b'-';
                    // SAFETY: ASCII digits and '-' are valid UTF-8.
                    unsafe { core::str::from_utf8_unchecked(&buf[pos..]) }
                };
                let mut absent = true;
                for proto in [vm.arr_proto, vm.obj_proto] {
                    match vm.heap.get(proto) {
                        HeapObj::Object(m) if m.class.is_none() && m.pos(k_str).is_none() => {}
                        _ => {
                            absent = false;
                            break;
                        }
                    }
                }
                if absent {
                    return Value::UNDEFINED.bits();
                }
            }
        } else if let HeapObj::Str(s) = vm.heap.get(aidx) {
            if s.is_ascii() {
                let i = key.as_int();
                if i >= 0 {
                    return match s.as_bytes().get(i as usize) {
                        Some(&b) => {
                            let bits = Value::heap(b as u32).bits();
                            #[cfg(jit_native)]
                            {
                                // SAFETY: the shared `vm`/`s` view above is not used again.
                                let vm_mut = unsafe { &mut *(raw as *mut Vm) };
                                vm_mut.heap.pin_charcode_str_mirror(aidx);
                            }
                            bits
                        }
                        // (An index on `String.prototype` is the interpreter's.)
                        None if vm.array_proto_has_index => crate::codegen::SELF_CALL_DEOPT,
                        None => Value::UNDEFINED.bits(),
                    };
                }
            } else if let Some(u @ 0..0x80) = usize::try_from(key.as_int()).ok().and_then(|i| s.unit_at(i)) {
                // An ASCII character of mixed text is an interned string.
                return Value::heap(u32::from(u)).bits();
            }
        }
    }
    // A key built by concatenation is a rope until something reads it. The
    // arm below wants its bytes in place, and a loop over more than 32 fresh
    // SAFETY: read-only view; the running region holds no conflicting borrow.
    let vm_raw = vm as *mut Vm;
    let vm = unsafe { &*vm_raw };
    // ── plain-object computed read: `o[k]` with a flat string key ───────────
    // Mirrors the interpreter's fast path in `vm/indexing_date.rs` EXACTLY.
    // Without it every non-numeric key deopted, so `o[k]` was never compiled AND
    // the deopts evicted the whole enclosing region — an identical arithmetic
    // loop measured 12.0 ns/op with `o.a` and 82.5 ns/op with `o[k]`, and the
    // penalty grew with the loop body, which is the signature of collateral
    // eviction rather than a slow read.
    //
    // Own DATA property only. Accessors, misses (prototype/class chain),
    // uninitialised (TDZ) slots, the slot-backed global object and module /
    // deferred namespaces all keep deopting — they have live bindings or run
    // user code, and parity with the interpreter is what makes this sound.
    if key.is_heap() {
        let oidx = arr.heap_index();
        let kidx = key.heap_index();
        let plain_receiver = !(oidx == vm.global_this && vm.global_this != 0)
            && !(!vm.module_namespaces.is_empty() && vm.module_namespaces.contains_key(&oidx))
            && !(!vm.deferred_ns_state.is_empty() && vm.deferred_ns_state.contains_key(&oidx));
        // The slot this key had on this receiver last time, verified
        // (`Vm::keyed_memo_get`) BEFORE checking/flattening ropes so hot
        // flat-string memo hits never touch `Heap::objs[oidx]` or `Heap::objs[kidx]`.
        if plain_receiver {
            if let Some(v) = vm.keyed_memo_get(oidx, kidx) {
                return v.bits();
            }
        }
        // Only flatten rope keys on a memo miss when `kidx` is not already a
        // settled non-empty flat string (`FID_MIRROR_STR`).
        if jit_strkey_lane_enabled()
            && vm.heap.hot_mirror_of(kidx).fid != crate::heap::FID_MIRROR_STR
            && matches!(vm.heap.get(oidx), HeapObj::Object(_))
        {
            // SAFETY: exclusive view for this flatten only; `vm` shared ref is
            // re-read below via `vm_raw` after mutation finishes.
            unsafe { (*vm_raw).heap.flatten(kidx) };
        }
        let vm = unsafe { &*(vm_raw as *const Vm) };
        // Symbol property lookup (`o[Symbol.iterator]` etc.) without bailing
        // to the interpreter (Babel's `_createForOfIteratorHelper` hits this
        // hundreds of thousands of times on arrays, sets, maps, strings, and
        // plain objects).
        if let HeapObj::Symbol { prop_key, .. } = vm.heap.get(kidx) {
            if prop_key == "@@iterator" && vm.builtin_iter_fast(arr, false) {
                match vm.heap.get(oidx) {
                    HeapObj::Array(_)
                        if !(!vm.arguments_objs.is_empty()
                            && vm.arguments_objs.contains_key(&oidx)) =>
                    {
                        return vm.default_array_iter.bits();
                    }
                    HeapObj::Set(_) => return vm.default_set_iter.bits(),
                    HeapObj::Map { .. } => return vm.default_map_iter.bits(),
                    HeapObj::Str(_) | HeapObj::Cons { .. } => {
                        return vm.default_string_iter.bits();
                    }
                    _ => {}
                }
            }
            if matches!(vm.heap.get(oidx), HeapObj::Array(_)) {
                if let Some(v) = vm.array_symbol_proto_get(oidx, kidx) {
                    return v.bits();
                }
            } else if matches!(vm.heap.get(oidx), HeapObj::Set(_) | HeapObj::Map { .. }) {
                if let Some(m) = vm.arr_props.get(&oidx) {
                    if let Some(i) = m.pos(prop_key) {
                        if !m.attr_at(i).accessor {
                            let v = m.val_at(i);
                            if !v.is_uninitialized() {
                                return v.bits();
                            }
                        }
                    }
                }
            } else if plain_receiver {
                if matches!(
                    vm.heap.get(oidx),
                    HeapObj::Object(_) | HeapObj::Class(_) | HeapObj::Func(_) | HeapObj::Closure { .. }
                ) {
                    // SAFETY: exclusive view for this lookup only, as for a
                    // string below; the shared view is derived again after it.
                    if let Some(v) = keyed_get_by_id(unsafe { &mut *vm_raw }, arr, kidx) {
                        return v.bits();
                    }
                }
                let vm = unsafe { &*(vm_raw as *const Vm) };
                let HeapObj::Symbol { prop_key, .. } = vm.heap.get(kidx) else {
                    return crate::codegen::SELF_CALL_DEOPT;
                };
                if let HeapObj::Object(m) = vm.heap.get(oidx) {
                    if let Some(i) = crate::vm::ic::own_pos_in(&vm.own_slot_cache, m, prop_key) {
                        if !m.attr_at(i).accessor {
                            let v = m.val_at(i);
                            if !v.is_uninitialized() {
                                // SAFETY: exclusive view; shared `vm` is not used again on this path.
                                unsafe { (*vm_raw).keyed_memo_put(oidx, kidx, i) };
                                return v.bits();
                            }
                        }
                    } else if let Some((v, absent)) = jit_string_key_miss(vm, oidx, m, prop_key) {
                        if absent {
                            // SAFETY: exclusive view; shared `vm` is not used again on this path.
                            unsafe { (*vm_raw).keyed_memo_put_absent(oidx, kidx) };
                        }
                        return v.bits();
                    } else if let Some(class) = m.class {
                        if !m.is_ctor && !vm.proto_of.has(oidx) {
                            match vm.class_member_lookup(oidx, class, prop_key) {
                                crate::vm::props::ClassLookup::Method(v) => return v.bits(),
                                crate::vm::props::ClassLookup::Miss => {
                                    let mut hops = [(0u32, 0u32); ADD_WAY_HOPS];
                                    if vm.class_chain_proof(oidx, class, prop_key, &mut hops, true).is_some() {
                                        return Value::UNDEFINED.bits();
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            return crate::codegen::SELF_CALL_DEOPT;
        }
        #[cfg(jit_native)]
        if plain_receiver
            && matches!(
                vm.heap.get(oidx),
                HeapObj::Object(_) | HeapObj::Class(_) | HeapObj::Func(_) | HeapObj::Closure { .. }
            )
        {
            // SAFETY: exclusive view for this lookup only; it runs no
            // JavaScript, and the shared view is derived again below.
            if let Some(v) = keyed_get_by_id(unsafe { &mut *vm_raw }, arr, kidx) {
                return v.bits();
            }
        }
        let vm = unsafe { &*(vm_raw as *const Vm) };
        // ("@@…" is escaped as a key — `key_of` — so it takes the slow path.)
        if let HeapObj::Str(js) = vm.heap.get(kidx) {
            if js.is_wellformed() && !js.as_bytes().starts_with(b"@@") {
                let k = js.as_str_wf();
                if plain_receiver {
                    if let HeapObj::Object(m) = vm.heap.get(oidx) {
                        let pos = if m.shape() != crate::shape::DICT {
                            crate::vm::ic::own_pos_in(&vm.own_slot_cache, m, k)
                        } else if m.is_indexed() {
                            m.pos_tagged(k, crate::heap::prop_tag_from_hash(js.seeded_hash()))
                        } else {
                            m.pos(k)
                        };
                        if let Some(i) = pos {
                            if !m.attr_at(i).accessor {
                                let v = m.val_at(i);
                                if !v.is_uninitialized() {
                                    // SAFETY: the helper's own pointer, as for
                                    // the flatten above; the shared view is
                                    // not used again on this path.
                                    unsafe { (*vm_raw).keyed_memo_put(oidx, kidx, i) };
                                    return v.bits();
                                }
                            }
                        } else if let Some((v, absent)) = jit_string_key_miss(vm, oidx, m, k) {
                            if absent {
                                // SAFETY: the helper's own pointer, as for
                                // `keyed_memo_put` above; shared `vm` is not
                                // used again on this path.
                                unsafe { (*vm_raw).keyed_memo_put_absent(oidx, kidx) };
                            }
                            return v.bits();
                        }
                    }
                } else if jit_module_ns_get_enabled()
                    && !vm.module_namespaces.is_empty()
                    && (vm.deferred_ns_state.is_empty()
                        || !vm.deferred_ns_state.contains_key(&oidx))
                {
                    if let Some(slots) = vm.module_namespaces.get(&oidx) {
                        if matches!(vm.heap.get(oidx), HeapObj::Object(m) if !m.extensible) {
                            if let Some(&slot) = slots.get(k) {
                                if let Some(v) = vm.globals.get(slot as usize).copied() {
                                    if !v.is_uninitialized() {
                                        return v.bits();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    // Beyond the plain-object case above, handle numeric keys and canonical
    // numeric string indices (`"0"`, `"1"`, ...) on dense Arrays (`for (const k
    // of Object.keys(arr)) arr[k]`). Any other key deopts to the interpreter.
    let key = if key.is_number() {
        key
    } else if key.is_heap() && matches!(vm.heap.get(arr.heap_index()), HeapObj::Array(_)) {
        let aidx = arr.heap_index();
        match vm.heap.get(key.heap_index()) {
            HeapObj::Str(js) if js.is_ascii() => {
                let k_str = js.as_str_wf();
                match super::helpers_numeric::canonical_index_str(k_str) {
                    Some(i) => Value::num(i as f64),
                    None => {
                        if k_str == "length"
                            && (vm.arguments_objs.is_empty() || !vm.arguments_objs.has(aidx))
                        {
                            return len_value(vm.js_array_len(aidx)).bits();
                        }
                        if let Some(v) = vm.array_string_prop_get(aidx, k_str) {
                            return v.bits();
                        }
                        return crate::codegen::SELF_CALL_DEOPT;
                    }
                }
            }
            _ => return crate::codegen::SELF_CALL_DEOPT,
        }
    } else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    // A TypedArray element read mirrors the interpreter's get_index TA arm
    // EXACTLY (which never consults arr_props for element keys): a numeric
    // integer index → ta_element_get semantics (undefined for OOB/detached);
    // a fractional/huge numeric key or a BigInt element kind → interpreter.
    if matches!(vm.heap.get(arr.heap_index()), HeapObj::TypedArray { .. }) {
        return match array_index(key) {
            Some(i) => {
                ta_fast_get_bits(vm, arr.heap_index(), i).unwrap_or(crate::codegen::SELF_CALL_DEOPT)
            }
            None => crate::codegen::SELF_CALL_DEOPT,
        };
    }
    let sparse_get = jit_sparse_get_enabled();
    // Off is the exact pre-W25 receiver-level refusal. On, the Array arm below
    // probes the one authoritative override slot and can keep a sparse-data
    // read inside the compiled region; accessors still deopt before invocation.
    if !sparse_get && vm.array_elements_overlaid(arr.heap_index()) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    match vm.heap.get(arr.heap_index()) {
        HeapObj::Array(items) => match array_index(key) {
            // In range and present → the element. A HOLE must NOT be returned (it is
            // an internal sentinel): under W19 (M2) it reads `undefined` when the
            // chain provably cannot supply the index, else it deopts so the
            // interpreter's get_index applies the absent-index / prototype semantics.
            //
            // W19 (M2): THE HOLE ARM GETS THE OOB ARM'S GUARD. A hole below length
            // and an index above length are the SAME question — an absent own
            // element — and [[Get]] resolves both by the same prototype walk, so
            // the guard eight lines below is the whole soundness argument, reused
            // verbatim. Until now only the OOB half had it, and the asymmetry was
            // measurable: on one 4096-element array, 2,000,000 reads each, present
            // 1.0 ns / OOB 6.0 ns / HOLE 65.5 ns, against ZIPP_NOJIT's 22.5 / 76.0 /
            // 65.0 — i.e. the JIT accelerated OOB 12.7x and the hole not at all,
            // because every hole read left the compiled code. Node is ~1.5 ns for
            // all three.
            //
            // Everything that could supply the index is excluded by the same two
            // tests: `array_proto_has_index` is the sticky protector (set by
            // `note_array_proto_index` for an integer-like key defined on
            // Array/Object.prototype, and by `invalidate_indexed_proto_protector`
            // when either is re-prototyped), and `proto_of` covers a
            // `setPrototypeOf`'d receiver. An `arr_props` element overlay — a
            // sparse element, a `defineProperty`'d index, a sealed/frozen array —
            // already deopted upstream (`array_elements_overlaid`, :651), and a
            // TypedArray never reaches here. Both flags are read PER CALL, from the
            // live VM, never cached in compiled code, so an invalidation mid-run is
            // observed by the very next read.
            //
            // The interpreter twin in `vm/indexing_date.rs` carries the identical
            // predicate and MUST change with this one, in the same commit: it is
            // the reference this helper is validated against, and a JIT that
            // answers `undefined` where the interpreter walks the chain is exactly
            // the wrong-answer class the tier-differential fuzzer exists to catch.
            Some(i) => {
                // An arguments object: the interpreter's read (`get_index`) —
                // a live mapped index is its formal's register, then an
                // override in the side table, then a present dense element.
                // An accessor and a miss (the chain) keep the interpreter's
                // path.
                if sparse_get && !vm.arguments_objs.is_empty()
                    && vm.arguments_objs.contains_key(&arr.heap_index())
                {
                    let aidx = arr.heap_index();
                    if let Some(v) = vm.args_mapped_get(aidx, i) {
                        return v.bits();
                    }
                    if let Some((attr, raw)) = vm.array_index_override(aidx, i) {
                        return if attr.accessor {
                            crate::codegen::SELF_CALL_DEOPT
                        } else {
                            raw.bits()
                        };
                    }
                    return match items.get(i) {
                        Some(v) if !v.is_hole() => v.bits(),
                        _ => crate::codegen::SELF_CALL_DEOPT,
                    };
                }
                if sparse_get {
                    if let Some((attr, raw)) = vm.array_index_override(arr.heap_index(), i) {
                        return if attr.accessor {
                            crate::codegen::SELF_CALL_DEOPT
                        } else {
                            raw.bits()
                        };
                    }
                }
                if i < items.len() && !items[i].is_hole() {
                    return items[i].bits();
                }
                // An absent own index with a custom receiver prototype may hit a
                // Proxy/getter and is interpreter-only. Under the still-valid
                // protector retain the historical hole-undef gate exactly.
                if vm.proto_of.contains_key(&arr.heap_index()) {
                    return crate::codegen::SELF_CALL_DEOPT;
                }
                if !vm.array_proto_has_index {
                    return if crate::codegen::hole_undef_enabled() {
                        Value::UNDEFINED.bits()
                    } else {
                        crate::codegen::SELF_CALL_DEOPT
                    };
                }
                if sparse_get {
                    return jit_default_array_proto_index(vm, i)
                        .map_or(crate::codegen::SELF_CALL_DEOPT, Value::bits);
                }
                crate::codegen::SELF_CALL_DEOPT
            }
            // Negative / non-integral keys retain the interpreter path.
            None => crate::codegen::SELF_CALL_DEOPT,
        },
        // Flat ASCII string `s[i]`: mirror the interpreter's get_index Str path
        // EXACTLY (the ASCII branch). The i-th unit is the i-th byte, and a
        // single ASCII char is interned at heap index == its byte (Heap::new),
        // so the result is that interned slot. In range →
        // that slot; out of range → undefined. Only the O(1)-and-identical
        // flat-ASCII case is handled; a non-ASCII string (unit-walk) or a rope
        // `Cons` (must flatten first, a &mut op) deopts to the interpreter. A
        // negative/fractional/non-integer key (`array_index` → None) also defers
        // (the interpreter handles `s["length"]`, methods, etc.).
        HeapObj::Str(s) if s.is_ascii() => match array_index(key) {
            Some(i) => {
                let bits = match s.as_bytes().get(i) {
                    Some(&b) => Value::heap(b as u32).bits(),
                    // (An index on `String.prototype` is the interpreter's.)
                    None if vm.array_proto_has_index => return crate::codegen::SELF_CALL_DEOPT,
                    None => Value::UNDEFINED.bits(),
                };
                // SAFETY: `s` and `vm` borrows end before taking `&mut *vm_raw`;
                // pinning the flat ASCII string only writes its mirror slots.
                unsafe { (*vm_raw).heap.pin_ascii_str_mirror(arr.heap_index(), true) };
                bits
            }
            None => crate::codegen::SELF_CALL_DEOPT,
        },
        // `o[n]` on a plain object: the interpreter's lane, shared.
        HeapObj::Object(_) => array_index(key)
            .and_then(|i| vm.plain_index_key_get(arr.heap_index(), i))
            .map_or(crate::codegen::SELF_CALL_DEOPT, Value::bits),
        _ => crate::codegen::SELF_CALL_DEOPT, // non-ASCII str / rope / other → interpreter
    }
}

/// `o[k] = v` where string `k` is new to plain object `o`, when a step like it
/// was taken before: `init_prop_cache` names the layout it leads to, whose
/// plan spells the key, so `o` has no such property, and nothing on
/// `Object.prototype`, the whole of its chain, answers a store. The append is
/// the one below, which finds the same facts one at a time. `false`: nothing
/// was done. The caller ran the write barrier.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[inline(always)]
fn plain_str_add_quick(vm: &mut Vm, oidx: u32, kidx: u32, val: Value) -> bool {
    let mir = vm.heap.hot_mirror_of(oidx);
    if mir.shape == crate::shape::DICT || !crate::heap::fid_mirror_plain(mir.fid) {
        return false;
    }
    let (HeapObj::Object(m), HeapObj::Str(js)) = (vm.heap.get(oidx), vm.heap.get(kidx)) else { return false };
    let before = m.shape();
    let (from, after) = vm.init_prop_cache[init_prop_cache_slot_hashed(before, js.seeded_hash())];
    if from != before || after == crate::shape::DICT || before == crate::shape::DICT {
        return false;
    }
    let n = m.slot_len();
    let Some(plan) = vm.shape_key_plans.get(after as usize).and_then(Option::as_ref).filter(|p| p.len() == n + 1)
    else {
        return false;
    };
    let k = plan.keys()[n].as_str();
    if !js.is_wellformed() || js.as_bytes() != k.as_bytes()
        // (A symbol's key and `__proto__` can be a literal's.)
        || k.starts_with("@@") || k == "__proto__"
        || m.class.is_some() || m.class_proto || m.is_ctor || !m.extensible || m.may_deviate_attrs()
    {
        return false;
    }
    let proto = vm.obj_proto;
    if proto == 0 || oidx == vm.global_this || vm.is_indexed_proto_anchor(oidx)
        || vm.proto_of.raw_bits(oidx) != 0 || vm.proto_of.raw_bits(proto) != 0
        || vm.obj_proto_add_clear_ver.get() != vm.heap.version_of(proto)
        || !vm.realm_global_objs.is_empty()
    {
        return false;
    }
    vm.heap.ensure_slab_room_for_push(oidx);
    if let HeapObj::Object(m) = vm.heap.get_mut(oidx) {
        let borrow = crate::bytecode::plan_borrow_enabled();
        // SAFETY: VM's shape plans outlive the heap's maps.
        unsafe { m.append_data_planned(k, val, after, plan, borrow) };
    }
    vm.heap.note_plain_add(oidx);
    true
}

/// Win64 helper for a JIT'd computed write `a[i] = v` (`SetIndex`). Dense arrays
/// and numeric TypedArray writes stay in their narrow fast paths. Ordinary
/// objects also update an existing writable string-key slot in place. All
/// unsupported receivers/keys return `SELF_CALL_DEOPT`. Reads the live heap
/// fresh each call, so no cached pointer survives an Array grow.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_set_index(
    vm: *mut core::ffi::c_void,
    arr_bits: u64,
    key_bits: u64,
    val_bits: u64,
) -> u64 {
    let arr = Value::from_bits(arr_bits);
    let key = Value::from_bits(key_bits);
    if !arr.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: exclusive view; the running region holds no conflicting borrow and
    // pins only the register file (not the array's Vec, which may reallocate).
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // Nursery barrier + B6 oracle: docs/archive/NURSERY_DESIGN.md §1 case 2, the JIT
    // element-store route. There is NO inline region element store for a
    // dense Array (`region_mem.rs` deliberately routes every Array SetIndex
    // through this helper — growth/holes/length exotica), and pinned
    // TypedArray inline stores are numbers only, so this call IS the barrier
    // for JIT'd `a[i] = v`.
    vm.store_barrier(
        crate::heap::gcoracle::JIT_SET_INDEX,
        arr.heap_index(),
        Value::from_bits(val_bits),
    );
    // ── plain-object computed write: `o[k] = v` overwriting an EXISTING own
    // writable data slot ────────────────────────────────────────────────────
    // An in-place value store on a slot that already exists: nothing
    // observable happens, no shape change, no `vals` reallocation (the JIT
    // inline caches address values through `vals_ptr + slot`, so an
    // existing-slot store cannot invalidate them), no prototype involvement
    // (an own data property shadows any inherited setter), and no
    // length/index bookkeeping.
    //
    // ── and appending a NEW key, where the interpreter's own fast path would
    // (`Vm::plain_string_key_add_clear`, which is that path's predicate): an
    // extensible class-less object whose chain holds no accessor and no
    // non-writable data property of that name. `counts[w] = 1` for a word not
    // seen yet, and every `o[k] = v` that builds a dictionary, left the
    // region; 32 of those evicted it. The append is the interpreter's
    // (`push_data`, then the version bump that retires every inline-cache way
    // and mirror of the receiver, as `jit_set_prop_miss` bumps for a named
    // add). It allocates no heap object, so nothing a region pins moves.
    //
    // Everything else keeps deopting — an accessor (runs user code), a
    // non-writable slot, an uninitialised TDZ slot, the slot-backed global,
    // and module/deferred namespaces (live bindings).
    if key.is_heap() {
        let oidx = arr.heap_index();
        #[cfg(not(feature = "safe-sandbox"))]
        if jit_strkey_lane_enabled() && plain_str_add_quick(vm, oidx, key.heap_index(), Value::from_bits(val_bits)) {
            return 0;
        }
        // A rope key is flattened where it is (see `jit_get_index`).
        if jit_strkey_lane_enabled() && matches!(vm.heap.get(oidx), HeapObj::Object(_)) {
            vm.heap.flatten(key.heap_index());
        } else if let HeapObj::Symbol { prop_key, .. } = vm.heap.get(key.heap_index()) {
            // A symbol-keyed property of an Array, a Map or a Set.
            if crate::vm::side_prop_plain_enabled() && prop_key.len() <= 64 {
                let mut buf = [0u8; 64];
                let n = prop_key.len();
                buf[..n].copy_from_slice(prop_key.as_bytes());
                // SAFETY: the bytes of a `String`, copied whole.
                let k = unsafe { std::str::from_utf8_unchecked(&buf[..n]) };
                if vm.set_side_prop_plain(oidx, k, 0, Value::from_bits(val_bits)) {
                    return 0;
                }
            }
        }
        if !(oidx == vm.global_this && vm.global_this != 0)
            && !(!vm.module_namespaces.is_empty() && vm.module_namespaces.contains_key(&oidx))
            && !(!vm.deferred_ns_state.is_empty() && vm.deferred_ns_state.contains_key(&oidx))
            && !vm.arr_props.contains_key(&oidx)
        {
            if let Some(i) = vm.keyed_memo_slot(oidx, key.heap_index(), true) {
                if let HeapObj::Object(m) = vm.heap.get_mut(oidx) {
                    m.set_val_at(i, Value::from_bits(val_bits));
                    return 0;
                }
            }
            if jit_strkey_lane_enabled()
                && sym_add_memo_hit(vm, oidx, key.heap_index(), val_bits)
            {
                return 0;
            }
            let mut writable_slot = None;
            enum NewKey {
                None,
                Stack([u8; 64], usize, bool),
                Heap(String, bool),
            }
            let mut new_key = NewKey::None;
            let mut sym_proof: Option<(u32, u32, usize, [(u32, u32); ADD_WAY_HOPS])> = None;
            // The shape before and the key's hash, for a string key added to
            // a small plain object (`attribs[name] = value`).
            #[cfg(not(feature = "safe-sandbox"))]
            let mut plain_before: Option<(u32, u64)> = None;
            // The next shape, when the memo already holds this step: its plan
            // spells the key, so the key is not copied off the heap.
            #[cfg(not(feature = "safe-sandbox"))]
            let mut plain_cached: Option<u32> = None;
            let key_info: Option<(&str, bool, u64)> = match vm.heap.get(key.heap_index()) {
                HeapObj::Symbol { prop_key, .. } => Some((prop_key.as_str(), true, 0)),
                HeapObj::Str(js) if js.is_wellformed() && !js.as_bytes().starts_with(b"@@") => {
                    Some((js.as_str_wf(), false, js.seeded_hash()))
                }
                _ => None,
            };
            let copy_key = |k: &str, is_sym: bool| -> NewKey {
                if k.len() <= 64 {
                    let mut buf = [0u8; 64];
                    buf[..k.len()].copy_from_slice(k.as_bytes());
                    NewKey::Stack(buf, k.len(), is_sym)
                } else {
                    NewKey::Heap(k.to_string(), is_sym)
                }
            };
            if let Some((k, is_symbol, khash)) = key_info {
                // (A class prototype's writes must reach `set_prop`.)
                if let HeapObj::Object(m) = vm.heap.get(oidx) {
                    if !m.class_proto {
                        let existing = if m.slot_len() == 0 {
                            None
                        } else if m.shape() != crate::shape::DICT {
                            crate::vm::ic::own_pos_in(&vm.own_slot_cache, m, k)
                        } else if !is_symbol && m.is_indexed() {
                            m.pos_tagged(k, crate::heap::prop_tag_from_hash(khash))
                        } else {
                            m.pos(k)
                        };
                        if let Some(i) = existing {
                            let a = m.attr_at(i);
                            if !a.accessor && a.writable && !m.val_at(i).is_uninitialized() {
                                writable_slot = Some(i);
                            }
                        } else if jit_strkey_lane_enabled() {
                            if m.class.is_none() {
                                if is_symbol {
                                    if !m.is_ctor && m.extensible && vm.ic_obj_ok(oidx) {
                                        let mut cur = oidx;
                                        let mut clear = true;
                                        for _ in 0..16 {
                                            let next = match vm.proto_of.get_copied(cur) {
                                                Some(p) if p.is_heap() => p.heap_index(),
                                                Some(_) => break,
                                                None if vm.obj_proto == 0 || cur == vm.obj_proto => break,
                                                None => vm.obj_proto,
                                            };
                                            if !vm.ic_obj_ok(next) {
                                                clear = false;
                                                break;
                                            }
                                            match vm.heap.get(next) {
                                                HeapObj::Object(pm) if !pm.is_ctor && pm.class.is_none() => {
                                                    if let Some(pi) = crate::vm::ic::own_pos_in(&vm.own_slot_cache, pm, k) {
                                                        let pa = pm.attr_at(pi);
                                                        if pa.accessor || !pa.writable {
                                                            clear = false;
                                                        }
                                                        break;
                                                    }
                                                }
                                                _ => {
                                                    clear = false;
                                                    break;
                                                }
                                            }
                                            cur = next;
                                        }
                                        if clear {
                                            new_key = copy_key(k, true);
                                        }
                                    }
                                } else if vm.plain_string_key_add_clear(oidx, k) {
                                    #[cfg(not(feature = "safe-sandbox"))]
                                    if m.shape() != crate::shape::DICT
                                        && m.slot_len() < PLAIN_ADD_PLAN_KEYS
                                        && !m.may_deviate_attrs()
                                    {
                                        let before = m.shape();
                                        let n = m.slot_len();
                                        let (cb, ca) =
                                            vm.init_prop_cache[init_prop_cache_slot_hashed(before, khash)];
                                        if cb == before
                                            && ca != 0
                                            && vm
                                                .shape_key_plans
                                                .get(ca as usize)
                                                .and_then(Option::as_ref)
                                                .is_some_and(|p| {
                                                    p.len() == n + 1 && p.keys()[n].as_str() == k
                                                })
                                        {
                                            plain_cached = Some(ca);
                                        } else {
                                            plain_before = Some((before, khash));
                                        }
                                    }
                                    #[cfg(not(feature = "safe-sandbox"))]
                                    if plain_cached.is_none() {
                                        new_key = copy_key(k, false);
                                    }
                                    #[cfg(feature = "safe-sandbox")]
                                    {
                                        new_key = copy_key(k, false);
                                    }
                                }
                            } else if let Some(class) = m.class {
                                if !m.is_ctor
                                    && m.extensible
                                    && (is_symbol
                                        || (!k.is_empty()
                                            && k != "__proto__"
                                            && !k.as_bytes()[0].is_ascii_digit()
                                            && k.as_bytes()[0] != b'-'))
                                {
                                    let mut hops = [(0u32, 0u32); ADD_WAY_HOPS];
                                    if let Some(n) = vm.class_add_chain(oidx, class, k, &mut hops) {
                                        // (A string's entry holds while it
                                        // is frozen: `keyed_memo_put`.)
                                        if m.shape() != crate::shape::DICT {
                                            sym_proof = Some((m.shape(), class, n, hops));
                                        }
                                        new_key = copy_key(k, is_symbol);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // End the immutable key/object borrows before updating the slot.
            if let Some(i) = writable_slot {
                vm.keyed_memo_put(oidx, key.heap_index(), i);
                if let HeapObj::Object(m) = vm.heap.get_mut(oidx) {
                    m.set_val_at(i, Value::from_bits(val_bits));
                    return 0;
                }
            }
            #[cfg(not(feature = "safe-sandbox"))]
            if let Some(after) = plain_cached {
                let mut added = None;
                if let Some(plan) = vm.shape_key_plans.get(after as usize).and_then(Option::as_ref) {
                    let n = plan.len() - 1;
                    vm.heap.ensure_slab_room_for_push(oidx);
                    if let HeapObj::Object(m) = vm.heap.get_mut(oidx) {
                        if m.slot_len() == n {
                            let borrow = crate::bytecode::plan_borrow_enabled();
                            // SAFETY: VM's shape plans outlive the heap's maps.
                            unsafe {
                                m.append_data_planned(
                                    plan.keys()[n].as_str(),
                                    Value::from_bits(val_bits),
                                    after,
                                    plan,
                                    borrow,
                                );
                            }
                            added = Some(n);
                        }
                    }
                }
                if let Some(s) = added {
                    vm.heap.bump_version(oidx); // a key add reallocs `vals`
                    vm.heap.refresh_mirror(oidx);
                    vm.keyed_memo_put(oidx, key.heap_index(), s);
                    return 0;
                }
                return crate::codegen::SELF_CALL_DEOPT;
            }
            if !matches!(new_key, NewKey::None) {
                let (k_ref, is_symbol): (&str, bool) = match &new_key {
                    NewKey::Stack(buf, len, sym) => {
                        // SAFETY: copied from valid `&str` above.
                        (unsafe { std::str::from_utf8_unchecked(&buf[..*len]) }, *sym)
                    }
                    NewKey::Heap(s, sym) => (s.as_str(), *sym),
                    NewKey::None => unreachable!(),
                };
                #[cfg(not(feature = "safe-sandbox"))]
                let sym_plan = if let Some((before, _, _, _)) = sym_proof {
                    let _data = (!is_symbol).then(crate::shape::data_keys);
                    let after = crate::shape::add(
                        before,
                        k_ref,
                        crate::shape::attr_bits(true, true, true, false),
                    );
                    shape_key_plan(vm, after).map(|p| (after, p))
                } else if let Some((before, khash)) = plain_before {
                    // The next shape and its plan, which holds the key for
                    // every object of that shape: the object borrows it and
                    // owns no copy (the interpreter's append copies the key
                    // into a list of the object's own, a malloc and a free an
                    // object). `init_prop_cache` is the literals' memo of
                    // the same step (`init_data_prop_dyn_object`).
                    // Scope under `shape::data_keys()` (matching `m.push_data`
                    // below and `JSON.parse`) so dynamic random-key records
                    // (`obj[word + "_" + j]`) stop minting shapes/plans at
                    // `DATA_SHAPE_MAX` instead of flooding the global table.
                    let _data = crate::vm::plain_add_data_keys_enabled()
                        .then(crate::shape::data_keys);
                    let slot = init_prop_cache_slot_hashed(before, khash);
                    let n = crate::shape::len(before) as usize;
                    let after = crate::shape::add(
                        before,
                        k_ref,
                        crate::shape::attr_bits(true, true, true, false),
                    );
                    let plan = if after == crate::shape::DICT {
                        None
                    } else {
                        shape_key_plan(vm, after).filter(|p| p.len() == n + 1)
                    };
                    if plan.is_some() {
                        vm.init_prop_cache[slot] = (before, after);
                    }
                    plan.map(|p| (after, p))
                } else {
                    None
                };
                let mut new_slot = None;
                let mut after_shape = crate::shape::DICT;
                #[cfg(not(feature = "safe-sandbox"))]
                let mut used_plan = false;
                #[cfg(feature = "safe-sandbox")]
                let used_plan = false;
                #[cfg(not(feature = "safe-sandbox"))]
                if let Some((pa, ref plan)) = sym_plan {
                    vm.heap.ensure_slab_room_for_push(oidx);
                    if let HeapObj::Object(m) = vm.heap.get_mut(oidx) {
                        if plan.len() == m.slot_len() + 1 && !plan.has_element_key() {
                            let borrow = crate::bytecode::plan_borrow_enabled();
                            // SAFETY: VM's shape plans outlive the heap's maps.
                            unsafe {
                                m.append_data_planned(k_ref, Value::from_bits(val_bits), pa, plan, borrow);
                            }
                            used_plan = true;
                            new_slot = Some(m.slot_len() - 1);
                            after_shape = m.shape();
                        }
                    }
                }
                if !used_plan {
                    let owned_k = match new_key {
                        NewKey::Heap(s, _) => s,
                        NewKey::Stack(buf, len, _) => {
                            let ks = unsafe { std::str::from_utf8_unchecked(&buf[..len]) };
                            #[cfg(not(feature = "safe-sandbox"))]
                            {
                                vm.heap.take_key_buf(ks)
                            }
                            #[cfg(feature = "safe-sandbox")]
                            {
                                ks.to_string()
                            }
                        }
                        NewKey::None => unreachable!(),
                    };
                    if let HeapObj::Object(m) = vm.heap.get_mut(oidx) {
                        let _data = (!is_symbol).then(crate::shape::data_keys);
                        m.push_data(owned_k, Value::from_bits(val_bits));
                        new_slot = Some(m.slot_len() - 1);
                        after_shape = m.shape();
                    }
                }
                if let Some(s) = new_slot {
                    vm.heap.bump_version(oidx); // a key add reallocs `vals`
                    vm.heap.refresh_mirror(oidx);
                    vm.keyed_memo_put(oidx, key.heap_index(), s);
                    if let Some((before, class, n, hops)) = sym_proof {
                        if after_shape != crate::shape::DICT {
                            for &(h, _) in &hops[..n] {
                                vm.heap.guard_version(h);
                            }
                            let kidx = key.heap_index();
                            let kver = vm.heap.version_of(kidx);
                            let class_ver = vm.heap.version_of(class);
                            let epoch = vm.class_proto_epoch;
                            let chain_epoch = vm.heap.chain_epoch;
                            #[cfg(not(feature = "safe-sandbox"))]
                            let planned = sym_plan.is_some()
                                || shape_key_plan(vm, after_shape).is_some();
                            #[cfg(feature = "safe-sandbox")]
                            let planned = shape_key_plan(vm, after_shape).is_some();
                            sym_add_memo_put(
                                vm,
                                before,
                                class,
                                kidx,
                                kver,
                                after_shape,
                                class_ver,
                                epoch,
                                chain_epoch,
                                &hops[..n],
                                planned,
                            );
                        }
                    }
                    return 0;
                }
            }
        }
        if matches!(vm.heap.get(oidx), HeapObj::Set(_) | HeapObj::Map { .. }) {
            // Own Symbol property writes on Set/Map subclasses (e.g. LinkeDOM's
            // `class DOMTokenList extends Set { constructor(el) { this[OWNER] = el; } }`)
            // live in `arr_props`. Serve both existing writable updates and new
            // extensible appends after verifying the prototype chain has no
            // accessor / non-writable binding for the Symbol key.
            let mut sym_buf = [0u8; 32];
            let sym_len = match vm.heap.get(key.heap_index()) {
                HeapObj::Symbol { prop_key, .. } if prop_key.len() <= sym_buf.len() => {
                    sym_buf[..prop_key.len()].copy_from_slice(prop_key.as_bytes());
                    Some(prop_key.len())
                }
                _ => None,
            };
            if let Some(n) = sym_len {
                // SAFETY: copied from valid UTF-8 `prop_key`.
                let k = unsafe { std::str::from_utf8_unchecked(&sym_buf[..n]) };
                if let Some(m) = vm.arr_props.get_mut(&oidx) {
                    if let Some(i) = m.pos(k) {
                        let a = m.attr_at(i);
                        if !a.accessor && a.writable && !m.val_at(i).is_uninitialized() {
                            m.set_val_at(i, Value::from_bits(val_bits));
                            return 0;
                        }
                        return crate::codegen::SELF_CALL_DEOPT;
                    }
                    if !m.extensible {
                        return crate::codegen::SELF_CALL_DEOPT;
                    }
                }
                // Walk explicit prototype chain (starting at `proto_of[oidx]`)
                // to prove no inherited accessor or non-writable data property
                // intercepts `k`. Plain Set/Map without explicit subclass proto
                // (`proto_of == None`) fall back cleanly to the interpreter.
                if let Some(mut cur_val) = vm.proto_of.get_copied(oidx) {
                    let mut clear = true;
                    let mut hops = 0usize;
                    while cur_val.is_heap() {
                        if hops >= 16 {
                            clear = false;
                            break;
                        }
                        hops += 1;
                        let p = cur_val.heap_index();
                        if !vm.ic_obj_ok(p) {
                            clear = false;
                            break;
                        }
                        match vm.heap.get(p) {
                            HeapObj::Object(pm) if !pm.is_ctor && pm.class.is_none() => {
                                if let Some(pi) = crate::vm::ic::own_pos_in(&vm.own_slot_cache, pm, k) {
                                    let pa = pm.attr_at(pi);
                                    if pa.accessor || !pa.writable {
                                        clear = false;
                                    }
                                    break;
                                }
                            }
                            _ => {
                                clear = false;
                                break;
                            }
                        }
                        cur_val = match vm.proto_of.get_copied(p) {
                            Some(next) => next,
                            None if vm.obj_proto == 0 || p == vm.obj_proto => Value::NULL,
                            None => Value::heap(vm.obj_proto),
                        };
                    }
                    if clear {
                        vm.note_regexp_own_prop(oidx);
                        let added = vm.set_arr_prop_entry(oidx, k, Value::from_bits(val_bits));
                        if added {
                            vm.heap.bump_version(oidx);
                        }
                        return 0;
                    }
                }
            }
        }
    }
    let i = if key.is_number() {
        match array_index(key) {
            Some(i) => i,
            None => return crate::codegen::SELF_CALL_DEOPT, // negative/fractional → interpreter
        }
    } else if key.is_heap() && matches!(vm.heap.get(arr.heap_index()), HeapObj::Array(_)) {
        match vm.heap.get(key.heap_index()) {
            HeapObj::Str(js) if js.is_ascii() => {
                match super::helpers_numeric::canonical_index_str(js.as_str_wf()) {
                    Some(i) => i,
                    None => return crate::codegen::SELF_CALL_DEOPT,
                }
            }
            _ => return crate::codegen::SELF_CALL_DEOPT,
        }
    } else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    // A TypedArray element write with a NUMBER value mirrors ta_element_set
    // (coercion of a plain number is unobservable; bounds re-check, silent OOB
    // no-op). A non-number value (observable ToNumber/ToBigInt), a BigInt
    // element kind, or a fractional/huge key (caught by array_index above for
    // the fractional case → deopt) defers to the interpreter.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    {
        let aidx = arr.heap_index();
        let slot = vm.ta_read_cache[crate::vm::ta_read_cache_slot(aidx)];
        if slot.ta_idx == aidx && slot.epoch == vm.ab_detach_epoch && slot.writable {
            let val = Value::from_bits(val_bits);
            if i < slot.len {
                // SAFETY: `slot` is valid for `ab_detach_epoch`, writable, and `i < slot.len`.
                if unsafe { slot.write_in_bounds_fast(i, val) } {
                    return 0;
                }
            } else if val.is_number() {
                return 0;
            }
        }
    }
    let aidx = arr.heap_index();
    let val = Value::from_bits(val_bits);
    match vm.heap.get(aidx) {
        HeapObj::TypedArray { .. } => {
            return ta_fast_set(vm, aidx, i, val);
        }
        HeapObj::Object(_) => {
            // `o[n] = v` on a plain object: the interpreter's lane, shared.
            return if vm.plain_index_key_set(aidx, i, val) {
                0
            } else {
                crate::codegen::SELF_CALL_DEOPT
            };
        }
        HeapObj::Array(items) => {
            let len = items.len();
            let is_append = i == len;
            let creates_new_index = i >= len || items[i].is_hole();
            // A side table may hold a special index (accessor / non-writable /
            // arr_props value) — deopt to the interpreter's override-aware set_prop.
            if !vm.arr_props.is_empty() && vm.arr_props.has(aidx) {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            if creates_new_index
                && (vm.array_proto_has_index
                    || (!vm.array_length_nonwritable.is_empty()
                        && vm.array_length_nonwritable.contains(&aidx))
                    || vm.proto_of.has(aidx)
                    || (!vm.array_js_len.is_empty() && vm.array_js_len.has(aidx)))
            {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            if !is_append && i < len && array_store_nobump_enabled() {
                if vm.heap.array_store_in_place(aidx, i, val) {
                    settle_arr_mirror_after_store(vm, aidx);
                    return 0;
                }
            }
            if is_append {
                if vm.heap.array_push_val(aidx, val).is_some() {
                    settle_arr_mirror_after_store(vm, aidx);
                    return 0;
                }
            }
        }
        _ => return crate::codegen::SELF_CALL_DEOPT,
    }
    match vm.heap.get_mut(aidx) {
        HeapObj::Array(items) => {
            let len = items.len();
            if i < len {
                items[i] = val; // in-range store
            } else if i == len {
                items.push(val); // append (grow by one)
            } else if i - len <= 64 && items.try_reserve((i - len) + 1).is_ok() {
                // Small bounded hole-grow (e.g. `byDepth[depth] = out` on `[]`
                // with `depth = 1..4`): prototype/length/arr_props guards above
                // already passed, and `try_reserve` guarantees no OOM unwind
                // across the `extern "efiapi"` boundary.
                items.resize(i, Value::HOLE);
                items.push(val);
            } else {
                // A large sparse write (i > len + 64) could allocate hugely.
                // Deopt so the INTERPRETER does the resize safely.
                return crate::codegen::SELF_CALL_DEOPT;
            }
            settle_arr_mirror_after_store(vm, aidx);
            0
        }
        _ => crate::codegen::SELF_CALL_DEOPT, // non-array → interpreter
    }
}

/// After [`jit_set_index`] stored into the dense Array `aidx` (whose side
/// table it has excluded): settle the array's mirror entry under
/// `jit_get_index`'s other conditions, so emitted element writes
/// (`emit_arr_mirror_set`) and reads serve the next ones. Only reads settled
/// it, and an array only ever written (a ring buffer of objects, a result
/// filled by index) sent every store through this helper and its barrier.
#[cfg(jit_native)]
#[inline(always)]
pub(super) fn settle_arr_mirror_after_store(vm: &mut Vm<'_>, aidx: u32) {
    if (vm.arguments_objs.is_empty() || !vm.arguments_objs.contains_key(&aidx))
        && (vm.array_js_len.is_empty() || !vm.array_js_len.contains_key(&aidx))
        && (vm.array_length_nonwritable.is_empty()
            || !vm.array_length_nonwritable.contains(&aidx))
    {
        vm.heap.repair_arr_mirror(aidx);
    }
}

/// Read-only mirror of `ta_element_get` for the non-BigInt element kinds:
/// returns the element's Value bits (undefined for OOB / detached / shrunk
/// views, exactly like the interpreter), or `None` for a BigInt kind (whose
/// result would allocate — the caller deopts).
///
/// The interpreter's read (`ta_interp_numeric_get_view`): one look at the
/// view and its buffer, a fixed-width load, an integer kind an integer Value.
/// This helper's own copy re-read the view for its length, probed the
/// length-tracking set unguarded and copied the element through `memcpy`;
/// with its caller it was 45% of dataview-binary with the JIT on.
#[cfg(jit_native)]
fn ta_fast_get_bits(vm: &Vm, ta_idx: u32, i: usize) -> Option<u64> {
    let HeapObj::TypedArray {
        buffer,
        kind,
        byte_offset,
        length,
    } = vm.heap.get(ta_idx)
    else {
        return None;
    };
    if native::TA_KINDS[*kind as usize].2 {
        return None; // BigInt64/BigUint64 → interpreter (allocates)
    }
    let view = crate::vm::typedarray::TaInterpNumericView::from_matched_non_bigint(
        ta_idx,
        *buffer,
        *kind,
        *byte_offset,
        *length,
    );
    vm.ta_interp_numeric_get_view(view, i).map(Value::bits)
}

/// Mirror of `ta_element_set` for a NUMBER value on a non-BigInt element kind
/// (a plain number's ToNumber coercion is unobservable, so the interpreter's
/// coerce-then-recheck order collapses to this): bounds-check against the
/// effective length, encode, store; OOB / detached is the spec'd silent no-op.
/// Returns 0 (done) or `SELF_CALL_DEOPT` (BigInt kind / non-number value).
#[cfg(jit_native)]
fn ta_fast_set(vm: &mut Vm, ta_idx: u32, i: usize, val: Value) -> u64 {
    let (buffer, kind, byte_offset, length) = match vm.heap.get(ta_idx) {
        HeapObj::TypedArray {
            buffer,
            kind,
            byte_offset,
            length,
        } => (*buffer, *kind, *byte_offset, *length),
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    // A view of an immutable buffer: the interpreter's [[Set]] returns false
    // (and throws in strict code).
    if kind >= 9 || !val.is_number() || vm.ta_view_immutable(ta_idx) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    {
        if (vm.ta_tracking.is_empty() || !vm.ta_tracking.contains(&ta_idx))
            && (vm.ab_max.is_empty() || !vm.ab_max.contains_key(&buffer))
            && (vm.shared_buffers.is_empty() || !vm.shared_buffers.contains(&buffer))
        {
            let size = native::TA_KINDS[kind as usize].1;
            if let HeapObj::ArrayBuffer {
                data,
                detached: false,
            } = vm.heap.get_mut(buffer)
            {
                if byte_offset <= data.len() && length <= (data.len() - byte_offset) / size {
                    // SAFETY: `byte_offset + length * size <= data.len()` and buffer is non-immutable.
                    let ptr = unsafe { data.as_mut_ptr().add(byte_offset) };
                    let slot = crate::vm::TaReadSlot {
                        ptr,
                        len: length,
                        ta_idx,
                        epoch: vm.ab_detach_epoch,
                        kind,
                        writable: true,
                    };
                    vm.ta_read_cache[crate::vm::ta_read_cache_slot(ta_idx)] = slot;
                    if i >= length {
                        return 0;
                    }
                    // SAFETY: `slot` was just populated for this epoch, writable, and `i < length`.
                    if unsafe { slot.write_in_bounds_fast(i, val) } {
                        return 0;
                    }
                }
            }
        }
    }
    let f = if val.is_int() {
        val.as_int() as f64
    } else {
        val.as_f64()
    };
    if i >= vm.ta_effective_len(ta_idx).unwrap_or(0) {
        return 0; // silent OOB no-op (matches ta_element_set after coercion)
    }
    let size = native::TA_KINDS[kind as usize].1;
    let bytes = crate::vm::helpers_numeric::ta_encode(kind, f);
    if let HeapObj::ArrayBuffer { data, detached } = vm.heap.get_mut(buffer) {
        if !*detached {
            let off = byte_offset + i * size;
            if off + size <= data.len() {
                data[off..off + size].copy_from_slice(&bytes[..size]);
            }
        }
    }
    0
}

/// Win64 helper for Tier C's typed-array receiver cache (`emit_ta_cache_get`):
/// first record in the 40-byte frame slot at `slot` what lets the next read
/// through the same register skip every call, then the read itself, exactly
/// as [`jit_get_index`] does it.
///
/// The record is `[receiver bits, element base, element count, kind | slot
/// version << 32, buffer epoch]`. Emitted code trusts the base only while
/// the receiver is the same object (bits and slot version: a slot freed and
/// reused by another object has a new version) and no buffer has moved or
/// been detached since (`heap::TA_DATA_EPOCH`, read before the buffer).
/// Anything but a fixed-length numeric view over a live buffer of its own
/// records a count of 0, which sends later reads through that receiver
/// straight to `jit_get_index` without coming back here: a dense Array the
/// mirror missed, a length-tracking view, a BigInt or Float16 kind, a
/// WebAssembly memory's view. Runs no user code and never allocates.
///
/// Pure TypedArray record fill for loop-preheader hoisting (`ZIPP_NO_OPT_TA_HOIST`):
/// populates the 40-byte stack record at `slot` for `obj_bits` with zero JS side
/// effects, zero allocation, and no element read.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `slot` points to 40 writable bytes.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_ta_cache_fill_only(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    slot: *mut u64,
) {
    if vm.is_null() || slot.is_null() {
        return;
    }
    // SAFETY: as `ta_cache_fill`.
    unsafe { ta_cache_fill(vm, obj_bits, slot) };
}

/// # Safety
/// `vm` is a valid `*mut Vm`; `slot` points to 40 writable bytes.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_get_index_ta_fill(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    key_bits: u64,
    slot: *mut u64,
) -> u64 {
    // SAFETY: as `ta_cache_fill`.
    unsafe { ta_cache_fill(vm, obj_bits, slot) };
    jit_get_index(vm, obj_bits, key_bits)
}

/// [`jit_get_index_ta_fill`] for an element write: the record, then the
/// write exactly as [`jit_set_index`] makes it, whose result it returns.
///
/// # Safety
/// As [`jit_get_index_ta_fill`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_set_index_ta_fill(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    key_bits: u64,
    val_bits: u64,
    slot: *mut u64,
) -> u64 {
    // SAFETY: as `ta_cache_fill`.
    unsafe { ta_cache_fill(vm, obj_bits, slot) };
    jit_set_index(vm, obj_bits, key_bits, val_bits)
}

/// Record `obj_bits` at `slot` when it is a typed array, and only then: the
/// record of any other receiver would be a declined one, and an element
/// access through a register that holds a different object each time (a
/// field read off a new instance per call) filled one per access.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `slot` points to 40 writable bytes.
#[cfg(jit_native)]
#[inline(always)]
unsafe fn ta_cache_fill(vm: *mut core::ffi::c_void, obj_bits: u64, slot: *mut u64) {
    let vm = unsafe { &*(vm as *const Vm) };
    let v = Value::from_bits(obj_bits);
    if !v.is_heap() || !matches!(vm.heap.get(v.heap_index()), HeapObj::TypedArray { .. }) {
        // Record a lightweight 2-word declined marker (`obj_bits`, `count = 0`)
        // so repeated Int-indexed reads of the same non-TA object in a loop
        // (`str[i]`, `arr[i]`) skip `jit_get_index_ta_fill` on later iterations.
        unsafe {
            *slot = obj_bits;
            *slot.add(2) = 0;
        }
        return;
    }
    for (k, word) in vm.ta_cache_record(obj_bits).into_iter().enumerate() {
        // SAFETY: the caller's slot holds five words.
        unsafe { *slot.add(k) = word };
    }
}

#[cfg(jit_native)]
impl Vm<'_> {
    /// The record `jit_get_index_ta_fill` stores for `obj_bits`. Inlined, so
    /// its words are stored into the slot directly: returned through the
    /// stack, they were copied on with 16-byte loads over 8-byte stores,
    /// which cannot forward (4% of dataview-binary, whose views are new
    /// receivers often enough to refill).
    #[inline(always)]
    fn ta_cache_record(&self, obj_bits: u64) -> [u64; 5] {
        let epoch = crate::heap::TA_DATA_EPOCH.load(std::sync::atomic::Ordering::Relaxed);
        let v = Value::from_bits(obj_bits);
        if !v.is_heap() {
            // Bits 0 with epoch 0 never match a receiver: every epoch is >= 1.
            return [0; 5];
        }
        let idx = v.heap_index();
        let version = u64::from(self.heap.version_of(idx)) << 32;
        let declined = [obj_bits, 0, 0, 0xFF | version, epoch];
        let HeapObj::TypedArray {
            buffer,
            kind,
            byte_offset,
            length,
        } = *self.heap.get(idx)
        else {
            return declined;
        };
        let (size, bigint) = (native::TA_KINDS[kind as usize].1, native::TA_KINDS[kind as usize].2);
        if kind > 8 || bigint || (!self.ta_tracking.is_empty() && self.ta_tracking.contains(&idx)) {
            return declined;
        }
        let HeapObj::ArrayBuffer { data, detached: false } = self.heap.get(buffer) else {
            return declined;
        };
        if length.checked_mul(size).and_then(|bytes| bytes.checked_add(byte_offset)).is_none_or(|end| end > data.len()) {
            return declined;
        }
        let base = match data {
            crate::heap::AbData::Local(bytes) => bytes.as_ptr(),
            crate::heap::AbData::Shared(m) => m.base_ptr() as *const u8,
            #[cfg(feature = "webassembly")]
            crate::heap::AbData::External(_) => return declined,
        };
        // Byte 25: an element write may go through the record (not a view
        // of an immutable buffer).
        let writable = u64::from(!self.ta_view_immutable(idx)) << 8;
        // In bounds by the check above (an empty view's offset may be the end).
        [obj_bits, base.wrapping_add(byte_offset) as u64, length as u64, u64::from(kind) | writable | version, epoch]
    }
}


/// A pinned-TypedArray region snapshot: receiver identity bits, raw element
/// base pointer (buffer data + byteOffset) and element count. `repr(C)` with
/// the fixed layout the region's stack slot uses (`obj_bits @0, base @8,
/// len @16, flags @24`).
#[cfg(jit_native)]
#[repr(C)]
pub struct TaSnap {
    pub obj_bits: u64,
    pub base: u64,
    pub len: u64,
    /// Bit 0: the bytes live in this VM's non-shared `AbData::Local` store.
    ///
    /// Every JIT pin slot was already 32 bytes, so publishing this fourth
    /// qword changes no frame layout. The nested-DataView reduction uses it to
    /// reject SharedArrayBuffer: another agent may mutate shared bytes while a
    /// collapsed loop would otherwise assume that one measured pass repeats.
    pub flags: u64,
}

#[cfg(jit_native)]
pub(crate) const TA_SNAP_LOCAL: u64 = 1;

/// The snapshot's Array receiver has no own overlay/virtual length, uses the
/// intrinsic Array -> Object chain (whose two anchors have not been relinked),
/// and the sticky indexed-prototype protector is still clear.
/// A pinned `HasProp` may therefore answer a HOLE or positive OOB Int as absent.
#[cfg(jit_native)]
pub(crate) const TA_SNAP_INDEX_ABSENT: u64 = 1 << 1;

/// The snapshot's Array receiver has a writable `length` (B264). A hole-fill
/// below `length` does not move `length`, but `jit_set_index` deopts every
/// new-index store on a non-writable length, so the inline store lane fills a
/// hole only when this bit AND `TA_SNAP_INDEX_ABSENT` are both set.
#[cfg(jit_native)]
pub(crate) const TA_SNAP_LEN_WRITABLE: u64 = 1 << 2;

#[cfg(jit_native)]
#[inline]
fn dense_array_snap_flags(vm: &Vm<'_>, idx: u32) -> u64 {
    let protected = crate::codegen::hasprop_pin_absent_enabled()
        && !vm.array_proto_has_index
        && !vm.proto_of.contains_key(&idx)
        && vm.arr_proto != 0
        && vm.obj_proto != 0
        && !vm.proto_of.contains_key(&vm.arr_proto)
        && !vm.proto_of.contains_key(&vm.obj_proto);
    TA_SNAP_LOCAL
        | if protected { TA_SNAP_INDEX_ABSENT } else { 0 }
        | if vm.array_length_nonwritable.contains(&idx) {
            0
        } else {
            TA_SNAP_LEN_WRITABLE
        }
}

/// `ZIPP_ICSTATS=1` evidence counter for B244. It deliberately lives on the
/// helper side: an epoch hit emits no call, so comparing fresh-process counts
/// with the kill switch on/off directly measures the collapsed work. Off, the
/// already-out-of-line helper pays one relaxed latch load.
#[cfg(jit_native)]
mod tasnapshotstats {
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

    static ON: AtomicU8 = AtomicU8::new(2);
    static ALL: AtomicU64 = AtomicU64::new(0);
    static ARRAYS: AtomicU64 = AtomicU64::new(0);

    #[inline]
    fn enabled() -> bool {
        match ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => {
                let on = crate::icstats_enabled() as u8;
                ON.store(on, Ordering::Relaxed);
                on == 1
            }
        }
    }

    #[inline]
    pub(super) fn call(kind: u32) {
        if enabled() {
            ALL.fetch_add(1, Ordering::Relaxed);
            if u8::try_from(kind)
                .ok()
                .is_some_and(crate::codegen::is_arr_pin)
            {
                ARRAYS.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn dump() -> (u64, u64) {
        (ALL.load(Ordering::Relaxed), ARRAYS.load(Ordering::Relaxed))
    }
}

/// `ZIPP_ICSTATS=1` diagnostic counter for absent `HasProp` answers emitted
/// directly from a pinned Array snapshot. The ordinary path pays nothing: the
/// MEM compiler only emits the locked increment when the stats latch is on.
#[cfg(jit_native)]
pub(crate) mod haspropabsentstats {
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

    static ON: AtomicU8 = AtomicU8::new(2);
    static HITS: AtomicU64 = AtomicU64::new(0);

    #[inline]
    fn enabled() -> bool {
        match ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => {
                let on = crate::icstats_enabled() as u8;
                ON.store(on, Ordering::Relaxed);
                on == 1
            }
        }
    }

    #[inline]
    pub(crate) fn stats_enabled() -> bool {
        enabled()
    }

    /// A static AtomicU64 has a permanent, naturally aligned address. Emitted
    /// code uses `lock inc` exactly like the cross-call counters.
    pub(crate) fn counter_addr() -> usize {
        &HITS as *const AtomicU64 as usize
    }

    pub fn dump() -> u64 {
        HITS.load(Ordering::Relaxed)
    }
}

#[cfg(jit_native)]
pub use haspropabsentstats::dump as hasprop_pin_absent_stats;

/// Win64 helper: (re)derive a pinned TypedArray's `{obj_bits, base, len, flags}` into
/// a region stack slot. Validates: heap TypedArray of the EXPECTED kind, buffer
/// attached and the view in bounds (`ta_effective_len`); a length-only TA marker
/// additionally revalidates the pristine inherited `.length` getter and declines
/// a concurrently-growable shared length-tracking view. Ineligible → all-zero
/// (the region's per-access identity guard then never matches and the access
/// takes the generic-helper fallback — full interpreter semantics, no deopt
/// storm). The base points into `AbData`: a Local Vec's heap allocation (moves
/// only on resize/detach — user code, after which the region re-derives) or a
/// SharedMem allocation (FIXED for the Arc's lifetime; concurrent `grow` moves
/// only the visible length, so a stale `len` is a conservative lower bound).
/// Runs no user code and never allocates.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `out` points to a writable 32-byte slot.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_ta_snapshot(
    vm: *mut core::ffi::c_void,
    ta_bits: u64,
    packed_kind: u32,
    out: *mut TaSnap,
) {
    let kind = packed_kind & 0xff;
    let method_mask = packed_kind >> 8;
    tasnapshotstats::call(kind);
    // SAFETY: exclusive view (mutable only to derive *mut data pointers).
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let v = Value::from_bits(ta_bits);
    let snap = (|| {
        if !v.is_heap() {
            return None;
        }
        let idx = v.heap_index();
        if let Ok(marker) = u8::try_from(kind) {
            if let Some(expected_kind) = crate::codegen::ta_len_base_kind(marker) {
                // TypedArray `.length` pin: unlike an element pin this never
                // publishes/uses a raw data pointer. Its licence is the LIVE
                // inherited-property proof plus the exact effective length.
                // Rechecking here (not merely in the OSR planner) makes an own
                // override, prototype replacement/shadow, detach, or RAB OOB
                // state fail to the all-zero snapshot and exact-ip fallback.
                let (buffer, actual_kind) = match vm.heap.get(idx) {
                    HeapObj::TypedArray { buffer, kind, .. } => (*buffer, *kind),
                    _ => return None,
                };
                if actual_kind != expected_kind
                    || !vm.ta_length_is_intrinsic(idx)
                    // A GSAB length-tracking view may grow concurrently while
                    // native code is running. A fixed view's reported length
                    // cannot change on grow and remains safe.
                    || (vm.ta_tracking.contains(&idx)
                        && vm.shared_buffers.contains(&buffer))
                {
                    return None;
                }
                let len = vm.ta_effective_len(idx)?;
                let flags = match vm.heap.get(buffer) {
                    HeapObj::ArrayBuffer { data, detached } if !*detached => match data {
                        crate::heap::AbData::Local(_) => TA_SNAP_LOCAL,
                        #[cfg(feature = "webassembly")]
                        crate::heap::AbData::External(_) => TA_SNAP_LOCAL,
                        crate::heap::AbData::Shared(_) => 0,
                    },
                    _ => return None,
                };
                return Some(TaSnap {
                    obj_bits: ta_bits,
                    // The marker can only be consumed by GetProp `length`.
                    // Leaving base null makes any accidental element use fail
                    // loudly instead of exposing backing storage.
                    base: 0,
                    len: len as u64,
                    flags,
                });
            }
        }
        if kind == crate::codegen::STR_PIN_KIND as u32 {
            // String pin: snapshot a FLAT ASCII string's byte buffer (ptr + units).
            // ASCII guarantees byte i == UTF-16 unit i, so `charCodeAt(i)` is a
            // direct byte load. A rope / non-ASCII / non-string snapshots zero
            // (the region's identity guard then misses → generic helper, which
            // flattens / handles surrogates). Strings are immutable in this VM, so
            // the (ptr, len) only goes stale if the object is replaced (different
            // bits → guard miss) or GC frees it (only across a user-code helper,
            // after which the region re-snapshots).
            //
            // B191: the pin licenses RAW `charCodeAt` byte loads with no per-op
            // proof, so the snapshot itself requires the boot intrinsic. Only
            // user code can shadow, and every user-code helper re-snapshots —
            // so region-pass granularity is exact. A shadow zeroes the
            // snapshot; the identity guard then misses to the generic route.
            if !vm.char_code_at_is_intrinsic() {
                return None;
            }
            // The address is the string's own buffer, never the bytes a
            // short string keeps in its heap slot (`Heap::ascii_str_buffer`).
            return vm.heap.ascii_str_buffer(idx).map(|(base, len)| TaSnap {
                obj_bits: ta_bits,
                base: base as u64,
                len: len as u64,
                flags: TA_SNAP_LOCAL,
            });
        }
        if crate::codegen::is_arr_pin(kind as u8) {
            // Dense-Array pin: base = the `Vec<Value>` storage pointer, len =
            // its element count. DECLINE (→ None → all-zero slot → the region's
            // per-access identity guard misses → generic helper) when the array
            // carries an `arr_props` overlay (a defineProperty'd / sparse-overlay
            // index whose value/accessor is NOT in the dense Vec) or is a mapped
            // `arguments` object (a live index reads a formal's register) — both
            // need the interpreter's override-aware get_index. The base goes
            // stale on any Vec growth/realloc. The region re-derives it after
            // direct growth ops; after native cross calls B244 may reuse it
            // only when the saturating Array-mutation epoch and the pin's live
            // source identity both still match.
            // Array pin method bit zero licenses only the exact boot
            // %Array.prototype%.push value.  Capture-first INT emission writes
            // that saved callable into the bytecode callee slot, so a replaced,
            // deleted, accessor, or child-realm slot must zero the snapshot
            // before the region body can materialise it.  Unknown method bits
            // fail closed.
            if method_mask & !1 != 0
                || (method_mask & 1 != 0 && !vm.array_push_is_intrinsic())
                || vm.arr_props.contains_key(&idx)
                || vm.array_js_len.contains_key(&idx)
                || vm.arguments_objs.contains_key(&idx)
            {
                return None;
            }
            let flags = dense_array_snap_flags(vm, idx);
            return match vm.heap.get(idx) {
                HeapObj::Array(items) => Some(TaSnap {
                    obj_bits: ta_bits,
                    base: items.as_ptr() as u64,
                    len: items.len() as u64,
                    flags,
                }),
                _ => None,
            };
        }
        if kind == crate::codegen::DV_PIN_KIND as u32 {
            // DataView pin: base = data + byteOffset, len = byteLength; the
            // view must be attached and (on a shrunk resizable buffer) still
            // in bounds — mirroring dataview_method's IsViewOutOfBounds.
            // The raw native lane also bypasses ordinary member lookup.  Every
            // method it may execute is therefore encoded in the high bits of
            // the snapshot tag and re-proved here at each native entry.
            if method_mask == 0
                || (0..crate::vm::native::DV_PROTO_METHODS.len()).any(|method| {
                    method_mask & (1u32 << method) != 0
                        && vm
                            .dataview_method_is_intrinsic(
                                idx,
                                crate::vm::native::DV_PROTO_METHODS[method],
                            )
                            .is_none()
                })
            {
                return None;
            }
            let (buffer, byte_offset, byte_length) = match vm.heap.get(idx) {
                HeapObj::DataView {
                    buffer,
                    byte_offset,
                    byte_length,
                    ..
                } => (*buffer, *byte_offset, *byte_length),
                _ => return None,
            };
            // A length-tracking GSAB can grow concurrently without any VM call
            // that would refresh this region-entry snapshot. Decline that pin;
            // the per-access helper below reads its live length instead.
            // An immutable buffer: the native lane's setters would write it.
            if (!vm.dv_tracking.is_empty()
                && vm.dv_tracking.contains(&idx)
                && vm.shared_buffers.contains(&buffer))
                || (!vm.immutable_buffers.is_empty() && vm.immutable_buffers.contains(&buffer))
            {
                return None;
            }
            let live_len = match vm.heap.get(buffer) {
                HeapObj::ArrayBuffer { data, detached } if !*detached => {
                    vm.dv_effective_len_at(idx, byte_offset, byte_length, data.len())?
                }
                _ => return None,
            };
            let (base, flags) = match vm.heap.get_mut(buffer) {
                HeapObj::ArrayBuffer { data, detached } if !*detached => match data {
                    crate::heap::AbData::Local(v) => (v.as_mut_ptr(), TA_SNAP_LOCAL),
                    #[cfg(feature = "webassembly")]
                    crate::heap::AbData::External(e) => (e.ptr as *mut u8, TA_SNAP_LOCAL),
                    crate::heap::AbData::Shared(m) => (m.base_ptr(), 0),
                },
                _ => return None,
            };
            return Some(TaSnap {
                obj_bits: ta_bits,
                base: unsafe { base.add(byte_offset) } as u64,
                len: live_len as u64,
                flags,
            });
        }
        let (buffer, k, byte_offset) = match vm.heap.get(idx) {
            HeapObj::TypedArray {
                buffer,
                kind,
                byte_offset,
                ..
            } => (*buffer, *kind, *byte_offset),
            _ => return None,
        };
        // An immutable buffer: a pinned element store would write it.
        if k as u32 != kind || k >= 9 || vm.ta_view_immutable(idx) {
            return None;
        }
        let len = vm.ta_effective_len(idx)?;
        let (base, flags) = match vm.heap.get_mut(buffer) {
            HeapObj::ArrayBuffer { data, detached } if !*detached => match data {
                crate::heap::AbData::Local(v) => (v.as_mut_ptr(), TA_SNAP_LOCAL),
                #[cfg(feature = "webassembly")]
                crate::heap::AbData::External(e) => (e.ptr as *mut u8, TA_SNAP_LOCAL),
                crate::heap::AbData::Shared(m) => (m.base_ptr(), 0),
            },
            _ => return None,
        };
        // ta_effective_len guarantees byte_offset + len*size fits the live
        // buffer, and an empty view has byte_offset 0 — the add stays in
        // (or one-past) the allocation.
        let ptr = unsafe { base.add(byte_offset) };
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        if flags == TA_SNAP_LOCAL
            && crate::codegen::ta_read_cache_jit_enabled()
            && (vm.ta_tracking.is_empty() || !vm.ta_tracking.contains(&idx))
            && (vm.ab_max.is_empty() || !vm.ab_max.contains_key(&buffer))
            && (vm.shared_buffers.is_empty() || !vm.shared_buffers.contains(&buffer))
        {
            vm.ta_read_cache[crate::vm::ta_read_cache_slot(idx)] = crate::vm::TaReadSlot {
                ptr,
                len,
                ta_idx: idx,
                epoch: vm.ab_detach_epoch,
                kind: k,
                writable: true,
            };
        }
        Some(TaSnap {
            obj_bits: ta_bits,
            base: ptr as u64,
            len: len as u64,
            flags,
        })
    })()
    .unwrap_or(TaSnap {
        obj_bits: 0,
        base: 0,
        len: 0,
        flags: 0,
    });
    // SAFETY: caller passes a valid slot pointer.
    unsafe { core::ptr::write(out, snap) };
}

/// Win64 helper for a pinned Uint8Clamped store of a DOUBLE value: JS
/// ToUint8Clamp (clamp to [0,255], round-half-to-even) then the byte store.
/// Pure — no vm, no allocation, no user code (the caller already bounds-checked
/// `addr` against the pinned snapshot).
///
/// # Safety
/// `addr` is in-bounds for the pinned buffer (caller-checked).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_ta_clamp_store(addr: *mut u8, val_bits: u64) {
    let b = crate::vm::helpers_numeric::clamp_u8(f64::from_bits(val_bits));
    // SAFETY: caller-checked bounds.
    unsafe { *addr = b };
}

/// Win64 helper for a whitelisted region `dv.get*(pos[, littleEndian])`
/// (DataView read). Mirrors `dataview_method`'s get path for the non-BigInt,
/// non-Float16 kinds: integral non-negative number `pos` (anything needing
/// ToIndex coercion/throws → deopt), ToBoolean(le) via the read-only `truthy`,
/// detached / shrunk-OOB view or out-of-range read → deopt (the interpreter
/// re-executes and throws the spec'd TypeError/RangeError). No allocation, no
/// user code. The helper also repeats the live DataView-method identity proof:
/// a zeroed/refreshed pin falls here after a prototype replacement, and must
/// deopt to ordinary Get+Call rather than silently execute the intrinsic by
/// receiver kind. `kind` arrives via the 5th-arg stack slot.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_dv_get(
    vm: *mut core::ffi::c_void,
    dv_bits: u64,
    pos_bits: u64,
    le_bits: u64,
    kind: u32,
) -> u64 {
    let dv = Value::from_bits(dv_bits);
    let posv = Value::from_bits(pos_bits);
    if !dv.is_heap() || !posv.is_number() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: read-only view; the running region holds no conflicting borrow.
    let vm = unsafe { &*(vm as *const Vm) };
    let method = match kind {
        0 => "getInt8",
        1 => "getUint8",
        3 => "getInt16",
        4 => "getUint16",
        5 => "getInt32",
        6 => "getUint32",
        7 => "getFloat32",
        8 => "getFloat64",
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    if vm
        .dataview_method_is_intrinsic(dv.heap_index(), method)
        .is_none()
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let (buffer, byte_offset, byte_length) = match vm.heap.get(dv.heap_index()) {
        HeapObj::DataView {
            buffer,
            byte_offset,
            byte_length,
            ..
        } => (*buffer, *byte_offset, *byte_length),
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    let pos = match array_index(posv) {
        Some(i) => i,
        // Fractional (ToIndex truncates) or huge → interpreter's to_index.
        None => return crate::codegen::SELF_CALL_DEOPT,
    };
    let kind = kind as u8;
    let size = native::TA_KINDS[kind as usize].1;
    let le = vm.truthy(Value::from_bits(le_bits));
    // IsViewOutOfBounds (detached or shrunk under the view) → TypeError in the
    // interpreter; failed bounds → RangeError. Both deopt.
    let data = match vm.heap.get(buffer) {
        HeapObj::ArrayBuffer { data, detached } if !*detached => data,
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    let Some(view_len) =
        vm.dv_effective_len_at(dv.heap_index(), byte_offset, byte_length, data.len())
    else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    if !(size <= view_len && pos <= view_len - size) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let abs = byte_offset + pos;
    if size > data.len() || abs > data.len() - size {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let mut b = [0u8; 8];
    b[..size].copy_from_slice(&data[abs..abs + size]);
    if !le {
        b[..size].reverse();
    }
    (match kind {
        0 => Value::num(b[0] as i8 as f64),
        1 => Value::num(b[0] as f64),
        3 => Value::num(i16::from_le_bytes([b[0], b[1]]) as f64),
        4 => Value::num(u16::from_le_bytes([b[0], b[1]]) as f64),
        5 => Value::num(i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64),
        6 => Value::num(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64),
        7 => Value::num(f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64),
        _ => Value::num(f64::from_le_bytes(b)),
    })
    .bits()
}

/// Win64 helper for a JIT'd `arr.push(x)` in a region. Appends and returns the
/// new length (Int bits), or `SELF_CALL_DEOPT` for a non-array receiver (the
/// interpreter then resolves the real method). Pins only the register file; the
/// array's Vec may reallocate — safe, no cached pointer.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_array_push(
    vm: *mut core::ffi::c_void,
    arr_bits: u64,
    val_bits: u64,
) -> u64 {
    let arr = Value::from_bits(arr_bits);
    // SAFETY: exclusive view; pins only the register file, not the array's Vec.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let Some(side_table) = array_push_admits(vm, arr) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    // Nursery barrier: `arr.push(youngObj)` on a retained array is B119's
    // dominant old→young idiom — the dedicated push lane must barrier like
    // the `jit_set_index` lane does.
    vm.heap
        .write_barrier_val(arr.heap_index(), Value::from_bits(val_bits));
    let len = match vm
        .heap
        .array_push_val(arr.heap_index(), Value::from_bits(val_bits))
    {
        Some(n) => Value::int(n as i32).bits(),
        None => return crate::codegen::SELF_CALL_DEOPT,
    };
    // The store cleared the array's mirror entry (`Heap::get_mut`): settle
    // it again, so the next read of a method, an element or the length of
    // this array is the emitted one. A stack pushed to and popped from in a
    // loop sent every `stack.push` read through the miss helper for this
    // alone. `jit_get_index`'s conditions are met: no side table (an
    // `arguments` object has one) and, checked above, no virtual length.
    if !side_table {
        vm.heap.repair_arr_mirror(arr.heap_index());
    }
    len
}

/// Room for `n` more elements in the Array `arr_bits`, for `Op::ArrPush` to
/// append them itself: 1, or 0 where it could not all the same.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_array_push_room(vm: *mut core::ffi::c_void, arr_bits: u64, n: u64) -> u64 {
    let arr = Value::from_bits(arr_bits);
    // SAFETY: exclusive view; pins only the register file, not the array's Vec.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if array_push_admits(vm, arr) != Some(false) {
        return 0;
    }
    let idx = arr.heap_index();
    // What the emitted code asks of a prototype of its own.
    if let Some(&proto) = vm.proto_of.get(&idx) {
        if !vm.try_cache_arr_sub_proto(proto) {
            return 0;
        }
    }
    if !matches!(vm.heap.get(idx), HeapObj::Array(items) if items.len() + (n as usize) < i32::MAX as usize) {
        return 0;
    }
    #[cfg(not(feature = "safe-sandbox"))]
    vm.heap.array_reserve(idx, n as usize);
    #[cfg(feature = "safe-sandbox")]
    if let HeapObj::Array(items) = vm.heap.get_mut(idx) {
        items.reserve(n as usize);
    }
    vm.heap.repair_arr_mirror(idx);
    1
}

/// Whether `arr.push(...)` appends to the elements of `arr` and does nothing
/// else, and if so whether `arr` has a side table.
#[cfg(jit_native)]
fn array_push_admits(vm: &mut Vm, arr: Value) -> Option<bool> {
    if !arr.is_heap() {
        return None;
    }
    // A SPARSE array's length is NOT items.len() — the virtual-length side table
    // governs (push must place the element AT that length and may throw): deopt
    // so the interpreter's length-aware push runs.
    // B191: `push` must still be the boot intrinsic — checked per call (the
    // hoisted eligibility gate below cannot see a mid-region shadow).
    if !vm.array_push_is_intrinsic() {
        return None;
    }
    if vm.array_js_len.contains_key(&arr.heap_index()) {
        return None;
    }
    // An OWN `push` (`arr.push = fn; arr.push(x)`) is what a real Get finds
    // before the prototype's intrinsic, so `fn` must run: the interpreter's
    // lane (`interp_array_push_fast`, B289) declines it, and this one
    // appended instead. It lives in the side table as a named key, which
    // `array_elements_overlaid` below does not see.
    // (Any side table at all leaves the mirror entry unsettled below.)
    let (side_table, own_push) = match (!vm.arr_props.is_empty())
        .then(|| vm.arr_props.get(&arr.heap_index()))
        .flatten()
    {
        Some(m) => (true, m.pos("push").is_some()),
        None => (false, false),
    };
    if own_push {
        return None;
    }
    // `push` is `Set(O, len, v, true)` then `Set(O, "length", …, true)`, and BOTH
    // can fail. This arm was an unconditional `Vec::push`, so on a frozen, sealed
    // or non-extensible array — or one whose `length` was made non-writable —
    // a hot `a.push(x)` silently succeeded and grew the array where the
    // interpreter and node both throw TypeError. `array_ops.rs` gates the
    // interpreter's push on exactly these; this is the missing sibling.
    //
    // Also: a NEW index resolves through OrdinarySet, so an index property on
    // the prototype chain can supply a setter that must run. `array_proto_has_index`
    // is the existing protector for that, and a custom receiver prototype needs
    // the general path too.
    if vm.array_elements_overlaid(arr.heap_index())
        || vm.array_length_nonwritable.contains(&arr.heap_index())
        || vm.array_proto_has_index
    {
        return None;
    }
    if let Some(&first_proto) = vm.proto_of.get(&arr.heap_index()) {
        // Allow simple Array subclasses (e.g. DOM `NodeList extends Array`)
        // whose prototype chain reaches `vm.arr_proto` through plain objects
        // with no `"push"` override and no array-index properties.
        if !first_proto.is_heap() {
            return None;
        }
        let fp_idx = first_proto.heap_index();
        let fp_ver = vm.heap.version_of(fp_idx);
        let ce = vm.heap.chain_epoch;
        if !(vm.arr_push_sub_cache.0 == fp_idx
            && vm.arr_push_sub_cache.1 == fp_ver
            && vm.arr_push_sub_cache.2 == ce)
        {
            let mut cur = fp_idx;
            let mut reached = false;
            let mut hops = 0u32;
            for _ in 0..8 {
                if cur == vm.arr_proto {
                    reached = true;
                    break;
                }
                let HeapObj::Object(map) = vm.heap.get(cur) else {
                    return None;
                };
                if map.slot_len() > 16 || map.pos("push").is_some() {
                    return None;
                }
                for s in 0..map.slot_len() {
                    let k = map.key_at(s);
                    if k.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                        return None;
                    }
                }
                let Some(&next) = vm.proto_of.get(&cur) else {
                    return None;
                };
                if !next.is_heap() {
                    return None;
                }
                cur = next.heap_index();
                hops += 1;
            }
            if !reached {
                return None;
            }
            if hops == 1 {
                vm.arr_push_sub_cache = (fp_idx, fp_ver, ce);
                vm.try_cache_arr_sub_proto(first_proto);
            }
        }
    }
    Some(side_table)
}

/// Win64 helper for a JIT'd `arr.pop()` in a region: removes and returns the
/// last element (or `undefined` for an empty array), or `SELF_CALL_DEOPT`,
/// having done nothing, for every receiver the interpreter's dense arm would
/// not serve in place: not an Array, `pop` shadowed or replaced, any side
/// table (attribute overrides, frozen, sealed, non-extensible, an arguments
/// object), a non-writable or virtual length, a hole in the last slot, or an
/// indexed or replaced prototype (whose Get could run user code).
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_array_pop(vm: *mut core::ffi::c_void, arr_bits: u64) -> u64 {
    let arr = Value::from_bits(arr_bits);
    if !arr.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: exclusive view; the array's Vec is not cached across the call.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = arr.heap_index();
    if !matches!(vm.heap.get(idx), HeapObj::Array(items)
            if !items.last().is_some_and(|v| v.is_hole()))
        || !vm.array_pop_is_intrinsic()
        || vm.arr_props.contains_key(&idx)
        || vm.array_js_len.contains_key(&idx)
        || vm.array_length_nonwritable.contains(&idx)
        || vm.array_proto_has_index
        || vm.proto_of.contains_key(&idx)
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let value = match vm.heap.get_mut(idx) {
        HeapObj::Array(items) => items.pop().unwrap_or(Value::UNDEFINED),
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    // As the interpreter's arm: a for-in snapshot's liveness guard sees it.
    vm.heap.bump_version(idx);
    // As `jit_array_push`: the mirror entry, settled again (a side table
    // and a virtual length were excluded above).
    vm.heap.repair_arr_mirror(idx);
    value.bits()
}

#[cfg(jit_native)]
impl Vm<'_> {
    /// Record `first_proto` as the VM's cached 1-hop clean `Array` subclass
    /// prototype (e.g. DOM `NodeList.prototype` / `NamedNodeMap.prototype`)
    /// when it is a plain `HeapObj::Object` whose `[[Prototype]]` is
    /// `self.arr_proto`, has `<= 16` slots, does not override any of the
    /// methods served by the shared dense array stubs (`push`, `pop`,
    /// `indexOf`, `includes`, `at`) or `@@iterator`, and has no ASCII-digit own key.
    ///
    /// Return true on a valid hit or successful fill. A failed refresh can
    /// leave a stale entry with the same identity and epoch but an old version.
    /// Native stubs guard on `proto_of[arr] == arr_sub_proto_bits`,
    /// `heap.chain_epoch == arr_sub_proto_epoch`, and
    /// `versions[fp_idx] == arr_sub_proto_ver`.
    #[inline]
    pub(crate) fn try_cache_arr_sub_proto(&mut self, first_proto: Value) -> bool {
        if !first_proto.is_heap() {
            return false;
        }
        let fp_idx = first_proto.heap_index();
        let fp_ver = self.heap.version_of(fp_idx);
        let ce = self.heap.chain_epoch;
        if self.arr_sub_proto_bits == first_proto.bits()
            && self.arr_sub_proto_ver == fp_ver
            && self.arr_sub_proto_epoch == ce
        {
            return true;
        }
        if self.proto_of.get(&fp_idx).copied() != Some(Value::heap(self.arr_proto)) {
            return false;
        }
        let HeapObj::Object(map) = self.heap.get(fp_idx) else {
            return false;
        };
        if map.slot_len() > 16
            || map.pos("push").is_some()
            || map.pos("pop").is_some()
            || map.pos("indexOf").is_some()
            || map.pos("includes").is_some()
            || map.pos("at").is_some()
            || map.pos("@@iterator").is_some()
        {
            return false;
        }
        for s in 0..map.slot_len() {
            if map
                .key_at(s)
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_digit)
            {
                return false;
            }
        }
        self.arr_sub_proto_bits = first_proto.bits();
        self.arr_sub_proto_ver = fp_ver;
        self.arr_sub_proto_epoch = ce;
        true
    }

    /// Settle `arr_mirror[idx]` and (for clean 1-hop `Array` subclasses)
    /// `arr_sub_proto_*` after a dense `Array.prototype.{at,indexOf,includes}`
    /// fallback so subsequent calls hit the zero-FFI shared stubs directly.
    #[inline]
    pub(crate) fn settle_arr_stub_mirrors(&mut self, idx: u32) {
        if let Some(&fp) = self.proto_of.get(&idx) {
            self.try_cache_arr_sub_proto(fp);
        }
        if (self.arr_props.is_empty() || !self.arr_props.contains_key(&idx))
            && (self.arguments_objs.is_empty() || !self.arguments_objs.contains_key(&idx))
            && (self.array_js_len.is_empty() || !self.array_js_len.contains_key(&idx))
            && (self.array_length_nonwritable.is_empty()
                || !self.array_length_nonwritable.contains(&idx))
        {
            self.heap.repair_arr_mirror(idx);
        }
    }
}

env_off_switch! {
    /// `ZIPP_NO_ARR_MUTATE_LANE=1`: compiled `shift`/`unshift`/`splice`/
    /// `reverse`/`fill` calls take the general method route again, for an A/B.
    #[cfg(not(feature = "meter-only"))]
    fn arr_mutate_lane_enabled() = "ZIPP_NO_ARR_MUTATE_LANE"
}

env_off_switch! {
    /// Compare Tier O callback dispatch against the ordinary method route.
    #[cfg(jit_native)]
    fn arr_callback_direct_enabled() = "ZIPP_NO_ARR_CALLBACK_DIRECT"
}

env_off_switch! {
    /// `ZIPP_NO_ARR_CALLBACK_CAPTURED=1`: a callback method read ahead of its
    /// arguments (`array.map(getQuality)`, the argument a module binding) is
    /// called through `jit_call_with_this_cross`, as before.
    #[cfg(jit_native)]
    fn arr_callback_captured_enabled() = "ZIPP_NO_ARR_CALLBACK_CAPTURED"
}

#[cfg(jit_native)]
pub(crate) fn arr_callback_name(memo: u8) -> Option<&'static str> {
    Some(match memo {
        8 => "map",
        9 => "forEach",
        10 => "filter",
        11 => "reduce",
        12 => "some",
        13 => "every",
        14 => "find",
        15 => "findIndex",
        _ => return None,
    })
}

#[cfg(jit_native)]
pub(crate) fn arr_callback_memo(key: &str, argc: u16) -> Option<u8> {
    if !(1..=2).contains(&argc) || !arr_callback_direct_enabled() || !super::array_arm_plain_fast_enabled() {
        return None;
    }
    let memo = super::builtins::arr_memo_id(key)? as u8;
    (arr_callback_name(memo)? == key).then_some(memo)
}

/// [`arr_callback_name`]'s driver, without going by the name.
#[cfg(jit_native)]
#[inline(always)]
pub(super) fn arr_callback_lane(memo: u8) -> Option<super::array_ops::CbLane> {
    use super::array_ops::{CbLane, ScanKind};
    Some(match memo {
        8 => CbLane::Each(EachMode::Map),
        9 => CbLane::Each(EachMode::ForEach),
        10 => CbLane::Each(EachMode::Filter),
        11 => CbLane::Reduce,
        12 => CbLane::Scan(ScanKind::Any),
        13 => CbLane::Scan(ScanKind::All),
        14 => CbLane::Scan(ScanKind::Find),
        15 => CbLane::Scan(ScanKind::Index),
        _ => return None,
    })
}

/// [`jit_array_callback`]'s `packed` bit for a call whose callee was read
/// before its arguments ran, and which the compiled code has compared with
/// the method's own intrinsic: that is the function to call, whatever the
/// prototype holds by now.
#[cfg(jit_native)]
pub(crate) const ARR_CALLBACK_CAPTURED: u32 = 1 << 16;

/// The captured-callee twin of [`arr_callback_memo`], for a `CallWithThis`.
#[cfg(jit_native)]
pub(crate) fn arr_callback_captured_memo(key: &str, argc: u16) -> Option<u8> {
    if !arr_callback_captured_enabled() {
        return None;
    }
    arr_callback_memo(key, argc)
}

/// A fused CallMethod with the full frame state in the window. A pending
/// collection or a non-plain receiver keeps the normal call route. Once the
/// driver starts, a throw must leave the compiled body without replay.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_array_callback(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    args: *const u64,
    packed: u32,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT as DECLINE;
    let recv = Value::from_bits(recv_bits);
    let memo = packed as u8;
    let argc = (packed >> 8) & 0xff;
    let (Some(name), Some(lane)) = (arr_callback_name(memo), arr_callback_lane(memo)) else { return DECLINE };
    if !recv.is_heap() || !(1..=2).contains(&argc) {
        return DECLINE;
    }
    // SAFETY: the emitter passes a live VM and argc argument slots in its
    // pinned register window. Copy them before borrowing the VM for reentry.
    catch_effectful_jit_u64(|| unsafe {
        let cb = Value::from_bits(*args);
        // The second argument is the seed for reduce and thisArg otherwise.
        let second = if argc == 2 { Value::from_bits(*args.add(1)) } else { Value::UNDEFINED };
        let vm = &mut *(vm as *mut Vm);
        let idx = recv.heap_index();
        #[cfg(feature = "instrument")]
        if vm.jit.metered() {
            return DECLINE;
        }
        if vm.heap.gc_requested() || vm.gc_stress || vm.at_call_cap()
            || !vm.realm_global_objs.is_empty() || vm.proto_of.has(idx)
            || (!vm.arguments_objs.is_empty() && vm.arguments_objs.contains_key(&idx))
        {
            return DECLINE;
        }
        // The lane requires a real, non-virtual array with no side table,
        // excluding own shadows. Check the prototype's version AND slot bits.
        let Some(lane) = vm.array_cb_lane_for(idx, lane) else { return DECLINE };
        if packed & ARR_CALLBACK_CAPTURED == 0 && !vm.array_memo_is_intrinsic(memo as usize, name) {
            return DECLINE;
        }
        super::builtins::builtin_stats_count(vm, recv, name);
        #[cfg(not(feature = "safe-sandbox"))]
        if !vm.heap.arr_mirror_live(idx) {
            settle_arr_mirror_after_store(vm, idx);
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if let Some(bits) = vm.array_cb_short(idx, lane, cb, (argc == 2).then_some(second)) {
            return bits;
        }
        match vm.array_cb_run_plain(idx, lane, &[cb, second][..argc as usize]) {
            Ok(Some(v)) => v.bits(),
            Ok(None) => DECLINE,
            Err(t) => vm.jit_thrown_to_sentinel(t),
        }
    })
}

/// [`jit_array_mutate`]'s operations, by the method name and argument count
/// of a compiled call (`None` for any other, or with the lane off).
#[cfg(not(feature = "meter-only"))]
pub(crate) fn arr_mutate_op(key: &str, argc: u16) -> Option<u8> {
    if !arr_mutate_lane_enabled() {
        return None;
    }
    Some(match (key, argc) {
        ("shift", 0) => 0,
        ("unshift", 1..=8) => 1,
        ("splice", 1..=8) => 2,
        ("reverse", 0) => 3,
        ("fill", 1..=3) => 4,
        _ => return None,
    })
}

/// Win64 helper for a compiled `arr.shift()`, `arr.unshift(…)`,
/// `arr.splice(…)`, `arr.reverse()` or `arr.fill(…)`: the operation (bits 0-7 of `packed`,
/// [`arr_mutate_op`]) with `argc` arguments (bits 8-15) read from `args`, run
/// by `array_method` directly, past the builtin call chain
/// (`jit_method_builtin_fallback`, `try_builtin_method`,
/// `dispatch_builtin_method_inner`) a third of such a call spent in. Or
/// `SELF_CALL_DEOPT`, having done nothing, wherever that chain could do
/// anything else or the arm could run user code: [`jit_array_pop`]'s
/// declines (not a plain Array, the method shadowed or replaced, any side
/// table, a virtual or non-writable length, an indexed or replaced
/// prototype), an arguments object or a second realm, for `splice` a
/// start or count that is not a Number or `undefined` (ToIntegerOrInfinity
/// would run `valueOf`) or a non-default species, and for `fill` such a start
/// or end. With those excluded the
/// arm cannot throw, so an error is a decline before any effect too.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `args` addresses `argc` argument registers.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_array_mutate(
    vm: *mut core::ffi::c_void,
    arr_bits: u64,
    args: *const u64,
    packed: u64,
) -> u64 {
    const DEOPT: u64 = crate::codegen::SELF_CALL_DEOPT;
    let op = (packed & 0xff) as u8;
    let argc = ((packed >> 8) & 0xff) as usize;
    let arr = Value::from_bits(arr_bits);
    if argc > 8 || !arr.is_heap() {
        return DEOPT;
    }
    // Copied out before the VM is borrowed: the registers live in the VM.
    let mut buf = [Value::UNDEFINED; 8];
    for (k, slot) in buf.iter_mut().enumerate().take(argc) {
        // SAFETY: the emitter passes the address of `argc` argument registers.
        // (Volatile: see `Vm::get_arg`.)
        *slot = Value::from_bits(unsafe { args.add(k).read_volatile() });
    }
    // SAFETY: exclusive view; the array's Vec is not cached across the call.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.array_mutate_fast(arr, op, &buf[..argc]).map_or(DEOPT, Value::bits)
}

#[cfg(all(test, not(feature = "meter-only")))]
mod arr_mutate_memo_tests {
    /// `jit_array_mutate` names each operation's intrinsic-memo slot by
    /// number; they must be `arr_memo_id`'s.
    #[test]
    fn mutate_ops_name_their_memo_slots() {
        for (name, memo) in [("shift", 6), ("unshift", 19), ("splice", 18), ("reverse", 17), ("fill", 21)] {
            assert_eq!(crate::vm::builtins::arr_memo_id(name), Some(memo), "{name}");
        }
    }
}

/// Win64 helper: may `arr` take the register tier's inline `push` lane for the
/// WHOLE life of a compiled region? Returns 1 (yes) or 0 (take `entry_bail`).
///
/// This is `jit_array_push`'s deopt list, hoisted out of the per-append path.
/// The hoist is licensed by the INT tier's own admission set and by nothing
/// else: a compiled INT region's body is loads, stores to global SLOTS,
/// integer arithmetic, compares, jumps, pinned string/array READS and this
/// append. None of that runs user code, so between the prologue and any exit
/// nothing can freeze or seal the array, make its `length` non-writable, give
/// it a virtual (sparse) length, install an index on `Array.prototype`, give it
/// a custom prototype, or overlay a `defineProperty`'d index. The append itself
/// changes only the `Vec`'s contents and length. So the answer computed here
/// holds until the region is left, and every re-entry re-runs this prologue.
///
/// The two `arr_props` / `arguments_objs` conditions match `jit_ta_snapshot`'s
/// own declines, so a gate PASS also certifies that the `{obj_bits, base, len}`
/// the append writes back is exactly the snapshot the snapshot helper would
/// have produced.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_array_push_gate(vm: *mut core::ffi::c_void, arr_bits: u64) -> u64 {
    let arr = Value::from_bits(arr_bits);
    if !arr.is_heap() {
        return 0;
    }
    // SAFETY: exclusive view; read-only apart from `array_elements_overlaid`.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = arr.heap_index();
    if !matches!(vm.heap.get(idx), HeapObj::Array(_)) {
        return 0;
    }
    let bad = vm.array_js_len.contains_key(&idx)
        || vm.array_elements_overlaid(idx)
        || vm.array_length_nonwritable.contains(&idx)
        || vm.array_proto_has_index
        || vm.proto_of.contains_key(&idx)
        || vm.arr_props.contains_key(&idx)
        || vm.arguments_objs.contains_key(&idx);
    u64::from(!bad)
}

/// Win64 helper for a JIT'd `arr.push(int)` inside a REGISTER-tier region
/// (W20 M2). Appends the i64 home value `val`, REWRITES the receiver's pin
/// snapshot slot with the array's new `{base, len}`, and returns the new length
/// (Int bits); `SELF_CALL_DEOPT` on anything it will not handle, in which case
/// nothing has been mutated and the region resumes the interpreter AT the
/// CallMethod ip.
///
/// This is `jit_array_push` plus the snapshot write-back, and the write-back is
/// the whole reason it exists: a register-tier region reads `arr[i]` and
/// `arr.length` straight out of that 32-byte slot, and a `Vec` append can
/// reallocate the storage the slot's `base` points at. Doing it inside the same
/// helper keeps it to ONE call per push — routing through `emit_refetch_ta`
/// would cost one `jit_ta_snapshot` call per pin per push.
///
/// WHY THIS IS SAFE TO CALL FROM A REGION THAT HOLDS LIVE REGISTER HOMES. It
/// runs no user code (every path that would need a setter, a prototype index,
/// a sparse virtual length or a non-writable `length` deopts instead) and it
/// performs NO VM-heap allocation — `items.push` grows the array's own `Vec`
/// through the Rust allocator, and `write_barrier_val` only touches the
/// remembered set. There is therefore no GC safepoint inside it, so no pinned
/// string byte pointer, DataView base or TypedArray base can move, and no
/// global can be reassigned. The one thing it invalidates is this array's own
/// `base`/`len`, which it repairs before returning. What it CANNOT repair is a
/// SECOND pin on the same array; the region's prologue proves that case away
/// by comparing the arr pins' `obj_bits` pairwise once, at entry.
///
/// The deopt list is `jit_array_push`'s, plus the two conditions
/// `jit_ta_snapshot` itself declines on (`arr_props` overlay, mapped
/// `arguments`) so the slot this writes is exactly the slot the snapshot helper
/// would have produced.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `out` points to this region's 32-byte pin slot.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_array_push_pinned(
    vm: *mut core::ffi::c_void,
    arr_bits: u64,
    val: i64,
    out: *mut TaSnap,
) -> u64 {
    let arr = Value::from_bits(arr_bits);
    if !arr.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: exclusive view; pins only the register file, not the array's Vec.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = arr.heap_index();
    // The pin's flags are the ones its snapshot was taken with. They are
    // made of what the gate below hoists and of the two prototype anchors'
    // own state, none of which an admitted INT op can change, so they are
    // read back from the slot this call rewrites: computing them again was
    // five table lookups on every append. The caller has just compared the
    // receiver with the slot's `obj_bits`; a slot that is not this
    // receiver's is not trusted.
    // SAFETY: `out` is the caller's own 32-byte pin slot, initialized by the
    // region prologue's snapshot.
    let pinned = unsafe { core::ptr::read(out) };
    let snap_flags = if pinned.obj_bits == arr_bits {
        pinned.flags
    } else {
        dense_array_snap_flags(vm, idx)
    };
    // NOTE: the seven eligibility conditions are NOT re-tested here. They are
    // hoisted to `jit_array_push_gate`, which the region prologue runs once per
    // pushed pin -- see that function for why once is enough. Re-testing them
    // per append cost six hash lookups on the hottest path this arm has.
    // The i64 home boxes by exactly the rule `flush_exit` uses for the same
    // home: Int when it fits i32, else the exact double (the tier's i53 guards
    // bound |val| by 2^53, where every integer is representable).
    let v = if val >= i32::MIN as i64 && val <= i32::MAX as i64 {
        Value::int(val as i32)
    } else {
        Value::num(val as f64)
    };
    // An Int/double is never a heap value, so this is a no-op today — it is
    // here so the lane cannot drift from `jit_array_push` if the arm is ever
    // widened past numeric pushes.
    vm.heap.write_barrier_val(idx, v);
    let Some(n) = vm.heap.array_push_val(idx, v) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    let HeapObj::Array(items) = vm.heap.get(idx) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    let snap = TaSnap {
        obj_bits: arr_bits,
        base: items.as_ptr() as u64,
        len: n as u64,
        flags: snap_flags,
    };
    // SAFETY: caller passes its own pin slot, 32 bytes, writable.
    unsafe { core::ptr::write(out, snap) };
    Value::int(n as i32).bits()
}

/// Leaf helper for an exact straight-line trio of discarded-result
/// `arr.push(int)` calls. `packed_pins` holds three byte-sized indices into
/// `snaps`; `vals` points to three staged raw i64 homes. All three receivers
/// are preflighted before the first append, so returning 0 is atomic and lets
/// codegen replay from the first receiver setup. A successful pass appends in source
/// order and refreshes each pin after its Vec may have reallocated.
///
/// Eligibility properties (extensibility, writable length, prototype/index
/// overlays, sparse length, mapped arguments) were hoisted to
/// `jit_array_push_gate` in the region prologue. No admitted INT op can change
/// them or invoke user code before this helper runs. The pointer/length checks
/// below additionally reject a stale snapshot before any mutation.
///
/// # Safety
/// `vm` is valid; `snaps` points to this region's pin array and `vals` to three
/// readable i64s in its frame. The packed indices originate in `TaPinPlan`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_array_push3_pinned(
    vm: *mut core::ffi::c_void,
    snaps: *mut TaSnap,
    packed_pins: u32,
    vals: *const i64,
) -> u64 {
    // High bit is outside the three packed u8 pin fields. Tests use it to make
    // the atomic no-mutation fallback observable; normal emitted code leaves
    // it clear.
    if packed_pins & (1 << 31) != 0 {
        return 0;
    }
    let js = [
        (packed_pins & 0xff) as usize,
        ((packed_pins >> 8) & 0xff) as usize,
        ((packed_pins >> 16) & 0xff) as usize,
    ];
    if js[0] == js[1] || js[0] == js[2] || js[1] == js[2] {
        return 0;
    }
    // SAFETY: caller owns the VM for the duration of native region execution.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let mut ids = [0u32; 3];
    let mut bits = [0u64; 3];
    let mut flags = [0u64; 3];
    for k in 0..3 {
        // SAFETY: each packed index came from the region's TaPinPlan.
        let snap = unsafe { &*snaps.add(js[k]) };
        let arr = Value::from_bits(snap.obj_bits);
        if !arr.is_heap()
            || snap.flags & TA_SNAP_LOCAL == 0
            || snap.flags & !(TA_SNAP_LOCAL | TA_SNAP_INDEX_ABSENT | TA_SNAP_LEN_WRITABLE) != 0
        {
            return 0;
        }
        let idx = arr.heap_index();
        let HeapObj::Array(items) = vm.heap.get(idx) else {
            return 0;
        };
        if items.as_ptr() as u64 != snap.base || items.len() as u64 != snap.len {
            return 0;
        }
        ids[k] = idx;
        bits[k] = snap.obj_bits;
        flags[k] = snap.flags;
    }
    if ids[0] == ids[1] || ids[0] == ids[2] || ids[1] == ids[2] {
        return 0;
    }

    for k in 0..3 {
        // SAFETY: caller provided three staged i64 values.
        let val = unsafe { *vals.add(k) };
        let v = if val >= i32::MIN as i64 && val <= i32::MAX as i64 {
            Value::int(val as i32)
        } else {
            Value::num(val as f64)
        };
        let HeapObj::Array(items) = vm.heap.get_mut(ids[k]) else {
            // All three distinct receivers were checked above and no operation
            // here can change an object's heap variant.
            unreachable!("push3 preflighted array changed variant")
        };
        items.push(v);
        let snap = TaSnap {
            obj_bits: bits[k],
            base: items.as_ptr() as u64,
            len: items.len() as u64,
            flags: flags[k],
        };
        // SAFETY: caller passed its writable pin array.
        unsafe { core::ptr::write(snaps.add(js[k]), snap) };
    }
    1
}

/// B190a: the QUICK `.length` read — Str/Cons/dense-Array receivers answer
/// in one match, skipping the full property-miss helper's private-name /
/// module-ns / shape-memo / key-scan preamble (~14ns per read measured on
/// the nanoid-class checksum loop; `.length` in a loop CONDITION pays it
/// per iteration because these lengths are deliberately uncached). The
/// answers replicate `jit_get_prop_miss`'s own arms exactly: a virtual
/// (sparse) array length comes from the side table, an `arguments` object
/// defers (its `length` is an ordinary writable prop), and everything else
/// — TypedArrays with their intrinsic-proof, Boxed strings, objects with an
/// own `length` — returns the sentinel and takes the unchanged miss path.
/// Instance `length` on strings/arrays is EXOTIC OWN data (not a prototype
/// method), so the B191 shadow protocol does not apply here.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_quick_len(vm: *mut core::ffi::c_void, obj_bits: u64) -> u64 {
    let v = Value::from_bits(obj_bits);
    if !v.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: exclusive view (may lazily pin ASCII string mirrors); the
    // running region holds no conflicting borrow.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = v.heap_index();
    match vm.heap.get(idx) {
        HeapObj::Str(s) => {
            let bits = len_value(s.units()).bits();
            vm.heap.pin_ascii_str_mirror(idx, false);
            bits
        }
        HeapObj::Cons { len, .. } => len_value(*len).bits(),
        HeapObj::Array(items) => {
            if !vm.arguments_objs.is_empty() && vm.arguments_objs.contains_key(&idx) {
                // An arguments object's `length` is an ordinary own data
                // property in its side table (any value, deletable); an
                // accessor or a deleted one keeps the interpreter's path.
                return match vm.arr_props.get(&idx).map(|m| (m, m.pos("length"))) {
                    Some((m, Some(s))) if !m.attr_at(s).accessor && !m.val_at(s).is_uninitialized() => {
                        m.val_at(s).bits()
                    }
                    _ => crate::codegen::SELF_CALL_DEOPT,
                };
            }
            let n = if vm.array_js_len.is_empty() {
                items.len()
            } else {
                vm.array_js_len
                    .get(&idx)
                    .map_or(items.len(), |&n| n as usize)
            };
            len_value(n).bits()
        }
        HeapObj::TypedArray { .. } => vm
            .ta_length_fast(idx)
            .map_or(crate::codegen::SELF_CALL_DEOPT, |n| len_value(n).bits()),
        _ => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Win64 helper for a JIT'd `str.charCodeAt(i)` in a region. Returns the
/// UTF-16 code unit at `i` (Int bits), NaN bits for an out-of-range index, or
/// `SELF_CALL_DEOPT` for a non-int index / non-flat-string receiver (a rope or
/// non-string → the interpreter, which flattens). O(1) for ASCII.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_char_code_at(
    vm: *mut core::ffi::c_void,
    str_bits: u64,
    i_bits: u64,
) -> u64 {
    let sv = Value::from_bits(str_bits);
    let iv = Value::from_bits(i_bits);
    if !sv.is_heap() || !iv.is_number() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let i = match array_index(iv) {
        Some(i) => i,
        None => return crate::codegen::SELF_CALL_DEOPT, // negative/fractional
    };
    // SAFETY: exclusive view (the memo may refill); the running region holds
    // no conflicting borrow.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // B191: serve only the boot intrinsic (see `string_method_is_intrinsic`).
    if !vm.char_code_at_is_intrinsic() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if matches!(vm.heap.get(sv.heap_index()), HeapObj::Cons { .. }) {
        vm.heap.flatten(sv.heap_index());
    }
    match vm.heap.get(sv.heap_index()) {
        // The UTF-16 unit at `i` (O(1) ASCII byte fast path inside `unit_at`),
        // matching the interpreter's `charCodeAt`.
        HeapObj::Str(js) => {
            let bits = match js.unit_at(i) {
                Some(u) => Value::int(u as i32).bits(),
                None => Value::num(f64::NAN).bits(),
            };
            if js.is_ascii() {
                vm.heap.pin_ascii_str_mirror(sv.heap_index(), true);
            }
            bits
        }
        _ => crate::codegen::SELF_CALL_DEOPT, // non-string → interpreter
    }
}

/// Win64 helper for Tier O's loop-hoisted `Op::CharCodeStr`: flattens a `Cons`
/// rope or promotes an unpinned/length-only ASCII string once before a
/// `charCodeAt` loop so every iteration hits the 3-instruction inline fast path.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_pin_charcode_str(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
) -> u64 {
    let v = Value::from_bits(obj_bits);
    if !v.is_heap() {
        return 0;
    }
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.heap.pin_charcode_str_mirror(v.heap_index())
}

/// `obj.trim()` for `Op::StrCase`: the String itself, or a part of it where
/// none need be collected first. `SELF_CALL_DEOPT` for what is no ASCII
/// String, and where `trim` is not the boot method.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_trim_pure(vm: *mut core::ffi::c_void, obj_bits: u64) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    let obj = Value::from_bits(obj_bits);
    // SAFETY: exclusive view; no program code runs and nothing is collected.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if !obj.is_heap()
        || !vm.realm_global_objs.is_empty()
        || !vm.string_case_method_is_intrinsic("trim")
        || !vm.heap.flat_string(obj.heap_index())
    {
        return SELF_CALL_DEOPT;
    }
    let idx = obj.heap_index();
    let HeapObj::Str(s) = vm.heap.get(idx) else { return SELF_CALL_DEOPT };
    if !s.is_ascii() {
        return SELF_CALL_DEOPT;
    }
    let text = s.as_bytes();
    let kept = |c: &u8| !matches!(c, b' ' | 9..=13);
    let Some(from) = text.iter().position(kept) else {
        return Value::heap(crate::heap::INTERN_EMPTY).bits();
    };
    let to = text.iter().rposition(kept).map_or(from, |k| k + 1);
    if (from, to) == (0, text.len()) {
        vm.heap.pin_ascii_str_mirror(idx, false);
        return obj_bits;
    }
    if to - from > 1 && (vm.heap.gc_requested() || vm.gc_stress) {
        return SELF_CALL_DEOPT;
    }
    str_slice_result(vm, idx, (from as i64, to as i64), true, false)
}

/// The mirror word of the String `obj_bits` for `Op::GuardStrFn`: its bytes'
/// address, the bytes themselves, or 0 or 1 for a text that only the helpers
/// read. `SELF_CALL_DEOPT` for what is no String.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_pin_str(vm: *mut core::ffi::c_void, obj_bits: u64) -> u64 {
    let v = Value::from_bits(obj_bits);
    // SAFETY: exclusive view; no program code runs and no object is made.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if !v.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    vm.heap.pin_str_mirror(v.heap_index()).unwrap_or(crate::codegen::SELF_CALL_DEOPT)
}

/// `obj.startsWith(needle, at)` for a String `obj` (`Op::StrHas`): 0 or 1, or
/// `SELF_CALL_DEOPT` for an `at` that is neither a number nor undefined.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_starts(vm: *mut core::ffi::c_void, obj_bits: u64, at_bits: u64, needle_bits: u64) -> u64 {
    str_has(vm, crate::vm::string_ops::Search::StartsWith, obj_bits, at_bits, needle_bits)
}

/// `jit_str_starts` for `obj.endsWith(needle)`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_ends(vm: *mut core::ffi::c_void, obj_bits: u64, at_bits: u64, needle_bits: u64) -> u64 {
    str_has(vm, crate::vm::string_ops::Search::EndsWith, obj_bits, at_bits, needle_bits)
}

#[cfg(jit_native)]
#[inline(always)]
fn str_has(
    vm: *mut core::ffi::c_void,
    search: crate::vm::string_ops::Search,
    obj_bits: u64,
    at_bits: u64,
    needle_bits: u64,
) -> u64 {
    let (obj, at, needle) = (Value::from_bits(obj_bits), Value::from_bits(at_bits), Value::from_bits(needle_bits));
    // SAFETY: exclusive view; no program code runs and no object is made.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if !obj.is_heap() || !needle.is_heap() || !(at.is_number() || at.is_undefined()) || !vm.heap.flat_string(obj.heap_index()) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // NaN and what is before the start are the start.
    let at = at.is_number().then(|| at.as_f64().trunc().max(0.0) as usize);
    match vm.search_flat_strings(search, obj.heap_index(), needle.heap_index(), at) {
        Some(found) => u64::from(found == Value::TRUE),
        None => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Win64 helpers for a JIT'd `str.at(i)` / `str.charAt(i)`, the dedicated
/// one-argument shape of [`jit_char_code_at`]: the one-unit string at an
/// Int index of a flat string, when that unit is ASCII (an interned slot, so
/// nothing allocates). `at` counts a negative index from the end and answers
/// `undefined` out of range; `charAt` answers `""` out of range. Anything
/// else (a rope, a non-ASCII unit, a non-Int index, a method no longer the
/// boot intrinsic) returns `SELF_CALL_DEOPT`, and the call takes the general
/// route, which paid ~35 ns of builtin dispatch for each (`p.at(-1) +
/// p.at(3)` in a short-string loop ran 8x node).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_at(vm: *mut core::ffi::c_void, str_bits: u64, i_bits: u64) -> u64 {
    str_unit_string(vm, str_bits, i_bits, true)
}

env_off_switch! {
    /// `ZIPP_NO_STR_AT_LANE=1`: compiled `s.at(i)` / `s.charAt(i)` take the
    /// general method route again (`jit_str_at`), for an A/B.
    #[cfg(jit_native)]
    fn str_at_lane_enabled() = "ZIPP_NO_STR_AT_LANE"
}

/// The `jit_str_at` / `jit_str_char_at` helper for method `key`, when it is
/// one of the two and the lane is on.
#[cfg(jit_native)]
pub(crate) fn str_unit_helper(key: &str) -> Option<usize> {
    if !str_at_lane_enabled() {
        return None;
    }
    match key {
        "at" => Some(jit_str_at as *const () as usize),
        "charAt" => Some(jit_str_char_at as *const () as usize),
        _ => None,
    }
}

/// The String.prototype methods compiled code calls through
/// [`jit_str_method`], by their string-memo slot (`builtins::str_memo_id`).
/// Left out: the ones whose pattern argument is consulted for a
/// `Symbol.replace`/`split`/`match`/`search`/`matchAll` method even when it is
/// a primitive string (user code a deopt could repeat), and the ones that
/// have their own helpers (charCodeAt, charAt, one-argument indexOf, at).
#[cfg(jit_native)]
pub(crate) fn str_lane_memo(key: &str, argc: u16) -> Option<u8> {
    if !str_method_lane_enabled() || argc > 4 {
        return None;
    }
    Some(match key {
        // The one-argument form has `jit_str_index_of`.
        "indexOf" if argc != 1 => 2,
        "slice" => 3,
        "substring" => 4,
        "trim" => 6,
        "includes" => 8,
        "startsWith" => 9,
        "endsWith" => 10,
        "padStart" => 11,
        "padEnd" => 12,
        "codePointAt" => 13,
        "repeat" => 14,
        "lastIndexOf" => 15,
        "trimStart" => 16,
        "trimEnd" => 17,
        "toUpperCase" => 19,
        "toLowerCase" => 20,
        "concat" => 21,
        "normalize" => 25,
        "localeCompare" if argc == 1 => 26,
        "substr" => 28,
        _ => return None,
    })
}

/// The Array.prototype methods [`jit_str_method`] also serves, by their
/// array-memo slot (`builtins::arr_memo_id`): the ones that run no user code
/// on a plain array with plain arguments and change nothing.
#[cfg(not(feature = "meter-only"))]
pub(crate) fn arr_lane_memo(key: &str, argc: u16) -> Option<u8> {
    if !arr_method_lane_enabled() || argc > 4 {
        return None;
    }
    Some(match (key, argc) {
        ("indexOf" | "includes" | "lastIndexOf", 1 | 2) => match key {
            "indexOf" => 3,
            "includes" => 4,
            _ => 20,
        },
        ("slice", 0..=2) => 5,
        ("concat", _) => 7,
        ("at", 1) => 27,
        ("join", 0 | 1) => 2,
        _ => return None,
    })
}

/// [`arr_lane_memo`]'s names by slot.
#[cfg(not(feature = "meter-only"))]
pub(crate) fn arr_lane_name(memo: u8) -> Option<&'static str> {
    Some(match memo {
        2 => "join",
        3 => "indexOf",
        4 => "includes",
        5 => "slice",
        7 => "concat",
        20 => "lastIndexOf",
        27 => "at",
        _ => return None,
    })
}

env_off_switch! {
    /// `ZIPP_NO_ARR_METHOD_LANE=1`: compiled Array method calls take the
    /// general method route again (`jit_str_method`'s array half).
    #[cfg(not(feature = "meter-only"))]
    fn arr_method_lane_enabled() = "ZIPP_NO_ARR_METHOD_LANE"
}

/// The `packed` word of a compiled call to [`jit_str_method`] for method
/// `key` with `argc` arguments: the String slot (bits 0-7), the argument
/// count (8-15) and the Array slot (16-23), 0xff for a kind it does not
/// serve. `None` when it serves neither.
#[cfg(jit_native)]
pub(crate) fn builtin_lane_packed(key: &str, argc: u16) -> Option<u32> {
    let s = str_lane_memo(key, argc);
    let a = arr_lane_memo(key, argc);
    if s.is_none() && a.is_none() {
        return None;
    }
    Some(u32::from(s.unwrap_or(0xff)) | (u32::from(argc) << 8) | (u32::from(a.unwrap_or(0xff)) << 16))
}

/// [`str_lane_memo`]'s names by slot.
#[cfg(jit_native)]
fn str_lane_name(memo: u8) -> Option<&'static str> {
    Some(match memo {
        2 => "indexOf",
        3 => "slice",
        4 => "substring",
        6 => "trim",
        8 => "includes",
        9 => "startsWith",
        10 => "endsWith",
        11 => "padStart",
        12 => "padEnd",
        13 => "codePointAt",
        14 => "repeat",
        15 => "lastIndexOf",
        16 => "trimStart",
        17 => "trimEnd",
        19 => "toUpperCase",
        20 => "toLowerCase",
        21 => "concat",
        25 => "normalize",
        26 => "localeCompare",
        28 => "substr",
        _ => return None,
    })
}

env_off_switch! {
    /// `ZIPP_NO_STR_METHOD_LANE=1`: compiled String method calls take the
    /// general method route again (`jit_str_method`), for an A/B.
    #[cfg(jit_native)]
    fn str_method_lane_enabled() = "ZIPP_NO_STR_METHOD_LANE"
}

/// Win64 helper for a compiled `s.m(args…)` whose `m` is one of
/// [`str_lane_memo`]'s String methods: `string_method` called directly when
/// the receiver is a primitive string, every argument a primitive other than
/// a Symbol or BigInt (no coercion runs user code), no child realm exists and
/// `m` is still the boot intrinsic. The general route reached the same call
/// through the method IC, the region call, `try_builtin_method` and
/// `dispatch_builtin_method`: about 35 ns before a 10 ns trim. Anything else,
/// and any error the method raises, returns `SELF_CALL_DEOPT`; the general
/// route then runs the call (and throws) exactly once, nothing having been
/// observable. `packed` = slot | argc << 8; `args` points at the argc
/// argument registers.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_method(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    args: *const u64,
    packed: u64,
) -> u64 {
    let memo = (packed & 0xff) as u8;
    let argc = ((packed >> 8) & 0xff) as usize;
    let arr_memo = ((packed >> 16) & 0xff) as u8;
    if argc > 4 {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // Copied out before the VM is borrowed: the registers live in the VM.
    let mut buf = [Value::UNDEFINED; 4];
    for (k, slot) in buf.iter_mut().enumerate().take(argc) {
        // SAFETY: the emitter passes the address of `argc` argument registers.
        // (Volatile: see `Vm::get_arg`.)
        *slot = Value::from_bits(unsafe { args.add(k).read_volatile() });
    }
    let recv = Value::from_bits(recv_bits);
    // SAFETY: the running region holds no conflicting borrow.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if !recv.is_heap() || !vm.realm_global_objs.is_empty() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if !vm.heap.is_str_like(recv.heap_index()) {
        return arr_lane_call(vm, recv, arr_memo, &buf[..argc]);
    }
    if memo == 0xff && arr_memo == ARR_LANE_AT && str_at_lane_enabled() {
        // A string's `at` (the String lane leaves it to `jit_str_at`): served
        // here so a site that also sees arrays makes one call, not two.
        return str_unit_string(vm as *mut Vm as *mut core::ffi::c_void, recv_bits, buf[0].bits(), true);
    }
    str_lane_call(vm, recv, memo, &buf[..argc], false)
}

/// Direct Win64 helper for `str.match(re)` on a primitive string + pristine
/// non-sticky RegExp: bypasses `call_method_ic` -> `call_value` ->
/// `dispatch_builtin_method` -> `string_method`. Any non-pristine receiver,
/// argument, or override returns `SELF_CALL_DEOPT` before any observable effect.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_match_regex(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    arg0_bits: u64,
) -> u64 {
    let recv = Value::from_bits(recv_bits);
    if !recv.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let vm_ref = unsafe { &mut *(vm as *mut Vm) };
    if !vm_ref.realm_global_objs.is_empty()
        || !vm_ref.heap.is_str_like(recv.heap_index())
        || !vm_ref.string_memo_is_intrinsic(23, "match")
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    jit_str_match_regex_proven(vm, recv_bits, arg0_bits)
}

#[cfg(jit_native)]
fn jit_str_match_regex_proven(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    arg0_bits: u64,
) -> u64 {
    #[cfg(feature = "safe-sandbox")]
    {
        let _ = (vm, recv_bits, arg0_bits);
        return crate::codegen::SELF_CALL_DEOPT;
    }
    #[cfg(not(feature = "safe-sandbox"))]
    {
        let vm = unsafe { &mut *(vm as *mut Vm) };
        let recv = Value::from_bits(recv_bits);
        let arg0 = Value::from_bits(arg0_bits);
        let Some(re) = vm.as_regexp(arg0) else {
            return crate::codegen::SELF_CALL_DEOPT;
        };
        let (global, sticky) = match vm.heap.get(re) {
            HeapObj::RegExp(r) => {
                let b = r.core.flag_bits;
                (b & crate::vm::proxy_regexp::ITFB_GLOBAL != 0, b & crate::vm::proxy_regexp::ITFB_STICKY != 0)
            }
            _ => return crate::codegen::SELF_CALL_DEOPT,
        };
        if sticky
            || !vm.regexp_method_is_intrinsic(re, "@@match", super::native::REGEXP_SYM_MATCH)
            || !vm.regexp_exec_fast_ok(re)
            || !vm.regexp_pristine_flag_accessors_ok(re, arg0)
        {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        if global {
            if !vm.regexp_last_index_writable(re) {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            match vm.regexp_match_global_fast(re, recv) {
                Ok(Some(v)) => {
                    super::builtins::builtin_stats_count(vm, recv, "match");
                    v.bits()
                }
                _ => crate::codegen::SELF_CALL_DEOPT,
            }
        } else {
            match vm.regexp_exec(re, recv) {
                Ok(v) => {
                    super::builtins::builtin_stats_count(vm, recv, "match");
                    v.bits()
                }
                Err(_) => crate::codegen::SELF_CALL_DEOPT,
            }
        }
    }
}

/// [`arr_lane_memo`]'s slot for `at`.
#[cfg(jit_native)]
const ARR_LANE_AT: u8 = 27;

/// [`jit_str_method`]'s String half, for a string receiver.
#[cfg(jit_native)]
#[inline(always)]
fn str_lane_call(vm: &mut Vm<'_>, recv: Value, memo: u8, args: &[Value], proven: bool) -> u64 {
    let Some(name) = str_lane_name(memo) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    if !proven && !vm.string_memo_is_intrinsic(memo as usize, name) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if let Some(v) = str_quick(vm, recv.heap_index(), memo, args) {
        return v.bits();
    }
    if args.iter().any(|a| a.is_heap() && !vm.heap.is_str_like(a.heap_index())) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    match vm.string_method(recv.heap_index(), name, args) {
        Ok(Some(v)) => v.bits(),
        _ => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// The method `memo` of the string in `idx` when all of it is reading the
/// string's bytes: a search for another string, a trim, a change of case, one
/// code point. `None`, with nothing done, for any other method, a rope, an
/// argument to convert, and text that is not ASCII where that matters. The
/// caller has proved the method.
#[cfg(jit_native)]
#[inline(always)]
fn str_quick(vm: &mut Vm<'_>, idx: u32, memo: u8, args: &[Value]) -> Option<Value> {
    if let Some(search) = crate::vm::string_ops::Search::by_memo(memo) {
        let needle = args.first().filter(|v| v.is_heap())?.heap_index();
        let at = crate::vm::string_ops::search_position(args)?;
        return vm.search_flat_strings(search, idx, needle, at);
    }
    let HeapObj::Str(s) = vm.heap.get(idx) else { return None };
    if !s.is_ascii() {
        return None;
    }
    let bytes = s.as_bytes();
    match (memo, args) {
        (26, [that]) if that.is_heap() => {
            let HeapObj::Str(t) = vm.heap.get(that.heap_index()) else { return None };
            // Longer ones are charged for (`string_method`).
            if !t.is_ascii() || bytes.len() + t.as_bytes().len() > 4096 {
                return None;
            }
            let ord = crate::vm::collate::ascii(bytes, t.as_bytes(), crate::vm::collate::CollateOptions::DEFAULT);
            Some(Value::int(ord as i32))
        }
        (13, [at]) if at.is_int() => Some(match bytes.get(at.as_int() as usize) {
            Some(&b) => Value::int(i32::from(b)),
            None => Value::UNDEFINED,
        }),
        (6 | 16 | 17, []) => {
            let white = |b: &u8| matches!(b, b' ' | 0x09..=0x0D);
            let from = if memo == 17 { 0 } else { bytes.iter().take_while(|b| white(b)).count() };
            let end = if memo == 16 {
                0
            } else {
                bytes[from..].iter().rev().take_while(|b| white(b)).count()
            };
            let range = from..bytes.len() - end;
            // Charged as `string_method` charges what it trims.
            let trimmed = from + end;
            if trimmed >= 32 * 1024 {
                let _ = vm.charge_native_work(trimmed as u64 / 8);
            }
            Some(match vm.heap.ascii_piece_held(idx, range.clone()) {
                Some(held) if trimmed != 0 => Value::heap(held),
                _ => vm.ascii_slice_value(idx, range),
            })
        }
        (19 | 20, []) => {
            let changes = |b: &u8| if memo == 19 { b.is_ascii_lowercase() } else { b.is_ascii_uppercase() };
            let turned = |b: u8| if memo == 19 { b.to_ascii_uppercase() } else { b.to_ascii_lowercase() };
            let len = bytes.len();
            let out = if !bytes.iter().any(changes) {
                Value::heap(idx)
            } else if len == 1 {
                Value::heap(u32::from(turned(bytes[0])))
            } else if len <= crate::heap::STR_INLINE_CAP {
                let mut out = [0u8; crate::heap::STR_INLINE_CAP];
                for (to, &b) in out.iter_mut().zip(bytes) {
                    *to = turned(b);
                }
                Value::heap(vm.heap.alloc_short_ascii_result(&out[..len]))
            } else {
                let mut out = vm.heap.take_byte_buf(len);
                let HeapObj::Str(s) = vm.heap.get(idx) else { return None };
                out.extend(s.as_bytes().iter().map(|&b| turned(b)));
                Value::heap(vm.heap.alloc_str_settled(crate::heap::JsStr::from_ascii(out)))
            };
            vm.charge_text_scan(idx);
            Some(out)
        }
        _ => None,
    }
}

/// [`jit_str_method`]'s Array half: `array_method` called directly for a
/// plain array (no own named property, %Array.prototype% its prototype, no
/// indexed property on the prototypes for a hole to read through, the
/// default species for `slice`/`concat`) when the method is still the boot
/// intrinsic and no argument can run user code: a search element of any kind
/// (compared, never coerced), a number or `undefined` for every position,
/// and for `concat` primitives or plain arrays.
#[cfg(jit_native)]
fn arr_lane_call(vm: &mut Vm<'_>, recv: Value, memo: u8, args: &[Value]) -> u64 {
    vm.array_read_fast(recv, memo, args)
        .map_or(crate::codegen::SELF_CALL_DEOPT, Value::bits)
}

/// A primitive ASCII needle cannot be a RegExp and never matches inside
/// a multibyte WTF-8 sequence. No flattening, allocation or user code here.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_includes_byte(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    byte: u32,
) -> u64 {
    let recv = Value::from_bits(recv_bits);
    // SAFETY: as for jit_str_method, with no borrowed argument window.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if recv.is_heap()
        && vm.realm_global_objs.is_empty()
        && vm.string_memo_is_intrinsic(super::builtins::STR_MEMO_INCLUDES, "includes")
    {
        if let HeapObj::Str(s) = vm.heap.get(recv.heap_index()) {
            return Value::bool(s.as_bytes().contains(&(byte as u8))).bits();
        }
    }
    crate::codegen::SELF_CALL_DEOPT
}

/// [`jit_str_includes_byte`] for `indexOf`: where, in a text of ASCII, whose
/// bytes are its units.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_index_of_byte(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    byte: u32,
) -> u64 {
    let recv = Value::from_bits(recv_bits);
    // SAFETY: as for jit_str_includes_byte.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if recv.is_heap() && vm.realm_global_objs.is_empty() && vm.index_of_is_intrinsic() {
        if let HeapObj::Str(s) = vm.heap.get(recv.heap_index()) {
            if s.is_ascii() {
                let (text, byte) = (s.as_bytes(), byte as u8);
                let at = if text.len() <= 16 {
                    text.iter().position(|&b| b == byte)
                } else {
                    memchr::memchr(byte, text)
                };
                return Value::int(at.map_or(-1, |k| k as i32)).bits();
            }
        }
    }
    crate::codegen::SELF_CALL_DEOPT
}

env_off_switch! {
    /// Retain the variable-length inner scan even for short receivers.
    #[cfg(jit_native)]
    fn short_arr_intersect_enabled() = "ZIPP_NO_SHORT_ARR_INTERSECT"
}

/// Constant bounds let the compiler validate the receiver once and keep
/// its values in registers across needles. Compare all N elements without
/// a branch for every non-match. An atom's heap index uniquely identifies
/// its string, but only after both sides have passed the atom checks.
#[cfg(jit_native)]
#[inline(always)]
fn short_arr_intersect<const N: usize>(heap: &Heap, items: &[Value], keys: &[Value]) -> u64 {
    let Ok(items) = <&[Value; N]>::try_from(items) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    let atom = |v: &Value| v.is_heap() && heap.is_atom(v.heap_index());
    if !items.iter().all(atom) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    for key in keys {
        if !atom(key) {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        if items.iter().fold(false, |hit, v| hit | (v.bits() == key.bits())) {
            return Value::TRUE.bits();
        }
    }
    Value::FALSE.bits()
}

/// Probe a short loop of `arr.includes(needles[i])` without calling JS or
/// allocating. The emitter already checked the Array.prototype version and
/// intrinsic slot. A live mirror excludes element overlays, mapped arguments
/// and virtual lengths. Restrict both arrays to interned strings so exact
/// bit comparisons implement SameValueZero, and holes always decline.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_arr_intersect(
    vm: *mut core::ffi::c_void,
    arr: u64,
    needles: u64,
) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    let arr = Value::from_bits(arr);
    let needles = Value::from_bits(needles);
    if !arr.is_heap() || !needles.is_heap() || vm.array_proto_has_index || !vm.realm_global_objs.is_empty() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let a = arr.heap_index();
    let b = needles.heap_index();
    if !vm.heap.arr_mirror_live(a) || !vm.heap.arr_mirror_live(b)
        || vm.proto_of.raw_bits(a) != 0 || vm.proto_of.raw_bits(b) != 0
        || vm.arr_props.contains_key(&a)
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let (HeapObj::Array(items), HeapObj::Array(keys)) = (vm.heap.get(a), vm.heap.get(b)) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    if items.len() > 16 || !(2..=16).contains(&keys.len()) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if short_arr_intersect_enabled() {
        match items.len() {
            2 => return short_arr_intersect::<2>(&vm.heap, items, keys),
            3 => return short_arr_intersect::<3>(&vm.heap, items, keys),
            4 => return short_arr_intersect::<4>(&vm.heap, items, keys),
            5 => return short_arr_intersect::<5>(&vm.heap, items, keys),
            6 => return short_arr_intersect::<6>(&vm.heap, items, keys),
            7 => return short_arr_intersect::<7>(&vm.heap, items, keys),
            8 => return short_arr_intersect::<8>(&vm.heap, items, keys),
            _ => {}
        }
    }
    let atom = |v: &Value| v.is_heap() && vm.heap.is_atom(v.heap_index());
    if !items.iter().all(atom) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    for key in keys.iter() {
        if !atom(key) {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        if items.iter().any(|item| item.bits() == key.bits()) {
            return Value::TRUE.bits();
        }
    }
    Value::FALSE.bits()
}

/// Tier O D3 one-argument searches over strings and arrays. A lone-surrogate
/// needle or a non-ASCII string index needs the full code-unit search.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_d3_str_arr_search(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    arg0_bits: u64,
    packed: u64,
) -> u64 {
    let recv = Value::from_bits(recv_bits);
    let arg0 = Value::from_bits(arg0_bits);
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if !recv.is_heap() || !vm.realm_global_objs.is_empty() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let idx = recv.heap_index();
    let str_memo = (packed & 0xff) as u8;
    let argc = ((packed >> 8) & 0xff) as u8;
    let arr_memo = ((packed >> 16) & 0xff) as u8;
    match vm.heap.get(idx) {
        HeapObj::Str(_) => {
            let Some(name) = str_lane_name(str_memo) else {
                return crate::codegen::SELF_CALL_DEOPT;
            };
            if !vm.string_memo_is_intrinsic(str_memo as usize, name) {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            // Of these the trims and the changes of case make a string.
            if argc > 1 || (argc == 0 && (vm.heap.gc_requested() || vm.gc_stress)) {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            str_quick(vm, idx, str_memo, &[arg0][..argc as usize]).map_or(crate::codegen::SELF_CALL_DEOPT, Value::bits)
        }
        HeapObj::Array(_) if matches!(arr_memo, 2 | 3 | 4 | 20 | 27) => {
            let Some(name) = arr_lane_name(arr_memo) else {
                return crate::codegen::SELF_CALL_DEOPT;
            };
            if vm.array_proto_has_index
                || vm.proto_of.contains_key(&idx)
                || vm.arr_props.contains_key(&idx)
                || vm.arguments_objs.contains_key(&idx)
                || vm.array_is_virtual(idx)
                || !vm.array_memo_is_intrinsic(arr_memo as usize, name)
            {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            match arr_memo {
                3 | 4 | 20 if argc == 1 => vm
                    .array_search_dense(idx, name, &[arg0])
                    .map_or(crate::codegen::SELF_CALL_DEOPT, Value::bits),
                27 if argc == 1 && arg0.is_int() => {
                    let HeapObj::Array(items) = vm.heap.get(idx) else {
                        return crate::codegen::SELF_CALL_DEOPT;
                    };
                    let len = items.len() as i64;
                    let mut k = arg0.as_int() as i64;
                    if k < 0 {
                        k += len;
                    }
                    if k < 0 || k >= len {
                        return Value::UNDEFINED.bits();
                    }
                    let elem = items[k as usize];
                    if elem.is_hole() {
                        crate::codegen::SELF_CALL_DEOPT
                    } else {
                        elem.bits()
                    }
                }
                2 => {
                    if vm.heap.gc_requested() || vm.gc_stress {
                        return crate::codegen::SELF_CALL_DEOPT;
                    }
                    let sep_idx: Option<u32> = if argc == 0 || arg0.is_undefined() {
                        None
                    } else if arg0.is_heap() {
                        match vm.heap.get(arg0.heap_index()) {
                            HeapObj::Str(s) if s.is_ascii() => Some(arg0.heap_index()),
                            _ => return crate::codegen::SELF_CALL_DEOPT,
                        }
                    } else {
                        return crate::codegen::SELF_CALL_DEOPT;
                    };
                    let sep_len = match sep_idx {
                        None => 1usize,
                        Some(si) => match vm.heap.get(si) {
                            HeapObj::Str(s) => s.as_bytes().len(),
                            _ => unreachable!(),
                        },
                    };
                    let HeapObj::Array(items) = vm.heap.get(idx) else {
                        return crate::codegen::SELF_CALL_DEOPT;
                    };
                    let n = items.len();
                    if n == 0 {
                        return Value::heap(crate::heap::INTERN_EMPTY).bits();
                    }
                    if n == 1 {
                        let e0 = items[0];
                        if e0.is_undefined() || e0.is_null() {
                            return Value::heap(crate::heap::INTERN_EMPTY).bits();
                        }
                        if e0.is_heap() && matches!(vm.heap.get(e0.heap_index()), HeapObj::Str(_)) {
                            return e0.bits();
                        }
                        return crate::codegen::SELF_CALL_DEOPT;
                    }
                    let mut total = sep_len.saturating_mul(n - 1);
                    for &e in items {
                        if e.is_undefined() || e.is_null() {
                            continue;
                        }
                        if e.is_heap() {
                            if let HeapObj::Str(s) = vm.heap.get(e.heap_index()) {
                                if s.is_ascii() {
                                    total = total.saturating_add(s.as_bytes().len());
                                    continue;
                                }
                            }
                        }
                        return crate::codegen::SELF_CALL_DEOPT;
                    }
                    if total == 0 {
                        return Value::heap(crate::heap::INTERN_EMPTY).bits();
                    }
                    if total > crate::vm::MAX_STRING_BYTES {
                        return crate::codegen::SELF_CALL_DEOPT;
                    }
                    let mut buf = if total <= crate::heap::STR_INLINE_CAP {
                        Vec::new()
                    } else {
                        vm.heap.take_byte_buf(total)
                    };
                    let mut inline_tmp = [0u8; crate::heap::STR_INLINE_CAP];
                    let mut inline_pos = 0usize;
                    let sep_bytes: &[u8] = match sep_idx {
                        None => b",",
                        Some(si) => match vm.heap.get(si) {
                            HeapObj::Str(s) => s.as_bytes(),
                            _ => unreachable!(),
                        },
                    };
                    let HeapObj::Array(items) = vm.heap.get(idx) else {
                        return crate::codegen::SELF_CALL_DEOPT;
                    };
                    if total <= crate::heap::STR_INLINE_CAP {
                        for (k, &e) in items.iter().enumerate() {
                            if k > 0 && !sep_bytes.is_empty() {
                                inline_tmp[inline_pos..inline_pos + sep_bytes.len()]
                                    .copy_from_slice(sep_bytes);
                                inline_pos += sep_bytes.len();
                            }
                            if e.is_heap() {
                                if let HeapObj::Str(s) = vm.heap.get(e.heap_index()) {
                                    let sb = s.as_bytes();
                                    inline_tmp[inline_pos..inline_pos + sb.len()]
                                        .copy_from_slice(sb);
                                    inline_pos += sb.len();
                                }
                            }
                        }
                        if inline_pos == 1 {
                            return Value::heap(inline_tmp[0] as u32).bits();
                        }
                        let js = crate::heap::JsStr::from_ascii_slice(&inline_tmp[..inline_pos]);
                        Value::heap(vm.heap.alloc_str_settled(js)).bits()
                    } else {
                        for (k, &e) in items.iter().enumerate() {
                            if k > 0 && !sep_bytes.is_empty() {
                                buf.extend_from_slice(sep_bytes);
                            }
                            if e.is_heap() {
                                if let HeapObj::Str(s) = vm.heap.get(e.heap_index()) {
                                    buf.extend_from_slice(s.as_bytes());
                                }
                            }
                        }
                        Value::heap(
                            vm.heap.alloc_str_settled(crate::heap::JsStr::from_ascii(buf)),
                        )
                        .bits()
                    }
                }
                _ => crate::codegen::SELF_CALL_DEOPT,
            }
        }
        _ => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Zero-allocation, GC-free helper for Tier O D3 non-global, non-sticky
/// `re.test(flatStr)` (split `RegExpMethod` form with captured `callee_bits`,
/// or `callee_bits == 0` for fused `CallMethod("test", 1)`). Declines to
/// `SELF_CALL_DEOPT` on stateful regexes, non-int `lastIndex`, ropes,
/// non-strings, or overridden `test`/`exec`.
#[cfg(jit_native)]
#[inline(always)]
fn d3_regexp_bool_core(vm: &mut Vm, re_idx: u32, input: Value, fbits: u8, miss_bits: u64) -> u64 {
    // The capture-less plans answer in the caller's frame: on a short
    // subject the match is a few nanoseconds, and each call on the way to
    // it was costing as much again.
    #[cfg(not(feature = "safe-sandbox"))]
    {
        let s_idx = input.heap_index();
        // The compiled program's answer, where there is one to ask from
        // here (below): the match as spans, whole then each group.
        let mut sp = [u32::MAX; 18];
        let mut compiled = regress::Regex::ATTEMPT_DECLINED;
        let (mut ngroups, mut subj_len) = (0usize, 0usize);
        let fast = match (vm.heap.get(re_idx), vm.heap.get(s_idx)) {
            (HeapObj::RegExp(re), HeapObj::Str(js))
                if js.is_ascii() && js.as_bytes().len() <= u32::MAX as usize =>
            {
                let hay = js.as_bytes();
                let len = hay.len();
                match re.core.ascii_dispatch_cached() {
                    crate::heap::RegExpAsciiDispatch::PureLiteral(lit) => {
                        match lit.finder.find(hay) {
                            Some(pos) => Some(Some((pos, pos + lit.utf16_len, len))),
                            None => Some(None),
                        }
                    }
                    crate::heap::RegExpAsciiDispatch::AsciiPlan(plan) => {
                        match plan.find_next_checked_direct(hay, 0, false) {
                            crate::heap::AsciiPlanMatch::Found(st, en) => Some(Some((st, en, len))),
                            crate::heap::AsciiPlanMatch::Miss => Some(None),
                            crate::heap::AsciiPlanMatch::Fallback => None,
                        }
                    }
                    other => {
                        // A search by the regex engine. Its compiled program
                        // is called from this frame once the byte twin is
                        // settled: one attempt at 0 for a pattern anchored
                        // there, the program's own scan loop for the rest,
                        // and the statics recorded from the spans it leaves.
                        // Through `d3_regexp_bool_rest` the same answer came
                        // by way of another frame, an `Option<Range>` per
                        // group built from those spans, and the spans made
                        // of them again: half of what an email validator
                        // spent outside the program itself. Asked before
                        // the prefilter, which looks for the pattern's first
                        // atom as that scan loop does.
                        if re.regex.capture_count() <= 8 {
                            if let Some(twin) = re.ascii_twin.get() {
                                let rx: &regress::Regex = match twin {
                                    Some(twin) => twin,
                                    None => &re.regex,
                                };
                                ngroups = re.regex.capture_count();
                                subj_len = len;
                                compiled = if rx.start_anchored() {
                                    rx.attempt_ascii_spans(hay, 0, &mut sp[2..2 + 2 * ngroups])
                                } else {
                                    rx.scan_ascii_spans(hay, 0, &mut sp[2..2 + 2 * ngroups])
                                };
                            }
                        }
                        match other {
                            crate::heap::RegExpAsciiDispatch::Prefilter(pf)
                                if compiled == regress::Regex::ATTEMPT_DECLINED && !pf.may_match(hay, 0, false) =>
                            {
                                Some(None)
                            }
                            _ => None,
                        }
                    }
                }
            }
            _ => None,
        };
        if compiled != regress::Regex::ATTEMPT_DECLINED {
            if compiled == regress::Regex::ATTEMPT_MISS {
                return miss_bits;
            }
            // An attempt reports its end, a scan `start << 32 | end`.
            sp[0] = (compiled >> 32) as u32;
            sp[1] = compiled as u32;
            Vm::record_statics_from_spans(
                &mut vm.regexp_last,
                &mut vm.regexp_last_lazy,
                &sp,
                input,
                s_idx,
                ngroups,
                subj_len as u32,
            );
            return Value::TRUE.bits();
        }
        if let Some(hit) = fast {
            return match hit {
                Some((st, en, len)) => {
                    vm.regexp_record_statics_literal(input, s_idx, st, en, len, true);
                    Value::TRUE.bits()
                }
                None => miss_bits,
            };
        }
    }
    d3_regexp_bool_rest(vm, re_idx, input, fbits, miss_bits)
}

/// [`d3_regexp_bool_core`] past the capture-less plans: the compiled program,
/// then the general executor.
#[cfg(jit_native)]
#[inline(never)]
fn d3_regexp_bool_rest(vm: &mut Vm, re_idx: u32, input: Value, fbits: u8, miss_bits: u64) -> u64 {
    #[cfg(not(feature = "safe-sandbox"))]
    {
        let s_idx = input.heap_index();
        // Zero-GC direct ASCII `find_first_ascii_caps` path for 0..=8 captures
        // (avoids `regexp_exec_impl_prebits` / `gc_lock_guard` / `to_str_value`).
        let small_info = match (vm.heap.get(re_idx), vm.heap.get(s_idx)) {
            (HeapObj::RegExp(re), HeapObj::Str(js))
                if js.is_ascii()
                    && js.as_bytes().len() <= u32::MAX as usize
                    && re.regex.capture_count() <= 8 =>
            {
                Some((re.regex.capture_count(), js.as_bytes().len()))
            }
            _ => None,
        };
        if let Some((ngroups, subj_len)) = small_info {
            vm.ensure_regexp_ascii_twin_deferred(re_idx, subj_len);
            let mut caps: [Option<std::ops::Range<usize>>; 8] = [const { None }; 8];
            let found = match (vm.heap.get(re_idx), vm.heap.get(s_idx)) {
                (HeapObj::RegExp(re), HeapObj::Str(js)) => {
                    let subj = js.as_str_wf();
                    let rx: &regress::Regex = match re.ascii_twin.get() {
                        Some(Some(twin)) => twin,
                        _ => &re.regex,
                    };
                    // A pattern anchored at the start is decided by one
                    // attempt at 0 (`Regex::attempt_ascii_spans`).
                    let mut sp = [0u32; 16];
                    let end = if rx.start_anchored() {
                        rx.attempt_ascii_spans(subj.as_bytes(), 0, &mut sp[..2 * ngroups])
                    } else {
                        regress::Regex::ATTEMPT_DECLINED
                    };
                    if end == regress::Regex::ATTEMPT_DECLINED {
                        rx.find_first_ascii_caps(subj, 0, false, &mut caps[..ngroups])
                    } else if end == regress::Regex::ATTEMPT_MISS {
                        None
                    } else {
                        for g in 0..ngroups {
                            caps[g] = (sp[2 * g] != u32::MAX).then(|| sp[2 * g] as usize..sp[2 * g + 1] as usize);
                        }
                        Some(0..end as usize)
                    }
                }
                _ => None,
            };
            return match found {
                Some(r) => {
                    vm.regexp_record_statics_caps(
                        input,
                        s_idx,
                        r.start,
                        r.end,
                        &caps[..ngroups],
                        subj_len,
                        true,
                    );
                    Value::TRUE.bits()
                }
                None => miss_bits,
            };
        }
    }
    match vm.regexp_exec_impl_prebits(re_idx, input, false, Some(fbits)) {
        Ok(r) => {
            if r != Value::NULL {
                Value::TRUE.bits()
            } else {
                miss_bits
            }
        }
        Err(_) => crate::codegen::SELF_CALL_DEOPT,
    }
}

#[cfg(jit_native)]
#[inline(always)]
fn d3_regexp_test_inner(vm: &mut Vm, recv_bits: u64, input_bits: u64, callee_bits: Option<u64>) -> u64 {
    if !regexp_call_direct_enabled() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let recv = Value::from_bits(recv_bits);
    let input = Value::from_bits(input_bits);
    if !recv.is_heap() || !input.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let re_idx = recv.heap_index();
    let Some(fbits) = (match vm.heap.get(re_idx) {
        HeapObj::RegExp(re)
            if (re.core.flag_bits
                & (crate::vm::proxy_regexp::ITFB_GLOBAL | crate::vm::proxy_regexp::ITFB_STICKY))
                == 0
                && re.last_index.is_int() =>
        {
            Some(re.core.flag_bits)
        }
        _ => None,
    }) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    #[cfg(not(feature = "safe-sandbox"))]
    if matches!(vm.heap.get(input.heap_index()), HeapObj::Cons { .. }) {
        vm.heap.flatten(input.heap_index());
    }
    if !matches!(vm.heap.get(input.heap_index()), HeapObj::Str(_)) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let test_ok = match callee_bits {
        Some(cb) => {
            vm.captured_regexp_method_is_intrinsic(crate::bytecode::RegExpMethod::Test, Value::from_bits(cb))
                && vm.regexp_exec_fast_ok(re_idx)
        }
        None => vm.regexp_test_and_exec_intrinsic(re_idx),
    };
    if !test_ok {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    d3_regexp_bool_core(vm, re_idx, input, fbits, Value::FALSE.bits())
}

/// Fast zero-GC getter for `re.lastIndex` after inline `FID_MIRROR_REGEXP` check.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_get_last_index(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
) -> u64 {
    let recv = Value::from_bits(recv_bits);
    if !recv.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let vm = unsafe { &*(vm as *const Vm) };
    match vm.heap.get(recv.heap_index()) {
        HeapObj::RegExp(re) => re.last_index.bits(),
        _ => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Fast zero-GC setter for `re.lastIndex = val` after inline `FID_MIRROR_REGEXP` check.
/// Returns `0` on commit, `SELF_CALL_DEOPT` if `arr_props` has an entry or not RegExp.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_set_last_index(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    val_bits: u64,
) -> u64 {
    let recv = Value::from_bits(recv_bits);
    if !recv.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = recv.heap_index();
    let val = Value::from_bits(val_bits);
    if (!vm.arr_props.is_empty() && vm.arr_props.has(idx))
        || !matches!(vm.heap.get(idx), HeapObj::RegExp(_))
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // The store a scanning loop makes before every `exec` is a number:
    // the barrier a heap value needs is a call, kept out of this frame so
    // that the number's store saves no registers for it.
    if val.is_heap() {
        return regexp_set_last_index_heap(vm, idx, val);
    }
    vm.heap.set_regexp_last_index(idx, val);
    0
}

/// [`jit_regexp_set_last_index`] of a heap value, with its barrier.
#[cfg(jit_native)]
#[cold]
#[inline(never)]
fn regexp_set_last_index_heap(vm: &mut Vm, idx: u32, val: Value) -> u64 {
    vm.store_barrier(crate::heap::gcoracle::JIT_SET_PROP, idx, val);
    vm.heap.set_regexp_last_index(idx, val);
    0
}

/// Fast zero-GC ASCII decimal/integer parser for Tier O escape-free `+m[k]` /
/// `+m.groups.x` capture reads directly from flat ASCII subject bytes.
#[cfg(jit_native)]
#[inline]
fn ascii_bytes_to_val_fast(bytes: &[u8]) -> Value {
    let len = bytes.len();
    if len > 0 && len <= 9 {
        let mut neg = false;
        let mut i = 0usize;
        if bytes[0] == b'-' && len > 1 {
            neg = true;
            i = 1;
        }
        let mut acc: i32 = 0;
        let mut ok = true;
        while i < len {
            let d = bytes[i].wrapping_sub(b'0');
            if d > 9 {
                ok = false;
                break;
            }
            acc = acc * 10 + d as i32;
            i += 1;
        }
        if ok {
            return if neg {
                if acc == 0 {
                    Value::num(-0.0)
                } else {
                    Value::int(-acc)
                }
            } else {
                Value::int(acc)
            };
        }
    }
    // SAFETY: `bytes` is a slice of a flat ASCII `JsStr`.
    let s = unsafe { std::str::from_utf8_unchecked(bytes) };
    Value::num(super::coerce::string_to_number(s))
}

/// The leftmost match at or after `start` (`sticky`: at `start`) of the ASCII
/// text `stretch` of string `s_idx`, its groups in `caps`, by the engines an
/// ASCII subject has. Positions are the stretch's own.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
fn ascii_stretch_search(
    vm: &Vm,
    re_idx: u32,
    s_idx: u32,
    stretch: std::ops::Range<usize>,
    start: usize,
    sticky: bool,
    caps: &mut [Option<std::ops::Range<usize>>],
) -> Option<std::ops::Range<usize>> {
    use crate::heap::{AsciiPlanMatch, RegExpAsciiDispatch};
    let (HeapObj::RegExp(re), HeapObj::Str(js)) = (vm.heap.get(re_idx), vm.heap.get(s_idx)) else {
        return None;
    };
    let hay = &js.as_bytes()[stretch];
    debug_assert!(hay.is_ascii());
    match re.core.ascii_dispatch_cached() {
        RegExpAsciiDispatch::PureLiteral(lit) => {
            let at = if sticky {
                hay[start..].starts_with(lit.finder.needle()).then_some(start)
            } else {
                lit.finder.find(&hay[start..]).map(|rel| start + rel)
            };
            return at.map(|p| p..p + lit.utf16_len);
        }
        RegExpAsciiDispatch::AsciiPlan(plan) => match plan.find_next_checked_direct(hay, start, sticky) {
            AsciiPlanMatch::Found(st, en) => return Some(st..en),
            AsciiPlanMatch::Miss => return None,
            AsciiPlanMatch::Fallback => {}
        },
        RegExpAsciiDispatch::Prefilter(_) | RegExpAsciiDispatch::None => {}
    }
    let rx = match re.ascii_twin.get() {
        Some(Some(twin)) => twin,
        _ => &re.regex,
    };
    if !sticky {
        let mut sp = [0u32; 16];
        let sp = &mut sp[..2 * caps.len()];
        let found = rx.scan_ascii_spans(hay, start, sp);
        if found == regress::Regex::ATTEMPT_MISS {
            return None;
        }
        if found != regress::Regex::ATTEMPT_DECLINED {
            for (cap, pair) in caps.iter_mut().zip(sp.chunks_exact(2)) {
                *cap = (pair[0] != u32::MAX).then(|| pair[0] as usize..pair[1] as usize);
            }
            return Some((found >> 32) as usize..(found & 0xFFFF_FFFF) as usize);
        }
    }
    // SAFETY: `hay` is ASCII.
    let text = unsafe { std::str::from_utf8_unchecked(hay) };
    rx.find_first_ascii_caps(text, start, sticky, caps)
}

/// What [`exec_in_ascii_stretch`] learned.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
enum StretchExec {
    /// The answer of the exec, in units of the whole string.
    Answer(Option<std::ops::Range<usize>>),
    /// Not decided there: search the string from this unit.
    SearchFrom(usize),
}

/// An exec over the non-ASCII string `s_idx` from unit `start`, tried on the
/// ASCII stretch `start` is in. The answer stands when the pattern cannot
/// have looked beyond that stretch (`regress::AsciiRun` says which patterns
/// and which matches); the groups are then in `caps`.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
fn exec_in_ascii_stretch(
    vm: &mut Vm,
    re_idx: u32,
    s_idx: u32,
    start: usize,
    sticky: bool,
    caps: &mut [Option<std::ops::Range<usize>>],
) -> StretchExec {
    let undecided = StretchExec::SearchFrom(start);
    if !crate::vm::rx_ascii_stretch_enabled() {
        return undecided;
    }
    let rule = match vm.heap.get(re_idx) {
        HeapObj::RegExp(re) => re.regex.ascii_run(),
        _ => return undecided,
    };
    let Some(run) = vm.regex_ascii_stretch_at(s_idx, start) else {
        return undecided;
    };
    let (from, len) = (start - run.unit, run.len());
    let whole = run.ends_text();
    if (rule.looks_back() && run.unit != 0) || !(whole || rule.miss_holds(from, len)) {
        return undecided;
    }
    vm.ensure_regexp_ascii_twin_deferred(re_idx, len);
    match ascii_stretch_search(vm, re_idx, s_idx, run.start..run.end, from, sticky, caps) {
        Some(hit) if whole || rule.hit_holds(hit.start, hit.end, len) => {
            for cap in caps.iter_mut().flatten() {
                *cap = cap.start + run.unit..cap.end + run.unit;
            }
            StretchExec::Answer(Some(hit.start + run.unit..hit.end + run.unit))
        }
        Some(_) => {
            caps.fill(None);
            undecided
        }
        None if whole || sticky => StretchExec::Answer(None),
        None => StretchExec::SearchFrom(rule.resume(from, len) + run.unit),
    }
}

/// Zero-allocation, zero-GC `re.exec(s)` span helper for Tier O escape-free
/// `re.exec()` results. Populates `vm.exec_spans` on match and returns
/// `Value::TRUE.bits()`; clears `vm.exec_spans.valid` on miss and returns
/// `Value::NULL.bits()`. Any guard failure (non-ASCII, custom `exec`, non-int
/// `lastIndex`, `/d`, `>8` captures, non-writable `lastIndex`, or missing
/// required `.length` capture) declines cleanly with `SELF_CALL_DEOPT` BEFORE
/// mutating `lastIndex` or Annex-B statics.
///
/// `req_masks`:
/// - bits 0..16: `req_len_mask` (capture indices `k` read via `m[k].length`)
/// - bits 16..32: `req_num_mask` (capture indices `k` read via `+m[k]`)
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[cold]
#[inline(never)]
fn exec_spans_non_ascii(
    vm: &mut Vm,
    re_idx: u32,
    s_idx: u32,
    input: Value,
    fbits: u8,
    li_v: Value,
    ngroups: usize,
    has_named: bool,
    req_len_mask: u16,
    req_num_mask: u16,
    allow_named: bool,
    sticky: bool,
    stateful: bool,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    use crate::vm::proxy_regexp::ITFB_UNICODE;
    // Non-ASCII strings store exact UTF-16 code-unit spans (`valid = 2`)
    // in O(1) without rescanning from byte 0; slices materialize in
    // O(match_len) from the string's bytes when the match lies in an ASCII
    // stretch, else via the cached UTF-16 subject buffer.
    if req_num_mask != 0 || allow_named {
        return SELF_CALL_DEOPT;
    }
    let u16_len = match vm.heap.get(s_idx) {
        HeapObj::Str(js) => js.units(),
        _ => return SELF_CALL_DEOPT,
    };
    if u16_len > i32::MAX as usize {
        return SELF_CALL_DEOPT;
    }
    let start = if stateful {
        li_v.as_int().max(0) as usize
    } else {
        0
    };
    if start > u16_len {
        if stateful {
            vm.heap.set_regexp_last_index(re_idx, Value::int(0));
        }
        vm.exec_spans.valid = 0;
        return Value::NULL.bits();
    }
    // exec_spans_core admits at most eight captures. Keep even short
    // non-ASCII matches off the allocator, as for the ASCII span path.
    let mut storage: [Option<std::ops::Range<usize>>; 8] = [const { None }; 8];
    let caps = &mut storage[..ngroups];
    let found = match exec_in_ascii_stretch(vm, re_idx, s_idx, start, sticky, caps) {
        StretchExec::Answer(found) => found,
        StretchExec::SearchFrom(start) => {
            let u16s = vm.regex_subject_units_take(input);
            let unicode = (fbits & ITFB_UNICODE) != 0;
            // Match ordinary RegExp.exec when lastIndex is inside a surrogate
            // pair. Normalize before the sticky prefix check as well as the
            // search.
            let start = if unicode {
                super::proxy_regexp::regex_code_point_start(&u16s, start)
            } else {
                start
            };
            let found = match vm.heap.get(re_idx) {
                HeapObj::RegExp(re) => re.regex.find_first_units_caps(&u16s, start, unicode, sticky, caps),
                _ => None,
            };
            vm.regex_subject_units_put(input, u16s);
            found
        }
    };
    match found {
        None => {
            if stateful {
                vm.heap.set_regexp_last_index(re_idx, Value::int(0));
            }
            vm.exec_spans.valid = 0;
            Value::NULL.bits()
        }
        Some(range) => {
            if req_len_mask != 0 {
                for (g, cap) in caps.iter().enumerate() {
                    if (req_len_mask & (1u16 << (g + 1))) != 0 && cap.is_none() {
                        return SELF_CALL_DEOPT;
                    }
                }
            }
            if stateful {
                vm.heap.set_regexp_last_index(re_idx, Value::int(range.end as i32));
            }
            vm.regexp_record_statics_caps(input, s_idx, range.start, range.end, caps, u16_len, false);
            vm.exec_spans.spans[0] = range.start as u32;
            vm.exec_spans.spans[1] = range.end as u32;
            for (g, cap) in caps.iter().enumerate() {
                match cap {
                    Some(cr) => {
                        vm.exec_spans.spans[2 + 2 * g] = cr.start as u32;
                        vm.exec_spans.spans[3 + 2 * g] = cr.end as u32;
                    }
                    None => {
                        vm.exec_spans.spans[2 + 2 * g] = u32::MAX;
                        vm.exec_spans.spans[3 + 2 * g] = u32::MAX;
                    }
                }
            }
            vm.exec_spans.ngroups = ngroups as u32;
            vm.exec_spans.s_idx = s_idx;
            vm.exec_spans.re_idx = re_idx;
            vm.exec_spans.has_named = u32::from(has_named);
            vm.exec_spans.match_index_u16 = range.start as u32;
            vm.exec_spans.subject = input;
            vm.exec_spans.materialized = Value::UNDEFINED;
            vm.exec_spans.slice_start = 0;
            vm.exec_spans.valid = 2;
            Value::TRUE.bits()
        }
    }
}

/// [`exec_spans_core`] for the calls that need none of its general search,
/// on a flat subject, ASCII or in an ASCII stretch of its own at the start
/// position ([`exec_in_ascii_stretch`]), and a regex without named groups: one a
/// capture-less plan answers (`RegExpAsciiDispatch`), and one a single
/// attempt of the compiled program decides (a sticky regex at its
/// `lastIndex`, a pattern anchored at the start). Every guard, effect and
/// answer is that function's, in its order; what is skipped is the road to
/// the match (`Regex::attempt_ascii_spans` says how much of a short call
/// that was). `None` has changed nothing: the general entry decides.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[inline]
fn exec_spans_single_attempt(vm: &mut Vm, re_idx: u32, s_idx: u32, input: Value, req_masks: u64) -> Option<u64> {
    use crate::vm::proxy_regexp::{ITFB_GLOBAL, ITFB_INDICES, ITFB_STICKY};
    // Named groups and iterated results stay with the general entry.
    if (req_masks >> 48) & 3 != 0 {
        return None;
    }
    let (HeapObj::RegExp(re), HeapObj::Str(js)) = (vm.heap.get(re_idx), vm.heap.get(s_idx)) else {
        return None;
    };
    let fb = re.core.flag_bits;
    if fb & ITFB_INDICES != 0 || !re.last_index.is_int() {
        return None;
    }
    let ngroups = re.regex.capture_count();
    if ngroups > 8 || re.regex.has_named_groups() {
        return None;
    }
    let sticky = fb & ITFB_STICKY != 0;
    let stateful = fb & (ITFB_GLOBAL | ITFB_STICKY) != 0;
    let subj_len = js.units();
    let start = if stateful { re.last_index.as_int().max(0) as usize } else { 0 };
    let ascii = js.is_ascii();
    // The text searched, the unit it starts at, and what a match in it is
    // worth when it is not the whole subject.
    let (hay, unit, rule) = if ascii {
        (js.as_bytes(), 0, None)
    } else {
        // A capture turned into a number is read off an ASCII subject.
        if (req_masks >> 16) & 0xFFFF != 0 || !crate::vm::rx_ascii_stretch_enabled() {
            return None;
        }
        let run = vm.regex_ascii_stretch_kept(s_idx, js, start)?;
        let rule = re.regex.ascii_run();
        if (rule.looks_back() && run.unit != 0)
            || !(run.ends_text() || rule.miss_holds(start - run.unit, run.len()))
        {
            return None;
        }
        (&js.as_bytes()[run.start..run.end], run.unit, (!run.ends_text()).then_some(rule))
    };
    // From here on positions are `hay`'s, until a match is published.
    let whole_start = start;
    let start = start.wrapping_sub(unit);
    let req_len_mask = (req_masks & 0xFFFF) as u16;
    let req_all = req_len_mask | ((req_masks >> 16) & 0xFFFF) as u16 | ((req_masks >> 32) & 0xFFFF) as u16;
    if whole_start > subj_len
        || subj_len > i32::MAX as usize
        || (req_all != 0 && (15 - req_all.leading_zeros()) as usize > ngroups)
        || (stateful && !vm.arr_props.is_empty() && vm.arr_props.has(re_idx))
    {
        return None;
    }
    let mut sp = [0u32; 16];
    // `Some((start, end, by a plan))`, or `None` for no match.
    let hit: Option<(usize, usize, bool)> = match re.core.ascii_dispatch_cached() {
        crate::heap::RegExpAsciiDispatch::PureLiteral(lit) => {
            let at = if sticky {
                hay[start..].starts_with(lit.finder.needle()).then_some(start)
            } else {
                lit.finder.find(&hay[start..]).map(|rel| start + rel)
            };
            at.map(|p| (p, p + lit.utf16_len, true))
        }
        crate::heap::RegExpAsciiDispatch::AsciiPlan(plan) => match plan.find_next_checked_direct(hay, start, sticky) {
            crate::heap::AsciiPlanMatch::Found(st, en) => Some((st, en, true)),
            crate::heap::AsciiPlanMatch::Miss => None,
            crate::heap::AsciiPlanMatch::Fallback => return None,
        },
        crate::heap::RegExpAsciiDispatch::Prefilter(_) | crate::heap::RegExpAsciiDispatch::None => {
            // The twin is settled (built, or known not to exist): building
            // it is the general entry's, with its count of the calls before.
            let rx: &regress::Regex = match re.ascii_twin.get()? {
                Some(twin) => twin,
                None => &re.regex,
            };
            if sticky || (start == 0 && rx.start_anchored()) {
                let end = rx.attempt_ascii_spans(hay, start, &mut sp[..2 * ngroups]);
                if end == regress::Regex::ATTEMPT_DECLINED {
                    return None;
                }
                (end != regress::Regex::ATTEMPT_MISS).then_some((start, end as usize, false))
            } else {
                // A search: the compiled program's scan loop, when the
                // search is that loop's alone (`scan_ascii_spans`). The
                // prefilter is not asked first: it looks for the pattern's
                // first atom, which is how that loop finds its candidates.
                let found = rx.scan_ascii_spans(hay, start, &mut sp[..2 * ngroups]);
                if found == regress::Regex::ATTEMPT_DECLINED {
                    return None;
                }
                (found != regress::Regex::ATTEMPT_MISS)
                    .then_some(((found >> 32) as usize, (found & 0xFFFF_FFFF) as usize, false))
            }
        }
    };
    if let Some(rule) = rule {
        let holds = match hit {
            Some((st, en, _)) => rule.hit_holds(st, en, hay.len()),
            None => sticky,
        };
        if !holds {
            return None;
        }
    }
    let Some((mstart, mend, by_plan)) = hit else {
        if stateful {
            vm.heap.set_regexp_last_index(re_idx, Value::int(0));
        }
        vm.exec_spans.valid = 0;
        return Some(Value::NULL.bits());
    };
    // A plan's regex has no groups; the general entry writes none for it.
    let ngroups = if by_plan { 0 } else { ngroups };
    // A `.length` read of a group that took no part throws: the
    // interpreter's to do, before `lastIndex` or the statics move.
    // (Bit 0 is the whole match, which is there: a tokenizer's
    // `m[0].length` asks about no group.)
    let mut asked = (req_len_mask >> 1) as u32;
    while asked != 0 {
        let g = asked.trailing_zeros() as usize;
        if g >= ngroups {
            break;
        }
        if sp[2 * g] == u32::MAX {
            return Some(crate::codegen::SELF_CALL_DEOPT);
        }
        asked &= asked - 1;
    }
    if unit != 0 {
        for at in sp[..2 * ngroups].iter_mut().filter(|at| **at != u32::MAX) {
            *at += unit as u32;
        }
    }
    let (mstart, mend) = (mstart + unit, mend + unit);
    if stateful {
        vm.heap.set_regexp_last_index(re_idx, Value::int(mend as i32));
    }
    vm.exec_spans.spans[0] = mstart as u32;
    vm.exec_spans.spans[1] = mend as u32;
    if by_plan {
        vm.regexp_record_statics_literal(input, s_idx, mstart, mend, subj_len, ascii);
    } else {
        vm.exec_spans.spans[2..2 + 2 * ngroups].copy_from_slice(&sp[..2 * ngroups]);
        vm.regexp_record_statics_spans(input, s_idx, ngroups, subj_len as u32);
        if let Some(last) = vm.regexp_last_lazy.as_mut() {
            last.ascii = ascii;
        }
    }
    vm.exec_spans.ngroups = ngroups as u32;
    vm.exec_spans.s_idx = s_idx;
    vm.exec_spans.re_idx = re_idx;
    vm.exec_spans.has_named = 0;
    vm.exec_spans.match_index_u16 = mstart as u32;
    vm.exec_spans.subject = input;
    vm.exec_spans.materialized = Value::UNDEFINED;
    vm.exec_spans.slice_start = 0;
    // Units of a subject that is not all ASCII: see `exec_span_u16_value`.
    vm.exec_spans.valid = if ascii { 1 } else { 2 };
    Some(Value::TRUE.bits())
}

/// Shared zero-array span matcher for `jit_regexp_exec_spans` (`re.exec(s)`)
/// and `jit_str_match_spans` (non-global `s.match(re)`).
///
/// `req_masks` bit layout:
/// - bits 0..16: `req_len_mask` (captures whose `.length` is read; works for both ASCII and UTF-16)
/// - bits 16..32: `req_num_mask` (captures converted via `+m[k]`; requires ASCII)
/// - bits 32..48: `req_str_mask` (captures extracted as strings via `Op::RegExpSpanStr`)
/// - bit 48: `allow_named` (1 if named-group `.groups` consumers exist; requires ASCII)
/// - bit 49: `require_arr_iter` (1 if array destructuring `IterToArray` consumes the match)
#[cfg(jit_native)]
#[inline]
fn exec_spans_core(
    vm: &mut Vm,
    re_idx: u32,
    s_idx: u32,
    input: Value,
    req_masks: u64,
    require_non_global: bool,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    use crate::vm::proxy_regexp::{ITFB_GLOBAL, ITFB_INDICES, ITFB_STICKY};
    let req_len_mask = (req_masks & 0xFFFF) as u16;
    let req_num_mask = ((req_masks >> 16) & 0xFFFF) as u16;
    let req_str_mask = ((req_masks >> 32) & 0xFFFF) as u16;
    let allow_named = ((req_masks >> 48) & 1) != 0;
    let require_arr_iter = ((req_masks >> 49) & 1) != 0;
    if require_arr_iter && (vm.array_proto_has_index || !vm.builtin_array_iter_pristine()) {
        return SELF_CALL_DEOPT;
    }
    let (fbits, li_v, ngroups, has_named) = match vm.heap.get(re_idx) {
        HeapObj::RegExp(re) => {
            let fb = re.core.flag_bits;
            if (fb & ITFB_INDICES) != 0
                || (require_non_global && (fb & ITFB_GLOBAL) != 0)
                || !re.last_index.is_int()
            {
                return SELF_CALL_DEOPT;
            }
            let ng = re.regex.capture_count();
            if ng > 8 {
                return SELF_CALL_DEOPT;
            }
            let hn = re.regex.has_named_groups();
            if (hn && re.core.groups_plan_cached().is_none()) || (allow_named && !hn) {
                return SELF_CALL_DEOPT;
            }
            (fb, re.last_index, ng, hn)
        }
        _ => return SELF_CALL_DEOPT,
    };
    let req_all = req_len_mask | req_num_mask | req_str_mask;
    if req_all != 0 {
        let max_k = 15u32 - req_all.leading_zeros();
        if max_k as usize > ngroups {
            return SELF_CALL_DEOPT;
        }
    }
    let sticky = (fbits & ITFB_STICKY) != 0;
    let stateful = (fbits & (ITFB_GLOBAL | ITFB_STICKY)) != 0;
    if stateful && !vm.arr_props.is_empty() && vm.arr_props.has(re_idx) {
        return SELF_CALL_DEOPT;
    }
    #[cfg(not(feature = "safe-sandbox"))]
    {
        let subj_len = match vm.heap.get(s_idx) {
            HeapObj::Str(js) if js.is_ascii() && js.as_bytes().len() <= i32::MAX as usize => {
                js.as_bytes().len()
            }
            HeapObj::Str(js) if js.as_bytes().len() <= i32::MAX as usize => {
                return exec_spans_non_ascii(
                    vm,
                    re_idx,
                    s_idx,
                    input,
                    fbits,
                    li_v,
                    ngroups,
                    has_named,
                    req_len_mask,
                    req_num_mask,
                    allow_named,
                    sticky,
                    stateful,
                );
            }
            HeapObj::Cons { .. } => {
                vm.heap.flatten(s_idx);
                match vm.heap.get(s_idx) {
                    HeapObj::Str(js)
                        if js.is_ascii() && js.as_bytes().len() <= i32::MAX as usize =>
                    {
                        js.as_bytes().len()
                    }
                    HeapObj::Str(js) if js.as_bytes().len() <= i32::MAX as usize => {
                        return exec_spans_non_ascii(
                            vm,
                            re_idx,
                            s_idx,
                            input,
                            fbits,
                            li_v,
                            ngroups,
                            has_named,
                            req_len_mask,
                            req_num_mask,
                            allow_named,
                            sticky,
                            stateful,
                        );
                    }
                    _ => return SELF_CALL_DEOPT,
                }
            }
            _ => return SELF_CALL_DEOPT,
        };
        let start = if stateful {
            li_v.as_int().max(0) as usize
        } else {
            0
        };
        if start > subj_len {
            if stateful {
                vm.heap.set_regexp_last_index(re_idx, Value::int(0));
            }
            vm.exec_spans.valid = 0;
            return Value::NULL.bits();
        }
        // Fast dispatch (`PureLiteral` / `AsciiPlan` / `Prefilter`) first.
        let fast = match (vm.heap.get(re_idx), vm.heap.get(s_idx)) {
            (HeapObj::RegExp(re), HeapObj::Str(js)) => {
                let hay = js.as_bytes();
                match re.core.ascii_dispatch_cached() {
                    crate::heap::RegExpAsciiDispatch::PureLiteral(lit) => {
                        let hit = if sticky {
                            hay[start..]
                                .starts_with(lit.finder.needle())
                                .then_some(start)
                        } else {
                            lit.finder.find(&hay[start..]).map(|rel| start + rel)
                        };
                        Some(hit.map(|p| (p, p + lit.utf16_len)))
                    }
                    crate::heap::RegExpAsciiDispatch::AsciiPlan(plan) => {
                        match plan.find_next_checked(hay, start, sticky) {
                            crate::heap::AsciiPlanMatch::Found(st, en) => Some(Some((st, en))),
                            crate::heap::AsciiPlanMatch::Miss => Some(None),
                            crate::heap::AsciiPlanMatch::Fallback => None,
                        }
                    }
                    crate::heap::RegExpAsciiDispatch::Prefilter(pf) => {
                        if !pf.may_match(hay, start, sticky) {
                            Some(None)
                        } else {
                            None
                        }
                    }
                    crate::heap::RegExpAsciiDispatch::None => None,
                }
            }
            _ => None,
        };
        if let Some(hit) = fast {
            return match hit {
                None => {
                    if stateful {
                        vm.heap.set_regexp_last_index(re_idx, Value::int(0));
                    }
                    vm.exec_spans.valid = 0;
                    Value::NULL.bits()
                }
                Some((st, en)) => {
                    if stateful {
                        vm.heap.set_regexp_last_index(re_idx, Value::int(en as i32));
                    }
                    vm.regexp_record_statics_literal(input, s_idx, st, en, subj_len, true);
                    vm.exec_spans.spans[0] = st as u32;
                    vm.exec_spans.spans[1] = en as u32;
                    vm.exec_spans.ngroups = 0;
                    vm.exec_spans.s_idx = s_idx;
                    vm.exec_spans.re_idx = re_idx;
                    vm.exec_spans.has_named = 0;
                    vm.exec_spans.match_index_u16 = st as u32;
                    vm.exec_spans.subject = input;
                    vm.exec_spans.materialized = Value::UNDEFINED;
                    vm.exec_spans.slice_start = 0;
                    vm.exec_spans.valid = 1;
                    Value::TRUE.bits()
                }
            };
        }
        vm.ensure_regexp_ascii_twin_deferred(re_idx, subj_len);
        let mut caps: [Option<std::ops::Range<usize>>; 8] = [const { None }; 8];
        let found = match (vm.heap.get(re_idx), vm.heap.get(s_idx)) {
            (HeapObj::RegExp(re), HeapObj::Str(js)) => {
                let subj = js.as_str_wf();
                match re.ascii_twin.get() {
                    Some(Some(twin)) => {
                        twin.find_first_ascii_caps(subj, start, sticky, &mut caps[..ngroups])
                    }
                    _ => re
                        .regex
                        .find_first_ascii_caps(subj, start, sticky, &mut caps[..ngroups]),
                }
            }
            _ => None,
        };
        match found {
            None => {
                if stateful {
                    vm.heap.set_regexp_last_index(re_idx, Value::int(0));
                }
                vm.exec_spans.valid = 0;
                Value::NULL.bits()
            }
            Some(r) => {
                // Verify all required `.length` captures matched BEFORE committing
                // `lastIndex` or Annex-B statics (so an unmatched `m[k].length`
                // TypeError replays cleanly in the interpreter).
                if req_len_mask != 0 {
                    for g in 0..ngroups {
                        if (req_len_mask & (1u16 << (g + 1))) != 0 && caps[g].is_none() {
                            return SELF_CALL_DEOPT;
                        }
                    }
                }
                if stateful {
                    vm.heap.set_regexp_last_index(re_idx, Value::int(r.end as i32));
                }
                vm.regexp_record_statics_caps(
                    input,
                    s_idx,
                    r.start,
                    r.end,
                    &caps[..ngroups],
                    subj_len,
                    true,
                );
                vm.exec_spans.spans[0] = r.start as u32;
                vm.exec_spans.spans[1] = r.end as u32;
                for g in 0..ngroups {
                    match &caps[g] {
                        Some(cr) => {
                            vm.exec_spans.spans[2 + 2 * g] = cr.start as u32;
                            vm.exec_spans.spans[3 + 2 * g] = cr.end as u32;
                        }
                        None => {
                            vm.exec_spans.spans[2 + 2 * g] = u32::MAX;
                            vm.exec_spans.spans[3 + 2 * g] = u32::MAX;
                        }
                    }
                }
                vm.exec_spans.ngroups = ngroups as u32;
                vm.exec_spans.s_idx = s_idx;
                vm.exec_spans.re_idx = re_idx;
                vm.exec_spans.has_named = u32::from(has_named);
                vm.exec_spans.match_index_u16 = r.start as u32;
                vm.exec_spans.subject = input;
                vm.exec_spans.materialized = Value::UNDEFINED;
                vm.exec_spans.slice_start = 0;
                vm.exec_spans.valid = 1;
                Value::TRUE.bits()
            }
        }
    }
    #[cfg(feature = "safe-sandbox")]
    {
        let _ = (s_idx, input, li_v, sticky, stateful, has_named, ngroups);
        SELF_CALL_DEOPT
    }
}

/// - bit 48: `allow_named` (1 if named-group `.groups` consumers exist)
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_exec_spans(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    input_bits: u64,
    callee_bits: u64,
    req_masks: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    if !regexp_call_direct_enabled() {
        return SELF_CALL_DEOPT;
    }
    let recv = Value::from_bits(recv_bits);
    let input = Value::from_bits(input_bits);
    if !recv.is_heap() || !input.is_heap() {
        return SELF_CALL_DEOPT;
    }
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if !vm.captured_regexp_method_is_intrinsic(
        crate::bytecode::RegExpMethod::Exec,
        Value::from_bits(callee_bits),
    ) {
        return SELF_CALL_DEOPT;
    }
    #[cfg(not(feature = "safe-sandbox"))]
    if let Some(r) = exec_spans_single_attempt(vm, recv.heap_index(), input.heap_index(), input, req_masks) {
        return r;
    }
    exec_spans_general(vm, recv.heap_index(), input.heap_index(), input, req_masks)
}

/// [`exec_spans_core`] out of [`jit_regexp_exec_spans`]'s frame: the calls
/// the single-attempt lane answers (a tokenizer's sticky rules, a plan's
/// search) were paying for the locals and saved registers of the general
/// search they never reach.
#[cfg(jit_native)]
#[inline(never)]
fn exec_spans_general(vm: &mut Vm, re_idx: u32, s_idx: u32, input: Value, req_masks: u64) -> u64 {
    exec_spans_core(vm, re_idx, s_idx, input, req_masks, false)
}

/// Escape-free span-cached `str.match(re)` (non-global): skips match Array,
/// `RegexpResultProps` / `SlotTable`, unused capture allocations, and window spills.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_match_spans(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    re_bits: u64,
    callee_bits: u64,
    req_masks: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    #[cfg(feature = "safe-sandbox")]
    {
        let _ = (vm, recv_bits, re_bits, callee_bits, req_masks);
        SELF_CALL_DEOPT
    }
    #[cfg(not(feature = "safe-sandbox"))]
    {
        if !string_regexp_call_direct_enabled() || !super::proxy_regexp::regexp_match_fast_on()
        {
            return SELF_CALL_DEOPT;
        }
        let recv = Value::from_bits(recv_bits);
        let re_val = Value::from_bits(re_bits);
        if !recv.is_heap() || !re_val.is_heap() {
            return SELF_CALL_DEOPT;
        }
        let vm = unsafe { &mut *(vm as *mut Vm) };
        if !vm.captured_regexp_method_is_intrinsic(
            crate::bytecode::RegExpMethod::Match,
            Value::from_bits(callee_bits),
        ) {
            return SELF_CALL_DEOPT;
        }
        let re_idx = re_val.heap_index();
        if !vm.regexp_match_proto_ok(re_idx) {
            return SELF_CALL_DEOPT;
        }
        let r = exec_spans_core(vm, re_idx, recv.heap_index(), recv, req_masks, true);
        if r != SELF_CALL_DEOPT {
            super::builtins::builtin_stats_count(vm, recv, "match");
            super::proxy_regexp::rxstats::count_string_call_direct_hit(false, true);
        }
        r
    }
}

/// Convert `String.prototype.slice(start)`'s first argument (already limited to
/// `undefined` or a primitive Number) to a clamped byte offset in `0..=subj_len`.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[inline(always)]
fn slice_start_from_val(v: Value, subj_len: usize) -> Option<usize> {
    if v.is_int() {
        let k = v.as_int() as i64;
        let len = subj_len as i64;
        return Some(if k < 0 {
            (len + k).max(0) as usize
        } else {
            k.min(len) as usize
        });
    }
    if v == Value::UNDEFINED {
        return Some(0);
    }
    if !v.is_number() {
        return None;
    }
    let d = v.as_f64();
    if d.is_nan() || d == 0.0 {
        Some(0)
    } else if d < 0.0 {
        if d.is_infinite() {
            Some(0)
        } else {
            let t = d.trunc();
            let len = subj_len as f64;
            if -t >= len {
                Some(0)
            } else {
                Some((len + t) as usize)
            }
        }
    } else if d >= subj_len as f64 {
        Some(subj_len)
    } else {
        Some(d.trunc() as usize)
    }
}

env_off_switch! {
    /// Recheck the two prototype methods separately in the fused helper.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    fn slice_match_guards_enabled() = "ZIPP_NO_SLICE_MATCH_GUARDS"
}

env_off_switch! {
    /// Route even anchored escaped runs through the general plan dispatcher.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    fn slice_match_run_enabled() = "ZIPP_NO_SLICE_MATCH_RUN"
}

/// The caller has excluded foreign realms. Both string slots belong to
/// the same prototype, so one version and object read covers both memos.
/// In-place writes need not bump the version. Check both live values and
/// the identity of the slice method captured before argument evaluation.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[inline(always)]
fn slice_match_string_slots_warm(vm: &Vm, slice_callee_bits: u64, expected_match: u32) -> bool {
    let Some((ver, slice, bits)) = vm.str_intrinsic_memo[super::builtins::STR_MEMO_SLICE] else {
        return false;
    };
    let (match_ver, match_slot) = vm.str_match_slot_memo.get();
    if ver != match_ver || slice_callee_bits != bits || vm.heap.version_of(vm.str_proto) != ver {
        return false;
    }
    let HeapObj::Object(map) = vm.heap.get(vm.str_proto) else { return false };
    map.val_get_ref(slice as usize).is_some_and(|v| v.bits() == bits)
        && map.val_get_ref(match_slot as usize).is_some_and(|v| v.bits() == Value::heap(expected_match).bits())
        && !map.is_accessor_at(match_slot as usize)
}

#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[inline(never)]
fn slice_match_string_slots_check(vm: &mut Vm, slice_callee_bits: u64, expected_match: u32) -> bool {
    if vm.proto_intrinsic_bits("slice", false) != Some(slice_callee_bits) {
        return false;
    }
    let HeapObj::Object(map) = vm.heap.get(vm.str_proto) else { return false };
    let pver = vm.heap.version_of(vm.str_proto);
    let (mv, ms) = vm.str_match_slot_memo.get();
    let slot = if mv == pver {
        ms as usize
    } else if let Some(slot) = map.pos("match") {
        slot
    } else {
        return false;
    };
    if map.val_get_ref(slot).is_some_and(|v| v.bits() == Value::heap(expected_match).bits())
        && !map.is_accessor_at(slot)
    {
        if mv != pver {
            vm.str_match_slot_memo.set((pver, slot as u32));
        }
        return true;
    }
    false
}

/// Shared flat-ASCII helper for fused `s.slice(start).match(re)` (`Spans` and `BoolOnly`).
/// Matches directly against `&hay[byte_start..]` with zero allocation for the sliced tail
/// string, recording absolute byte spans in `vm.exec_spans` (plus `slice_start` for cold
/// materialization) and lazy Annex-B statics (including deferred `RegExp.input`).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[inline]
fn str_slice_match_ascii_impl(
    vm: &mut Vm,
    s_bits: u64,
    start_bits: u64,
    re_bits: u64,
    slice_callee_bits: u64,
    req_masks: u64,
    populate_spans: bool,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    use crate::vm::proxy_regexp::{ITFB_GLOBAL, ITFB_INDICES, ITFB_STICKY};
    if !crate::vm::str_slice_match_fuse_enabled()
        || !string_regexp_call_direct_enabled()
        || !super::proxy_regexp::regexp_match_fast_on()
        || !vm.realm_global_objs.is_empty()
    {
        return SELF_CALL_DEOPT;
    }
    let recv = Value::from_bits(s_bits);
    let re_val = Value::from_bits(re_bits);
    if !recv.is_heap() || !re_val.is_heap() {
        return SELF_CALL_DEOPT;
    }
    let s_idx = recv.heap_index();
    let subj_len = match vm.heap.get(s_idx) {
        HeapObj::Str(js) if js.is_ascii() && js.as_bytes().len() <= i32::MAX as usize => {
            js.as_bytes().len()
        }
        HeapObj::Cons { .. } => {
            vm.heap.flatten(s_idx);
            match vm.heap.get(s_idx) {
                HeapObj::Str(js) if js.is_ascii() && js.as_bytes().len() <= i32::MAX as usize => {
                    js.as_bytes().len()
                }
                _ => return SELF_CALL_DEOPT,
            }
        }
        _ => return SELF_CALL_DEOPT,
    };
    let expected_match = vm.regexp_method_intrinsics[crate::bytecode::RegExpMethod::Match.index()];
    if expected_match == 0 || vm.str_proto == 0 {
        return SELF_CALL_DEOPT;
    }
    let warm = slice_match_guards_enabled();
    if !(warm && slice_match_string_slots_warm(vm, slice_callee_bits, expected_match))
        && !slice_match_string_slots_check(vm, slice_callee_bits, expected_match)
    {
        return SELF_CALL_DEOPT;
    }
    let Some(byte_start) = slice_start_from_val(Value::from_bits(start_bits), subj_len) else {
        return SELF_CALL_DEOPT;
    };
    let re_idx = re_val.heap_index();
    if !matches!(vm.heap.get(re_idx), HeapObj::RegExp(_)) {
        return SELF_CALL_DEOPT;
    }
    if !(warm && vm.regexp_match_proto_warm(re_idx)) && !vm.regexp_match_proto_ok(re_idx) {
        return SELF_CALL_DEOPT;
    }
    let req_len_mask = (req_masks & 0xFFFF) as u16;
    let req_num_mask = ((req_masks >> 16) & 0xFFFF) as u16;
    let req_str_mask = ((req_masks >> 32) & 0xFFFF) as u16;
    let allow_named = ((req_masks >> 48) & 1) != 0;
    let require_arr_iter = ((req_masks >> 49) & 1) != 0;
    if populate_spans && require_arr_iter && (vm.array_proto_has_index || !vm.builtin_array_iter_pristine()) {
        return SELF_CALL_DEOPT;
    }
    let (fbits, li_v, ngroups, has_named) = match vm.heap.get(re_idx) {
        HeapObj::RegExp(re) => {
            let fb = re.core.flag_bits;
            if (fb & (ITFB_GLOBAL | ITFB_INDICES)) != 0 || !re.last_index.is_int() {
                return SELF_CALL_DEOPT;
            }
            let ng = re.regex.capture_count();
            if populate_spans && ng > 8 {
                return SELF_CALL_DEOPT;
            }
            let hn = re.regex.has_named_groups();
            if populate_spans && ((hn && re.core.groups_plan_cached().is_none()) || (allow_named && !hn)) {
                return SELF_CALL_DEOPT;
            }
            (fb, re.last_index, ng, hn)
        }
        _ => return SELF_CALL_DEOPT,
    };
    if populate_spans {
        let req_all = req_len_mask | req_num_mask | req_str_mask;
        if req_all != 0 {
            let max_k = 15u32 - req_all.leading_zeros();
            if max_k as usize > ngroups {
                return SELF_CALL_DEOPT;
            }
        }
    }
    let sticky = (fbits & ITFB_STICKY) != 0;
    if sticky && !vm.arr_props.is_empty() && vm.arr_props.has(re_idx) {
        return SELF_CALL_DEOPT;
    }
    let slice_len = subj_len - byte_start;
    let start = if sticky {
        li_v.as_int().max(0) as usize
    } else {
        0
    };
    if start > slice_len {
        if sticky && li_v != Value::int(0) {
            vm.heap.set_regexp_last_index(re_idx, Value::int(0));
        }
        if populate_spans {
            vm.exec_spans.valid = 0;
        }
        super::builtins::builtin_stats_count(vm, recv, "slice");
        super::builtins::builtin_stats_count(vm, recv, "match");
        super::proxy_regexp::rxstats::count_string_call_direct_hit(false, true);
        return Value::NULL.bits();
    }
    let fast = match (vm.heap.get(re_idx), vm.heap.get(s_idx)) {
        (HeapObj::RegExp(re), HeapObj::Str(js)) => {
            let hay = &js.as_bytes()[byte_start..];
            match re.core.ascii_dispatch_cached() {
                crate::heap::RegExpAsciiDispatch::PureLiteral(lit) => {
                    let hit = if sticky {
                        hay[start..]
                            .starts_with(lit.finder.needle())
                            .then_some(start)
                    } else {
                        lit.finder.find(&hay[start..]).map(|rel| start + rel)
                    };
                    Some(hit.map(|p| (p, p + lit.utf16_len)))
                }
                crate::heap::RegExpAsciiDispatch::AsciiPlan(plan) => {
                    let result = if slice_match_run_enabled() {
                        plan.find_next_checked_slice(hay, start, sticky)
                    } else {
                        plan.find_next_checked(hay, start, sticky)
                    };
                    match result {
                        crate::heap::AsciiPlanMatch::Found(st, en) => Some(Some((st, en))),
                        crate::heap::AsciiPlanMatch::Miss => Some(None),
                        crate::heap::AsciiPlanMatch::Fallback => None,
                    }
                }
                crate::heap::RegExpAsciiDispatch::Prefilter(pf) => {
                    if !pf.may_match(hay, start, sticky) {
                        Some(None)
                    } else {
                        None
                    }
                }
                crate::heap::RegExpAsciiDispatch::None => None,
            }
        }
        _ => None,
    };
    if let Some(hit) = fast {
        let out = match hit {
            None => {
                if sticky && li_v != Value::int(0) {
                    vm.heap.set_regexp_last_index(re_idx, Value::int(0));
                }
                if populate_spans {
                    vm.exec_spans.valid = 0;
                }
                Value::NULL.bits()
            }
            Some((rel_st, rel_en)) => {
                if sticky {
                    vm.heap.set_regexp_last_index(re_idx, Value::int(rel_en as i32));
                }
                let abs_st = byte_start + rel_st;
                let abs_en = byte_start + rel_en;
                vm.regexp_record_statics_sliced_ascii(
                    recv,
                    s_idx,
                    byte_start as u32,
                    abs_st,
                    abs_en,
                    &[],
                    subj_len,
                );
                if populate_spans {
                    vm.exec_spans.spans[0] = abs_st as u32;
                    vm.exec_spans.spans[1] = abs_en as u32;
                    vm.exec_spans.ngroups = 0;
                    vm.exec_spans.s_idx = s_idx;
                    vm.exec_spans.re_idx = re_idx;
                    vm.exec_spans.has_named = 0;
                    vm.exec_spans.match_index_u16 = rel_st as u32;
                    vm.exec_spans.subject = recv;
                    vm.exec_spans.materialized = Value::UNDEFINED;
                    vm.exec_spans.slice_start = byte_start as u32;
                    vm.exec_spans.valid = 1;
                }
                Value::TRUE.bits()
            }
        };
        super::builtins::builtin_stats_count(vm, recv, "slice");
        super::builtins::builtin_stats_count(vm, recv, "match");
        super::proxy_regexp::rxstats::count_string_call_direct_hit(false, true);
        return out;
    }
    if !populate_spans && ngroups > 8 {
        return SELF_CALL_DEOPT;
    }
    vm.ensure_regexp_ascii_twin_deferred(re_idx, slice_len);
    let mut caps: [Option<std::ops::Range<usize>>; 8] = [const { None }; 8];
    let found = match (vm.heap.get(re_idx), vm.heap.get(s_idx)) {
        (HeapObj::RegExp(re), HeapObj::Str(js)) => {
            let subj = &js.as_str_wf()[byte_start..];
            match re.ascii_twin.get() {
                Some(Some(twin)) => {
                    twin.find_first_ascii_caps(subj, start, sticky, &mut caps[..ngroups])
                }
                _ => re
                    .regex
                    .find_first_ascii_caps(subj, start, sticky, &mut caps[..ngroups]),
            }
        }
        _ => None,
    };
    match found {
        None => {
            if sticky && li_v != Value::int(0) {
                vm.heap.set_regexp_last_index(re_idx, Value::int(0));
            }
            if populate_spans {
                vm.exec_spans.valid = 0;
            }
            super::builtins::builtin_stats_count(vm, recv, "slice");
            super::builtins::builtin_stats_count(vm, recv, "match");
            super::proxy_regexp::rxstats::count_string_call_direct_hit(false, true);
            Value::NULL.bits()
        }
        Some(r) => {
            if populate_spans && req_len_mask != 0 {
                for g in 0..ngroups {
                    if (req_len_mask & (1u16 << (g + 1))) != 0 && caps[g].is_none() {
                        return SELF_CALL_DEOPT;
                    }
                }
            }
            if sticky {
                vm.heap.set_regexp_last_index(re_idx, Value::int(r.end as i32));
            }
            let abs_st = byte_start + r.start;
            let abs_en = byte_start + r.end;
            vm.regexp_record_statics_sliced_ascii(
                recv,
                s_idx,
                byte_start as u32,
                abs_st,
                abs_en,
                &caps[..ngroups],
                subj_len,
            );
            if populate_spans {
                vm.exec_spans.spans[0] = abs_st as u32;
                vm.exec_spans.spans[1] = abs_en as u32;
                for g in 0..ngroups {
                    match &caps[g] {
                        Some(cr) => {
                            vm.exec_spans.spans[2 + 2 * g] = (byte_start + cr.start) as u32;
                            vm.exec_spans.spans[3 + 2 * g] = (byte_start + cr.end) as u32;
                        }
                        None => {
                            vm.exec_spans.spans[2 + 2 * g] = u32::MAX;
                            vm.exec_spans.spans[3 + 2 * g] = u32::MAX;
                        }
                    }
                }
                vm.exec_spans.ngroups = ngroups as u32;
                vm.exec_spans.s_idx = s_idx;
                vm.exec_spans.re_idx = re_idx;
                vm.exec_spans.has_named = u32::from(has_named);
                vm.exec_spans.match_index_u16 = r.start as u32;
                vm.exec_spans.subject = recv;
                vm.exec_spans.materialized = Value::UNDEFINED;
                vm.exec_spans.slice_start = byte_start as u32;
                vm.exec_spans.valid = 1;
            }
            super::builtins::builtin_stats_count(vm, recv, "slice");
            super::builtins::builtin_stats_count(vm, recv, "match");
            super::proxy_regexp::rxstats::count_string_call_direct_hit(false, true);
            Value::TRUE.bits()
        }
    }
}

/// Fused zero-slice span matcher for single-use `str.slice(start).match(re)`.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_slice_match_spans(
    vm: *mut core::ffi::c_void,
    s_bits: u64,
    start_bits: u64,
    re_bits: u64,
    slice_callee_bits: u64,
    req_masks: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    str_slice_match_ascii_impl(vm, s_bits, start_bits, re_bits, slice_callee_bits, req_masks, true)
}

/// Fused zero-slice boolean matcher for single-use `str.slice(start).match(re)` (`BoolOnly`).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_slice_match_bool(
    vm: *mut core::ffi::c_void,
    s_bits: u64,
    start_bits: u64,
    re_bits: u64,
    slice_callee_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    str_slice_match_ascii_impl(vm, s_bits, start_bits, re_bits, slice_callee_bits, 0, false)
}

/// Materialize capture `k` (`0..=8`) from `vm.exec_spans` directly as a JS
/// string (or `undefined` if unmatched), avoiding match Array / `RegexpResultProps`
/// and unused capture allocations. Never invokes GC or user JS.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_exec_span_str(vm: *mut core::ffi::c_void, k: u32) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = (k as usize) * 2;
    let st = vm.exec_spans.spans[idx];
    if st == u32::MAX {
        return Value::UNDEFINED.bits();
    }
    let en = vm.exec_spans.spans[idx + 1];
    if vm.exec_spans.valid == 1 {
        vm.ascii_slice_value(vm.exec_spans.s_idx, st as usize..en as usize)
            .bits()
    } else {
        vm.exec_span_u16_value(st as usize, en as usize).bits()
    }
}

/// Ordinary `re.exec(str)` with the operands still in registers. The flat
/// string and integer lastIndex need no user coercion. A custom lastIndex
/// descriptor must take the ordinary strict Set path with a published frame.
/// The builtin holds off collection while constructing a match result.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_regexp_exec_reg(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    input_bits: u64,
    callee_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    use crate::heap::AsciiPlanMatch;
    use super::proxy_regexp::{regexp_byte_search, ExecOutput, ITFB_GLOBAL, ITFB_INDICES, ITFB_STICKY};
    let recv = Value::from_bits(recv_bits);
    let input = Value::from_bits(input_bits);
    if !regexp_call_direct_enabled() || !recv.is_heap() || !input.is_heap() {
        return SELF_CALL_DEOPT;
    }
    // SAFETY: the VM is exclusively borrowed for the duration of the JIT call.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = recv.heap_index();
    if !vm.captured_regexp_method_is_intrinsic(
        crate::bytecode::RegExpMethod::Exec,
        Value::from_bits(callee_bits),
    ) {
        return SELF_CALL_DEOPT;
    }
    let (re, js) = match (vm.heap.get(idx), vm.heap.get(input.heap_index())) {
        (HeapObj::RegExp(re), HeapObj::Str(js))
            if re.last_index.is_int() && !vm.regexp_has_own_props(idx) => (re, js),
        _ => return SELF_CALL_DEOPT,
    };
    super::builtins::builtin_stats_count(vm, recv, "exec");
    super::proxy_regexp::rxstats::count_call_direct_hit(false, true);
    // A missing mandatory byte proves failure for every position. At
    // lastIndex zero the stateful reset is a no-op under the own-property
    // guard above. Keep the extra probe bounded on possible matches.
    if let Some(byte) = re.exec_byte() {
        if re.last_index == Value::int(0) && js.is_ascii() && js.as_bytes().len() <= 256
            && crate::heap::regex_find_byte(byte, js.as_bytes()).is_none()
        {
            return Value::NULL.bits();
        }
    }
    // The checked integer lastIndex cannot trigger coercion or recompile
    // the matcher. Search once, including on a resumed global/sticky call.
    let flags = re.core.flag_bits;
    if js.is_ascii() && flags & ITFB_INDICES == 0 && js.as_bytes().len() <= u32::MAX as usize {
        let hay = js.as_bytes();
        let units = hay.len();
        let stateful = flags & (ITFB_GLOBAL | ITFB_STICKY) != 0;
        let start = if stateful { re.last_index.as_int().max(0) as usize } else { 0 };
        let span = if start > units {
            AsciiPlanMatch::Miss
        } else {
            let dispatch = re.core.ascii_dispatch_cached();
            let found = regexp_byte_search(dispatch, hay, start, flags & ITFB_STICKY != 0, true);
            if found == AsciiPlanMatch::Miss && re.exec_byte().is_none() && units <= 256 {
                re.remember_exec_byte(dispatch);
            }
            found
        };
        if span == AsciiPlanMatch::Miss {
            // The own-property guard excludes a non-writable lastIndex.
            if stateful && re.last_index != Value::int(0) {
                vm.heap.set_regexp_last_index(idx, Value::int(0));
            }
            return Value::NULL.bits();
        }
        return catch_effectful_jit_u64(|| match vm.regexp_finish_search(
            idx, input, ExecOutput::Array, flags, start, true, units, span,
        ) {
            Ok(v) => v.bits(),
            Err(t) => vm.jit_thrown_to_sentinel(t),
        });
    }
    catch_effectful_jit_u64(|| match vm.regexp_exec(idx, input) {
        Ok(v) => v.bits(),
        Err(t) => vm.jit_thrown_to_sentinel(t),
    })
}

/// Zero-`write_state`, zero-alloc `re.exec(str)` when only nullness/truthiness
/// is observed (`RegExpExecMode::BoolOnly`). Returns `TRUE`/`NULL` or `SELF_CALL_DEOPT`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_exec_bool_reg(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    input_bits: u64,
    callee_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    use crate::vm::proxy_regexp::{ITFB_GLOBAL, ITFB_STICKY};
    if !regexp_call_direct_enabled() {
        return SELF_CALL_DEOPT;
    }
    let recv = Value::from_bits(recv_bits);
    let input = Value::from_bits(input_bits);
    if !recv.is_heap() || !input.is_heap() {
        return SELF_CALL_DEOPT;
    }
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let re_idx = recv.heap_index();
    let (fbits, li_v) = match vm.heap.get(re_idx) {
        HeapObj::RegExp(re) if re.last_index.is_int() => (re.core.flag_bits, re.last_index),
        _ => return SELF_CALL_DEOPT,
    };
    #[cfg(not(feature = "safe-sandbox"))]
    if matches!(vm.heap.get(input.heap_index()), HeapObj::Cons { .. }) {
        vm.heap.flatten(input.heap_index());
    }
    if !matches!(vm.heap.get(input.heap_index()), HeapObj::Str(_)) {
        return SELF_CALL_DEOPT;
    }
    if !vm.captured_regexp_method_is_intrinsic(
        crate::bytecode::RegExpMethod::Exec,
        Value::from_bits(callee_bits),
    ) || !vm.regexp_exec_fast_ok(re_idx)
    {
        return SELF_CALL_DEOPT;
    }
    let stateful = (fbits & (ITFB_GLOBAL | ITFB_STICKY)) != 0;
    if !stateful {
        let r = d3_regexp_bool_core(vm, re_idx, input, fbits, Value::NULL.bits());
        if r != SELF_CALL_DEOPT {
            super::builtins::builtin_stats_count(vm, recv, "exec");
            super::proxy_regexp::rxstats::count_call_direct_hit(false, true);
        }
        return r;
    }
    #[cfg(not(feature = "safe-sandbox"))]
    {
        if !vm.arr_props.is_empty() && vm.arr_props.has(re_idx) {
            return SELF_CALL_DEOPT;
        }
        let s_idx = input.heap_index();
        let subj_len = match vm.heap.get(s_idx) {
            HeapObj::Str(js) if js.is_ascii() && js.as_bytes().len() <= i32::MAX as usize => {
                js.as_bytes().len()
            }
            _ => return SELF_CALL_DEOPT,
        };
        let sticky = (fbits & ITFB_STICKY) != 0;
        let start = li_v.as_int().max(0) as usize;
        if start > subj_len {
            vm.heap.set_regexp_last_index(re_idx, Value::int(0));
            super::builtins::builtin_stats_count(vm, recv, "exec");
            super::proxy_regexp::rxstats::count_call_direct_hit(false, true);
            return Value::NULL.bits();
        }
        // A search by the regex engine, and one its compiled program's scan
        // loop does alone (`scan_ascii_spans`): asked before the prefilter
        // below, which looks for the pattern's first atom, as that loop does
        // to find its candidates. The groups come back as spans in a buffer
        // of this call's: the span cache is not a null-checked exec's to
        // write, an earlier result may still be read from it.
        let scan_groups = match vm.heap.get(re_idx) {
            HeapObj::RegExp(re)
                if !sticky
                    && re.regex.capture_count() <= 8
                    && matches!(
                        re.core.ascii_dispatch_cached(),
                        crate::heap::RegExpAsciiDispatch::Prefilter(_) | crate::heap::RegExpAsciiDispatch::None
                    ) =>
            {
                Some(re.regex.capture_count())
            }
            _ => None,
        };
        if let Some(ngroups) = scan_groups {
            vm.ensure_regexp_ascii_twin_deferred(re_idx, subj_len);
            let mut sp = [u32::MAX; 18];
            let scanned = match (vm.heap.get(re_idx), vm.heap.get(s_idx)) {
                (HeapObj::RegExp(re), HeapObj::Str(js)) => {
                    let rx: &regress::Regex = match re.ascii_twin.get() {
                        Some(Some(twin)) => twin,
                        _ => &re.regex,
                    };
                    rx.scan_ascii_spans(js.as_bytes(), start, &mut sp[2..2 + 2 * ngroups])
                }
                _ => regress::Regex::ATTEMPT_DECLINED,
            };
            if scanned != regress::Regex::ATTEMPT_DECLINED {
                super::builtins::builtin_stats_count(vm, recv, "exec");
                super::proxy_regexp::rxstats::count_call_direct_hit(false, true);
                if scanned == regress::Regex::ATTEMPT_MISS {
                    vm.heap.set_regexp_last_index(re_idx, Value::int(0));
                    return Value::NULL.bits();
                }
                sp[0] = (scanned >> 32) as u32;
                sp[1] = scanned as u32;
                vm.heap.set_regexp_last_index(re_idx, Value::int(sp[1] as i32));
                Vm::record_statics_from_spans(
                    &mut vm.regexp_last,
                    &mut vm.regexp_last_lazy,
                    &sp,
                    input,
                    s_idx,
                    ngroups,
                    subj_len as u32,
                );
                return Value::TRUE.bits();
            }
        }
        let fast = match (vm.heap.get(re_idx), vm.heap.get(s_idx)) {
            (HeapObj::RegExp(re), HeapObj::Str(js)) => {
                let hay = js.as_bytes();
                match re.core.ascii_dispatch_cached() {
                    crate::heap::RegExpAsciiDispatch::PureLiteral(lit) => {
                        let hit = if sticky {
                            hay[start..]
                                .starts_with(lit.finder.needle())
                                .then_some(start)
                        } else {
                            lit.finder.find(&hay[start..]).map(|rel| start + rel)
                        };
                        Some(hit.map(|p| (p, p + lit.utf16_len)))
                    }
                    crate::heap::RegExpAsciiDispatch::AsciiPlan(plan) => {
                        match plan.find_next_checked(hay, start, sticky) {
                            crate::heap::AsciiPlanMatch::Found(st, en) => Some(Some((st, en))),
                            crate::heap::AsciiPlanMatch::Miss => Some(None),
                            crate::heap::AsciiPlanMatch::Fallback => None,
                        }
                    }
                    crate::heap::RegExpAsciiDispatch::Prefilter(pf) => {
                        (!pf.may_match(hay, start, sticky)).then_some(None)
                    }
                    crate::heap::RegExpAsciiDispatch::None => None,
                }
            }
            _ => None,
        };
        if let Some(hit) = fast {
            super::builtins::builtin_stats_count(vm, recv, "exec");
            super::proxy_regexp::rxstats::count_call_direct_hit(false, true);
            return match hit {
                None => {
                    vm.heap.set_regexp_last_index(re_idx, Value::int(0));
                    Value::NULL.bits()
                }
                Some((st, en)) => {
                    vm.heap.set_regexp_last_index(re_idx, Value::int(en as i32));
                    vm.regexp_record_statics_literal(input, s_idx, st, en, subj_len, true);
                    Value::TRUE.bits()
                }
            };
        }
        let ngroups = match vm.heap.get(re_idx) {
            HeapObj::RegExp(re) if re.regex.capture_count() <= 8 => re.regex.capture_count(),
            _ => return SELF_CALL_DEOPT,
        };
        vm.ensure_regexp_ascii_twin_deferred(re_idx, subj_len);
        let mut caps: [Option<std::ops::Range<usize>>; 8] = [const { None }; 8];
        let found = match (vm.heap.get(re_idx), vm.heap.get(s_idx)) {
            (HeapObj::RegExp(re), HeapObj::Str(js)) => {
                let subj = js.as_str_wf();
                match re.ascii_twin.get() {
                    Some(Some(twin)) => {
                        twin.find_first_ascii_caps(subj, start, sticky, &mut caps[..ngroups])
                    }
                    _ => re
                        .regex
                        .find_first_ascii_caps(subj, start, sticky, &mut caps[..ngroups]),
                }
            }
            _ => None,
        };
        super::builtins::builtin_stats_count(vm, recv, "exec");
        super::proxy_regexp::rxstats::count_call_direct_hit(false, true);
        return match found {
            None => {
                vm.heap.set_regexp_last_index(re_idx, Value::int(0));
                Value::NULL.bits()
            }
            Some(r) => {
                vm.heap.set_regexp_last_index(re_idx, Value::int(r.end as i32));
                vm.regexp_record_statics_caps(
                    input,
                    s_idx,
                    r.start,
                    r.end,
                    &caps[..ngroups],
                    subj_len,
                    true,
                );
                Value::TRUE.bits()
            }
        };
    }
    #[cfg(feature = "safe-sandbox")]
    {
        let _ = li_v;
        SELF_CALL_DEOPT
    }
}

/// Zero-`write_state`, zero-alloc `str.match(re)` when only nullness/truthiness
/// is observed (`RegExpExecMode::BoolOnly`). Returns `TRUE`/`NULL` or `SELF_CALL_DEOPT`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_match_bool_reg(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    re_bits: u64,
    callee_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    #[cfg(feature = "safe-sandbox")]
    {
        let _ = (vm, recv_bits, re_bits, callee_bits);
        SELF_CALL_DEOPT
    }
    #[cfg(not(feature = "safe-sandbox"))]
    {
        use crate::vm::proxy_regexp::{ITFB_GLOBAL, ITFB_STICKY};
        if !string_regexp_call_direct_enabled() || !super::proxy_regexp::regexp_match_fast_on()
        {
            return SELF_CALL_DEOPT;
        }
        let recv = Value::from_bits(recv_bits);
        let re_val = Value::from_bits(re_bits);
        if !recv.is_heap() || !re_val.is_heap() {
            return SELF_CALL_DEOPT;
        }
        let vm = unsafe { &mut *(vm as *mut Vm) };
        let s_idx = recv.heap_index();
        if matches!(vm.heap.get(s_idx), HeapObj::Cons { .. }) {
            vm.heap.flatten(s_idx);
        }
        if !matches!(vm.heap.get(s_idx), HeapObj::Str(_)) {
            return SELF_CALL_DEOPT;
        }
        if !vm.captured_regexp_method_is_intrinsic(
            crate::bytecode::RegExpMethod::Match,
            Value::from_bits(callee_bits),
        ) {
            return SELF_CALL_DEOPT;
        }
        let re_idx = re_val.heap_index();
        let (fbits, li_is_int) = match vm.heap.get(re_idx) {
            HeapObj::RegExp(re) => (re.core.flag_bits, re.last_index.is_int()),
            _ => return SELF_CALL_DEOPT,
        };
        if !li_is_int || !vm.regexp_match_proto_ok(re_idx) {
            return SELF_CALL_DEOPT;
        }
        if (fbits & (ITFB_GLOBAL | ITFB_STICKY)) == 0 {
            let r = d3_regexp_bool_core(vm, re_idx, recv, fbits, Value::NULL.bits());
            if r != SELF_CALL_DEOPT {
                super::builtins::builtin_stats_count(vm, recv, "match");
                super::proxy_regexp::rxstats::count_string_call_direct_hit(false, true);
            }
            return r;
        }
        // Global non-sticky `if (str.match(/.../g))`: fast zero-alloc no-match skip
        // (resets `lastIndex = 0`, leaves Annex-B statics untouched).
        if (fbits & ITFB_GLOBAL) != 0 && (fbits & ITFB_STICKY) == 0 {
            let no_match = match (vm.heap.get(re_idx), vm.heap.get(s_idx)) {
                (HeapObj::RegExp(re), HeapObj::Str(js)) if js.is_ascii() => {
                    let hay = js.as_bytes();
                    match re.core.ascii_dispatch_cached() {
                        crate::heap::RegExpAsciiDispatch::PureLiteral(lit) => {
                            lit.finder.find(hay).is_none()
                        }
                        crate::heap::RegExpAsciiDispatch::AsciiPlan(plan) => matches!(
                            plan.find_next_checked(hay, 0, false),
                            crate::heap::AsciiPlanMatch::Miss
                        ),
                        crate::heap::RegExpAsciiDispatch::Prefilter(pf) => {
                            !pf.may_match(hay, 0, false)
                        }
                        crate::heap::RegExpAsciiDispatch::None => false,
                    }
                }
                _ => false,
            };
            if no_match {
                vm.heap.set_regexp_last_index(re_idx, Value::int(0));
                super::builtins::builtin_stats_count(vm, recv, "match");
                super::proxy_regexp::rxstats::count_string_call_direct_hit(false, true);
                return Value::NULL.bits();
            }
        }
        SELF_CALL_DEOPT
    }
}

/// Register-arg zero-`write_state` fast path for escaping `str.match(re)` (`argc == 1`):
/// runs `regexp_match_pristine_direct` (never runs JS, never polls GC).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_match_direct_reg(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    re_bits: u64,
    callee_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    #[cfg(feature = "safe-sandbox")]
    {
        let _ = (vm, recv_bits, re_bits, callee_bits);
        SELF_CALL_DEOPT
    }
    #[cfg(not(feature = "safe-sandbox"))]
    {
        if !string_regexp_call_direct_enabled() {
            return SELF_CALL_DEOPT;
        }
        catch_effectful_jit_u64(|| unsafe {
            let vm = &mut *(vm as *mut Vm);
            let recv = Value::from_bits(recv_bits);
            let re_val = Value::from_bits(re_bits);
            if !recv.is_heap()
                || !matches!(
                    vm.heap.get(recv.heap_index()),
                    HeapObj::Str(_) | HeapObj::Cons { .. }
                )
            {
                return SELF_CALL_DEOPT;
            }
            if !vm.captured_regexp_method_is_intrinsic(
                crate::bytecode::RegExpMethod::Match,
                Value::from_bits(callee_bits),
            ) {
                return SELF_CALL_DEOPT;
            }
            let Some(re) = vm.as_regexp(re_val) else {
                return SELF_CALL_DEOPT;
            };
            if let Some(res) = vm.regexp_match_pristine_direct(re, recv) {
                super::builtins::builtin_stats_count(vm, recv, "match");
                super::proxy_regexp::rxstats::count_string_call_direct_hit(false, true);
                return match res {
                    Ok(v) => v.bits(),
                    Err(t) => vm.jit_thrown_to_sentinel(t),
                };
            }
            SELF_CALL_DEOPT
        })
    }
}

/// Register-arg zero-allocation fast path for fused `[...str.matchAll(re)].length`:
/// returns the raw non-negative count (`0..=i32::MAX`) on pristine ASCII global
/// `RegExp` matchAll, or `SELF_CALL_DEOPT` with zero observable effects.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_matchall_count_reg(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    re_bits: u64,
    callee_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    if !string_regexp_call_direct_enabled() {
        return SELF_CALL_DEOPT;
    }
    // SAFETY: `vm` is valid for the duration of the JIT call; `regexp_matchall_count_direct`
    // never invokes user JS or runs a GC cycle.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let recv = Value::from_bits(recv_bits);
    let re_val = Value::from_bits(re_bits);
    if !vm.captured_regexp_method_is_intrinsic(
        crate::bytecode::RegExpMethod::MatchAll,
        Value::from_bits(callee_bits),
    ) {
        return SELF_CALL_DEOPT;
    }
    let Some(re) = vm.as_regexp(re_val) else {
        return SELF_CALL_DEOPT;
    };
    if let Some(count) = vm.regexp_matchall_count_direct(re, recv) {
        super::builtins::builtin_stats_count(vm, recv, "matchAll");
        return count as u32 as u64;
    }
    SELF_CALL_DEOPT
}

/// Register-arg zero-allocation fast path for fused `(str.match(re) ?? []).length`
/// (and `|| []`): returns the raw non-negative match count (`0..=i32::MAX`) on
/// pristine ASCII global non-sticky `RegExp.prototype[@@match]`, leaving
/// `re.lastIndex = 0` and updating legacy `RegExp` statics on match, or
/// returns `SELF_CALL_DEOPT` with zero observable effects.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_match_count_reg<const REQUIRE_MATCH: bool>(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    re_bits: u64,
    callee_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    if !string_regexp_call_direct_enabled() {
        return SELF_CALL_DEOPT;
    }
    // SAFETY: `vm` is valid for the duration of the JIT call; `regexp_match_count_direct`
    // never invokes user JS or runs a GC cycle.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let recv = Value::from_bits(recv_bits);
    let re_val = Value::from_bits(re_bits);
    if !vm.captured_regexp_method_is_intrinsic(
        crate::bytecode::RegExpMethod::Match,
        Value::from_bits(callee_bits),
    ) {
        return SELF_CALL_DEOPT;
    }
    let Some(re) = vm.as_regexp(re_val) else {
        return SELF_CALL_DEOPT;
    };
    if let Some(count) = vm.regexp_match_count_direct(re, recv, REQUIRE_MATCH) {
        super::builtins::builtin_stats_count(vm, recv, "match");
        super::proxy_regexp::rxstats::count_string_call_direct_hit(false, true);
        return count as u32 as u64;
    }
    SELF_CALL_DEOPT
}

/// Pack `(func_id, pat_const, flg_const)` into a single `u64` argument for
/// Tier O's elided inline regex-literal direct helpers (`37A`).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[inline]
pub(crate) fn pack_rx_lit(func_id: u32, pat: u32, flg: u32) -> Option<u64> {
    if func_id < (1 << 22) && pat < (1 << 21) && flg < (1 << 21) {
        Some((func_id as u64) | ((pat as u64) << 22) | ((flg as u64) << 43))
    } else {
        None
    }
}

#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[inline]
fn unpack_rx_lit(packed: u64) -> (u32, u32, u32) {
    let func_id = (packed & ((1 << 22) - 1)) as u32;
    let pat = ((packed >> 22) & ((1 << 21) - 1)) as u32;
    let flg = ((packed >> 43) & ((1 << 21) - 1)) as u32;
    (func_id, pat, flg)
}

#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[inline]
fn str_split_is_intrinsic(vm: &Vm, callee_bits: u64) -> bool {
    if vm.str_split_intrinsic == 0 || !vm.realm_global_objs.is_empty() {
        return false;
    }
    if callee_bits != 0 {
        vm.bare_builtin_is_intrinsic(vm.str_split_intrinsic, Value::from_bits(callee_bits))
    } else if let HeapObj::Object(m) = vm.heap.get(vm.str_proto) {
        vm.own_pos(m, "split").is_some_and(|slot| {
            let v = m.val_at(slot);
            !m.attr_at(slot).accessor && v.is_heap() && v.heap_index() == vm.str_split_intrinsic
        })
    } else {
        false
    }
}

/// Cold slow-path helper for elided inline regex literals (`37A`): materializes
/// a fresh `HeapObj::RegExp` for `(func_id, pat, flg)` right before falling back
/// to generic `jit_call_with_this_*`. Returns `CALL_THREW` on error.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[cold]
pub(crate) extern "efiapi" fn jit_materialize_regexp_lit(
    vm: *mut core::ffi::c_void,
    lit_packed: u64,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        let (func_id, pat, flg) = unpack_rx_lit(lit_packed);
        match vm.regexp_literal_object_fresh(func_id, pat, flg) {
            Ok(v) => v.bits(),
            Err(t) => vm.jit_thrown_to_sentinel(t),
        }
    })
}

/// `Some((literal, span))` for a decisive scan, including a proven miss.
/// A positive prefilter is inconclusive and must go through the matcher.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[inline(always)]
fn replace_ascii_first(
    dispatch: &crate::heap::RegExpAsciiDispatch,
    subject: &[u8],
) -> Option<(bool, Option<(usize, usize)>)> {
    use crate::heap::{AsciiPlanMatch, RegExpAsciiDispatch};
    match dispatch {
        RegExpAsciiDispatch::PureLiteral(lit) => Some((
            true,
            lit.finder
                .find(subject)
                .map(|st| (st, st + lit.finder.needle().len())),
        )),
        RegExpAsciiDispatch::AsciiPlan(plan) => match plan.find_next_checked(subject, 0, false) {
            AsciiPlanMatch::Found(st, en) => Some((false, Some((st, en)))),
            AsciiPlanMatch::Miss => Some((false, None)),
            AsciiPlanMatch::Fallback => None,
        },
        RegExpAsciiDispatch::Prefilter(pf) if !pf.may_match(subject, 0, false) => {
            Some((false, None))
        }
        _ => None,
    }
}

/// Shared body for `jit_str_replace_direct_reg` and `jit_str_replace_lit_reg`.
/// When `is_vehicle` is true, `re` is a hidden main-realm `HeapObj::RegExp`
/// with no own properties, default prototype, and `last_index == 0`.
#[cfg(jit_native)]
#[inline]
fn str_replace_direct_reg_inner(
    vm: &mut Vm,
    recv: Value,
    s_idx: u32,
    re: u32,
    repl: Value,
    is_vehicle: bool,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    if (!is_vehicle && vm.regexp_has_own_props(re))
        || !if crate::vm::gc_trace_side_bloom_enabled() {
            vm.regexp_replace_fast_ok_checked(re, false)
        } else {
            vm.regexp_replace_fast_ok(re)
        }
    {
        return SELF_CALL_DEOPT;
    }
    let primitive_string = repl.is_heap()
        && matches!(
            vm.heap.get(repl.heap_index()),
            HeapObj::Str(_) | HeapObj::Cons { .. }
        );
    if primitive_string {
        let global = matches!(
            vm.heap.get(re),
            HeapObj::RegExp(r) if (r.core.flag_bits & super::proxy_regexp::ITFB_GLOBAL) != 0
        );
        #[cfg(not(feature = "safe-sandbox"))]
        if crate::vm::regex_replace_fast_enabled() {
            let single_scan = crate::vm::replace_double_scan_enabled();
            let pre = match (vm.heap.get(s_idx), vm.heap.get(re)) {
                (HeapObj::Str(sj), HeapObj::RegExp(r)) if sj.is_ascii() => {
                    let first = replace_ascii_first(r.core.ascii_dispatch_cached(), sj.as_bytes());
                    Some((first, !is_vehicle && global && r.last_index != Value::int(0)))
                }
                _ => None,
            };
            if let Some((first, need_reset_li)) = pre {
                if matches!(first, Some((_, None))) {
                    if need_reset_li {
                        vm.heap.set_regexp_last_index(re, Value::int(0));
                    }
                    super::builtins::builtin_stats_count(vm, recv, "replace");
                    super::proxy_regexp::rxstats::count_string_call_direct_hit(true, true);
                    return Value::heap(s_idx).bits();
                }
                if single_scan {
                    super::builtins::builtin_stats_count(vm, recv, "replace");
                    super::proxy_regexp::rxstats::count_string_call_direct_hit(true, true);
                    return match vm.regex_replace_ascii_str_pre(s_idx, re, repl, global, first) {
                        Ok(v) => v.bits(),
                        Err(t) => vm.jit_thrown_to_sentinel(t),
                    };
                }
            }
        }
        super::builtins::builtin_stats_count(vm, recv, "replace");
        super::proxy_regexp::rxstats::count_string_call_direct_hit(true, true);
        return match vm.regex_replace(s_idx, re, repl, global) {
            Ok(v) => v.bits(),
            Err(t) => vm.jit_thrown_to_sentinel(t),
        };
    }
    #[cfg(not(feature = "safe-sandbox"))]
    if vm.is_callable(repl) {
        if matches!(vm.heap.get(s_idx), HeapObj::Cons { .. }) {
            vm.heap.flatten(s_idx);
        }
        let (first, global, need_reset_li) = match (vm.heap.get(s_idx), vm.heap.get(re)) {
            (HeapObj::Str(sj), HeapObj::RegExp(r)) if sj.is_ascii() => {
                let g = (r.core.flag_bits & super::proxy_regexp::ITFB_GLOBAL) != 0;
                let first = replace_ascii_first(r.core.ascii_dispatch_cached(), sj.as_bytes());
                (first, g, !is_vehicle && g && r.last_index != Value::int(0))
            }
            _ => return SELF_CALL_DEOPT,
        };
        if matches!(first, Some((_, None))) {
            if need_reset_li {
                vm.heap.set_regexp_last_index(re, Value::int(0));
            }
            super::builtins::builtin_stats_count(vm, recv, "replace");
            super::proxy_regexp::rxstats::count_string_call_direct_hit(true, true);
            return Value::heap(s_idx).bits();
        }
        if crate::vm::regex_replace_fast_enabled() {
            let span = first.and_then(|(_, span)| span);
            if let Some(v) = vm.try_regex_replace_ascii_d3_pure(s_idx, re, repl, global, span) {
                super::builtins::builtin_stats_count(vm, recv, "replace");
                super::proxy_regexp::rxstats::count_string_call_direct_hit(true, true);
                return v.bits();
            }
        }
    }
    SELF_CALL_DEOPT
}

/// Pure zero-GC, zero-mutation D3 helper for `str.replace(re, repl)` when the
/// cached ASCII fast-dispatcher proves zero matches (Step 40B). Declines any
/// actual match, non-ASCII string, non-zero `global` `lastIndex`, `sticky` flag,
/// or non-string non-callable replacer via `SELF_CALL_DEOPT` (routed to
/// `d3_deopt_transient` so matching inputs never permanently taint callers).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_d3_str_replace_nomatch(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    re_bits: u64,
    repl_bits: u64,
    callee_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if !crate::vm::opt_d3_regexp_replace_nomatch_enabled()
        || !string_regexp_call_direct_enabled()
        || !crate::vm::regex_replace_fast_enabled()
        || !vm.realm_global_objs.is_empty()
        || vm.heap.gc_requested()
        || vm.gc_stress
    {
        return SELF_CALL_DEOPT;
    }
    let recv = Value::from_bits(recv_bits);
    let re_val = Value::from_bits(re_bits);
    if !recv.is_heap() || !re_val.is_heap() {
        return SELF_CALL_DEOPT;
    }
    let s_idx = recv.heap_index();
    if matches!(vm.heap.get(s_idx), HeapObj::Cons { .. }) {
        vm.heap.flatten(s_idx);
    }
    let re_idx = re_val.heap_index();
    let (HeapObj::Str(subject), HeapObj::RegExp(pattern)) = (vm.heap.get(s_idx), vm.heap.get(re_idx)) else {
        return SELF_CALL_DEOPT;
    };
    if !subject.is_ascii()
        || !vm.captured_regexp_method_is_intrinsic(
            crate::bytecode::RegExpMethod::Replace,
            Value::from_bits(callee_bits),
        )
        || !vm.regexp_replace_nomatch_ok(re_idx, pattern)
    {
        return SELF_CALL_DEOPT;
    }
    let repl = Value::from_bits(repl_bits);
    let repl_pure = (repl.is_heap()
        && matches!(
            vm.heap.get(repl.heap_index()),
            HeapObj::Str(_) | HeapObj::Cons { .. } | HeapObj::Func(_) | HeapObj::Closure { .. }
        ))
        || vm.is_callable(repl);
    if !repl_pure {
        return SELF_CALL_DEOPT;
    }
    if matches!(
        replace_ascii_first(pattern.core.ascii_dispatch_cached(), subject.as_bytes()),
        Some((_, None))
    ) {
        super::builtins::builtin_stats_count(vm, recv, "replace");
        super::proxy_regexp::rxstats::count_string_call_direct_hit(true, true);
        recv_bits
    } else {
        SELF_CALL_DEOPT
    }
}

/// Register-arg zero-`write_state` fast path for `str.replace(re, repl)` (`argc == 2`):
/// Handles primitive string replacements and ASCII subjects with a proven
/// miss or a pure D3 callback. Other callables fall back to `SELF_CALL_DEOPT`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_replace_direct_reg(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    arg0_bits: u64,
    arg1_bits: u64,
    callee_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    if !string_regexp_call_direct_enabled() {
        return SELF_CALL_DEOPT;
    }
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        let recv = Value::from_bits(recv_bits);
        let arg0 = Value::from_bits(arg0_bits);
        let repl = Value::from_bits(arg1_bits);
        let s_idx = if recv.is_heap()
            && matches!(
                vm.heap.get(recv.heap_index()),
                HeapObj::Str(_) | HeapObj::Cons { .. }
            ) {
            recv.heap_index()
        } else {
            return SELF_CALL_DEOPT;
        };
        if !vm.captured_regexp_method_is_intrinsic(
            crate::bytecode::RegExpMethod::Replace,
            Value::from_bits(callee_bits),
        ) {
            return SELF_CALL_DEOPT;
        }
        let Some(re) = vm.as_regexp(arg0) else {
            return SELF_CALL_DEOPT;
        };
        str_replace_direct_reg_inner(vm, recv, s_idx, re, repl, false)
    })
}

/// Zero-`NewRegExp` twin of [`jit_str_replace_direct_reg`] (`37A`).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_replace_lit_reg(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    lit_packed: u64,
    arg1_bits: u64,
    callee_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    if !string_regexp_call_direct_enabled() {
        return SELF_CALL_DEOPT;
    }
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        let recv = Value::from_bits(recv_bits);
        let s_idx = if recv.is_heap()
            && matches!(
                vm.heap.get(recv.heap_index()),
                HeapObj::Str(_) | HeapObj::Cons { .. }
            ) {
            recv.heap_index()
        } else {
            return SELF_CALL_DEOPT;
        };
        if !vm.captured_regexp_method_is_intrinsic(
            crate::bytecode::RegExpMethod::Replace,
            Value::from_bits(callee_bits),
        ) {
            return SELF_CALL_DEOPT;
        }
        let (func_id, pat, flg) = unpack_rx_lit(lit_packed);
        let re = match vm.regexp_lit_cached_vehicle(func_id, pat, flg) {
            Ok(Some(r)) => r,
            Ok(None) => return SELF_CALL_DEOPT,
            Err(t) => return vm.jit_thrown_to_sentinel(t),
        };
        str_replace_direct_reg_inner(vm, recv, s_idx, re, Value::from_bits(arg1_bits), true)
    })
}

/// Zero-`NewRegExp` twin of [`jit_str_match_direct_reg`] (`37A`).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_match_lit_reg(
    vm_ptr: *mut core::ffi::c_void,
    recv_bits: u64,
    lit_packed: u64,
    callee_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    if !string_regexp_call_direct_enabled() {
        return SELF_CALL_DEOPT;
    }
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm_ptr as *mut Vm);
        let recv = Value::from_bits(recv_bits);
        if !recv.is_heap()
            || !matches!(
                vm.heap.get(recv.heap_index()),
                HeapObj::Str(_) | HeapObj::Cons { .. }
            )
            || !vm.captured_regexp_method_is_intrinsic(
                crate::bytecode::RegExpMethod::Match,
                Value::from_bits(callee_bits),
            )
        {
            return SELF_CALL_DEOPT;
        }
        let (func_id, pat, flg) = unpack_rx_lit(lit_packed);
        let re = match vm.regexp_lit_cached_vehicle(func_id, pat, flg) {
            Ok(Some(r)) => r,
            Ok(None) => return SELF_CALL_DEOPT,
            Err(t) => return vm.jit_thrown_to_sentinel(t),
        };
        if let Some(res) = vm.regexp_match_pristine_direct(re, recv) {
            super::builtins::builtin_stats_count(vm, recv, "match");
            super::proxy_regexp::rxstats::count_string_call_direct_hit(false, true);
            return match res {
                Ok(v) => v.bits(),
                Err(t) => vm.jit_thrown_to_sentinel(t),
            };
        }
        SELF_CALL_DEOPT
    })
}

/// Zero-`NewRegExp` twin of [`jit_str_match_bool_reg`] (`37A`).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_match_bool_lit_reg(
    vm_ptr: *mut core::ffi::c_void,
    recv_bits: u64,
    lit_packed: u64,
    callee_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm_ptr as *mut Vm) };
    let (func_id, pat, flg) = unpack_rx_lit(lit_packed);
    let Ok(Some(re)) = vm.regexp_lit_cached_vehicle(func_id, pat, flg) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    jit_str_match_bool_reg(vm_ptr, recv_bits, Value::heap(re).bits(), callee_bits)
}

/// Zero-`NewRegExp` twin of [`jit_str_match_count_reg`] (`37A`).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_match_count_lit_reg<const REQUIRE_MATCH: bool>(
    vm_ptr: *mut core::ffi::c_void,
    recv_bits: u64,
    lit_packed: u64,
    callee_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm_ptr as *mut Vm) };
    let (func_id, pat, flg) = unpack_rx_lit(lit_packed);
    let Ok(Some(re)) = vm.regexp_lit_cached_vehicle(func_id, pat, flg) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    jit_str_match_count_reg::<REQUIRE_MATCH>(vm_ptr, recv_bits, Value::heap(re).bits(), callee_bits)
}

/// Zero-`NewRegExp` twin of [`jit_str_matchall_count_reg`] (`37A`).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_matchall_count_lit_reg(
    vm_ptr: *mut core::ffi::c_void,
    recv_bits: u64,
    lit_packed: u64,
    callee_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm_ptr as *mut Vm) };
    let (func_id, pat, flg) = unpack_rx_lit(lit_packed);
    let Ok(Some(re)) = vm.regexp_lit_cached_vehicle(func_id, pat, flg) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    jit_str_matchall_count_reg(vm_ptr, recv_bits, Value::heap(re).bits(), callee_bits)
}

/// Zero-`NewRegExp` twin of [`jit_str_match_spans`] (`37A`).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_match_spans_lit_reg(
    vm_ptr: *mut core::ffi::c_void,
    recv_bits: u64,
    lit_packed: u64,
    callee_bits: u64,
    req_masks: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm_ptr as *mut Vm) };
    let (func_id, pat, flg) = unpack_rx_lit(lit_packed);
    let Ok(Some(re)) = vm.regexp_lit_cached_vehicle(func_id, pat, flg) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    jit_str_match_spans(vm_ptr, recv_bits, Value::heap(re).bits(), callee_bits, req_masks)
}

/// Zero-`NewRegExp` twin of [`jit_str_slice_match_spans`] (`37A`).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_slice_match_spans_lit_reg(
    vm_ptr: *mut core::ffi::c_void,
    s_bits: u64,
    start_bits: u64,
    lit_packed: u64,
    slice_callee_bits: u64,
    req_masks: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm_ptr as *mut Vm) };
    let (func_id, pat, flg) = unpack_rx_lit(lit_packed);
    let Ok(Some(re)) = vm.regexp_lit_cached_vehicle(func_id, pat, flg) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    str_slice_match_ascii_impl(
        vm,
        s_bits,
        start_bits,
        Value::heap(re).bits(),
        slice_callee_bits,
        req_masks,
        true,
    )
}

/// Zero-`NewRegExp` twin of [`jit_str_slice_match_bool`] (`37A`).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_slice_match_bool_lit_reg(
    vm_ptr: *mut core::ffi::c_void,
    s_bits: u64,
    start_bits: u64,
    lit_packed: u64,
    slice_callee_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm_ptr as *mut Vm) };
    let (func_id, pat, flg) = unpack_rx_lit(lit_packed);
    let Ok(Some(re)) = vm.regexp_lit_cached_vehicle(func_id, pat, flg) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    str_slice_match_ascii_impl(
        vm,
        s_bits,
        start_bits,
        Value::heap(re).bits(),
        slice_callee_bits,
        0,
        false,
    )
}

/// Zero-`write_state` register-arg fast path for `str.split(sep[, limit])` (`37B`):
/// handles pristine `RegExp` separators (via `regexp_split_scan`) and primitive
/// string separators (when `limit` is `undefined` or a number). Never runs JS or
/// polls GC; declines to `SELF_CALL_DEOPT` with zero observable effects.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_split_direct_reg(
    vm_ptr: *mut core::ffi::c_void,
    recv_bits: u64,
    sep_bits: u64,
    lim_bits: u64,
    callee_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    if !crate::vm::opt_split_direct_enabled() {
        return SELF_CALL_DEOPT;
    }
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm_ptr as *mut Vm);
        let recv = Value::from_bits(recv_bits);
        let sep = Value::from_bits(sep_bits);
        let lim = Value::from_bits(lim_bits);
        if !recv.is_heap() || !sep.is_heap() || !(lim.is_undefined() || lim.is_number()) {
            return SELF_CALL_DEOPT;
        }
        let s_idx = recv.heap_index();
        if !matches!(vm.heap.get(s_idx), HeapObj::Str(_) | HeapObj::Cons { .. }) {
            return SELF_CALL_DEOPT;
        }
        if !str_split_is_intrinsic(vm, callee_bits) {
            return SELF_CALL_DEOPT;
        }
        let sep_idx = sep.heap_index();
        match vm.heap.get(sep_idx) {
            HeapObj::RegExp(_) => {
                if !vm.regexp_split_fast_ok(sep_idx) {
                    return SELF_CALL_DEOPT;
                }
                match vm.regexp_split_scan(sep_idx, recv, lim) {
                    Ok(Some(v)) => {
                        super::builtins::builtin_stats_count(vm, recv, "split");
                        v.bits()
                    }
                    Ok(None) => SELF_CALL_DEOPT,
                    Err(t) => vm.jit_thrown_to_sentinel(t),
                }
            }
            HeapObj::Str(_) | HeapObj::Cons { .. } => {
                if matches!(vm.heap.get(s_idx), HeapObj::Cons { .. }) {
                    vm.heap.flatten(s_idx);
                }
                let args = [sep, lim];
                let slice = if lim.is_undefined() { &args[..1] } else { &args[..2] };
                match vm.string_method(s_idx, "split", slice) {
                    Ok(Some(v)) => {
                        super::builtins::builtin_stats_count(vm, recv, "split");
                        v.bits()
                    }
                    Ok(None) => SELF_CALL_DEOPT,
                    Err(t) => vm.jit_thrown_to_sentinel(t),
                }
            }
            _ => SELF_CALL_DEOPT,
        }
    })
}

/// Probe a captured intrinsic split before its literal argument has escaped.
/// A decline is always before any observable action, just as for the other
/// elided-literal helpers. Never treat a numeric callee as an uncaptured call.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_split_summary(
    vm_ptr: *mut core::ffi::c_void,
    recv_bits: u64,
    lit_packed: u64,
    callee_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm_ptr as *mut Vm);
        let recv = Value::from_bits(recv_bits);
        if !recv.is_heap() || !Value::from_bits(callee_bits).is_heap()
            || !matches!(vm.heap.get(recv.heap_index()), HeapObj::Str(_) | HeapObj::Cons { .. })
            || !str_split_is_intrinsic(vm, callee_bits)
        {
            return SELF_CALL_DEOPT;
        }
        let (func, pat, flags) = unpack_rx_lit(lit_packed);
        let re = match vm.regexp_lit_cached_vehicle(func, pat, flags) {
            Ok(Some(re)) => re,
            Ok(None) => return SELF_CALL_DEOPT,
            Err(t) => return vm.jit_thrown_to_sentinel(t),
        };
        match vm.split_line_summary(re, recv) {
            Ok(Some(summary)) => {
                super::builtins::builtin_stats_count(vm, recv, "split");
                summary
            }
            Ok(None) => SELF_CALL_DEOPT,
            Err(t) => vm.jit_thrown_to_sentinel(t),
        }
    })
}

/// The subject is already saved in the caller's frame, and this allocation
/// cannot run JS or poll GC. Reconstruct only the original split result.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[cold]
pub(crate) extern "efiapi" fn jit_materialize_split_lines(
    vm_ptr: *mut core::ffi::c_void,
    subject: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm_ptr as *mut Vm) };
    vm.materialize_split_lines(Value::from_bits(subject)).bits()
}

/// Zero-`NewRegExp` twin of [`jit_str_split_direct_reg`] (`37A` + `37B`).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_str_split_lit_reg(
    vm_ptr: *mut core::ffi::c_void,
    recv_bits: u64,
    lit_packed: u64,
    lim_bits: u64,
    callee_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    if !crate::vm::opt_split_direct_enabled() {
        return SELF_CALL_DEOPT;
    }
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm_ptr as *mut Vm);
        let recv = Value::from_bits(recv_bits);
        let lim = Value::from_bits(lim_bits);
        if !recv.is_heap() || !(lim.is_undefined() || lim.is_number()) {
            return SELF_CALL_DEOPT;
        }
        let s_idx = recv.heap_index();
        if !matches!(vm.heap.get(s_idx), HeapObj::Str(_) | HeapObj::Cons { .. }) {
            return SELF_CALL_DEOPT;
        }
        if !str_split_is_intrinsic(vm, callee_bits) {
            return SELF_CALL_DEOPT;
        }
        let (func_id, pat, flg) = unpack_rx_lit(lit_packed);
        let re = match vm.regexp_lit_cached_vehicle(func_id, pat, flg) {
            Ok(Some(r)) => r,
            Ok(None) => return SELF_CALL_DEOPT,
            Err(t) => return vm.jit_thrown_to_sentinel(t),
        };
        if !vm.regexp_split_fast_ok(re) {
            return SELF_CALL_DEOPT;
        }
        match vm.regexp_split_scan(re, recv, lim) {
            Ok(Some(v)) => {
                super::builtins::builtin_stats_count(vm, recv, "split");
                v.bits()
            }
            Ok(None) => SELF_CALL_DEOPT,
            Err(t) => vm.jit_thrown_to_sentinel(t),
        }
    })
}

/// Pure zero-GC numeric conversion of cached capture `k` (`0..=8`) from
/// `vm.exec_spans` directly into NaN-boxed `Value` bits (`Value::int` / `Value::num`).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_exec_span_to_num(vm: *mut core::ffi::c_void, k: u32) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    let idx = (k as usize) * 2;
    let st = vm.exec_spans.spans[idx];
    if st == u32::MAX {
        return Value::num(f64::NAN).bits();
    }
    let en = vm.exec_spans.spans[idx + 1];
    match vm.heap.get(vm.exec_spans.s_idx) {
        HeapObj::Str(js) => ascii_bytes_to_val_fast(&js.as_bytes()[st as usize..en as usize]).bits(),
        _ => Value::num(f64::NAN).bits(),
    }
}

/// Resolve a named-group slot in `vm.exec_spans`'s cached `RegExpGroupsPlan`
/// either by `(shape << 32) | slot` (`by_shape != 0`) or by `(func_id << 32) | name_idx`
/// (`by_shape == 0`). Returns `Some(Some((st, en)))` if matched, `Some(None)` if
/// the group/property is `undefined`, or `None` on shape/guard mismatch (must deopt).
#[cfg(jit_native)]
#[inline]
fn resolve_exec_span_group(
    vm: &Vm,
    packed: u64,
    by_shape: u32,
) -> Option<Option<(u32, u32)>> {
    if vm.exec_spans.valid != 1 || vm.exec_spans.has_named == 0 {
        return None;
    }
    let HeapObj::RegExp(re) = vm.heap.get(vm.exec_spans.re_idx) else {
        return None;
    };
    let gp = re.core.groups_plan_cached()?;
    let slot = if by_shape != 0 {
        let want_shape = (packed >> 32) as u32;
        let s = (packed & 0xFFFF_FFFF) as usize;
        if gp.shape != want_shape || s >= gp.cap_indices.len() {
            return None;
        }
        s
    } else {
        let func_id = (packed >> 32) as usize;
        let name_idx = (packed & 0xFFFF_FFFF) as usize;
        let name = vm.func(func_id).string_constants[name_idx].as_str();
        match gp.plan.keys().iter().position(|k| k.as_str() == name) {
            Some(s) => s,
            None => return Some(None),
        }
    };
    for &ci in gp.cap_indices[slot].iter() {
        let base = 2 + 2 * (ci as usize);
        let st = vm.exec_spans.spans[base];
        if st != u32::MAX {
            return Some(Some((st, vm.exec_spans.spans[base + 1])));
        }
    }
    Some(None)
}

/// Pure zero-GC `.length` lookup on a named capture group of `vm.exec_spans`.
/// Returns `i32` length as `u64`, or `SELF_CALL_DEOPT` if unmatched/absent/shape mismatch.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_exec_span_group_len(
    vm: *mut core::ffi::c_void,
    packed: u64,
    by_shape: u32,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    let vm = unsafe { &*(vm as *const Vm) };
    match resolve_exec_span_group(vm, packed, by_shape) {
        Some(Some((st, en))) => (en - st) as u64,
        _ => SELF_CALL_DEOPT,
    }
}

/// Pure zero-GC unary `+` numeric parse on a named capture group of `vm.exec_spans`.
/// Returns NaN-boxed `Value` bits (`Value::int` / `Value::num`), or `SELF_CALL_DEOPT`
/// on shape/valid mismatch.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_exec_span_group_num(
    vm: *mut core::ffi::c_void,
    packed: u64,
    by_shape: u32,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    let vm = unsafe { &*(vm as *const Vm) };
    match resolve_exec_span_group(vm, packed, by_shape) {
        None => SELF_CALL_DEOPT,
        Some(None) => Value::num(f64::NAN).bits(),
        Some(Some((st, en))) => match vm.heap.get(vm.exec_spans.s_idx) {
            HeapObj::Str(js) => {
                ascii_bytes_to_val_fast(&js.as_bytes()[st as usize..en as usize]).bits()
            }
            _ => Value::num(f64::NAN).bits(),
        },
    }
}

/// Cold bail helper: materialize `vm.exec_spans` into its real JS Array.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_materialize_exec_spans(vm: *mut core::ffi::c_void) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.materialize_exec_spans().bits()
}

/// Cold bail helper: materialize `vm.exec_spans` and return its `.groups` object.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_materialize_exec_spans_groups(vm: *mut core::ffi::c_void) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.materialize_exec_spans_groups().bits()
}

/// `IterNext` over `s.matchAll(re)` for a Tier O loop whose body reads the
/// match through `vm.exec_spans` (`hoist::optimize_regexp_exec`): `packed` is
/// `jit_iter_next`'s, `req_masks` `jit_regexp_exec_spans`'. A match leaves
/// the virtual result (`true`, which `store_state_reg` turns into the Array
/// when a frame state names it) in the value register and `false` in the
/// done register; the end writes `true` to the done register alone, as the
/// interpreter's step does. `SELF_CALL_DEOPT` before any effect for anything
/// else: the interpreter runs the step.
///
/// # Safety
/// As [`jit_iter_next`]; the iterator and `next` registers are written.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_matchall_step_spans(
    vm: *mut core::ffi::c_void,
    regs: *mut u64,
    packed: u64,
    req_masks: u64,
) -> u64 {
    #[cfg(feature = "safe-sandbox")]
    {
        let _ = (vm, regs, packed, req_masks);
        crate::codegen::SELF_CALL_DEOPT
    }
    #[cfg(not(feature = "safe-sandbox"))]
    {
        use super::proxy_regexp::RegexpScalarStep;
        let vm = unsafe { &mut *(vm as *mut Vm) };
        let iter_reg = ((packed >> 48) & 0xFFFF) as usize;
        let next_reg = ((packed >> 32) & 0xFFFF) as usize;
        let value_dst = ((packed >> 16) & 0xFFFF) as usize;
        let done_dst = (packed & 0xFFFF) as usize;
        if next_reg == u16::MAX as usize {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let it = Value::from_bits(unsafe { *regs.add(iter_reg) });
        let next_v = Value::from_bits(unsafe { *regs.add(next_reg) });
        if !it.is_heap()
            || !next_v.is_heap()
            || !matches!(
                vm.heap.get(next_v.heap_index()),
                HeapObj::Native(crate::vm::native::ITER_NEXT)
            )
        {
            return crate::codegen::SELF_CALL_DEOPT;
        }
        match vm.regexp_string_iter_step_spans(it.heap_index(), req_masks) {
            RegexpScalarStep::Success => {
                unsafe {
                    *regs.add(value_dst) = Value::TRUE.bits();
                    *regs.add(done_dst) = Value::bool(false).bits();
                }
                iterstats::native_step();
                0
            }
            RegexpScalarStep::Done => {
                unsafe {
                    *regs.add(done_dst) = Value::bool(true).bits();
                }
                iterstats::native_step();
                0
            }
            RegexpScalarStep::Decline => crate::codegen::SELF_CALL_DEOPT,
        }
    }
}

#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_d3_regexp_test(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    input_bits: u64,
    callee_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    d3_regexp_test_inner(vm, recv_bits, input_bits, Some(callee_bits))
}

#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_d3_regexp_test_method(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    input_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    d3_regexp_test_inner(vm, recv_bits, input_bits, None)
}

/// A captured lastIndexOf can prove the answer at its first probe. The
/// exact start must be present, and a bit match proves strict equality
/// only for integers and heap values. Decline before any coercion or getter.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_d3_captured_last_index(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    needle_bits: u64,
    from_bits: u64,
    callee_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    let recv = Value::from_bits(recv_bits);
    let needle = Value::from_bits(needle_bits);
    let from = Value::from_bits(from_bits);
    if !recv.is_heap() || !(needle.is_int() || needle.is_heap()) || !from.is_int() || from.as_int() < 0 {
        return SELF_CALL_DEOPT;
    }
    // SAFETY: the JIT passes the active VM with no conflicting borrow.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = recv.heap_index();
    if idx as usize >= vm.heap.len() || !vm.realm_global_objs.is_empty()
        || vm.array_proto_has_index || vm.proto_of.contains_key(&idx)
        || vm.arr_props.contains_key(&idx) || vm.arguments_objs.contains_key(&idx)
        || vm.array_is_virtual(idx)
        || vm.proto_intrinsic_bits("lastIndexOf", true) != Some(callee_bits)
    {
        return SELF_CALL_DEOPT;
    }
    // A live own element proves this is an array, the start is in bounds,
    // and there is no hole. A miss needs the full backwards search.
    match vm.array_live_element(idx, from.as_int() as usize) {
        Some(item) if item.bits() == needle_bits => from_bits,
        _ => SELF_CALL_DEOPT,
    }
}

/// Zero-allocation, GC-free helper for Tier O D3 captured pure 1-arg builtin
/// methods (`GetProp` + `CallWithThis`): `Map`/`WeakMap.get`,
/// `Map`/`Set`/`WeakMap`/`WeakSet.has`, flat `String` `includes`/`startsWith`/
/// `endsWith`/`indexOf`/`lastIndexOf`, and dense `Array` `includes`/`indexOf`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_d3_captured_pure(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    arg0_bits: u64,
    callee_bits: u64,
    op_packed: u32,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    let recv = Value::from_bits(recv_bits);
    if !recv.is_heap() {
        return SELF_CALL_DEOPT;
    }
    let idx = recv.heap_index();
    let op = op_packed & 0xFF;
    let vm_ref = unsafe { &mut *(vm as *mut Vm) };
    if idx as usize >= vm_ref.heap.len() || !vm_ref.realm_global_objs.is_empty() {
        return SELF_CALL_DEOPT;
    }
    match op {
        captured_op::GET | captured_op::HAS => {
            let kind: u8 = match vm_ref.heap.get(idx) {
                HeapObj::Map { .. } => 4,
                HeapObj::Set(_) => 3,
                HeapObj::WeakMap { .. } => 6,
                HeapObj::WeakSet(_) => 5,
                _ => return SELF_CALL_DEOPT,
            };
            if kind >= 5 {
                let want = match (op, kind) {
                    (captured_op::GET, 6) => crate::vm::native::WM_GET,
                    (captured_op::HAS, 6) => crate::vm::native::WM_HAS,
                    (captured_op::HAS, 5) => crate::vm::native::WS_HAS,
                    _ => return SELF_CALL_DEOPT,
                };
                let callee = Value::from_bits(callee_bits);
                if !callee.is_heap()
                    || callee.heap_index() as usize >= vm_ref.heap.len()
                    || !matches!(vm_ref.heap.get(callee.heap_index()), HeapObj::Native(id) if *id == want)
                {
                    return SELF_CALL_DEOPT;
                }
                return jit_weak_coll(vm, recv_bits, arg0_bits, 0, want);
            }
            let (name, lookup_op) = match (op, kind) {
                (captured_op::GET, 4) => ("get", 0u64),
                (captured_op::HAS, 4) => ("has", 1u64),
                (captured_op::HAS, 3) => ("has", 2u64),
                _ => return SELF_CALL_DEOPT,
            };
            if vm_ref.collection_intrinsic_bits(idx, name, kind) != Some(callee_bits) {
                return SELF_CALL_DEOPT;
            }
            coll_lookup_proven(vm_ref, idx, arg0_bits, lookup_op)
        }
        captured_op::INDEX_OF | captured_op::LANE => {
            let (str_memo, arr_memo) = if op == captured_op::INDEX_OF {
                (2u8, 3u8)
            } else {
                (((op_packed >> 16) & 0xFF) as u8, ((op_packed >> 24) & 0xFF) as u8)
            };
            match vm_ref.heap.get(idx) {
                HeapObj::Str(_) => {
                    let Some(name) = str_lane_name(str_memo) else {
                        return SELF_CALL_DEOPT;
                    };
                    if vm_ref.proto_intrinsic_bits(name, false) != Some(callee_bits) {
                        return SELF_CALL_DEOPT;
                    }
                    let packed = u64::from(str_memo) | (0xffu64 << 16);
                    jit_d3_str_arr_search(vm, recv_bits, arg0_bits, packed)
                }
                HeapObj::Array(_) if matches!(arr_memo, 3 | 4) => {
                    let Some(name) = arr_lane_name(arr_memo) else {
                        return SELF_CALL_DEOPT;
                    };
                    if vm_ref.proto_intrinsic_bits(name, true) != Some(callee_bits) {
                        return SELF_CALL_DEOPT;
                    }
                    let packed = 0xffu64 | (u64::from(arr_memo) << 16);
                    jit_d3_str_arr_search(vm, recv_bits, arg0_bits, packed)
                }
                _ => SELF_CALL_DEOPT,
            }
        }
        _ => SELF_CALL_DEOPT,
    }
}

/// Pure D3 helper for captured `String.prototype.slice` / `substring`
/// (`GetProp` + `CallWithThis` with 1 or 2 args). Never runs GC or user JS;
/// declines via `SELF_CALL_DEOPT` when GC is pending, a partial slice needs
/// UTF-16 indexing, arguments are non-integral, or the callee is overridden.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_d3_captured_str_slice(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    arg0_bits: u64,
    arg1_bits: u64,
    callee_bits: u64,
    mode: u32,
) -> u64 {
    d3_str_slice(vm, recv_bits, arg0_bits, arg1_bits, Some(callee_bits), mode)
}

/// [`jit_d3_captured_str_slice`] for a callee the emitted code has compared
/// with the boot method's bits (the fifth argument is passed and not read).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_d3_str_slice_direct(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    arg0_bits: u64,
    arg1_bits: u64,
    _callee_bits: u64,
    mode: u32,
) -> u64 {
    d3_str_slice(vm, recv_bits, arg0_bits, arg1_bits, None, mode)
}

/// The two above: `callee` is the captured callee still to be proved the
/// intrinsic, or `None` when the caller has.
#[cfg(jit_native)]
#[inline(always)]
fn d3_str_slice(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    arg0_bits: u64,
    arg1_bits: u64,
    callee: Option<u64>,
    mode: u32,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    let r = Value::from_bits(recv_bits);
    if !r.is_heap() {
        return SELF_CALL_DEOPT;
    }
    let idx = r.heap_index();
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if idx as usize >= vm.heap.len()
        || !vm.realm_global_objs.is_empty()
        || vm.heap.gc_requested()
        || vm.gc_stress
    {
        return SELF_CALL_DEOPT;
    }
    if let Some(callee_bits) = callee {
        if !vm.is_boot_str_slice(mode & 1 != 0, callee_bits) {
            return SELF_CALL_DEOPT;
        }
    }
    let Some(bounds) = str_slice_indices(Value::from_bits(arg0_bits), Value::from_bits(arg1_bits)) else {
        return SELF_CALL_DEOPT;
    };
    str_slice_result(vm, idx, bounds, mode & 1 != 0, true)
}

/// [`jit_str_at`] for `charAt`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_char_at(vm: *mut core::ffi::c_void, str_bits: u64, i_bits: u64) -> u64 {
    str_unit_string(vm, str_bits, i_bits, false)
}

#[cfg(jit_native)]
#[inline(always)]
fn str_unit_string(vm: *mut core::ffi::c_void, str_bits: u64, i_bits: u64, at: bool) -> u64 {
    let (sv, iv) = (Value::from_bits(str_bits), Value::from_bits(i_bits));
    if !sv.is_heap() || !iv.is_int() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: exclusive view (the memo may refill); the running code holds no
    // conflicting borrow.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let intrinsic = if at {
        vm.str_at_is_intrinsic()
    } else {
        vm.char_at_is_intrinsic()
    };
    if !intrinsic {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let HeapObj::Str(js) = vm.heap.get(sv.heap_index()) else {
        return crate::codegen::SELF_CALL_DEOPT; // rope/non-string → interpreter
    };
    let len = js.units() as i64;
    let mut i = iv.as_int() as i64;
    if at && i < 0 {
        i += len;
    }
    if i < 0 || i >= len {
        return if at {
            Value::UNDEFINED.bits()
        } else {
            Value::heap(crate::heap::INTERN_EMPTY).bits()
        };
    }
    match js.unit_at(i as usize) {
        Some(u) if u < 128 => Value::heap(u32::from(u)).bits(),
        _ => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Evaluate the exact pure leaf shape
///
/// `tags[i] === 4 && ends[i] - starts[i] === 1 &&
///  source.charCodeAt(starts[i]) === ch`
///
/// in one read-only Win64 crossing. `packed_globals` carries four u16 global
/// slots (tags, ends, starts, source). The planner only emits this helper for an
/// instruction-for-instruction body match and directly-routable globals.
/// Runtime eligibility remains deliberately narrower than JavaScript: present
/// Int elements in ordinary non-overlaid dense Arrays and a flat String. Any
/// receiver/key/value shape that could consult a prototype, accessor, proxy,
/// coercion, or rope returns `SELF_CALL_DEOPT`; the leaf call then runs through
/// its unchanged helper and observes the full program exactly once.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_span_code_unit_pred(
    vm: *mut core::ffi::c_void,
    packed_globals: u64,
    i_bits: u64,
    ch_bits: u64,
) -> u64 {
    #[inline]
    fn dense_present(vm: &Vm<'_>, arr: Value, i: usize) -> Option<Value> {
        if !arr.is_heap() {
            return None;
        }
        let idx = arr.heap_index();
        if vm.arguments_objs.contains_key(&idx) || vm.array_elements_overlaid(idx) {
            return None;
        }
        match vm.heap.get(idx) {
            HeapObj::Array(items) if i < items.len() && !items[i].is_hole() => Some(items[i]),
            _ => None,
        }
    }

    let i = Value::from_bits(i_bits);
    let ch = Value::from_bits(ch_bits);
    if !i.is_int() || i.as_int() < 0 || !ch.is_int() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let i = i.as_int() as usize;
    // SAFETY: exclusive view (the B191 memo may refill); the emitted leaf body
    // holds no conflicting heap borrow and this helper neither allocates nor
    // invokes user code.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // B191: the fused predicate embodies `source.charCodeAt(...)` — serve only
    // while that is still the boot intrinsic.
    if !vm.char_code_at_is_intrinsic() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let vm = &*vm;
    let global = |shift: u32| -> Option<Value> {
        let g = ((packed_globals >> shift) & 0xffff) as usize;
        vm.globals.get(g).copied()
    };

    let Some(tags) = global(0) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    let Some(kind) = dense_present(vm, tags, i) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    if !kind.is_int() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if kind.as_int() != 4 {
        return Value::bool(false).bits();
    }

    let (Some(ends), Some(starts)) = (global(16), global(32)) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    let (Some(end), Some(start)) = (dense_present(vm, ends, i), dense_present(vm, starts, i))
    else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    if !end.is_int() || !start.is_int() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if end.as_int() as i64 - start.as_int() as i64 != 1 {
        return Value::bool(false).bits();
    }

    let Some(source) = global(48) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    if !source.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let unit = match vm.heap.get(source.heap_index()) {
        HeapObj::Str(s) => s.unit_at(start.as_int() as usize),
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    Value::bool(unit.is_some_and(|u| u as i32 == ch.as_int())).bits()
}

/// Adjacent-OR sibling of `jit_span_code_unit_pred`.  `packed_units` carries
/// the two sign-preserving i32 literals from the caller's `LoadInt` ops.  The
/// planner proves the exact `pred(i, a) || pred(i, b)` control shape, so one
/// traversal of the pristine span arrays is sufficient.  As with the singleton
/// helper, every shape that could expose JavaScript behaviour deopts before an
/// observable action and replays the first ordinary call.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_span_code_unit_pair(
    vm: *mut core::ffi::c_void,
    packed_globals: u64,
    i_bits: u64,
    packed_units: u64,
) -> u64 {
    #[inline]
    fn dense_present(vm: &Vm<'_>, arr: Value, i: usize) -> Option<Value> {
        if !arr.is_heap() {
            return None;
        }
        let idx = arr.heap_index();
        if vm.arguments_objs.contains_key(&idx) || vm.array_elements_overlaid(idx) {
            return None;
        }
        match vm.heap.get(idx) {
            HeapObj::Array(items) if i < items.len() && !items[i].is_hole() => Some(items[i]),
            _ => None,
        }
    }

    let i = Value::from_bits(i_bits);
    if !i.is_int() || i.as_int() < 0 {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let i = i.as_int() as usize;
    // SAFETY: read-only view; the helper neither allocates nor invokes user
    // code, and emitted code holds no conflicting heap borrow.
    let vm = unsafe { &*(vm as *const Vm) };
    let global = |shift: u32| -> Option<Value> {
        let g = ((packed_globals >> shift) & 0xffff) as usize;
        vm.globals.get(g).copied()
    };

    let Some(tags) = global(0) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    let Some(kind) = dense_present(vm, tags, i) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    if !kind.is_int() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if kind.as_int() != 4 {
        return Value::bool(false).bits();
    }

    let (Some(ends), Some(starts)) = (global(16), global(32)) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    let (Some(end), Some(start)) = (dense_present(vm, ends, i), dense_present(vm, starts, i))
    else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    if !end.is_int() || !start.is_int() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if end.as_int() as i64 - start.as_int() as i64 != 1 {
        return Value::bool(false).bits();
    }

    let Some(source) = global(48) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    if !source.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let unit = match vm.heap.get(source.heap_index()) {
        HeapObj::Str(s) => s.unit_at(start.as_int() as usize),
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    let first = packed_units as u32 as i32;
    let second = (packed_units >> 32) as u32 as i32;
    Value::bool(unit.is_some_and(|u| {
        let unit = u as i32;
        unit == first || unit == second
    }))
    .bits()
}

/// Guarded field read/append/store. The caller may hold a raw field
/// pointer across this call. Allocation can request a later collection,
/// but we must never collect here, invoke a coercion or update the field.
/// Return SELF_CALL_DEOPT so the original addition can handle any miss.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_field_str_concat(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    let a = Value::from_bits(a_bits);
    let b = Value::from_bits(b_bits);
    if !a.is_heap() || !b.is_heap() {
        return SELF_CALL_DEOPT;
    }
    // SAFETY: the JIT passes the active VM with no conflicting borrow.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if vm.heap.gc_requested() || vm.gc_stress {
        return SELF_CALL_DEOPT;
    }
    match vm.heap.try_concat_field_strings(a.heap_index(), b.heap_index()) {
        Some(idx) => Value::heap(idx).bits(),
        None => SELF_CALL_DEOPT,
    }
}

/// AddStrPure has checked the GC flags, both tags, the left index and
/// the pinned ASCII suffix. No safepoint separates those checks from
/// this call. A failed flat-string mirror check alone cannot prove a rope.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_d3_rope_append(
    vm: *mut core::ffi::c_void,
    left: u32,
    right: u32,
) -> u64 {
    // SAFETY: the caller passes the active VM and holds no conflicting borrow.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    debug_assert!(!vm.heap.gc_requested() && !vm.gc_stress);
    match vm.heap.try_append_ascii_to_rope(left, right) {
        Some(idx) => Value::heap(idx).bits(),
        None => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// `dst = a + b` for the OSR region's `StrConcat` op: the `+` operator (rope
/// concat or numeric add) on two boxed Values, returning the result bits. A
/// throwing coercion (only possible for exotic operands a `StrConcat` hint
/// shouldn't target) returns `SELF_CALL_DEOPT` so the region bails and the
/// interpreter redoes it (raising the throw properly).
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) extern "efiapi" fn jit_d3_str_concat(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
) -> u64 {
    use crate::codegen::SELF_CALL_DEOPT;
    let a = Value::from_bits(a_bits);
    let b = Value::from_bits(b_bits);
    if !a.is_heap() || !b.is_heap() {
        return SELF_CALL_DEOPT;
    }
    // SAFETY: caller passes the active VM pointer and holds no conflicting borrow.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if vm.heap.gc_requested() || vm.gc_stress {
        return SELF_CALL_DEOPT;
    }
    let li = a.heap_index();
    let ri = b.heap_index();
    if let Some(idx) = vm.heap.try_concat_d3_strings(li, ri) {
        return Value::heap(idx).bits();
    }
    if vm.heap.is_str_like(li) && vm.heap.is_str_like(ri) {
        if let (Some(llen), Some(rlen)) = (vm.heap.str_units(li), vm.heap.str_units(ri)) {
            if let Some(total) = llen.checked_add(rlen).filter(|&n| n <= crate::vm::MAX_STRING_UNITS) {
                if total > crate::vm::SMALL_CONCAT_FLAT_UNITS && total <= vm.heap.string_room(0) {
                    return Value::heap(vm.heap.alloc_cons(li, ri, total)).bits();
                }
            }
        }
    }
    SELF_CALL_DEOPT
}

#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_concat(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
) -> u64 {
    let a = Value::from_bits(a_bits);
    let b = Value::from_bits(b_bits);
    // SAFETY: exclusive view to allocate the rope node; the running region holds
    // no conflicting borrow (it touches only the reg file / globals base, and the
    // heap grows in a separate field).
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // The loop's safe point (B117). A compiled loop that builds strings and
    // makes no call has no other: `var x = "k" + i` three million times ran
    // one collection and held 675 MB where Node holds 30, and objects and
    // arrays made in the same loop were collected by their own helpers'
    // polls. Both operands sit in the caller's frame window, which the
    // collector traces, and every call site re-derives its pinned bases and
    // snapshots after this helper, as it must after any allocation or user
    // coercion `add_values` can run.
    vm.maybe_gc();
    if a.is_heap() && b.is_heap() {
        if let Some(idx) = vm.heap.try_concat_flat_wellformed(
            a.heap_index(),
            b.heap_index(),
            crate::vm::SMALL_CONCAT_FLAT_UNITS,
            crate::vm::MAX_STRING_UNITS,
            true,
        ) {
            return Value::heap(idx).bits();
        }
    }
    #[cfg(not(feature = "safe-sandbox"))]
    if b.is_int() && a.is_heap() {
        if let Some(idx) = vm.heap.concat_memo_get(a.heap_index(), b.as_int()) {
            return Value::heap(idx).bits();
        }
    }
    match vm.add_values(a, b) {
        Ok(v) => v.bits(),
        // `add_values` can run user coercion code (an object operand's
        // `valueOf`/`toString`) that has SIDE EFFECTS before it throws. Returning
        // the "redo" sentinel (`SELF_CALL_DEOPT`) would re-execute the whole `+`
        // in the interpreter — running those side effects a SECOND time. Instead
        // materialize the throw into `pending_throw` and return `CALL_THREW`, so
        // the region exits and the interpreter UNWINDS (the throw surfaces once).
        Err(t) => vm.jit_thrown_to_sentinel(t),
    }
}

/// `dst = a + (b + c)` for `AddRightPair` in a MEM region / Tier C.  Delegates
/// to the interpreter's exact shared entry: the bounded flat-ASCII primitive
/// arm allocates one result; every other case executes the inner ordinary Add
/// followed by the outer one.  The fallback may run user ToPrimitive code, so
/// a throw is committed as `CALL_THREW` and must never become a redo deopt.
///
/// Win64 ABI: rcx=vm, rdx=a bits, r8=b bits, r9=c bits.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_add_right_pair(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
    c_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // The loop's safe point; see `jit_concat`. The three operands are in the
    // caller's frame window and both call sites refetch afterwards.
    vm.maybe_gc();
    match vm.add_values_right_pair(
        Value::from_bits(a_bits),
        Value::from_bits(b_bits),
        Value::from_bits(c_bits),
    ) {
        Ok(v) => v.bits(),
        Err(t) => vm.jit_thrown_to_sentinel(t),
    }
}

/// Proven-linear `AddRightPair` sibling selected by the opcode's `in_place`
/// licence.  It shares the interpreter entry and therefore retains the exact
/// fresh-result fallback; a fast hit mutates only the licensed accumulator.
/// The fifth argument is the op's `append_site`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_append_right_pair(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
    c_bits: u64,
    site: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // The loop's safe point; see `jit_concat`.
    vm.maybe_gc();
    match vm.append_right_pair_at(
        Value::from_bits(a_bits),
        Value::from_bits(b_bits),
        Value::from_bits(c_bits),
        site,
    ) {
        Ok(v) => v.bits(),
        Err(t) => vm.jit_thrown_to_sentinel(t),
    }
}

/// Literal `"0" + src` / `"" + src` for `Pad2Concat` in a MEM region or
/// Tier C. The shared VM entry returns the immutable two-digit slot on an Int
/// hit and otherwise performs the exact ordinary `+`. A fallback can execute
/// user coercion code, so a throw is committed as CALL_THREW, never redo-deopt.
///
/// Win64 ABI: rcx=vm, rdx=src bits, r8=zero flag.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_pad2_concat(
    vm: *mut core::ffi::c_void,
    src_bits: u64,
    zero: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    match vm.pad2_concat(Value::from_bits(src_bits), zero != 0) {
        Ok(v) => v.bits(),
        Err(t) => vm.jit_thrown_to_sentinel(t),
    }
}

/// Whole `src < 10 ? "0" + src : "" + src` for `Pad2Conditional`.
/// The bounded Int hit returns a canonical slot; every miss executes the exact
/// relational comparison and selected Add. A miss can run user code and throw,
/// so errors are committed as CALL_THREW and never interpreter-redone.
///
/// Win64 ABI: rcx=vm, rdx=src bits.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_pad2_conditional(
    vm: *mut core::ffi::c_void,
    src_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    match vm.pad2_conditional(Value::from_bits(src_bits)) {
        Ok(v) => v.bits(),
        Err(t) => vm.jit_thrown_to_sentinel(t),
    }
}

/// `dst = a + b` for one `StrConcatChain` link (W11 B124) in a MEM region or a
/// Tier-C body: `Vm::add_values_chain` — the in-place chain append when `a` is
/// the chain's fresh flat-Str accumulator, the full pairwise `+` otherwise.
/// The SAME entry the interpreter arm calls, so results are byte-identical.
///
/// Unlike `jit_str_append` this helper CAN run user code (an object RHS's
/// `valueOf`/`toString`/`@@toPrimitive` via the `add_values` fallback), so a
/// throw must NEVER become the "redo" sentinel (`SELF_CALL_DEOPT`) — the
/// interpreter would re-execute the op and re-run those side effects. Err is
/// materialized into `pending_throw` and returned as `CALL_THREW`, so the
/// region exits and the interpreter UNWINDS (the half-built accumulator is a
/// dead temp register the collector reclaims).
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_concat_chain(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
) -> u64 {
    let a = Value::from_bits(a_bits);
    let b = Value::from_bits(b_bits);
    // SAFETY: exclusive view to mutate/allocate the string; the running region
    // holds no conflicting borrow (reg file / globals base only).
    let vm = unsafe { &mut *(vm as *mut Vm) };
    match vm.add_values_chain(a, b) {
        Ok(v) => v.bits(),
        Err(t) => vm.jit_thrown_to_sentinel(t),
    }
}

/// Re-seat a chain builder into a `cap`-byte buffer at the chain's FIRST link.
/// A no-op at the last link, without a hint, or on a builder already past the
/// estimate. Content-preserving — only the capacity changes — and it allocates
/// on the Rust heap only, never on the VM heap.
#[cfg(jit_native)]
#[inline]
fn chain_reseat(js: &mut crate::heap::JsStr, cap: usize, last: bool) {
    if last || cap == 0 || js.as_bytes().len() >= cap {
        return;
    }
    let mut buf = Vec::with_capacity(cap);
    buf.extend_from_slice(js.as_bytes());
    *js = crate::heap::JsStr::from_wtf8(buf);
    chainstats::reseat();
}

/// Hand back a FINISHED chain string's unused capacity (at the chain's last
/// link). Fires only when the estimate over-reserved on both counts — at
/// least 32 bytes AND at least half the buffer — which bounds the retained
/// amplification by the Vec-doubling ladder the estimate replaced, and leaves
/// a builder that outgrew its estimate (`len * 2 > cap`) untouched. The move
/// mirrors the reseat: a fresh exactly-sized buffer, the same bytes, Rust
/// heap only. One small copy per completed chain, once.
#[cfg(jit_native)]
#[inline]
fn chain_trim(js: &mut crate::heap::JsStr, cap: usize) {
    let len = js.as_bytes().len();
    if len * 2 > cap || cap - len < 32 {
        return;
    }
    let mut buf = Vec::with_capacity(len);
    buf.extend_from_slice(js.as_bytes());
    *js = crate::heap::JsStr::from_wtf8(buf);
    chainstats::trim();
}

/// `dst = a + b` for one `StrConcatChain` link — the single-dispatch fast
/// sibling of `jit_concat_chain` (`ZIPP_NO_CHAIN_FAST=1` restores the
/// sibling). When `a` is the chain's mutable builder (a non-interned flat
/// `Str` — always the fresh, dead result of the previous link, per the
/// emitter's licence on the op) and the leaf is an int or a flat `Str` at a
/// DIFFERENT slot, the append happens here with ONE heap lookup and no
/// take/put `mem::replace` dance. Every other shape falls to the full
/// pairwise `+` (`Vm::add_values`), inheriting ToPrimitive order, the Symbol
/// TypeError and rope asymptotics unchanged — results are value-identical to
/// `Vm::add_values_chain` (the interpreter arm) for every operand pair.
///
/// `cap_hint` (see `chain_capacity_hint`) is a byte-capacity estimate for the
/// finished chain, tagged with `CHAIN_HINT_LAST` at the chain's last link: at
/// the FIRST link the builder is re-seated once into a buffer of that
/// capacity instead of climbing the realloc ladder link by link, and at the
/// LAST link — once the string is finished — `chain_trim` hands back what the
/// estimate over-reserved. Both halves are needed: nothing else in the engine
/// ever shrinks a `JsStr`'s buffer, so without the trim the reseat's slack is
/// retained for the string's whole lifetime (a 26-leaf chain of one-char
/// leaves holding a 256-byte buffer for 25 bytes of content measured at
/// +194 MB of steady-state RSS over 1.2M live strings) — and the allocation
/// counters are blind to it, since the buffer is the JsStr's own Rust `Vec`
/// and `vm.heap.len()` never moves. Content-preserving in both directions — a
/// wrong hint only changes capacity. The reseat sits INSIDE the two in-place
/// arms: a link that falls to the generic tail builds a fresh string, so
/// pre-sizing the old builder there would only have thrown the buffer away.
///
/// CONTRACT (the emitters' same-bits refetch elision rests on it): `a`'s own
/// bits with `a` heap-tagged come back ONLY from the two in-place arms,
/// which allocate nothing on the VM heap and run no user code — so
/// `result == acc && acc is heap` proves the pinned pointers (r13/r14/TA
/// snapshots) are still valid. The generic tail is `add_values`, never
/// `str_append_inplace`: the latter's materialise arm can allocate a
/// temporary heap string and still hand back `a`'s bits, which would break
/// the elision. `add_values` on a heap `a` always produces a fresh index
/// (pinned by `add_values_never_returns_lhs_index` in coerce.rs and the
/// debug_assert below).
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_concat_chain_fast(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
    cap_hint: u64,
) -> u64 {
    let a = Value::from_bits(a_bits);
    let b = Value::from_bits(b_bits);
    // SAFETY: exclusive view to mutate/allocate the string; the running region
    // holds no conflicting borrow (reg file / globals base only).
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // The chain's last link asks for the trim; every other hint is a capacity.
    let last = cap_hint & crate::codegen::CHAIN_HINT_LAST as u64 != 0;
    let cap = (cap_hint & !(crate::codegen::CHAIN_HINT_LAST as u64)) as usize;
    // B212: `!str_frozen` joins the in-place licence — a memo-served
    // accumulator (a frozen chain head) must take the generic fresh-result
    // tail instead of growing the shared buffer.
    if a.is_heap()
        && a.heap_index() > crate::heap::INTERN_PINNED_END
        && !vm.heap.str_frozen(a.heap_index())
    {
        let ai = a.heap_index();
        #[cfg(debug_assertions)]
        let heap_len = vm.heap.len();
        // ── in-place arms ── NO Vm::heap allocation is allowed inside either
        // arm: the builder reference (and, in the str arm, the leaf's raw byte
        // pointer) must not cross a slot-moving collection. The reseat, the
        // trim and the buffer growth are all the JsStr's own Rust Vec — they
        // never touch the VM heap (which is what the debug asserts pin).
        let pool_chain = crate::heap::pool_and_chain_fast_enabled();
        if b.is_int() {
            if pool_chain {
                // Any signed i32 fits in eleven ASCII bytes.
                if vm.heap.reseat_str_buf(ai, cap, last, 11) {
                    chainstats::reseat();
                }
            }
            if let HeapObj::Str(js) = vm.heap.get_mut(ai) {
                if !pool_chain {
                    chain_reseat(js, cap, last);
                }
                let n = b.as_int();
                if (0..=9).contains(&n) {
                    js.push_ascii(b'0' + n as u8);
                } else {
                    let (buf, start) = super::coerce::fmt_i32_buf(n);
                    js.push_wtf8(&buf[start..]);
                }
                if last && !pool_chain {
                    chain_trim(js, cap);
                }
                if last && pool_chain {
                    if vm.heap.trim_str_buf(ai, cap) {
                        chainstats::trim();
                    }
                }
                #[cfg(debug_assertions)]
                debug_assert_eq!(heap_len, vm.heap.len(), "in-place int arm allocated");
                chainstats::fast_int();
                return a_bits;
            }
        } else if b.is_heap() && b.heap_index() != ai {
            if let HeapObj::Str(leaf) = vm.heap.get(b.heap_index()) {
                let extra = leaf.as_bytes().len();
                if pool_chain && vm.heap.reseat_str_buf(ai, cap, last, extra) {
                    chainstats::reseat();
                }
                // The leaf may be inline. Borrow both slots together after
                // reseating so the leaf bytes stay valid throughout the push.
                if let Some((js, vs)) = vm.heap.str_pair_mut(ai, b.heap_index()) {
                    if pool_chain {
                        js.push_known(
                            vs.as_bytes(), vs.units() as u32, vs.is_ascii(),
                            vs.is_wellformed(), vs.has_surrogate(),
                        );
                    } else {
                        chain_reseat(js, cap, last);
                        js.push_wtf8(vs.as_bytes());
                    }
                    if last && !pool_chain {
                        chain_trim(js, cap);
                    }
                    if last && pool_chain && vm.heap.trim_str_buf(ai, cap) {
                        chainstats::trim();
                    }
                    #[cfg(debug_assertions)]
                    debug_assert_eq!(heap_len, vm.heap.len(), "in-place str arm allocated");
                    chainstats::fast_str();
                    return a_bits;
                }
            }
        }
    }
    // When a `StrConcatChain` begins from a small `Cons` (e.g. `str + ch` from
    // `SMALL_CONS_CONCAT`), materialize `a + b` once into a fresh, non-frozen
    // flat builder reserved to `cap`, so every remaining chain link appends in
    // place instead of chaining fresh `Cons` nodes.
    if crate::vm::concat_chain_small_flat_enabled()
        && a.is_heap()
        && a.heap_index() > crate::heap::INTERN_PINNED_END
        && matches!(vm.heap.get(a.heap_index()), HeapObj::Cons { .. })
    {
        let ai = a.heap_index();
        let hint = if last { 0 } else { cap };
        let seeded = if b.is_int() {
            let (buf, start) = super::coerce::fmt_i32_buf(b.as_int());
            vm.heap.alloc_concat_cons_chain_seed(
                ai,
                None,
                &buf[start..],
                hint,
                crate::vm::SMALL_CONCAT_FLAT_UNITS,
            )
        } else if b.is_heap() {
            vm.heap.alloc_concat_cons_chain_seed(
                ai,
                Some(b.heap_index()),
                &[],
                hint,
                crate::vm::SMALL_CONCAT_FLAT_UNITS,
            )
        } else {
            None
        };
        if let Some(idx) = seeded {
            return Value::heap(idx).bits();
        }
    }
    // Appending `""` to an already-string accumulator runs no user code and
    // performs no heap allocation, so returning `a_bits` directly preserves
    // the caller's same-bits refetch elision premise (frozen against mutation).
    if a.is_heap()
        && vm.heap.is_str_like(a.heap_index())
        && b.is_heap()
        && vm.heap.str_units(b.heap_index()) == Some(0)
    {
        if a.heap_index() > crate::heap::INTERN_PINNED_END {
            vm.heap.freeze_shared_str(a.heap_index());
        }
        return a_bits;
    }
    chainstats::fallback();
    // Keep frozen-flat `a + b` chains within `SMALL_CONCAT_FLAT_UNITS` flat
    // (instead of `SMALL_CONS_CONCAT` producing a `Cons` on 1-codepoint
    // suffixes such as `":"`), so downstream links and B253 `suffix_fast`
    // append in place without re-materializing a rope.
    if crate::vm::concat_chain_small_flat_enabled() && a.is_heap() && b.is_heap() {
        let (li, ri) = (a.heap_index(), b.heap_index());
        if let (HeapObj::Str(ls), HeapObj::Str(rs)) = (vm.heap.get(li), vm.heap.get(ri)) {
            let (llen, rlen) = (ls.units(), rs.units());
            let total = llen + rlen;
            if llen > 0 && rlen > 0 && total <= crate::vm::SMALL_CONCAT_FLAT_UNITS {
                let idx = vm.heap.alloc_concat_flat(li, ri, total);
                return Value::heap(idx).bits();
            }
        }
    }
    // The full pairwise `+` — exactly what `add_values_chain` reduces to when
    // its builder check fails. A throw is materialized into `pending_throw`,
    // never redone — see `jit_concat_chain`.
    match vm.add_values(a, b) {
        Ok(v) => {
            debug_assert!(
                v.bits() != a_bits || !a.is_heap(),
                "generic `+` returned a heap accumulator's own bits — the \
                 same-bits refetch elision premise is broken"
            );
            v.bits()
        }
        Err(t) => vm.jit_thrown_to_sentinel(t),
    }
}

/// B253's terminal `frozen B212 head + pinned ASCII suffix` sibling. Emitters
/// select this helper only after proving the immediately following and final
/// chain leaf is an Int. The established helper above stays unchanged for the
/// kill-switch and every non-candidate site, making same-binary ablation price
/// the complete proof/cache lane rather than shared scaffolding.
///
/// A weak hit returns the previously frozen suffix result. A miss delegates to
/// `jit_concat_chain_fast` for the exact pairwise semantics, then publishes its
/// fresh flat result when the size-bounded B212 provenance still qualifies.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_concat_chain_suffix_fast(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
    cap_hint: u64,
) -> u64 {
    #[cfg(test)]
    chainstats::suffix_attempt();

    #[cfg(feature = "safe-sandbox")]
    {
        return jit_concat_chain_fast(vm, a_bits, b_bits, cap_hint);
    }

    #[cfg(not(feature = "safe-sandbox"))]
    {
        let a = Value::from_bits(a_bits);
        let b = Value::from_bits(b_bits);
        let suffix_key = {
            // SAFETY: this borrow ends before delegating through the raw VM
            // pointer to the established helper below.
            let vm = unsafe { &mut *(vm as *mut Vm) };
            let key = if a.is_heap()
                && a.heap_index() > crate::heap::INTERN_PINNED_END
                && vm.heap.str_memo_state(a.heap_index()).1
                && b.is_heap()
                && b.heap_index() < crate::heap::INTERN_EMPTY
            {
                Some((a.heap_index(), b.heap_index()))
            } else {
                None
            };
            if let Some((li, ri)) = key {
                if let Some(idx) = vm.heap.concat_suffix_memo_get(li, ri) {
                    debug_assert_ne!(idx, li, "a non-empty suffix cannot alias its left input");
                    chainstats::suffix_hit();
                    return Value::heap(idx).bits();
                }
            }
            key
        };

        let result_bits = jit_concat_chain_fast(vm, a_bits, b_bits, cap_hint);
        if let Some((li, ri)) = suffix_key {
            let result = Value::from_bits(result_bits);
            if result.is_heap() {
                // SAFETY: the delegated call has returned and no other VM
                // borrow is live.
                let vm = unsafe { &mut *(vm as *mut Vm) };
                vm.heap.concat_suffix_memo_put(li, ri, result.heap_index());
            }
        }
        result_bits
    }
}

/// `dst = a + b` for a compiled `StrAppendInPlace` op, `site` its
/// `append_site`: appends into `a`'s buffer in place when uniquely owned (see
/// `str_append_at`). Deopts
/// (SELF_CALL_DEOPT) when the appended value needs real ToPrimitive — a user
/// `toString`/`valueOf`/`@@toPrimitive`, or a Symbol's TypeError — so the
/// interpreter re-executes the op with full semantics. The purity gate runs
/// BEFORE any mutation, so the re-execution is clean.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_append(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
    site: u64,
) -> u64 {
    let a = Value::from_bits(a_bits);
    let b = Value::from_bits(b_bits);
    // SAFETY: exclusive view to mutate/allocate the string; the running region
    // holds no conflicting borrow (reg file / globals base only).
    let vm = unsafe { &mut *(vm as *mut Vm) };
    match vm.str_append_at(a, b, site) {
        Some(r) => r.bits(),
        None => crate::codegen::SELF_CALL_DEOPT,
    }
}

#[cfg(jit_native)]
/// `ZIPP_ICSTATS=1` — what a native SHAPE-keyed inline-cache way would be worth,
/// measured before one is emitted.
///
/// Every count here is taken inside the miss helper for a site that still HAS
/// its identity probe, so it is one native property access that already paid
/// eight failed 64-byte-strided compares and an `extern "efiapi"` call. Adaptive
/// direct-miss calls are excluded: they paid the helper call but no IC miss.
/// `shape_known` is the subset where `jit_shape_slot`
/// already knew the slot from the receiver's LAYOUT — exactly the accesses an
/// emitted shape way would serve with no call. `shape_new` is a layout this site
/// had not seen (a shape way would have missed too, and filled). `dict` and
/// `not_object` can never be shape-guarded at all.
///
/// Off, one relaxed atomic load per miss, on a path that already made a call.
mod icstats {
    use std::sync::atomic::{AtomicU64, Ordering};

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    static GET_MISS: AtomicU64 = AtomicU64::new(0);
    static GET_SHAPE_KNOWN: AtomicU64 = AtomicU64::new(0);
    static GET_SHAPE_NEW: AtomicU64 = AtomicU64::new(0);
    static GET_DICT: AtomicU64 = AtomicU64::new(0);
    static SET_MISS: AtomicU64 = AtomicU64::new(0);
    static SET_GUARDABLE: AtomicU64 = AtomicU64::new(0);
    static SET_DICT: AtomicU64 = AtomicU64::new(0);
    static GET_ACC_HIT: AtomicU64 = AtomicU64::new(0);
    static SET_ACC_HIT: AtomicU64 = AtomicU64::new(0);

    #[inline]
    pub(super) fn enabled() -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            return false;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        match ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => {
                let v = crate::icstats_enabled() as u8;
                ON.store(v, Ordering::Relaxed);
                v == 1
            }
        }
    }

    /// One `GetProp` miss. `known` means the `(site, shape)` memo already had the
    /// slot; `guardable` means the receiver had a non-DICT shape at all.
    #[inline]
    pub(super) fn get_miss(guardable: bool, known: bool) {
        if !enabled() {
            return;
        }
        GET_MISS.fetch_add(1, Ordering::Relaxed);
        if !guardable {
            GET_DICT.fetch_add(1, Ordering::Relaxed);
        } else if known {
            GET_SHAPE_KNOWN.fetch_add(1, Ordering::Relaxed);
        } else {
            GET_SHAPE_NEW.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One probed `SetProp` miss. This counter only separates guardable
    /// receivers from dictionary ones; the store-side memo is revalidated in
    /// the helper but intentionally does not grow the public stats tuple.
    #[inline]
    pub(super) fn set_miss(guardable: bool) {
        if !enabled() {
            return;
        }
        SET_MISS.fetch_add(1, Ordering::Relaxed);
        if guardable {
            SET_GUARDABLE.fetch_add(1, Ordering::Relaxed);
        } else {
            SET_DICT.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One ACCESSOR-way hit (B114): a probe matched an accessor-tagged way and
    /// dispatched straight to the accessor helper — an access that, pre-B114,
    /// was a permanent native miss (8 failed compares + `jit_get_prop_miss` +
    /// `PROP_VIA_IC` + `jit_get_prop_slow`). Counted in the accessor helpers,
    /// which have already been called — same cost posture as `get_miss`.
    #[inline]
    pub(super) fn acc_hit(is_set: bool) {
        if !enabled() {
            return;
        }
        if is_set {
            SET_ACC_HIT.fetch_add(1, Ordering::Relaxed);
        } else {
            GET_ACC_HIT.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// `(get_miss, get_shape_known, get_shape_new, get_dict, set_miss,
    /// set_guardable, set_dict, get_acc_hit, set_acc_hit)`
    pub fn dump() -> (u64, u64, u64, u64, u64, u64, u64, u64, u64) {
        (
            GET_MISS.load(Ordering::Relaxed),
            GET_SHAPE_KNOWN.load(Ordering::Relaxed),
            GET_SHAPE_NEW.load(Ordering::Relaxed),
            GET_DICT.load(Ordering::Relaxed),
            SET_MISS.load(Ordering::Relaxed),
            SET_GUARDABLE.load(Ordering::Relaxed),
            SET_DICT.load(Ordering::Relaxed),
            GET_ACC_HIT.load(Ordering::Relaxed),
            SET_ACC_HIT.load(Ordering::Relaxed),
        )
    }
}

/// Allocation-free own-data prefix for a compiled `CallMethod` site. The first
/// catch boundary covers ONLY the read-only preflight: a panic there is a pure
/// decline and the unchanged method instruction may replay. Once the existing
/// cross-call machinery begins, the callee can run effects or throw; a Rust
/// panic there is fail-stop and must never be translated into DEOPT/replay.
///
/// ABI: rcx=vm, rdx=caller window, r8=&args[0..argc],
/// r9=(func_id<<32)|ip.
#[cfg(all(test, jit_native))]
#[inline]
fn catch_own_method_preflight<F>(preflight: F) -> Option<(u64, u64, u64)>
where
    F: FnOnce() -> Option<(u64, u64, u64)>,
{
    // This catch helper is intentionally usable only for the read-only
    // preflight result. The effectful cross-call below is outside it and has a
    // distinct fail-stop boundary.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(preflight))
        .ok()
        .flatten()
}

#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_cross_own_method_call(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    args: *const u64,
    packed_fip: u64,
) -> u64 {
    catch_effectful_jit_u64(|| {
        // SAFETY: generated code supplies the live VM. Pointer/window details are
        // validated without dereferencing by the pure preflight itself.
        let vm = unsafe { &mut *(vm as *mut Vm) };
        let Some((packed, callee_bits, recv_bits)) =
            vm.jit_cross_own_method_preflight(caller_base_ptr, args, packed_fip)
        else {
            return crate::codegen::SELF_CALL_DEOPT;
        };
        vm.jit_cross_call_impl::<false>(
            caller_base_ptr,
            args,
            packed,
            callee_bits,
            Some(Value::from_bits(recv_bits)),
        )
    })
}

#[cfg(all(test, jit_native))]
mod own_method_panic_boundary_tests {
    use super::catch_own_method_preflight;

    #[test]
    fn only_pure_preflight_panics_are_translated_to_decline() {
        assert_eq!(
            catch_own_method_preflight(|| Some((7, 11, 13))),
            Some((7, 11, 13))
        );
        assert_eq!(
            catch_own_method_preflight(|| panic!("preflight probe")),
            None
        );
    }
}

/// Native-to-native prefix for a compiled `CallMethod` site. The live method
/// data property is resolved through the interpreter IC and only a Tier-C plain
/// user function is entered directly; every other receiver/property/callee
/// shape returns `SELF_CALL_DEOPT` before effects so the unchanged generic
/// method helper can run.
///
/// ABI: rcx=vm, rdx=caller window, r8=&args[0..argc],
/// r9=(func_id<<32)|ip.
///
/// # Safety
/// The pointers are the pinned live register window and its instruction-declared
/// argument subwindow, supplied by generated code.
/// One way of `Vm::jit_method_memo`: the class method the `CallMethod` at
/// `packed_fip` last resolved (`callee`), with the guards of the cache way
/// that served it (`Vm::ic_class_method_guards`). An empty way's
/// `packed_fip` is `u64::MAX`, which no site packs to.
#[cfg(jit_native)]
#[derive(Clone, Copy)]
pub(crate) struct MethodMemo {
    pub(crate) packed_fip: u64,
    pub(crate) recv_shape: u32,
    pub(crate) class: u32,
    pub(crate) ver: u32,
    pub(crate) epoch: u32,
    pub(crate) callee: u64,
}

#[cfg(jit_native)]
impl Default for MethodMemo {
    fn default() -> Self {
        MethodMemo {
            packed_fip: u64::MAX,
            recv_shape: crate::shape::DICT,
            class: 0,
            ver: 0,
            epoch: 0,
            callee: 0,
        }
    }
}

/// Ways of `Vm::jit_method_memo` (32 bytes each, allocated at the first fill).
#[cfg(jit_native)]
pub(crate) const METHOD_MEMO_WAYS: usize = 512;

/// The way of `Vm::jit_method_memo` that holds the site `packed_fip`.
#[cfg(jit_native)]
#[inline(always)]
pub(crate) fn method_memo_way(packed_fip: u64) -> usize {
    (packed_fip.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 55) as usize & (METHOD_MEMO_WAYS - 1)
}

env_off_switch! {
    /// `ZIPP_NO_METHOD_MEMO=1` resolves every class-method lane lookup through
    /// the interpreter's method cache again (`Vm::jit_method_callee_impl`).
    #[cfg(jit_native)]
    #[inline]
    fn method_memo_enabled() = "ZIPP_NO_METHOD_MEMO"
}

/// Win64 helper for the emitted class-method lane: the callee a `CallMethod`
/// reaches for its receiver, resolved and not called
/// (`Vm::jit_method_callee_impl`). ABI: rcx=vm, rdx=receiver bits,
/// r8=(func_id<<32)|ip. Callee bits, or `SELF_CALL_DEOPT` before any effect.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_method_callee(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    packed_fip: u64,
) -> u64 {
    // SAFETY: exclusive view; the running native code holds no conflicting
    // borrow.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.jit_method_callee_impl(recv_bits, packed_fip)
}

/// Win64 helper for the emitted class-getter lane: the getter a `GetProp`
/// reads for its receiver, resolved and not called
/// (`Vm::jit_getter_callee_impl`). ABI: rcx=vm, rdx=receiver bits,
/// r8=(func_id<<32)|ip. Getter bits, or `SELF_CALL_DEOPT` before any effect.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_getter_callee(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    packed_fip: u64,
) -> u64 {
    // SAFETY: exclusive view; the running native code holds no conflicting
    // borrow.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.jit_getter_callee_impl(recv_bits, packed_fip)
}

#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_cross_method_call(
    vm: *mut core::ffi::c_void,
    caller_base_ptr: *const u64,
    args: *const u64,
    packed_fip: u64,
) -> u64 {
    catch_effectful_jit_u64(|| unsafe {
        let vm = &mut *(vm as *mut Vm);
        vm.jit_cross_method_call_impl(caller_base_ptr, args, packed_fip)
    })
}

#[cfg(jit_native)]
pub use icstats::dump as ic_stats;

#[cfg(jit_native)]
#[inline]
pub(crate) fn icstats_enabled() -> bool {
    icstats::enabled()
}

/// `ZIPP_ICSTATS=1` — B82 call/apply splice counters. `call`/`apply` count the
/// region-call helper serving a `f.call(…)`/`f.apply(…)` TARGET off-frame
/// (`try_fn_call_apply_inline`); `hasown` counts the older guarded
/// `hasOwnProperty.call(array, key)` intrinsic answering without any call
/// machinery (`jit_has_own_call` — the sparse-array phase's shape). Off, one
/// relaxed atomic load on paths that already made a helper call.
/// `ZIPP_ICSTATS=1` — W7 cross-call window-fill counters: `fill_fast` counts
/// callee windows exposed via `set_len` under the high-water mark with only
/// the may-read-before-write registers re-zeroed (the `cross_uninit_mask`
/// lever engaging, including its owned multi-word form); `fill_full` counts
/// full zero-filling `resize`s (new ground, analysis declined,
/// `ZIPP_NO_CROSSCALL2=1`, or wide-only
/// `ZIPP_NO_CROSSCALL_WIDE_MASK=1`). Off, one relaxed atomic load on a path
/// that already made an FFI helper call.
#[cfg(jit_native)]
pub(crate) mod crossstats {
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

    static ON: AtomicU8 = AtomicU8::new(2);
    static FILL_FAST: AtomicU64 = AtomicU64::new(0);
    static FILL_FULL: AtomicU64 = AtomicU64::new(0);

    #[inline]
    fn enabled() -> bool {
        match ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => init(),
        }
    }

    #[cold]
    fn init() -> bool {
        let v = crate::icstats_enabled() as u8;
        ON.store(v, Ordering::Relaxed);
        v == 1
    }

    /// B243: is the ZIPP_ICSTATS latch on? The emitted cross-call lane asks
    /// at COMPILE time and, if so, emits a `lock inc` on the counter below
    /// instead of routing through the helper, so the count stays exact.
    #[inline]
    pub(crate) fn stats_enabled() -> bool {
        enabled()
    }

    /// B243: the fast-fill counter's address for the emitted `lock inc`.
    /// A `static` never moves, so the baked address is permanent.
    pub(crate) fn fill_fast_counter_addr() -> usize {
        &FILL_FAST as *const AtomicU64 as usize
    }

    /// One cross-call callee window served by the W7 fast fill (`set_len` +
    /// mask zeroing) instead of a full `resize`.
    #[inline]
    pub(crate) fn fill_fast() {
        if enabled() {
            FILL_FAST.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One cross-call callee window zero-filled in full.
    #[inline]
    pub(crate) fn fill_full() {
        if enabled() {
            FILL_FULL.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One cross-call DECLINE (`SELF_CALL_DEOPT` out of the preflight),
    /// bucketed by reason index — the crate-root `CROSS_DECLINE_NAMES` is the legend. The
    /// counters answer "why is the native→native lane not engaging" without
    /// a debugger (B189 diagnosis: the reason distribution IS the finding).
    #[inline]
    pub(crate) fn decline(reason: usize) {
        if enabled() {
            DECLINES[reason].fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) const DECL_DEPTH: usize = 0;
    pub(crate) const DECL_CALLEE_KIND: usize = 1;
    pub(crate) const DECL_SP2_GUARD: usize = 2;
    pub(crate) const DECL_NO_ENTRY: usize = 3;
    pub(crate) const DECL_ROUTABLE: usize = 4;
    pub(crate) const DECL_THIS_BIND: usize = 5;
    pub(crate) const DECL_CONTIG: usize = 6;
    pub(crate) const DECL_ACTIVATION: usize = 7;
    const DECLINE_KINDS: usize = 8;
    static DECLINES: [AtomicU64; DECLINE_KINDS] = [const { AtomicU64::new(0) }; DECLINE_KINDS];

    /// `(fast_fills, full_fills)`
    pub fn dump() -> (u64, u64) {
        (
            FILL_FAST.load(Ordering::Relaxed),
            FILL_FULL.load(Ordering::Relaxed),
        )
    }

    /// Per-reason decline counts, indexed like the crate-root `CROSS_DECLINE_NAMES`.
    pub fn dump_declines() -> [u64; DECLINE_KINDS] {
        std::array::from_fn(|i| DECLINES[i].load(Ordering::Relaxed))
    }
}

#[cfg(jit_native)]
pub use crossstats::dump as cross_fill_stats;
#[cfg(jit_native)]
pub use crossstats::dump_declines as cross_decline_stats;

/// `ZIPP_ICSTATS=1` — universal Tier-C activation-root mechanism counter.
/// It proves that a nested Tier-C activation suspended a frame-free caller that
/// has no interpreter Frame of its own. Ordinary top-level cross calls never
/// touch its latch.
#[cfg(jit_native)]
pub(crate) mod activationrootstats {
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

    static ON: AtomicU8 = AtomicU8::new(2);
    static NESTED_FRAME_FREE: AtomicU64 = AtomicU64::new(0);

    /// Asked on every activation a builtin's callback nests under a
    /// frame-free caller: one load and compare inline, the first ask out of
    /// line. As an ordinary `#[inline]` it stayed a call (3% of a `forEach`).
    #[inline(always)]
    fn enabled() -> bool {
        match ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => first_ask(),
        }
    }

    #[cold]
    #[inline(never)]
    fn first_ask() -> bool {
        let on = crate::icstats_enabled() as u8;
        ON.store(on, Ordering::Relaxed);
        on == 1
    }

    #[inline(always)]
    pub(crate) fn nested_under_frame_free() {
        if enabled() {
            NESTED_FRAME_FREE.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// B243: see `crossstats::stats_enabled`.
    #[inline]
    pub(crate) fn stats_enabled() -> bool {
        enabled()
    }

    /// B243: the counter's address for the emitted `lock inc`.
    pub(crate) fn nested_counter_addr() -> usize {
        &NESTED_FRAME_FREE as *const AtomicU64 as usize
    }

    pub fn dump() -> u64 {
        NESTED_FRAME_FREE.load(Ordering::Relaxed)
    }
}

#[cfg(jit_native)]
pub use activationrootstats::dump as tierc_activation_root_stats;

/// `ZIPP_ICSTATS=1` — chain-link fast-helper counters: `fast_int`/`fast_str`
/// count `StrConcatChain` links served by `jit_concat_chain_fast`'s in-place
/// arms (one heap lookup, no VM alloc, no take/put dance); `suffix_hit` counts
/// frozen-prefix links served by B253's weak memo; `fallback` counts links that
/// fell to the full pairwise `+`; `reseat`/`trim` count the capacity-hint buffer
/// moves at a chain's first and last link. Off, one relaxed atomic load on a
/// path that already made an FFI helper call.
#[cfg(jit_native)]
pub(crate) mod chainstats {
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    static FAST_INT: AtomicU64 = AtomicU64::new(0);
    static FAST_STR: AtomicU64 = AtomicU64::new(0);
    #[cfg(test)]
    static SUFFIX_ATTEMPT: AtomicU64 = AtomicU64::new(0);
    static SUFFIX_HIT: AtomicU64 = AtomicU64::new(0);
    static FALLBACK: AtomicU64 = AtomicU64::new(0);
    static RESEAT: AtomicU64 = AtomicU64::new(0);
    static TRIM: AtomicU64 = AtomicU64::new(0);

    #[inline]
    fn enabled() -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            return false;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        match ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => init(),
        }
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[cold]
    fn init() -> bool {
        let v = crate::icstats_enabled() as u8;
        ON.store(v, Ordering::Relaxed);
        v == 1
    }

    /// One chain link served by the in-place int-leaf arm.
    #[inline]
    pub(crate) fn fast_int() {
        if enabled() {
            FAST_INT.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One chain link served by the in-place flat-Str-leaf arm.
    #[inline]
    pub(crate) fn fast_str() {
        if enabled() {
            FAST_STR.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One frozen-prefix + pinned-ASCII link served by B253's weak memo.
    #[inline]
    pub(crate) fn suffix_hit() {
        if enabled() {
            SUFFIX_HIT.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Test-only proof that generated code selected B253's helper. Keeping the
    /// counter out of production avoids charging the candidate merely to test
    /// that its kill switch removes the emitted tag proof and helper route.
    #[cfg(test)]
    #[inline]
    pub(crate) fn suffix_attempt() {
        if enabled() {
            SUFFIX_ATTEMPT.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One chain link that fell to the full pairwise `+`.
    #[inline]
    pub(crate) fn fallback() {
        if enabled() {
            FALLBACK.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One first-link builder re-seated into a capacity-hinted buffer.
    #[inline]
    pub(crate) fn reseat() {
        if enabled() {
            RESEAT.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One finished chain string handed its over-reserved capacity back.
    #[inline]
    pub(crate) fn trim() {
        if enabled() {
            TRIM.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// `(fast_int, fast_str, suffix_attempt, suffix_hit, fallback, reseat, trim)`
    #[cfg(test)]
    pub fn dump() -> (u64, u64, u64, u64, u64, u64, u64) {
        (
            FAST_INT.load(Ordering::Relaxed),
            FAST_STR.load(Ordering::Relaxed),
            SUFFIX_ATTEMPT.load(Ordering::Relaxed),
            SUFFIX_HIT.load(Ordering::Relaxed),
            FALLBACK.load(Ordering::Relaxed),
            RESEAT.load(Ordering::Relaxed),
            TRIM.load(Ordering::Relaxed),
        )
    }
}

pub(crate) mod callstats {
    use std::sync::atomic::{AtomicU64, Ordering};

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    static CALL_HIT: AtomicU64 = AtomicU64::new(0);
    static APPLY_HIT: AtomicU64 = AtomicU64::new(0);
    static HASOWN_HIT: AtomicU64 = AtomicU64::new(0);

    #[inline]
    fn enabled() -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            return false;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        match ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => {
                let v = crate::icstats_enabled() as u8;
                ON.store(v, Ordering::Relaxed);
                v == 1
            }
        }
    }

    /// One off-frame `f.call(…)` / `f.apply(…)` target splice served.
    /// (Counted only from JIT helpers; unused — and zero — without the JIT.)
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn inline_hit(is_apply: bool) {
        if !enabled() {
            return;
        }
        if is_apply {
            APPLY_HIT.fetch_add(1, Ordering::Relaxed);
        } else {
            CALL_HIT.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One `hasOwnProperty.call(array, key)` intrinsic hit.
    /// (Counted only from JIT helpers; unused — and zero — without the JIT.)
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn hasown_hit() {
        if !enabled() {
            return;
        }
        HASOWN_HIT.fetch_add(1, Ordering::Relaxed);
    }

    /// `(call_hits, apply_hits, hasown_intrinsic_hits)`
    pub fn dump() -> (u64, u64, u64) {
        (
            CALL_HIT.load(Ordering::Relaxed),
            APPLY_HIT.load(Ordering::Relaxed),
            HASOWN_HIT.load(Ordering::Relaxed),
        )
    }
}

pub use callstats::dump as call_inline_stats;

/// `ZIPP_ICSTATS=1` engagement census for the guarded dense-Array
/// `CallMethodComputed` region helper. The atomic work is paid only when the
/// diagnostics flag is active; the normal helper path is one cached byte load.
pub(crate) mod computedcallstats {
    use std::sync::atomic::{AtomicU64, Ordering};

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    static SERVED: AtomicU64 = AtomicU64::new(0);
    static DECLINED: AtomicU64 = AtomicU64::new(0);

    #[inline]
    fn enabled() -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            return false;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        match ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => {
                let v = crate::icstats_enabled() as u8;
                ON.store(v, Ordering::Relaxed);
                v == 1
            }
        }
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn observe(served: bool) {
        if !enabled() {
            return;
        }
        if served {
            SERVED.fetch_add(1, Ordering::Relaxed);
        } else {
            DECLINED.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn dump() -> (u64, u64) {
        (
            SERVED.load(Ordering::Relaxed),
            DECLINED.load(Ordering::Relaxed),
        )
    }
}

pub use computedcallstats::dump as computed_call_stats;

/// Without the JIT there are no inline caches, so there is nothing to miss and
/// every counter is zero. Present in every configuration so that the public
/// `zipp_vm::ic_stats` and the CLI's `ZIPP_ICSTATS` reporting do not have to
/// know which tiers this build was compiled with.
#[cfg(not(jit_native))]
pub fn ic_stats() -> (u64, u64, u64, u64, u64, u64, u64, u64, u64) {
    (0, 0, 0, 0, 0, 0, 0, 0, 0)
}

/// Without the JIT there are no cross-call windows to fill (same contract as
/// the `ic_stats` stub above).
#[cfg(not(jit_native))]
pub fn cross_fill_stats() -> (u64, u64) {
    (0, 0)
}

/// Without the JIT there are no cross-call declines either.
#[cfg(not(jit_native))]
pub fn cross_decline_stats() -> [u64; 8] {
    [0; 8]
}

/// Without x86-64 Tier C there are no suspended frame-free activation roots.
#[cfg(not(jit_native))]
pub fn tierc_activation_root_stats() -> u64 {
    0
}

/// Without the x86-64 JIT there is no emitted pinned-Array absent lane.
#[cfg(not(jit_native))]
pub fn hasprop_pin_absent_stats() -> u64 {
    0
}

/// Without the JIT there is no fused computed-write helper to classify.
#[cfg(not(jit_native))]
pub fn concat_set_stats() -> (u64, u64, u64) {
    (0, 0, 0)
}

env_off_switch! {
    /// Whether a JIT property miss may serve an ES-module namespace binding
    /// directly from its live global slot. The escape hatch is intentionally
    /// default-on: setting `ZIPP_NO_JIT_MODULE_NS_GET` restores the interpreter
    /// replay used before this optimization.
    #[cfg(jit_native)]
    #[inline]
    fn jit_module_ns_get_enabled() = "ZIPP_NO_JIT_MODULE_NS_GET"
}

/// Ask the adaptive direct-miss gate after a LIVE shape-memo hit. Building the
/// sibling-site set is a one-shot cold cost: active, metered, below-threshold
/// and capped sites return before allocating it.
#[cfg(jit_native)]
#[inline]
fn jit_direct_miss_gate(vm: &mut Vm, site_idx: u32) -> crate::codegen::DirectMissGate {
    if vm.jit.direct_miss_active(site_idx) {
        return crate::codegen::DirectMissGate::Direct;
    }
    if !vm.jit.direct_miss_gate_ready(site_idx) {
        return crate::codegen::DirectMissGate::Probe;
    }
    // The set is kept with the memo. Building it here per call was meant to
    // be a one-shot cost, but a site the gate keeps declining asks on every
    // miss: with the TypeScript bundle's memo near its cap that rebuild was
    // 70% of the run.
    vm.jit.direct_miss_gate(site_idx, &vm.jit_shape_slot_sites)
}

/// Remember that `site_idx`'s miss on a receiver of layout `shape` resolved
/// to an accessor, once the site's ways thrash (a site that does not keeps
/// its identity accessor ways, which its probe serves without this helper).
#[cfg(jit_native)]
#[inline]
fn jit_acc_route_note(vm: &mut Vm, site_idx: u32, shape: u32) {
    if shape != crate::shape::DICT
        && jit_acc_route_enabled()
        && vm.jit.ic_thrashing(site_idx)
        && vm.jit_acc_route.len() < JIT_SHAPE_SLOT_MAX
    {
        vm.jit_acc_route.insert((site_idx, shape));
    }
}

env_off_switch! {
    /// `ZIPP_NO_ACC_ROUTE=1`: a thrashing accessor site's misses walk the
    /// receiver every time (no `jit_acc_route` memo).
    #[cfg(jit_native)]
    fn jit_acc_route_enabled() = "ZIPP_NO_ACC_ROUTE"
}

env_off_switch! {
    /// Skip the routing hint for a built-in subclass getter.
    #[cfg(jit_native)]
    fn jit_subclass_acc_route_enabled() = "ZIPP_NO_SUBCLASS_ACC_ROUTE"
}

/// Read-only `'static` slot holding `Value::UNDEFINED.bits()`, used as the
/// `vals_ptr` target of identity/chain `IcEntry` ways that cache proved-absent
/// `GetProp` reads (`o.missing === undefined`) without entering `jit_get_prop_miss`.
#[cfg(jit_native)]
static UNDEFINED_BITS_SLOT: u64 = Value::UNDEFINED.bits();

/// Whether `key` is a plain non-exotic property name eligible for writable
/// inline overwrite via `mega_set_prop_stub`.
#[cfg(jit_native)]
#[inline(always)]
pub(crate) fn is_plain_set_key(key: &str) -> bool {
    key != "__proto__"
        && key != "caller"
        && key != "arguments"
        && !is_private_key(key)
        && !key.as_bytes().first().is_some_and(|b| b.is_ascii_digit() || *b == b'-')
}

/// 2-way bucket base index into `Vm::coll_lookup_memo` (2048 buckets × 2 ways = 4096 slots).
#[cfg(jit_native)]
#[inline(always)]
fn coll_lookup_memo_bucket(coll_op: u32, key_a: u64) -> usize {
    let k = (key_a as u32) ^ ((key_a >> 32) as u32);
    let h = coll_op.wrapping_mul(0x9E37_79B1) ^ k.wrapping_mul(0xC2B2_AE35);
    ((h >> 21) as usize & (crate::vm::COLL_LOOKUP_MEMO_BUCKETS - 1)) * 2
}

/// Record a proved `Map.get`/`Map.has`/`Set.has` lookup into the 2-way MRU
/// `Vm::coll_lookup_memo`, guarded by `Heap::version_of(coll_idx)`.
#[cfg(jit_native)]
#[inline]
fn coll_lookup_memo_put(
    vm: &mut Vm,
    coll_idx: u32,
    op: u32,
    key_a: u64,
    key_b: u64,
    ans: u64,
) {
    if vm.coll_lookup_memo.is_empty() {
        vm.coll_lookup_memo = vec![crate::vm::CollLookupMemo::EMPTY; crate::vm::COLL_LOOKUP_MEMO_SLOTS];
        vm.coll_lookup_memo_raw = vm.coll_lookup_memo.as_ptr() as u64;
    }
    let coll_op = (coll_idx << 2) | (op & 3);
    let coll_ver = vm.heap.version_of(coll_idx);
    let entry = crate::vm::CollLookupMemo {
        coll_op,
        coll_ver,
        key_a,
        key_b,
        ans,
    };
    let b = coll_lookup_memo_bucket(coll_op, key_a);
    let e0 = vm.coll_lookup_memo[b];
    // A second-way hit and a miss both move the previous MRU entry down.
    if e0.coll_op != coll_op || e0.key_a != key_a || e0.key_b != key_b {
        vm.coll_lookup_memo[b + 1] = e0;
    }
    vm.coll_lookup_memo[b] = entry;
}

/// Direct-mapped slot index into `Vm::es5_proto_memo` (4096 slots).
#[cfg(jit_native)]
#[inline(always)]
fn es5_proto_memo_slot(first_proto: u32, key_id: u32) -> usize {
    let h = first_proto.wrapping_mul(0x9E37_79B1) ^ key_id.wrapping_mul(0xC2B2_AE35);
    (h >> 20) as usize & (crate::vm::ES5_PROTO_MEMO_SLOTS - 1)
}

/// Probe `Vm::es5_proto_memo` for a proved-absent or inherited DATA property
/// along an ES5 prototype chain starting at `first_proto`.
#[cfg(jit_native)]
#[inline(always)]
fn es5_proto_memo_get(vm: &Vm, first_proto: u32, key_id: u32) -> Option<u64> {
    if vm.es5_proto_memo.is_empty() {
        return None;
    }
    let e = vm.es5_proto_memo[es5_proto_memo_slot(first_proto, key_id)];
    // A getter's entry answers the emitted stub only, which hands the
    // getter to its site to call: there is no value here to return.
    if e.first_proto != first_proto
        || e.key_id != key_id
        || e.chain_epoch != vm.heap.chain_epoch
        || e.getter != 0
    {
        return None;
    }
    if e.slot == u32::MAX {
        return Some(Value::UNDEFINED.bits());
    }
    // SAFETY: every hop from `first_proto` through the holder was marked via
    // `guard_version`, so while `chain_epoch` matches, the holder map has not
    // grown, shrunk, redefined, been re-prototyped, or been swept.
    let v = unsafe { *(e.vals_ptr as *const Value).add(e.slot as usize) };
    (!v.is_uninitialized()).then(|| v.bits())
}

/// The prototype object where a read of `key` on the built-in object `idx`
/// begins: the kind's default one, when the object has no property of its own
/// (none beside its slots, and `key` is none of those) and no [[Prototype]] of
/// its own. `None` for any other receiver.
#[cfg(jit_native)]
#[inline]
fn builtin_default_proto(vm: &Vm, idx: u32, key: &str) -> Option<u32> {
    let proto = match vm.heap.get(idx) {
        HeapObj::Array(_) => {
            if matches!(key, "length" | "raw" | "index" | "input" | "groups" | "indices")
                || key.as_bytes().first().is_none_or(|b| b.is_ascii_digit())
                || (!vm.arguments_objs.is_empty() && vm.arguments_objs.contains_key(&idx))
            {
                return None;
            }
            vm.arr_proto
        }
        HeapObj::Str(_) | HeapObj::Cons { .. } => {
            if key == "length" || key.as_bytes().first().is_none_or(|b| b.is_ascii_digit()) {
                return None;
            }
            vm.str_proto
        }
        // (`size` is an accessor, which the walk would find again each time.)
        HeapObj::Map { .. } if key != "size" => vm.map_proto,
        HeapObj::Set(_) if key != "size" => vm.set_proto,
        HeapObj::WeakMap { .. } => vm.weakmap_proto,
        HeapObj::WeakSet(_) => vm.weakset_proto,
        HeapObj::Date(_) => vm.date_proto,
        HeapObj::Promise { .. } => vm.promise_proto,
        _ => return None,
    };
    (proto != 0
        && !vm.proto_of.has(idx)
        && (vm.arr_props.is_empty() || !vm.arr_props.has(idx))
        && vm.active_realm.is_none()
        && vm.realm_global_objs.is_empty())
    .then_some(proto)
}

/// `key` read from the prototype object `first`, by the rules of
/// `Vm::ic_walk_chain`, and remembered for `es5_proto_memo_get`: a data
/// property or a proved absence. `None` for an accessor or a level that is not
/// an ordinary object.
#[cfg(jit_native)]
#[inline(never)]
fn builtin_proto_read_fill(vm: &mut Vm, first: u32, key: &str, key_id: u32) -> Option<u64> {
    let mut hops = [0u32; 4];
    let mut n = 0usize;
    let mut cur = first;
    let (bits, vals_ptr, slot) = loop {
        // %Array.prototype% is set apart for its `length` alone, which no
        // caller asks for.
        if n == hops.len() || !(vm.ic_obj_ok(cur) || cur == vm.arr_proto) {
            return None;
        }
        let HeapObj::Object(m) = vm.heap.get(cur) else {
            return None;
        };
        if m.is_ctor || m.class.is_some() {
            return None;
        }
        hops[n] = cur;
        n += 1;
        if let Some(i) = m.pos(key) {
            let v = m.val_at(i);
            if m.attr_at(i).accessor || v.is_uninitialized() {
                return None;
            }
            break (v.bits(), m.vals_ptr_raw() as u64, i as u32);
        }
        cur = match vm.proto_of.get_copied(cur) {
            Some(p) if p.is_heap() => p.heap_index(),
            None if vm.obj_proto != 0 && cur != vm.obj_proto => vm.obj_proto,
            _ => break (Value::UNDEFINED.bits(), 0, u32::MAX),
        };
    };
    if key_id != 0 {
        es5_proto_memo_put(vm, first, key_id, &hops[..n], vals_ptr, slot);
    }
    Some(bits)
}

/// Guard every prototype hop in `chain_hops` and store the resolved ES5
/// prototype-chain lookup (`slot == u32::MAX` for proved absence, else live
/// holder `vals_ptr` + `slot`) into `Vm::es5_proto_memo`.
#[cfg(jit_native)]
#[inline]
pub(crate) fn es5_proto_memo_put(
    vm: &mut Vm,
    first_proto: u32,
    key_id: u32,
    chain_hops: &[u32],
    vals_ptr: u64,
    slot: u32,
) {
    es5_proto_memo_put_kind(vm, first_proto, key_id, chain_hops, vals_ptr, slot, false);
}

/// [`es5_proto_memo_put`] for an accessor found on the chain: the holder's
/// slot holds its getter, and the entry says so (`Es5ProtoMemo::getter`).
///
/// A getter on a prototype object (`Object.defineProperty(P.prototype, ...)`,
/// what a class compiled to ES5 and every pre-class library has) was cached
/// by the reading site per receiver OBJECT. A site that reads it from a new
/// object each time (`node.tagName` over a DOM) missed every way, called the
/// miss helper, walked the chain, was sent to the slow helper, looked the
/// getter up again in the interpreter's cache and called it from there. The
/// megamorphic stub now finds the getter by the receiver's shape and its
/// first prototype, and the site calls it natively, as it calls a class's.
#[cfg(jit_native)]
#[inline]
pub(crate) fn es5_proto_memo_put_getter(
    vm: &mut Vm,
    first_proto: u32,
    key_id: u32,
    chain_hops: &[u32],
    vals_ptr: u64,
    slot: u32,
) {
    es5_proto_memo_put_kind(vm, first_proto, key_id, chain_hops, vals_ptr, slot, true);
}

#[cfg(jit_native)]
#[inline]
fn es5_proto_memo_put_kind(
    vm: &mut Vm,
    first_proto: u32,
    key_id: u32,
    chain_hops: &[u32],
    vals_ptr: u64,
    slot: u32,
    getter: bool,
) {
    if chain_hops.is_empty() {
        return;
    }
    for &h in chain_hops {
        vm.heap.guard_version(h);
    }
    if vm.es5_proto_memo.is_empty() {
        vm.es5_proto_memo = vec![crate::vm::Es5ProtoMemo::EMPTY; crate::vm::ES5_PROTO_MEMO_SLOTS];
        vm.es5_proto_memo_raw = vm.es5_proto_memo.as_ptr() as u64;
    }
    let idx = es5_proto_memo_slot(first_proto, key_id);
    if vm.es5_proto_memo[idx].first_proto == u32::MAX {
        vm.es5_proto_memo_occupied.push(idx as u16);
    }
    vm.es5_proto_memo[idx] = crate::vm::Es5ProtoMemo {
        first_proto,
        key_id,
        chain_epoch: vm.heap.chain_epoch,
        slot,
        vals_ptr,
        getter: u64::from(getter),
    };
}

/// Direct-mapped slot index into `Vm::dict_prop_memo` (1024 compact / 4096 legacy).
#[cfg(jit_native)]
#[inline(always)]
fn dict_prop_memo_slot(idx: u32, key_id: u32) -> usize {
    let h = idx.wrapping_mul(0x9E37_79B1) ^ key_id.wrapping_mul(0xC2B2_AE35);
    if crate::vm::mega_memo_compact_enabled() {
        (h >> 22) as usize & (crate::vm::DICT_PROP_MEMO_SLOTS_COMPACT - 1)
    } else {
        (h >> 20) as usize & (crate::vm::DICT_PROP_MEMO_SLOTS - 1)
    }
}

/// Probe `Vm::dict_prop_memo` for an own DATA property on dictionary-mode
/// object `idx`, guarded by `Heap::version_of(idx)`.
#[cfg(jit_native)]
#[inline(always)]
fn dict_prop_memo_get(vm: &Vm, idx: u32, key_id: u32) -> Option<u64> {
    if vm.dict_prop_memo.is_empty() {
        return None;
    }
    let e = vm.dict_prop_memo[dict_prop_memo_slot(idx, key_id)];
    if e.idx != idx
        || e.key_id != key_id
        || (e.slot as i32) < 0
        || e.ver != vm.heap.version_of(idx)
    {
        return None;
    }
    // SAFETY: `version_of(idx) == e.ver` proves `idx` is the same dictionary
    // `HeapObj::Object` whose `ObjMap` has not grown, shrunk, redefined, been
    // freed, or had its `vals` buffer reallocated since `dict_prop_memo_put`.
    let v = unsafe { *(e.vals_ptr as *const Value).add(e.slot as usize) };
    (!v.is_uninitialized()).then(|| v.bits())
}

/// Store an own DATA slot of a verified dictionary-mode object (`ic_obj_ok`,
/// `!class_proto`, non-accessor) into `Vm::dict_prop_memo`.
#[cfg(jit_native)]
#[inline]
pub(crate) fn dict_prop_memo_put(
    vm: &mut Vm,
    idx: u32,
    key_id: u32,
    ver: u32,
    vals_ptr: u64,
    slot: u32,
    writable: bool,
) {
    if vm.dict_prop_memo.is_empty() {
        let slots = if crate::vm::mega_memo_compact_enabled() {
            crate::vm::DICT_PROP_MEMO_SLOTS_COMPACT
        } else {
            crate::vm::DICT_PROP_MEMO_SLOTS
        };
        vm.dict_prop_memo = vec![crate::vm::DictPropMemo::EMPTY; slots];
        vm.dict_prop_memo_raw = vm.dict_prop_memo.as_ptr() as u64;
    }
    let s = dict_prop_memo_slot(idx, key_id);
    vm.dict_prop_memo[s] = crate::vm::DictPropMemo {
        idx,
        key_id,
        ver,
        slot,
        vals_ptr,
        writable: u64::from(writable),
    };
}

/// 2-way bucket base index into `Vm::shape_prop_memo` (2048 compact / 8192 legacy buckets).
#[cfg(jit_native)]
#[inline(always)]
fn shape_prop_memo_bucket(shape: u32, key_id: u32) -> usize {
    // Match the native read and write probes. Mix the key while the
    // receiver shape is loading, then use the low bits of sequential shapes.
    let buckets = if crate::vm::mega_memo_compact_enabled() {
        crate::vm::SHAPE_PROP_MEMO_BUCKETS_COMPACT
    } else {
        crate::vm::SHAPE_PROP_MEMO_BUCKETS
    };
    let key = key_id.wrapping_mul(0xC2B2_AE35) >> (32 - buckets.ilog2());
    ((key ^ shape) as usize & (buckets - 1)) * 2
}

/// Record a canonical megamorphic `(shape, key_id) -> (slot, writable)` entry
/// into its 2-way MRU bucket for inline x86-64 `mega_get_prop_stub` /
/// `mega_set_prop_stub` hits (own data slot, `SHAPE_PROP_ABSENT`,
/// `SHAPE_PROP_ES5_PROTO`, or `SHAPE_PROP_CLASS_MISS`).
#[cfg(jit_native)]
#[inline]
fn shape_prop_memo_put(vm: &mut Vm, shape: u32, key_id: u32, slot: u32, writable: bool) {
    if shape == crate::shape::DICT {
        return;
    }
    if vm.shape_prop_memo.is_empty() {
        let slots = if crate::vm::mega_memo_compact_enabled() {
            crate::vm::SHAPE_PROP_MEMO_SLOTS_COMPACT
        } else {
            crate::vm::SHAPE_PROP_MEMO_SLOTS
        };
        vm.shape_prop_memo = vec![crate::vm::ShapePropMemo::EMPTY; slots];
        vm.shape_prop_memo_raw = vm.shape_prop_memo.as_ptr() as u64;
    }
    let entry = crate::vm::ShapePropMemo {
        shape,
        key_id,
        slot,
        writable: u32::from(writable && slot < crate::vm::SHAPE_PROP_ABSENT),
    };
    let b = shape_prop_memo_bucket(shape, key_id);
    let e0 = vm.shape_prop_memo[b];
    if e0.shape == shape && e0.key_id == key_id {
        vm.shape_prop_memo[b] = entry;
        return;
    }
    // MRU shift: promote/insert into way 0, preserving previous way 0 in way 1.
    vm.shape_prop_memo[b] = entry;
    vm.shape_prop_memo[b + 1] = e0;
}

/// Probe `Vm::shape_prop_memo` (2-way) to check whether `(shape, key_id)` is
/// known to be `SHAPE_PROP_CLASS_MISS` (receiver's own shape does not own key).
#[cfg(jit_native)]
#[inline(always)]
pub(crate) fn shape_prop_memo_is_class_miss(vm: &Vm, shape: u32, key_id: u32) -> bool {
    if shape == crate::shape::DICT || vm.shape_prop_memo.is_empty() {
        return false;
    }
    let b = shape_prop_memo_bucket(shape, key_id);
    let e0 = vm.shape_prop_memo[b];
    if e0.shape == shape && e0.key_id == key_id {
        return e0.slot == crate::vm::SHAPE_PROP_CLASS_MISS;
    }
    let e1 = vm.shape_prop_memo[b + 1];
    e1.shape == shape && e1.key_id == key_id && e1.slot == crate::vm::SHAPE_PROP_CLASS_MISS
}

/// Sentinel stored in `ClassPropMemo::check_chain` for cached `Walked::ClassGetter`
/// entries (`0` = method, `1` = absent with chain_epoch check, `2` = getter fn).
#[cfg(jit_native)]
pub(crate) const CLASS_PROP_GETTER: u32 = 2;

/// 2-way bucket base index into `Vm::class_prop_memo` (1024 compact / 4096 legacy buckets).
#[cfg(jit_native)]
#[inline(always)]
fn class_prop_memo_bucket(class_id: u32, key_id: u32) -> usize {
    let h = class_id.wrapping_mul(0x9E37_79B1) ^ key_id.wrapping_mul(0xC2B2_AE35);
    if crate::vm::class_memo_compact_enabled() {
        ((h >> 22) as usize & (crate::vm::CLASS_PROP_MEMO_BUCKETS_COMPACT - 1)) * 2
    } else {
        ((h >> 20) as usize & (crate::vm::CLASS_PROP_MEMO_BUCKETS - 1)) * 2
    }
}

/// Probe `Vm::class_prop_memo` (2-way) for a class method or proved-absent property
/// keyed by `(class_id, key_id)`.
#[cfg(jit_native)]
#[inline(always)]
fn class_prop_memo_get(vm: &Vm, class_id: u32, key_id: u32) -> Option<u64> {
    if vm.class_prop_memo.is_empty() {
        return None;
    }
    let b = class_prop_memo_bucket(class_id, key_id);
    for off in 0..2 {
        let e = vm.class_prop_memo[b + off];
        if e.class_id == class_id
            && e.key_id == key_id
            && e.check_chain < CLASS_PROP_GETTER
            && e.class_epoch == vm.class_proto_epoch
            && e.class_ver == vm.heap.version_of(class_id)
            && (e.check_chain == 0 || e.chain_epoch == vm.heap.chain_epoch)
        {
            return Some(e.value_bits);
        }
    }
    None
}

/// Probe `Vm::class_prop_memo` (2-way) for a cached `Walked::ClassGetter` keyed by
/// `(class_id, key_id)`.
#[cfg(jit_native)]
#[inline(always)]
pub(crate) fn class_prop_memo_get_getter(vm: &Vm, class_id: u32, key_id: u32) -> Option<u64> {
    if vm.class_prop_memo.is_empty() {
        return None;
    }
    let b = class_prop_memo_bucket(class_id, key_id);
    for off in 0..2 {
        let e = vm.class_prop_memo[b + off];
        if e.class_id == class_id
            && e.key_id == key_id
            && e.check_chain == CLASS_PROP_GETTER
            && e.class_epoch == vm.class_proto_epoch
            && e.class_ver == vm.heap.version_of(class_id)
            && (e.chain_epoch == 0 || e.chain_epoch == vm.heap.chain_epoch)
        {
            return Some(e.value_bits);
        }
    }
    None
}

/// Insert `entry` into the 2-way MRU bucket for `(class_id, key_id)`.
#[cfg(jit_native)]
#[inline(always)]
fn class_prop_memo_insert(vm: &mut Vm, entry: crate::vm::ClassPropMemo) {
    if vm.class_prop_memo.is_empty() {
        let slots = if crate::vm::class_memo_compact_enabled() {
            crate::vm::CLASS_PROP_MEMO_SLOTS_COMPACT
        } else {
            crate::vm::CLASS_PROP_MEMO_SLOTS
        };
        vm.class_prop_memo = vec![crate::vm::ClassPropMemo::EMPTY; slots];
        vm.class_prop_memo_raw = vm.class_prop_memo.as_ptr() as u64;
    }
    let b = class_prop_memo_bucket(entry.class_id, entry.key_id);
    let e0 = vm.class_prop_memo[b];
    if e0.class_id == entry.class_id && e0.key_id == entry.key_id {
        vm.class_prop_memo[b] = entry;
        return;
    }
    vm.class_prop_memo[b] = entry;
    vm.class_prop_memo[b + 1] = e0;
}

/// Record a canonical `(class_id, key_id) -> getter_bits` entry into
/// `Vm::class_prop_memo` (with `check_chain == CLASS_PROP_GETTER`), and mark
/// `(recv_shape, key_id)` as `SHAPE_PROP_CLASS_MISS` in `shape_prop_memo`.
/// When `hops` is non-empty (getter resolved on a `proto_dirty` live prototype
/// chain), every hop is marked with `guard_version` and `chain_epoch` is stored.
#[cfg(jit_native)]
#[inline]
pub(crate) fn class_prop_memo_put_getter_hops(
    vm: &mut Vm,
    recv_shape: u32,
    class_id: u32,
    key_id: u32,
    hops: &[(u32, u32)],
    getter_bits: u64,
) {
    if key_id == 0 || recv_shape == crate::shape::DICT {
        return;
    }
    for &(h, _) in hops {
        vm.heap.guard_version(h);
    }
    let entry = crate::vm::ClassPropMemo {
        class_id,
        key_id,
        class_ver: vm.heap.version_of(class_id),
        chain_epoch: if hops.is_empty() { 0 } else { vm.heap.chain_epoch },
        class_epoch: vm.class_proto_epoch,
        check_chain: CLASS_PROP_GETTER,
        value_bits: getter_bits,
    };
    class_prop_memo_insert(vm, entry);
    shape_prop_memo_put(
        vm,
        recv_shape,
        key_id,
        crate::vm::SHAPE_PROP_CLASS_MISS,
        false,
    );
}

#[cfg(jit_native)]
#[inline]
pub(crate) fn class_prop_memo_put_getter(
    vm: &mut Vm,
    recv_shape: u32,
    class_id: u32,
    key_id: u32,
    getter_bits: u64,
) {
    class_prop_memo_put_getter_hops(vm, recv_shape, class_id, key_id, &[], getter_bits);
}

/// Record a canonical `(class_id, key_id) -> value_bits` entry into
/// `Vm::class_prop_memo` (guarding every prototype hop in `hops` for `ClassMiss`).
#[cfg(jit_native)]
#[inline]
fn class_prop_memo_put(
    vm: &mut Vm,
    class_id: u32,
    key_id: u32,
    hops: &[(u32, u32)],
    value_bits: u64,
) {
    let check_chain = u32::from(!hops.is_empty());
    for &(h, _) in hops {
        vm.heap.guard_version(h);
    }
    let entry = crate::vm::ClassPropMemo {
        class_id,
        key_id,
        class_ver: vm.heap.version_of(class_id),
        chain_epoch: if check_chain != 0 { vm.heap.chain_epoch } else { 0 },
        class_epoch: vm.class_proto_epoch,
        check_chain,
        value_bits,
    };
    class_prop_memo_insert(vm, entry);
}

/// Whether the megamorphic memos already answer `recv.<name>` for a method
/// call, read as the emitted probe reads them (`mega_prop_full`): the
/// receiver's mirror shape and key in `shape_prop_memo` with an own slot, or
/// with the sentinel that hands over to a live `class_prop_memo` or
/// `es5_proto_memo` entry; a dictionary receiver's live `dict_prop_memo`
/// entry. Then [`warm_mega_method_memo`] has nothing to add.
///
/// The method cross-call helper warmed on every call: a full walk for the
/// name (`class_member_lookup` for a class method) and two memo writes, to
/// store what was stored the call before. A method the emitted lanes do not
/// take (`acc.add(v)`, whose name gives the site a built-in's lane) paid it
/// each time: half of a 40 ns call.
#[cfg(jit_native)]
#[inline]
pub(crate) fn mega_method_memo_is_warm(vm: &mut Vm, recv: Value, func_id: u32, name: u32) -> bool {
    if !recv.is_heap() {
        return false;
    }
    let idx = recv.heap_index();
    let mir = vm.heap.hot_mirror_of(idx);
    if (mir.fid & 0x8000_0000) == 0 {
        return false;
    }
    let key_id = vm.prop_key_id(func_id, name);
    if key_id == 0 {
        return false;
    }
    if mir.shape == crate::shape::DICT {
        return dict_prop_memo_get(vm, idx, key_id).is_some();
    }
    if vm.shape_prop_memo.is_empty() {
        return false;
    }
    let b = shape_prop_memo_bucket(mir.shape, key_id);
    let (e0, e1) = (vm.shape_prop_memo[b], vm.shape_prop_memo[b + 1]);
    let slot = if e0.shape == mir.shape && e0.key_id == key_id {
        e0.slot
    } else if e1.shape == mir.shape && e1.key_id == key_id {
        e1.slot
    } else {
        return false;
    };
    match slot {
        s if s < crate::vm::SHAPE_PROP_ABSENT => true,
        crate::vm::SHAPE_PROP_CLASS_MISS => {
            mir.fid != crate::heap::FID_MIRROR_NONE
                && class_prop_memo_get(vm, mir.fid & 0x7FFF_FFFF, key_id).is_some()
        }
        crate::vm::SHAPE_PROP_ES5_PROTO => vm
            .proto_of
            .get(&idx)
            .filter(|p| p.is_heap())
            .is_some_and(|p| es5_proto_memo_get(vm, p.heap_index(), key_id).is_some()),
        _ => false,
    }
}

/// Populate the canonical x86-64 megamorphic property memos (`shape_prop_memo`,
/// `class_prop_memo`, `es5_proto_memo`, `dict_prop_memo`) for a `CallMethod`
/// receiver/key so subsequent polymorphic/megamorphic method calls resolve
/// inline via `mega_prop_full(r8d = -1)` + `cross3_dyn_stub` without Rust FFI.
/// Returns `Some(callee)` when resolved to a plain user `Func`/`Closure`.
#[cfg(jit_native)]
#[inline]
pub(crate) fn warm_mega_method_memo(
    vm: &mut Vm,
    recv: Value,
    func_id: u32,
    name: u32,
    key: &str,
) -> Option<Value> {
    if !recv.is_heap()
        || vm.deferred_ns_nonempty != 0
        || is_private_key(key)
        || matches!(
            key,
            "call"
                | "apply"
                | "bind"
                | "hasOwnProperty"
                | "propertyIsEnumerable"
                | "isPrototypeOf"
        )
    {
        return None;
    }
    let idx = recv.heap_index();
    // A function or a class (`_.map(xs)`, `Shape.of(p)`, `this.make()` in a
    // static method): its own members answer by its version, as a read's do
    // (`mega_get_prop_by_key`); a parent's are found again each time.
    if vm.heap.hot_mirror_of(idx).fid < crate::heap::FID_MIRROR_FUNC_MAX
        || matches!(vm.heap.get(idx), HeapObj::Class(_))
    {
        let (bits, vals_ptr, slot, n_hops, _) = vm.callable_or_class_ic_read(idx, key)?;
        let v = Value::from_bits(bits);
        vm.ic_plain_fn(v)?;
        let key_id = vm.prop_key_id(func_id, name);
        if n_hops == 0 && key_id != 0 {
            let mir = vm.heap.hot_mirror_of(idx);
            if mir.shape == crate::shape::DICT
                && (crate::heap::fid_mirror_plain(mir.fid) || mir.fid < crate::heap::FID_MIRROR_FUNC_MAX)
            {
                let ver = vm.heap.version_of(idx);
                dict_prop_memo_put(vm, idx, key_id, ver, vals_ptr, slot, false);
            }
        }
        return Some(v);
    }
    if !vm.ic_obj_ok(idx) {
        return None;
    }
    let mir = vm.heap.hot_mirror_of(idx);
    if (mir.fid & 0x8000_0000) == 0 {
        return None;
    }
    let key_id = vm.prop_key_id(func_id, name);
    if key_id == 0 {
        return None;
    }
    let recv_shape = match vm.heap.get(idx) {
        HeapObj::Object(m) => m.shape(),
        _ => return None,
    };
    match vm.ic_walk(recv, key) {
        crate::vm::ic::Walked::OwnData { slot } => {
            let (_, m) = vm.ic_recv_map(recv)?;
            let v = m.val_at(slot);
            vm.ic_plain_fn(v)?;
            let w = m.attr_at(slot).writable;
            if recv_shape != crate::shape::DICT {
                shape_prop_memo_put(vm, recv_shape, key_id, slot as u32, w);
            } else {
                let ver = vm.heap.version_of(idx);
                let vals_ptr = m.vals_ptr_raw() as u64;
                dict_prop_memo_put(vm, idx, key_id, ver, vals_ptr, slot as u32, w);
            }
            Some(v)
        }
        crate::vm::ic::Walked::ClassMethod { class, callee } => {
            vm.ic_plain_fn(callee)?;
            if (mir.fid & 0x7FFF_FFFF) == class {
                class_prop_memo_put(vm, class, key_id, &[], callee.bits());
                if recv_shape != crate::shape::DICT {
                    shape_prop_memo_put(
                        vm,
                        recv_shape,
                        key_id,
                        crate::vm::SHAPE_PROP_CLASS_MISS,
                        false,
                    );
                } else {
                    let ver = vm.heap.version_of(idx);
                    dict_prop_memo_put(
                        vm,
                        idx,
                        key_id,
                        ver,
                        0,
                        crate::vm::SHAPE_PROP_CLASS_MISS,
                        false,
                    );
                }
            }
            Some(callee)
        }
        crate::vm::ic::Walked::ChainData { hops, slot, .. } => {
            let n = hops.1 as usize;
            if n == 0 {
                return None;
            }
            let first_proto = hops.0[0].0;
            let holder = hops.0[n - 1].0;
            let (v, vals_ptr) = match vm.heap.get(holder) {
                HeapObj::Object(hm) => (hm.val_at(slot as usize), hm.vals_ptr_raw() as u64),
                _ => return None,
            };
            vm.ic_plain_fn(v)?;
            let first_proto_custom = vm
                .proto_of
                .get(&idx)
                .is_some_and(|pv| pv.is_heap() && pv.heap_index() == first_proto);
            if first_proto_custom
                && vm.realm_global_objs.is_empty()
                && mir.fid == crate::heap::FID_MIRROR_NONE
            {
                let mut chain_hops = [0u32; 8];
                for i in 0..n {
                    chain_hops[i] = hops.0[i].0;
                }
                es5_proto_memo_put(vm, first_proto, key_id, &chain_hops[..n], vals_ptr, slot);
                if recv_shape != crate::shape::DICT {
                    shape_prop_memo_put(
                        vm,
                        recv_shape,
                        key_id,
                        crate::vm::SHAPE_PROP_ES5_PROTO,
                        false,
                    );
                } else {
                    let ver = vm.heap.version_of(idx);
                    dict_prop_memo_put(
                        vm,
                        idx,
                        key_id,
                        ver,
                        0,
                        crate::vm::SHAPE_PROP_ES5_PROTO,
                        false,
                    );
                }
            }
            Some(v)
        }
        #[cfg(not(feature = "safe-sandbox"))]
        crate::vm::ic::Walked::ChainDeepData {
            first_hop,
            holder,
            slot,
            ..
        } => {
            let first_proto = first_hop;
            let (v, vals_ptr) = match vm.heap.get(holder) {
                HeapObj::Object(hm) => (hm.val_at(slot as usize), hm.vals_ptr_raw() as u64),
                _ => return None,
            };
            vm.ic_plain_fn(v)?;
            let first_proto_custom = vm
                .proto_of
                .get(&idx)
                .is_some_and(|pv| pv.is_heap() && pv.heap_index() == first_proto);
            if first_proto_custom
                && vm.realm_global_objs.is_empty()
                && mir.fid == crate::heap::FID_MIRROR_NONE
            {
                let mut chain_hops = Vec::with_capacity(12);
                let mut cur = first_proto;
                let mut found = false;
                for _ in 0..64 {
                    chain_hops.push(cur);
                    if cur == holder {
                        found = true;
                        break;
                    }
                    if let Some(nv) = vm.proto_of.get(&cur) {
                        if nv.is_heap() {
                            cur = nv.heap_index();
                            continue;
                        }
                    }
                    break;
                }
                if found {
                    es5_proto_memo_put(vm, first_proto, key_id, &chain_hops, vals_ptr, slot);
                    if recv_shape != crate::shape::DICT {
                        shape_prop_memo_put(
                            vm,
                            recv_shape,
                            key_id,
                            crate::vm::SHAPE_PROP_ES5_PROTO,
                            false,
                        );
                    } else {
                        let ver = vm.heap.version_of(idx);
                        dict_prop_memo_put(
                            vm,
                            idx,
                            key_id,
                            ver,
                            0,
                            crate::vm::SHAPE_PROP_ES5_PROTO,
                            false,
                        );
                    }
                }
            }
            Some(v)
        }
        _ => None,
    }
}

/// Pure, non-allocating megamorphic `GetProp` cold fallback for inlined Tier O
/// callees (`Op::InlineMegaGetProp`, `PropSlow::InlineMega`).
///
/// Resolves ordinary own-data, class-method, class-miss, ES5 prototype-chain
/// data, and proved-absent reads via `Vm::ic_walk` while warming the canonical
/// megamorphic memos (`shape_prop_memo`, `class_prop_memo`, `es5_proto_memo`,
/// `dict_prop_memo`) so subsequent accesses hit inline in `mega_prop_full` with
/// zero FFI. Returns `SELF_CALL_DEOPT` on getters, Proxies, private keys,
/// deferred namespaces, or non-heap receivers so the caller deopts cleanly to
/// `call_fs` without executing any user code or mutating JS state.
#[cfg(jit_native)]
/// Harvest an observed `(shape, slot)` pair on a Tier O `GetPropShape` /
/// `GetPropPoly` / `InlineMegaGetProp` cold `<stub:mega_prop>` hit so both
/// top-level and inlined polymorphic reads self-upgrade to `Op::GetPropPoly`
/// without being permanently trapped at 1 shape. Pure read-only heap access:
/// never allocates JS objects, triggers GC, or runs user JS.
/// Bit 31 of `target_ip` in `jit_opt_poly_harvest` marks a `SetProp` site
/// (only writable own-data slots are harvested; absent slots are never recorded).
#[cfg(jit_native)]
pub(crate) const POLY_HARVEST_SET_BIT: u32 = 1 << 31;

#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_opt_poly_harvest(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    packed_fids: u64,
    packed_ip_name: u64,
) {
    const MAX_POLY_WAYS: usize = 8;
    const MAX_POLY_REPLANS: u8 = 1;
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let caller_fid = (packed_fids >> 32) as u32;
    let target_fid = packed_fids as u32;
    let raw_target_ip = (packed_ip_name >> 32) as u32;
    let is_set = (raw_target_ip & POLY_HARVEST_SET_BIT) != 0;
    let target_ip = raw_target_ip & !POLY_HARVEST_SET_BIT;
    let name_idx = packed_ip_name as u32;
    let Some(budget) = vm.opt_harvest_budget.get_mut(caller_fid as usize) else {
        return;
    };
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    let remaining = *budget;
    let obj = Value::from_bits(obj_bits);
    if obj.is_heap() && vm.deferred_ns_state.is_empty() {
        let idx = obj.heap_index();
        if let Some(key) = vm
            .func(target_fid as usize)
            .string_constants
            .get(name_idx as usize)
        {
            if !is_private_key(key) && vm.ic_obj_ok(idx) {
                let pair = match vm.heap.get(idx) {
                    HeapObj::Object(m) if !m.is_ctor && m.shape() != crate::shape::DICT => {
                        let sh = m.shape();
                        if let Some(slot) = vm.own_pos(m, key) {
                            let attr = m.attr_at(slot);
                            if !attr.accessor && (!is_set || attr.writable) {
                                Some((sh, slot as u32))
                            } else {
                                None
                            }
                        } else if !is_set
                            && m.class.is_none()
                            && !vm.proto_of.has(idx)
                            && vm.obj_proto != 0
                            && vm.obj_proto_setup_ver != u32::MAX
                            && vm.heap.version_of(vm.obj_proto) == vm.obj_proto_setup_ver
                            && vm.realm_global_objs.is_empty()
                            && vm.obj_proto_lacks_key(key.as_str())
                        {
                            Some((sh, crate::codegen::SHAPE_PAIR_ABSENT_SLOT))
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some((sh, sl)) = pair {
                    let obs = vm.opt_poly_obs.entry((target_fid, target_ip)).or_default();
                    if obs.iter().any(|&(s, _)| s == sh) {
                        // Shape already observed (e.g. via another caller sharing this
                        // inlined callee), yet missed caller's compiled ways => replan helps.
                        vm.opt_poly_harvest_gained.insert(caller_fid);
                    } else if obs.len() < MAX_POLY_WAYS {
                        obs.push((sh, sl));
                        vm.opt_poly_harvest_gained.insert(caller_fid);
                    }
                }
            }
        }
    }
    if remaining == 0 {
        if vm.opt_poly_harvest_gained.remove(&caller_fid) {
            let entry = vm.opt_poly_replans.entry(caller_fid).or_insert(0);
            if *entry < u32::from(MAX_POLY_REPLANS) {
                *entry += 1;
                vm.jit.opt_poly_replan(caller_fid);
            }
        } else {
            vm.opt_poly_replans.insert(caller_fid, u32::from(MAX_POLY_REPLANS));
        }
    }
}

/// Harvest an observed constant-key `(shape, slot)` pair on a Tier O
/// `Op::GetIndex` cold `<stub:keyed_get_pure>` hit into `Vm::keyed_get_ic`,
/// sharing `Vm::opt_harvest_budget` / `opt_poly_replan` so 1-way or unseeded
/// `KeyedGetPlan` sites (`this[NEXT]`, `node[END]`) self-upgrade to inline
/// multi-way shape dispatch without trapping in `<stub:keyed_get_pure>`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_opt_keyed_get_harvest(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    key_bits: u64,
    packed_fid_ip: u64,
) {
    const MAX_POLY_REPLANS: u8 = 1;
    let key = Value::from_bits(key_bits);
    if !key.is_heap() {
        return;
    }
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let caller_fid = (packed_fid_ip >> 32) as u32;
    let ip = packed_fid_ip as u32;
    let Some(budget) = vm.opt_harvest_budget.get_mut(caller_fid as usize) else {
        return;
    };
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    let remaining = *budget;
    if vm.record_keyed_get_ic(caller_fid, ip, Value::from_bits(obj_bits), key) {
        vm.opt_poly_harvest_gained.insert(caller_fid);
    }
    if remaining == 0 {
        if vm.opt_poly_harvest_gained.remove(&caller_fid) {
            let entry = vm.opt_poly_replans.entry(caller_fid).or_insert(0);
            if *entry < u32::from(MAX_POLY_REPLANS) {
                *entry += 1;
                vm.jit.opt_poly_replan(caller_fid);
            }
        } else {
            vm.opt_poly_replans.insert(caller_fid, u32::from(MAX_POLY_REPLANS));
        }
    }
}

#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_inline_mega_get_prop(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    packed: u64,
) -> u64 {
    // SAFETY: called from a Tier O body with exclusive VM access; never
    // allocates JS objects, triggers GC, or invokes user JS.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let (res, transient) = inline_mega_get_prop_inner(vm, obj_bits, packed);
    if res == crate::codegen::SELF_CALL_DEOPT {
        vm.jit.hot.d3_last_deopt_tainted = if transient { 0 } else { 1 };
    }
    res
}

#[cfg(jit_native)]
#[inline(always)]
fn inline_mega_get_prop_inner(vm: &mut Vm, obj_bits: u64, packed: u64) -> (u64, bool) {
    let obj = Value::from_bits(obj_bits);
    if !obj.is_heap() {
        return (crate::codegen::SELF_CALL_DEOPT, false);
    }
    if !vm.deferred_ns_state.is_empty() {
        return (crate::codegen::SELF_CALL_DEOPT, false);
    }
    let func_id = (packed >> 32) as u32;
    let name_idx = packed as u32;
    let key = &vm.func(func_id as usize).string_constants[name_idx as usize];
    if is_private_key(key) {
        return (crate::codegen::SELF_CALL_DEOPT, false);
    }
    let key_id = vm.prop_key_id(func_id, name_idx);
    mega_get_prop_by_key(vm, obj, key_id, key)
}

/// `obj.key` as the walk (`Vm::ic_walk`) answers it, and the memos of
/// `key_id` filled for the next one: own data, a class method, inherited data
/// or a proved absence. `SELF_CALL_DEOPT` for everything else (an accessor,
/// whose getter is remembered; an exotic receiver or link). The caller has
/// excluded private names and deferred namespaces. No JavaScript runs and
/// nothing is allocated in the VM's heap.
#[cfg(jit_native)]
#[inline(always)]
fn mega_get_prop_by_key(vm: &mut Vm, obj: Value, key_id: u32, key: &str) -> (u64, bool) {
    let idx = obj.heap_index();
    let recv_shape = match vm.heap.get(idx) {
        HeapObj::Object(m) => {
            if !vm.ic_obj_ok(idx) {
                return (crate::codegen::SELF_CALL_DEOPT, false);
            }
            if m.is_ctor {
                if key == "caller" || key == "arguments" {
                    return (crate::codegen::SELF_CALL_DEOPT, false);
                }
                let Some(slot) = vm.own_pos(m, key) else {
                    return (crate::codegen::SELF_CALL_DEOPT, false);
                };
                if m.attr_at(slot).accessor {
                    return (crate::codegen::SELF_CALL_DEOPT, false);
                }
                let v = m.val_at(slot);
                if v.is_uninitialized() {
                    return (crate::codegen::SELF_CALL_DEOPT, false);
                }
                let bits = v.bits();
                let vals_ptr = m.vals_ptr_raw() as u64;
                if key_id != 0 {
                    let ver = vm.heap.version_of(idx);
                    dict_prop_memo_put(vm, idx, key_id, ver, vals_ptr, slot as u32, false);
                }
                return (bits, false);
            }
            m.shape()
        }
        HeapObj::Class(_)
        | HeapObj::Func(_)
        | HeapObj::Closure { .. }
        | HeapObj::Bound { .. }
        | HeapObj::Wrapped { .. }
        | HeapObj::Native(_)
        | HeapObj::NativeClosure { .. }
        | HeapObj::BoundResolver { .. }
        | HeapObj::CombinatorResolver { .. } => {
            let Some((bits, vals_ptr, slot, n_hops, _)) = vm.callable_or_class_ic_read(idx, key) else {
                return (crate::codegen::SELF_CALL_DEOPT, false);
            };
            if n_hops == 0 && key_id != 0 {
                let mir = vm.heap.hot_mirror_of(idx);
                if mir.shape == crate::shape::DICT
                    && (crate::heap::fid_mirror_plain(mir.fid)
                        || mir.fid < crate::heap::FID_MIRROR_FUNC_MAX)
                {
                    let ver = vm.heap.version_of(idx);
                    dict_prop_memo_put(vm, idx, key_id, ver, vals_ptr, slot, false);
                }
            }
            return (bits, false);
        }
        _ => return (crate::codegen::SELF_CALL_DEOPT, false),
    };
    let mut mir = vm.heap.hot_mirror_of(idx);
    if mir.shape == crate::shape::DICT && recv_shape != crate::shape::DICT {
        vm.heap.refresh_mirror(idx);
        mir = vm.heap.hot_mirror_of(idx);
    }
    let plain_mir = (mir.fid & 0x8000_0000) != 0;
    match vm.ic_walk(obj, key) {
        crate::vm::ic::Walked::OwnData { slot } => {
            let Some((_, m)) = vm.ic_recv_map(obj) else {
                return (crate::codegen::SELF_CALL_DEOPT, false);
            };
            let v = m.val_at(slot);
            if v.is_uninitialized() {
                return (crate::codegen::SELF_CALL_DEOPT, false);
            }
            if key_id != 0 && plain_mir {
                let w = !m.class_proto && m.attr_at(slot).writable && is_plain_set_key(key);
                if recv_shape != crate::shape::DICT {
                    shape_prop_memo_put(vm, recv_shape, key_id, slot as u32, w);
                } else {
                    let ver = vm.heap.version_of(idx);
                    let vals_ptr = m.vals_ptr_raw() as u64;
                    dict_prop_memo_put(vm, idx, key_id, ver, vals_ptr, slot as u32, w);
                }
            }
            (v.bits(), false)
        }
        crate::vm::ic::Walked::ClassMethod { class, callee } => {
            if key_id != 0 && plain_mir && (mir.fid & 0x7FFF_FFFF) == class {
                class_prop_memo_put(vm, class, key_id, &[], callee.bits());
                if recv_shape != crate::shape::DICT {
                    shape_prop_memo_put(
                        vm,
                        recv_shape,
                        key_id,
                        crate::vm::SHAPE_PROP_CLASS_MISS,
                        false,
                    );
                } else {
                    let ver = vm.heap.version_of(idx);
                    dict_prop_memo_put(
                        vm,
                        idx,
                        key_id,
                        ver,
                        0,
                        crate::vm::SHAPE_PROP_CLASS_MISS,
                        false,
                    );
                }
            }
            (callee.bits(), false)
        }
        crate::vm::ic::Walked::ClassMiss { class, nhops, hops } => {
            let undef = Value::UNDEFINED.bits();
            if key_id != 0 && plain_mir && (mir.fid & 0x7FFF_FFFF) == class {
                class_prop_memo_put(vm, class, key_id, &hops[..nhops as usize], undef);
                if recv_shape != crate::shape::DICT {
                    shape_prop_memo_put(
                        vm,
                        recv_shape,
                        key_id,
                        crate::vm::SHAPE_PROP_CLASS_MISS,
                        false,
                    );
                } else {
                    let ver = vm.heap.version_of(idx);
                    dict_prop_memo_put(
                        vm,
                        idx,
                        key_id,
                        ver,
                        0,
                        crate::vm::SHAPE_PROP_CLASS_MISS,
                        false,
                    );
                }
            }
            (undef, false)
        }
        crate::vm::ic::Walked::ChainData { hops, slot, .. } => {
            let n = hops.1 as usize;
            if n == 0 {
                return (crate::codegen::SELF_CALL_DEOPT, false);
            }
            let first_proto = hops.0[0].0;
            let holder = hops.0[n - 1].0;
            let (v, vals_ptr) = match vm.heap.get(holder) {
                HeapObj::Object(hm) => (hm.val_at(slot as usize), hm.vals_ptr_raw() as u64),
                _ => return (crate::codegen::SELF_CALL_DEOPT, false),
            };
            if v.is_uninitialized() {
                return (crate::codegen::SELF_CALL_DEOPT, false);
            }
            if key_id != 0
                && vm.realm_global_objs.is_empty()
                && mir.fid == crate::heap::FID_MIRROR_NONE
                && vm
                    .proto_of
                    .get(&idx)
                    .is_some_and(|pv| pv.is_heap() && pv.heap_index() == first_proto)
            {
                let mut chain_hops = [0u32; 8];
                for i in 0..n {
                    chain_hops[i] = hops.0[i].0;
                }
                es5_proto_memo_put(vm, first_proto, key_id, &chain_hops[..n], vals_ptr, slot);
                if recv_shape != crate::shape::DICT {
                    shape_prop_memo_put(
                        vm,
                        recv_shape,
                        key_id,
                        crate::vm::SHAPE_PROP_ES5_PROTO,
                        false,
                    );
                } else {
                    let ver = vm.heap.version_of(idx);
                    dict_prop_memo_put(
                        vm,
                        idx,
                        key_id,
                        ver,
                        0,
                        crate::vm::SHAPE_PROP_ES5_PROTO,
                        false,
                    );
                }
            }
            (v.bits(), false)
        }
        #[cfg(not(feature = "safe-sandbox"))]
        crate::vm::ic::Walked::ChainDeepData {
            first_hop,
            holder,
            slot,
            ..
        } => {
            let first_proto = first_hop;
            let (v, vals_ptr) = match vm.heap.get(holder) {
                HeapObj::Object(hm) => (hm.val_at(slot as usize), hm.vals_ptr_raw() as u64),
                _ => return (crate::codegen::SELF_CALL_DEOPT, false),
            };
            if v.is_uninitialized() {
                return (crate::codegen::SELF_CALL_DEOPT, false);
            }
            if key_id != 0
                && vm.realm_global_objs.is_empty()
                && mir.fid == crate::heap::FID_MIRROR_NONE
                && vm
                    .proto_of
                    .get(&idx)
                    .is_some_and(|pv| pv.is_heap() && pv.heap_index() == first_proto)
            {
                let mut chain_hops = Vec::with_capacity(12);
                let mut cur = first_proto;
                let mut found = false;
                for _ in 0..64 {
                    chain_hops.push(cur);
                    if cur == holder {
                        found = true;
                        break;
                    }
                    if let Some(nv) = vm.proto_of.get(&cur) {
                        if nv.is_heap() {
                            cur = nv.heap_index();
                            continue;
                        }
                    }
                    break;
                }
                if found {
                    es5_proto_memo_put(vm, first_proto, key_id, &chain_hops, vals_ptr, slot);
                    if recv_shape != crate::shape::DICT {
                        shape_prop_memo_put(
                            vm,
                            recv_shape,
                            key_id,
                            crate::vm::SHAPE_PROP_ES5_PROTO,
                            false,
                        );
                    } else {
                        let ver = vm.heap.version_of(idx);
                        dict_prop_memo_put(
                            vm,
                            idx,
                            key_id,
                            ver,
                            0,
                            crate::vm::SHAPE_PROP_ES5_PROTO,
                            false,
                        );
                    }
                }
            }
            (v.bits(), false)
        }
        crate::vm::ic::Walked::ChainMiss { first, hops } => {
            if key_id != 0 && mir.fid == crate::heap::FID_MIRROR_NONE && vm.realm_global_objs.is_empty() {
                if first == crate::vm::ic::FIRST_HEAP {
                    let n = hops.1 as usize;
                    if n > 0
                        && vm
                            .proto_of
                            .get(&idx)
                            .is_some_and(|pv| pv.is_heap() && pv.heap_index() == hops.0[0].0)
                    {
                        let mut chain_hops = [0u32; 8];
                        for i in 0..n {
                            chain_hops[i] = hops.0[i].0;
                        }
                        es5_proto_memo_put(vm, hops.0[0].0, key_id, &chain_hops[..n], 0, u32::MAX);
                        if recv_shape != crate::shape::DICT {
                            shape_prop_memo_put(
                                vm,
                                recv_shape,
                                key_id,
                                crate::vm::SHAPE_PROP_ES5_PROTO,
                                false,
                            );
                        } else {
                            let ver = vm.heap.version_of(idx);
                            dict_prop_memo_put(
                                vm,
                                idx,
                                key_id,
                                ver,
                                0,
                                crate::vm::SHAPE_PROP_ES5_PROTO,
                                false,
                            );
                        }
                    }
                } else if vm.obj_proto != 0
                    && vm.obj_proto_setup_ver != u32::MAX
                    && vm.heap.version_of(vm.obj_proto) == vm.obj_proto_setup_ver
                {
                    let obj_proto_lacks = vm.obj_proto_lacks_key(key);
                    if recv_shape != crate::shape::DICT
                        && (recv_shape != crate::shape::EMPTY
                            || crate::vm::empty_shape_absent_enabled())
                    {
                        // `shape_prop_memo` is keyed by `(shape, key_id)` alone and
                        // shared between null-prototype objects and ordinary
                        // `%Object.prototype%` objects of the same shape, so an
                        // absent entry is only valid when `%Object.prototype%` also
                        // lacks the key.
                        if obj_proto_lacks {
                            shape_prop_memo_put(
                                vm,
                                recv_shape,
                                key_id,
                                crate::vm::SHAPE_PROP_ABSENT,
                                false,
                            );
                        }
                    } else if recv_shape == crate::shape::DICT
                        && (first == crate::vm::ic::FIRST_NULL || obj_proto_lacks)
                    {
                        let ver = vm.heap.version_of(idx);
                        dict_prop_memo_put(
                            vm,
                            idx,
                            key_id,
                            ver,
                            0,
                            crate::vm::SHAPE_PROP_ABSENT,
                            false,
                        );
                    }
                }
            }
            (Value::UNDEFINED.bits(), false)
        }
        #[cfg(not(feature = "safe-sandbox"))]
        crate::vm::ic::Walked::ChainDeepMiss {
            first, first_hop, ..
        } => {
            if key_id != 0
                && first == crate::vm::ic::FIRST_HEAP
                && mir.fid == crate::heap::FID_MIRROR_NONE
                && vm.realm_global_objs.is_empty()
                && vm
                    .proto_of
                    .get(&idx)
                    .is_some_and(|pv| pv.is_heap() && pv.heap_index() == first_hop)
            {
                let mut chain_hops = Vec::with_capacity(12);
                let mut cur = first_hop;
                let mut closed = false;
                for _ in 0..64 {
                    chain_hops.push(cur);
                    match vm.proto_of.get_copied(cur) {
                        Some(nv) if nv.is_heap() => {
                            cur = nv.heap_index();
                        }
                        Some(_) => {
                            closed = true;
                            break;
                        }
                        None => {
                            if vm.obj_proto == 0 || cur == vm.obj_proto {
                                closed = true;
                                break;
                            }
                            cur = vm.obj_proto;
                        }
                    }
                }
                if closed {
                    es5_proto_memo_put(vm, first_hop, key_id, &chain_hops, 0, u32::MAX);
                    if recv_shape != crate::shape::DICT {
                        shape_prop_memo_put(
                            vm,
                            recv_shape,
                            key_id,
                            crate::vm::SHAPE_PROP_ES5_PROTO,
                            false,
                        );
                    } else {
                        let ver = vm.heap.version_of(idx);
                        dict_prop_memo_put(
                            vm,
                            idx,
                            key_id,
                            ver,
                            0,
                            crate::vm::SHAPE_PROP_ES5_PROTO,
                            false,
                        );
                    }
                }
            }
            (Value::UNDEFINED.bits(), false)
        }
        crate::vm::ic::Walked::ChainAcc { first, hops, slot } => {
            let mut pure_d3_cached = false;
            let n = hops.1 as usize;
            if key_id != 0
                && first == crate::vm::ic::FIRST_HEAP
                && n > 0
                && mir.fid == crate::heap::FID_MIRROR_NONE
                && recv_shape != crate::shape::DICT
                && vm.realm_global_objs.is_empty()
                && vm
                    .proto_of
                    .get(&idx)
                    .is_some_and(|pv| pv.is_heap() && pv.heap_index() == hops.0[0].0)
            {
                let holder = hops.0[n - 1].0;
                if let HeapObj::Object(hm) = vm.heap.get(holder) {
                    let getter = hm.val_at(slot as usize);
                    let vals_ptr = hm.vals_ptr_raw() as u64;
                    if vm
                        .ic_plain_fn(getter)
                        .is_some_and(|(fid, _)| !vm.func(fid as usize).lexical_this)
                    {
                        let mut chain_hops = [0u32; 8];
                        for i in 0..n {
                            chain_hops[i] = hops.0[i].0;
                        }
                        es5_proto_memo_put_getter(
                            vm,
                            hops.0[0].0,
                            key_id,
                            &chain_hops[..n],
                            vals_ptr,
                            slot,
                        );
                        shape_prop_memo_put(
                            vm,
                            recv_shape,
                            key_id,
                            crate::vm::SHAPE_PROP_ES5_PROTO,
                            false,
                        );
                        if crate::vm::d3_getter_warm_enabled() && getter.is_heap() {
                            let g_fid = vm.heap.hot_mirror_of(getter.heap_index()).fid;
                            let d3_raw = vm.jit.d3_table.get(g_fid as usize).copied().unwrap_or(0);
                            pure_d3_cached = d3_raw != 0 && (d3_raw & 1) == 0;
                        }
                    }
                }
            }
            (crate::codegen::SELF_CALL_DEOPT, pure_d3_cached)
        }
        #[cfg(not(feature = "safe-sandbox"))]
        crate::vm::ic::Walked::ChainDeepAcc {
            first,
            first_hop,
            holder,
            slot,
            ..
        } => {
            let mut pure_d3_cached = false;
            if key_id != 0
                && first == crate::vm::ic::FIRST_HEAP
                && mir.fid == crate::heap::FID_MIRROR_NONE
                && recv_shape != crate::shape::DICT
                && vm.realm_global_objs.is_empty()
                && vm
                    .proto_of
                    .get(&idx)
                    .is_some_and(|pv| pv.is_heap() && pv.heap_index() == first_hop)
            {
                if let HeapObj::Object(hm) = vm.heap.get(holder) {
                    let getter = hm.val_at(slot as usize);
                    let vals_ptr = hm.vals_ptr_raw() as u64;
                    if vm
                        .ic_plain_fn(getter)
                        .is_some_and(|(fid, _)| !vm.func(fid as usize).lexical_this)
                    {
                        let mut chain_hops = Vec::with_capacity(12);
                        let mut cur = first_hop;
                        let mut found = false;
                        for _ in 0..64 {
                            chain_hops.push(cur);
                            if cur == holder {
                                found = true;
                                break;
                            }
                            if let Some(nv) = vm.proto_of.get(&cur) {
                                if nv.is_heap() {
                                    cur = nv.heap_index();
                                    continue;
                                }
                            }
                            break;
                        }
                        if found {
                            es5_proto_memo_put_getter(
                                vm,
                                first_hop,
                                key_id,
                                &chain_hops,
                                vals_ptr,
                                slot,
                            );
                            shape_prop_memo_put(
                                vm,
                                recv_shape,
                                key_id,
                                crate::vm::SHAPE_PROP_ES5_PROTO,
                                false,
                            );
                            if crate::vm::d3_getter_warm_enabled() && getter.is_heap() {
                                let g_fid = vm.heap.hot_mirror_of(getter.heap_index()).fid;
                                let d3_raw = vm.jit.d3_table.get(g_fid as usize).copied().unwrap_or(0);
                                pure_d3_cached = d3_raw != 0 && (d3_raw & 1) == 0;
                            }
                        }
                    }
                }
            }
            (crate::codegen::SELF_CALL_DEOPT, pure_d3_cached)
        }
        crate::vm::ic::Walked::ClassGetter { class, getter } => {
            let mut pure_d3_cached = false;
            if key_id != 0
                && plain_mir
                && (mir.fid & 0x7FFF_FFFF) == class
                && recv_shape != crate::shape::DICT
            {
                class_prop_memo_put_getter(vm, recv_shape, class, key_id, getter.bits());
                if crate::vm::d3_getter_warm_enabled() && getter.is_heap() {
                    let g_fid = vm.heap.hot_mirror_of(getter.heap_index()).fid;
                    let d3_raw = vm.jit.d3_table.get(g_fid as usize).copied().unwrap_or(0);
                    pure_d3_cached = d3_raw != 0 && (d3_raw & 1) == 0;
                }
            }
            (crate::codegen::SELF_CALL_DEOPT, pure_d3_cached)
        }
        _ => (crate::codegen::SELF_CALL_DEOPT, false),
    }
}

/// Pure, zero-allocation cold helper for `Op::StrCase` (`.toLowerCase()` /
/// `.toUpperCase()`): verifies the boot intrinsic in the root realm, pins a
/// flat ASCII string into `upvals_mirror`/`this_mirror` so future calls hit the
/// inline SWAR / flat-ASCII path, and returns `obj_bits` unchanged whenever the
/// ASCII string needs no case conversion. Returns `SELF_CALL_DEOPT` otherwise.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_str_case_pure_pin(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    upper: u32,
) -> u64 {
    let obj = Value::from_bits(obj_bits);
    if !obj.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: called from a Tier O body with exclusive VM access; never
    // allocates JS objects, triggers GC, or invokes user JS.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let name = if upper != 0 { "toUpperCase" } else { "toLowerCase" };
    if !vm.realm_global_objs.is_empty() || !vm.string_case_method_is_intrinsic(name) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let idx = obj.heap_index();
    let (is_ascii, unchanged, len, one_ch) = match vm.heap.get(idx) {
        HeapObj::Str(s) => {
            if s.units() == 0 {
                return obj_bits;
            }
            if !s.is_ascii() {
                (false, false, 0, 0u8)
            } else {
                let bytes = s.as_bytes();
                let same = if upper != 0 {
                    !bytes.iter().any(|b| b.is_ascii_lowercase())
                } else {
                    !bytes.iter().any(|b| b.is_ascii_uppercase())
                };
                let one = if bytes.len() == 1 { bytes[0] } else { 0 };
                (true, same, bytes.len(), one)
            }
        }
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    if is_ascii {
        // Pack `1..=8`B ASCII strings inline (`STR_MIRROR_INLINE_BIT`) without
        // promoting SSO bytes to a heap `Vec<u8>` (`mi_malloc`), so both SWAR
        // `Op::StrCase` and packed `Op::StrictEqH` hit inline zero-FFI paths.
        vm.heap.pin_ascii_str_mirror(idx, false);
    }
    if unchanged {
        vm.charge_text_scan(idx);
        return obj_bits;
    }
    if !is_ascii {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if len == 1 {
        let ch = if upper != 0 {
            one_ch.to_ascii_uppercase()
        } else {
            one_ch.to_ascii_lowercase()
        };
        return Value::heap(ch as u32).bits();
    }
    if len <= 32 {
        let cache_tag: u8 = if upper != 0 { 2 } else { 1 };
        let cache_slot = ((idx as usize) ^ if upper != 0 { 131 } else { 0 }) & 255;
        let src_ver = vm.heap.version_of(idx);
        let e = vm.ascii_case_cache[cache_slot];
        if e.4 == cache_tag
            && e.0 == idx
            && e.1 == src_ver
            && (e.2 as usize) < vm.heap.len()
            && vm.heap.version_of(e.2) == e.3
            && matches!(vm.heap.get(e.2), HeapObj::Str(_))
        {
            return Value::heap(e.2).bits();
        }
    }
    if !vm.heap.gc_requested() && !vm.gc_stress {
        if let Ok(v) = vm.ascii_case_map_alloc(idx, len, upper != 0) {
            vm.charge_text_scan(idx);
            vm.heap.pin_ascii_str_mirror(v.heap_index(), false);
            return v.bits();
        }
    }
    crate::codegen::SELF_CALL_DEOPT
}

/// Cache a proved-absent `GetProp` read (`Value::UNDEFINED`) in either the
/// site's 32-way shape-pair IC (`SHAPE_PAIR_ABSENT_SLOT`) or its identity/chain
/// IC (`UNDEFINED_BITS_SLOT`), and promote thrashing shaped absent-property
/// sites (`node.leadingComments`, `node.extra`, `node.decorators`, ...) to
/// shape-way mode. Returns `Value::UNDEFINED.bits()`, or `SELF_CALL_DEOPT` when
/// the direct-miss gate just triggered a one-shot recompile.
#[cfg(jit_native)]
#[inline]
#[allow(clippy::too_many_arguments)]
fn jit_fill_absent_ic(
    vm: &mut Vm,
    site_idx: u32,
    idx: u32,
    obj_bits: u64,
    sh: u32,
    plain_default_obj: bool,
    key: &str,
    key_id: u32,
    raw_proto: u64,
) -> u64 {
    let proto_absent_ok = vm.obj_proto != 0
        && vm.obj_proto_setup_ver != u32::MAX
        && vm.heap.version_of(vm.obj_proto) == vm.obj_proto_setup_ver
        && vm.realm_global_objs.is_empty()
        && (raw_proto == 0 || vm.obj_proto_lacks_key(key));
    let shape_absent_ok = plain_default_obj
        && sh != crate::shape::DICT
        && (sh != crate::shape::EMPTY || crate::vm::empty_shape_absent_enabled())
        && crate::codegen::shape_ways_enabled()
        && proto_absent_ok;
    if shape_absent_ok {
        shape_prop_memo_put(vm, sh, key_id, crate::vm::SHAPE_PROP_ABSENT, false);
    } else if sh == crate::shape::DICT
        && proto_absent_ok
        && vm.heap.hot_mirror_of(idx).fid == crate::heap::FID_MIRROR_NONE
    {
        let ver = vm.heap.version_of(idx);
        dict_prop_memo_put(vm, idx, key_id, ver, 0, crate::vm::SHAPE_PROP_ABSENT, false);
    }
    if vm.jit.direct_miss_active(site_idx) {
        if shape_absent_ok {
            vm.heap.refresh_mirror(idx);
            vm.jit
                .fill_shape_pair(site_idx, sh, crate::codegen::SHAPE_PAIR_ABSENT_SLOT);
        }
        return Value::UNDEFINED.bits();
    }
    if !vm.jit.ic_thrashing(site_idx) {
        let ver = vm.heap.version_of(idx);
        let undef_ptr = &UNDEFINED_BITS_SLOT as *const u64 as u64;
        let entry = if raw_proto != 0 {
            crate::codegen::IcEntry::own(obj_bits, undef_ptr, ver, 0)
        } else if vm.obj_proto != 0 && !vm.proto_of.has(vm.obj_proto) {
            crate::codegen::IcEntry::chain(
                obj_bits,
                undef_ptr,
                ver,
                0,
                &[(vm.obj_proto, vm.heap.version_of(vm.obj_proto))],
            )
        } else {
            None
        };
        if let Some(e) = entry {
            vm.jit.set_ic(site_idx, e);
        }
        return Value::UNDEFINED.bits();
    }
    if shape_absent_ok {
        jit_shape_slot_put(vm, site_idx, sh, crate::codegen::SHAPE_PAIR_ABSENT_SLOT);
        if jit_direct_miss_gate(vm, site_idx) == crate::codegen::DirectMissGate::Recompile {
            return crate::codegen::SELF_CALL_DEOPT;
        }
    }
    if crate::codegen::ic_refill_gate_enabled() {
        vm.jit.ic_rot_bump(site_idx);
    }
    Value::UNDEFINED.bits()
}

/// Record a `(site, shape) -> slot` memo entry and its site.
#[cfg(jit_native)]
#[inline]
fn jit_shape_slot_put(vm: &mut Vm, site_idx: u32, shape: u32, slot: u32) {
    if vm.jit_shape_slot.len() < JIT_SHAPE_SLOT_MAX {
        vm.jit_shape_slot.insert((site_idx, shape), slot);
        vm.jit_shape_slot_sites.insert(site_idx);
    }
}

/// Read-only twin of `get_member_slow`'s Array / String tail for a NAMED
/// (non-`length`) key: resolve a plain DATA slot on the receiver's prototype
/// chain — the walk `proto_member_get` performs — and hand back the live
/// Value. This is what a split member call's `GetProp` (`arr.push`,
/// `s.charCodeAt`, `arr.map`, a user extension on `Array.prototype`) needs,
/// and nothing here is cached: an Array is never an own-property holder for a
/// name the probe could guard, and `%Array.prototype%` is IC-excluded.
///
/// Fail-closed (`None` ⇒ the caller deopts and the interpreter runs the
/// observable path) for: an own side-table entry (`arr_props`), an arguments
/// object, a canonical index key, a template `raw`, a RegExp-result name, an
/// accessor anywhere on the chain, a Proxy / constructor / class-instance /
/// live-slot (`ic_obj_ok`) link, an explicit `null` [[Prototype]] (the
/// interpreter's `_ => break` still consults `%Object.prototype%` there — left
/// to it), a too-deep chain, and a foreign-realm String prototype.
#[cfg(jit_native)]
fn jit_proto_named_get(vm: &Vm, idx: u32, key: &str) -> Option<Value> {
    use super::helpers_numeric::canonical_index_str;
    let start = match vm.heap.get(idx) {
        HeapObj::Array(_) => {
            if key == "raw"
                || canonical_index_str(key).is_some()
                || vm.arguments_objs.contains_key(&idx)
                || vm.regexp_result_prop(idx, key).is_some()
                || vm.arr_props.get(&idx).is_some_and(|m| m.pos(key).is_some())
            {
                return None;
            }
            // `array_eff_proto`, minus the null-prototype default.
            match vm.proto_of.get(&idx) {
                None => vm.arr_proto,
                Some(p) if p.is_heap() => p.heap_index(),
                Some(_) => return None,
            }
        }
        HeapObj::Str(_) | HeapObj::Cons { .. } => {
            if canonical_index_str(key).is_some()
                || vm.arr_props.get(&idx).is_some_and(|m| m.pos(key).is_some())
            {
                return None;
            }
            let p = vm.active_realm_proto(vm.str_proto);
            if p != vm.str_proto {
                return None;
            }
            p
        }
        // The collection / Date / Promise kinds: `exotic_own_or_proto`'s
        // resolution — an own side-table entry (fail closed here), else the
        // subclass prototype recorded in `proto_of`, else the kind's intrinsic
        // prototype. `map.size` / `set.size` are accessors on the prototype,
        // so they fail closed below like every other accessor.
        HeapObj::Map { .. }
        | HeapObj::Set(_)
        | HeapObj::WeakMap { .. }
        | HeapObj::WeakSet(_)
        | HeapObj::Date(_)
        | HeapObj::Promise { .. } => {
            if vm.arr_props.get(&idx).is_some_and(|m| m.pos(key).is_some()) {
                return None;
            }
            let kind_proto = match vm.heap.get(idx) {
                HeapObj::Map { .. } => vm.map_proto,
                HeapObj::Set(_) => vm.set_proto,
                HeapObj::WeakMap { .. } => vm.weakmap_proto,
                HeapObj::WeakSet(_) => vm.weakset_proto,
                HeapObj::Date(_) => vm.date_proto,
                _ => vm.promise_proto,
            };
            match vm.proto_of.get(&idx) {
                None => kind_proto,
                Some(p) if p.is_heap() => p.heap_index(),
                Some(_) => return None,
            }
        }
        _ => return None,
    };
    if start == 0 {
        return None;
    }
    // `proto_member_get`'s loop: `own_member` (a plain map slot) per link,
    // then the explicit `proto_of` step. Links must be ordinary objects whose
    // slots have no live semantics (`%Array.prototype%` itself is admitted:
    // only its `length` is synthesized, and `length` never reaches here).
    let link_ok = |i: u32| i == vm.arr_proto || vm.ic_obj_ok(i);
    let mut cur = start;
    let mut guard = 0u32;
    while cur != 0 && guard < 64 {
        guard += 1;
        if !link_ok(cur) {
            return None;
        }
        let m = match vm.heap.get(cur) {
            HeapObj::Object(m) if !m.is_ctor && m.class.is_none() => m,
            _ => return None,
        };
        if let Some(i) = m.pos(key) {
            if m.attr_at(i).accessor {
                return None;
            }
            return Some(m.val_at(i));
        }
        match vm.proto_of.get(&cur) {
            Some(p) if p.is_heap() => cur = p.heap_index(),
            Some(_) => return None,
            None => break,
        }
    }
    if guard >= 64 {
        return None;
    }
    // The implicit `%Object.prototype%` tail of a type prototype that records
    // no `proto_of` entry.
    if vm.obj_proto != 0 && start != vm.obj_proto {
        if !link_ok(vm.obj_proto) {
            return None;
        }
        if let HeapObj::Object(m) = vm.heap.get(vm.obj_proto) {
            if let Some(i) = m.pos(key) {
                if m.attr_at(i).accessor {
                    return None;
                }
                return Some(m.val_at(i));
            }
        }
    }
    Some(Value::UNDEFINED)
}

env_off_switch! {
    /// `ZIPP_NO_COLL_METHOD_WAY=1` stops the property miss helper filling an
    /// inline-cache way for a Map / Set method read, so every such read takes the
    /// helper again — the same-binary A/B for that fill.
    #[cfg(jit_native)]
    #[inline]
    fn coll_method_way_enabled() = "ZIPP_NO_COLL_METHOD_WAY"
}

/// Make a Map / Set receiver's METHOD read call-free: fill the site's inline
/// cache with a one-hop chain way to the intrinsic prototype slot the
/// collection proof just resolved. A split member call (`m.get(k + 1)` lowers
/// to `GetProp; <args>; CallWithThis`) reads its callee once per call, and
/// the probe never filled for a collection receiver, so each read paid the
/// eight-way miss and this helper.
///
/// The way holds exactly what an ordinary prototype-chain data way holds, and
/// the probe's guards cover every change to the resolution: the receiver's
/// identity; its heap version, which an own-shadow add, `defineProperty`,
/// `setPrototypeOf` and slot reuse all advance (the invariant the B215
/// receiver-proof cache already rests on — a Map's CONTENT mutation does not
/// touch it, so `m.set` leaves the way valid); and the prototype's version,
/// which a key add, delete or redefinition advances. The Value is re-read
/// from the live slot on every hit, so an in-place overwrite of the method is
/// observed. Called only with `collection_intrinsic_bits` proven: no own
/// shadow, the receiver's [[Prototype]] is this realm's intrinsic prototype,
/// and the slot is a data property.
#[cfg(jit_native)]
fn jit_fill_collection_method_way(
    vm: &mut Vm,
    idx: u32,
    obj_bits: u64,
    key: &str,
    kind: u8,
    site_idx: u32,
) {
    if !coll_method_way_enabled() || vm.jit.direct_miss_active(site_idx) {
        return;
    }
    let proto = if kind == 4 {
        vm.map_proto
    } else {
        vm.set_proto
    };
    if proto == 0 || !vm.ic_obj_ok(proto) {
        return;
    }
    let (vals_ptr, slot) = match vm.heap.get(proto) {
        HeapObj::Object(m) if !m.is_ctor && m.class.is_none() => match m.pos(key) {
            Some(slot) if !m.attr_at(slot).accessor => (m.vals_ptr_raw() as u64, slot as u32),
            _ => return,
        },
        _ => return,
    };
    let hop = [(proto, vm.heap.version_of(proto))];
    let Some(entry) =
        crate::codegen::IcEntry::chain(obj_bits, vals_ptr, vm.heap.version_of(idx), slot, &hop)
    else {
        return;
    };
    if vm.jit.ic_thrashing(site_idx) && crate::codegen::ic_refill_gate_enabled() {
        vm.jit.ic_rot_bump(site_idx);
    } else {
        vm.jit.set_ic(site_idx, entry);
    }
}

/// `jit_fill_collection_method_way` for a view's method read (`dv.setUint32`,
/// `ta.subarray`), once `proto_intrinsic_read` has proved it: a chain way to
/// the prototype slot, with one hop (%DataView.prototype%) or two (the
/// TypedArray kind's prototype, then %TypedArray.prototype%, which holds
/// the method). The guards are those of the collection way: the receiver's
/// identity and version (an own shadow and `setPrototypeOf` advance it), each
/// prototype's version (a key add, delete or redefinition, `setPrototypeOf`),
/// and the slot's value re-read on every hit. `dataview-binary`'s encoder read
/// ten setters per record through the miss helper.
#[cfg(jit_native)]
fn jit_fill_view_method_way(vm: &mut Vm, idx: u32, obj_bits: u64, key: &str, site_idx: u32) {
    if !coll_method_way_enabled() || vm.jit.direct_miss_active(site_idx) {
        return;
    }
    let (first, holder) = match vm.heap.get(idx) {
        HeapObj::DataView { .. } => (0, vm.dataview_proto),
        HeapObj::TypedArray { kind, .. } => (vm.ta_protos.get(*kind as usize).copied().unwrap_or(0), vm.ta_base_proto),
        _ => return,
    };
    if holder == 0 || !vm.ic_obj_ok(holder) || (first != 0 && !vm.ic_obj_ok(first)) {
        return;
    }
    let (vals_ptr, slot) = match vm.heap.get(holder) {
        HeapObj::Object(m) if !m.is_ctor && m.class.is_none() => match m.pos(key) {
            Some(slot) if !m.attr_at(slot).accessor => (m.vals_ptr_raw() as u64, slot as u32),
            _ => return,
        },
        _ => return,
    };
    let hops_buf = [(first, vm.heap.version_of(first)), (holder, vm.heap.version_of(holder))];
    let hops = if first == 0 { &hops_buf[1..] } else { &hops_buf[..] };
    let Some(entry) = crate::codegen::IcEntry::chain(obj_bits, vals_ptr, vm.heap.version_of(idx), slot, hops)
    else {
        return;
    };
    if vm.jit.ic_thrashing(site_idx) && crate::codegen::ic_refill_gate_enabled() {
        vm.jit.ic_rot_bump(site_idx);
    } else {
        vm.jit.set_ic(site_idx, entry);
    }
}

/// Tier C's `Bitwise` off its inline path (an Int or a double whose
/// truncation fits i64): two Numbers of any value (NaN, ±Infinity, beyond
/// 2^63) or two BigInts (`big & 0xffffn`, `u >> 48n`), through the
/// interpreter's own arm. Every other operand pair, whose conversion could
/// run user code, and every abrupt result (`>>>` on BigInts, an oversized
/// shift) answer `SELF_CALL_DEOPT`: the op bails to the interpreter, which
/// redoes it, as it did for every one of these before. The op code is
/// `BitwiseOp`'s order (And, Or, Xor, Shl, Shr, Ushr).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_bitwise_slow(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
    op: u32,
) -> u64 {
    use crate::bytecode::BitwiseOp as B;
    // SAFETY: the running Tier C body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let (mut a, mut b) = (Value::from_bits(a_bits), Value::from_bits(b_bits));
    if !(vm.is_bigint_prim(a) && vm.is_bigint_prim(b)) {
        // Strings and the other primitives, whose conversion no one sees.
        let vm_ptr = vm as *mut Vm as *mut core::ffi::c_void;
        for v in [&mut a, &mut b] {
            let n = super::object_literal_jit::jit_to_num_slow(vm_ptr, v.bits());
            if n == crate::codegen::SELF_CALL_DEOPT {
                return n;
            }
            *v = Value::from_bits(n);
        }
    }
    let numbers = a.is_number() && b.is_number();
    let op = match op {
        0 => B::And,
        1 => B::Or,
        2 => B::Xor,
        3 => B::Shl,
        4 => B::Shr,
        5 if numbers => B::Ushr,
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    match vm.fused_bitwise(a, b, op) {
        Ok(v) => v.bits(),
        Err(_) => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// B206 direct entry: run the region owning the loop headed at `head` of
/// `func_id` over the Tier C activation's window at `regs_ptr`, as the
/// interpreter's back-edge would (`try_run_osr`), and answer the ip it
/// resumed at. `u32::MAX`: nothing ran (the JIT off, inside a native
/// self-recursion, a dead or absent region, a refused entry), and the body
/// takes its plain yield bail. The emitter admits only call-free loops
/// (`yield_entry_exits`), so the region needs no interpreter frame.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_tierc_run_region(
    vm: *mut core::ffi::c_void,
    regs_ptr: *const u64,
    head: u32,
    func_id: u32,
) -> u64 {
    const NOT_RUN: u64 = u32::MAX as u64;
    // SAFETY: the running Tier C body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if !vm.jit_enabled || vm.jit_recurse_depth != 0 || vm.jit.region_dead_state(func_id, head) != 0 {
        return NOT_RUN;
    }
    // SAFETY: the window lies in the pinned register buffer.
    let base = unsafe { regs_ptr.offset_from(vm.regs.as_ptr() as *const u64) };
    if base < 0 {
        return NOT_RUN;
    }
    match vm.try_run_osr(func_id, head, base as usize) {
        // A throw left pending by the run must unwind, never continue in the
        // body. A region that throws resumes at the throwing op, inside the
        // loop, and the only ip inside the loop the body continues at is the
        // head (a refused entry): so only that resume reads the throw (the
        // read on every run measured 10% of a short call). Bit 31 tells the
        // body to leave by a bail at the resume ip, where its caller unwinds
        // as for any other bail with a throw.
        Some(resume) if resume == head as usize && vm.pending_throw.is_some() => resume as u64 | 0x8000_0000,
        Some(resume) if resume < 0x8000_0000 => resume as u64,
        _ => NOT_RUN,
    }
}

/// Cold bail/deopt handler for Tier C direct native `yield_entry` calls.
/// Runs only when a directly-called pure reg-homed region returned a resume ip
/// outside its known clean exits (entry guard bail, internal deopt, or pending
/// throw). Updates `note_region_resume` (which flips `direct_ok` to 0 while
/// `deopts > 0`, routing subsequent entries through `jit_tierc_run_region` so
/// clean exits decay `deopts`, or evicts the region past `OSR_DEOPT_LIMIT`).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_tierc_region_bail(
    vm: *mut core::ffi::c_void,
    head: u32,
    func_id: u32,
    resume: u32,
) -> u64 {
    const NOT_RUN: u64 = u32::MAX as u64;
    // SAFETY: the running Tier C body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let exempt = std::mem::take(&mut vm.osr_deopt_exempt);
    if !exempt {
        vm.jit.note_region_resume(func_id, head, resume);
    }
    if resume == head && vm.pending_throw.is_some() {
        resume as u64 | 0x8000_0000
    } else if resume < 0x8000_0000 {
        resume as u64
    } else {
        NOT_RUN
    }
}

/// The array mirror entry of `bits`, settled; null unless it is an Array whose
/// elements an entry can answer for. Runs no user code, allocates nothing.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_arr_entry(vm: *mut core::ffi::c_void, bits: u64) -> *const [u64; 2] {
    // SAFETY: the running compiled body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let v = Value::from_bits(bits);
    if !v.is_heap() || !matches!(vm.heap.get(v.heap_index()), HeapObj::Array(_)) {
        return core::ptr::null();
    }
    let idx = v.heap_index();
    if vm.arr_props.is_empty() || !vm.arr_props.contains_key(&idx) {
        settle_arr_mirror_after_store(vm, idx);
    }
    vm.heap.arr_mirror_entry(idx)
}

/// Whether index `i` of the Array `bits`, past its end or a hole, reads as
/// `undefined`: no prototype has an index. Runs no user code.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_arr_no_element(vm: *mut core::ffi::c_void, bits: u64, i: u64) -> u32 {
    // SAFETY: a view for reading; the compiled body holds no borrow of the VM.
    let vm = unsafe { &*(vm as *const Vm) };
    // A negative i32 comes as an index no Array has.
    (i < 1 << 31 && vm.hole_index_absent(Value::from_bits(bits).heap_index(), i as usize)) as u32
}

/// The slot of `Vm::ta_read_cache` for the typed array `bits`, filled; null
/// unless it is one of `kind` a slot can describe, with a writable buffer.
/// Runs no user code and allocates nothing.
#[cfg(all(jit_native, not(any(feature = "meter-only", feature = "safe-sandbox"))))]
pub(crate) extern "efiapi" fn jit_ta_window(
    vm: *mut core::ffi::c_void,
    bits: u64,
    kind: u32,
) -> *const crate::vm::TaReadSlot {
    // SAFETY: the running compiled body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let v = Value::from_bits(bits);
    let none = core::ptr::null();
    if !v.is_heap() {
        return none;
    }
    let idx = v.heap_index();
    let HeapObj::TypedArray { buffer, kind: k, byte_offset, length } = *vm.heap.get(idx) else {
        return none;
    };
    if k as u32 != kind
        || k > 8
        || vm.ta_view_immutable(idx)
        || vm.ta_tracking.contains(&idx)
        || vm.ab_max.contains_key(&buffer)
        || vm.shared_buffers.contains(&buffer)
    {
        return none;
    }
    let epoch = vm.ab_detach_epoch;
    let HeapObj::ArrayBuffer { data, detached: false } = vm.heap.get_mut(buffer) else {
        return none;
    };
    if byte_offset > data.len() || length > (data.len() - byte_offset) / native::TA_KINDS[k as usize].1 {
        return none;
    }
    // SAFETY: `byte_offset` is at most `data.len()`.
    let ptr = unsafe { data.as_mut_ptr().add(byte_offset) };
    let slot = &mut vm.ta_read_cache[crate::vm::ta_read_cache_slot(idx)];
    *slot = crate::vm::TaReadSlot { ptr, len: length, ta_idx: idx, epoch, kind: k, writable: true };
    slot
}

/// The slot of `Vm::dv_windows` for the DataView `view_bits`, filled; null for
/// anything a window cannot describe. Runs no user code and allocates nothing.
#[cfg(all(jit_native, not(any(feature = "meter-only", feature = "safe-sandbox"))))]
pub(crate) extern "efiapi" fn jit_dv_window(vm: *mut core::ffi::c_void, view_bits: u64) -> *const crate::vm::DvWindow {
    // SAFETY: the running compiled body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.dv_window_fill(Value::from_bits(view_bits))
}

/// Tier C's DataView accessor lane: `view.<name>(args…)` for the
/// `DV_PROTO_METHODS` entry `packed & 0xff` with `packed >> 8` arguments at
/// `args`, through the interpreter's pristine-DataView lanes (numeric
/// getters, numeric setters, BigInt accessors). `SELF_CALL_DEOPT` when they
/// did nothing: not a pristine main-realm DataView, an argument needing a
/// coercion, or an error to throw (raised before any write), so the general
/// method route redoes the call and reports it.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_dv_method_call(
    vm: *mut core::ffi::c_void,
    recv_bits: u64,
    args: *const u64,
    packed: u32,
) -> u64 {
    let decline = crate::codegen::SELF_CALL_DEOPT;
    // SAFETY: the running Tier C body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let recv = Value::from_bits(recv_bits);
    if !recv.is_heap() || !matches!(vm.heap.get(recv.heap_index()), HeapObj::DataView { .. }) {
        return decline;
    }
    let argc = (packed >> 8) as usize;
    // SAFETY: generated code passes the call's argument window, `argc` long.
    let arg = |i: usize| {
        if i < argc {
            Value::from_bits(unsafe { *args.add(i) })
        } else {
            Value::UNDEFINED
        }
    };
    let view = recv.heap_index();
    // By the entry: 0-7 the numeric getters, 10-17 the setters, the rest
    // the BigInt accessors (whose lane still takes the name).
    let slot = (packed & 0xff) as usize;
    let done = match slot {
        0..=7 => vm.dataview_interp_get_slot(view, slot, arg(0), arg(1)),
        10..=17 => vm
            .dataview_interp_set_slot(view, slot, arg(0), arg(1), arg(2))
            .map(|o| o.map(|()| Value::UNDEFINED)),
        8 | 9 | 18 | 19 => {
            let name = crate::vm::native::DV_PROTO_METHODS[slot];
            vm.dataview_interp_big_fast(view, name, arg(0), arg(1), arg(2))
        }
        _ => return decline,
    };
    match done {
        Ok(Some(v)) => v.bits(),
        _ => decline,
    }
}

/// `recv.key` of an instance of a class that extends a built-in, answered
/// ahead of everything a receiver without a shape is asked in
/// [`jit_get_prop_miss`]: an own data property, what the class declares
/// (`Vm::subclass_chain_hit`), a Map's or Set's `size`. With `call`, a getter
/// is left in `Vm::jit_accessor_bits` for the caller to call
/// (`PROP_CLASS_GETTER`). `None`: ask the rest.
#[cfg(jit_native)]
#[inline]
fn subclass_read(vm: &mut Vm, idx: u32, key: &str, call: bool) -> Option<u64> {
    use crate::vm::props::ChainHit;
    if vm.heap.hot_mirror_of(idx).shape != crate::shape::DICT || vm.proto_of.raw_bits(idx) == 0 {
        return None;
    }
    let getter = match vm.subclass_chain_hit(idx, key)? {
        ChainHit::Data(v) => return Some(v.bits()),
        ChainHit::Absent => return Some(Value::UNDEFINED.bits()),
        ChainHit::Getter(g) if g == Value::UNDEFINED => return Some(g.bits()),
        ChainHit::Getter(g) => g,
    };
    if let HeapObj::Native(n) = vm.heap.get(getter.heap_index()) {
        return match vm.heap.get(idx) {
            HeapObj::Map { .. } => *n == native::MAP_SIZE_GET,
            HeapObj::Set(_) => *n == native::SET_SIZE_GET,
            _ => false,
        }
        .then(|| crate::vm::helpers_numeric::len_value(vm.coll_live_len(idx)).bits());
    }
    if call && vm.ic_plain_fn(getter).is_some_and(|(fid, _)| !vm.func(fid as usize).lexical_this) {
        vm.jit_accessor_bits = getter.bits();
        return Some(crate::codegen::PROP_CLASS_GETTER);
    }
    None
}

/// [`jit_get_prop_miss`] for a caller that calls a getter itself: it may
/// answer `PROP_CLASS_GETTER` too, the getter in `Vm::jit_accessor_bits`.
///
/// # Safety
/// As [`jit_get_prop_miss`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_get_prop_miss_acc(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    site_and_key: u64,
    packed: u64,
) -> u64 {
    let obj = Value::from_bits(obj_bits);
    if obj.is_heap() {
        // SAFETY: as in `jit_get_prop_miss`, before whose view this one ends.
        let vm = unsafe { &mut *(vm as *mut Vm) };
        let key = &vm.func((packed >> 32) as usize).string_constants[packed as u32 as usize];
        if let Some(bits) = subclass_read(vm, obj.heap_index(), key, true) {
            return bits;
        }
    }
    jit_get_prop_miss(vm, obj_bits, site_and_key, packed)
}

#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_get_prop_miss(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    site_and_key: u64,
    packed: u64,
) -> u64 {
    let site_idx = site_and_key as u32;
    let passed_key_id = (site_and_key >> 32) as u32;
    let obj = Value::from_bits(obj_bits);
    // No cache holds a primitive: `n.toFixed`, and the TypeError of `null.x`.
    if !obj.is_heap() {
        return crate::codegen::PROP_VIA_IC;
    }
    // SAFETY: exclusive view (updates the IC table); the running region holds no
    // conflicting borrow (the IC table and the region live in different fields).
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let func_id = (packed >> 32) as u32;
    let name_idx = packed as u32;
    let idx = obj.heap_index();
    // `vm.func` — NOT `vm.program.functions[..]`. A JIT-compiled function can be
    // an EVAL function (`$262.evalScript`, and the test262 harness prelude), which
    // lives in `vm.eval_funcs` past `main_func_count`, not in the main program's
    // table. Indexing the program directly panicked with an out-of-bounds the
    // moment such a function got hot enough to compile and took a property miss —
    // "len is 3 but the index is 45", where 3 was the test's own function count.
    // `func` resolves both halves and returns the same `'p` lifetime the key
    // borrow below needs.
    let key = &vm.func(func_id as usize).string_constants[name_idx as usize];
    // A private name needs brand checks. Deferred namespace state can
    // still be materialising exports. In both cases replay in the interpreter.
    if is_private_key(key) || !vm.deferred_ns_state.is_empty() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // `re.lastIndex` on a RegExp: non-configurable own data property whose
    // authoritative value always lives in `re.last_index`. Checked BEFORE
    // `arr_mirror_live` / `prop_key_id` so sticky tokenizers pay minimal cost.
    if key == "lastIndex" {
        if let HeapObj::RegExp(re) = vm.heap.get(idx) {
            return re.last_index.bits();
        }
    }
    if key == "then" {
        if let Some(then) = vm.promise_then_read(idx) {
            return then.bits();
        }
    }
    // `g.next(f(x))`: with an argument that may run code the method is read
    // apart from its call.
    if key == "next" {
        if let Some(next) = vm.gen_next_read(idx) {
            return next.bits();
        }
    }
    if let Some(bits) = subclass_read(vm, idx, key, false) {
        return bits;
    }
    if key == "name" {
        if let Some(name) = vm.callable_name_read(obj) {
            return name.bits();
        }
    }
    if key == "size" && matches!(vm.heap.get(idx), HeapObj::Map { .. } | HeapObj::Set(_)) {
        if let Some(n) = vm.shapeless_read(obj, key) {
            if vm.jit.size_site_gate(site_idx) {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            return n.bits();
        }
    }
    if let Some(bits) = vm.jit_native_call_apply_read(obj, key, site_idx) {
        return bits;
    }
    // An Array here missed the emitted read of its method
    // (`emit_inline_arr_proto_prop`) when its mirror entry was not settled:
    // one the interpreter made, or one changed since by a store this file's
    // helpers did not make. Settle it under `jit_get_index`'s conditions, so
    // the next read is the emitted one. Only element reads and for-of steps
    // settled it, and an array a program only calls methods on (`includes`,
    // `indexOf`, `map`) never was.
    if !vm.heap.arr_mirror_live(idx)
        && matches!(vm.heap.get(idx), HeapObj::Array(_))
        && (vm.arr_props.is_empty() || !vm.arr_props.contains_key(&idx))
    {
        settle_arr_mirror_after_store(vm, idx);
    }
    let key_id = if passed_key_id != 0 {
        debug_assert_eq!(passed_key_id, vm.prop_key_id(func_id, name_idx));
        passed_key_id
    } else {
        vm.prop_key_id(func_id, name_idx)
    };
    let plain_set_key = is_plain_set_key(key);
    // ── fast cross-site (shape, key) memo via hot mirror ──
    // Checked BEFORE `jit_class_read_hit`, `vm.heap.get(idx)` (cold DRAM
    // miss), `RegExpMethod::from_name`, `ic_obj_ok`, and `jit_acc_route`. A
    // settled non-DICT plain mirror proves `idx` is an ordinary shaped object
    // (never Str/RegExp/TypedArray/DataView/module_ns/exotic/ctor). Serves
    // BOTH hot own-data hits (Direct/thrashing) AND proved-absent properties
    // on default-prototype plain objects (`node.extra`, `opts.xxx`).
    let mir = vm.heap.hot_mirror_of(idx);
    if mir.fid == crate::heap::FID_MIRROR_REGEXP && key == "lastIndex" {
        if let HeapObj::RegExp(re) = vm.heap.get(idx) {
            return re.last_index.bits();
        }
    }
    // Class-instance method/miss memo hit directly from the hot mirror (or
    // identity+version for DICT class instances), ahead of `own_slot_probe`
    // and any `Box<ObjMap>` dereference.
    if mir.fid >= crate::heap::FID_MIRROR_CLASS && mir.fid != crate::heap::FID_MIRROR_NONE {
        if let Some((bits, class, nhops, hops)) =
            jit_class_read_hit_mirror(vm, idx, mir, site_idx, func_id, name_idx)
        {
            // Self-heal canonical memos on hash collision so the next access
            // hits inline in `emit_mega_get_prop_stub`.
            class_prop_memo_put(vm, class, key_id, &hops[..nhops as usize], bits);
            if mir.shape != crate::shape::DICT {
                shape_prop_memo_put(vm, mir.shape, key_id, crate::vm::SHAPE_PROP_CLASS_MISS, false);
            } else {
                let ver = vm.heap.version_of(idx);
                dict_prop_memo_put(vm, idx, key_id, ver, 0, crate::vm::SHAPE_PROP_CLASS_MISS, false);
            }
            return bits;
        }
    }
    if mir.shape != crate::shape::DICT && crate::heap::fid_mirror_plain(mir.fid) {
        match vm.own_slot_probe(mir.shape, key) {
            crate::vm::ic::OwnSlotProbe::Data(slot, writable) => {
                shape_prop_memo_put(vm, mir.shape, key_id, slot, writable && plain_set_key);
                if vm.jit.direct_miss_active(site_idx) {
                    if crate::codegen::shape_ways_enabled() {
                        vm.jit.fill_shape_pair(site_idx, mir.shape, slot);
                    }
                    // SAFETY: settled mirror shape proves `vals` is live and holds `slot`.
                    return unsafe { *(mir.vals as *const Value).add(slot as usize) }.bits();
                } else if vm.jit.ic_thrashing(site_idx) && !vm.jit.direct_miss_gate_ready(site_idx) {
                    if crate::codegen::ic_refill_gate_enabled() {
                        vm.jit.ic_rot_bump(site_idx);
                    }
                    // SAFETY: settled mirror shape proves `vals` is live and holds `slot`.
                    return unsafe { *(mir.vals as *const Value).add(slot as usize) }.bits();
                }
            }
            crate::vm::ic::OwnSlotProbe::Miss if mir.fid == crate::heap::FID_MIRROR_NONE => {
                let raw_proto = vm.proto_of.raw_bits(idx);
                if raw_proto == 0 {
                    if vm.obj_proto_lacks_key(key) {
                        return jit_fill_absent_ic(
                            vm,
                            site_idx,
                            idx,
                            obj_bits,
                            mir.shape,
                            true,
                            key,
                            key_id,
                            0,
                        );
                    }
                } else if !Value::from_bits(raw_proto).is_heap() {
                    return jit_fill_absent_ic(
                        vm,
                        site_idx,
                        idx,
                        obj_bits,
                        mir.shape,
                        true,
                        key,
                        key_id,
                        raw_proto,
                    );
                } else if idx != vm.global_this && vm.realm_global_objs.is_empty() {
                    let first_proto = Value::from_bits(raw_proto).heap_index();
                    if let Some(bits) = es5_proto_memo_get(vm, first_proto, key_id) {
                        shape_prop_memo_put(
                            vm,
                            mir.shape,
                            key_id,
                            crate::vm::SHAPE_PROP_ES5_PROTO,
                            false,
                        );
                        return bits;
                    }
                }
            }
            crate::vm::ic::OwnSlotProbe::Miss
                if mir.fid >= crate::heap::FID_MIRROR_CLASS
                    && mir.fid != crate::heap::FID_MIRROR_NONE =>
            {
                let class_id = mir.fid & !crate::heap::FID_MIRROR_CLASS;
                if let Some(bits) = class_prop_memo_get(vm, class_id, key_id) {
                    shape_prop_memo_put(
                        vm,
                        mir.shape,
                        key_id,
                        crate::vm::SHAPE_PROP_CLASS_MISS,
                        false,
                    );
                    return bits;
                }
                if class_prop_memo_get_getter(vm, class_id, key_id).is_some() {
                    shape_prop_memo_put(
                        vm,
                        mir.shape,
                        key_id,
                        crate::vm::SHAPE_PROP_CLASS_MISS,
                        false,
                    );
                    if jit_acc_route_enabled() && vm.jit_acc_route.len() < JIT_SHAPE_SLOT_MAX {
                        vm.jit_acc_route.insert((site_idx, mir.shape));
                    }
                    return crate::codegen::PROP_VIA_IC;
                }
            }
            _ => {}
        }
    } else if mir.shape == crate::shape::DICT
        && (crate::heap::fid_mirror_plain(mir.fid)
            || mir.fid < crate::heap::FID_MIRROR_FUNC_MAX)
        && !icstats::enabled()
    {
        // O(1) version-guarded memo for dictionary-mode own DATA properties
        // (avoids `Heap::objs[idx]`, `Box<ObjMap>`, and `ObjMap::pos` hashing).
        if let Some(bits) = dict_prop_memo_get(vm, idx, key_id) {
            // Another site read it first. This one keeps it too: code whose
            // emitted probe reads only its site's own ways came here every
            // time (`K.n` in a loop, 14 ns against 1).
            if !vm.jit.direct_miss_active(site_idx) && !vm.jit.ic_thrashing(site_idx) {
                let e = vm.dict_prop_memo[dict_prop_memo_slot(idx, key_id)];
                if let Some(entry) = crate::codegen::IcEntry::own(obj_bits, e.vals_ptr, e.ver, e.slot) {
                    vm.jit.set_ic(site_idx, entry);
                }
            }
            return bits;
        }
        // Fast single-read path for dictionary-mode objects (plain, `Object.create(null)`,
        // DICT class instances), callable/class own & inherited data props, primitive
        // strings, and `RegExp.lastIndex` — avoids `jit_class_read_hit`,
        // `RegExpMethod::from_name`, `jit_acc_route`, `jit_shape_slot`, and repeated
        // `Heap::objs[idx]` loads.
        enum DictRead {
            Hit {
                bits: u64,
                vals_ptr: u64,
                slot: u32,
                cacheable: bool,
                writable: bool,
            },
            ChainHit {
                bits: u64,
                vals_ptr: u64,
                slot: u32,
                n_hops: usize,
                hops: [(u32, u32); crate::codegen::JIT_IC_MAX_HOPS],
            },
            UnsettledShaped(u32),
            ClassMiss,
            PlainMiss,
            Absent,
            Str,
            RegExpLastIndex(u64),
            Other,
        }
        let dict_read = match vm.heap.get(idx) {
            HeapObj::Object(map) if vm.ic_obj_ok(idx) => {
                let sh = map.shape();
                if sh != crate::shape::DICT {
                    DictRead::UnsettledShaped(sh)
                } else {
                    match map.pos(key) {
                        Some(s) if !map.attr_at(s).accessor => {
                            let v = map.val_at(s);
                            let attr = map.attr_at(s);
                            DictRead::Hit {
                                bits: v.bits(),
                                vals_ptr: map.vals_ptr_raw() as u64,
                                slot: s as u32,
                                cacheable: !v.is_uninitialized(),
                                writable: !map.class_proto && attr.writable && plain_set_key,
                            }
                        }
                        None if map.class.is_some() => DictRead::ClassMiss,
                        None if !map.is_ctor => DictRead::PlainMiss,
                        _ => DictRead::Other,
                    }
                }
            }
            HeapObj::Func(_) | HeapObj::Closure { .. } => {
                match vm.fn_prop_read_or_absent_fast(idx, key) {
                    crate::vm::access::FnPropFastRead::Own {
                        bits,
                        vals_ptr,
                        slot,
                        writable,
                    } => DictRead::Hit {
                        bits,
                        vals_ptr,
                        slot,
                        cacheable: true,
                        writable: writable && plain_set_key,
                    },
                    crate::vm::access::FnPropFastRead::Absent => DictRead::Absent,
                    crate::vm::access::FnPropFastRead::Slow => {
                        match vm.callable_or_class_ic_read(idx, key) {
                            Some((bits, vals_ptr, slot, 0, _)) => DictRead::Hit {
                                bits,
                                vals_ptr,
                                slot,
                                cacheable: true,
                                writable: false,
                            },
                            Some((bits, vals_ptr, slot, n_hops, hops)) => DictRead::ChainHit {
                                bits,
                                vals_ptr,
                                slot,
                                n_hops,
                                hops,
                            },
                            None => DictRead::Other,
                        }
                    }
                }
            }
            HeapObj::Class(_)
            | HeapObj::Bound { .. }
            | HeapObj::Wrapped { .. }
            | HeapObj::Native(_)
            | HeapObj::NativeClosure { .. }
            | HeapObj::BoundResolver { .. }
            | HeapObj::CombinatorResolver { .. } => {
                match vm.callable_or_class_ic_read(idx, key) {
                    Some((bits, vals_ptr, slot, 0, _)) => DictRead::Hit {
                        bits,
                        vals_ptr,
                        slot,
                        cacheable: true,
                        writable: false,
                    },
                    Some((bits, vals_ptr, slot, n_hops, hops)) => DictRead::ChainHit {
                        bits,
                        vals_ptr,
                        slot,
                        n_hops,
                        hops,
                    },
                    None => DictRead::Other,
                }
            }
            HeapObj::Str(_) | HeapObj::Cons { .. } => DictRead::Str,
            HeapObj::RegExp(re) if key == "lastIndex" => {
                DictRead::RegExpLastIndex(re.last_index.bits())
            }
            _ => DictRead::Other,
        };
        match dict_read {
            DictRead::UnsettledShaped(sh) => {
                vm.heap.refresh_mirror(idx);
                let mir2 = vm.heap.hot_mirror_of(idx);
                if mir2.shape == sh && crate::heap::fid_mirror_plain(mir2.fid) {
                    if let crate::vm::ic::OwnSlotProbe::Data(slot, writable) =
                        vm.own_slot_probe(sh, key)
                    {
                        shape_prop_memo_put(vm, sh, key_id, slot, writable && plain_set_key);
                        if vm.jit.direct_miss_active(site_idx) {
                            if crate::codegen::shape_ways_enabled() {
                                vm.jit.fill_shape_pair(site_idx, sh, slot);
                            }
                            // SAFETY: refreshed mirror shape proves `vals` is live and holds `slot`.
                            return unsafe { *(mir2.vals as *const Value).add(slot as usize) }.bits();
                        } else if vm.jit.ic_thrashing(site_idx)
                            && !vm.jit.direct_miss_gate_ready(site_idx)
                        {
                            if crate::codegen::ic_refill_gate_enabled() {
                                vm.jit.ic_rot_bump(site_idx);
                            }
                            return unsafe { *(mir2.vals as *const Value).add(slot as usize) }.bits();
                        }
                    }
                }
            }
            DictRead::Hit {
                bits,
                vals_ptr,
                slot,
                cacheable,
                writable,
            } => {
                let version = vm.heap.version_of(idx);
                if cacheable {
                    dict_prop_memo_put(vm, idx, key_id, version, vals_ptr, slot, writable);
                }
                if !vm.jit.direct_miss_active(site_idx) && !vm.jit.ic_thrashing(site_idx) {
                    if let Some(entry) =
                        crate::codegen::IcEntry::own(obj_bits, vals_ptr, version, slot)
                    {
                        vm.jit.set_ic(site_idx, entry);
                    }
                }
                return bits;
            }
            DictRead::ChainHit {
                bits,
                vals_ptr,
                slot,
                n_hops,
                hops,
            } => {
                if !vm.jit.direct_miss_active(site_idx) && !vm.jit.ic_thrashing(site_idx) {
                    let version = vm.heap.version_of(idx);
                    if let Some(entry) = crate::codegen::IcEntry::chain(
                        obj_bits,
                        vals_ptr,
                        version,
                        slot,
                        &hops[..n_hops],
                    ) {
                        vm.jit.set_ic(site_idx, entry);
                    }
                }
                return bits;
            }
            DictRead::ClassMiss => {
                return jit_class_read_fill(vm, obj, key, site_idx, func_id, name_idx);
            }
            DictRead::PlainMiss => {
                let raw_proto = vm.proto_of.raw_bits(idx);
                if raw_proto == 0 {
                    if vm.obj_proto_lacks_key(key) {
                        return jit_fill_absent_ic(
                            vm,
                            site_idx,
                            idx,
                            obj_bits,
                            crate::shape::DICT,
                            false,
                            key,
                            key_id,
                            0,
                        );
                    }
                } else if !Value::from_bits(raw_proto).is_heap() {
                    return jit_fill_absent_ic(
                        vm,
                        site_idx,
                        idx,
                        obj_bits,
                        crate::shape::DICT,
                        false,
                        key,
                        key_id,
                        raw_proto,
                    );
                } else if idx != vm.global_this && vm.realm_global_objs.is_empty() {
                    let first_proto = Value::from_bits(raw_proto).heap_index();
                    if let Some(bits) = es5_proto_memo_get(vm, first_proto, key_id) {
                        let ver = vm.heap.version_of(idx);
                        dict_prop_memo_put(
                            vm,
                            idx,
                            key_id,
                            ver,
                            0,
                            crate::vm::SHAPE_PROP_ES5_PROTO,
                            false,
                        );
                        return bits;
                    }
                }
            }
            DictRead::Absent => {
                if crate::vm::fn_absent_memo_enabled()
                    && vm.fn_proto != 0
                    && vm.realm_global_objs.is_empty()
                    && vm.fn_dynfn_protos_lack_key(key)
                {
                    let mut hops = [0u32; 5];
                    let mut nhops = 0usize;
                    for p in [
                        vm.fn_proto,
                        vm.obj_proto,
                        vm.async_fn_proto,
                        vm.gen_fn_proto,
                        vm.asyncgen_fn_proto,
                    ] {
                        if p != 0 {
                            hops[nhops] = p;
                            nhops += 1;
                        }
                    }
                    es5_proto_memo_put(
                        vm,
                        vm.fn_proto | 0x8000_0000,
                        key_id,
                        &hops[..nhops],
                        0,
                        u32::MAX,
                    );
                }
                return Value::UNDEFINED.bits();
            }
            DictRead::Str => {
                if let Some(bits) = vm.str_proto_method_memo_bits(key) {
                    return bits;
                }
            }
            DictRead::RegExpLastIndex(bits) => return bits,
            DictRead::Other => {}
        }
    }
    // A class method this site read before (`o.m` read ahead of its call's
    // arguments, `ray.origin.sub(this.center)`): the memo's answer, ahead of
    // the key scan and the shape memo.
    if let Some(bits) = jit_class_read_hit(vm, idx, site_idx, func_id, name_idx) {
        return bits;
    }

    // A built-in's own prototype answers for every one of its kind that has no
    // property of its own (`arr.then`, `x.constructor`).
    if let Some(first) = builtin_default_proto(vm, idx, key) {
        if let Some(bits) = es5_proto_memo_get(vm, first, key_id) {
            return bits;
        }
        if let Some(bits) = builtin_proto_read_fill(vm, first, key, key_id) {
            return bits;
        }
    }

    // `s.slice` / `s.indexOf` / ... on a primitive string: the method a
    // loop calls is read here on every iteration (string receivers are not
    // in the object IC). A memoised `String.prototype` method that is still
    // its intrinsic is answered from the memo, ahead of the general walk
    // below; anything else continues to it.
    match vm.heap.get(idx) {
        HeapObj::Object(_) => {}
        HeapObj::Str(_) | HeapObj::Cons { .. } => {
            if let Some(bits) = vm.str_proto_method_memo_bits(key) {
                return bits;
            }
            if let Some(v) = vm.shapeless_read(obj, key) {
                return v.bits();
            }
        }
        // A RegExp's `lastIndex` is a non-configurable own data property whose
        // value lives in the struct (defineProperty writes it through), so
        // the Get is the slot: a sticky lexer reads it once per token.
        HeapObj::RegExp(re) if key == "lastIndex" => return re.last_index.bits(),
        // `ta.subarray` / `dv.setUint32`: the read half of a split method call
        // on a view, which the object IC never fills. The interpreter's
        // prototype proofs answer it; it went to the slow Get on every call.
        HeapObj::TypedArray { .. } | HeapObj::DataView { .. } if key != "length" => {
            if let Some(bits) = vm.proto_intrinsic_read(obj, key) {
                jit_fill_view_method_way(vm, idx, obj_bits, key, site_idx);
                return bits;
            }
        }
        // Any other shapeless heap receiver (`Iterator.next`, `Array` methods,
        // `Func`/`Closure`/`Native` `.bind`/`.apply`/`.prototype`/own data,
        // `Class` statics, `Map`/`Set` `.size`/methods, `Promise.then`): answer
        // directly without falling through `PROP_VIA_IC` -> `ic_get_prop`.
        receiver => {
            // An instance of a class that extends a built-in: the member
            // walk's answer from its prototype, remembered (`chain_cached`).
            // For a getter, jit_prop_slow_impl has to do this lookup again
            // to call it. Reserve DICT (excluded from the ordinary shape
            // routes) as a hint to leave the lookup to that helper. Even a
            // stale hint or a different receiver gets the full Get, including
            // own properties and current prototype/descriptor checks.
            let subclass_route = matches!(
                receiver,
                HeapObj::Set(_)
                    | HeapObj::Map { .. }
                    | HeapObj::WeakSet(_)
                    | HeapObj::WeakMap { .. }
                    | HeapObj::Date(_)
                    | HeapObj::Promise { .. }
            ) && jit_subclass_acc_route_enabled();
            let route = (site_idx, crate::shape::DICT);
            if subclass_route && vm.jit_acc_route.contains(&route) {
                return crate::codegen::PROP_VIA_IC;
            }
            match vm.subclass_chain_hit(idx, key) {
                Some(crate::vm::props::ChainHit::Data(v)) => return v.bits(),
                Some(crate::vm::props::ChainHit::Absent) => return Value::UNDEFINED.bits(),
                Some(crate::vm::props::ChainHit::Getter(_)) => {
                    if subclass_route && vm.jit_acc_route.len() < JIT_SHAPE_SLOT_MAX {
                        vm.jit_acc_route.insert(route);
                    }
                    return crate::codegen::PROP_VIA_IC;
                }
                None => {}
            }
            if let Some(v) = vm.shapeless_read(obj, key) {
                return v.bits();
            }
        }
    }

    // RegExp/String direct calls are lowered as an exact Get before argument
    // evaluation plus RegExpMethod afterwards. These receiver kinds are
    // intentionally excluded from the ordinary object IC, but their pristine
    // data-property Get is provably just this exact setup-time Value. Serving it
    // here lets the generated call lane run; every non-exact case declines
    // before a getter/proxy/other observable operation.
    if let Some(op) = crate::bytecode::RegExpMethod::from_name(key) {
        if let Some(value) = vm.captured_regexp_method_get_intrinsic(op, obj) {
            return value.bits();
        }
    }

    // Module namespace properties are live bindings, not ordinary ObjMap
    // slots. Resolve the exact namespace side table and re-read the global slot
    // on every execution. A linked namespace is non-extensible; an extensible
    // carrier is still being populated and must replay in the interpreter.
    // Missing keys, stale/absent slots and TDZ values likewise fail closed so
    // the interpreter can reproduce `undefined`/ReferenceError exactly.
    if jit_module_ns_get_enabled() {
        if let Some(slots) = vm.module_namespaces.get(&idx) {
            let linked = matches!(vm.heap.get(idx), HeapObj::Object(map) if !map.extensible);
            if !linked {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            let Some(&slot) = slots.get(key) else {
                return crate::codegen::SELF_CALL_DEOPT;
            };
            let Some(value) = vm.globals.get(slot as usize).copied() else {
                return crate::codegen::SELF_CALL_DEOPT;
            };
            if value.is_uninitialized() {
                return crate::codegen::SELF_CALL_DEOPT;
            }

            // Fill a normal DATA way whose address is the stable global-slot
            // base, not the namespace ObjMap's snapshot `vals`. The native
            // hit therefore re-reads the live binding with no helper call and
            // never caches Value bits. Namespace-map replacement bumps the
            // namespace heap version (populate/adopt), invalidating this way
            // before a remapped slot can be dereferenced.
            let version = vm.heap.version_of(idx);
            if vm.jit.direct_miss_active(site_idx) {
                // Forced/direct compilation has no way probe to consume a
                // fill. The live global slot was already read above.
            } else if !vm.jit.ic_thrashing(site_idx) {
                if let Some(entry) = crate::codegen::IcEntry::own(
                    obj_bits,
                    vm.globals.as_ptr() as u64,
                    version,
                    slot,
                ) {
                    vm.jit.set_ic(site_idx, entry);
                }
            } else if crate::codegen::ic_refill_gate_enabled() {
                vm.jit.ic_rot_bump(site_idx);
            }
            return value.bits();
        }
    }

    // Remaining exotic receivers whose slots have live semantics layered over
    // the ObjMap (the global object, %Array.prototype%, realm globals) keep the
    // same interpreter-only exclusion as the ordinary IC path.
    if !vm.ic_obj_ok(idx) {
        return crate::codegen::PROP_VIA_IC;
    }
    // A thrashing site already found this receiver layout's key to be an
    // accessor (`jit_acc_route_note`): the walk below would end in the same
    // route, after a key scan and a chain probe.
    if !vm.jit_acc_route.is_empty() {
        let sh = if mir.shape != crate::shape::DICT {
            mir.shape
        } else if let HeapObj::Object(map) = vm.heap.get(idx) {
            map.shape()
        } else {
            crate::shape::DICT
        };
        if sh != crate::shape::DICT && vm.jit_acc_route.contains(&(site_idx, sh)) {
            return crate::codegen::PROP_VIA_IC;
        }
    }
    // ── shape memo ──────────────────────────────────────────────────────────
    // Before the key scan: if this site has already resolved this SHAPE, the slot
    // is known. That is the whole cost of a site whose receivers share a layout
    // but not an identity — the ways thrash, every access misses, and every miss
    // re-scans the key list to rediscover the same slot.
    let shape_hit = if let HeapObj::Object(map) = vm.heap.get(idx) {
        let sh = map.shape();
        if icstats::enabled() && !vm.jit.direct_miss_active(site_idx) {
            let guardable = sh != crate::shape::DICT;
            icstats::get_miss(
                guardable,
                guardable && vm.jit_shape_slot.contains_key(&(site_idx, sh)),
            );
        }
        vm.jit_shape_slot
            .get(&(site_idx, sh))
            .copied()
            .filter(|&slot| sh != crate::shape::DICT && slot != crate::codegen::SHAPE_PAIR_ABSENT_SLOT)
            .and_then(|slot| {
                let s = slot as usize;
                // Revalidate bounds, the exact live key and descriptor before
                // carrying any Value/pointer out of the shared heap view.
                (map.key_get(s).is_some_and(|k| k == key)
                    && map.attr_get(s).is_some_and(|a| !a.accessor))
                .then(|| {
                    (
                        map.val_at(s),
                        map.vals_ptr() as u64,
                        slot,
                        sh,
                        map.attr_at(s).writable && plain_set_key,
                    )
                })
            })
    } else {
        None
    };
    if let Some((val, vals_ptr, slot, sh, writable)) = shape_hit {
        shape_prop_memo_put(vm, sh, key_id, slot, writable);
        match jit_direct_miss_gate(vm, site_idx) {
            crate::codegen::DirectMissGate::Recompile => {
                // Own data reads are side-effect-free. The parked native frame
                // may replay this exact op in the interpreter before the
                // direct-form recompile, with no getter/effect duplicated.
                return crate::codegen::SELF_CALL_DEOPT;
            }
            crate::codegen::DirectMissGate::Direct => {
                // ── B178: install the native form of this memo hit ──
                // Repair the shape/vals mirrors (the map is settled here —
                // strictly after any mutation's bump invalidated them) and
                // fill a SHAPE way for the compiled direct-form probe. Only
                // a native miss re-enters this helper, so filling is
                // self-limiting: one trip per (site, shape) once mirrors are
                // birth-correct (FinalizeObject), one per object for
                // append-built literals whose mirror stayed at EMPTY.
                if crate::codegen::shape_ways_enabled() {
                    vm.heap.refresh_mirror(idx);
                    // B188: pack into the 4-pair form (32 shapes per site).
                    vm.jit.fill_shape_pair(site_idx, sh, slot);
                }
                return val.bits();
            }
            crate::codegen::DirectMissGate::Probe => {}
        }
        // Refill only while the site still has ways to give. Once it has
        // evicted a full round, the write is wasted; the cursor bump is the
        // existing periodic rotation escape.
        if !vm.jit.ic_thrashing(site_idx) {
            let version = vm.heap.version_of(idx);
            if let Some(e) = crate::codegen::IcEntry::own(obj_bits, vals_ptr, version, slot) {
                vm.jit.set_ic(site_idx, e);
            }
        } else if crate::codegen::ic_refill_gate_enabled() {
            vm.jit.ic_rot_bump(site_idx);
        }
        return val.bits();
    }
    let (val, vals_ptr, slot) = match vm.heap.get(idx) {
        HeapObj::Object(map) => match crate::vm::ic::own_pos_in(&vm.own_slot_cache, map, key) {
            // An accessor slot stores the GETTER, not a data value — route to
            // the interpreter-IC slow helper, which frame-calls it. B114: fill
            // an ACCESSOR way first, so this receiver's next access dispatches
            // there straight from the probe instead of missing all eight ways
            // and rediscovering the accessor here forever (polymorphic-objects'
            // permanent 1.25M-miss stream, B111). Guards: identity + receiver
            // version — a redefinition (accessor→data), delete, freeze or proto
            // change bumps it. The cacheability conditions above (private name,
            // deferred-ns, `ic_obj_ok`) already returned early, exactly as for
            // a data fill.
            Some(s) if map.attr_at(s).accessor => {
                // Site-gated (the B115 follow-up): `acc_way_gate` says whether
                // this site's compiled probe carries the accessor arms.
                // `Recompile` means it does NOT and the gate just flipped —
                // the owning compile is evicted and we DEOPT (the calling
                // frame IS the parked arm-less code; a single-activation loop
                // would otherwise never recompile). Filling under a tag-blind
                // probe is never an option.
                let gate = vm.jit.acc_way_gate(site_idx);
                if gate == crate::codegen::AccWayGate::Recompile {
                    return crate::codegen::SELF_CALL_DEOPT;
                }
                if gate == crate::codegen::AccWayGate::Fill {
                    let getter = map.val_at(s);
                    // Bake direct dispatch only for a plain user fn without
                    // lexical `this` (an arrow accessor must deopt so
                    // `setup_call` rebinds — see jit_prop_slow_impl); the
                    // helper re-validates the baked fn against the live slot.
                    let baked = vm
                        .ic_plain_fn(getter)
                        .filter(|&(fid, _)| !vm.func(fid as usize).lexical_this)
                        .map(|(fid, closure)| (getter.bits(), fid, closure));
                    if let Some(e) = crate::codegen::IcEntry::accessor(
                        obj_bits,
                        vm.heap.version_of(idx),
                        s as u32,
                        &[],
                        baked,
                    ) {
                        vm.jit.set_ic(site_idx, e);
                    }
                }
                let sh = map.shape();
                jit_acc_route_note(vm, site_idx, sh);
                return crate::codegen::PROP_VIA_IC;
            }
            Some(s) => (map.val_at(s), map.vals_ptr_raw() as u64, s as u32),
            // Missing own key: a CLASS instance resolves methods/getters on
            // its class chain — the interpreter-IC slow helper serves those
            // (polymorphic, guard-validated); a plain object walks the PROTO
            // CHAIN (`Object.create({val})` — the chain may hold the property).
            None if map.class.is_some() => {
                return jit_class_read_fill(vm, obj, key, site_idx, func_id, name_idx)
            }
            // A ctor-map receiver (`Function`, builtin constructors) has
            // [[Prototype]] = %Function.prototype% — NOT the walk's
            // no-`proto_of`-entry default of %Object.prototype% — and the
            // restricted `caller`/`arguments` protocol lives there as
            // throwing accessors. Interpreter replay serves those exactly.
            // (Hop maps are already `!is_ctor`-guarded; this closes the
            // receiver side. Found when B189 first compiled `() =>
            // f.arguments` bodies: `Function.arguments` answered undefined.)
            None if map.is_ctor => return crate::codegen::PROP_VIA_IC,
            None => {
                const MAX: usize = crate::codegen::JIT_IC_MAX_HOPS;
                let recv_sh = map.shape();
                let recv_plain = map.class.is_none();
                let first_proto_custom =
                    recv_plain && vm.proto_of.get_copied(idx).is_some_and(|p| p.is_heap());
                let mut cur = idx;
                let mut hops: [(u32, u32); MAX] = [(0, 0); MAX];
                let mut all_hops: [u32; 64] = [0; 64];
                let mut n_hops = 0usize;
                loop {
                    let next = match vm.proto_of.get(&cur) {
                        Some(p) if p.is_heap() => p.heap_index(),
                        // Explicit null prototype: a true chain miss.
                        Some(p) => {
                            if n_hops == 0 {
                                return jit_fill_absent_ic(
                                    vm,
                                    site_idx,
                                    idx,
                                    obj_bits,
                                    recv_sh,
                                    recv_plain,
                                    key,
                                    key_id,
                                    p.bits(),
                                );
                            }
                            if first_proto_custom && vm.realm_global_objs.is_empty() {
                                es5_proto_memo_put(
                                    vm,
                                    all_hops[0],
                                    key_id,
                                    &all_hops[..n_hops],
                                    0,
                                    u32::MAX,
                                );
                                if recv_plain {
                                    if recv_sh != crate::shape::DICT {
                                        shape_prop_memo_put(
                                            vm,
                                            recv_sh,
                                            key_id,
                                            crate::vm::SHAPE_PROP_ES5_PROTO,
                                            false,
                                        );
                                    } else {
                                        let ver = vm.heap.version_of(idx);
                                        dict_prop_memo_put(
                                            vm,
                                            idx,
                                            key_id,
                                            ver,
                                            0,
                                            crate::vm::SHAPE_PROP_ES5_PROTO,
                                            false,
                                        );
                                    }
                                }
                            }
                            if n_hops <= MAX
                                && !vm.jit.direct_miss_active(site_idx)
                                && !vm.jit.ic_thrashing(site_idx)
                            {
                                let undef_ptr = &UNDEFINED_BITS_SLOT as *const u64 as u64;
                                if let Some(e) = crate::codegen::IcEntry::chain(
                                    obj_bits,
                                    undef_ptr,
                                    vm.heap.version_of(idx),
                                    0,
                                    &hops[..n_hops],
                                ) {
                                    vm.jit.set_ic(site_idx, e);
                                }
                            }
                            return Value::UNDEFINED.bits();
                        }
                        None => {
                            if vm.obj_proto == 0 || cur == vm.obj_proto {
                                if n_hops == 1 && hops[0].0 == vm.obj_proto && !vm.proto_of.has(idx) {
                                    return jit_fill_absent_ic(
                                        vm,
                                        site_idx,
                                        idx,
                                        obj_bits,
                                        recv_sh,
                                        recv_plain,
                                        key,
                                        key_id,
                                        0,
                                    );
                                }
                                if first_proto_custom
                                    && n_hops >= 1
                                    && vm.realm_global_objs.is_empty()
                                {
                                    es5_proto_memo_put(
                                        vm,
                                        all_hops[0],
                                        key_id,
                                        &all_hops[..n_hops],
                                        0,
                                        u32::MAX,
                                    );
                                    if recv_plain {
                                        if recv_sh != crate::shape::DICT {
                                            shape_prop_memo_put(
                                                vm,
                                                recv_sh,
                                                key_id,
                                                crate::vm::SHAPE_PROP_ES5_PROTO,
                                                false,
                                            );
                                        } else {
                                            let ver = vm.heap.version_of(idx);
                                            dict_prop_memo_put(
                                                vm,
                                                idx,
                                                key_id,
                                                ver,
                                                0,
                                                crate::vm::SHAPE_PROP_ES5_PROTO,
                                                false,
                                            );
                                        }
                                    }
                                }
                                if n_hops >= 1
                                    && n_hops <= MAX
                                    && !vm.jit.direct_miss_active(site_idx)
                                    && !vm.jit.ic_thrashing(site_idx)
                                {
                                    let undef_ptr = &UNDEFINED_BITS_SLOT as *const u64 as u64;
                                    if let Some(e) = crate::codegen::IcEntry::chain(
                                        obj_bits,
                                        undef_ptr,
                                        vm.heap.version_of(idx),
                                        0,
                                        &hops[..n_hops],
                                    ) {
                                        vm.jit.set_ic(site_idx, e);
                                    }
                                }
                                return Value::UNDEFINED.bits();
                            }
                            vm.obj_proto
                        }
                    };
                    if n_hops >= 64 || !vm.ic_obj_ok(next) {
                        return crate::codegen::PROP_VIA_IC;
                    }
                    let found_data = match vm.heap.get(next) {
                        HeapObj::Object(m2) if !m2.is_ctor && m2.class.is_none() => {
                            if let Some(i) = crate::vm::ic::own_pos_in(&vm.own_slot_cache, m2, key) {
                                if m2.attr_at(i).accessor {
                                    let getter = m2.val_at(i);
                                    let holder_vals = m2.vals_ptr_raw() as u64;
                                    // A plain getter on a plain object's own
                                    // prototype chain: recorded for the stub
                                    // (`es5_proto_memo_put_getter`), by this
                                    // receiver's shape and first prototype. An
                                    // arrow's lexical `this` and anything that
                                    // is not a plain function stay with the
                                    // slow helper.
                                    if first_proto_custom
                                        && recv_plain
                                        && recv_sh != crate::shape::DICT
                                        && vm.realm_global_objs.is_empty()
                                        && key_id != 0
                                        && vm
                                            .ic_plain_fn(getter)
                                            .is_some_and(|(fid, _)| !vm.func(fid as usize).lexical_this)
                                    {
                                        all_hops[n_hops] = next;
                                        es5_proto_memo_put_getter(
                                            vm,
                                            all_hops[0],
                                            key_id,
                                            &all_hops[..=n_hops],
                                            holder_vals,
                                            i as u32,
                                        );
                                        shape_prop_memo_put(
                                            vm,
                                            recv_sh,
                                            key_id,
                                            crate::vm::SHAPE_PROP_ES5_PROTO,
                                            false,
                                        );
                                    }
                                    let gate = if n_hops < MAX {
                                        vm.jit.acc_way_gate(site_idx)
                                    } else {
                                        crate::codegen::AccWayGate::Slow
                                    };
                                    if gate == crate::codegen::AccWayGate::Recompile {
                                        return crate::codegen::SELF_CALL_DEOPT;
                                    }
                                    if gate == crate::codegen::AccWayGate::Fill {
                                        hops[n_hops] = (next, vm.heap.version_of(next));
                                        let baked = vm
                                            .ic_plain_fn(getter)
                                            .filter(|&(fid, _)| !vm.func(fid as usize).lexical_this)
                                            .map(|(fid, closure)| (getter.bits(), fid, closure));
                                        if let Some(e) = crate::codegen::IcEntry::accessor(
                                            obj_bits,
                                            vm.heap.version_of(idx),
                                            i as u32,
                                            &hops[..=n_hops],
                                            baked,
                                        ) {
                                            vm.jit.set_ic(site_idx, e);
                                        }
                                    }
                                    jit_acc_route_note(vm, site_idx, recv_sh);
                                    return crate::codegen::PROP_VIA_IC;
                                }
                                Some((m2.val_at(i), m2.vals_ptr_raw() as u64, i as u32))
                            } else {
                                None
                            }
                        }
                        _ => return crate::codegen::PROP_VIA_IC, // exotic link
                    };
                    if let Some((v, holder_vals, holder_slot)) = found_data {
                        all_hops[n_hops] = next;
                        if first_proto_custom
                            && !v.is_uninitialized()
                            && vm.realm_global_objs.is_empty()
                        {
                            es5_proto_memo_put(
                                vm,
                                all_hops[0],
                                key_id,
                                &all_hops[..=n_hops],
                                holder_vals,
                                holder_slot,
                            );
                            if recv_plain {
                                if recv_sh != crate::shape::DICT {
                                    shape_prop_memo_put(
                                        vm,
                                        recv_sh,
                                        key_id,
                                        crate::vm::SHAPE_PROP_ES5_PROTO,
                                        false,
                                    );
                                } else {
                                    let ver = vm.heap.version_of(idx);
                                    dict_prop_memo_put(
                                        vm,
                                        idx,
                                        key_id,
                                        ver,
                                        0,
                                        crate::vm::SHAPE_PROP_ES5_PROTO,
                                        false,
                                    );
                                }
                            }
                        }
                        // A chain DATA hit within JIT_IC_MAX_HOPS fills
                        // a hop-version-guarded way (receiver identity
                        // + receiver version + every hop's version —
                        // shadowing adds, hop key changes/deletes and
                        // setPrototypeOf all bump one of them). Deeper
                        // holders return UNCACHED (rare).
                        if n_hops < MAX && !vm.jit.direct_miss_active(site_idx) {
                            hops[n_hops] = (next, vm.heap.version_of(next));
                            if let Some(e) = crate::codegen::IcEntry::chain(
                                obj_bits,
                                holder_vals,
                                vm.heap.version_of(idx),
                                holder_slot,
                                &hops[..=n_hops],
                            ) {
                                if vm.jit.ic_thrashing(site_idx)
                                    && crate::codegen::ic_refill_gate_enabled()
                                {
                                    vm.jit.ic_rot_bump(site_idx);
                                } else {
                                    vm.jit.set_ic(site_idx, e);
                                }
                            }
                        }
                        return v.bits();
                    }
                    all_hops[n_hops] = next;
                    if n_hops < MAX {
                        hops[n_hops] = (next, vm.heap.version_of(next));
                    }
                    n_hops += 1;
                    cur = next;
                }
            }
        },
        // `arr.length` / `str.length` in a region: return the length WITHOUT
        // caching — it's derived from the container's element count, not a fixed
        // slot, so a stale cache would be wrong after the container grows. The IC
        // entry stays unset, so this site simply misses (helper call) each time —
        // cheap, and it lets a `for (i < a.length) a[i]` loop run as a region
        // instead of bailing on the first `.length` access.
        HeapObj::Array(items) if key == "length" => {
            // An arguments object's `length` is an ORDINARY (writable) prop in
            // arr_props — defer to the interpreter.
            if vm.arguments_objs.contains_key(&idx) {
                return crate::codegen::PROP_VIA_IC;
            }
            // A SPARSE array's JS length lives in the virtual-length side
            // table (still uncached — correct value, plain helper miss).
            let n = vm
                .array_js_len
                .get(&idx)
                .map_or(items.len(), |&n| n as usize);
            return len_value(n).bits();
        }
        // `ta.length` in a region. A TypedArray's `length` is an ACCESSOR
        // inherited from %TypedArray%.prototype (not an own exotic slot like an
        // Array's), so this only answers directly while that accessor is
        // provably the pristine built-in; anything else defers to the
        // interpreter, which invokes the real getter.
        //
        // Without this arm `for (i = 0; i < ta.length; i++)` — the most common
        // numeric-JS loop there is — missed here, deopted, and after
        // OSR_DEOPT_LIMIT blacklisted the region for the life of the process:
        // the identical kernel written with a constant bound ran ~57x faster.
        HeapObj::TypedArray { .. } if key == "length" => {
            // Always derive the effective length. Reading the stored fixed
            // view length was wrong after a resizable buffer shrank the view
            // out of bounds (and length-tracking views need the live size).
            // This helper never caches the answer, so local resize/detach and a
            // shared grow are observed on the next source-level property read.
            return match vm.ta_length_fast(idx) {
                Some(n) => len_value(n).bits(),
                None => crate::codegen::PROP_VIA_IC,
            };
        }
        HeapObj::Str(s) if key == "length" => return len_value(s.units()).bits(),
        HeapObj::Cons { len, .. } if key == "length" => return len_value(*len).bits(),
        // A NAMED read on an Array / String receiver: the spec-order `GetProp`
        // half of a split member call (`arr.push(x)`, `s.charCodeAt(i)` lower
        // to `GetProp; args; CallWithThis`). The probe never fills for these
        // kinds, so every execution lands here — and this arm used to DEOPT,
        // which resumed the interpreter at this ip, ran one iteration, and
        // re-entered the region on the back-edge: a deopt per iteration, with
        // clean loop exits decaying the budget so short loops never even
        // evicted (markdown-render `closeLists` [0]: 16,983 deopts at ip 4).
        // Serve the prototype DATA slot read-only, exactly as the interpreter's
        // `proto_member_get` walk would, without caching (the live slot is
        // re-read per call); anything else still deopts.
        HeapObj::Array(_) | HeapObj::Str(_) | HeapObj::Cons { .. } => {
            // Memo first: when the receiver carries nothing of its own for the
            // name (no side-table shadow, no custom [[Prototype]], not an
            // arguments object, not an index) and %Array.prototype%/%String.
            // prototype%'s slot is provably the boot intrinsic (B191's
            // version+slot+bits memo), the answer is that intrinsic — a few
            // loads instead of the chain walk below. Measured as the whole of
            // parse-large-js's `src.charCodeAt(starts[ti])` phase (94ms→300ms
            // with the walk on ~9M split reads).
            let is_arr = matches!(vm.heap.get(idx), HeapObj::Array(_));
            let plain_receiver = !vm.arr_props.get(&idx).is_some_and(|m| m.pos(key).is_some())
                && (!is_arr
                    || (!vm.proto_of.contains_key(&idx) && !vm.arguments_objs.contains_key(&idx)))
                && super::helpers_numeric::canonical_index_str(key).is_none();
            if plain_receiver {
                if let Some(bits) = vm.proto_intrinsic_bits(key, is_arr) {
                    return bits;
                }
            }
            return match jit_proto_named_get(vm, idx, key) {
                Some(v) => v.bits(),
                None => crate::codegen::PROP_VIA_IC,
            };
        }
        // The same split-member-call Get on a collection / Date / Promise
        // receiver (`routes.get(req.path)`, `p.then(cb)`): no B191 memo for
        // these kinds, so it is the read-only prototype walk or the deopt.
        // Without this arm a Map receiver's `get` deopted per iteration
        // exactly like the Array case (5M-call micro: 332ms vs 65ms fused).
        HeapObj::Map { .. }
        | HeapObj::Set(_)
        | HeapObj::WeakMap { .. }
        | HeapObj::WeakSet(_)
        | HeapObj::Date(_)
        | HeapObj::Promise { .. } => {
            // Memo first, as for Array / String above: a Map or Set whose
            // method Get provably resolves to the boot intrinsic (the B183 /
            // B215 collection proof) answers in a few loads instead of the
            // chain walk — every split `m.get(k + 1)` / `s.add(a[i])` reads
            // its callee here once per call.
            let kind = match vm.heap.get(idx) {
                HeapObj::Map { .. } => 4,
                HeapObj::Set(_) => 3,
                _ => 0,
            };
            if kind != 0 {
                if let Some(bits) = vm.collection_intrinsic_bits(idx, key, kind) {
                    jit_fill_collection_method_way(vm, idx, obj_bits, key, kind, site_idx);
                    return bits;
                }
            }
            // `p.then` on a plain promise: the read half of the split
            // `p.then(f)`, once per call. The same proof as the interpreter's
            // read (`proto_intrinsic_read`) answers it without the walk.
            if key == "then"
                && matches!(vm.heap.get(idx), HeapObj::Promise { .. })
                && vm.promise_plain_unobservable(idx)
            {
                return Value::heap(vm.promise_then_intrinsic).bits();
            }
            return match jit_proto_named_get(vm, idx, key) {
                Some(v) => v.bits(),
                None => crate::codegen::PROP_VIA_IC,
            };
        }
        // `f.call` / `f.apply` / `f.bind` on an ordinary callable: the same
        // split-member-call Get (`hasOwn.call(o, k + 1)`, `fn.apply(t, args)`).
        // The probe never fills for a callable receiver, so without this arm
        // the read deopted on every iteration until the region was evicted
        // (sparse-array's `hasOwn.call(sp, i + 1)` loop: 64 deopts at the Get,
        // then interpreted for the rest of the run). Served only from the
        // pristine `%Function.prototype%` slot proof; an own shadow, a custom
        // or foreign-realm prototype, or a replaced slot still deopts.
        HeapObj::Func(_) | HeapObj::Closure { .. } | HeapObj::Native(_) | HeapObj::Bound { .. }
            if matches!(key.as_str(), "call" | "apply" | "bind") =>
        {
            return match vm.fn_call_apply_bits(obj, key) {
                Some(bits) => bits,
                None => crate::codegen::PROP_VIA_IC,
            };
        }
        _ => return crate::codegen::PROP_VIA_IC, // no cache holds these
    };
    let version = vm.heap.version_of(idx);
    if !vm.jit.direct_miss_active(site_idx) {
        if let Some(e) = crate::codegen::IcEntry::own(obj_bits, vals_ptr, version, slot) {
            if vm.jit.ic_thrashing(site_idx) && crate::codegen::ic_refill_gate_enabled() {
                vm.jit.ic_rot_bump(site_idx);
            } else {
                vm.jit.set_ic(site_idx, e);
            }
        }
    }
    // Record the resolution against the receiver's shape, so the next receiver
    // of the same layout skips the scan above. Only for an OWN data property on
    // a shaped object — a proto-chain or class resolution depends on more than
    // the receiver's own layout and is already guarded by hop versions.
    let (shaped_own_sh, shaped_writable, dict_cache_writable) = match vm.heap.get(idx) {
        HeapObj::Object(map)
            if map.attr_get(slot as usize).is_some_and(|a| !a.accessor) =>
        {
            let attr = map.attr_at(slot as usize);
            let w = !map.class_proto && attr.writable && plain_set_key;
            let sh = map.shape();
            if sh != crate::shape::DICT {
                (sh, w, None)
            } else if !val.is_uninitialized() {
                (crate::shape::DICT, false, Some(w))
            } else {
                (crate::shape::DICT, false, None)
            }
        }
        _ => (crate::shape::DICT, false, None),
    };
    if shaped_own_sh != crate::shape::DICT {
        shape_prop_memo_put(vm, shaped_own_sh, key_id, slot, shaped_writable);
        jit_shape_slot_put(vm, site_idx, shaped_own_sh, slot);
        if mir.shape == crate::shape::DICT {
            vm.heap.refresh_mirror(idx);
        }
        if vm.jit.direct_miss_active(site_idx) && crate::codegen::shape_ways_enabled() {
            vm.jit.fill_shape_pair(site_idx, shaped_own_sh, slot);
        }
    } else if let Some(w) = dict_cache_writable {
        dict_prop_memo_put(vm, idx, key_id, version, vals_ptr, slot, w);
    }
    val.bits()
}

/// Ceiling on the `(site, shape) -> slot` memo. Pure memo, so overflowing it
/// only costs the key scan it was avoiding.
#[cfg(jit_native)]
const JIT_SHAPE_SLOT_MAX: usize = 1 << 16;

/// One way of `Vm::jit_leaf_reads`: an inlined leaf body's `GetProp` with
/// the key `packed` (`jit_get_prop_leaf`'s) last found its key as the own
/// data property in `slot` of a receiver of hidden shape `shape`. An empty
/// way's `packed` is `u64::MAX`, which no key packs to (a function id and a
/// string index both below `u32::MAX`).
#[cfg(jit_native)]
#[derive(Clone, Copy)]
pub(crate) struct LeafRead {
    packed: u64,
    shape: u32,
    slot: u32,
}

#[cfg(jit_native)]
impl Default for LeafRead {
    fn default() -> Self {
        LeafRead {
            packed: u64::MAX,
            shape: crate::shape::DICT,
            slot: 0,
        }
    }
}

/// Ways of `Vm::jit_leaf_reads` (16 bytes each, allocated at the first fill).
#[cfg(jit_native)]
const LEAF_READ_WAYS: usize = 1024;

/// The way of `Vm::jit_leaf_reads` that holds the key `packed`.
#[cfg(jit_native)]
#[inline(always)]
fn leaf_read_way(packed: u64) -> usize {
    (packed.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 54) as usize & (LEAF_READ_WAYS - 1)
}

env_off_switch! {
    /// `ZIPP_NO_LEAF_READ_MEMO=1` resolves every inlined leaf body's property
    /// read by its key again (`jit_get_prop_leaf`), as before the memo.
    #[cfg(jit_native)]
    #[inline]
    fn leaf_read_memo_enabled() = "ZIPP_NO_LEAF_READ_MEMO"
}

/// Win64 helper: a SITE-FREE named property read, for a `GetProp` inside an
/// INLINED LEAF BODY.
///
/// The leaf inliner previously had no `GetProp` at all, so a plain
/// `function f(o) { return o._v + 1; }` was `(not leaf-eligible)` and a hot loop
/// calling it paid a full frame call per iteration — measured at **30.1ns against
/// 7.0ns** for the identical body written as a method, which the METHOD inliner
/// does inline. That is the single commonest call shape in the language taking the
/// slowest path (B73).
///
/// Site-FREE on purpose, exactly like `jit_get_index` which the leaf emitter
/// already uses: an inlined body has no inline-cache site of its own, and giving it
/// one would mean growing `ic_table` past what `reserve_ic_sites` reserved for the
/// region — the table's base is pinned in a callee-saved register for the whole
/// native run, so it must not move. No IC also means no `(site, shape)` memo, which
/// is fine: B72 measured that memo as a PESSIMISATION for maps below
/// `PROP_INDEX_THRESHOLD`, and a leaf's receiver is usually a small object.
///
/// `packed = (callee_func_id << 32) | name_idx` — the CALLEE's id and its own
/// string-constant index, since the body's ops carry the callee's numbering.
///
/// Returns the value bits, or `SELF_CALL_DEOPT` for anything the interpreter must
/// do instead. Deopting re-runs the WHOLE call from the call ip, which is sound
/// because `callee_leaf_ok` admits `GetProp` only before a committed effect.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_get_prop_leaf(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    packed: u64,
) -> u64 {
    let obj = Value::from_bits(obj_bits);
    if !obj.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: exclusive view; the running region holds no conflicting borrow.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = obj.heap_index();
    // The slot this key was last read at, for a receiver of the same shape:
    // a shape fixes its keys and their attributes, so the slot holds the
    // same own data property. Ahead of resolving the key's string and
    // scanning the receiver's keys for it, which was three quarters of a
    // loop calling `(a, o) => a.x * o.x + a.y * o.y + a.z * o.z`.
    let way = leaf_read_way(packed);
    if let Some(m) = vm.jit_leaf_reads.get(way) {
        if m.packed == packed && vm.deferred_ns_state.is_empty() {
            let mir = vm.heap.hot_mirror_of(idx);
            if mir.shape == m.shape && mir.shape != crate::shape::DICT && crate::heap::fid_mirror_plain(mir.fid) {
                // SAFETY: settled mirror shape matches the memoized own-data slot.
                return unsafe { *(mir.vals as *const Value).add(m.slot as usize) }.bits();
            }
            if mir.shape == crate::shape::DICT && vm.ic_obj_ok(idx) {
                if let HeapObj::Object(map) = vm.heap.get(idx) {
                    if map.shape() == m.shape {
                        return map.val_at(m.slot as usize).bits();
                    }
                }
            }
        }
    }
    let func_id = (packed >> 32) as u32;
    let name_idx = packed as u32;
    // `vm.func`, not `program.functions[..]` — the callee can be an eval function
    // (the M1.3 lesson).
    let key = &vm.func(func_id as usize).string_constants[name_idx as usize];
    // Same exclusions as the interpreter IC: a private name needs brand checks, and
    // an exotic receiver has live semantics layered over its ObjMap.
    if is_private_key(key) || !vm.deferred_ns_state.is_empty() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // Non-configurable / intrinsic `.length` on String, Cons, Array, and
    // TypedArray receivers inside leaf-inlined bodies (e.g. LinkeDOM
    // `Tokenizer.prototype.shouldContinue`'s `this.buffer.length`, webforai's
    // `blocks[i].text.length`). Checked before `prop_key_id` and pins the
    // ASCII string mirror so subsequent inline `emit_arr_mirror_len` checks
    // execute with zero FFI.
    if key == "length" {
        match vm.heap.get(idx) {
            HeapObj::Str(s) => {
                let bits = len_value(s.units()).bits();
                vm.heap.pin_ascii_str_mirror(idx, false);
                return bits;
            }
            HeapObj::Cons { len, .. } => return len_value(*len).bits(),
            HeapObj::Array(items) => {
                if vm.arguments_objs.contains_key(&idx) {
                    return crate::codegen::SELF_CALL_DEOPT;
                }
                let n = vm
                    .array_js_len
                    .get(&idx)
                    .map_or(items.len(), |&n| n as usize);
                return len_value(n).bits();
            }
            HeapObj::TypedArray { .. } => {
                return match vm.ta_length_fast(idx) {
                    Some(n) => len_value(n).bits(),
                    None => crate::codegen::SELF_CALL_DEOPT,
                };
            }
            _ => {}
        }
    }
    let key_id = vm.prop_key_id(func_id, name_idx);
    // Fast polymorphic hot-mirror own-data/absent lookup ahead of `ic_obj_ok`
    // and `Box<ObjMap>` deref (handles TypeScript/Babel AST leaf helpers called
    // across dozens of distinct shapes).
    let mir = vm.heap.hot_mirror_of(idx);
    if mir.shape != crate::shape::DICT && crate::heap::fid_mirror_plain(mir.fid) {
        match vm.own_slot_probe(mir.shape, key) {
            crate::vm::ic::OwnSlotProbe::Data(slot, writable) => {
                shape_prop_memo_put(vm, mir.shape, key_id, slot, writable);
                if leaf_read_memo_enabled() {
                    if vm.jit_leaf_reads.is_empty() {
                        vm.jit_leaf_reads =
                            vec![LeafRead::default(); LEAF_READ_WAYS].into_boxed_slice();
                    }
                    vm.jit_leaf_reads[way] = LeafRead {
                        packed,
                        shape: mir.shape,
                        slot,
                    };
                }
                // SAFETY: settled mirror shape proves `vals` is live and holds `slot`.
                return unsafe { *(mir.vals as *const Value).add(slot as usize) }.bits();
            }
            crate::vm::ic::OwnSlotProbe::Miss if mir.fid == crate::heap::FID_MIRROR_NONE => {
                let raw_proto = vm.proto_of.raw_bits(idx);
                if raw_proto == 0 {
                    if vm.obj_proto_lacks_key(key) {
                        shape_prop_memo_put(
                            vm,
                            mir.shape,
                            key_id,
                            crate::vm::SHAPE_PROP_ABSENT,
                            false,
                        );
                        return Value::UNDEFINED.bits();
                    }
                } else if !Value::from_bits(raw_proto).is_heap() {
                    // A null prototype: this read is `undefined` whatever
                    // %Object.prototype% holds. The memo is keyed by shape
                    // alone, though, and an ordinary object of the same shape
                    // inherits from %Object.prototype%, so the entry may say
                    // "absent" only when that has no such key either: a read
                    // of `valueOf` on `{a, b}` answered `undefined` after one
                    // on `Object.create(null)` with `a` and `b` (the reader
                    // of the entry checks that prototype's version, not its
                    // keys).
                    if vm.obj_proto_lacks_key(key) {
                        shape_prop_memo_put(
                            vm,
                            mir.shape,
                            key_id,
                            crate::vm::SHAPE_PROP_ABSENT,
                            false,
                        );
                    }
                    return Value::UNDEFINED.bits();
                } else if idx != vm.global_this && vm.realm_global_objs.is_empty() {
                    let first_proto = Value::from_bits(raw_proto).heap_index();
                    if let Some(bits) = es5_proto_memo_get(vm, first_proto, key_id) {
                        shape_prop_memo_put(
                            vm,
                            mir.shape,
                            key_id,
                            crate::vm::SHAPE_PROP_ES5_PROTO,
                            false,
                        );
                        return bits;
                    }
                }
            }
            crate::vm::ic::OwnSlotProbe::Miss
                if mir.fid >= crate::heap::FID_MIRROR_CLASS
                    && mir.fid != crate::heap::FID_MIRROR_NONE =>
            {
                let class = mir.fid & 0x7FFF_FFFF;
                if let Some(bits) = class_prop_memo_get(vm, class, key_id) {
                    shape_prop_memo_put(
                        vm,
                        mir.shape,
                        key_id,
                        crate::vm::SHAPE_PROP_CLASS_MISS,
                        false,
                    );
                    return bits;
                }
            }
            _ => {}
        }
    } else if mir.shape == crate::shape::DICT && crate::heap::fid_mirror_plain(mir.fid) {
        if let Some(bits) = dict_prop_memo_get(vm, idx, key_id) {
            return bits;
        }
    }
    if !vm.ic_obj_ok(idx) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // Own data property — the case this exists for.
    match vm.heap.get(idx) {
        HeapObj::Object(map) => {
            if let Some(s) = crate::vm::ic::own_pos_in(&vm.own_slot_cache, map, key) {
                if map.attr_at(s).accessor {
                    return crate::codegen::SELF_CALL_DEOPT; // getter runs user code
                }
                let (bits, shape) = (map.val_at(s).bits(), map.shape());
                if shape != crate::shape::DICT && leaf_read_memo_enabled() {
                    if vm.jit_leaf_reads.is_empty() {
                        vm.jit_leaf_reads = vec![LeafRead::default(); LEAF_READ_WAYS].into_boxed_slice();
                    }
                    vm.jit_leaf_reads[way] = LeafRead {
                        packed,
                        shape,
                        slot: s as u32,
                    };
                }
                return bits;
            }
            // Not own. Walk a PROVABLY clean prototype chain so a legitimately
            // inherited read (or a provably absent one) does not deopt on every
            // iteration — a leaf that deopted per call would drive the enclosing
            // region past `OSR_DEOPT_LIMIT` and get it evicted, which is the cliff
            // shape B69 fixed elsewhere. Anything unclean defers instead.
            if let Some(class) = map.class {
                let recv_shape = map.shape();
                let resolved = match vm.ic_walk(obj, key) {
                    crate::vm::ic::Walked::ClassMethod { class: c, callee } if c == class => {
                        Some((callee.bits(), 0usize, [(0u32, 0u32); 5]))
                    }
                    crate::vm::ic::Walked::ClassMiss {
                        class: c,
                        nhops,
                        hops,
                    } if c == class && nhops as usize <= 5 => {
                        Some((Value::UNDEFINED.bits(), nhops as usize, hops))
                    }
                    _ => None,
                };
                if let Some((bits, nhops, hops)) = resolved {
                    class_prop_memo_put(vm, class, key_id, &hops[..nhops], bits);
                    if recv_shape != crate::shape::DICT {
                        shape_prop_memo_put(
                            vm,
                            recv_shape,
                            key_id,
                            crate::vm::SHAPE_PROP_CLASS_MISS,
                            false,
                        );
                        vm.heap.refresh_mirror(idx);
                    }
                    return bits;
                }
                return crate::codegen::SELF_CALL_DEOPT; // class getter or deep chain
            }
            if map.is_ctor {
                // Ctor maps do not default to %Object.prototype% (see the
                // matching guard in `jit_get_prop_miss`).
                return crate::codegen::SELF_CALL_DEOPT;
            }
            let first_proto_custom = vm.proto_of.get_copied(idx).is_some_and(|p| p.is_heap());
            let mut cur = idx;
            let mut all_hops: [u32; 64] = [0; 64];
            let mut hops = 0usize;
            loop {
                let next = match vm.proto_of.get(&cur) {
                    Some(p) if p.is_heap() => p.heap_index(),
                    Some(_) => {
                        if first_proto_custom && hops >= 1 && vm.realm_global_objs.is_empty() {
                            es5_proto_memo_put(
                                vm,
                                all_hops[0],
                                key_id,
                                &all_hops[..hops],
                                0,
                                u32::MAX,
                            );
                        }
                        return Value::UNDEFINED.bits(); // explicit null proto
                    }
                    None => {
                        if vm.obj_proto == 0 || cur == vm.obj_proto {
                            if first_proto_custom && hops >= 1 && vm.realm_global_objs.is_empty() {
                                es5_proto_memo_put(
                                    vm,
                                    all_hops[0],
                                    key_id,
                                    &all_hops[..hops],
                                    0,
                                    u32::MAX,
                                );
                            }
                            return Value::UNDEFINED.bits(); // chain end, absent
                        }
                        vm.obj_proto
                    }
                };
                if hops >= 64 || !vm.ic_obj_ok(next) {
                    return crate::codegen::SELF_CALL_DEOPT;
                }
                let found_data = match vm.heap.get(next) {
                    HeapObj::Object(m2) if !m2.is_ctor && m2.class.is_none() => {
                        if let Some(i) = crate::vm::ic::own_pos_in(&vm.own_slot_cache, m2, key) {
                            if m2.attr_at(i).accessor {
                                return crate::codegen::SELF_CALL_DEOPT;
                            }
                            Some((m2.val_at(i), m2.vals_ptr_raw() as u64, i as u32))
                        } else {
                            None
                        }
                    }
                    _ => return crate::codegen::SELF_CALL_DEOPT, // exotic link
                };
                if let Some((v, holder_vals, holder_slot)) = found_data {
                    all_hops[hops] = next;
                    if first_proto_custom
                        && !v.is_uninitialized()
                        && vm.realm_global_objs.is_empty()
                    {
                        es5_proto_memo_put(
                            vm,
                            all_hops[0],
                            key_id,
                            &all_hops[..=hops],
                            holder_vals,
                            holder_slot,
                        );
                    }
                    return v.bits();
                }
                all_hops[hops] = next;
                hops += 1;
                cur = next;
            }
        }
        // Array/Str/TypedArray/… named reads (`.length`, index-ish keys, exotics)
        // all have their own semantics — the interpreter owns them.
        _ => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Win64 helper: the INLINE-CACHE MISS path for a JIT'd `SetProp`. Performs
/// `obj.<key> = val`, then (for a plain Object) fills inline-cache slot `site` so
/// later writes are call-free. Returns `0` (success — incl. a heap non-Object,
/// which no-ops, matching the interpreter) or `SELF_CALL_DEOPT` (null/undefined →
/// the interpreter throws). `packed = (func_id << 32) | name_idx`; `site_idx` is
/// the 5th argument (passed on the stack by the caller).
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
/// Nursery barrier for a NATIVE shape-way store (B178 SET): the emitted hit
/// commits `vals[slot] = val` call-free and then calls here ONLY when the
/// stored value is a heap Value (one tag compare filters the numeric
/// majority). Runs the ordinary value-grain barrier; infallible by design —
/// the store is already committed, so nothing here may deopt. The gcoracle
/// accounting is skipped exactly as identity-way IC-HIT stores skip it.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_shape_set_barrier(
    vm: *mut core::ffi::c_void,
    holder_idx: u32,
    val_bits: u64,
) -> u64 {
    // SAFETY: exclusive view; the running native frame holds no conflicting
    // borrow (same contract as every jit_* helper in this file).
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.heap
        .write_barrier_val(holder_idx, Value::from_bits(val_bits));
    0 // Also the success result for tail calls from the store stub.
}

/// Prototype hops an [`AddWay`] / `jit_class_read_fill` / `set_index` proof may walk
/// (deep DOM hierarchies like `HTMLHeadingElement -> ... -> EventTarget -> Object.prototype`
/// reach 9+ hops; all hops are stamped via `Heap::guard_version` + `chain_epoch`).
const ADD_WAY_HOPS: usize = 16;

/// Direct-mapped polymorphic property-append memo size (`Vm::jit_add_memo`).
#[cfg(jit_native)]
const JIT_ADD_MEMO_SLOTS: usize = 4096;

/// Sites an add way is kept for; past it a site takes the miss path as before.
#[cfg(jit_native)]
const ADD_WAY_SITES_MAX: usize = 1 << 20;

/// One JIT `GetProp` site's last class-method read (`Vm::jit_class_reads`):
/// a receiver of class `class` and hidden shape `recv_shape` read `name`
/// (in function `func`) as the method `value`, resolved on the class chain
/// while the class was at version `ver` and `class_proto_epoch` at `epoch`.
/// The guards are the interpreter's `ClassMethod` hit's: the shape proves
/// the receiver still owns no such key, the version and epoch that the
/// member tables still describe the chain.
#[cfg(jit_native)]
#[derive(Clone, Copy, Default)]
pub(crate) struct ClassRead {
    func: u32,
    name: u32,
    /// `shape::DICT` (0) means identity-keyed (`recv_idx` + `recv_ver`) when
    /// `class != u32::MAX`, else empty memo (`class == 0 && ver == 0 && recv_ver == 0 && nhops == 0` -> check `valid`).
    recv_shape: u32,
    recv_idx: u32,
    recv_ver: u32,
    class: u32,
    ver: u32,
    epoch: u32,
    nhops: u8,
    valid: bool,
    hops: [(u32, u32); 5],
    value: u64,
}

/// Fast hot-mirror / identity-version check for a class instance's cached
/// method or proved-absent read (`Walked::ClassMethod` / `Walked::ClassMiss`),
/// avoiding `Box<ObjMap>` dereferences and 12-level class inheritance walks.
#[cfg(jit_native)]
#[inline]
fn jit_class_read_hit_mirror(
    vm: &Vm,
    idx: u32,
    mir: crate::heap::HotMirror,
    site_idx: u32,
    func: u32,
    name: u32,
) -> Option<(u64, u32, u8, [(u32, u32); 5])> {
    let m = vm.jit_class_reads.get(site_idx as usize)?;
    if !m.valid || m.func != func || m.name != name {
        return None;
    }
    if mir.fid != (crate::heap::FID_MIRROR_CLASS | m.class) {
        return None;
    }
    if m.recv_shape != crate::shape::DICT {
        if mir.shape != m.recv_shape {
            return None;
        }
    } else if idx != m.recv_idx || vm.heap.version_of(idx) != m.recv_ver {
        return None;
    }
    if vm.heap.version_of(m.class) != m.ver || vm.class_proto_epoch != m.epoch {
        return None;
    }
    if m.nhops != 0 {
        for &(h_idx, h_ver) in &m.hops[..m.nhops as usize] {
            if vm.heap.version_of(h_idx) != h_ver {
                return None;
            }
        }
    }
    Some((m.value, m.class, m.nhops, m.hops))
}

/// The method/absent-read a site's memo names for the class instance `idx`, if
/// every guard still holds (fallback when mirror was stale/invalidated).
#[cfg(jit_native)]
#[inline]
fn jit_class_read_hit(vm: &Vm, idx: u32, site_idx: u32, func: u32, name: u32) -> Option<u64> {
    let m = vm.jit_class_reads.get(site_idx as usize)?;
    if !m.valid || m.func != func || m.name != name {
        return None;
    }
    if vm.heap.version_of(m.class) != m.ver || vm.class_proto_epoch != m.epoch {
        return None;
    }
    let matched = if m.recv_shape != crate::shape::DICT {
        matches!(
            vm.heap.get(idx),
            HeapObj::Object(map) if map.class == Some(m.class) && map.shape() == m.recv_shape
        )
    } else {
        idx == m.recv_idx && vm.heap.version_of(idx) == m.recv_ver
    };
    if !matched {
        return None;
    }
    if m.nhops != 0 {
        for &(h_idx, h_ver) in &m.hops[..m.nhops as usize] {
            if vm.heap.version_of(h_idx) != h_ver {
                return None;
            }
        }
    }
    Some(m.value)
}

/// A class instance's read of a key it does not own: a method on its class
/// chain (`Walked::ClassMethod`) or a proved-absent key (`Walked::ClassMiss`)
/// is answered directly and memoised for both shaped and DICT class instances;
/// getters and exotic chains still route to the interpreter-IC slow helper.
#[cfg(jit_native)]
fn jit_class_read_fill(vm: &mut Vm, obj: Value, key: &str, site_idx: u32, func: u32, name: u32) -> u64 {
    let idx = obj.heap_index();
    let (class, recv_shape) = match vm.heap.get(idx) {
        HeapObj::Object(map) => match map.class {
            Some(c) => (c, map.shape()),
            None => return crate::codegen::PROP_VIA_IC,
        },
        _ => return crate::codegen::PROP_VIA_IC,
    };
    let (value_bits, nhops, hops) = match vm.ic_walk(obj, key) {
        crate::vm::ic::Walked::ClassMethod { class: c, callee } if c == class => {
            (callee.bits(), 0u8, [(0u32, 0u32); 5])
        }
        crate::vm::ic::Walked::ClassMiss {
            class: c,
            nhops,
            hops,
        } if c == class && nhops as usize <= 5 => (Value::UNDEFINED.bits(), nhops, hops),
        crate::vm::ic::Walked::ClassGetter { class: c, getter } => {
            if c == class && recv_shape != crate::shape::DICT {
                let key_id = vm.prop_key_id(func, name);
                class_prop_memo_put_getter(vm, recv_shape, class, key_id, getter.bits());
            }
            if recv_shape != crate::shape::DICT
                && jit_acc_route_enabled()
                && vm.jit_acc_route.len() < JIT_SHAPE_SLOT_MAX
            {
                vm.jit_acc_route.insert((site_idx, recv_shape));
            }
            return crate::codegen::PROP_VIA_IC;
        }
        _ => {
            // Deep class chains (>5 hops, e.g. LinkeDOM HTMLHeadingElement..EventTarget)
            // and `proto_dirty` live prototype chains (`ClassLookup::Live`) cannot fit
            // in 5-hop `IcEntry::ClassMiss`, but CAN populate the x86-64 `class_prop_memo`
            // (guarded by `class_proto_epoch` + `class_ver` + `Heap::chain_epoch`).
            // Exclude `"constructor"`: an unmaterialized class prototype still owns its
            // own `constructor` back-reference, which `class_instance_live_proto` skips.
            if !vm.class_inst_has_proto(idx) && !is_private_key(key) && key != "constructor" {
                let mut cur = class;
                let mut pure_chain = true;
                loop {
                    let HeapObj::Class(c) = vm.heap.get(cur) else {
                        pure_chain = false;
                        break;
                    };
                    if c.extends_null || (cur == class && c.reproto_instances) {
                        pure_chain = false;
                        break;
                    }
                    match c.parent {
                        None => break,
                        Some(p) if matches!(vm.heap.get(p), HeapObj::Class(_)) => cur = p,
                        Some(_) => {
                            pure_chain = false;
                            break;
                        }
                    }
                }
                if pure_chain {
                    let live_start = match vm.class_member_lookup(idx, class, key) {
                        crate::vm::props::ClassLookup::Miss => {
                            Some(vm.class_instance_live_proto(idx, class))
                        }
                        crate::vm::props::ClassLookup::Live(pv) => Some(pv),
                        _ => None,
                    };
                    if let Some(mut next) = live_start {
                        let mut hops16 = [(0u32, 0u32); ADD_WAY_HOPS];
                        let mut n = 0usize;
                        let mut found_val: Option<Value> = None;
                        let mut found_getter: Option<Value> = None;
                        let mut ok = true;
                        while next.is_heap() {
                            let h = next.heap_index();
                            if n == hops16.len() || !vm.ic_obj_ok(h) {
                                ok = false;
                                break;
                            }
                            let HeapObj::Object(m) = vm.heap.get(h) else {
                                ok = false;
                                break;
                            };
                            if m.is_ctor || m.class.is_some() {
                                ok = false;
                                break;
                            }
                            hops16[n] = (h, vm.heap.version_of(h));
                            n += 1;
                            if let Some(slot) = m.pos(key) {
                                let attr = m.attr_at(slot);
                                if attr.accessor {
                                    let g = m.val_at(slot);
                                    if g != Value::UNDEFINED {
                                        found_getter = Some(g);
                                    } else {
                                        found_val = Some(Value::UNDEFINED);
                                    }
                                } else {
                                    let v = m.val_at(slot);
                                    if v.is_uninitialized() {
                                        ok = false;
                                    } else if attr.writable && !(crate::heap::CHAIN_STAMPS
                                        && m.class_proto
                                        && vm.class_proto_owner.contains_key(&h)
                                        && vm.prototypes.get(&class) == Some(&hops16[0].0))
                                    {
                                        // Memoize a writable slot only when the walk
                                        // includes the receiver's own prototype and
                                        // the holder reports value-only writes to
                                        // note_class_proto_mutation. A skipped class
                                        // could later materialize and shadow the slot.
                                        return v.bits();
                                    } else {
                                        found_val = Some(v);
                                    }
                                }
                                break;
                            }
                            next = match vm.proto_of.get_copied(h) {
                                Some(p) => p,
                                None if vm.obj_proto == 0 || h == vm.obj_proto => Value::NULL,
                                None => Value::heap(vm.obj_proto),
                            };
                        }
                        if ok {
                            let key_id = vm.prop_key_id(func, name);
                            if let Some(g) = found_getter {
                                if recv_shape != crate::shape::DICT {
                                    class_prop_memo_put_getter_hops(
                                        vm,
                                        recv_shape,
                                        class,
                                        key_id,
                                        &hops16[..n],
                                        g.bits(),
                                    );
                                    if jit_acc_route_enabled()
                                        && vm.jit_acc_route.len() < JIT_SHAPE_SLOT_MAX
                                    {
                                        vm.jit_acc_route.insert((site_idx, recv_shape));
                                    }
                                }
                                return crate::codegen::PROP_VIA_IC;
                            }
                            let val_bits = found_val.unwrap_or(Value::UNDEFINED).bits();
                            class_prop_memo_put(vm, class, key_id, &hops16[..n], val_bits);
                            if recv_shape != crate::shape::DICT {
                                shape_prop_memo_put(
                                    vm,
                                    recv_shape,
                                    key_id,
                                    crate::vm::SHAPE_PROP_CLASS_MISS,
                                    false,
                                );
                                vm.heap.refresh_mirror(idx);
                            } else {
                                let ver = vm.heap.version_of(idx);
                                dict_prop_memo_put(
                                    vm,
                                    idx,
                                    key_id,
                                    ver,
                                    0,
                                    crate::vm::SHAPE_PROP_CLASS_MISS,
                                    false,
                                );
                            }
                            return val_bits;
                        }
                    }
                }
            }
            return crate::codegen::PROP_VIA_IC;
        }
    };
    let key_id = vm.prop_key_id(func, name);
    class_prop_memo_put(vm, class, key_id, &hops[..nhops as usize], value_bits);
    if recv_shape != crate::shape::DICT {
        shape_prop_memo_put(
            vm,
            recv_shape,
            key_id,
            crate::vm::SHAPE_PROP_CLASS_MISS,
            false,
        );
    } else {
        let ver = vm.heap.version_of(idx);
        dict_prop_memo_put(
            vm,
            idx,
            key_id,
            ver,
            0,
            crate::vm::SHAPE_PROP_CLASS_MISS,
            false,
        );
    }
    if class_read_memo_enabled() {
        if recv_shape != crate::shape::DICT {
            vm.heap.refresh_mirror(idx);
        }
        let s = site_idx as usize;
        if vm.jit_class_reads.len() <= s {
            vm.jit_class_reads.resize(s + 1, ClassRead::default());
        }
        vm.jit_class_reads[s] = ClassRead {
            func,
            name,
            recv_shape,
            recv_idx: idx,
            recv_ver: vm.heap.version_of(idx),
            class,
            ver: vm.heap.version_of(class),
            epoch: vm.class_proto_epoch,
            nhops,
            valid: true,
            hops,
            value: value_bits,
        };
    }
    value_bits
}

env_off_switch! {
    /// `ZIPP_NO_CLASS_READ_MEMO=1` sends every class-method read in compiled
    /// code through the interpreter-IC slow helper, as before the memo.
    #[cfg(jit_native)]
    #[inline]
    fn class_read_memo_enabled() = "ZIPP_NO_CLASS_READ_MEMO"
}

/// One JIT `SetProp` site's last proved append (`Vm::jit_add_ways`): adding
/// the site's key to a plain, extensible, classless object of shape `before`
/// reached shape `after`, and the receiver's prototype chain (`proto`, then
/// `hops` with the versions they had) held no setter and no read-only data
/// property of that name. A constructor's `this.x = v` appends to a new object
/// on every call: no identity or shape way can serve it, and each one walked
/// the chain, scanned the keys, looked the transition up and refilled the
/// site's caches again.
///
/// A hit rechecks everything live: the receiver's kind, shape, flags and
/// [[Prototype]] identity, and every hop's version. A hop's version moves when
/// a key is added to it or redefined, when its own [[Prototype]] is replaced,
/// and when its slot is freed, which is what the interpreter's chain caches
/// and the JIT's hop ways already rely on.
#[cfg(jit_native)]
#[derive(Clone, Copy, Default)]
pub(crate) struct AddWay {
    pub(crate) func: u32,
    name: u32,
    /// `shape::DICT` (0) marks an empty way.
    before: u32,
    pub(crate) after: u32,
    /// The receiver's [[Prototype]] as a heap index, `u32::MAX` for null.
    /// Unused for a class instance, whose prototype is its class's.
    proto: u32,
    /// The receiver's class, `u32::MAX` for a plain object; for a class
    /// instance, the class's version and `class_proto_epoch` when no member of
    /// its chain declared the key (`class_add_proof`).
    class: u32,
    class_ver: u32,
    epoch: u32,
    /// `Heap::chain_epoch` after marking all walked prototype hops with
    /// `Heap::guard_version` (when `has_chain` is true).
    chain_epoch: u32,
    /// `after` has a shared key list (`shape_key_plan`) for the append to take.
    planned: bool,
    has_chain: bool,
}

/// Direct-mapped polymorphic property-append memo entry (`Vm::jit_add_memo`),
/// keyed by `(before, owner, key_id, is_class)`. Serves polymorphic constructors
/// (`Node`, `Element`, `HTMLElement`) both inline in `emit_mega_set_prop_stub`
/// (when `plan_bits != 0`) and in `jit_add_way_hit` without thrashing 1-way
/// `jit_add_ways`. 64 bytes (one cache line, `shl rax, 6`).
#[cfg(jit_native)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct AddMemoEntry {
    pub(crate) before: u32,
    pub(crate) owner: u32,
    pub(crate) key_id: u32,
    pub(crate) after: u32,
    pub(crate) class_ver: u32,
    pub(crate) epoch: u32,
    pub(crate) chain_epoch: u32,
    pub(crate) slot: u32,
    pub(crate) plan_bits: u64,
    pub(crate) flags: u8, // bit 0: is_class, bit 1: has_chain, bit 2: planned
    pub(crate) _pad: [u8; 23],
}

#[cfg(jit_native)]
#[inline(always)]
fn add_memo_slot(before: u32, owner: u32, key_id: u32) -> usize {
    let h = before.wrapping_mul(0x9E37_79B1)
        ^ owner.wrapping_mul(0x85EB_CA77)
        ^ key_id.wrapping_mul(0xC2B2_AE35);
    (h.wrapping_mul(0x27D4_EB2F) >> 20) as usize & (JIT_ADD_MEMO_SLOTS - 1)
}

#[cfg(jit_native)]
#[inline]
fn inline_add_plan_info(vm: &Vm, before: u32, after: u32, planned: bool) -> (u32, u64) {
    if !planned || !crate::bytecode::plan_borrow_enabled() {
        return (0, 0);
    }
    let Some(plan) = vm.shape_key_plans.get(after as usize).and_then(Option::as_ref) else {
        return (0, 0);
    };
    let n = plan.len();
    if plan.has_element_key()
        || !(1..=32).contains(&n)
        || crate::shape::len(before) as usize != n - 1
    {
        return (0, 0);
    }
    ((n - 1) as u32, crate::bytecode::PlanHandle::borrowed_bits(plan))
}

#[cfg(jit_native)]
#[inline]
fn jit_add_memo_put(vm: &mut Vm, key_id: u32, w: &AddWay) {
    if key_id == 0 || w.before == crate::shape::DICT || w.after == crate::shape::DICT {
        return;
    }
    if vm.jit_add_memo.is_empty() {
        vm.jit_add_memo = vec![AddMemoEntry::default(); JIT_ADD_MEMO_SLOTS];
        vm.jit_add_memo_raw = vm.jit_add_memo.as_ptr() as usize;
    }
    let is_class = w.class != u32::MAX;
    let owner = if is_class { w.class } else { w.proto };
    let (slot, plan_bits) = inline_add_plan_info(vm, w.before, w.after, w.planned);
    let idx = add_memo_slot(w.before, owner, key_id);
    vm.jit_add_memo[idx] = AddMemoEntry {
        before: w.before,
        owner,
        key_id,
        after: w.after,
        class_ver: w.class_ver,
        epoch: w.epoch,
        chain_epoch: w.chain_epoch,
        slot,
        plan_bits,
        flags: (is_class as u8) | ((w.has_chain as u8) << 1) | ((w.planned as u8) << 2),
        _pad: [0; 23],
    };
}

/// Sets of `Vm::add_run_memo`, two entries each (the emitted probe shifts by
/// these: `Emit::emit_add_run`).
#[cfg(jit_native)]
const ADD_RUN_SETS: usize = 2048;
/// Proof calls a site may make with nothing proved before it is given up,
/// and the calls it may make in all: what bounds a run that is never an
/// append (an overwrite among its stores), a class whose every instance has
/// a [[Prototype]] of its own, and a set whose entries evict each other.
#[cfg(jit_native)]
const ADD_RUN_BARREN_CALLS: u32 = 32;
#[cfg(jit_native)]
const ADD_RUN_MAX_CALLS: u32 = 8192;

/// One proof of a fused run of appends (`Op::AddRun`), or the note that it
/// was not proved (`plan_bits` 0), for a site and a receiver's shape before
/// the run and its owner: a class instance's class, else the object's own
/// [[Prototype]]. 64 bytes: the emitted probe reads these offsets.
#[cfg(jit_native)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct AddRunEntry {
    /// The `AddRunSite`'s address; 0 in an empty entry.
    pub(crate) site: u64,
    /// The shape before the run, and the owner above it: the class's fid
    /// word (bit 31 set), or the [[Prototype]]'s heap index (bit 31 clear).
    pub(crate) mirror: u64,
    /// The shape after the last store.
    pub(crate) after: u32,
    pub(crate) class_ver: u32,
    pub(crate) epoch: u32,
    pub(crate) chain_epoch: u32,
    /// The borrowed handle of `after`'s key list.
    pub(crate) plan_bits: u64,
    /// The properties the receiver has before the run.
    pub(crate) n0: u32,
    /// Bit 0: some store's proof walked past the classes (`chain_epoch` is
    /// checked). Set in a note, whose reason may lie anywhere. Bit 1
    /// (`ADD_RUN_PLAIN`): the owner is a [[Prototype]], so only the chain
    /// is checked; bit 0 is then set too.
    pub(crate) flags: u8,
    pub(crate) _pad: [u8; 19],
}

#[cfg(jit_native)]
const _: () = {
    assert!(core::mem::size_of::<AddRunEntry>() == 64);
    assert!(core::mem::offset_of!(AddRunEntry, site) == 0);
    assert!(core::mem::offset_of!(AddRunEntry, mirror) == 8);
    assert!(core::mem::offset_of!(AddRunEntry, after) == 16);
    assert!(core::mem::offset_of!(AddRunEntry, class_ver) == 20);
    assert!(core::mem::offset_of!(AddRunEntry, epoch) == 24);
    assert!(core::mem::offset_of!(AddRunEntry, chain_epoch) == 28);
    assert!(core::mem::offset_of!(AddRunEntry, plan_bits) == 32);
    assert!(core::mem::offset_of!(AddRunEntry, n0) == 40);
    assert!(core::mem::offset_of!(AddRunEntry, flags) == 44);
    assert!(ADD_RUN_SETS == 1 << 11);
};

/// `AddRunEntry::flags`: the owner is the object's [[Prototype]].
#[cfg(jit_native)]
pub(crate) const ADD_RUN_PLAIN: u8 = 2;

/// A site's share of its set's hash.
#[cfg(jit_native)]
#[inline(always)]
pub(crate) fn add_run_salt(site: u64) -> u32 {
    ((site >> 4) as u32).wrapping_mul(0xC2B2_AE35)
}

/// The set of a site and a mirror word, as the emitted probe computes it.
#[cfg(jit_native)]
#[inline(always)]
fn add_run_set(site: u64, mirror: u64) -> usize {
    let h = (mirror as u32).wrapping_mul(0x9E37_79B1)
        ^ ((mirror >> 32) as u32).wrapping_mul(0x85EB_CA77)
        ^ add_run_salt(site);
    (h.wrapping_mul(0x27D4_EB2F) >> 21) as usize
}

/// The chain of a plain object's append of `key`: the objects from its
/// [[Prototype]] down to the one that holds a writable data property of that
/// name, or to the end, in `hops`. `None` when a setter or a read-only
/// property governs the store, when an object of the chain is not an
/// ordinary one, or when there are more of them than `hops` takes: what
/// `jit_set_prop_miss_cold` asks before it records an add way.
#[cfg(jit_native)]
fn plain_add_chain(vm: &Vm, idx: u32, key: &str, hops: &mut [u32]) -> Option<usize> {
    let mut cur = idx;
    let mut n = 0usize;
    loop {
        let next = match vm.proto_of.get(&cur) {
            Some(p) if p.is_heap() => p.heap_index(),
            Some(_) => return Some(n),
            None if vm.obj_proto == 0 || cur == vm.obj_proto => return Some(n),
            None => vm.obj_proto,
        };
        if n == hops.len() || !vm.ic_obj_ok(next) {
            return None;
        }
        hops[n] = next;
        n += 1;
        match vm.heap.get(next) {
            HeapObj::Object(m) if !m.is_ctor && m.class.is_none() => {
                if let Some(i) = crate::vm::ic::own_pos_in(&vm.own_slot_cache, m, key) {
                    return m.is_writable_data_at(i).then_some(n);
                }
            }
            _ => return None,
        }
        cur = next;
    }
}

/// What a fused run of appends to `idx`, an instance of `class` (or, with
/// none, an object with a [[Prototype]] of its own) with shape `before`,
/// leads to: the last shape, its key list's borrowed handle, and
/// whether any store's proof walked past the classes. `None` when some
/// store is not a plain append there.
///
/// Each store is proved as its own slow path proves it (`jit_set_prop_miss`
/// for a name, `jit_set_index` for a symbol), for the shape the stores
/// before it lead to: the key is one the path takes (not `__proto__`, an
/// index, a private name), the instance does not hold it, no earlier store
/// of the run adds it, no member table of the class chain declares it and
/// the ordinary chain past the tables holds no setter and no read-only
/// property of that name (`Vm::class_add_chain`, whose hops are put under
/// the chain epoch's watch as the paths put them), and the shape after it
/// has a key list an object may borrow, with the value's slot where the
/// run puts it (`inline_add_plan_info`).
#[cfg(jit_native)]
fn add_run_proof(
    vm: &mut Vm,
    idx: u32,
    class: Option<u32>,
    before: u32,
    keys: &[crate::codegen::AddRunKey],
) -> Option<(u32, u64, bool)> {
    use crate::codegen::AddRunKey;
    let n0 = crate::shape::len(before);
    let data = crate::shape::attr_bits(true, true, true, false);
    let mut shape = before;
    let mut plan_bits = 0u64;
    let mut chain = false;
    let mut seen: Vec<String> = Vec::with_capacity(keys.len());
    for (k, key) in keys.iter().enumerate() {
        let text: String = match key {
            AddRunKey::Named(name) => {
                let first = *name.as_bytes().first()?;
                if first.is_ascii_digit()
                    || first == b'-'
                    || name.starts_with("@@")
                    || matches!(&**name, "__proto__" | "caller" | "arguments")
                {
                    return None;
                }
                name.to_string()
            }
            AddRunKey::Symbol(kidx) => match vm.heap.get(*kidx) {
                HeapObj::Symbol { prop_key, .. } => prop_key.to_string(),
                _ => return None,
            },
        };
        let held = match vm.heap.get(idx) {
            HeapObj::Object(m) => crate::vm::ic::own_pos_in(&vm.own_slot_cache, m, &text).is_some(),
            _ => return None,
        };
        if held || seen.contains(&text) {
            return None;
        }
        let n = if let Some(class) = class {
            let mut hops = [(0u32, 0u32); ADD_WAY_HOPS];
            let n = vm.class_add_chain(idx, class, &text, &mut hops)?;
            for &(h, _) in &hops[..n] {
                vm.heap.guard_version(h);
            }
            n
        } else {
            let mut hops = [0u32; ADD_WAY_HOPS];
            let n = plain_add_chain(vm, idx, &text, &mut hops)?;
            for &h in &hops[..n] {
                vm.heap.guard_version(h);
            }
            n
        };
        chain |= n != 0;
        let after = crate::shape::add(shape, &text, data);
        if after == crate::shape::DICT {
            return None;
        }
        shape_key_plan(vm, after)?;
        let (slot, bits) = inline_add_plan_info(vm, shape, after, true);
        if bits == 0 || slot != n0 + k as u32 {
            return None;
        }
        shape = after;
        plan_bits = bits;
        seen.push(text);
    }
    Some((shape, plan_bits, chain))
}

/// The proof of a fused run of appends for `obj` as it is now
/// (`add_run_proof`), recorded in `Vm::add_run_memo`: the entry's address,
/// or 0 when the run is not proved. When the reason is the class or the
/// shape, not this one object, a note of that is left in the memo, so the
/// emitted code does not ask again while the class and the epochs stand.
///
/// Reads the heap; writes the memo, the site's counters, shapes and their
/// key lists, and the chain's watch marks: no allocation in the heap, no
/// call into JS, nothing a collection could see.
///
/// # Safety
/// `vm` is a valid `*mut Vm` with no conflicting borrow, and `site` the
/// address of an `AddRunSite` (leaked by the body that passes it).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_add_run_prove(vm: *mut core::ffi::c_void, obj_bits: u64, site: u64) -> u64 {
    use core::sync::atomic::Ordering::Relaxed;
    // SAFETY: as documented.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // SAFETY: as documented; the site is never freed.
    let s = unsafe { &*(site as *const crate::codegen::AddRunSite) };
    let calls = s.calls.load(Relaxed).saturating_add(1);
    s.calls.store(calls, Relaxed);
    if calls >= ADD_RUN_MAX_CALLS || (calls >= ADD_RUN_BARREN_CALLS && s.proved.load(Relaxed) == 0) {
        s.dead.store(1, Relaxed);
    }
    let obj = Value::from_bits(obj_bits);
    if !obj.is_heap() {
        return 0;
    }
    let idx = obj.heap_index();
    let (before, class) = match vm.heap.get(idx) {
        HeapObj::Object(m)
            if m.extensible
                && !m.is_ctor
                && !m.class_proto
                && m.shape() != crate::shape::DICT
                && (m.class.is_some() || crate::codegen::add_run_plain_enabled()) =>
        {
            (m.shape(), m.class)
        }
        _ => return 0,
    };
    if idx == vm.obj_proto
        || !vm.deferred_ns_state.is_empty()
        || !vm.ic_obj_ok(idx)
    {
        return 0;
    }
    let hot = vm.heap.hot_mirror_of(idx);
    if hot.shape != before {
        return 0;
    }
    let (owner, class_ver, plain) = match class {
        Some(class) => {
            let fid = crate::heap::class_mirror_fid(class);
            if fid == crate::heap::FID_MIRROR_NONE || hot.fid != fid || vm.class_inst_has_proto(idx) {
                return 0;
            }
            (fid, vm.heap.version_of(class), 0)
        }
        None => {
            // The object `new F()` made has `F.prototype`: one with none of
            // its own in the table keeps its separate stores.
            let proto = match vm.proto_of.get(&idx) {
                Some(p) if p.is_heap() => p.heap_index(),
                _ => return 0,
            };
            if hot.fid != crate::heap::FID_MIRROR_NONE || proto >> 31 != 0 {
                return 0;
            }
            (proto, 0, ADD_RUN_PLAIN)
        }
    };
    let mirror = u64::from(before) | (u64::from(owner) << 32);
    let epoch = vm.class_proto_epoch;
    let chain_epoch = vm.heap.chain_epoch;
    let n0 = crate::shape::len(before);
    let proof = add_run_proof(vm, idx, class, before, &s.keys);
    if vm.add_run_memo.is_empty() {
        vm.add_run_memo = vec![AddRunEntry::default(); 2 * ADD_RUN_SETS];
        vm.add_run_memo_raw = vm.add_run_memo.as_ptr() as usize;
    }
    let base = 2 * add_run_set(site, mirror);
    let same = |e: &AddRunEntry| e.site == site && e.mirror == mirror;
    match proof {
        Some((after, plan_bits, chain)) => {
            // Its own entry, else an empty one, else the first, with what
            // was there kept in the second.
            let at = if same(&vm.add_run_memo[base]) || vm.add_run_memo[base].site == 0 {
                base
            } else if same(&vm.add_run_memo[base + 1]) || vm.add_run_memo[base + 1].site == 0 {
                base + 1
            } else {
                vm.add_run_memo[base + 1] = vm.add_run_memo[base];
                base
            };
            vm.add_run_memo[at] = AddRunEntry {
                site,
                mirror,
                after,
                class_ver,
                epoch,
                chain_epoch,
                plan_bits,
                n0,
                // A plain object's chain has its [[Prototype]] at least.
                flags: u8::from(chain || plain != 0) | plain,
                _pad: [0; 19],
            };
            s.proved.store(s.proved.load(Relaxed).saturating_add(1), Relaxed);
            core::ptr::addr_of!(vm.add_run_memo[at]) as u64
        }
        None => {
            // Not proved, for a reason the class and the shape give: the
            // note of it, which the emitted code reads while the class and
            // the epochs stand. In its own entry or an empty one, else the
            // second, so a proof in the first is kept.
            let at = if same(&vm.add_run_memo[base]) || vm.add_run_memo[base].site == 0 {
                base
            } else {
                base + 1
            };
            vm.add_run_memo[at] = AddRunEntry {
                site,
                mirror,
                after: 0,
                class_ver,
                epoch,
                chain_epoch,
                plan_bits: 0,
                n0,
                flags: 1 | plain,
                _pad: [0; 19],
            };
            0
        }
    }
}

/// Direct-mapped Symbol-keyed class-instance property-append memo size (`Vm::sym_add_memo`).
/// `emit_keyed_memo_set_stub` indexes 4096 × 64B slots inline, so every build
/// with a JIT has that many, whatever its processor; elsewhere (WASM) 512
/// slots (32 KB) keep the footprint small while covering class hierarchies
/// like LinkeDOM.
#[cfg(any(target_arch = "x86_64", jit_native))]
const SYM_ADD_MEMO_SLOTS: usize = 4096;
#[cfg(not(any(target_arch = "x86_64", jit_native)))]
const SYM_ADD_MEMO_SLOTS: usize = 512;

/// Direct-mapped Symbol-keyed class-instance property-append memo entry
/// (`Vm::sym_add_memo`), keyed by `(before, class, kidx, kver)`. 64 bytes
/// (one cache line, `shl rax, 6`) for zero-FFI inline appends in
/// `emit_keyed_memo_set_stub`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct SymAddMemoEntry {
    pub(crate) before: u32,
    pub(crate) class: u32,
    pub(crate) kidx: u32,
    pub(crate) kver: u32,
    pub(crate) after: u32,
    pub(crate) class_ver: u32,
    pub(crate) epoch: u32,
    pub(crate) chain_epoch: u32,
    pub(crate) plan_bits: u64,
    pub(crate) slot: u32,
    /// Bit 0: the proof walked objects past the classes; bit 1: planned;
    /// bits 2-3: how many of those objects `hops` holds.
    pub(crate) flags: u8,
    pub(crate) _pad: [u8; 3],
    /// Those objects and their versions, for a build with no chain stamps
    /// (`heap::CHAIN_STAMPS`), where `chain_epoch` never moves.
    pub(crate) hops: [[u32; 2]; SYM_ADD_HOPS],
}

/// The objects past the classes an entry of `Vm::sym_add_memo` keeps: the
/// end of a class chain is `Object.prototype`, sometimes with one object
/// before it. A longer chain is not remembered where chains are not stamped.
const SYM_ADD_HOPS: usize = 2;

const _: () = assert!(core::mem::size_of::<SymAddMemoEntry>() == 64);

// The emitted probes take the top 12 bits of a 32-bit hash as the slot and
// check no bound: a smaller table would have them read past its end.
#[cfg(jit_native)]
const _: () = assert!(SYM_ADD_MEMO_SLOTS == 1 << 12 && JIT_ADD_MEMO_SLOTS == 1 << 12);

/// Whether the chain past the classes is as `e` recorded it: one compare of
/// the chain epoch where the build stamps chain objects, each object's
/// version where it does not. There the epoch never moves, and an entry
/// that trusted it kept appending after `Object.prototype`, or an object
/// under the classes, was given a setter or a read-only property of the key.
#[inline(always)]
fn sym_add_chain_stands(vm: &Vm, e: &SymAddMemoEntry) -> bool {
    if crate::heap::CHAIN_STAMPS {
        return vm.heap.chain_epoch == e.chain_epoch;
    }
    let n = (e.flags >> 2) as usize & 3;
    e.hops[..n.min(SYM_ADD_HOPS)]
        .iter()
        .all(|&[h, v]| vm.heap.version_of(h) == v)
}

#[inline(always)]
fn sym_add_memo_slot(before: u32, class: u32, kidx: u32) -> usize {
    let h = before.wrapping_mul(0x9E37_79B1)
        ^ class.wrapping_mul(0x85EB_CA77)
        ^ kidx.wrapping_mul(0xC2B2_AE35);
    (h.wrapping_mul(0x27D4_EB2F) >> 20) as usize & (SYM_ADD_MEMO_SLOTS - 1)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn sym_add_memo_put(
    vm: &mut Vm,
    before: u32,
    class: u32,
    kidx: u32,
    kver: u32,
    after: u32,
    class_ver: u32,
    epoch: u32,
    chain_epoch: u32,
    chain: &[(u32, u32)],
    planned: bool,
) {
    if before == crate::shape::DICT || after == crate::shape::DICT {
        return;
    }
    if !crate::heap::CHAIN_STAMPS && chain.len() > SYM_ADD_HOPS {
        return;
    }
    let has_chain = !chain.is_empty();
    let kept = chain.len().min(SYM_ADD_HOPS);
    let mut hops = [[0u32; 2]; SYM_ADD_HOPS];
    for (to, &(h, v)) in hops.iter_mut().zip(chain) {
        *to = [h, v];
    }
    if vm.sym_add_memo.is_empty() {
        vm.sym_add_memo = vec![SymAddMemoEntry::default(); SYM_ADD_MEMO_SLOTS];
        #[cfg(jit_native)]
        {
            vm.sym_add_memo_raw = vm.sym_add_memo.as_ptr() as usize;
        }
    }
    #[cfg(jit_native)]
    let (slot, plan_bits) = inline_add_plan_info(vm, before, after, planned);
    #[cfg(not(jit_native))]
    let (slot, plan_bits) = (0u32, 0u64);
    let idx = sym_add_memo_slot(before, class, kidx);
    vm.sym_add_memo[idx] = SymAddMemoEntry {
        before,
        class,
        kidx,
        kver,
        after,
        class_ver,
        epoch,
        chain_epoch,
        plan_bits,
        slot,
        flags: (has_chain as u8) | ((planned as u8) << 1) | ((kept as u8) << 2),
        _pad: [0; 3],
        hops,
    };
}

/// The internal property key of an entry's key, a symbol or a string (one that
/// `jit_set_index` found needs no escape).
fn sym_add_key_text(vm: &Vm, kidx: u32) -> Option<String> {
    match vm.heap.get(kidx) {
        HeapObj::Symbol { prop_key, .. } => Some(prop_key.to_string()),
        HeapObj::Str(js) if js.is_wellformed() => Some(js.as_str_wf().to_string()),
        _ => None,
    }
}

/// Serve a class instance's append of a symbol or an unchanging string as key
/// (an entry's version names both) in `jit_set_index` or interpreter
/// `set_index` directly from `Vm::sym_add_memo` without re-walking
/// `class_add_chain` or allocating a key `String`. Returns `true` if committed,
/// `false` leaving state unchanged.
#[inline]
pub(crate) fn sym_add_memo_hit(vm: &mut Vm, oidx: u32, kidx: u32, val_bits: u64) -> bool {
    if vm.sym_add_memo.is_empty() {
        return false;
    }
    if !matches!(vm.heap.get(kidx), HeapObj::Symbol { .. } | HeapObj::Str(_)) {
        return false;
    }
    let (before, class) = match vm.heap.get(oidx) {
        HeapObj::Object(m) if !m.class_proto && !m.is_ctor && m.extensible => {
            let sh = m.shape();
            let Some(c) = m.class else {
                return false;
            };
            if sh == crate::shape::DICT {
                return false;
            }
            (sh, c)
        }
        _ => return false,
    };
    if vm.proto_of.has(oidx) || !vm.ic_obj_ok(oidx) {
        return false;
    }
    let kver = vm.heap.version_of(kidx);
    let e = vm.sym_add_memo[sym_add_memo_slot(before, class, kidx)];
    if e.before != before
        || e.class != class
        || e.kidx != kidx
        || e.kver != kver
        || e.after == crate::shape::DICT
        || vm.heap.version_of(class) != e.class_ver
        || vm.class_proto_epoch != e.epoch
        || ((e.flags & 1 != 0) && !sym_add_chain_stands(vm, &e))
    {
        return false;
    }
    #[cfg(not(feature = "safe-sandbox"))]
    let planned = e.flags & 2 != 0;
    #[cfg(not(feature = "safe-sandbox"))]
    let plan = if planned {
        vm.shape_key_plans.get(e.after as usize).and_then(Option::as_ref)
    } else {
        None
    };
    #[cfg(not(feature = "safe-sandbox"))]
    let slot = if let Some(p) = plan {
        let borrow = crate::bytecode::plan_borrow_enabled();
        vm.heap.ensure_slab_room_for_push(oidx);
        match vm.heap.get_mut(oidx) {
            HeapObj::Object(map) if p.len() == map.slot_len() + 1 => {
                let key = p.keys()[p.len() - 1].as_str();
                // SAFETY: VM's shape plans outlive the heap's maps.
                unsafe {
                    map.append_data_planned(key, Value::from_bits(val_bits), e.after, p, borrow);
                }
                map.slot_len() - 1
            }
            _ => return false,
        }
    } else {
        let Some(key) = sym_add_key_text(vm, kidx) else { return false };
        match vm.heap.get_mut(oidx) {
            HeapObj::Object(map) => {
                map.append_data_shaped(&key, Value::from_bits(val_bits), e.after, None);
                map.slot_len() - 1
            }
            _ => return false,
        }
    };
    #[cfg(feature = "safe-sandbox")]
    let slot = {
        let Some(key) = sym_add_key_text(vm, kidx) else { return false };
        match vm.heap.get_mut(oidx) {
            HeapObj::Object(map) => {
                map.append_data_shaped(&key, Value::from_bits(val_bits), e.after, None);
                map.slot_len() - 1
            }
            _ => return false,
        }
    };
    vm.heap.bump_version(oidx);
    vm.heap.refresh_mirror(oidx);
    vm.keyed_memo_put(oidx, kidx, slot);
    true
}

impl Vm<'_> {
    /// Interpreter (`set_index`) fast path for Symbol-keyed writes on plain or
    /// class-instance `HeapObj::Object`s (`this[NEXT] = ...` in LinkeDOM):
    /// updates existing own writable slots (and populates `keyed_memo_put`), or
    /// appends new Symbol keys on class instances via `sym_add_memo` + shared
    /// `shape_key_plans` without falling through to `set_prop` / `class_member_lookup`.
    /// Returns `true` if committed, `false` leaving state unchanged.
    #[inline(never)]
    pub(crate) fn set_index_symbol_obj_fast(&mut self, oidx: u32, kidx: u32, val: Value) -> bool {
        if sym_add_memo_hit(self, oidx, kidx, val.bits()) {
            return true;
        }
        let mut writable_slot = None;
        let mut add_info: Option<(String, u32, u32, usize, [(u32, u32); ADD_WAY_HOPS])> = None;
        if let (HeapObj::Object(m), HeapObj::Symbol { prop_key, .. }) =
            (self.heap.get(oidx), self.heap.get(kidx))
        {
            if !m.class_proto {
                let k = prop_key.as_str();
                let existing = if m.shape() != crate::shape::DICT {
                    crate::vm::ic::own_pos_in(&self.own_slot_cache, m, k)
                } else {
                    m.pos(k)
                };
                if let Some(i) = existing {
                    let a = m.attr_at(i);
                    if !a.accessor && a.writable && !m.val_at(i).is_uninitialized() {
                        writable_slot = Some(i);
                    }
                } else if !m.is_ctor && m.extensible {
                    if let Some(class) = m.class {
                        let mut hops = [(0u32, 0u32); ADD_WAY_HOPS];
                        if let Some(n) = self.class_add_chain(oidx, class, k, &mut hops) {
                            add_info = Some((prop_key.to_string(), m.shape(), class, n, hops));
                        }
                    }
                }
            }
        }
        if let Some(i) = writable_slot {
            self.keyed_memo_put(oidx, kidx, i);
            if let HeapObj::Object(m) = self.heap.get_mut(oidx) {
                m.set_val_at(i, val);
                return true;
            }
        }
        if let Some((k, before, class, n, hops)) = add_info {
            #[cfg(not(feature = "safe-sandbox"))]
            let sym_plan = if before != crate::shape::DICT {
                let after = crate::shape::add(
                    before,
                    &k,
                    crate::shape::attr_bits(true, true, true, false),
                );
                shape_key_plan(self, after).map(|p| (after, p))
            } else {
                None
            };
            let mut new_slot = None;
            let mut after_shape = crate::shape::DICT;
            #[cfg(not(feature = "safe-sandbox"))]
            if sym_plan.is_some() {
                self.heap.ensure_slab_room_for_push(oidx);
            }
            if let HeapObj::Object(m) = self.heap.get_mut(oidx) {
                #[cfg(not(feature = "safe-sandbox"))]
                let used_plan = if let Some((pa, ref plan)) = sym_plan {
                    if plan.len() == m.slot_len() + 1 && !plan.has_element_key() {
                        let borrow = crate::bytecode::plan_borrow_enabled();
                        // SAFETY: VM's shape plans outlive the heap's maps.
                        unsafe {
                            m.append_data_planned(&k, val, pa, plan, borrow);
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                #[cfg(feature = "safe-sandbox")]
                let used_plan = false;
                if !used_plan {
                    m.push_data(k, val);
                }
                new_slot = Some(m.slot_len() - 1);
                after_shape = m.shape();
            }
            if let Some(s) = new_slot {
                self.heap.bump_version(oidx);
                self.heap.refresh_mirror(oidx);
                self.keyed_memo_put(oidx, kidx, s);
                if before != crate::shape::DICT && after_shape != crate::shape::DICT {
                    for &(h, _) in &hops[..n] {
                        self.heap.guard_version(h);
                    }
                    let kver = self.heap.version_of(kidx);
                    let class_ver = self.heap.version_of(class);
                    let epoch = self.class_proto_epoch;
                    let chain_epoch = self.heap.chain_epoch;
                    #[cfg(not(feature = "safe-sandbox"))]
                    let planned = sym_plan.is_some()
                        || shape_key_plan(self, after_shape).is_some();
                    #[cfg(feature = "safe-sandbox")]
                    let planned = false;
                    sym_add_memo_put(
                        self,
                        before,
                        class,
                        kidx,
                        kver,
                        after_shape,
                        class_ver,
                        epoch,
                        chain_epoch,
                        &hops[..n],
                        planned,
                    );
                }
                return true;
            }
        }
        false
    }
}

/// Longest key list a shape gets a shared plan for, and the most key bytes it
/// may hold: plans live outside the heap, one per shape reached by an add way
/// (shapes are capped at `shape::SHAPE_MAX`), so a long or wide one stays on
/// owned keys. At 16 keys a constructor writing 17 fields (Babel's NodePath)
/// copied all 16 keys into a list of its own at the 17th, for every object.
const SHAPE_PLAN_MAX_KEYS: u32 = 32;
const SHAPE_PLAN_MAX_BYTES: usize = 1024;
/// The key bytes every shape plan holds together, for the process: past it a
/// shape stays on owned keys, so a hostile program minting wide shapes cannot
/// make the plans its memory sink.
const SHAPE_PLAN_TOTAL_BYTES: usize = 32 << 20;
static SHAPE_PLAN_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What a shape plan counts against [`SHAPE_PLAN_TOTAL_BYTES`]: its key
/// bytes and each key's `String` record.
fn shape_plan_charge(keys: &[String]) -> usize {
    keys.iter().map(String::len).sum::<usize>() + keys.len() * std::mem::size_of::<String>()
}

/// `Vm::shape_key_plans`: by shape id, the shared key list of each shape that
/// has one. A VM going away returns its plans' charge to the process budget.
#[derive(Default)]
pub(crate) struct ShapePlans(Vec<Option<crate::bytecode::StaticKeyPlan>>);

impl std::ops::Deref for ShapePlans {
    type Target = Vec<Option<crate::bytecode::StaticKeyPlan>>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for ShapePlans {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for ShapePlans {
    fn drop(&mut self) {
        let held: usize = self.0.iter().flatten().map(|p| shape_plan_charge(p.keys())).sum();
        SHAPE_PLAN_BYTES.fetch_sub(held, std::sync::atomic::Ordering::Relaxed);
    }
}

/// `shape`'s key list as a shared plan, built the first time an add way (or
/// the interpreter's cached add) reaches the shape; `None` for a dictionary
/// shape or a list past the caps.
pub(crate) fn shape_key_plan(vm: &mut Vm, shape: u32) -> Option<crate::bytecode::StaticKeyPlan> {
    let s = shape as usize;
    if shape == crate::shape::DICT || s >= crate::shape::SHAPE_MAX {
        return None;
    }
    if let Some(Some(p)) = vm.shape_key_plans.get(s) {
        return Some(p.clone());
    }
    if crate::shape::len(shape) > SHAPE_PLAN_MAX_KEYS {
        return None;
    }
    let keys = crate::shape::keys_of(shape);
    if keys.iter().map(String::len).sum::<usize>() > SHAPE_PLAN_MAX_BYTES {
        return None;
    }
    let charge = shape_plan_charge(&keys);
    let plan = crate::bytecode::StaticKeyPlan::new(keys);
    if !plan.runtime_valid() || plan.has_element_key() {
        return None;
    }
    if SHAPE_PLAN_BYTES.fetch_add(charge, std::sync::atomic::Ordering::Relaxed) + charge > SHAPE_PLAN_TOTAL_BYTES {
        SHAPE_PLAN_BYTES.fetch_sub(charge, std::sync::atomic::Ordering::Relaxed);
        return None;
    }
    if vm.shape_key_plans.len() <= s {
        vm.shape_key_plans.resize(s + 1, None);
    }
    vm.shape_key_plans[s] = Some(plan.clone());
    Some(plan)
}

/// The proof a class instance's append needs: the instance has no
/// [[Prototype]] of its own, its class chain is classes down to a base class
/// (a function or built-in parent, or `extends null`, keeps the interpreter's
/// path), no member table on it declares `key`, and the ordinary chain from
/// where the tables end holds no setter and no read-only `key`. Fills `w`'s
/// class fields and hops.
#[cfg(jit_native)]
fn class_add_proof(vm: &Vm, idx: u32, class: u32, key: &str, w: &mut AddWay) -> bool {
    let mut hops = [(0u32, 0u32); ADD_WAY_HOPS];
    let Some(n) = vm.class_add_chain(idx, class, key, &mut hops) else {
        return false;
    };
    for &(h, _) in &hops[..n] {
        vm.heap.guard_version(h);
    }
    w.has_chain = n != 0;
    w.chain_epoch = vm.heap.chain_epoch;
    w.class = class;
    w.class_ver = vm.heap.version_of(class);
    w.epoch = vm.class_proto_epoch;
    true
}

/// The receiver's [[Prototype]] the way the store miss walk reads it:
/// `proto_of`, else `%Object.prototype%`, as a heap index or `u32::MAX`.
#[cfg(jit_native)]
#[inline]
fn add_way_proto(vm: &Vm, idx: u32) -> u32 {
    match vm.proto_of.get(&idx) {
        Some(p) if p.is_heap() => p.heap_index(),
        Some(_) => u32::MAX,
        None if vm.obj_proto == 0 => u32::MAX,
        None => vm.obj_proto,
    }
}

/// Serve a `SetProp` miss from the site's 1-way `jit_add_ways` or the shared
/// 4096-entry polymorphic `jit_add_memo`: append the value at the transition
/// proved earlier, or return false having changed nothing.
#[cfg(jit_native)]
#[inline]
fn jit_add_way_hit(
    vm: &mut Vm,
    site_idx: u32,
    func_id: u32,
    name_idx: u32,
    idx: u32,
    val_bits: u64,
    key_id_cache: &mut u32,
) -> bool {
    let (before, cls_opt) = match vm.heap.get(idx) {
        HeapObj::Object(m) if m.extensible && !m.is_ctor => {
            let sh = m.shape();
            if sh == crate::shape::DICT {
                return false;
            }
            (sh, m.class)
        }
        _ => return false,
    };
    if idx == vm.obj_proto || !vm.deferred_ns_state.is_empty() || !vm.ic_obj_ok(idx) {
        return false;
    }
    let class_u32 = cls_opt.unwrap_or(u32::MAX);
    let hit = if let Some(&w) = vm.jit_add_ways.get(site_idx as usize) {
        if w.before == before && w.func == func_id && w.name == name_idx && w.class == class_u32 {
            let ok = if w.class == u32::MAX {
                add_way_proto(vm, idx) == w.proto
            } else {
                !vm.class_inst_has_proto(idx)
                    && vm.heap.version_of(w.class) == w.class_ver
                    && vm.class_proto_epoch == w.epoch
            };
            if ok && (!w.has_chain || vm.heap.chain_epoch == w.chain_epoch) {
                let key_id = if *key_id_cache != 0 {
                    *key_id_cache
                } else {
                    let k = vm.prop_key_id(func_id, name_idx);
                    if crate::vm::mega_pass_key_id_enabled() {
                        *key_id_cache = k;
                    }
                    k
                };
                if key_id != 0 {
                    jit_add_memo_put(vm, key_id, &w);
                }
                Some((w.after, w.planned))
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    let Some((after, planned)) = hit.or_else(|| {
        if vm.jit_add_memo.is_empty() {
            return None;
        }
        let (is_class, owner) = if let Some(c) = cls_opt {
            if vm.class_inst_has_proto(idx) {
                return None;
            }
            (true, c)
        } else {
            (false, add_way_proto(vm, idx))
        };
        let key_id = if *key_id_cache != 0 {
            *key_id_cache
        } else {
            let k = vm.prop_key_id(func_id, name_idx);
            if crate::vm::mega_pass_key_id_enabled() {
                *key_id_cache = k;
            }
            k
        };
        if key_id == 0 {
            return None;
        }
        let e = vm.jit_add_memo[add_memo_slot(before, owner, key_id)];
        if e.before != before
            || e.owner != owner
            || e.key_id != key_id
            || (e.flags & 1 != 0) != is_class
        {
            return None;
        }
        if is_class
            && (vm.heap.version_of(owner) != e.class_ver || vm.class_proto_epoch != e.epoch)
        {
            return None;
        }
        if (e.flags & 2 != 0) && vm.heap.chain_epoch != e.chain_epoch {
            return None;
        }
        Some((e.after, e.flags & 4 != 0))
    }) else {
        return false;
    };
    let key = &vm.func(func_id as usize).string_constants[name_idx as usize];
    let plan = if planned {
        vm.shape_key_plans.get(after as usize).and_then(Option::as_ref)
    } else {
        None
    };
    let borrow = crate::bytecode::plan_borrow_enabled();
    #[cfg(not(feature = "safe-sandbox"))]
    if plan.is_some() {
        vm.heap.ensure_slab_room_for_push(idx);
    }
    match vm.heap.get_mut(idx) {
        HeapObj::Object(map) => match plan {
            // SAFETY: the VM's shape plans are never removed or replaced, and
            // its heap's maps die with it.
            Some(p) if p.len() == map.slot_len() + 1 => unsafe {
                map.append_data_planned(key, Value::from_bits(val_bits), after, p, borrow)
            },
            _ => map.append_data_shaped(key, Value::from_bits(val_bits), after, None),
        },
        _ => return false,
    }
    vm.heap.bump_version(idx);
    // The append is complete and `ic_obj_ok(idx)` passed above, so settle the
    // hot mirror immediately (matching interpreter `ic_set_prop`) so the first
    // read on constructor-built objects hits native shape ways without a miss.
    vm.heap.refresh_mirror(idx);
    true
}

#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_set_prop_miss(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    val_bits: u64,
    packed: u64,
    site_and_key: u64,
) -> u64 {
    let site_idx = site_and_key as u32;
    let mut key_id_cache = (site_and_key >> 32) as u32;
    let obj = Value::from_bits(obj_bits);
    if !obj.is_heap() {
        return crate::codegen::PROP_VIA_IC;
    }
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let func_id = (packed >> 32) as u32;
    let name_idx = packed as u32;
    let idx = obj.heap_index();
    // `vm.func` — NOT `vm.program.functions[..]`, for the reason spelled out in
    // `jit_get_prop_miss` above: a JIT-compiled function can be an EVAL function
    // living in `vm.eval_funcs` past `main_func_count`, and indexing the program's
    // table directly is an out-of-bounds panic the moment such a function gets hot
    // and takes a `SetProp` miss. The get side was fixed; this one was missed.
    // Nursery barrier + B6 oracle: docs/archive/NURSERY_DESIGN.md §1 case 1, the JIT miss
    // route. IC-HIT stores run the barrier in the emitted probe instead.
    let key = &vm.func(func_id as usize).string_constants[name_idx as usize];
    // `re.lastIndex = n`: while no defineProperty/freeze has recorded
    // attributes for it, the property is the writable struct slot, so the Set
    // is the store (checked BEFORE `jit_add_way_hit` since RegExp has no
    // shape in the hot mirror; barrier still runs if storing a heap value).
    if key == "lastIndex"
        && matches!(vm.heap.get(idx), HeapObj::RegExp(_))
        && !vm.regexp_has_own_props(idx)
    {
        let val = Value::from_bits(val_bits);
        if val.is_heap() {
            vm.store_barrier(crate::heap::gcoracle::JIT_SET_PROP, idx, val);
        }
        vm.heap.set_regexp_last_index(idx, val);
        return 0;
    }
    if key == "length" && truncate_plain_array(vm, idx, Value::from_bits(val_bits)) {
        return 0;
    }
    vm.store_barrier(
        crate::heap::gcoracle::JIT_SET_PROP,
        idx,
        Value::from_bits(val_bits),
    );
    let fn_guard = crate::vm::mega_set_fn_guard_enabled();
    let mir = vm.heap.hot_mirror_of(idx);
    // Plain-data write onto a function/closure side table (`query.shouldTestNextSiblings = ...`):
    // commits without `jit_set_prop_slow` / `set_prop` and immediately seeds
    // `dict_prop_memo` so subsequent reads hit `<stub:mega_prop>` `check_fn_dict` inline.
    if fn_guard {
        if mir.fid < crate::heap::FID_MIRROR_FUNC_MAX {
            if vm.deferred_ns_state.is_empty() {
                let key_id = if key_id_cache != 0 {
                    debug_assert_eq!(key_id_cache, vm.prop_key_id(func_id, name_idx));
                    key_id_cache
                } else {
                    vm.prop_key_id(func_id, name_idx)
                };
                if let Some((vals_ptr, slot, version)) =
                    vm.set_fn_prop_plain_fast_fid(idx, mir.fid, key, Value::from_bits(val_bits), key_id)
                {
                    dict_prop_memo_put(
                        vm,
                        idx,
                        key_id,
                        version,
                        vals_ptr,
                        slot,
                        is_plain_set_key(key) && !crate::vm::fn_prop_affects_instanceof(key),
                    );
                    return 0;
                }
            }
            return crate::codegen::PROP_VIA_IC;
        }
    } else if vm.deferred_ns_state.is_empty()
        && matches!(vm.heap.get(idx), HeapObj::Func(_) | HeapObj::Closure { .. })
    {
        if let Some((vals_ptr, slot, version)) =
            vm.set_fn_prop_plain_fast(idx, key, Value::from_bits(val_bits))
        {
            let key_id = if key_id_cache != 0 {
                debug_assert_eq!(key_id_cache, vm.prop_key_id(func_id, name_idx));
                key_id_cache
            } else {
                vm.prop_key_id(func_id, name_idx)
            };
            dict_prop_memo_put(
                vm,
                idx,
                key_id,
                version,
                vals_ptr,
                slot,
                is_plain_set_key(key) && !crate::vm::fn_prop_affects_instanceof(key),
            );
            return 0;
        }
    }
    if (!fn_guard || crate::heap::fid_mirror_plain(mir.fid))
        && jit_add_way_hit(vm, site_idx, func_id, name_idx, idx, val_bits, &mut key_id_cache)
    {
        return 0;
    }
    // An Array's, Map's or Set's own named property. No object of these kinds
    // has a shape.
    if mir.shape == crate::shape::DICT && crate::vm::side_prop_plain_enabled() {
        let key_id = if key_id_cache != 0 { key_id_cache } else { vm.prop_key_id(func_id, name_idx) };
        key_id_cache = key_id;
        if vm.set_side_prop_plain(idx, key, key_id, Value::from_bits(val_bits)) {
            return 0;
        }
    }
    // A store the receiver's class chain is known to answer (a setter, a
    // method the instance shadows): `set_prop`'s, with nothing more asked
    // here. After the add way, so a constructor's adds are not asked this.
    if class_set_memo_enabled() && !vm.class_set_memo.is_empty() {
        let key_id = if key_id_cache != 0 {
            debug_assert_eq!(key_id_cache, vm.prop_key_id(func_id, name_idx));
            key_id_cache
        } else {
            let k = vm.prop_key_id(func_id, name_idx);
            if crate::vm::mega_pass_key_id_enabled() {
                key_id_cache = k;
            }
            k
        };
        if class_set_memo_hit(vm, idx, key_id) {
            return crate::codegen::PROP_VIA_IC;
        }
    }
    // Keys with exotic write interception (the inherited `__proto__` setter,
    // restricted names, private names, canonical-index-ish keys) and exotic
    // receivers: the same exclusions as the interpreter's SetProp IC.
    if key == "__proto__"
        || key == "caller"
        || key == "arguments"
        || is_private_key(key)
        || key.as_bytes().first().is_some_and(|b| b.is_ascii_digit() || *b == b'-')
        || !vm.deferred_ns_state.is_empty()
        || !vm.ic_obj_ok(idx)
    {
        return crate::codegen::PROP_VIA_IC;
    }
    if icstats::enabled() && !vm.jit.direct_miss_active(site_idx) {
        let guardable = matches!(vm.heap.get(idx), HeapObj::Object(m) if m.shape_guardable());
        icstats::set_miss(guardable);
    }
    let key_id = if key_id_cache != 0 {
        debug_assert_eq!(key_id_cache, vm.prop_key_id(func_id, name_idx));
        key_id_cache
    } else {
        vm.prop_key_id(func_id, name_idx)
    };
    // Fast cross-site (shape, key) writable-slot memo via the hot mirror for
    // Direct or thrashing sites (`store_barrier` already ran above; `class_proto`
    // and exotics are pinned to DICT so never match).
    if mir.shape != crate::shape::DICT && crate::heap::fid_mirror_plain(mir.fid) {
        if let Some(slot) = vm.own_writable_slot_cached(mir.shape, key) {
            shape_prop_memo_put(vm, mir.shape, key_id, slot, true);
            if vm.jit.direct_miss_active(site_idx) {
                if crate::codegen::shape_ways_enabled() {
                    vm.jit.fill_shape_pair(site_idx, mir.shape, slot);
                }
                // SAFETY: settled mirror shape proves `vals` is the live column
                // holding writable data `slot`; `store_barrier` ran above.
                unsafe { *(mir.vals as *mut Value).add(slot as usize) = Value::from_bits(val_bits) };
                return 0;
            } else if vm.jit.ic_thrashing(site_idx)
                && crate::codegen::ic_refill_gate_enabled()
                && !vm.jit.direct_miss_gate_ready(site_idx)
            {
                vm.jit.ic_rot_bump(site_idx);
                // SAFETY: settled mirror shape proves `vals` is the live column
                // holding writable data `slot`; `store_barrier` ran above.
                unsafe { *(mir.vals as *mut Value).add(slot as usize) = Value::from_bits(val_bits) };
                return 0;
            }
        }
    } else if mir.shape == crate::shape::DICT
        && crate::heap::fid_mirror_plain(mir.fid)
        && !icstats::enabled()
    {
        // Fast single-lookup overwrite path for dictionary-mode objects
        // (`store_barrier`, exotic keys, and `ic_obj_ok` already ran above).
        if let HeapObj::Object(map) = vm.heap.get_mut(idx) {
            if !map.class_proto && map.shape() == crate::shape::DICT {
                if let Some(s) = map.pos(key) {
                    let attr = map.attr_at(s);
                    if !attr.accessor && attr.writable {
                        map.set_val_at(s, Value::from_bits(val_bits));
                        let vals_ptr = map.vals_ptr_raw() as u64;
                        let version = vm.heap.version_of(idx);
                        dict_prop_memo_put(vm, idx, key_id, version, vals_ptr, s as u32, true);
                        if !vm.jit.direct_miss_active(site_idx) {
                            if let Some(e) =
                                crate::codegen::IcEntry::own(obj_bits, vals_ptr, version, s as u32)
                            {
                                if vm.jit.ic_thrashing(site_idx)
                                    && crate::codegen::ic_refill_gate_enabled()
                                {
                                    vm.jit.ic_rot_bump(site_idx);
                                } else {
                                    vm.jit.set_ic(site_idx, e);
                                }
                            }
                        }
                        return 0;
                    }
                }
            }
        }
    }
    jit_set_prop_miss_cold(
        vm, obj_bits, val_bits, func_id, name_idx, site_idx, idx, key_id, mir,
    )
}

/// `array.length = n` for a plain dense array of at least `n` elements (a
/// buffer reused with `length = 0`): `Vm::array_write_length` with nothing to
/// coerce, refuse or keep. `false`, with nothing changed, for any other.
#[cfg(jit_native)]
#[inline]
fn truncate_plain_array(vm: &mut Vm<'_>, idx: u32, n: Value) -> bool {
    if !n.is_int() || n.as_int() < 0 {
        return false;
    }
    let n = n.as_int() as usize;
    let len = match vm.heap.get(idx) {
        HeapObj::Array(items) => items.len(),
        _ => return false,
    };
    // Attributes, sparse elements and a frozen or sealed state are kept
    // beside the array; so are the two kinds of `length` that are not the
    // store's own.
    if n > len
        || (!vm.arr_props.is_empty() && vm.arr_props.has(idx))
        || (!vm.arguments_objs.is_empty() && vm.arguments_objs.contains_key(&idx))
        || (!vm.array_js_len.is_empty() && vm.array_js_len.contains_key(&idx))
        || (!vm.array_length_nonwritable.is_empty() && vm.array_length_nonwritable.contains(&idx))
    {
        return false;
    }
    if n < len {
        if let HeapObj::Array(items) = vm.heap.get_mut(idx) {
            items.truncate(n);
        }
        vm.heap.bump_version(idx);
    }
    vm.heap.repair_arr_mirror(idx);
    true
}

#[cfg(jit_native)]
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn jit_set_prop_miss_cold(
    vm: &mut Vm,
    obj_bits: u64,
    val_bits: u64,
    func_id: u32,
    name_idx: u32,
    site_idx: u32,
    idx: u32,
    key_id: u32,
    mir: crate::heap::HotMirror,
) -> u64 {
    let key = &vm.func(func_id as usize).string_constants[name_idx as usize];
    // Store-side shape memo. The memo contains only `(site, shape) -> slot`;
    // every use re-reads the LIVE object, exact key and descriptor before the
    // write. A delete/redefine drops the object to DICT, an append transitions
    // its shape, and heap slot reuse cannot pass the live Object+shape checks.
    let memo = match vm.heap.get(idx) {
        HeapObj::Object(map) if map.shape_guardable() => {
            let sh = map.shape();
            vm.jit_shape_slot
                .get(&(site_idx, sh))
                .copied()
                .filter(|&slot| {
                    slot != crate::codegen::SHAPE_PAIR_ABSENT_SLOT && {
                        let s = slot as usize;
                        map.key_get(s).is_some_and(|k| k == key)
                            && map.attr_get(s).is_some_and(|a| !a.accessor && a.writable)
                    }
                })
                .map(|slot| (sh, slot))
        }
        _ => None,
    };
    if let Some((shape, slot)) = memo {
        let gate = jit_direct_miss_gate(vm, site_idx);
        if gate == crate::codegen::DirectMissGate::Recompile {
            // No store has occurred. The interpreter may replay this SetProp
            // exactly once; the earlier write barrier is internal bookkeeping
            // and cannot expose a JS effect.
            return crate::codegen::SELF_CALL_DEOPT;
        }
        let s = slot as usize;
        let vals_ptr = match vm.heap.get_mut(idx) {
            HeapObj::Object(map)
                if map.shape() == shape
                    && map.key_get(s).is_some_and(|k| k == key)
                    && map.attr_get(s).is_some_and(|a| !a.accessor && a.writable) =>
            {
                map.set_val_at(s, Value::from_bits(val_bits));
                map.vals_ptr() as u64
            }
            // Fail closed if any live premise changed before the mutable view.
            _ => return crate::codegen::SELF_CALL_DEOPT,
        };

        // Nothing below may deopt: the store is committed. Probe sites keep
        // the existing persistent-root rule for future call-free stores.
        // Direct sites (B178) get a SHAPE way instead: its native hit runs
        // the value-grain barrier through `jit_shape_set_barrier`, so no
        // persistent scan root is needed — and none would be possible, since
        // a shape way serves receivers unknown at fill time.
        shape_prop_memo_put(vm, shape, key_id, slot, true);
        if gate == crate::codegen::DirectMissGate::Direct && crate::codegen::shape_ways_enabled() {
            vm.heap.refresh_mirror(idx);
            // B188: pack into the 4-pair form (32 shapes per site).
            vm.jit.fill_shape_pair(site_idx, shape, slot);
        }
        if gate == crate::codegen::DirectMissGate::Probe {
            let version = vm.heap.version_of(idx);
            if let Some(e) = crate::codegen::IcEntry::own(obj_bits, vals_ptr, version, slot) {
                if vm.jit.ic_thrashing(site_idx) && crate::codegen::ic_refill_gate_enabled() {
                    vm.jit.ic_rot_bump(site_idx);
                } else {
                    vm.jit.set_ic(site_idx, e);
                }
            }
        }
        return 0;
    }
    // What an append below proves, for the site's add way: the receiver's
    // shape before it, its [[Prototype]], and the hops the chain walk read.
    let mut add_way = AddWay {
        func: func_id,
        name: name_idx,
        proto: u32::MAX,
        class: u32::MAX,
        ..AddWay::default()
    };
    let mut add_way_ok = idx != vm.obj_proto;
    // A class instance with no own `key` whose class chain declares it: the
    // walk below ends in `PROP_VIA_IC` (`class_add_proof` declines a declared
    // member). Remembered, so the next such store asks nothing first.
    if class_set_memo_enabled() {
        let declared = match vm.heap.get(idx) {
            HeapObj::Object(map) if !map.class_proto && map.shape() != crate::shape::DICT => match map.class {
                Some(class)
                    if crate::vm::ic::own_pos_in(&vm.own_slot_cache, map, key).is_none()
                        && matches!(
                            vm.class_member_lookup(idx, class, key),
                            crate::vm::props::ClassLookup::Method(_)
                                | crate::vm::props::ClassLookup::Accessor { .. }
                        ) =>
                {
                    Some((map.shape(), class))
                }
                _ => None,
            },
            _ => None,
        };
        if let Some((shape, class)) = declared {
            class_set_memo_put(vm, idx, shape, class, key, key_id);
            return crate::codegen::PROP_VIA_IC;
        }
    }
    // Pre-checks against a shared borrow (the write below re-borrows mutably).
    let own = match vm.heap.get(idx) {
        // A class's prototype object: every write must reach `set_prop`, which
        // records when it makes the class's member tables stale — never an
        // own way whose hits would store with no call at all.
        HeapObj::Object(map) if map.class_proto => return crate::codegen::PROP_VIA_IC,
        HeapObj::Object(map) => match crate::vm::ic::own_pos_in(&vm.own_slot_cache, map, key) {
            // An accessor's SETTER must run (user code) — the interpreter-IC
            // slow helper frame-calls it. B114: fill an OWN accessor way first
            // (identity + version, like every Set way — the probe walks no
            // hops for a store, so inherited setters stay on PROP_VIA_IC).
            // The setter lives in `attrs[s].setter`, NOT `vals[s]` — B52's
            // documented asymmetry — and the accessor helper re-reads it live.
            Some(s) if map.attr_at(s).accessor => {
                // Site-gated: see the GetProp miss helper's own-accessor fill.
                let gate = vm.jit.acc_way_gate(site_idx);
                if gate == crate::codegen::AccWayGate::Recompile {
                    return crate::codegen::SELF_CALL_DEOPT;
                }
                if gate == crate::codegen::AccWayGate::Fill {
                    let setter = map.attr_at(s).setter;
                    let baked = vm
                        .ic_plain_fn(setter)
                        .filter(|&(fid, _)| !vm.func(fid as usize).lexical_this)
                        .map(|(fid, closure)| (setter.bits(), fid, closure));
                    if let Some(e) = crate::codegen::IcEntry::accessor(
                        obj_bits,
                        vm.heap.version_of(idx),
                        s as u32,
                        &[],
                        baked,
                    ) {
                        vm.jit.set_ic(site_idx, e);
                    }
                }
                return crate::codegen::PROP_VIA_IC;
            }
            // A non-writable own data prop: sloppy no-op / strict throw.
            Some(s) if !map.attr_at(s).writable => return crate::codegen::PROP_VIA_IC,
            Some(s) => Some(s),
            None => 'own_miss: {
                // Own miss. A class-instance receiver may resolve a chain
                // SETTER — the interpreter-IC slow helper serves it (or
                // deopts). A non-extensible object must reject the add; an
                // inherited accessor / non-writable data prop on the proto
                // chain governs the write (OrdinarySet) — interpreter cases.
                // Only a provably-clean chain lets us append the key.
                if let Some(class) = map.class {
                    // Unless no member of its class chain declares the key and
                    // the rest of the chain is clean: then the append is the
                    // plain one below.
                    if !map.extensible
                        || map.is_ctor
                        || !class_add_proof(vm, idx, class, key, &mut add_way)
                    {
                        return crate::codegen::PROP_VIA_IC;
                    }
                    add_way.before = map.shape();
                    break 'own_miss None;
                }
                if map.is_ctor {
                    // Ctor maps do not default to %Object.prototype% (see the
                    // matching guard in `jit_get_prop_miss`), and their chain
                    // carries the throwing `caller`/`arguments` accessors an
                    // append would have to consult.
                    return crate::codegen::PROP_VIA_IC;
                }
                if !map.extensible {
                    return crate::codegen::PROP_VIA_IC;
                }
                add_way.before = map.shape();
                let mut cur = idx;
                let mut hops = 0usize;
                let mut plain_hops = [0u32; ADD_WAY_HOPS];
                loop {
                    let next = match vm.proto_of.get(&cur) {
                        Some(p) if p.is_heap() => p.heap_index(),
                        Some(_) => break, // explicit null proto: chain end
                        None => {
                            if vm.obj_proto == 0 || cur == vm.obj_proto {
                                break;
                            }
                            vm.obj_proto
                        }
                    };
                    hops += 1;
                    if hops > 64 || !vm.ic_obj_ok(next) {
                        return crate::codegen::PROP_VIA_IC;
                    }
                    if hops == 1 {
                        add_way.proto = next;
                    }
                    if hops <= ADD_WAY_HOPS {
                        plain_hops[hops - 1] = next;
                    } else {
                        add_way_ok = false;
                    }
                    match vm.heap.get(next) {
                        HeapObj::Object(m2) if !m2.is_ctor && m2.class.is_none() => {
                            if let Some(i) = crate::vm::ic::own_pos_in(&vm.own_slot_cache, m2, key) {
                                if m2.attr_at(i).accessor {
                                    // Inherited setter governs the write —
                                    // frame-called by the slow helper.
                                    return crate::codegen::PROP_VIA_IC;
                                }
                                if !m2.attr_at(i).writable {
                                    return crate::codegen::PROP_VIA_IC;
                                }
                                break; // writable chain data: the own add shadows it
                            }
                        }
                        _ => return crate::codegen::PROP_VIA_IC, // exotic link
                    }
                    cur = next;
                }
                if add_way_ok && hops > 0 {
                    for &h in &plain_hops[..hops] {
                        vm.heap.guard_version(h);
                    }
                    add_way.has_chain = true;
                    add_way.chain_epoch = vm.heap.chain_epoch;
                }
                None
            }
        },
        // Any other heap receiver (`arr.length = n`, `re.lastIndex = 0`, an
        // Array, Proxy, Func, Closure, Date, Map, Set, Promise, RegExp, Boxed or
        // TypedArray) stores through `set_prop`, in the slow helper, not no-op.
        //
        // This used to `return 0`, which is the helper's SUCCESS code, on the
        // premise that the interpreter also no-ops. It does not: it performs the
        // store. So `for (i…) a.p = i` on an array left `a.p` at whatever value
        // it held when the region compiled, and a Proxy's `set` trap simply
        // stopped firing once the loop got hot — silent data loss, and skipped
        // observable side effects.
        _ => return crate::codegen::PROP_VIA_IC,
    };
    #[cfg(not(feature = "safe-sandbox"))]
    let add_plan = if own.is_none() && add_way_ok && add_way.before != crate::shape::DICT {
        let after = crate::shape::add(
            add_way.before,
            key,
            crate::shape::attr_bits(true, true, true, false),
        );
        shape_key_plan(vm, after).map(|p| (after, p))
    } else {
        None
    };
    #[cfg(not(feature = "safe-sandbox"))]
    if add_plan.is_some() && own.is_none() {
        vm.heap.ensure_slab_room_for_push(idx);
    }
    let (added, vals_ptr, slot) = match vm.heap.get_mut(idx) {
        HeapObj::Object(map) => match own {
            Some(s) => {
                map.set_val_at(s, Value::from_bits(val_bits));
                (false, map.vals_ptr_raw() as u64, s as u32)
            }
            None => {
                #[cfg(not(feature = "safe-sandbox"))]
                let used_plan = if let Some((pa, ref plan)) = add_plan {
                    if plan.len() == map.slot_len() + 1 && !plan.has_element_key() {
                        let borrow = crate::bytecode::plan_borrow_enabled();
                        // SAFETY: VM's shape plans outlive the heap's maps.
                        unsafe {
                            map.append_data_planned(key, Value::from_bits(val_bits), pa, plan, borrow);
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                #[cfg(feature = "safe-sandbox")]
                let used_plan = false;
                if used_plan {
                    (true, map.vals_ptr_raw() as u64, (map.slot_len() - 1) as u32)
                } else {
                    let added = map.set(key, Value::from_bits(val_bits));
                    let s = map.pos(key).unwrap() as u32;
                    (added, map.vals_ptr_raw() as u64, s)
                }
            }
        },
        _ => return crate::codegen::SELF_CALL_DEOPT, // unreachable (checked above)
    };
    if added {
        vm.heap.bump_version(idx);
        // `ic_obj_ok(idx)` passed above; settle the hot mirror immediately so
        // subsequent reads on append-built objects hit native shape ways.
        vm.heap.refresh_mirror(idx);
        // The append is proved: the site's next one onto an object of the same
        // shape and chain takes the add way. Its identity way is useless for
        // the new objects a constructor appends to, so it fills none.
        if add_way_ok && add_way.before != crate::shape::DICT {
            if let HeapObj::Object(map) = vm.heap.get(idx) {
                add_way.after = map.shape();
            }
            let s = site_idx as usize;
            if add_way.after != crate::shape::DICT && s < ADD_WAY_SITES_MAX {
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    add_way.planned = add_plan.is_some()
                        || shape_key_plan(vm, add_way.after).is_some();
                }
                #[cfg(feature = "safe-sandbox")]
                {
                    add_way.planned = shape_key_plan(vm, add_way.after).is_some();
                }
                jit_add_memo_put(vm, key_id, &add_way);
                if vm.jit_add_ways.len() <= s {
                    vm.jit_add_ways.resize(s + 1, AddWay::default());
                }
                vm.jit_add_ways[s] = add_way;
                return 0;
            }
        }
    }
    let version = vm.heap.version_of(idx);
    // SetProp sites only ever hold OWN ways (the region's write fast path
    // skips hop checks; chain setters/non-writables deopted above).
    if !vm.jit.direct_miss_active(site_idx) {
        if let Some(e) = crate::codegen::IcEntry::own(obj_bits, vals_ptr, version, slot) {
            if vm.jit.ic_thrashing(site_idx) && crate::codegen::ic_refill_gate_enabled() {
                vm.jit.ic_rot_bump(site_idx);
            } else {
                // Nursery: this way's hits run the value-grain barrier
                // themselves (`emit_ic_probe`'s store arm), so the receiver
                // needs no persistent minor-trace root.
                vm.jit.set_ic(site_idx, e);
            }
        }
    }
    // Record only a live OWN writable data slot. The shape fixes key→slot;
    // descriptor changes force DICT, and the helper rechecks attrs on every hit.
    let post_write = match vm.heap.get(idx) {
        HeapObj::Object(map)
            if !map.class_proto
                && map.key_get(slot as usize).is_some_and(|k| k == key)
                && map
                    .attr_get(slot as usize)
                    .is_some_and(|a| !a.accessor && a.writable) =>
        {
            Some(map.shape())
        }
        _ => None,
    };
    if let Some(sh) = post_write {
        if sh != crate::shape::DICT {
            shape_prop_memo_put(vm, sh, key_id, slot, true);
            jit_shape_slot_put(vm, site_idx, sh, slot);
            if mir.shape == crate::shape::DICT {
                vm.heap.refresh_mirror(idx);
            }
            if vm.jit.direct_miss_active(site_idx) && crate::codegen::shape_ways_enabled() {
                vm.jit.fill_shape_pair(site_idx, sh, slot);
            }
        } else {
            dict_prop_memo_put(vm, idx, key_id, version, vals_ptr, slot, true);
        }
    }
    0
}

/// Win64 helper: base pointer of the heap's per-object version array, pinned by
/// a native prologue. An ordinary OSR region does not allocate; Tier-C code can,
/// so every allocating/user-code helper refetches the base before a later read.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_heap_versions_base(vm: *mut core::ffi::c_void) -> *const u32 {
    let vm = unsafe { &*(vm as *const Vm) };
    vm.heap.versions_ptr()
}

/// Win64 helper: base pointer of the JIT inline-cache table, pinned by a native
/// prologue. A `*_miss` only updates existing ways, but user code can trigger
/// nested compilation and grow the table; emitted callers refetch afterwards.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_ic_base(vm: *mut core::ffi::c_void) -> *const core::ffi::c_void {
    let vm = unsafe { &*(vm as *const Vm) };
    vm.jit.ic_base_ptr() as *const core::ffi::c_void
}

/// Win64 helper: the base pointer of `vm.globals`, fetched once by an OSR loop
/// region's prologue and pinned in a callee-saved register for direct
/// `LoadGlobal`/`StoreGlobal`. Sound because `globals` reserves its capacity
/// once at VM construction (`global_count + FIELD_POOL + EVAL_POOL` slots) and
/// never reallocates at runtime.
///
/// # Safety
/// `vm` is a valid `*mut Vm` that outlives the region run.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_globals_base(vm: *mut core::ffi::c_void) -> *mut u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.globals.as_mut_ptr() as *mut u64
}

/// Win64 helper for Q4 leaf-call inlining: does the register file have headroom
/// for a carved callee scratch window? `base_ptr` is the running region's window
/// base (its `rbx`); `needed` is the highest scratch slot index used above that
/// base (`reg_window + callee_reg_count`, summed to a max across the region's
/// inlined callees). Returns 1 when `base + needed <= reg_capacity` — i.e. the
/// scratch slots lie inside the pinned, reserved `vm.regs` buffer and writing
/// them can never reallocate (which would dangle the region's `rbx`). Returns 0
/// when it would overflow (only possible in near-MAX_FRAMES recursion), and the
/// region then runs every inlined call through the per-call helper instead.
/// Called ONCE per OSR entry (not per iteration), so its cost is amortised away.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `base_ptr` lies within `vm.regs`' pinned buffer.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regs_fits(
    vm: *mut core::ffi::c_void,
    base_ptr: *const u64,
    needed: u64,
) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    let regs_base = vm.regs.as_ptr() as *const u64;
    // SAFETY: base_ptr is within the same pinned allocation as regs_base.
    let base = unsafe { base_ptr.offset_from(regs_base) } as usize;
    (base + needed as usize <= vm.reg_capacity_pub()) as u64
}

/// Win64 helper: a UNARY `Math.<op>` over an already-numeric argument. `code` is
/// `MathFn as u32` (`#[repr(u8)]`, fixed declaration order); `x_bits` is the
/// operand's raw f64 bits (the region loaded it as a double after guarding it
/// numeric). PURE — no vm, no allocation, no user code (the region bails to the
/// interpreter on a non-numeric arg, where the observable ToNumber coercion
/// runs). Returns the result's f64 bits. Delegates to the SHARED `math_unary`,
/// so JS quirks (Round half-up, Sign ±0, Clz32/Fround) match the interpreter
/// byte-for-byte.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_math_unary(code: u32, x_bits: u64) -> u64 {
    let op: crate::bytecode::MathFn = unsafe { core::mem::transmute(code as u8) };
    crate::vm::helpers_num2::math_unary(op, f64::from_bits(x_bits)).to_bits()
}

/// Win64 helper: a TWO-ARG `Math.<op>` (`Pow`/`Atan2`/`Imul`/`Min`/`Max`/
/// `Hypot`) over already-numeric arguments (raw f64 bits). PURE — mirrors the
/// `eval_math_args` arms for exactly two operands (Pow's magnitude-1 /
/// NaN|Inf-exponent → NaN deviation; Atan2; Imul's ToUint32×ToUint32 → i32;
/// Min/Max NaN-sticky + −0<+0 ordering; Hypot's ±Inf-forces-+Inf). Returns the
/// result's f64 bits.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_math_two(code: u32, a_bits: u64, b_bits: u64) -> u64 {
    use crate::bytecode::MathFn as M;
    let op: M = unsafe { core::mem::transmute(code as u8) };
    let a = f64::from_bits(a_bits);
    let b = f64::from_bits(b_bits);
    let r = match op {
        M::Pow => crate::vm::helpers_num2::js_pow(a, b),
        M::Atan2 => a.atan2(b),
        M::Imul => {
            (crate::vm::helpers_num2::to_uint32(a)
                .wrapping_mul(crate::vm::helpers_num2::to_uint32(b)) as i32) as f64
        }
        // Min/Max over exactly two already-numeric args (NaN-sticky; −0<+0, so
        // Min prefers −0 and Max prefers +0 on a tie). Matches eval_math_args.
        M::Min => {
            if a.is_nan() || b.is_nan() {
                f64::NAN
            } else if a == b {
                // tie (incl. ±0): prefer the negative-signed operand
                if a.is_sign_negative() {
                    a
                } else {
                    b
                }
            } else {
                a.min(b)
            }
        }
        M::Max => {
            if a.is_nan() || b.is_nan() {
                f64::NAN
            } else if a == b {
                if a.is_sign_positive() {
                    a
                } else {
                    b
                }
            } else {
                a.max(b)
            }
        }
        // Hypot over exactly two args, through the one scaled implementation
        // the interpreter uses, so the tiers cannot disagree: a ±Inf operand
        // forces +Inf even with a NaN partner, and a representable result is
        // not lost to an intermediate overflow (`Math.hypot(1e300, 1e300)`).
        M::Hypot => crate::vm::helpers_num2::hypot_scaled(&[a, b]),
        // Unary ops never reach here (codegen routes argc==1 to jit_math_unary).
        _ => f64::NAN,
    };
    r.to_bits()
}

/// Win64 helper: `Math.hypot` of three Numbers. PURE.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_math_hypot3(a: u64, b: u64, c: u64) -> u64 {
    crate::vm::helpers_num2::hypot_scaled(&[a, b, c].map(f64::from_bits)).to_bits()
}

/// Win64 helper: `Math.min`, `max` or `hypot` of the `argc` registers at
/// `args`, at most [`crate::codegen::MATH_MANY_MAX`], which the emitted code
/// has already checked hold numbers. PURE. Returns the result's f64 bits.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_math_many(code: u32, args: *const u64, argc: u32) -> u64 {
    let op: crate::bytecode::MathFn = unsafe { core::mem::transmute(code as u8) };
    let mut nums = [0f64; crate::codegen::MATH_MANY_MAX as usize];
    let nums = &mut nums[..argc as usize];
    for (k, n) in nums.iter_mut().enumerate() {
        // SAFETY: the emitter passes the instruction's argument window.
        *n = Value::from_bits(unsafe { *args.add(k) }).as_f64();
    }
    crate::vm::helpers_num2::math_reduce(op, nums).to_bits()
}

/// Win64 helper: read a captured local's cell (`CellGet`). `cell_bits` is the
/// register's Value (a Heap-tagged cell); returns the cell's inner Value bits,
/// or `SELF_CALL_DEOPT` when the cell is still UNINITIALIZED (TDZ) so the region
/// bails and the interpreter throws the ReferenceError. PURE read: a single heap
/// load, NO allocation, NO user code, NO GC safe point. The returned bits are
/// stored straight into a frame register (a GC root) by the caller, so nothing
/// is held un-rooted. SOUNDNESS: a closure invoked by a Call/CallMethod earlier
/// in the SAME region can mutate the cell — but this helper is emitted as a
/// per-op load (never hoisted across a call), so each execution re-reads the
/// live value.
///
/// # Safety
/// `vm` is a valid `*const Vm`; `cell_bits` is a Heap-tagged cell Value.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_cell_get(vm: *mut core::ffi::c_void, cell_bits: u64) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    let idx = Value::from_bits(cell_bits).heap_index();
    let v = vm.heap.cell_get(idx);
    if v.is_uninitialized() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    v.bits()
}

/// Win64 helper: `obj["name" + i]` (`GetIndexConcat`), the fused computed-key
/// read. Handles ONLY the non-observable fast path — an Int key, a plain-Object
/// receiver that is not the global object or a namespace, and an own DATA hit —
/// which is exactly the shape `Vm::get_index_concat` short-circuits, and which
/// allocates nothing (the key is built into a reused scratch buffer) and runs no
/// user code. Anything else returns `SELF_CALL_DEOPT` so the interpreter
/// materialises the key and does the full computed read.
///
/// `packed = (func_id << 32) | name_idx`, keeping this to four register args.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_get_index_concat(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    packed: u64,
    key_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let obj = Value::from_bits(obj_bits);
    let key = Value::from_bits(key_bits);
    if !key.is_int() || !obj.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let oidx = obj.heap_index();
    if (oidx == vm.global_this && vm.global_this != 0)
        || (!vm.module_namespaces.is_empty() && vm.module_namespaces.contains_key(&oidx))
        || (!vm.deferred_ns_state.is_empty() && vm.deferred_ns_state.contains_key(&oidx))
        || !matches!(vm.heap.get(oidx), HeapObj::Object(_))
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let func_id = (packed >> 32) as u32;
    let name = packed as u32;
    let prefix = vm.func(func_id as usize).string_constants[name as usize].as_str();
    let mut stack_buf = [0u8; 64];
    let hit = if let Some(full) = crate::vm::coerce::format_concat_key_stack(&mut stack_buf, prefix, key.as_int()) {
        match vm.heap.get(oidx) {
            HeapObj::Object(m) => match m.pos(full) {
                Some(i) if !m.attr_at(i).accessor && !m.val_at(i).is_uninitialized() => {
                    Some(m.val_at(i))
                }
                _ => None,
            },
            _ => None,
        }
    } else {
        let mut scratch = std::mem::take(&mut vm.idx_key_scratch);
        vm.build_concat_key(&mut scratch, name, key.as_int(), func_id);
        let h = match vm.heap.get(oidx) {
            HeapObj::Object(m) => match m.pos(&scratch) {
                Some(i) if !m.attr_at(i).accessor && !m.val_at(i).is_uninitialized() => {
                    Some(m.val_at(i))
                }
                _ => None,
            },
            _ => None,
        };
        vm.idx_key_scratch = scratch;
        h
    };
    match hit {
        Some(v) => v.bits(),
        // A miss must take the interpreter's slow path (prototype chain,
        // accessors, arrays) — it is not "undefined".
        None => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Win64 helper for `ToConcatKey`: identity for every primitive and for heap
/// strings (their deferred concat at the store runs no user code); the deopt
/// sentinel for a non-string heap value, whose ToPrimitive protocol is user
/// code the interpreter must run. PURE on the non-deopt path — no alloc, so no
/// refetch.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `v_bits` is a valid Value rooted in the caller.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_to_concat_key(vm: *mut core::ffi::c_void, v_bits: u64) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    let v = Value::from_bits(v_bits);
    if !v.is_heap() || vm.heap.is_str_like(v.heap_index()) {
        v_bits
    } else {
        crate::codegen::SELF_CALL_DEOPT
    }
}

env_off_switch! {
    /// `ZIPP_NO_CONCAT_APPEND=1` restores the pre-B86 behaviour: a NEW key at a
    /// JIT'd `obj["name" + i] = v` deopts instead of appending. Exists so the change
    /// is A/B-able with `--ab-env` on ONE binary and bisectable without a rebuild.
    #[cfg(jit_native)]
    #[inline]
    fn concat_append_enabled() = "ZIPP_NO_CONCAT_APPEND"
}

/// `ZIPP_ICSTATS=1` engagement counters for the fused computed-write helper.
/// `hit` and `add` are writes completed by the shared allocation-free prefix;
/// `slow` declined before an observable change and used the historical
/// delegated/deopt path. Off-switch code uses the old helper entry, for which a
/// new key deliberately counts as `slow` and `add` stays zero.
#[cfg(jit_native)]
mod concatsetstats {
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

    static ON: AtomicU8 = AtomicU8::new(2);
    static HIT: AtomicU64 = AtomicU64::new(0);
    static ADD: AtomicU64 = AtomicU64::new(0);
    static SLOW: AtomicU64 = AtomicU64::new(0);

    #[inline]
    fn enabled() -> bool {
        match ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => {
                let v = crate::icstats_enabled() as u8;
                ON.store(v, Ordering::Relaxed);
                v == 1
            }
        }
    }

    #[inline]
    pub(super) fn hit() {
        if enabled() {
            HIT.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    pub(super) fn add() {
        if enabled() {
            ADD.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    pub(super) fn slow() {
        if enabled() {
            SLOW.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn dump() -> (u64, u64, u64) {
        (
            HIT.load(Ordering::Relaxed),
            ADD.load(Ordering::Relaxed),
            SLOW.load(Ordering::Relaxed),
        )
    }
}

#[cfg(jit_native)]
pub use concatsetstats::dump as concat_set_stats;

/// Historical Win64 entry for a region `SetIndexConcat`. It serves an own data
/// hit, but delegates a new key through `Vm::set_index_concat` and returns the
/// generic zero-success result, so its emitter must retain the unconditional
/// pinned-pointer/snapshot refetch. `ZIPP_NO_CONCAT_PURE_APPEND=1` selects this
/// entry at codegen time and restores the pre-change emission and helper path.
///
/// `packed = (func_id << 32) | name_idx`; `val` rides the stack as arg 5.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; all bits are valid rooted Values.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_set_index_concat(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    packed: u64,
    key_bits: u64,
    val_bits: u64,
) -> u64 {
    jit_set_index_concat_impl(vm, obj_bits, packed, key_bits, val_bits, false)
}

/// Pure-success sibling of [`jit_set_index_concat`]. An own writable-data hit
/// or proven-clean new append returns `CONCAT_SET_PURE`; generated code may skip
/// all pin/snapshot refetches only for that sentinel. A slow case is still the
/// exact historical delegation and returns zero / `CALL_THREW` / deopt.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_set_index_concat_pure(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    packed: u64,
    key_bits: u64,
    val_bits: u64,
) -> u64 {
    jit_set_index_concat_impl(vm, obj_bits, packed, key_bits, val_bits, true)
}

#[cfg(jit_native)]
#[inline(always)]
fn jit_set_index_concat_impl(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    packed: u64,
    key_bits: u64,
    val_bits: u64,
    pure_entry: bool,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let obj = Value::from_bits(obj_bits);
    let key = Value::from_bits(key_bits);
    if !key.is_int() || !obj.is_heap() {
        concatsetstats::slow();
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let func_id = (packed >> 32) as u32;
    let name = packed as u32;
    let append = concat_append_enabled();
    let prefix = vm.func(func_id as usize).string_constants[name as usize].as_str();
    let mut stack_buf = [0u8; 64];
    let fast = if let Some(full) = crate::vm::coerce::format_concat_key_stack(&mut stack_buf, prefix, key.as_int()) {
        vm.try_set_index_concat_prebuilt(
            obj,
            full,
            Value::from_bits(val_bits),
            pure_entry && append,
        )
    } else {
        let mut scratch = std::mem::take(&mut vm.idx_key_scratch);
        vm.build_concat_key(&mut scratch, name, key.as_int(), func_id);
        let f = vm.try_set_index_concat_prebuilt(
            obj,
            &scratch,
            Value::from_bits(val_bits),
            pure_entry && append,
        );
        vm.idx_key_scratch = scratch;
        f
    };
    let out = match fast {
        super::indexing_date::ConcatSetFast::Hit => {
            concatsetstats::hit();
            if pure_entry {
                crate::codegen::CONCAT_SET_PURE
            } else {
                0
            }
        }
        super::indexing_date::ConcatSetFast::Add => {
            concatsetstats::add();
            debug_assert!(pure_entry && append);
            crate::codegen::CONCAT_SET_PURE
        }
        // B86: a NEW key used to deopt here, and that was the whole cost of
        // `polymorphic-objects`. Its dict-churn loop builds a FRESH `{}` per
        // outer iteration and writes 60 computed keys into it, so every single
        // write missed, deopted, and — 65 deopts being past `OSR_DEOPT_LIMIT` —
        // got the region EVICTED and blacklisted. The profiler caught it: that
        // row ran **60.5% interpreted** while reporting only six decline
        // messages, because the loop was not being rejected, it was being
        // thrown away after compiling.
        //
        // Delegating to `set_index_concat` — the exact function the interpreter's
        // `Instr::SetIndexConcat` arm calls — makes the semantics identical BY
        // CONSTRUCTION rather than by re-derivation: extensibility, a
        // prototype-chain setter, `__proto__`, canonical-index keys, frozen and
        // sealed receivers, and the strict-mode TypeError all keep whatever
        // behaviour that path already has.
        //
        // It can allocate (the key `String`, the three `Vec` growths) and it can
        // run USER CODE (an inherited setter), so the emitter re-derives the
        // pinned r13/r14 and the TypedArray snapshots after this call — the same
        // treatment every other allocating helper gets. A throw becomes
        // `CALL_THREW` rather than the redo sentinel, because the append may
        // already have run a setter's side effects and re-executing the op in
        // the interpreter would run them twice.
        super::indexing_date::ConcatSetFast::Slow if !append => {
            concatsetstats::slow();
            crate::codegen::SELF_CALL_DEOPT
        }
        super::indexing_date::ConcatSetFast::Slow => {
            concatsetstats::slow();
            let strict = vm.func(func_id as usize).is_strict;
            let o = Value::from_bits(obj_bits);
            let v = Value::from_bits(val_bits);
            match vm.set_index_concat(o, name, key, v, strict, func_id) {
                Ok(()) => 0,
                Err(t) => vm.jit_thrown_to_sentinel(t),
            }
        }
    };
    out
}

/// Win64 helper for the narrow MEM-tier ordinary `DeleteIndex` lane. It serves
/// only a non-negative tagged Int key on an exact, descriptor-free Array that
/// is not an arguments exotic. Such a key is necessarily a canonical array
/// index (the Int payload is i32, hence below 2^32-1), and deleting it is always
/// configurable/successful: replace the dense slot with HOLE when it exists,
/// keep `length`, and bump the receiver version exactly like `delete_prop`.
///
/// Every guard runs before the first mutation. A negative Int is a named key;
/// double -0 / integral doubles / larger indices need ToPropertyKey semantics;
/// an `arr_props` entry can be sealed/frozen or a special descriptor; and an
/// arguments object must sever its parameter map. All of those return
/// `SELF_CALL_DEOPT` so the interpreter re-executes the untouched operation.
///
/// This helper cannot allocate, re-enter, throw, or reallocate the element Vec.
/// Existing array-pin `{identity, base, len}` snapshots therefore stay valid;
/// a later pinned read observes the written HOLE and takes its normal hole arm.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; both Values are rooted in the caller's frame.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_delete_index(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    key_bits: u64,
) -> u64 {
    let obj = Value::from_bits(obj_bits);
    let key = Value::from_bits(key_bits);
    if !obj.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: exclusive view for one in-place slot delete + version bump;
    // no allocation or user-code call occurs on the supported paths.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = obj.heap_index();
    if key.is_heap() {
        // Plain-object `delete obj[str_or_sym]` (e.g. `delete element.properties[MARK]`):
        // shares `delete_prop_ordinary_fast_key`'s exact negative guards and only
        // settles `Some(true)` so non-configurable strict-mode throws stay on the
        // interpreter.
        let mut stack_buf = [0u8; 96];
        let (klen, is_sym) = match vm.heap.get(key.heap_index()) {
            HeapObj::Str(js) => {
                let b = js.as_bytes();
                if b.len() <= stack_buf.len() && js.is_wellformed() {
                    stack_buf[..b.len()].copy_from_slice(b);
                    (b.len(), false)
                } else {
                    return crate::codegen::SELF_CALL_DEOPT;
                }
            }
            HeapObj::Symbol { prop_key, .. } => {
                let b = prop_key.as_bytes();
                if b.len() <= stack_buf.len() {
                    stack_buf[..b.len()].copy_from_slice(b);
                    (b.len(), true)
                } else {
                    return crate::codegen::SELF_CALL_DEOPT;
                }
            }
            _ => return crate::codegen::SELF_CALL_DEOPT,
        };
        let k = unsafe { std::str::from_utf8_unchecked(&stack_buf[..klen]) };
        return if vm.delete_prop_ordinary_fast_key(idx, k, is_sym) == Some(true) {
            Value::TRUE.bits()
        } else {
            crate::codegen::SELF_CALL_DEOPT
        };
    }
    if !key.is_int() || key.as_int() < 0 {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if vm.arr_props.contains_key(&idx)
        || vm.arguments_objs.contains_key(&idx)
        || !matches!(vm.heap.get(idx), HeapObj::Array(_))
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let i = key.as_int() as usize;
    if let HeapObj::Array(items) = vm.heap.get_mut(idx) {
        if let Some(slot) = items.get_mut(i) {
            *slot = Value::HOLE;
        }
    }
    // The interpreter bumps even for an OOB index or an already-HOLE slot.
    vm.heap.bump_version(idx);
    Value::TRUE.bits()
}

/// Win64 helper for a region `DeleteIndexConcat` (`delete obj["name" + i]`) --
/// W19 M3. The delete loop of `polymorphic-objects` was the ONLY op keeping its
/// region off the JIT: `region_mem.rs` had no `Delete` arm at all, so
/// `[145,155]` was permanently blacklisted and the 900k-delete loop ran wholly
/// interpreted.
///
/// The helper does NOT re-derive the semantics: it calls
/// `Vm::delete_index_concat`, the exact function the interpreter's
/// `Instr::DeleteIndexConcat` arm calls, so the strict-mode TypeError, the
/// no-alloc scratch-key fast path, the global/module-namespace exclusions and
/// the full `delete_property` waterfall (Proxy `deleteProperty` trap, array
/// `length`, non-configurable -> `false`) all keep whatever behaviour that path
/// already has. There is therefore NO deopt sentinel -- every receiver shape is
/// served -- and the only non-Value return is `CALL_THREW`.
///
/// `packed = (func_id << 32) | name_idx`; `strict` rides the stack as arg 5.
///
/// Two consequences the emitter must honour, both stronger here than for
/// `SetIndexConcat`:
///  * it CAN allocate (the slow path materialises the key `String`) and it CAN
///    run USER CODE (a Proxy trap), so `emit_refetch_pinned` after the call is
///    mandatory -- and a successful delete SHIFTS every later slot and calls
///    `bump_version`, so every IC entry recorded against the receiver is stale;
///  * a throw becomes `CALL_THREW`, never the redo sentinel: a strict-mode
///    `delete` that returns `false` throws AFTER the (failed) delete, and a
///    Proxy trap may already have run arbitrary side effects, so re-executing
///    the op in the interpreter would run them twice.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; all bits are valid rooted Values.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_delete_index_concat(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    packed: u64,
    key_bits: u64,
    strict: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let func_id = (packed >> 32) as u32;
    let name = packed as u32;
    let obj = Value::from_bits(obj_bits);
    let key = Value::from_bits(key_bits);
    match vm.delete_index_concat(obj, name, key, strict != 0, func_id) {
        Ok(v) => v.bits(),
        Err(t) => vm.jit_thrown_to_sentinel(t),
    }
}

/// Win64 helper: write a captured cell (`CellSet`). A cell is one heap slot and
/// the store is unconditional — no TDZ check (that is `CellSetChecked`), no
/// allocation, no user code, no GC safe point — so it needs no pinned-pointer
/// refetch, exactly like `jit_cell_get`. Always succeeds; returns 0.
///
/// Admitting the WRITE matters because one captured-variable assignment used to
/// decline the entire enclosing region: a loop writing a captured local measured
/// 26-35 ns/iteration against 2.7 for the identical loop over a non-captured
/// local, and these are markdown-render's only region declines.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_cell_set(
    vm: *mut core::ffi::c_void,
    cell_bits: u64,
    val_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let idx = Value::from_bits(cell_bits).heap_index();
    vm.heap.cell_set(idx, Value::from_bits(val_bits));
    0
}

/// Win64 helper: write one of the running closure's captured cells (`UpvalSet`).
/// Resolves the closure from the TOP frame with the same reasoning as
/// `jit_upval_get`, and bails on a malformed closure rather than unwinding
/// across the FFI boundary. Returns 0, or `SELF_CALL_DEOPT`.
///
/// The helper is a PURE PREFIX on every case that needs interpreter semantics:
/// a captured `const`, a named-function-expression self binding, and a lexical
/// cell still in its TDZ all decline before the store. Replaying `UpvalSet` in
/// the interpreter then produces the required TypeError / strict-vs-sloppy
/// named-function behaviour / ReferenceError exactly once. These checks are
/// load-bearing: unlike `CellSet`, `UpvalSet` is PutValue through an outer
/// environment and is not an unconditional cell store.
///
/// # Safety
/// `vm` is a valid `*mut Vm`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_upval_set(
    vm: *mut core::ffi::c_void,
    idx: u32,
    val_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let cur_closure = match vm.frames.last() {
        Some(f) => f.closure,
        None => return crate::codegen::SELF_CALL_DEOPT,
    };
    if cur_closure == NO_CLOSURE || cur_closure as usize >= vm.heap.len() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let cell = match vm.heap.get(cur_closure) {
        crate::heap::HeapObj::Closure { upvalues, .. } => {
            match upvalues.as_cells().and_then(|s| s.get(idx as usize)) {
                Some(&c) => c,
                None => return crate::codegen::SELF_CALL_DEOPT,
            }
        }
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    // Upvalue lists are compiler-created and normally cannot be malformed, but
    // this is an extern helper: never let a corrupt/stale cell index panic (and
    // unwind) across the generated-code ABI boundary. A reclaimed slot also is
    // not a Cell, even if its index remains in range.
    if cell as usize >= vm.heap.len() || !matches!(vm.heap.get(cell), crate::heap::HeapObj::Cell) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if (!vm.const_cells.is_empty() && vm.const_cells.contains(&cell))
        || (!vm.fn_name_cells.is_empty() && vm.fn_name_cells.contains(&cell))
        || vm.heap.cell_get(cell).is_uninitialized()
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    vm.heap.cell_set(cell, Value::from_bits(val_bits));
    0
}

/// Win64 helper: read one of the running closure's captured cells (`UpvalGet`).
/// Resolves the closure from the TOP frame — the OSR region runs in place in
/// that frame, and every helper call returns/pops before the next region op, so
/// `frames.last()` is always the region's frame (matching the interpreter's
/// `cur_closure = frames[len-1].closure`). Returns the inner Value bits, or
/// `SELF_CALL_DEOPT` for a TDZ cell or a malformed-closure edge (interpreter
/// handles it). PURE: heap loads only, no alloc, no user code, no GC safe point.
/// Same per-op no-hoist soundness as `jit_cell_get`.
///
/// # Safety
/// `vm` is a valid `*const Vm`; the region runs inside a frame with a closure.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_upval_get(vm: *mut core::ffi::c_void, idx: u32) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    let cur_closure = match vm.frames.last() {
        Some(f) => f.closure,
        None => return crate::codegen::SELF_CALL_DEOPT,
    };
    if cur_closure == NO_CLOSURE || cur_closure as usize >= vm.heap.len() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // Guard the closure is a real Closure (the interpreter would panic on a
    // malformed one; across an FFI boundary we must NOT unwind — bail instead).
    let cell = match vm.heap.get(cur_closure) {
        crate::heap::HeapObj::Closure {
            upvalues: crate::heap::Upvals::Vals { len, vals },
            ..
        } => {
            let i = idx as usize;
            return if i < *len as usize {
                vals[i].bits()
            } else {
                crate::codegen::SELF_CALL_DEOPT
            };
        }
        crate::heap::HeapObj::Closure { upvalues, .. } => {
            match upvalues.as_cells().and_then(|s| s.get(idx as usize)) {
                Some(&c) => c,
                None => return crate::codegen::SELF_CALL_DEOPT,
            }
        }
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    if cell as usize >= vm.heap.len() || !matches!(vm.heap.get(cell), crate::heap::HeapObj::Cell) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let v = vm.heap.cell_get(cell);
    if v.is_uninitialized() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    v.bits()
}

/// Resolve one captured cell for a Tier-C whole-function activation. Unlike a
/// loop region, a native cross-call deliberately has no interpreter `Frame`, so
/// its exact activation identity is installed in the VM for the native entry's
/// dynamic extent. Keeping this resolver distinct from
/// `jit_upval_get` prevents an interpreter re-entry nested inside Tier C from
/// accidentally reading the suspended native caller's closure.
#[cfg(jit_native)]
impl<'p> Vm<'p> {
    /// Install every Tier-C activation's exact root identities. The returned
    /// token restores the complete previous state. A full stack returns `None`
    /// BEFORE native entry, so the caller must take its ordinary Frame-backed
    /// interpreter route; it is never safe to overwrite active root ids and
    /// rely on Rust locals across a JS GC safe point.
    ///
    /// `upvals_raw` (B189) is `closure`'s live `upvalues` base pointer, or 0
    /// for none — callers resolve it (usually from a match they already
    /// perform, see [`Vm::resolve_upvals_raw`]) so the emitted `UpvalGet`
    /// reads captures without any per-access closure resolution.
    /// `closure`'s live `upvalues` base (0 = none / not a closure), for
    /// callers of [`Vm::enter_tierc_activation`] that have not already
    /// matched the heap object. Bounds-guarded: test fixtures install
    /// synthetic ids.
    #[inline]
    pub(crate) fn resolve_upvals_raw(&self, closure: u32) -> u64 {
        if closure == NO_CLOSURE || closure as usize >= self.heap.len() {
            return 0;
        }
        match self.heap.get(closure) {
            crate::heap::HeapObj::Closure { upvalues, .. } if !upvalues.is_empty() => {
                crate::heap::encode_upvals_mirror(closure, upvalues)
            }
            _ => 0,
        }
    }

    /// Whether one more native call level would pass this VM's cap.
    #[inline(always)]
    pub(crate) fn at_call_cap(&self) -> bool {
        let at = self.jit.hot.call_depth >= self.jit_call_cap;
        if at && crate::jitlog_enabled() {
            eprintln!("[jit] native call cap depth={}", self.jit.hot.call_depth);
        }
        at
    }

    /// Duplicate a suspended frame-free activation's `(closure, callee)` pair
    /// (word 1 of `prior`) as a GC root, leaving two levels under this VM's
    /// call cap. `false`, with nothing done, when full.
    #[inline(always)]
    fn root_activation(&mut self, prior: [u64; 3]) -> bool {
        self.jit_tierc_activation_stack.len() + 2 < self.jit_call_cap as usize
            && self.jit_tierc_activation_stack.push_pair(prior[1])
    }

    /// The running activation's state as its three words, read whole (see
    /// `TiercActivationState::_pad0`).
    #[inline(always)]
    fn tierc_activation_words(&self) -> [u64; 3] {
        let p = &self.jit_tierc_activation as *const TiercActivationState as *const [u64; 3];
        // SAFETY: `repr(C)`, 24 bytes at 8-byte alignment, every byte a field.
        unsafe { p.read() }
    }

    /// Install an activation state, written as three whole words.
    #[inline(always)]
    fn set_tierc_activation_words(&mut self, w: [u64; 3]) {
        let p = &mut self.jit_tierc_activation as *mut TiercActivationState as *mut [u64; 3];
        // SAFETY: as `tierc_activation_words`; `w` is a valid state's words.
        unsafe { p.write(w) };
    }

    #[inline(always)]
    pub(crate) fn enter_tierc_activation(
        &mut self,
        closure: u32,
        callee: u32,
        frame_free: bool,
        upvals_raw: u64,
    ) -> Option<TiercActivationToken> {
        // A frame-backed outer entry is restored from the token and therefore
        // does not consume a root-stack slot. Leave two slots of headroom below
        // the native-call limit so a chain that starts in such a real Frame
        // still reaches this cap while the cross-call helper can decline cleanly
        // before native entry. Deep recursion is cold and semantics stay exact.
        let prior = self.tierc_activation_words();
        // `active && frame_free`: bytes 0 and 1 of the first word.
        let rooted_prior = prior[0] & 0x0101 == 0x0101;
        if rooted_prior {
            // The token is a Rust local and is invisible to VM GC. Duplicate
            // only a suspended frame-free state here; a frame-backed prior is
            // already rooted by its still-live interpreter Frame. B243: the
            // stack is a fixed array; a full stack declines before entry.
            if !self.root_activation(prior) {
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[jit] Tier-C activation-root stack full depth={} frame_free={frame_free}",
                        self.jit_tierc_activation_stack.len()
                    );
                }
                return None;
            }
            activationrootstats::nested_under_frame_free();
        }
        self.set_tierc_activation_words(
            TiercActivationState::new(true, frame_free, closure, callee, upvals_raw).to_words(),
        );
        Some(TiercActivationToken { prior, rooted_prior })
    }

    /// Restore the state replaced by [`Vm::enter_tierc_activation`]. Called
    /// immediately after native return, before any throw, bailout, replay, or
    /// metering continuation can re-enter the VM.
    #[inline(always)]
    pub(crate) fn leave_tierc_activation(&mut self, token: TiercActivationToken) {
        if token.rooted_prior {
            let rooted = self.jit_tierc_activation_stack.pop();
            let expected = TiercActivationState::from_words(token.prior);
            debug_assert_eq!(
                rooted,
                Some([expected.closure, expected.callee]),
                "Tier-C activation-root stack imbalance"
            );
        }
        self.set_tierc_activation_words(token.prior);
    }
}

#[cfg(all(test, jit_native))]
mod tierc_activation_root_tests {
    use super::*;

    fn fixture() -> Program {
        let source = "var ready = true;";
        let ast = crate::front::parse_script(source).expect("source parses");
        crate::compile::compile_program(&ast, source).expect("source compiles")
    }

    fn state(closure: u32, callee: u32, frame_free: bool) -> TiercActivationState {
        TiercActivationState::new(true, frame_free, closure, callee, 0)
    }

    #[test]
    fn token_roots_only_suspended_frame_free_state_and_restores_exactly() {
        let program = fixture();
        let mut vm = Vm::new(&program);

        let frame_state = state(10, 11, false);
        let frame_token = vm
            .enter_tierc_activation(frame_state.closure, frame_state.callee, false, 0)
            .expect("first entry");
        assert_eq!(vm.jit_tierc_activation, frame_state);
        assert!(vm.jit_tierc_activation_stack.is_empty());

        let cross_state = state(20, 21, true);
        let cross_token = vm
            .enter_tierc_activation(cross_state.closure, cross_state.callee, true, 0)
            .expect("cross entry");
        assert_eq!(vm.jit_tierc_activation, cross_state);
        assert!(
            vm.jit_tierc_activation_stack.is_empty(),
            "the real Frame already roots the suspended frame-backed state"
        );

        let nested_state = state(30, 31, false);
        let nested_token = vm
            .enter_tierc_activation(nested_state.closure, nested_state.callee, false, 0)
            .expect("nested direct entry");
        assert_eq!(vm.jit_tierc_activation, nested_state);
        assert_eq!(
            vm.jit_tierc_activation_stack.as_slice(),
            &[[cross_state.closure, cross_state.callee]],
            "the suspended frame-free state must stay visible to VM GC"
        );

        vm.leave_tierc_activation(nested_token);
        assert_eq!(vm.jit_tierc_activation, cross_state);
        assert!(vm.jit_tierc_activation_stack.is_empty());
        vm.leave_tierc_activation(cross_token);
        assert_eq!(vm.jit_tierc_activation, frame_state);
        assert!(vm.jit_tierc_activation_stack.is_empty());
        vm.leave_tierc_activation(frame_token);
        assert_eq!(vm.jit_tierc_activation, TiercActivationState::EMPTY);
        assert!(vm.jit_tierc_activation_stack.is_empty());
    }

    #[test]
    fn frame_free_root_cap_declines_without_mutating_state() {
        let program = fixture();
        let mut vm = Vm::new(&program);
        let cap = vm.jit_call_cap as usize - 2;
        let mut tokens = Vec::with_capacity(cap + 1);

        tokens.push(
            vm.enter_tierc_activation(100, 101, true, 0)
                .expect("first frame-free entry"),
        );
        for depth in 0..cap {
            tokens.push(
                vm.enter_tierc_activation(200 + depth as u32, 300 + depth as u32, true, 0)
                    .unwrap_or_else(|| panic!("entry {depth} reached the cap too early")),
            );
        }
        assert_eq!(vm.jit_tierc_activation_stack.len(), cap);
        let current = vm.jit_tierc_activation;
        let rooted = vm.jit_tierc_activation_stack.clone();
        assert!(
            vm.enter_tierc_activation(900, 901, true, 0).is_none(),
            "the frame-free root cap must decline before native entry"
        );
        assert_eq!(vm.jit_tierc_activation, current);
        assert_eq!(vm.jit_tierc_activation_stack, rooted);

        for token in tokens.into_iter().rev() {
            vm.leave_tierc_activation(token);
        }
        assert_eq!(vm.jit_tierc_activation, TiercActivationState::EMPTY);
        assert!(vm.jit_tierc_activation_stack.is_empty());
    }

    #[test]
    fn token_words_carry_every_field() {
        let states = [
            TiercActivationState::EMPTY,
            state(0, 0, false),
            state(u32::MAX - 1, 7, true),
            TiercActivationState::new(false, true, 0x8000_0001, u32::MAX, 0xFFFF_8000_1234_5678),
        ];
        for s in states {
            assert_eq!(TiercActivationState::from_words(s.to_words()), s);
            // The words are the state's bytes as they lie: what the whole-word
            // reads and writes move.
            // SAFETY: `repr(C)`, 24 bytes at 8-byte alignment, every byte a field.
            let raw = unsafe { (&s as *const TiercActivationState as *const [u64; 3]).read() };
            assert_eq!(raw, s.to_words());
        }
        // A restore through a token gives back exactly the state it replaced.
        let program = fixture();
        let mut vm = Vm::new(&program);
        vm.jit_tierc_activation = states[3];
        let token = vm.enter_tierc_activation(5, 6, true, 0x40).expect("entry");
        vm.leave_tierc_activation(token);
        assert_eq!(vm.jit_tierc_activation, states[3]);
    }
}

#[cfg(jit_native)]
#[inline]
fn jit_tierc_cell(vm: &Vm<'_>, idx: u32) -> Option<u32> {
    // B189 / Sprint 14B: the entry installed the activation's encoded
    // `upvals_mirror` word (`TiercActivationState::upvals_raw`):
    // - 0: no upvalues
    // - bits 63|62 (`UPVAL_MIRROR_PACKED3_BIT`): 3 cells packed into 20+20+20 bits
    // - bits 63|61 (`UPVAL_MIRROR_INLINE_IDX_BIT`): 4..=10 cells inline at `objs[cidx]`
    // - bit 63 (`UPVAL_MIRROR_PACKED_BIT`): 1..=2 cells packed into low/high halves
    // - otherwise: live `Upvals::Heap` buffer pointer (> 10 upvalues, or 3 >= 2^20).
    let raw = vm.jit_tierc_activation.upvals_raw;
    if raw == 0 {
        return None;
    }
    let cell = if raw & crate::heap::UPVAL_MIRROR_PACKED3_BIT
        == crate::heap::UPVAL_MIRROR_PACKED3_BIT
    {
        match idx {
            0 => (raw & 0x000F_FFFF) as u32,
            1 => ((raw >> 20) & 0x000F_FFFF) as u32,
            2 => ((raw >> 40) & 0x000F_FFFF) as u32,
            _ => return None,
        }
    } else if raw & crate::heap::UPVAL_MIRROR_INLINE_IDX_BIT
        == crate::heap::UPVAL_MIRROR_INLINE_IDX_BIT
    {
        let cidx = raw as u32;
        if (cidx as usize) >= vm.heap.len() {
            return None;
        }
        match vm.heap.get(cidx) {
            HeapObj::Closure { upvalues, .. } => *upvalues.as_cells()?.get(idx as usize)?,
            _ => return None,
        }
    } else if raw & crate::heap::UPVAL_MIRROR_PACKED_BIT != 0 {
        if idx == 0 {
            raw as u32
        } else if idx == 1 {
            ((raw >> 32) & 0x1FFF_FFFF) as u32
        } else {
            return None;
        }
    } else {
        // SAFETY: an untagged non-zero word is a live `Upvals::Heap` buffer
        // pointer installed by a real Tier-C entry, and `idx` is a compile-time
        // upvalue index of the fid whose code is running.
        unsafe { *(raw as *const u32).add(idx as usize) }
    };
    ((cell as usize) < vm.heap.len() && matches!(vm.heap.get(cell), crate::heap::HeapObj::Cell))
        .then_some(cell)
}

/// B189b: open a cross-call callee window AND install the callee's activation
/// for the EMITTED call lane. `new_base_ptr` is the caller's window top
/// (`rbx + caller_regs*8`); `reg_count` the callee frame size; `callee_idx`
/// the callee's heap slot (the lane's fid guard already matched it, so it is
/// a plain Func/Closure). The EMITTED code saves the prior activation's three
/// qwords BEFORE this call and restores them inline after the callee returns;
/// this helper additionally duplicates a frame-free-active prior onto the GC
/// root stack — exactly `enter_tierc_activation`'s contract — and reports it
/// via bit 1 so the emitted code pops the duplicate (`jit_cross3_unroot`).
///
/// Returns the window base pointer with bit 0 = "slots freshly zero-filled"
/// (the resize path — emitted mask stores may be skipped) and bit 1 =
/// "prior was duplicated on the root stack"; 0 when the emitted lane must
/// fall back to the full helper (non-contiguous top / overflow / root-stack
/// cap) — in which case NO state was changed, so the helper replays from
/// scratch as a pure prefix.
///
/// # Safety
/// `vm` is the live VM; `new_base_ptr` points into its pinned register file;
/// `callee_idx` is the live heap slot the lane's guards validated.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_cross3_enter(
    vm: *mut core::ffi::c_void,
    new_base_ptr: *mut u64,
    reg_count: u32,
    callee_idx: u32,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let regs_base = vm.regs.as_ptr() as usize;
    let nb = (new_base_ptr as usize - regs_base) / 8;
    if nb != vm.regs.len() {
        return 0;
    }
    let needed = nb + reg_count as usize;
    if vm.regs_would_overflow(needed) {
        return 0;
    }
    let prior = vm.tierc_activation_words();
    // `active && frame_free`, as `enter_tierc_activation` reads them.
    let rooted = prior[0] & 0x0101 == 0x0101;
    if rooted {
        if !vm.root_activation(prior) {
            return 0;
        }
        activationrootstats::nested_under_frame_free();
    }
    let upvals_raw = vm.heap.upvals_mirror_of(callee_idx);
    vm.set_tierc_activation_words(
        TiercActivationState::new(true, true, callee_idx, callee_idx, upvals_raw).to_words(),
    );
    let mut out = new_base_ptr as u64;
    if needed <= vm.regs_hw {
        // SAFETY: needed ≤ regs_hw ≤ capacity; [0..regs_hw] was initialized by
        // an earlier resize and the pinned buffer never reallocates, so these
        // slots hold valid (stale) `Value`s the emitted mask stores overwrite.
        unsafe { vm.regs.set_len(needed) };
        crossstats::fill_fast();
    } else {
        vm.regs.resize(needed, Value::UNDEFINED);
        vm.bump_regs_hw(needed);
        crossstats::fill_full();
        out |= 1;
    }
    if rooted {
        out |= 2;
    }
    out
}

/// B189b: pop the root-stack duplicate [`jit_cross3_enter`] pushed for a
/// frame-free-active prior. The emitted code has ALREADY restored the prior
/// activation inline; the popped duplicate must equal it.
///
/// # Safety
/// Called exactly once per enter that reported bit 1.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_cross3_unroot(vm: *mut core::ffi::c_void) {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let popped = vm.jit_tierc_activation_stack.pop();
    debug_assert_eq!(
        popped,
        Some([
            vm.jit_tierc_activation.closure,
            vm.jit_tierc_activation.callee,
        ]),
        "cross3 root-stack imbalance"
    );
}

/// B189b: close the emitted lane's callee window (the `regs.truncate` the
/// full helper performs on every completed call).
///
/// # Safety
/// As [`jit_window_open`]; `new_base_ptr` is the pointer it validated.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_window_close(vm: *mut core::ffi::c_void, new_base_ptr: *mut u64) {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let nb = (new_base_ptr as usize - vm.regs.as_ptr() as usize) / 8;
    vm.regs.truncate(nb);
}

/// Allocate a rest-parameter `Array` from a raw pointer slice (used by
/// `cross3_dyn_stub` for a `CROSS_DYN_REST_ARRAY` callee, and when a
/// `CROSS_DYN_REST_APPLY` callee's arguments arrived from outside `vm.regs`,
/// e.g., `fn.apply(ctx, heapArray)`).
///
/// # Safety
/// `vm` is valid and `ptr[0..len]` holds `len` live tagged `Value` bits.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_alloc_rest_from_ptr(
    vm: *mut core::ffi::c_void,
    ptr: *const u64,
    len: u32,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let n = len as usize;
    let extra = if n == 0 {
        Vec::new()
    } else {
        let mut v = vm.heap.take_arr_buf(n);
        for i in 0..n {
            // SAFETY: caller guarantees `ptr` points to `n` valid Value bits.
            v.push(Value::from_bits(unsafe { *ptr.add(i) }));
        }
        v
    };
    Value::heap(vm.heap.alloc_array_settled(extra)).bits()
}

/// Materialize a deferred `CROSS_DYN_REST_APPLY` token sitting in `rreg` into
/// a real `HeapObj::Array` in both `[win_ptr + 8*rreg]` and `[win_ptr + 8*arg_slot]`,
/// preserving Array identity across subsequent `apply` calls in the same frame.
///
/// # Safety
/// `vm` is valid and `win_ptr` points to the current frame's base inside `vm.regs`.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_materialize_rest_reg(
    vm: *mut core::ffi::c_void,
    win_ptr: *mut u64,
    rreg: u32,
    arg_slot: u32,
) {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let base = (win_ptr as usize - vm.regs.as_ptr() as usize) / 8;
    let arr = vm.materialize_rest_slot(base + rreg as usize);
    vm.regs[base + arg_slot as usize] = arr;
}

impl Vm<'_> {
    /// Materialize a packed `(rest_slot << 8) | rest_argc` `TAG_INT` token in
    /// `self.regs[rslot]` into a settled `HeapObj::Array` and store it back.
    /// Idempotent: if `self.regs[rslot]` is already a materialized value, returns it.
    #[cfg(jit_native)]
    pub(crate) fn materialize_rest_slot(&mut self, rslot: usize) -> Value {
        let cur = self.regs[rslot];
        if !cur.is_int() {
            return cur;
        }
        let raw = cur.as_int() as u32;
        let rest_argc = (raw & 0xFF) as usize;
        let rest_slot = (raw >> 8) as usize;
        let extra = if rest_argc == 0 {
            Vec::new()
        } else {
            self.heap
                .take_arr_from_slice(&self.regs[rest_slot..rest_slot + rest_argc])
        };
        let arr = Value::heap(self.heap.alloc_array_settled(extra));
        self.regs[rslot] = arr;
        arr
    }
}

/// B189b: COMPLETE an emitted cross call whose callee bailed mid-body — the
/// exact tail of `jit_cross_call_impl` (B184's completion rule: effects have
/// happened; the activation must finish on the interpreter over the same
/// window, never replay). The emitted code has already restored the caller's
/// activation state; depth is still elevated and every path here drops it
/// exactly once. `packed` = `(bail_ip << 32) | (argc << 24) | fid`.
///
/// # Safety
/// Arguments are the emitted lane's own live values (window base it opened,
/// callee bits its guards validated, caller-staged args pointer).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_cross3_finish(
    vm: *mut core::ffi::c_void,
    new_base_ptr: *mut u64,
    packed: u64,
    callee_bits: u64,
    args: *const u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let bail = (packed >> 32) as u32;
    let argc = ((packed >> 24) & 0xFF) as usize;
    let fid = (packed & 0x00FF_FFFF) as u32;
    #[cfg(not(target_arch = "wasm32"))]
    if crate::vm::dispatch::interp_stats::enabled() && vm.pending_throw.is_none() {
        crate::vm::dispatch::interp_stats::bump_region(fid, u32::MAX, bail);
    }
    let regs_base = vm.regs.as_ptr() as usize;
    let new_base = (new_base_ptr as usize - regs_base) / 8;
    if vm.pending_throw.is_some() && !vm.has_lazy_handlers(new_base) {
        // The callee's own deeper call threw and its native code signalled
        // unwind via a bail with the throw pending: unwind, never resume.
        vm.regs.truncate(new_base);
        vm.jit.hot.call_depth -= 1;
        vm.osr_deopt_exempt = true;
        return crate::codegen::CALL_THREW;
    }
    // A throw out of a lazy bracket whose handler push waits for this frame
    // (`jit_lazy_push`) unwinds to it below; a guard bail resumes.
    if vm.frames.len() >= crate::vm::MAX_FRAMES {
        vm.drop_lazy_handlers(new_base);
        let e = vm.alloc_error_from_message("RangeError: Maximum call stack size exceeded");
        vm.pending_throw = Some(e);
        vm.regs.truncate(new_base);
        vm.jit.hot.call_depth -= 1;
        vm.osr_deopt_exempt = true;
        return crate::codegen::CALL_THREW;
    }
    // Materialize a deferred `CROSS_DYN_REST_APPLY` token before handing the
    // frame off to the interpreter so `run_loop` always observes a real Array.
    // An `apply(self, rest)` it resumes at takes that Array too, even if an
    // earlier call of this activation already made it: a Tier O body writes
    // the token it was entered with. Any other call's argument is its own,
    // though a small int can have the token's very bits.
    let (rest_reg, apply_arg1) = {
        let p = vm.func(fid as usize);
        let ip = bail as usize;
        let a1 = match (p.rest_reg, p.code.get(ip)) {
            (Some(rreg), Some(&crate::bytecode::Instr::CallMethod { arg_base, .. }))
                if crate::codegen::rest_apply_site(&p.code, ip, rreg) =>
            {
                Some(arg_base + 1)
            }
            _ => None,
        };
        (p.rest_reg, a1)
    };
    if let Some(rreg) = rest_reg.filter(|_| vm.jit.rest_token_fids.contains(&fid)) {
        let rslot = new_base + rreg as usize;
        if rslot < vm.regs.len() {
            let arr = vm.materialize_rest_slot(rslot);
            if let Some(a1) = apply_arg1 {
                let aslot = new_base + a1 as usize;
                if aslot < vm.regs.len() {
                    vm.regs[aslot] = arr;
                }
            }
        }
    }
    let cv = Value::from_bits(callee_bits);
    let closure = match vm.heap.get(cv.heap_index()) {
        crate::heap::HeapObj::Closure { .. } => cv.heap_index(),
        _ => NO_CLOSURE,
    };
    let regs_end = regs_base + new_base * 8;
    let args_addr = args as usize;
    let arg_win = if args_addr >= regs_base
        && args_addr <= regs_end
        && (args_addr - regs_base) / 8 + argc <= new_base
    {
        ((args_addr - regs_base) / 8) as u32
    } else {
        u32::MAX
    };
    let new_target = std::mem::replace(&mut vm.pending_new_target, Value::UNDEFINED);
    vm.frames.push(Frame {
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
    let stop = vm.frames.len() - 1;
    vm.adopt_lazy_handlers(stop);
    let out = if !vm.finish_lazy_throw(stop) {
        vm.osr_deopt_exempt = true;
        crate::codegen::CALL_THREW
    } else {
        match vm.run_loop(stop) {
            Ok(v) => {
                vm.regs.truncate(new_base);
                v.bits()
            }
            Err(_) => {
                // pending_throw is set; the native chain unwinds and the
                // enclosing interpreter dispatches it to a handler.
                vm.osr_deopt_exempt = true;
                crate::codegen::CALL_THREW
            }
        }
    };
    vm.jit.hot.call_depth -= 1;
    out
}

/// Tier-C captured read. Pure and allocation-free; malformed/TDZ state declines
/// at the exact `UpvalGet` ip so the interpreter supplies the throw semantics.
///
/// # Safety
/// `vm` is the live VM whose Tier-C entry installed its exact activation state.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_tierc_upval_get(vm: *mut core::ffi::c_void, idx: u32) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    let cl = vm.jit_tierc_activation.closure;
    if cl != NO_CLOSURE && (cl as usize) < vm.heap.len() {
        if let crate::heap::HeapObj::Closure {
            upvalues: crate::heap::Upvals::Vals { len, vals },
            ..
        } = vm.heap.get(cl)
        {
            let i = idx as usize;
            return if i < *len as usize {
                vals[i].bits()
            } else {
                crate::codegen::SELF_CALL_DEOPT
            };
        }
    }
    let Some(cell) = jit_tierc_cell(vm, idx) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    let value = vm.heap.cell_get(cell);
    if value.is_uninitialized() {
        crate::codegen::SELF_CALL_DEOPT
    } else {
        value.bits()
    }
}

/// Tier-C captured write. This is a pure prefix on immutable and TDZ cells:
/// decline before the store, then the interpreter resumes at this `UpvalSet`
/// and performs the required TypeError / sloppy self-name no-op / ReferenceError.
///
/// # Safety
/// As [`jit_tierc_upval_get`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_tierc_upval_set(
    vm: *mut core::ffi::c_void,
    idx: u32,
    val_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let Some(cell) = jit_tierc_cell(vm, idx) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    if (!vm.const_cells.is_empty() && vm.const_cells.contains(&cell))
        || (!vm.fn_name_cells.is_empty() && vm.fn_name_cells.contains(&cell))
        || vm.heap.cell_get(cell).is_uninitialized()
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    vm.heap.cell_set(cell, Value::from_bits(val_bits));
    0
}

/// Tier-C fast prefix for the exact compiler sequence
/// `x = (x + 1) | 0` on a captured binding. An Int cell can perform the full
/// sequence as one resolved-cell operation: `wrapping_add` is exactly the
/// final ToInt32 after JavaScript's numeric addition, including
/// `i32::MAX -> i32::MIN`. The OLD Int bits are returned so emitted code can
/// materialize every skipped bytecode destination before continuing.
///
/// Any non-Int value declines before mutation. That is load-bearing: a double
/// uses full Number addition, and an object may run observable `valueOf` code;
/// interpreter replay at the initial UpvalGet supplies both. Immutable and TDZ
/// cells likewise remain the same pure-prefix cases as `jit_tierc_upval_set`.
///
/// # Safety
/// As [`jit_tierc_upval_get`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_tierc_upval_inc_i32(vm: *mut core::ffi::c_void, idx: u32) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let Some(cell) = jit_tierc_cell(vm, idx) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    let old = vm.heap.cell_get(cell);
    if (!vm.const_cells.is_empty() && vm.const_cells.contains(&cell))
        || (!vm.fn_name_cells.is_empty() && vm.fn_name_cells.contains(&cell))
        || !old.is_int()
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    vm.heap
        .cell_set(cell, Value::int(old.as_int().wrapping_add(1)));
    old.bits()
}

/// Tier-C pure prefix for a bounded generic chain of captured assignments of
/// the form `x ^= x SHIFT constant`, where SHIFT is `<<`, `>>`, or `>>>`.
/// `packed` is produced exclusively by the bytecode recognizer: its low nibble
/// is the step count and each following seven-bit instruction contains a
/// two-bit shift kind plus its masked five-bit count.
///
/// The live cell is resolved once and the final i32 is committed once. An
/// immutable, TDZ, malformed, or non-Int cell declines before mutation so the
/// interpreter replays from the first `UpvalGet`, including any observable
/// object/string coercions. The accepted Int path cannot allocate, throw,
/// invoke user code, or trigger GC.
///
/// # Safety
/// As [`jit_tierc_upval_get`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_tierc_upval_xorshift_i32(
    vm: *mut core::ffi::c_void,
    idx: u32,
    packed: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let count = (packed & 0x0f) as usize;
    if !(1..=8).contains(&count) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let Some(cell) = jit_tierc_cell(vm, idx) else {
        return crate::codegen::SELF_CALL_DEOPT;
    };
    let old = vm.heap.cell_get(cell);
    if (!vm.const_cells.is_empty() && vm.const_cells.contains(&cell))
        || (!vm.fn_name_cells.is_empty() && vm.fn_name_cells.contains(&cell))
        || !old.is_int()
    {
        return crate::codegen::SELF_CALL_DEOPT;
    }

    let mut state = old.as_int() as u32;
    for step in 0..count {
        let encoded = ((packed >> (4 + step * 7)) & 0x7f) as u8;
        let kind = encoded & 0x03;
        let amount = u32::from(encoded >> 2);
        let shifted = match kind {
            0 => state.wrapping_shl(amount),
            1 => ((state as i32) >> amount) as u32,
            2 => state >> amount,
            _ => return crate::codegen::SELF_CALL_DEOPT,
        };
        state ^= shifted;
    }
    vm.heap.cell_set(cell, Value::int(state as i32));
    old.bits()
}

/// Read-only guard for a polymorphic leaf-inline site whose observed callees
/// are distinct function objects sharing one FuncProto. Instance identity is
/// irrelevant only for a capture-free, non-arrow ordinary function; re-check
/// those prerequisites defensively as well as the live heap object's `fid`.
/// Bound/native/proxy/wrapped/non-callable values all miss and take the normal
/// call helper. No allocation, GC, throw, or user-code re-entry is possible.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_leaf_same_func_proto(
    vm: *mut core::ffi::c_void,
    callee_bits: u64,
    fid: u32,
) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    let callee = Value::from_bits(callee_bits);
    if !callee.is_heap()
        || callee.heap_index() as usize >= vm.heap.len()
        || vm.get_function_realm(callee) != 0
        // B242: a closure carries a dynamic eval scope only if a direct eval
        // ran; the map is empty otherwise, and the probe is per call.
        || (!vm.closure_eval_scope.is_empty()
            && vm.closure_eval_scope.contains_key(&callee.heap_index()))
    {
        // Sloppy call `this` is realm-sensitive. The plan bakes the main-realm
        // global, so a live child-realm instance must take OrdinaryCallBindThis
        // through the unchanged call helper. A closure carrying a dynamic eval
        // scope can resolve the same bytecode's Global ops somewhere other than
        // r12 and must likewise run a real activation. This check also rejects
        // a stale or malformed heap Value before either table is indexed.
        return 0;
    }
    // Root-program and loader-installed ES module prototypes are immutable for
    // the life of the VM and live in `vm.funcs`. Ordinary eval/dynamic fids
    // still miss here so the normal call remains authoritative.
    if !(vm.is_main_func(fid) || vm.loader_module_func(fid)) || (fid as usize) >= vm.funcs.len() {
        return 0;
    }
    let proto = vm.funcs[fid as usize];
    if proto.lexical_this || !proto.upvalues.is_empty() || proto.is_generator || proto.is_async {
        return 0;
    }
    match vm.heap.get(callee.heap_index()) {
        crate::heap::HeapObj::Func(actual) if *actual == fid => 1,
        crate::heap::HeapObj::Closure { func, upvalues, .. }
            if *func == fid && upvalues.is_empty() =>
        {
            1
        }
        _ => 0,
    }
}

/// Win64 helper: the per-iteration for-in liveness re-check (`ForInLive`). `obj`
/// is the snapshot, `key` the snapshotted key, `recv` the receiver — returns the BOOL Value bits (so
/// the region stores it straight into dst, matching `Value::bool(live)`).
/// Delegates to the SHARED `Vm::forin_live`, so it is byte-identical to the
/// interpreter arm. NON-observable: no getter / Proxy trap fires, and the
/// `&self`/`&mut self` callees (`has_property`/`has_own_property`/`key_of`/the
/// proto walk) never re-enter the dispatch loop. `key_of` may allocate a Rust
/// `String`, which is NOT a VM-heap allocation and cannot trigger the VM GC.
/// We additionally take a `gc_lock_guard` so that even if a future change adds a
/// VM-heap alloc inside the liveness walk, no collection can run while `obj`/
/// `key` are held only as helper-local bit copies. SOUNDNESS: emitted per-op, so
/// a shape change by an earlier user-code helper is reflected next execution.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `obj_bits`/`key_bits` are valid Value bits whose
/// heap objects (if any) are rooted in the caller's frame registers.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_forin_live(
    vm: *mut core::ffi::c_void,
    obj_bits: u64,
    key_bits: u64,
    recv_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let _guard = vm.gc_lock_guard();
    let live = vm.forin_live(Value::from_bits(obj_bits), Value::from_bits(key_bits), Value::from_bits(recv_bits));
    Value::bool(live).bits()
}

/// `ZIPP_ICSTATS=1` counters for the region-compiled `IterNext` helper — the
/// mechanism evidence that a for-of loop region actually stepped its iterator
/// natively instead of blacklisting the whole region (`ZIPP_NO_ITER_REGION=1`
/// restores the decline and forces these to zero).
pub(crate) mod iterstats {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NATIVE_STEPS: AtomicU64 = AtomicU64::new(0);
    static DEOPTS: AtomicU64 = AtomicU64::new(0);
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);

    #[inline]
    fn enabled() -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            return false;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        match ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => {
                let v = crate::icstats_enabled() as u8;
                ON.store(v, Ordering::Relaxed);
                v == 1
            }
        }
    }

    /// One `IterNext` served natively by `jit_iter_next` (any of the three
    /// intrinsic step paths). (Counted only from the JIT helper; zero without.)
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn native_step() {
        if enabled() {
            NATIVE_STEPS.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One `jit_iter_next` deopt (non-intrinsic iterator / unprimed next).
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn deopt() {
        if enabled() {
            DEOPTS.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// `(native_steps, deopts)`
    pub fn dump() -> (u64, u64) {
        (
            NATIVE_STEPS.load(Ordering::Relaxed),
            DEOPTS.load(Ordering::Relaxed),
        )
    }
}

pub use iterstats::dump as iter_region_stats;

/// Pure identity guard for the scalar matchAll plan's source `GetIterator`.
/// A sentinel miss means no getter/call/state mutation has occurred, so the
/// region may resume the original bytecode exactly once.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_scalar_get_iterator(
    vm: *mut core::ffi::c_void,
    it_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    match vm.regexp_scalar_get_iterator_identity(Value::from_bits(it_bits)) {
        Some(v) => v.bits(),
        None => {
            super::proxy_regexp::rxstats::count_scalar_guard_decline();
            crate::codegen::SELF_CALL_DEOPT
        }
    }
}

/// Pure live `%RegExpStringIteratorPrototype%.next` guard for the exact
/// scalar plan's `IterPrime`. A miss resumes at the original observable Get.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_scalar_iter_prime(
    vm: *mut core::ffi::c_void,
    it_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    match vm.regexp_scalar_iter_prime(Value::from_bits(it_bits)) {
        Some(v) => v.bits(),
        None => {
            super::proxy_regexp::rxstats::count_scalar_guard_decline();
            crate::codegen::SELF_CALL_DEOPT
        }
    }
}

/// Result-array-allocation-free success step for the exact matchAll scalar
/// region (Annex-B strings still allocate). The helper runs its GC safe point
/// before copying frame-rooted Values into Rust locals. Ordinary iterator
/// exhaustion materializes its current pending result; the guarded outer-array
/// reducer instead retains one final result for the region epilogue to flush.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_scalar_step(
    vm: *mut core::ffi::c_void,
    regs: *mut u64,
    iter_next_callee: u64,
    result_capture_count_sum: u64,
    i_n_lines_re: u64,
) -> u64 {
    if regs.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // All three Values remain in the traced frame across the safe point. Read
    // them only afterwards, so no young heap handle lives solely in Rust.
    vm.maybe_gc();
    let it_reg = ((iter_next_callee >> 32) & 0xFFFF) as usize;
    let next_reg = ((iter_next_callee >> 16) & 0xFFFF) as usize;
    let callee_reg = (iter_next_callee & 0xFFFF) as usize;
    let (it, next, callee) = unsafe {
        (
            Value::from_bits(*regs.add(it_reg)),
            Value::from_bits(*regs.add(next_reg)),
            Value::from_bits(*regs.add(callee_reg)),
        )
    };
    if !it.is_heap()
        || !next.is_heap()
        || !vm.captured_regexp_method_is_intrinsic(crate::bytecode::RegExpMethod::MatchAll, callee)
        || !matches!(
            vm.heap.get(next.heap_index()),
            HeapObj::Native(n) if *n == crate::vm::native::ITER_NEXT
        )
    {
        iterstats::deopt();
        super::proxy_regexp::rxstats::count_scalar_guard_decline();
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let result_global = (result_capture_count_sum >> 48) as u16 as u32;
    let capture = (result_capture_count_sum >> 32) as u16 as u32;
    let count_global = (result_capture_count_sum >> 16) as u16 as u32;
    let sum_global = result_capture_count_sum as u16 as u32;
    let i_global = (i_n_lines_re >> 48) as u16 as u32;
    let n_global = (i_n_lines_re >> 32) as u16 as u32;
    let lines_global = (i_n_lines_re >> 16) as u16 as u32;
    let re_global = i_n_lines_re as u16 as u32;

    // After one complete preflight this bypasses every remaining
    // per-subject matchAll/species-clone/iterator pipeline in the OUTER loop.
    // A miss is a pure prefix and falls through to the established scalar path.
    if let Some(super::proxy_regexp::RegexpScalarStep::Done) = vm
        .regexp_dense_array_matchall_reduce(
            it.heap_index(),
            callee,
            result_global,
            count_global,
            sum_global,
            capture,
            i_global,
            n_global,
            lines_global,
            re_global,
        )
    {
        iterstats::native_step();
        return Value::bool(true).bits();
    }
    match vm.regexp_string_iter_step_scalar(it.heap_index()) {
        super::proxy_regexp::RegexpScalarStep::Success => {
            iterstats::native_step();
            Value::bool(false).bits()
        }
        super::proxy_regexp::RegexpScalarStep::Done => {
            vm.regexp_scalar_flush(it.heap_index(), result_global, false);
            iterstats::native_step();
            Value::bool(true).bits()
        }
        super::proxy_regexp::RegexpScalarStep::Decline => {
            iterstats::deopt();
            super::proxy_regexp::rxstats::count_scalar_guard_decline();
            crate::codegen::SELF_CALL_DEOPT
        }
    }
}

/// Direct unary-`+` capture consumer for the scalar plan's fixed GetIndex →
/// ToNum pair. It returns number Value bits and never allocates or re-enters.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_scalar_capture_num(
    vm: *mut core::ffi::c_void,
    it_bits: u64,
    capture: u32,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let it = Value::from_bits(it_bits);
    if !it.is_heap() {
        super::proxy_regexp::rxstats::count_scalar_guard_decline();
        return crate::codegen::SELF_CALL_DEOPT;
    }
    match vm.regexp_scalar_capture_number(it.heap_index(), capture) {
        Some(v) => v.bits(),
        None => {
            super::proxy_regexp::rxstats::count_scalar_guard_decline();
            crate::codegen::SELF_CALL_DEOPT
        }
    }
}

/// Materialize-and-clear any pending scalar result before a native exit or a
/// helper that can run user code. No-op when no result is pending.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_scalar_flush(
    vm: *mut core::ffi::c_void,
    it_bits: u64,
    result_global: u32,
    slow_reentry: u32,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let it = Value::from_bits(it_bits);
    if it.is_heap() {
        vm.regexp_scalar_flush(it.heap_index(), result_global, slow_reentry != 0);
    }
    0
}

/// Exact non-global exec scalar helper. The third Win64 argument packs the
/// captured callee/receiver/input register indices and the fourth points at
/// four native-frame scratch Values. All operands are read from the traced
/// frame after the GC safe point, and all outputs are staged only after the
/// full protocol/shape/capture scan succeeds. Codegen publishes each scratch
/// Value at its original ToNum position so recycled bytecode registers cannot
/// clobber a future capture.
/// `TRUE` denotes a successful match, `NULL` a semantic miss, and
/// `SELF_CALL_DEOPT` a pure guard decline.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_scalar_exec(
    vm: *mut core::ffi::c_void,
    regs: *mut u64,
    packed_inputs: u64,
    capture_nums: *mut u64,
) -> u64 {
    if regs.is_null() || capture_nums.is_null() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // The live frame still roots all operands and any previous pending subject.
    // No Value is retained solely in an untraced Rust local across collection.
    vm.maybe_gc();
    let callee_reg = ((packed_inputs >> 32) & 0xFFFF) as usize;
    let recv_reg = ((packed_inputs >> 16) & 0xFFFF) as usize;
    let input_reg = (packed_inputs & 0xFFFF) as usize;
    let (callee, recv, input) = unsafe {
        (
            Value::from_bits(*regs.add(callee_reg)),
            Value::from_bits(*regs.add(recv_reg)),
            Value::from_bits(*regs.add(input_reg)),
        )
    };
    match vm.regexp_scalar_exec_step(callee, recv, input) {
        super::proxy_regexp::RegexpScalarExecStep::Success(values) => {
            for (g, value) in values.into_iter().enumerate() {
                unsafe { *capture_nums.add(g) = value.bits() };
            }
            Value::TRUE.bits()
        }
        super::proxy_regexp::RegexpScalarExecStep::Miss => Value::NULL.bits(),
        super::proxy_regexp::RegexpScalarExecStep::Decline => {
            super::proxy_regexp::rxstats::count_scalar_exec_guard_decline();
            crate::codegen::SELF_CALL_DEOPT
        }
    }
}

/// Materialize-and-clear the exact direct-exec pending result.  `reason` is 0
/// for an ordinary native exit, 1 for a slow Add that can re-enter, and 2 for
/// an input dense-pin miss that is about to replay an observable GetIndex.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_regexp_scalar_exec_flush(
    vm: *mut core::ffi::c_void,
    result_global: u32,
    reason: u32,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if reason == 2 {
        super::proxy_regexp::rxstats::count_scalar_exec_pin_decline();
    }
    vm.regexp_scalar_exec_flush(result_global, reason);
    0
}

env_off_switch! {
    /// `ZIPP_NO_ITER_CROSS=1`: a compiled for-of step over a user iterator
    /// calls its `next` through `iter_next_step` (`call_value`), as before.
    #[cfg(jit_native)]
    fn iter_cross_enabled() = "ZIPP_NO_ITER_CROSS"
}

/// The generator steps of [`jit_iter_next`] that did not simply yield: the
/// body returned or left compiled code (`step`), or did not run at all.
#[cfg(jit_native)]
#[cold]
#[inline(never)]
fn jit_iter_next_gen(
    vm: &mut Vm,
    regs: *mut u64,
    idx: u32,
    value_dst: u16,
    done_dst: u16,
    step: crate::vm::async_runtime::GenNative,
) -> u64 {
    use crate::vm::async_runtime::{GenNative, GenStep};
    // The interpreter steps a generator as a frame of its own loop
    // (`gen_enter_inline`), and from here each step it interprets copies the
    // window in and out, which cost a loop more than compiling it saved (11%
    // of class-features' cycles). A loop over one whose body does not compile
    // bails and stays interpreted.
    if matches!(step, GenNative::NotRun)
        && (vm.jit_complete_declines() || vm.at_call_cap() || !vm.gen_native_worthwhile(idx))
    {
        iterstats::deopt();
        return crate::codegen::SELF_CALL_DEOPT;
    }
    catch_effectful_jit_u64(|| {
        let step = match vm.gen_native_result(idx, step) {
            Some(step) => step,
            None => vm.generator_next_step(idx).map(|s| s.unwrap_or(GenStep::Done(Value::UNDEFINED))),
        };
        let (v, done) = match step {
            Ok(GenStep::Yield(v)) => (v, false),
            Ok(GenStep::Done(v)) => (v, true),
            // A `yield*` hands over the inner iterator's own result.
            Ok(GenStep::Raw(r)) => {
                // SAFETY: `regs` is the caller's window, inside `vm.regs`' buffer.
                let base = unsafe { (regs as *const u64).offset_from(vm.regs.as_ptr() as *const u64) } as usize;
                return match vm.iter_step_result(base, r, value_dst, done_dst) {
                    Ok(()) => 0,
                    Err(t) => vm.jit_thrown_to_sentinel(t),
                };
            }
            Err(t) => return vm.jit_thrown_to_sentinel(t),
        };
        // SAFETY: the two registers index inside the caller's window.
        unsafe {
            *regs.add(value_dst as usize) = v.bits();
            *regs.add(done_dst as usize) = Value::bool(done).bits();
        }
        iterstats::native_step();
        0
    })
}

/// Helper for `Await` in a compiled async function (`Vm::async_run_body`):
/// the interpreter's arm. Returns 0 with the operand's settled value in `dst`,
/// 1 with the operand in `Vm::pending_await` when the body has to suspend, or
/// `CALL_THREW`.
///
/// `packed`: `dst`, `val` (half-words from the top) and the op's index.
///
/// # Safety
/// As [`jit_iter_next`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_await(vm: *mut core::ffi::c_void, regs: *mut u64, packed: u64) -> u64 {
    // SAFETY: as documented; both registers index inside the window.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let dst = (packed >> 48) as usize;
    let val = (packed >> 32) as usize & 0xFFFF;
    // Everything live is in a window or parked.
    vm.maybe_gc();
    let v = Value::from_bits(unsafe { *regs.add(val) });
    let awaited = if v.is_heap()
        && !vm.promise_plain_unobservable(v.heap_index())
        && matches!(vm.heap.get(v.heap_index()), HeapObj::Promise { .. })
    {
        let mut out = Err(());
        let r = catch_effectful_jit_u64(|| {
            let intrinsic = vm.promise_ctor_value();
            match vm.promise_resolve_with(intrinsic, v) {
                Ok(p) => {
                    out = Ok(p);
                    0
                }
                Err(t) => vm.jit_thrown_to_sentinel(t),
            }
        });
        match out {
            Ok(p) => p,
            Err(()) => return r,
        }
    } else {
        v
    };
    let mut settled = None;
    vm.jit.hot.call_depth += 1;
    catch_effectful_jit_u64(|| {
        settled = vm.await_continue_in_place(vm.frames.len().wrapping_sub(1), awaited);
        0
    });
    vm.jit.hot.call_depth -= 1;
    if let Some(r) = settled {
        // SAFETY: as above.
        unsafe { *regs.add(dst) = r.bits() };
        return 0;
    }
    vm.pending_await = Some((awaited, packed as u32 as usize, Vec::new()));
    1
}

/// Helper for a step of a compiled async function's `for await` loop
/// (`Vm::async_iter_op`): the interpreter's arm for the instruction at
/// `packed_fip`, which writes its results in the window. Returns 0, 1 when the
/// `Await` after it is done too, `CALL_THREW`, or `SELF_CALL_DEOPT` with
/// nothing done.
///
/// # Safety
/// As [`jit_iter_next`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_async_iter_op(vm: *mut core::ffi::c_void, regs: *mut u64, packed_fip: u64) -> u64 {
    // SAFETY: as documented.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if vm.at_call_cap() {
        vm.osr_deopt_exempt = true;
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // Everything live is in a window or parked.
    vm.maybe_gc();
    // SAFETY: `regs` lies in the pinned register file.
    let base = unsafe { regs.offset_from(vm.regs.as_ptr() as *const u64) } as usize;
    let code = &vm.func((packed_fip >> 32) as usize).code;
    let ip = packed_fip as u32 as usize;
    let frame_idx = vm.frames.len().wrapping_sub(1);
    vm.jit.hot.call_depth += 1;
    let r = catch_effectful_jit_u64(|| match vm.async_iter_op(base, frame_idx, &code[ip], code.get(ip + 1)) {
        Ok(awaited) => u64::from(awaited),
        Err(t) => vm.jit_thrown_to_sentinel(t),
    });
    vm.jit.hot.call_depth -= 1;
    r
}

/// Helper for `IterDelegate`, a step of a compiled generator's `yield*`: a
/// `next` step into a generator with the intrinsic `next` whose body is
/// compiled too, else the interpreter's arm (`Vm::jit_iter_delegate_step`).
/// Writes the three result registers and returns 0, or `CALL_THREW`, or
/// `SELF_CALL_DEOPT` with nothing done.
///
/// `packed`: the value, done, return and iterator registers, from the high
/// half-word down; `packed_in`: the mode's register, and `sent`'s above it.
///
/// # Safety
/// As [`jit_iter_next`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_iter_delegate(
    vm: *mut core::ffi::c_void,
    regs: *mut u64,
    packed: u64,
    packed_in: u32,
) -> u64 {
    // SAFETY: as documented; every register indexes inside the window.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // Everything live is in a window or parked.
    vm.maybe_gc();
    let reg = |shift: u32| ((packed >> shift) & 0xFFFF) as usize;
    let read = |r: usize| Value::from_bits(unsafe { *regs.add(r) });
    let it = read(reg(0));
    let sent = read((packed_in >> 16) as usize);
    let next = read((packed_in & 0xFFFF) as usize).as_int() == 0;
    let mut step = crate::vm::async_runtime::GenNative::NotRun;
    if next
        && it.is_heap()
        && matches!(vm.heap.get(it.heap_index()), HeapObj::Generator(_))
        && vm.gen_method_pristine(it.heap_index(), "next")
    {
        step = vm.gen_native_step(it.heap_index(), sent, None);
        if let crate::vm::async_runtime::GenNative::Yield(v) = step {
            // SAFETY: as above.
            unsafe {
                *regs.add(reg(48)) = v.bits();
                *regs.add(reg(32)) = Value::FALSE.bits();
                *regs.add(reg(16)) = Value::FALSE.bits();
            }
            return 0;
        }
    }
    let mode = read((packed_in & 0xFFFF) as usize).as_int();
    // SAFETY: the window lies in `vm.regs`' buffer.
    let base = unsafe { (regs as *const u64).offset_from(vm.regs.as_ptr() as *const u64) } as usize;
    vm.jit_iter_delegate_step(base, [reg(48) as u16, reg(32) as u16, reg(16) as u16], it, mode, sent, step)
}

/// Win64 helper for a region `IterNext` — the for-of step over an iterator the
/// engine can drive INTRINSICALLY: a %RegExpStringIterator% (`s.matchAll(re)`),
/// a live %ArrayIterator% (`a.values()`/`keys()`/`entries()`), or a Map/Set/
/// snapshot collection iterator — exactly the three fast paths the
/// interpreter's own `IterNext` arm takes when the primed `next` is the
/// pristine `ITER_NEXT` native (dispatch.rs; the `{value, done}` object an
/// intrinsic `next` would build is engine-internal, so skipping it is
/// unobservable there and equally unobservable here) — plus the interpreter
/// arm's FIRST fast path, the plain dense-Array positional walk (`for (v of
/// arr)`, where GetIterator left the raw Array in the iter register because
/// the iterator protocol was pristine). Everything else — a holey array, a
/// generator, a user `next`, an unprimed (u16::MAX) next register — returns
/// `SELF_CALL_DEOPT` BEFORE any state is touched, so the
/// interpreter re-executes the op with full semantics (repeated deopts evict
/// the region, restoring today's interpreted loop).
///
/// A user iterator object whose cached `next` is a plain user function is
/// stepped by calling it native to native above this window (its register
/// count rides in `idx_reg`'s high half; 0 there keeps `iter_next_step`).
///
/// `regs` is the region's frame-register window (`rbx`); `packed` carries the
/// four register numbers. The step is read off `vm` and its results are
/// written STRAIGHT into the frame window (two outputs cannot ride the single
/// return register). A throwing step (`lastIndex` setter, a re-entrant
/// `exec`'s TypeError) routes through `jit_thrown_to_sentinel` → `CALL_THREW`,
/// so the region unwinds WITHOUT re-running the (stateful, non-idempotent)
/// step.
///
/// SAFE POINT: the step ALLOCATES (match-result array + capture strings) and
/// this helper is a region loop's only per-iteration call, so it must carry
/// its own `maybe_gc` — B117's GC-starvation warning is exactly this shape
/// (450k allocating iterations with no safe point balloon the heap and the
/// bill appears as locality, invisible to every correctness test). It runs
/// FIRST, before any Value is copied out of the frame window, so everything
/// it can collect is still rooted in `vm.regs`.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `regs` points at the current frame's register
/// window inside `vm.regs` (the region ABI's rcx), and the four packed
/// register numbers index inside that window.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_iter_next(
    vm: *mut core::ffi::c_void,
    regs: *mut u64,
    packed: u64,
    idx_reg: u32,
) -> u64 {
    // SAFETY: as documented.
    unsafe { jit_iter_next_any::<false>(vm, regs, packed, idx_reg) }
}

/// [`jit_iter_next`] for a step whose value is a pair taken apart at once
/// (`Instr::IterNext`'s `pair`).
///
/// # Safety
/// As [`jit_iter_next`].
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_iter_next_pair(
    vm: *mut core::ffi::c_void,
    regs: *mut u64,
    packed: u64,
    idx_reg: u32,
) -> u64 {
    // SAFETY: as documented.
    unsafe { jit_iter_next_any::<true>(vm, regs, packed, idx_reg) }
}

/// The two of them.
#[cfg(jit_native)]
#[inline(always)]
unsafe fn jit_iter_next_any<const PAIR: bool>(
    vm: *mut core::ffi::c_void,
    regs: *mut u64,
    packed: u64,
    idx_reg: u32,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // ── a generator with the intrinsic `next` ── (`IterPrime` left the
    // register undefined; without one there is no such register). Each kind
    // has a function of its own: this one keeps no state across the call.
    let next_reg = ((packed >> 32) & 0xFFFF) as usize;
    if next_reg != u16::MAX as usize {
        // SAFETY: as documented.
        let (it, next) = unsafe { (Value::from_bits(*regs.add((packed >> 48) as usize)), *regs.add(next_reg)) };
        if it.is_heap()
            && next == Value::UNDEFINED.bits()
            && matches!(vm.heap.get(it.heap_index()), HeapObj::Generator(_))
        {
            return jit_iter_next_generator(vm, regs, packed, it.heap_index());
        }
    }
    jit_iter_next_builtin::<PAIR>(vm, regs, packed, idx_reg)
}

/// [`jit_iter_next`] of generator `idx`, whose `next` is the intrinsic.
#[cfg(jit_native)]
#[inline(never)]
fn jit_iter_next_generator(vm: &mut Vm, regs: *mut u64, packed: u64, idx: u32) -> u64 {
    use crate::vm::async_runtime::GenNative;
    // As `jit_iter_next_builtin`: everything live is in a window or parked.
    vm.maybe_gc();
    let (value_dst, done_dst) = ((packed >> 16) as u16, packed as u16);
    match vm.gen_native_step(idx, Value::UNDEFINED, None) {
        GenNative::Yield(v) => {
            // SAFETY: the two registers index inside the caller's window.
            unsafe {
                *regs.add(value_dst as usize) = v.bits();
                *regs.add(done_dst as usize) = Value::bool(false).bits();
            }
            iterstats::native_step();
            0
        }
        step => jit_iter_next_gen(vm, regs, idx, value_dst, done_dst, step),
    }
}

/// The rest of a step whose `next` ran in its own entry (`Jit::iter_table`)
/// and gave a result object: `jit_iter_next`'s outcomes and registers.
///
/// # Safety
/// `vm` is a valid `*mut Vm`, `regs` the window of the running activation, its
/// state written.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_iter_step_raw(vm: *mut core::ffi::c_void, regs: *mut u64, packed: u64) -> u64 {
    // SAFETY: the caller's contract.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let res = Value::from_bits(vm.jit.iter_raw_bits);
    jit_iter_step_raw_inner(vm, regs, packed, res)
}

/// A plain `{value, done}` is read where it lies. Another may run code, which
/// needs this activation's frame: without one the interpreter goes on from
/// `res` (`Vm::iter_raw_step`).
#[cfg(jit_native)]
fn jit_iter_step_raw_inner(vm: &mut Vm, regs: *mut u64, packed: u64, res: Value) -> u64 {
    let reg = |shift: u32| ((packed >> shift) & 0xFFFF) as usize;
    let (value_dst, done_dst) = (reg(16), reg(0));
    if let Some((val, done)) = vm.iter_result_unwrap(res) {
        let val = if vm.truthy(done) { Value::UNDEFINED } else { val };
        // SAFETY: registers of this activation.
        unsafe {
            *regs.add(value_dst) = val.bits();
            *regs.add(done_dst) = done.bits();
        }
        iterstats::native_step();
        return 0;
    }
    // SAFETY: `regs` is this activation's window, inside `vm.regs`' buffer.
    let base = unsafe { (regs as *const u64).offset_from(vm.regs.as_ptr() as *const u64) } as usize;
    if vm.jit_complete_declines() || vm.at_call_cap() || vm.frames.last().is_none_or(|f| f.base != base) {
        // SAFETY: as above.
        vm.iter_raw_step = (Value::from_bits(unsafe { *regs.add(reg(48)) }), res);
        vm.osr_deopt_exempt = true;
        iterstats::deopt();
        return crate::codegen::SELF_CALL_DEOPT;
    }
    catch_effectful_jit_u64(|| match vm.iter_step_result(base, res, value_dst as u16, done_dst as u16) {
        Ok(()) => {
            iterstats::native_step();
            0
        }
        Err(t) => vm.jit_thrown_to_sentinel(t),
    })
}

/// The dense store of Array `idx` answered a for-of step alone: settle its
/// mirror entry, under `jit_get_index`'s conditions, so the emitted step
/// (`emit_arr_mirror_iter_step`) serves the next ones.
#[cfg(jit_native)]
#[inline(always)]
fn settle_arr_mirror_after_step(vm: &mut Vm, idx: u32) {
    if vm.arr_props.is_empty() || !vm.arr_props.contains_key(&idx) {
        settle_arr_mirror_after_store(vm, idx);
    }
}

/// [`jit_iter_next`] of every other iterator.
#[cfg(jit_native)]
#[inline(never)]
fn jit_iter_next_builtin<const PAIR: bool>(vm: &mut Vm, regs: *mut u64, packed: u64, idx_reg: u32) -> u64 {
    // The region loop's safe point (see above) — everything live is in
    // `vm.regs`, which the GC traces.
    vm.maybe_gc();
    // `idx_reg`'s high half: the calling code's register count, for a
    // native call above its window (0 from a caller that does not pass it).
    let caller_regs = (idx_reg >> 16) as usize;
    let idx_reg = idx_reg & 0xFFFF;
    let iter_reg = ((packed >> 48) & 0xFFFF) as usize;
    let next_reg = ((packed >> 32) & 0xFFFF) as usize;
    let value_dst = ((packed >> 16) & 0xFFFF) as usize;
    let done_dst = (packed & 0xFFFF) as usize;
    if next_reg == u16::MAX as usize {
        // Unprimed (destructuring) site: the per-step `Get(it, "next")` is
        // observable — interpreter only. (Admission already rejects these;
        // defensive.)
        iterstats::deopt();
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let it = Value::from_bits(unsafe { *regs.add(iter_reg) });
    if !it.is_heap() {
        // The interpreter THROWS here ("x is not iterable") — deopt so it does.
        iterstats::deopt();
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let it_heap_idx = it.heap_index();
    let next = Value::from_bits(unsafe { *regs.add(next_reg) });
    // An iterator object over an Array, a Map or a Set, and a Map or a Set
    // itself: the rest of the function is for the others.
    match vm.heap.get(it_heap_idx) {
        HeapObj::Iterator { .. } if vm.is_iter_next(next) => {
            if let Some(step) = vm.iter_live_step(it_heap_idx, PAIR) {
                // SAFETY: registers of this activation.
                unsafe {
                    if let Some(v) = step {
                        *regs.add(value_dst) = v.bits();
                    }
                    *regs.add(done_dst) = Value::bool(step.is_none()).bits();
                }
                iterstats::native_step();
                return 0;
            }
        }
        HeapObj::Map { .. } | HeapObj::Set(_) => {
            // SAFETY: as above.
            let cursor = Value::from_bits(unsafe { *regs.add(idx_reg as usize) });
            if let Some(step) = vm.coll_loop_step(it, cursor, PAIR) {
                // SAFETY: as above.
                unsafe {
                    if let Some((v, cursor)) = step {
                        *regs.add(value_dst) = v.bits();
                        *regs.add(idx_reg as usize) = cursor.bits();
                    }
                    *regs.add(done_dst) = Value::bool(step.is_none()).bits();
                }
                iterstats::native_step();
                return 0;
            }
        }
        _ => {}
    }
    // A user iterator whose `next` (cached by IterPrime) has an entry that
    // makes the step without its result object.
    if next.is_heap() && matches!(vm.heap.get(it_heap_idx), HeapObj::Object(_)) {
        let (value, done) = match vm.iter_direct_step(it, next) {
            Some(IterStep::Value(v)) => (v, Value::FALSE),
            Some(IterStep::End) => (Value::UNDEFINED, Value::TRUE),
            Some(IterStep::Raw(res)) => return jit_iter_step_raw_inner(vm, regs, packed, res),
            None => {
                vm.note_iter_next(next);
                (Value::UNDEFINED, Value::UNDEFINED)
            }
        };
        if !done.is_undefined() {
            // SAFETY: registers of this activation.
            unsafe {
                *regs.add(value_dst) = value.bits();
                *regs.add(done_dst) = done.bits();
            }
            iterstats::native_step();
            return 0;
        }
    }
    // ── plain dense Array positional walk ── the interpreter arm's FIRST fast
    // path, mirrored check-for-check (virtual length via `array_js_len`,
    // element overlays, a HOLE → the generic path, i.e. deopt here). On a hit
    // it advances the `idx` cursor register exactly as the interpreter does;
    // on exhaustion it writes ONLY done (the interpreter's `Some(None)` arm
    // leaves value_dst untouched).
    if (vm.array_js_len.is_empty() || !vm.array_js_len.contains_key(&it_heap_idx))
        && !vm.array_elements_overlaid(it_heap_idx)
    {
        let idx_reg = idx_reg as usize;
        let cur = crate::vm::helpers_numeric::array_index(Value::from_bits(unsafe {
            *regs.add(idx_reg)
        }))
        .unwrap_or(0);
        let hit = match vm.heap.get(it_heap_idx) {
            HeapObj::Array(items) => match items.get(cur) {
                Some(v) if !v.is_hole() => Some(Some(*v)),
                Some(_) => None,    // hole → generic path (interpreter)
                None => Some(None), // exhausted
            },
            _ => None,
        };
        match hit {
            Some(Some(v)) => {
                unsafe {
                    *regs.add(value_dst) = v.bits();
                    *regs.add(done_dst) = Value::bool(false).bits();
                    *regs.add(idx_reg) = Value::int((cur + 1) as i32).bits();
                }
                settle_arr_mirror_after_step(vm, it_heap_idx);
                iterstats::native_step();
                return 0;
            }
            Some(None) => {
                unsafe {
                    *regs.add(done_dst) = Value::bool(true).bits();
                }
                // An array with no elements has only this step.
                settle_arr_mirror_after_step(vm, it_heap_idx);
                iterstats::native_step();
                return 0;
            }
            None => {}
        }
    }
    // ── plain flat-ASCII String positional walk ── yields interned 1-byte
    // strings (`0..128`) without allocation or requiring a frame.
    if let HeapObj::Str(js) = vm.heap.get(it_heap_idx) {
        if js.is_ascii() {
            let idx_reg = idx_reg as usize;
            let cur = crate::vm::helpers_numeric::array_index(Value::from_bits(unsafe {
                *regs.add(idx_reg)
            }))
            .unwrap_or(0);
            let bytes = js.as_bytes();
            if cur < bytes.len() {
                let ch = bytes[cur] as u32;
                unsafe {
                    *regs.add(value_dst) = Value::heap(ch).bits();
                    *regs.add(done_dst) = Value::bool(false).bits();
                    *regs.add(idx_reg) = Value::int((cur + 1) as i32).bits();
                }
            } else {
                unsafe {
                    *regs.add(done_dst) = Value::bool(true).bits();
                }
            }
            iterstats::native_step();
            return 0;
        }
    }
    // ── pristine native iterators (`s.matchAll(re)`, `arr.values()`/
    // `entries()`/`keys()`, `map.keys()`/`values()`/`entries()`, `set.values()`,
    // snapshot iterators) ── step directly without materializing `{value, done}`
    // and without requiring a frame on `vm.frames` (so frame-free `lazy_ff`
    // Tier O bodies stay native).
    {
        let next_v = Value::from_bits(unsafe { *regs.add(next_reg) });
        if next_v.is_heap()
            && matches!(
                vm.heap.get(next_v.heap_index()),
                HeapObj::Native(crate::vm::native::ITER_NEXT)
            )
        {
            if !vm.regexp_string_iters.is_empty() && vm.regexp_string_iters.contains_key(&it_heap_idx) {
                return catch_effectful_jit_u64(|| match vm.regexp_string_iter_step(it_heap_idx) {
                    Some(Ok((v, false))) => {
                        unsafe {
                            *regs.add(value_dst) = v.bits();
                            *regs.add(done_dst) = Value::bool(false).bits();
                        }
                        iterstats::native_step();
                        0
                    }
                    Some(Ok((_, true))) => {
                        unsafe {
                            *regs.add(done_dst) = Value::bool(true).bits();
                        }
                        iterstats::native_step();
                        0
                    }
                    Some(Err(t)) => vm.jit_thrown_to_sentinel(t),
                    None => crate::codegen::SELF_CALL_DEOPT,
                });
            }
            if matches!(vm.heap.get(it_heap_idx), HeapObj::Iterator { .. }) {
                return catch_effectful_jit_u64(|| {
                    if let Some(step) = vm.array_iter_step(it_heap_idx) {
                        return match step {
                            Ok((v, false)) => {
                                unsafe {
                                    *regs.add(value_dst) = v.bits();
                                    *regs.add(done_dst) = Value::bool(false).bits();
                                }
                                iterstats::native_step();
                                0
                            }
                            Ok((_, true)) => {
                                unsafe {
                                    *regs.add(done_dst) = Value::bool(true).bits();
                                }
                                iterstats::native_step();
                                0
                            }
                            Err(t) => vm.jit_thrown_to_sentinel(t),
                        };
                    }
                    match vm.collection_iter_step(it_heap_idx) {
                        Ok(Some((v, false))) => {
                            unsafe {
                                *regs.add(value_dst) = v.bits();
                                *regs.add(done_dst) = Value::bool(false).bits();
                            }
                            iterstats::native_step();
                            0
                        }
                        Ok(Some((_, true))) => {
                            unsafe {
                                *regs.add(done_dst) = Value::bool(true).bits();
                            }
                            iterstats::native_step();
                            0
                        }
                        Ok(None) => crate::codegen::SELF_CALL_DEOPT,
                        Err(t) => vm.jit_thrown_to_sentinel(t),
                    }
                });
            }
        }
    }
    // Everything else, a user `next` included: the interpreter's own step, run
    // to completion (`at_call_cap`: the frames its
    // calls would need).
    if vm.jit_complete_declines() || vm.at_call_cap() {
        vm.osr_deopt_exempt = true;
        iterstats::deopt();
        return crate::codegen::SELF_CALL_DEOPT;
    }
    // SAFETY: `regs` is this activation's window, inside `vm.regs`' buffer.
    let base = unsafe { (regs as *const u64).offset_from(vm.regs.as_ptr() as *const u64) } as usize;
    // A frame-free body (`lazy_frame_free`) owns no frame on `vm.frames`: only
    // the dense-array fast path above runs natively; any non-dense iterable
    // bails before touching user code so `jit_cross3_finish` materializes the
    // frame and its deferred `finally` handlers first.
    if vm.frames.last().is_none_or(|f| f.base != base) {
        vm.osr_deopt_exempt = true;
        iterstats::deopt();
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let (value_dst, done_dst) = (value_dst as u16, done_dst as u16);
    // A user iterator object whose `next` (cached by IterPrime) is a plain
    // user function: that call made native to native from this window
    // (`jit_cross_call_impl`, `this` the iterator, no arguments), and its
    // result taken apart where it lies (`iter_step_result`). Through
    // `iter_next_step` each step called `next` in a nested interpreter loop
    // and read `done` and `value` by name. A decline has done nothing;
    // once the call ran, the step completes here and never replays.
    if caller_regs != 0 && iter_cross_enabled() {
        let next = Value::from_bits(unsafe { *regs.add(next_reg) });
        if matches!(vm.heap.get(it_heap_idx), HeapObj::Object(_)) && vm.ic_plain_fn(next).is_some() {
            return catch_effectful_jit_u64(|| {
                let r = vm.jit_cross_call_impl::<false>(
                    regs as *const u64,
                    regs as *const u64,
                    (caller_regs as u64) << 16,
                    next.bits(),
                    Some(it),
                );
                if r == crate::codegen::CALL_THREW {
                    return r;
                }
                if r == crate::codegen::SELF_CALL_DEOPT {
                    return match vm.iter_next_step(base, it, value_dst, done_dst, idx_reg as u16, next_reg as u16, PAIR) {
                        Ok(()) => {
                            iterstats::native_step();
                            0
                        }
                        Err(t) => vm.jit_thrown_to_sentinel(t),
                    };
                }
                match vm.iter_step_result(base, Value::from_bits(r), value_dst, done_dst) {
                    Ok(()) => {
                        iterstats::native_step();
                        0
                    }
                    Err(t) => vm.jit_thrown_to_sentinel(t),
                }
            });
        }
    }
    // A user `next` runs here: past this point a Rust unwind must not reach the
    // native frames, and the step must not replay.
    catch_effectful_jit_u64(|| {
        match vm.iter_next_step(base, it, value_dst, done_dst, idx_reg as u16, next_reg as u16, PAIR) {
            Ok(()) => {
                iterstats::native_step();
                0
            }
            Err(t) => vm.jit_thrown_to_sentinel(t),
        }
    })
}

/// Win64 helper for a region `ToNum` (`+x`) whose operand is not already a
/// number: serves a primitive STRING only — `to_number_strict` on a
/// `Str`/`Cons` runs the pure StringToNumber grammar (no ToPrimitive, no user
/// code, no VM-heap alloc; the result is `Value::num` bits exactly as the
/// interpreter arm builds them). Everything else — bool/null/undefined (kept
/// on the interpreter as before), an object (observable `valueOf`), a BigInt
/// or Symbol (TypeError) — returns `SELF_CALL_DEOPT`; `ToNum` is read-only so
/// re-execution is always sound. This is the `+km[2]` idiom: for-of over
/// `matchAll` summing a numeric capture bailed the whole compiled loop region
/// on EVERY iteration without it.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `bits` is a valid Value rooted in the caller's
/// frame registers.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_to_num(vm: *mut core::ffi::c_void, bits: u64) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let v = Value::from_bits(bits);
    if !v.is_heap() {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    if !matches!(
        vm.heap.get(v.heap_index()),
        HeapObj::Str(_) | HeapObj::Cons { .. }
    ) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    match vm.to_number_strict(v) {
        Ok(n) => Value::num(n).bits(),
        // Unreachable for a Str/Cons operand; defensive.
        Err(t) => vm.jit_thrown_to_sentinel(t),
    }
}

/// Win64 helper for a region `PushFinally`: push the finally handler frame on
/// the CURRENT interpreter frame, exactly as the interpreter arm does — so
/// that when any later helper in the iteration throws (`CALL_THREW` → region
/// exit → interpreter unwind), the handler stack is in the same state the
/// interpreted loop would have left it in. `packed` = target<<32 |
/// kind_reg<<16 | val_reg (all compile-time constants of the op). No alloc on
/// the VM heap (a Rust Vec push), no user code, total — never deopts.
///
/// # Safety
/// `vm` is a valid `*mut Vm` with at least one live frame (a region only runs
/// inside one).
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_push_finally(vm: *mut core::ffi::c_void, packed: u64) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let target = (packed >> 32) as u32;
    let kind_reg = ((packed >> 16) & 0xFFFF) as u16;
    let val_reg = (packed & 0xFFFF) as u16;
    let top = vm.frames.len() - 1;
    let hs = &mut vm.frames[top].handlers;
    // A recycled buffer for the frame's first push, as the interpreter's arm.
    if hs.capacity() == 0 {
        *hs = crate::vm::handler_pool::take(&mut vm.handler_pool);
    }
    hs.push(Handler::Finally {
        target,
        kind_reg,
        val_reg,
    });
    0
}

/// Win64 helper for a Tier C `PushHandler` (a JavaScript `try`): the
/// interpreter's arm verbatim on the activation's own frame (bodies with
/// handler ops take only frame-backed entries). `packed` is
/// `catch_target << 16 | catch_reg`. Total, never deopts.
///
/// # Safety
/// `vm` is a valid `*mut Vm` with at least one live frame.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_push_catch(vm: *mut core::ffi::c_void, packed: u64) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let top = vm.frames.len() - 1;
    let hs = &mut vm.frames[top].handlers;
    // A recycled buffer for the frame's first push, as the interpreter's arm.
    if hs.capacity() == 0 {
        *hs = crate::vm::handler_pool::take(&mut vm.handler_pool);
    }
    hs.push(Handler::Catch {
        target: (packed >> 16) as u32,
        reg: packed as u16,
    });
    0
}

/// Bit 63 of `jit_lazy_push`'s `packed`: the bracket is a `finally`'s.
#[cfg(jit_native)]
pub(crate) const LAZY_PUSH_FINALLY: u64 = 1 << 63;

/// Win64 helper for a Tier C lazy bracket's exit stub: one handler push the
/// body skipped (`proto_mem::lazy_tries`), outermost first. `packed` is
/// `jit_push_finally`'s with [`LAZY_PUSH_FINALLY`], or `jit_push_catch`'s;
/// `window` is the activation's register window and `fid` its function.
///
/// A body running over its own frame (the top one, at `window`) takes the push
/// there, as those helpers would. A frame-free activation has no frame yet:
/// every frame lies below its window, so the push waits in `lazy_handlers` for
/// the frame its bail or throw materializes (`Vm::adopt_lazy_handlers`). Total.
///
/// # Safety
/// `vm` is the running VM; `window` points into its register file.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_lazy_push(
    vm: *mut core::ffi::c_void,
    packed: u64,
    window: *const u64,
    fid: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let base = (window as usize - vm.regs.as_ptr() as usize) / core::mem::size_of::<u64>();
    let h = if packed & LAZY_PUSH_FINALLY != 0 {
        Handler::Finally {
            target: ((packed >> 32) & 0x7FFF_FFFF) as u32,
            kind_reg: ((packed >> 16) & 0xFFFF) as u16,
            val_reg: (packed & 0xFFFF) as u16,
        }
    } else {
        Handler::Catch {
            target: (packed >> 16) as u32,
            reg: packed as u16,
        }
    };
    match vm.frames.last() {
        Some(f) if f.base == base => {
            debug_assert_eq!(f.func, fid as u32, "a lazy push's frame is its own body's");
            let top = vm.frames.len() - 1;
            let hs = &mut vm.frames[top].handlers;
            if hs.capacity() == 0 {
                *hs = crate::vm::handler_pool::take(&mut vm.handler_pool);
            }
            hs.push(h);
        }
        _ => vm.lazy_handlers.push((base, h)),
    }
    0
}

#[cfg(jit_native)]
impl Vm<'_> {
    /// Whether a frame-free activation over `base` deferred handler pushes.
    #[inline]
    pub(crate) fn has_lazy_handlers(&self, base: usize) -> bool {
        !self.lazy_handlers.is_empty() && self.lazy_handlers.iter().any(|&(b, _)| b == base)
    }

    /// Hand the frame materialized for a frame-free activation the handler
    /// pushes it deferred (`jit_lazy_push`), in order. Deferrals of windows
    /// above it belonged to activations that are gone, and go too.
    #[inline]
    pub(crate) fn adopt_lazy_handlers(&mut self, frame: usize) {
        if !self.lazy_handlers.is_empty() {
            self.adopt_lazy_handlers_slow(frame);
        }
    }

    #[cold]
    #[inline(never)]
    fn adopt_lazy_handlers_slow(&mut self, frame: usize) {
        let base = self.frames[frame].base;
        // Retain visits deferrals in push order. Transfer directly to the
        // frame, borrowing a pooled buffer only on the first matching entry.
        let hs = &mut self.frames[frame].handlers;
        let pool = &mut self.handler_pool;
        self.lazy_handlers.retain(|&(b, h)| {
            if b == base {
                if hs.capacity() == 0 {
                    *hs = crate::vm::handler_pool::take(pool);
                }
                hs.push(h);
            }
            b < base
        });
    }

    /// A throw pending as the activation the transient frame `stop` finishes
    /// left native code: unwind it to the handlers that frame holds (those it
    /// adopted), as the frame-backed cross call does. `true` when the frame
    /// resumes (no throw, or a handler took it); `false` when none did, the
    /// frame is popped and the throw goes on.
    pub(crate) fn finish_lazy_throw(&mut self, stop: usize) -> bool {
        match self.pending_throw {
            Some(tv) => {
                if self.unwind_to_handler(tv, stop) {
                    self.pending_throw = None;
                    true
                } else {
                    false
                }
            }
            None => true,
        }
    }

    /// Forget the deferred pushes of an activation over `base` that leaves
    /// without a frame (and of any above it).
    #[inline]
    pub(crate) fn drop_lazy_handlers(&mut self, base: usize) {
        if !self.lazy_handlers.is_empty() {
            self.lazy_handlers.retain(|&(b, _)| b < base);
        }
    }
}

/// Win64 helper for a region `PopFinally` — the pop half of `jit_push_finally`
/// (the interpreter arm verbatim). Total, never deopts.
///
/// # Safety
/// `vm` is a valid `*mut Vm` with at least one live frame.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_pop_finally(vm: *mut core::ffi::c_void) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let top = vm.frames.len() - 1;
    vm.frames[top].handlers.pop();
    0
}

/// Win64 helper for Tier C `TypeOf` (`typeof v`): `vm.type_of(v)` (a fixed
/// &'static str) materialised to a heap string; returns its Value bits. The
/// downstream `=== "number"` compares by CONTENT via `region_poly_eq`'s slow
/// `jit_strict_eq` path (multi-char strings are non-interned ⇒ index ≥
/// USER_OBJ_START ⇒ slow path), so a fresh alloc each call is CORRECT. ALLOCATES
/// (a real heap Str for multi-char names) ⇒ the caller refetches r13/r14 after
/// this op when it has GetProp. `alloc` never itself collects, so no guard.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `v_bits` is a valid Value whose heap object (if
/// any) is rooted in the caller's frame registers.
/// Return the intrinsic namespace name and native id for a guarded static call.
/// The namespace's boot value is retained in `builtin_globals` even when the
/// corresponding live global slot is rebound, so it is a stable realm anchor.
fn static_fn_intrinsic(op: crate::bytecode::StaticFn) -> (&'static str, u16) {
    use crate::bytecode::StaticFn as S;
    match op {
        S::ObjectAssign => ("Object", native::OBJ_ASSIGN),
        S::ObjectFromEntries => ("Object", native::OBJ_FROM_ENTRIES),
        S::PromiseResolve => ("Promise", native::PROMISE_RESOLVE),
        S::PromiseReject => ("Promise", native::PROMISE_REJECT),
        S::PromiseAll => ("Promise", native::PROMISE_ALL),
        S::PromiseAllSettled => ("Promise", native::PROMISE_ALLSETTLED),
        S::PromiseRace => ("Promise", native::PROMISE_RACE),
        S::PromiseAny => ("Promise", native::PROMISE_ANY),
        S::ArrayOf => ("Array", native::ARR_OF),
        S::StringFromCharCode => ("String", native::STR_FROM_CHAR_CODE),
        S::StringFromCodePoint => ("String", native::STR_FROM_CODE_POINT),
        S::NumberIsInteger => ("Number", native::NUM_IS_INTEGER),
        S::NumberIsNaN => ("Number", native::NUM_IS_NAN),
        S::NumberIsFinite => ("Number", native::NUM_IS_FINITE),
        S::NumberIsSafeInteger => ("Number", native::NUM_IS_SAFE_INTEGER),
        S::ObjectDefineProperty => ("Object", native::OBJ_DEFINE_PROPERTY),
        S::ObjectGetOwnPropertyDescriptor => ("Object", native::OBJ_GET_OWN_DESC),
        S::ObjectGetOwnPropertyNames => ("Object", native::OBJ_GET_OWN_NAMES),
        S::ObjectGetPrototypeOf => ("Object", native::OBJ_GET_PROTO),
        S::ObjectCreate => ("Object", native::OBJ_CREATE),
        S::ObjectDefineProperties => ("Object", native::OBJ_DEFINE_PROPERTIES),
        S::PerformanceNow => ("performance", native::PERFORMANCE_NOW),
        S::ObjectHasOwn => ("Object", native::OBJ_HAS_OWN),
        S::ReflectGet => ("Reflect", native::REFLECT_GET),
        S::ReflectSet => ("Reflect", native::REFLECT_SET),
        S::ReflectHas => ("Reflect", native::REFLECT_HAS),
    }
}

/// Pure identity guard for a JIT-emitted `MathOp`. A false result deopts to the
/// interpreter at the same opcode, which ordinary-calls the already-captured
/// callee and receiver.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_math_is_intrinsic(
    vm: *mut core::ffi::c_void,
    code: u32,
    callee_bits: u64,
    this_bits: u64,
) -> u64 {
    let Some(_) = native::MATH_METHODS.get(code as usize) else {
        return 0;
    };
    let vm = unsafe { &*(vm as *const Vm) };
    vm.static_builtin_is_intrinsic(
        "Math",
        native::MATH_METHOD_BASE + code as u16,
        Value::from_bits(callee_bits),
        Value::from_bits(this_bits),
    ) as u64
}

/// Identity guard for a JIT-emitted BARE `MathOp` whose op was not baked into
/// the direct guard (`op_callee_bits == 0`): the interpreter's own check on
/// the live global slot `gidx` and the live own data slot.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_math_bare_is_intrinsic(
    vm: *mut core::ffi::c_void,
    code: u32,
    gidx: u32,
) -> u64 {
    let Some(&(_, op, _)) = native::MATH_METHODS.get(code as usize) else {
        return 0;
    };
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.math_bare_is_intrinsic(op, gidx) as u64
}

/// Entry guard for a register-tier region which folds the compiler's
/// `LoadGlobal Math; GetProp "imul"` captured-reference prefix.  Unlike
/// `jit_math_is_intrinsic`, this re-reads both the live global and the live own
/// data property: the GetProp itself will not execute on the specialised path,
/// so validating only the baked callable would miss a replaced method.
///
/// The region recogniser also proves that the guarded global is not stored and
/// that no effectful/property-mutating opcode is admitted in the region.  One
/// entry check therefore protects every iteration without adding a helper call
/// to the hot loop.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_math_imul_prefix_is_intrinsic(
    vm: *mut core::ffi::c_void,
    global: u32,
    receiver_bits: u64,
    callee_bits: u64,
) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    let Some(live_receiver) = vm.globals.get(global as usize).copied() else {
        return 0;
    };
    if live_receiver.bits() != receiver_bits {
        return 0;
    }
    (vm.jit_math_imul_live() == Some((receiver_bits, callee_bits))) as u64
}

/// Number of entries in `Vm::builtin_ns_slots`.
pub(crate) const BUILTIN_NS_COUNT: usize = 9;

/// Index into `Vm::builtin_ns_slots` for the namespaces the intrinsic guards
/// probe on hot paths (`MathOp`, `IsArray`, `JsonParse`/`JsonStringify`,
/// `ObjectKeys`/`Values`/`Entries`, `ArrayFrom`, `StaticFn`). Anything else
/// resolves through the string-keyed `builtin_globals` map.
#[inline]
pub(crate) fn builtin_ns_index(namespace: &str) -> Option<usize> {
    Some(match namespace {
        "Math" => 0,
        "JSON" => 1,
        "Object" => 2,
        "Array" => 3,
        "Number" => 4,
        "Promise" => 5,
        "Reflect" => 6,
        "String" => 7,
        "performance" => 8,
        _ => return None,
    })
}

impl<'p> Vm<'p> {
    // Inlined so that a constant namespace (every caller's `"Math"`) folds
    // to its slot.
    #[inline]
    pub(crate) fn static_builtin_is_intrinsic(
        &self,
        namespace: &str,
        native_id: u16,
        callee: Value,
        this_v: Value,
    ) -> bool {
        // The hot namespaces are served from a fixed slot table (a length
        // check and a short memcmp); the string-keyed map — a SipHash per
        // lookup — was measured at tens of percent on a `Math.floor`-dense
        // loop, once per interpreted `MathOp` and per emitted-guard bail.
        let intrinsic_receiver = match builtin_ns_index(namespace) {
            Some(i) => self.builtin_ns_slots[i],
            None => match self.builtin_globals.get(namespace) {
                Some(&slot) => slot,
                None => return false,
            },
        };
        self.native_on_intrinsic_receiver(intrinsic_receiver, native_id, callee, this_v)
    }

    /// `static_builtin_is_intrinsic("Math", ..)` for a caller that cannot
    /// inline it (the lite loop): verifies the boot `Math` receiver and the
    /// exact main-realm boot native `Value` bits without loading `Heap::objs`.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    #[inline(always)]
    pub(crate) fn math_method_is_intrinsic(&self, native_id: u16, callee: Value, this_v: Value) -> bool {
        let math_slot = self.builtin_ns_slots[0];
        let idx = native_id.wrapping_sub(native::MATH_METHOD_BASE) as usize;
        if math_slot != u32::MAX
            && this_v == Value::heap(math_slot)
            && idx < self.math_method_bits.len()
        {
            let expected = self.math_method_bits[idx];
            if expected != 0 {
                return callee.bits() == expected;
            }
        }
        self.native_on_intrinsic_receiver(math_slot, native_id, callee, this_v)
    }

    /// The tail of [`Vm::static_builtin_is_intrinsic`] once the namespace's
    /// receiver slot is known (`u32::MAX` for an absent one).
    #[inline]
    pub(super) fn native_on_intrinsic_receiver(
        &self,
        intrinsic_receiver: u32,
        native_id: u16,
        callee: Value,
        this_v: Value,
    ) -> bool {
        intrinsic_receiver != u32::MAX
            && this_v == Value::heap(intrinsic_receiver)
            && callee.is_heap()
            && matches!(self.heap.get(callee.heap_index()), HeapObj::Native(id) if *id == native_id)
            && (self.obj_realm.is_empty() || self.get_function_realm(callee) == 0)
    }

    /// Prove that both parts of a pre-argument callee reference still name the
    /// current realm's intrinsic static method. Checking the receiver prevents
    /// a rebound global (or a foreign/child-realm facade) from borrowing a
    /// same-named native fast path; checking the captured callee observes method
    /// replacement/accessors. Native ids are shared by copied realm built-ins,
    /// so the callee must also belong to the main realm. A saved original method
    /// restored or returned by a getter is safe: the getter has already run, and
    /// the exact native behavior with the exact intrinsic receiver is what the
    /// specialised arm implements.
    /// What `HeapHelperAddrs::num_test_bits` says.
    #[cfg(jit_native)]
    pub(crate) fn num_test_bits(&self) -> [u64; crate::codegen::NUM_TESTS] {
        use crate::bytecode::GlobalFn as G;
        const NONE: [u64; crate::codegen::NUM_TESTS] = [0; crate::codegen::NUM_TESTS];
        let ctor = self.global_fn_intrinsics[G::Number.index()];
        let HeapObj::Object(number) = self.heap.get(ctor) else { return NONE };
        let mut bits = NONE;
        let own = [native::NUM_IS_NAN, native::NUM_IS_FINITE, native::NUM_IS_INTEGER, native::NUM_IS_SAFE_INTEGER];
        for ((to, id), name) in bits.iter_mut().zip(own).zip(["isNaN", "isFinite", "isInteger", "isSafeInteger"]) {
            let Some(at) = number.pos(name).filter(|&at| !number.is_accessor_at(at)) else { return NONE };
            let f = number.val_at(at);
            if !f.is_heap()
                || f.heap_index() >= self.gc_floor
                || !matches!(self.heap.get(f.heap_index()), HeapObj::Native(n) if *n == id)
            {
                return NONE;
            }
            *to = f.bits();
        }
        for (to, op) in bits[own.len()..].iter_mut().zip([G::IsNaN, G::IsFinite]) {
            match self.global_fn_intrinsics[op.index()] {
                0 => return NONE,
                idx => *to = Value::heap(idx).bits(),
            }
        }
        bits
    }

    pub(crate) fn static_fn_is_intrinsic(
        &self,
        op: crate::bytecode::StaticFn,
        callee: Value,
        this_v: Value,
    ) -> bool {
        let (namespace, native_id) = static_fn_intrinsic(op);
        // The namespaces with slots of their own (`builtin_ns_index`):
        // resolved from the op, not by comparing the namespace's name, which
        // `Promise.resolve` in a loop paid on every call.
        use crate::bytecode::StaticFn as S;
        let ns = match op {
            S::PromiseResolve
            | S::PromiseReject
            | S::PromiseAll
            | S::PromiseAllSettled
            | S::PromiseRace
            | S::PromiseAny => 5,
            S::NumberIsInteger | S::NumberIsNaN | S::NumberIsFinite | S::NumberIsSafeInteger => 4,
            S::ObjectCreate
            | S::ObjectAssign
            | S::ObjectFromEntries
            | S::ObjectDefineProperty
            | S::ObjectDefineProperties
            | S::ObjectGetOwnPropertyDescriptor
            | S::ObjectGetOwnPropertyNames
            | S::ObjectGetPrototypeOf
            | S::ObjectHasOwn => 2,
            S::ArrayOf => 3,
            S::StringFromCharCode | S::StringFromCodePoint => 7,
            S::PerformanceNow => 8,
            S::ReflectGet | S::ReflectSet | S::ReflectHas => 6,
        };
        debug_assert_eq!(builtin_ns_index(namespace), Some(ns));
        self.native_on_intrinsic_receiver(self.builtin_ns_slots[ns], native_id, callee, this_v)
    }
}

/// Win64 helper for a region `StaticFn` — the BOUNDED op set the admission
/// check allows: `Promise.resolve(x)` and the four `Number.is*` predicates,
/// all at exactly one argument. `code` is the emitter's own 0..=4 mapping (not
/// the `StaticFn` discriminant), baked per-site.
///
/// `Promise.resolve` of a NON-heap value provably runs no user code: `resolve`
/// short-circuits the cycle/adoption/thenable protocol for a non-heap value
/// and settles a freshly allocated promise whose reaction Vecs are empty, so
/// no microtask is enqueued (PERF_ROADMAP B42 verified this path). A heap
/// argument returns SELF_CALL_DEOPT — the interpreter runs the identity check
/// (`Get(p, "constructor")`, user-observable) and the thenable protocol. The
/// promise ALLOCATES, so the emitter re-derives r13 after the call (the
/// StrConcat discipline); no user code runs, so r14 and the TA snapshots are
/// safe. The `Number.is*` arms are pure predicates.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `a0_bits` is a valid Value rooted in the caller.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_static_fn(
    vm: *mut core::ffi::c_void,
    code: u32,
    callee_bits: u64,
    this_bits: u64,
    a0_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // The loop's safe point, as in `jit_concat`: `Promise.resolve(i)` in a
    // compiled loop with no call made 1.5 million promises and no
    // collection. The one call site (a MEM region) loads the callee,
    // receiver and argument from the frame window and refetches its pinned
    // bases and snapshots after the call.
    vm.maybe_gc();
    use crate::bytecode::StaticFn as S;
    let op = match code {
        0 => S::PromiseResolve,
        1 => S::NumberIsInteger,
        2 => S::NumberIsNaN,
        3 => S::NumberIsFinite,
        4 => S::NumberIsSafeInteger,
        _ => return crate::codegen::SELF_CALL_DEOPT,
    };
    if !vm.static_fn_is_intrinsic(
        op,
        Value::from_bits(callee_bits),
        Value::from_bits(this_bits),
    ) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let a0 = Value::from_bits(a0_bits);
    match code {
        0 => {
            if a0.is_heap() {
                return crate::codegen::SELF_CALL_DEOPT;
            }
            let p = if let Some(p) = vm.try_alloc_fulfilled_primitive_promise(a0) {
                p
            } else {
                let p = vm.alloc_promise();
                vm.resolve(p, a0);
                p
            };
            Value::heap(p).bits()
        }
        1 => Value::bool(crate::vm::helpers_num2::num_is_integer(a0)).bits(),
        2 => Value::bool(a0.is_double() && a0.as_f64().is_nan()).bits(),
        3 => Value::bool(crate::vm::helpers_num2::num_is_finite(a0)).bits(),
        4 => Value::bool(crate::vm::helpers_num2::num_is_safe_integer(a0)).bits(),
        _ => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Win64 helper for the fused `TypeOfIs` (`typeof a === "lit"`). `code_neg`
/// packs `TypeOfIs::code` in the low byte and `neg` in bit 8. Returns the Bool
/// Value bits. PURE — the classifier allocates nothing and runs no user code,
/// so unlike `jit_typeof` (which builds a heap string) the caller owes no
/// r13/r14 refetch; total — never deopts.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `v_bits` is a valid Value rooted in the caller.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_typeof_is(
    vm: *mut core::ffi::c_void,
    v_bits: u64,
    code_neg: u32,
) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    let m = u32::from(vm.type_code(Value::from_bits(v_bits))) == code_neg & 0xFF;
    Value::bool(m != (code_neg & 0x100 != 0)).bits()
}

/// Fused `(typeof a) === (typeof b)` classifier. `neg` flips the result for
/// `!=`/`!==`. Both JavaScript operands were evaluated before this pure helper
/// is entered, so classifying in either internal order is unobservable.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_typeof_same(
    vm: *mut core::ffi::c_void,
    a_bits: u64,
    b_bits: u64,
    neg: u32,
) -> u64 {
    let vm = unsafe { &*(vm as *const Vm) };
    let same = vm.type_code(Value::from_bits(a_bits)) == vm.type_code(Value::from_bits(b_bits));
    Value::bool(same != (neg != 0)).bits()
}

#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_typeof(vm: *mut core::ffi::c_void, v_bits: u64) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    vm.typeof_value(Value::from_bits(v_bits)).bits()
}

/// Win64 helper for Tier C `IsArray` (`Array.isArray(v)`): returns the Bool
/// Value bits, or `SELF_CALL_DEOPT` for the rare throwing case (a revoked
/// Proxy) so the interpreter re-executes the op and throws — safe to redo
/// because the check is side-effect-free. PURE (no alloc, no user code).
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `v_bits` is a valid Value rooted in the caller.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_is_array(
    vm: *mut core::ffi::c_void,
    v_bits: u64,
    callee_bits: u64,
    this_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if !vm.static_builtin_is_intrinsic(
        "Array",
        native::ARR_IS_ARRAY,
        Value::from_bits(callee_bits),
        Value::from_bits(this_bits),
    ) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    match vm.value_is_array_throwing(Value::from_bits(v_bits)) {
        Ok(b) => Value::bool(b).bits(),
        Err(_) => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Win64 helper for Tier C `LenOf` (the for-in/for-of length op): length of a
/// for-in key snapshot Array / Array / String / Cons / Map / Set, else 0.
/// Mirrors the interpreter's `LenOf` arm (dispatch.rs). PURE, total (no deopt).
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `obj_bits` is a valid Value rooted in the caller.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_len_of(vm: *mut core::ffi::c_void, obj_bits: u64) -> u64 {
    let vm = unsafe { &*(vm as *mut Vm) };
    let o = Value::from_bits(obj_bits);
    let v = if o.is_heap() {
        match vm.heap.get(o.heap_index()) {
            HeapObj::Array(items) => len_value(
                vm.array_js_len
                    .get(&o.heap_index())
                    .map_or(items.len(), |&n| n as usize),
            ),
            HeapObj::Str(s) => len_value(s.units()),
            HeapObj::Cons { len, .. } => len_value(*len),
            HeapObj::Map { .. } | HeapObj::Set(_) => len_value(vm.coll_live_len(o.heap_index())),
            _ => Value::int(0),
        }
    } else {
        Value::int(0)
    };
    v.bits()
}

/// Win64 helper for Tier C `ForInKeys`: materialise the for-in key snapshot
/// Array (a nullish receiver iterates nothing → empty Array; else `to_object`
/// then `for_in_keys`). Returns the Array Value bits, `CALL_THREW` if a Proxy
/// trap / coercion threw (`pending_throw` set — the caller unwinds, never
/// re-executes), or — never `SELF_CALL_DEOPT` here (no redo case). ALLOCATES
/// (a key Array) ⇒ the caller refetches r13/r14 after this op when it has
/// GetProp. `for_in_keys` self-guards its working set (gc_lock_guard), so NO
/// outer guard (which would wrongly suppress GC across `to_object`).
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `obj_bits` is a valid Value rooted in the caller.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_forin_keys(vm: *mut core::ffi::c_void, obj_bits: u64) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let o = Value::from_bits(obj_bits);
    let r = if o.is_nullish() {
        Ok(Value::heap(vm.heap.alloc(HeapObj::Array(Vec::new()))))
    } else if o.is_heap() && matches!(vm.heap.get(o.heap_index()), HeapObj::Object(_)) {
        vm.for_in_keys(o)
    } else {
        vm.to_object(o).and_then(|o| vm.for_in_keys(o))
    };
    match r {
        Ok(v) => v.bits(),
        Err(t) => vm.jit_thrown_to_sentinel(t),
    }
}

/// The for-in list of a plain object that has one without running code of
/// the program (`Vm::plain_for_in_snapshot`: mostly its layout's own), or 0
/// with nothing done. Nothing is collected.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_forin_list(vm: *mut core::ffi::c_void, obj_bits: u64) -> u64 {
    // SAFETY: a compiled body passes its own VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let o = Value::from_bits(obj_bits);
    if !o.is_heap() {
        return 0;
    }
    vm.plain_for_in_snapshot(o).map_or(0, |list| list.bits())
}

/// Win64 helper: the `in` operator (`HasProp`, brand=false) in a region. `key`/
/// `obj` are the operand Value bits — returns the BOOL Value bits (`i in arr`)
/// or `SELF_CALL_DEOPT` when the answer needs user code / a throw (non-object
/// RHS, an object/Symbol key, a Proxy or deferred-namespace anywhere in the
/// chain) so the region bails and the interpreter re-executes the op with full
/// `in` semantics. Delegates to the READ-ONLY, infallible `Vm::has_property_jit`,
/// which on the pure path is byte-identical to the interpreter's `has_property_dyn`
/// (the routine `in` dispatches to). PURE: `&self` heap reads only — no VM-heap
/// alloc, no user code, no GC safe point, so the TypedArray pin snapshots and the
/// r13/r14 IC pointers are unaffected (no post-call refetch needed). A
/// `gc_lock_guard` is taken belt-and-suspenders so a future alloc inside the walk
/// could not collect while `obj`/`key` are held only as helper-local bit copies.
///
/// # Safety
/// `vm` is a valid `*mut Vm`; `key_bits`/`obj_bits` are valid Value bits whose
/// heap objects (if any) are rooted in the caller's frame registers.
#[cfg(jit_native)]
pub(crate) extern "efiapi" fn jit_has_property(
    vm: *mut core::ffi::c_void,
    key_bits: u64,
    obj_bits: u64,
) -> u64 {
    let vm = unsafe { &mut *(vm as *mut Vm) };
    // A present element of a dense array, from the store alone: settle the
    // array's mirror entry under `jit_get_index`'s conditions, so the emitted
    // Tier-C lane (`emit_arr_mirror_has`) answers the next probes. An array
    // only ever probed with `in` was never settled, as only element reads
    // and for-of steps did that.
    let (key, obj) = (Value::from_bits(key_bits), Value::from_bits(obj_bits));
    if key.is_heap() && obj.is_heap() {
        if vm.array_holds_str_key(obj.heap_index(), key.heap_index()) {
            return Value::bool(true).bits();
        }
        if let Some(present) = vm.jit_plain_has_memo(obj.heap_index(), key) {
            return Value::bool(present).bits();
        }
    }
    if key.is_int() && obj.is_heap() {
        let aidx = obj.heap_index();
        if let HeapObj::Array(items) = vm.heap.get(aidx) {
            let present = usize::try_from(key.as_int())
                .ok()
                .and_then(|i| items.get(i))
                .is_some_and(|v| !v.is_hole());
            if present
                && (vm.arr_props.is_empty() || !vm.arr_props.contains_key(&aidx))
                && (vm.arguments_objs.is_empty() || !vm.arguments_objs.contains_key(&aidx))
                && (vm.array_js_len.is_empty() || !vm.array_js_len.contains_key(&aidx))
                && (vm.array_length_nonwritable.is_empty()
                    || !vm.array_length_nonwritable.contains(&aidx))
            {
                vm.heap.repair_arr_mirror(aidx);
                return Value::bool(true).bits();
            }
        }
    }
    let _guard = vm.gc_lock_guard();
    match vm.has_property_jit(obj, key) {
        Some(present) => Value::bool(present).bits(),
        None => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// Normalise a (possibly negative) slice index into `[0, len]`. Negative
/// indices count from the end; out-of-range clamps. Matches JS slice/substring.
pub(crate) fn norm_index(i: i32, len: i32) -> i32 {
    let v = if i < 0 { len + i } else { i };
    v.clamp(0, len)
}

/// A `.length` / array-length result as a JS Number. An `Int` when it fits in
/// i32 (the overwhelmingly common case), otherwise a double — so a length beyond
/// 2^31 (cheap to reach now that ropes concatenate lazily without flattening)
/// reports its true magnitude instead of wrapping negative through `as i32`.
/// Integers up to 2^53 are exact in f64, matching JS.
/// Whether `k` is the internal key of a class's private name, `"@@#name"`
/// (`compile::helpers::private_key`). It is spelled as a symbol's key is, so
/// what lists properties passes it by, and no key a program makes is one: the
/// property `"#name"` is an ordinary one. What an object keeps a private
/// element under has a digit there (`heap::is_priv_key`).
///
/// Every method call asks this of its name, so it is a pattern of bytes:
/// `starts_with` compares slices, which a size-first build makes a call (4%
/// of a property loop in Lite, with the two loop probes in the dispatch loop).
#[inline(always)]
pub(crate) fn is_private_key(k: &str) -> bool {
    matches!(k.as_bytes(), [b'@', b'@', b'#', c, ..] if !c.is_ascii_digit())
}

/// The numeric binary operators (see `numeric_binop` / `bigint_op` in
/// vm/bigint.rs). `Ushr` exists so the BigInt path can throw its dedicated
/// TypeError AFTER ToNumeric coercion, per spec order.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BigOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    Ushr,
}

/// Parse a BigInt string: optional sign + decimal, or a `0x`/`0o`/`0b` prefix.
/// `None` ⇒ not a valid BigInt literal (→ SyntaxError at the call site).
/// Values beyond i128 parse exactly into the Big tier (canonical by
/// construction: the i128 parse is attempted first and only a RANGE failure
/// falls through — the digits are pre-validated, so `from_str_radix` cannot
/// fail for any other reason).
pub(crate) fn parse_bigint_str(s: &str) -> Option<crate::vm::bigint::BigVal> {
    use crate::vm::bigint::BigVal;
    // StringToBigInt trims StrWhiteSpace, not Rust's: U+FEFF is whitespace
    // (`BigInt("\u{FEFF}1")` is 1n, where `str::trim` left it a SyntaxError)
    // and U+0085 is not.
    let s = s.trim_matches(crate::vm::helpers_numeric::str_white_space);
    let (neg, body, signed) = match s.strip_prefix('-') {
        Some(r) => (true, r, true),
        None => match s.strip_prefix('+') {
            Some(r) => (false, r, true),
            None => (false, s, false),
        },
    };
    // A NonDecimalIntegerLiteral (0x/0o/0b) must NOT carry a sign — only a decimal
    // StrIntegerLiteral may. The digit run must be non-empty and contain only valid
    // radix digits (from_str_radix would otherwise accept an embedded sign).
    let non_decimal = [
        ("0x", 16u32),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ]
    .iter()
    .find_map(|(p, r)| body.strip_prefix(p).map(|d| (*r, d)));
    let v: BigVal = if let Some((radix, digits)) = non_decimal {
        if signed || digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        match i128::from_str_radix(digits, radix) {
            Ok(v) => BigVal::Small(v),
            // Overflow OR an out-of-radix (but alphanumeric) digit: parse_bytes
            // re-validates and yields None for the latter.
            Err(_) => BigVal::Big(num_bigint::BigInt::parse_bytes(digits.as_bytes(), radix)?),
        }
    } else {
        if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        match body.parse::<i128>() {
            Ok(v) => BigVal::Small(v),
            Err(_) => BigVal::Big(num_bigint::BigInt::parse_bytes(body.as_bytes(), 10)?),
        }
    };
    Some(if neg { v.neg() } else { v })
}

#[cfg(all(test, jit_native))]
mod array_snapshot_epoch_tests {
    use super::*;

    const STABLE_SRC: &str = r#"
        "use strict";
        var data = [3, 5, 7, 11, 13, 17, 19, 23,
                    29, 31, 37, 41, 43, 47, 53, 59];
        function make(k) { return (x, y) => (x + y + k) | 0; }
        var fns = [];
        for (var j = 0; j < 16; j++) fns.push(make(j));
        var sum = 0;
        for (var i = 0; i < 240000; i++) {
          var f = fns[i & 15];
          sum = (sum + data[i & 15] + f(i, 1)) | 0;
        }
        console.log(sum);
    "#;

    /// Fresh-process child for the counter comparison below. The stdout line
    /// is intentionally stable and machine-readable.
    #[test]
    fn array_snapshot_epoch_counter_child() {
        let out = crate::run(STABLE_SRC).expect("stable source compiles");
        assert!(out.error.is_none(), "stable source error: {:?}", out.error);
        let (all, arrays) = tasnapshotstats::dump();
        println!("ARRSNAP all={all} arrays={arrays}");
    }

    /// A loop with a pinned Array and a helper call, but no native
    /// cross-call: the region has none of the cross-call scratch the epoch
    /// cache used to live in, and keeps the cache in a slot of its own.
    const HELPER_SRC: &str = r#"
        function fill(arr, b) {
          for (var j = 0; j < 100; j++) arr[j] = Promise.resolve(((b & 1023) + j) | 0);
        }
        var keep = 0;
        for (var b = 0; b < 3000; b++) {
          var arr = new Array(100);
          fill(arr, b);
          keep = (keep + arr.length) | 0;
        }
        console.log(keep);
    "#;

    /// The child of the helper-call comparison.
    #[test]
    fn array_snapshot_epoch_helper_counter_child() {
        let out = crate::run(HELPER_SRC).expect("helper source compiles");
        assert!(out.error.is_none(), "helper source error: {:?}", out.error);
        assert_eq!(out.output, vec!["300000".to_string()]);
        let (all, arrays) = tasnapshotstats::dump();
        println!("ARRSNAP all={all} arrays={arrays}");
    }

    fn child_count(disabled: bool) -> u64 {
        child_count_of("array_snapshot_epoch_counter_child", disabled)
    }

    fn child_count_of(child: &str, disabled: bool) -> u64 {
        let exe = std::env::current_exe().expect("test exe path");
        let mut command = std::process::Command::new(exe);
        command
            .arg(child)
            .arg("--nocapture")
            .env("ZIPP_ICSTATS", "1")
            .env("ZIPP_NO_OPT", "1")
            .env_remove("ZIPP_NO_CROSS_ARRAY_SNAPSHOT_EPOCH");
        if disabled {
            command.env("ZIPP_NO_CROSS_ARRAY_SNAPSHOT_EPOCH", "1");
        }
        let out = command.output().expect("spawn counter child");
        assert!(
            out.status.success(),
            "counter child failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let line = stdout
            .lines()
            .find(|line| line.trim_start().starts_with("ARRSNAP"))
            .unwrap_or_else(|| panic!("missing ARRSNAP line in:\n{stdout}"));
        line.split_whitespace()
            .find_map(|part| part.strip_prefix("arrays="))
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("bad ARRSNAP line: {line}"))
    }

    #[test]
    fn array_snapshot_epoch_collapses_stable_cross_call_refreshes() {
        if !crate::native_tier_on() {
            return;
        }
        let enabled = child_count(false);
        let disabled = child_count(true);
        println!("ARRSNAP_COMPARE enabled={enabled} disabled={disabled}");
        assert!(
            disabled > 100_000,
            "ablation did not exercise per-call Array snapshots: {disabled}"
        );
        assert!(
            enabled * 20 < disabled,
            "epoch did not collapse stable snapshots: enabled={enabled} disabled={disabled}"
        );
    }

    /// 300,000 `Promise.resolve` calls, each followed by a pin refresh: one
    /// snapshot per call without the cache, about one per region entry (and
    /// per collection, which frees dead Arrays) with it.
    #[test]
    fn array_snapshot_epoch_collapses_helper_call_refreshes() {
        if !crate::native_tier_on() {
            return;
        }
        let enabled = child_count_of("array_snapshot_epoch_helper_counter_child", false);
        let disabled = child_count_of("array_snapshot_epoch_helper_counter_child", true);
        println!("ARRSNAP_COMPARE enabled={enabled} disabled={disabled}");
        assert!(
            disabled > 100_000,
            "ablation did not exercise per-call Array snapshots: {disabled}"
        );
        assert!(
            enabled * 10 < disabled,
            "epoch did not collapse helper-call snapshots: enabled={enabled} disabled={disabled}"
        );
    }
}

#[cfg(all(test, jit_native))]
mod chain_fast_tests {
    use super::*;

    /// The regex-log-scan gen loop's shape (the fast helper's target row):
    /// int and const-string chain leaves plus Tier-C call leaves.
    const GEN_SRC: &str = r#"
        "use strict";
        function pad2(n) { return n < 10 ? '0' + n : '' + n; }
        var seed = 12345;
        function rnd() { seed = (seed * 1103515245 + 12345) & 0x7fffffff; return seed / 0x7fffffff; }
        function ri(n) { return (rnd() * n) | 0; }
        var lens = 0;
        for (var i = 0; i < 30000; i++) {
            var line = '#' + ri(9000) + ' [' + pad2(ri(24)) + ':' + pad2(ri(60)) + ']' +
                       ' status=' + ri(600) + ' bytes=' + ri(100000) + ' ms=' + ri(2000);
            lens += line.length;
        }
        console.log(lens);
    "#;

    /// B253's exact emitted shape: the pinned colon link is immediately
    /// followed by the chain's final runtime Int leaf.
    const SUFFIX_SRC: &str = r#"
        "use strict";
        function item(id, revision) { return "item " + id + ":" + revision; }
        var hash = 0;
        for (var pass = 0; pass < 6000; pass++) {
            var revision = (pass / 8) | 0;
            for (var id = 0; id < 32; id++) {
                var text = item(id, revision);
                hash = (Math.imul(hash, 33) + text.length +
                        text.charCodeAt(text.length - 1)) | 0;
            }
        }
        console.log(hash);
    "#;

    fn fixture(src: &str) -> (crate::bytecode::Program, ()) {
        let ast = crate::front::parse_script(src).expect("source parses");
        (
            crate::compile::compile_program(&ast, src).expect("source compiles"),
            (),
        )
    }

    #[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
    #[test]
    fn short_chain_inline_capacity() {
        let (program, ()) = fixture("var x = 0;");
        let mut vm = Vm::new(&program);
        vm.run().expect("program runs");
        let inline = crate::heap::pool_and_chain_fast_enabled()
            && crate::heap::short_chain_inline_enabled();
        for (prefix, suffix, fits) in [
            ("abcdefghijklmnopqrstu", "é", true),
            ("abcdefghijklmnopqrstuv", "é", false),
            ("abcdefghijkl", "-2147483648", true),
        ] {
            let acc = vm.heap.alloc(HeapObj::Str(crate::heap::JsStr::from_ascii_slice(prefix.as_bytes())));
            let leaf = if suffix == "é" {
                Value::heap(vm.heap.alloc(HeapObj::Str(crate::heap::JsStr::new(suffix.into()))))
            } else {
                Value::int(i32::MIN)
            };
            let len = vm.heap.len();
            let vm_ptr = &mut vm as *mut Vm as *mut core::ffi::c_void;
            let result = jit_concat_chain_fast(vm_ptr, Value::heap(acc).bits(), leaf.bits(), 24);
            assert_eq!(result, Value::heap(acc).bits());
            assert_eq!(vm.heap.len(), len);
            let HeapObj::Str(s) = vm.heap.get(acc) else { panic!("lost accumulator") };
            assert_eq!(s.as_bytes(), format!("{prefix}{suffix}").as_bytes());
            assert_eq!(s.units(), prefix.len() + suffix.encode_utf16().count());
            if inline {
                assert_eq!(s.is_inline(), fits);
            }
            assert_eq!(vm.display(leaf), suffix);
        }
    }

    /// The non-negotiable pins, called straight through the helper's win64
    /// entry: a same-index leaf (`a += a` shape) and an interned or rope
    /// accumulator take the generic path (fresh index — no raw split borrow);
    /// the in-place arms return the accumulator's own bits WITHOUT any VM
    /// heap allocation (the same-bits refetch-elision premise); an exotic
    /// leaf on a mutable builder returns a fresh index; the capacity hint
    /// preserves content; WTF-8 seams and unit accounting stay exact.
    #[test]
    fn chain_fast_hazard_pins() {
        let (program, ()) = fixture("var x = 0;");
        let mut vm = Vm::new(&program);
        vm.run().expect("program runs");
        let vm_ptr = &mut vm as *mut Vm as *mut core::ffi::c_void;

        // In-place int arm: same bits, content exact, NO VM-heap alloc.
        let acc = Value::heap(
            vm.heap
                .alloc(HeapObj::Str(crate::heap::JsStr::new("ab".into()))),
        );
        let len0 = vm.heap.len();
        let r = jit_concat_chain_fast(vm_ptr, acc.bits(), Value::int(42).bits(), 0);
        assert_eq!(r, acc.bits(), "int leaf must append in place");
        assert_eq!(vm.heap.len(), len0, "in-place int arm allocated");
        assert_eq!(vm.display(acc), "ab42");
        let r = jit_concat_chain_fast(vm_ptr, acc.bits(), Value::int(-7).bits(), 0);
        assert_eq!(r, acc.bits());
        assert_eq!(vm.display(acc), "ab42-7");

        // In-place str arm (distinct slot): same bits, no VM-heap alloc.
        let leaf = Value::heap(
            vm.heap
                .alloc(HeapObj::Str(crate::heap::JsStr::new("cd".into()))),
        );
        let len0 = vm.heap.len();
        let r = jit_concat_chain_fast(vm_ptr, acc.bits(), leaf.bits(), 0);
        assert_eq!(r, acc.bits(), "distinct flat-Str leaf must append in place");
        assert_eq!(vm.heap.len(), len0, "in-place str arm allocated");
        assert_eq!(vm.display(acc), "ab42-7cd");
        assert_eq!(vm.display(leaf), "cd", "leaf must be untouched");

        // Same-index leaf (`a += a`): generic path, FRESH index, both intact.
        let alias = Value::heap(
            vm.heap
                .alloc(HeapObj::Str(crate::heap::JsStr::new("xy".into()))),
        );
        let r = jit_concat_chain_fast(vm_ptr, alias.bits(), alias.bits(), 0);
        assert_ne!(
            r,
            alias.bits(),
            "self-alias must not take the split-borrow arm"
        );
        let rv = Value::from_bits(r);
        assert_eq!(vm.display(rv), "xyxy");
        assert_eq!(vm.display(alias), "xy");

        // Interned accumulator (single-char slot ≤ INTERN_EMPTY): generic
        // path, fresh result, the interned slot never mutated.
        let interned = Value::heap(b'x' as u32);
        assert_eq!(vm.display(interned), "x");
        let r = jit_concat_chain_fast(vm_ptr, interned.bits(), Value::int(5).bits(), 0);
        assert_ne!(
            r,
            interned.bits(),
            "interned accumulator must not grow in place"
        );
        assert_eq!(vm.display(Value::from_bits(r)), "x5");
        assert_eq!(vm.display(interned), "x");

        // B253: a B212-frozen head plus a pinned ASCII suffix allocates and
        // freezes once, then returns that exact weakly-cached result without
        // another allocation. Its result stays mutation-frozen but is not a
        // recursive suffix head (bounded one-link bridge).
        let memo_seed = vm
            .heap
            .alloc(HeapObj::Str(crate::heap::JsStr::new("item ".into())));
        let memo_head = vm
            .heap
            .alloc_concat_str_ascii(memo_seed, b"7")
            .expect("flat B212 head");
        vm.heap.concat_memo_put(memo_seed, 7, memo_head);
        let memo_head = Value::heap(memo_head);
        let colon = Value::heap(b':' as u32);
        let first = Value::from_bits(jit_concat_chain_suffix_fast(
            vm_ptr,
            memo_head.bits(),
            colon.bits(),
            0,
        ));
        assert_ne!(first, memo_head);
        assert_eq!(vm.display(first), "item 7:");
        assert_eq!(vm.display(memo_head), "item 7");
        assert_eq!(vm.heap.str_memo_state(first.heap_index()), (true, false));
        let len_after_first = vm.heap.len();
        let second = Value::from_bits(jit_concat_chain_suffix_fast(
            vm_ptr,
            memo_head.bits(),
            colon.bits(),
            0,
        ));
        assert_eq!(second, first, "exact suffix key must reuse its result");
        assert_eq!(vm.heap.len(), len_after_first, "suffix hit allocated");

        let slash = Value::heap(b'/' as u32);
        // Without the emitted next-Int proof, an otherwise eligible suffix
        // stays on the fresh mutable path. This preserves markdown-style
        // chains where another string leaf follows the suffix.
        let unfrozen = Value::from_bits(jit_concat_chain_fast(
            vm_ptr,
            memo_head.bits(),
            slash.bits(),
            0,
        ));
        let unfrozen_again = Value::from_bits(jit_concat_chain_fast(
            vm_ptr,
            memo_head.bits(),
            slash.bits(),
            0,
        ));
        assert_ne!(unfrozen_again, unfrozen, "unlicensed suffix was memoized");
        assert_eq!(
            vm.heap.str_memo_state(unfrozen.heap_index()),
            (false, false)
        );
        let grown = Value::from_bits(jit_concat_chain_fast(
            vm_ptr,
            unfrozen.bits(),
            Value::heap(b'x' as u32).bits(),
            0,
        ));
        assert_eq!(grown, unfrozen, "unlicensed suffix lost in-place growth");
        assert_eq!(vm.display(grown), "item 7/x");

        // The suffix licence also declines when the B212 head is one unit too
        // long to leave room for every possible following i32. Otherwise the
        // 246-unit bridge would be frozen even though `+ i32::MIN` cannot use
        // B212's 256-unit flat memo and would lose this in-place append.
        let long_seed = vm
            .heap
            .alloc(HeapObj::Str(crate::heap::JsStr::new("x".repeat(244))));
        let long_head = vm
            .heap
            .alloc_concat_str_ascii(long_seed, b"7")
            .expect("245-unit B212 head");
        vm.heap.concat_memo_put(long_seed, 7, long_head);
        assert_eq!(vm.heap.str_memo_state(long_head), (true, false));
        let long_suffix = Value::from_bits(jit_concat_chain_suffix_fast(
            vm_ptr,
            Value::heap(long_head).bits(),
            colon.bits(),
            0,
        ));
        assert_eq!(
            vm.heap.str_memo_state(long_suffix.heap_index()),
            (false, false)
        );
        let long_grown = Value::from_bits(jit_concat_chain_fast(
            vm_ptr,
            long_suffix.bits(),
            Value::int(i32::MIN).bits(),
            0,
        ));
        assert_eq!(
            long_grown, long_suffix,
            "boundary suffix lost in-place growth"
        );
        assert_eq!(vm.heap.str_units(long_grown.heap_index()), Some(257));

        let nonrecursive =
            Value::from_bits(jit_concat_chain_fast(vm_ptr, first.bits(), slash.bits(), 0));
        assert_ne!(nonrecursive, first);
        assert_eq!(vm.display(nonrecursive), "item 7:/");
        assert_eq!(vm.display(first), "item 7:");

        // Rope accumulator: generic path (rope semantics inherited).
        let li = vm
            .heap
            .alloc(HeapObj::Str(crate::heap::JsStr::new("aaa".into())));
        let ri = vm
            .heap
            .alloc(HeapObj::Str(crate::heap::JsStr::new("bbb".into())));
        let rope = Value::heap(vm.heap.alloc_cons(li, ri, 6));
        let r = jit_concat_chain_fast(vm_ptr, rope.bits(), Value::int(5).bits(), 0);
        assert_ne!(r, rope.bits(), "rope accumulator must fall through");
        assert_eq!(vm.display(Value::from_bits(r)), "aaabbb5");

        // Exotic leaf (double) on a mutable builder: generic path, fresh
        // index (the debug_assert premise in the helper runs here too).
        let acc2 = Value::heap(
            vm.heap
                .alloc(HeapObj::Str(crate::heap::JsStr::new("n=".into()))),
        );
        let r = jit_concat_chain_fast(vm_ptr, acc2.bits(), Value::num(3.5).bits(), 0);
        assert_ne!(r, acc2.bits(), "exotic leaf must take the generic path");
        assert_eq!(vm.display(Value::from_bits(r)), "n=3.5");
        assert_eq!(
            vm.display(acc2),
            "n=",
            "builder untouched by the generic path"
        );

        // Capacity hint: content-preserving re-seat, then in-place appends.
        let acc3 = Value::heap(
            vm.heap
                .alloc(HeapObj::Str(crate::heap::JsStr::new("ts".into()))),
        );
        let r = jit_concat_chain_fast(vm_ptr, acc3.bits(), Value::int(7).bits(), 256);
        assert_eq!(r, acc3.bits());
        assert_eq!(vm.display(acc3), "ts7");

        // LAST-link hint: the trim stays on the in-place arm, preserves
        // content, and allocates nothing on the VM heap (the same-bits
        // refetch-elision premise covers it too). Exercised on an ASCII
        // builder and on a lone-surrogate one, where the reconstruct has to
        // recover `units`/`wellformed` from the bytes.
        let last = crate::codegen::CHAIN_HINT_LAST as u64 | 256;
        let len0 = vm.heap.len();
        let r = jit_concat_chain_fast(vm_ptr, acc3.bits(), Value::int(8).bits(), last);
        assert_eq!(r, acc3.bits(), "the last-link trim must stay in place");
        assert_eq!(vm.heap.len(), len0, "the trim allocated on the VM heap");
        assert_eq!(vm.display(acc3), "ts78");
        let acc4 = Value::heap(
            vm.heap
                .alloc(HeapObj::Str(crate::heap::JsStr::from_code_point(0xD83D))),
        );
        let r = jit_concat_chain_fast(vm_ptr, acc4.bits(), Value::int(1).bits(), last);
        assert_eq!(r, acc4.bits());
        match vm.heap.get(acc4.heap_index()) {
            HeapObj::Str(t) => {
                assert_eq!(t.units(), 2, "lone surrogate + '1' is two units");
                assert!(!t.is_wellformed(), "a lone surrogate stays ill-formed");
                assert!(!t.is_ascii());
            }
            other => panic!("trimmed builder degenerated to {other:?}"),
        }

        // Non-ASCII + WTF-8 seam: a lone high surrogate builder and a lone
        // low surrogate leaf canonicalize into ONE astral pair, exact units.
        let hi = Value::heap(
            vm.heap
                .alloc(HeapObj::Str(crate::heap::JsStr::from_code_point(0xD83D))),
        );
        let lo = Value::heap(
            vm.heap
                .alloc(HeapObj::Str(crate::heap::JsStr::from_code_point(0xDE00))),
        );
        let len0 = vm.heap.len();
        let r = jit_concat_chain_fast(vm_ptr, hi.bits(), lo.bits(), 0);
        assert_eq!(r, hi.bits());
        assert_eq!(vm.heap.len(), len0);
        match vm.heap.get(hi.heap_index()) {
            HeapObj::Str(s) => {
                assert_eq!(s.units(), 2, "astral pair is two UTF-16 units");
                assert!(s.is_wellformed(), "seam must canonicalize");
                assert_eq!(s.as_bytes(), "\u{1F600}".as_bytes());
            }
            other => panic!("builder degenerated to {other:?}"),
        }
        let snowman = Value::heap(
            vm.heap
                .alloc(HeapObj::Str(crate::heap::JsStr::new("é☃".into()))),
        );
        let r = jit_concat_chain_fast(vm_ptr, hi.bits(), snowman.bits(), 0);
        assert_eq!(r, hi.bits());
        assert_eq!(vm.display(hi), "\u{1F600}é☃");

        // Non-heap accumulator numeric coincidence: the generic tail CAN
        // legitimately return the accumulator's own (non-heap) bits — the
        // reason the emitted elision also requires the heap tag.
        let r = jit_concat_chain_fast(vm_ptr, Value::int(5).bits(), Value::int(0).bits(), 0);
        assert_eq!(r, Value::int(5).bits());
        assert!(!Value::from_bits(r).is_heap());
    }

    /// Child half of the engagement census: runs the gen shape hot and
    /// prints the fast-helper counters (latched on by the parent's
    /// `ZIPP_ICSTATS=1`; prints zeros when run standalone).
    #[test]
    fn chain_fast_gen_child() {
        let out = crate::run(GEN_SRC).expect("gen source compiles");
        assert!(out.error.is_none(), "gen child error: {:?}", out.error);
        let (fi, fs, sa, sh, fb, rs, tr) = chainstats::dump();
        println!(
            "CHAINSTATS fast_int={fi} fast_str={fs} suffix_attempt={sa} suffix_hit={sh} fallback={fb} reseat={rs} trim={tr}"
        );
    }

    /// Engagement census: the compiled chain arms must actually route links
    /// through `jit_concat_chain_fast`'s in-place arms on the gen shape
    /// (~3 int + ~8 str links/line x 30k lines, minus interpreter warmup).
    #[test]
    fn chain_fast_engages_on_gen_shape() {
        if !crate::native_tier_on() {
            return;
        }
        let exe = std::env::current_exe().expect("test exe path");
        let out = std::process::Command::new(&exe)
            .arg("chain_fast_gen_child")
            .arg("--nocapture")
            .env("ZIPP_ICSTATS", "1")
            // B212: the const+int memo legitimately serves the gen shape's
            // chain HEADS (a frozen head takes the generic tail, so reseat
            // never fires for it — the memoized world is priced separately
            // and won). This census pins the reseat/trim mechanism itself,
            // which every non-memoized head still uses — so the child runs
            // the memo latched off.
            .env("ZIPP_NO_CONCAT_MEMO", "1")
            .output()
            .expect("spawn the test binary");
        assert!(
            out.status.success(),
            "census child failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let line = stdout
            .lines()
            .find(|l| l.trim_start().starts_with("CHAINSTATS"))
            .unwrap_or_else(|| panic!("no CHAINSTATS line in:\n{stdout}"));
        let field = |k: &str| -> u64 {
            line.split_whitespace()
                .find_map(|p| p.strip_prefix(k))
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| panic!("bad CHAINSTATS field {k} in: {line}"))
        };
        let (fi, fs, rs) = (field("fast_int="), field("fast_str="), field("reseat="));
        let tr = field("trim=");
        assert!(
            fi > 50_000,
            "int-leaf fast arm barely engaged: fast_int={fi}\n{line}"
        );
        assert!(
            fs > 100_000,
            "str-leaf fast arm barely engaged: fast_str={fs}\n{line}"
        );
        assert!(
            rs > 10_000,
            "first-link capacity hint barely engaged: reseat={rs}\n{line}"
        );
        // Every re-seated chain must also reach its LAST link and give the
        // slack back — a reseat count far above the trim count is the
        // permanent-over-allocation regression (measured at +194 MB of
        // retained RSS on the 26-leaf shape when the trim was missing).
        assert!(
            tr > 10_000,
            "last-link trim barely engaged: trim={tr}\n{line}"
        );
        assert!(
            tr * 2 > rs,
            "most re-seated chains never trimmed: reseat={rs} trim={tr}\n{line}"
        );
    }

    /// Child half of B253's emitted-lane pin. The parent supplies IC stats and
    /// optionally the kill switch in a fresh process so both latches are exact.
    #[test]
    fn chain_suffix_memo_child() {
        let out = crate::run(SUFFIX_SRC).expect("suffix source compiles");
        assert!(out.error.is_none(), "suffix child error: {:?}", out.error);
        let (fi, fs, sa, sh, fb, rs, tr) = chainstats::dump();
        println!(
            "CHAINSTATS fast_int={fi} fast_str={fs} suffix_attempt={sa} suffix_hit={sh} fallback={fb} reseat={rs} trim={tr}"
        );
    }

    fn suffix_child_counts(disabled: bool) -> (u64, u64, u64, u64) {
        let exe = std::env::current_exe().expect("test exe path");
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("chain_suffix_memo_child")
            .arg("--nocapture")
            .env("ZIPP_ICSTATS", "1");
        if disabled {
            cmd.env("ZIPP_NO_CONCAT_SUFFIX_MEMO", "1");
        } else {
            cmd.env_remove("ZIPP_NO_CONCAT_SUFFIX_MEMO");
        }
        let out = cmd.output().expect("spawn suffix census child");
        assert!(
            out.status.success(),
            "suffix census child failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let line = stdout
            .lines()
            .find(|line| line.trim_start().starts_with("CHAINSTATS"))
            .unwrap_or_else(|| panic!("no CHAINSTATS line in:\n{stdout}"));
        let field = |name: &str| {
            line.split_whitespace()
                .find_map(|part| part.strip_prefix(name))
                .and_then(|n| n.parse().ok())
                .unwrap_or_else(|| panic!("bad {name} field in: {line}"))
        };
        (
            field("suffix_attempt="),
            field("suffix_hit="),
            field("fast_int="),
            field("fallback="),
        )
    }

    #[test]
    fn chain_suffix_memo_emits_and_switch_removes_it() {
        if !crate::native_tier_on() {
            return;
        }
        let (enabled_attempts, enabled_hits, _, _) = suffix_child_counts(false);
        let (disabled_attempts, disabled_hits, disabled_fast_int, disabled_fallback) =
            suffix_child_counts(true);
        assert!(
            enabled_attempts > 10_000,
            "emitted suffix helper barely engaged: suffix_attempt={enabled_attempts}"
        );
        assert!(
            enabled_hits > 10_000,
            "suffix memo barely hit: suffix_hit={enabled_hits}"
        );
        assert!(
            disabled_fast_int > 10_000 && disabled_fallback > 10_000,
            "kill-switch child did not engage the legacy chain helper: \
             fast_int={disabled_fast_int} fallback={disabled_fallback}"
        );
        assert_eq!(disabled_attempts, 0, "kill switch left the helper routed");
        assert_eq!(disabled_hits, 0, "kill switch left suffix hits");
    }

    /// Evidence harness for the real bench row; not part of the suite.
    /// `ZIPP_ICSTATS=1 cargo test --release -p zipp-vm --lib chain_fast_row_counters -- --ignored --nocapture`
    #[test]
    #[ignore = "evidence harness: run explicitly with ZIPP_ICSTATS=1"]
    fn chain_fast_row_counters() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../bench/real/regex-log-scan.js"
        );
        let src = std::fs::read_to_string(path).expect("bench row readable");
        let out = crate::run(&src).expect("row compiles");
        assert!(out.error.is_none(), "row error: {:?}", out.error);
        let (fi, fs, sa, sh, fb, rs, tr) = chainstats::dump();
        println!(
            "CHAINSTATS row fast_int={fi} fast_str={fs} suffix_attempt={sa} suffix_hit={sh} fallback={fb} reseat={rs} trim={tr}"
        );
    }
}

#[cfg(test)]
mod sym_add_chain_tests {
    /// `this[SYM] = v` in a class constructor is an append the interpreter
    /// remembers for the class, the shape and the symbol
    /// (`Vm::sym_add_memo`). What it remembers holds while no object past
    /// the classes (`Object.prototype`, or an ordinary object put under the
    /// base class) gains a setter or a read-only property of that symbol.
    /// Where chain objects are stamped that is one compare of the chain
    /// epoch; a build with no JIT, or the safe-sandbox build, has no stamps,
    /// its epoch never moves, and the entry went on appending. Node 24's
    /// answers.
    #[test]
    fn a_symbol_append_sees_what_objects_past_the_classes_gain_later() {
        const SRC: &str = r##"
const SA = Symbol('sa'), SB = Symbol('sb');
const keysOf = o => Reflect.ownKeys(o).map(k => typeof k === 'symbol' ? '@' + k.description : k).join(',');
const round = (C, n) => { let o = null, threw = 0; for (let i = 0; i < n; i++) { try { o = new C(i); } catch (e) { threw++; } } return (o ? keysOf(o) : 'none') + '/' + threw; };
// One object past the classes: Object.prototype.
{
  class A0 {}
  class A1 extends A0 { constructor(i) { super(); this[SA] = i; this[SB] = i + 1; } }
  let hits = 0; const got = [round(A1, 40)];
  Object.defineProperty(Object.prototype, SA, { set(v) { hits++; }, configurable: true });
  got.push(round(A1, 40));
  delete Object.prototype[SA];
  got.push(round(A1, 40));
  Object.defineProperty(Object.prototype, SB, { value: 1, writable: false, configurable: true });
  got.push(round(A1, 40));
  delete Object.prototype[SB];
  got.push(round(A1, 40));
  console.log('object prototype:', hits, got.join(' '));
}
// Two: an ordinary object under the classes, then Object.prototype.
{
  class B0 {}
  class B1 extends B0 { constructor(i) { super(); this[SA] = i; this[SB] = i + 1; } }
  const mid = { marker: 1 };
  Object.setPrototypeOf(B0.prototype, mid);
  let hits = 0; const got = [round(B1, 40)];
  Object.defineProperty(mid, SB, { set(v) { hits++; }, configurable: true });
  got.push(round(B1, 40));
  delete mid[SB];
  got.push(round(B1, 40));
  Object.defineProperty(Object.prototype, SA, { set(v) { hits += 100; }, configurable: true });
  got.push(round(B1, 40));
  delete Object.prototype[SA];
  got.push(round(B1, 40));
  const withSetter = Object.create(null, { [SA]: { set(v) { hits += 10000; }, configurable: true } });
  Object.setPrototypeOf(mid, withSetter);
  got.push(round(B1, 40));
  Object.setPrototypeOf(mid, Object.prototype);
  got.push(round(B1, 40));
  console.log('one object under:', hits, got.join(' '));
}
// Four: more than an entry keeps where the chain is not stamped.
{
  class C0 {}
  class C1 extends C0 { constructor(i) { super(); this[SA] = i; this[SB] = i + 1; } }
  const m3 = { c: 3 }, m2 = Object.create(m3), m1 = Object.create(m2);
  Object.setPrototypeOf(C0.prototype, m1);
  let hits = 0; const got = [round(C1, 40)];
  Object.defineProperty(m3, SA, { set(v) { hits++; }, configurable: true });
  got.push(round(C1, 40));
  delete m3[SA];
  got.push(round(C1, 40));
  Object.defineProperty(m2, SB, { value: 0, writable: false, configurable: true });
  got.push(round(C1, 40));
  delete m2[SB];
  Object.defineProperty(Object.prototype, SB, { set(v) { hits += 100; }, configurable: true });
  got.push(round(C1, 40));
  delete Object.prototype[SB];
  got.push(round(C1, 40));
  console.log('three objects under:', hits, got.join(' '));
}
// The class's own chain, for comparison: this was right.
{
  class D0 {}
  class D1 extends D0 { constructor(i) { super(); this[SA] = i; this[SB] = i + 1; } }
  let hits = 0; const got = [round(D1, 40)];
  Object.defineProperty(D0.prototype, SA, { set(v) { hits++; }, configurable: true });
  got.push(round(D1, 40));
  delete D0.prototype[SA];
  got.push(round(D1, 40));
  console.log('class prototype:', hits, got.join(' '));
}
"##;
        let want: &[&str] = &[
            r##"object prototype: 40 @sa,@sb/0 @sb/0 @sa,@sb/0 none/40 @sa,@sb/0"##,
            r##"one object under: 404040 @sa,@sb/0 @sa/0 @sa,@sb/0 @sb/0 @sa,@sb/0 @sb/0 @sa,@sb/0"##,
            r##"three objects under: 4040 @sa,@sb/0 @sb/0 @sa,@sb/0 none/40 @sa/0 @sa,@sb/0"##,
            r##"class prototype: 40 @sa,@sb/0 @sb/0 @sa,@sb/0"##,
        ];
        let out = crate::run(SRC).expect("the script compiles");
        assert!(out.error.is_none(), "unexpected throw: {:?}", out.error);
        assert_eq!(out.output, want);
    }
}
