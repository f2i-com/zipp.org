//! First-class dynamic plugin host inside `zipp-vm`.
//!
//! Exposes the live [`Vm`] and ZIPP's shared register bytecode (`ZBC`) through
//! the stable C-ABI [`ZippHostVtable`], allowing external `.dll`/`.so`/`.dylib`
//! language and runtime plugins to:
//! - compile guest languages straight into ZIPP's shared register bytecode
//! - execute directly on the core VM + native x86-64/ARM64 JIT with zero VM duplication
//! - register dynamic native functions (`PLUGIN_NATIVE_BASE..`) callable from bytecode
//! - attach per-VM plugin state with automatic drop cleanup
//! - construct/read/mutate JS values, arrays, objects, strings, globals, and JSON.

#![allow(unused_imports)]

use super::*;
use crate::heap::{HeapObj, JsStr, ObjMap, PropAttr};
use crate::value::Value;
use std::ffi::c_void;
use zipp_plugin_api::abi::{
    ZippGcTraceFn, ZippHostVtable, ZippHostWithFeatures, ZippNativeDecl, ZippNativeFn, ZippOwnedBuf, ZippStatus, ZippVal,
    ZIPP_PLUGIN_ABI_VERSION, ZIPP_VAL_UNDEFINED,
};

/// Starting native function ID for dynamically registered plugin natives.
/// Strictly above all built-in JS native IDs (max ~2307).
pub(crate) const PLUGIN_NATIVE_BASE: u16 = 0x8000;

/// One dynamically registered plugin native function on a [`Vm`].
pub(crate) struct PluginNativeEntry {
    pub(crate) name: String,
    pub(crate) arity: u8,
    pub(crate) func: ZippNativeFn,
    pub(crate) user_data: *mut c_void,
}

/// Opaque per-VM state owned by a plugin, dropped automatically when the VM drops
/// and optionally traced by every minor & major GC mark pass.
pub(crate) struct PluginStateEntry {
    pub(crate) ptr: *mut c_void,
    pub(crate) drop_fn: Option<extern "C" fn(*mut c_void)>,
    pub(crate) trace_fn: Option<ZippGcTraceFn>,
}

impl Drop for PluginStateEntry {
    fn drop(&mut self) {
        if let Some(f) = self.drop_fn.take() {
            if !self.ptr.is_null() {
                f(self.ptr);
            }
        }
        self.ptr = std::ptr::null_mut();
    }
}

/// The original ABI v2 table, usable by callers that only need the base functions.
pub fn host_vtable() -> &'static ZippHostVtable {
    &HOST_PREFIX
}

/// Pass this pointer to plugins. Derive it from the whole allocation so a
/// plugin can access the optional tail after checking the advertised size.
pub fn host_vtable_ptr() -> *const ZippHostVtable {
    std::ptr::addr_of!(HOST_VTABLE).cast()
}

type AutoAttachFn = extern "C" fn(*const ZippHostVtable, *mut c_void) -> i32;

static AUTO_GPU_ATTACH: std::sync::atomic::AtomicPtr<c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// Register (or clear) an accelerator plugin's `attach_vm` hook to be invoked
/// automatically on `run_zbc_program` VMs whose program includes the native GPU
/// bridge (`__zipp_ngpu_up`). Zero cost for JS and non-GPU runs.
pub fn set_auto_gpu_attach(f: Option<AutoAttachFn>) {
    let ptr = match f {
        Some(cb) => cb as *mut c_void,
        None => std::ptr::null_mut(),
    };
    AUTO_GPU_ATTACH.store(ptr, std::sync::atomic::Ordering::Release);
}

/// Finds an accelerator plugin's `attach_vm` hook, or `None` without one.
pub type GpuAttachLoader = Box<dyn FnOnce() -> Option<AutoAttachFn> + Send>;

static LAZY_GPU_ATTACH: std::sync::Mutex<Option<GpuAttachLoader>> = std::sync::Mutex::new(None);

/// Like [`set_auto_gpu_attach`], for an accelerator that is only looked for
/// when a program first calls the native GPU bridge: most never do, and the
/// plugin is large. `None` disarms it.
pub fn set_lazy_gpu_attach(load: Option<GpuAttachLoader>) {
    *LAZY_GPU_ATTACH.lock().unwrap_or_else(|e| e.into_inner()) = load;
}

/// `__zippHostCall` until the accelerator is there: loads and attaches it,
/// which registers its own native of that name, and passes the call on.
extern "C" fn lazy_gpu_call(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    _user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    let load = LAZY_GPU_ATTACH.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(attach) = load.and_then(|load| load()) {
        // A later program of this process attaches it as it starts.
        set_auto_gpu_attach(Some(attach));
        let _ = attach(host, vm);
    }
    let stub = lazy_gpu_call as ZippNativeFn as usize;
    let attached = unsafe { vm_mut(vm) }
        .plugin_natives
        .iter()
        .rev()
        .find(|e| e.name == crate::vm::native::HOST_CALL_NAME && e.func as usize != stub)
        .map(|e| (e.func, e.user_data));
    match attached {
        Some((func, user_data)) => func(host, vm, user_data, argc, argv, out_ret),
        None => {
            unsafe { vm_mut(vm) }.plugin_last_error = Some("Error: no GPU host is attached".into());
            ZippStatus::RuntimeError as i32
        }
    }
}

static LEAVE_HEAP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// For a command that runs one program and exits: the next program run
/// through the plugin host leaves its heap to the process's exit, which
/// reclaims it in one step (see [`crate::run_then_exit`]). Its plugin state
/// is destroyed all the same, and a program after it is dropped as usual.
pub fn leave_next_heap() {
    LEAVE_HEAP.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// What the language runtime's function `name` says the program ends with.
fn exit_value(vm: &mut Vm, name: &str) -> Option<Value> {
    let f = vm.global_by_name(name).filter(|f| f.is_heap())?;
    vm.call_value(f, Value::UNDEFINED, &[]).ok()
}

/// A number as the byte a process's exit status is.
fn as_exit_code(v: Value) -> Option<u8> {
    v.is_number().then(|| {
        let n = if v.is_int() { (v.bits() as u32 as i32) as i64 } else { f64::from_bits(v.bits()) as i64 };
        (n & 0xff) as u8
    })
}

fn exit_code(vm: &mut Vm, name: &str) -> Option<u8> {
    exit_value(vm, name).and_then(as_exit_code)
}

impl<'p> Vm<'p> {
    /// Register a dynamic plugin native function on this VM.
    /// If the VM has already booted globals, immediately binds it into the
    /// matching global slot (if present) and onto `globalThis`.
    pub(crate) fn register_plugin_native(
        &mut self,
        name: &str,
        arity: u8,
        func: ZippNativeFn,
        user_data: *mut c_void,
    ) -> Result<u16, String> {
        let idx = self.plugin_natives.len();
        if idx >= 32_000 {
            return Err("too many plugin natives registered on VM".into());
        }
        let id = PLUGIN_NATIVE_BASE + idx as u16;
        self.plugin_natives.push(PluginNativeEntry {
            name: name.to_owned(),
            arity,
            func,
            user_data,
        });
        if self.global_this != 0 {
            self.bind_single_plugin_native(name, id);
        }
        Ok(id)
    }

    /// Bind all pre-registered plugin natives into global slots after `setup_globals`.
    pub(crate) fn bind_registered_plugin_natives(&mut self) {
        let count = self.plugin_natives.len();
        for i in 0..count {
            let name = self.plugin_natives[i].name.clone();
            let id = PLUGIN_NATIVE_BASE + i as u16;
            self.bind_single_plugin_native(&name, id);
        }
    }

    fn bind_single_plugin_native(&mut self, name: &str, id: u16) {
        let h = self.heap.alloc(HeapObj::Native(id));
        let val = Value::heap(h);
        if let Some(slot) = self
            .program
            .global_names
            .iter()
            .position(|n| n == name)
            .filter(|&slot| slot < self.globals.len())
        {
            self.globals[slot] = val;
            self.bump_global_gen(slot as u32);
        }
        if self.global_this != 0 {
            self.heap.write_barrier_val(self.global_this, val);
            if let HeapObj::Object(m) = self.heap.get_mut(self.global_this) {
                m.set(name, val);
            }
            self.heap.bump_version(self.global_this);
        }
    }

    /// Invoke a dynamically registered plugin native function (`id >= PLUGIN_NATIVE_BASE`).
    pub(crate) fn call_plugin_native(
        &mut self,
        id: u16,
        args: &[Value],
    ) -> Result<Value, Thrown> {
        let idx = (id - PLUGIN_NATIVE_BASE) as usize;
        let Some(entry) = self.plugin_natives.get(idx) else {
            return Err(Thrown::from_static("InternalError: unknown plugin native"));
        };
        let func = entry.func;
        let user_data = entry.user_data;

        self.plugin_last_error = None;
        let mut stack_args = [ZIPP_VAL_UNDEFINED; 16];
        let mut heap_args: Vec<ZippVal> = Vec::new();
        let argv_ptr = if args.len() <= stack_args.len() {
            for (i, &v) in args.iter().enumerate() {
                stack_args[i] = v.bits();
            }
            stack_args.as_ptr()
        } else {
            heap_args.reserve(args.len());
            for &v in args {
                heap_args.push(v.bits());
            }
            heap_args.as_ptr()
        };

        let mut out_ret: ZippVal = ZIPP_VAL_UNDEFINED;
        let vm_ptr = self as *mut Vm<'p> as *mut c_void;
        let status = func(
            host_vtable_ptr(),
            vm_ptr,
            user_data,
            args.len() as u32,
            argv_ptr,
            &mut out_ret,
        );
        if status != ZippStatus::Ok as i32 {
            let msg = self
                .plugin_last_error
                .take()
                .unwrap_or_else(|| "Error: plugin native failed".to_owned());
            return Err(Thrown(msg));
        }
        Ok(Value::from_bits(out_ret))
    }

    /// Look up the name/arity of a plugin native (used by `Function.prototype.name`/`length`).
    pub(crate) fn plugin_native_meta(&self, id: u16) -> Option<(&str, u8)> {
        let idx = id.checked_sub(PLUGIN_NATIVE_BASE)? as usize;
        self.plugin_natives
            .get(idx)
            .map(|e| (e.name.as_str(), e.arity))
    }
}

// ---- C-ABI vtable callback implementations ----

#[inline]
unsafe fn vm_mut<'a>(vm: *mut c_void) -> &'a mut Vm<'static> {
    unsafe { &mut *(vm as *mut Vm<'static>) }
}

extern "C" fn host_vm_alloc_str(vm: *mut c_void, ptr: *const u8, len: usize) -> ZippVal {
    let vm = unsafe { vm_mut(vm) };
    let bytes = if ptr.is_null() || len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    };
    let s = String::from_utf8_lossy(bytes).into_owned();
    vm.alloc_str(s).bits()
}

extern "C" fn host_vm_alloc_latin1(vm: *mut c_void, ptr: *const u8, len: usize) -> ZippVal {
    let vm = unsafe { vm_mut(vm) };
    let bytes = if ptr.is_null() || len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    };
    let s = if bytes.is_ascii() {
        // SAFETY: verified ASCII.
        unsafe { String::from_utf8_unchecked(bytes.to_vec()) }
    } else {
        let mut out = String::with_capacity(bytes.len() + bytes.len() / 2);
        for &b in bytes {
            out.push(char::from(b));
        }
        out
    };
    vm.alloc_str(s).bits()
}

extern "C" fn host_vm_str_to_utf8(
    vm: *mut c_void,
    val: ZippVal,
    out_buf: *mut ZippOwnedBuf,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let v = Value::from_bits(val);
    if !v.is_heap() {
        return ZippStatus::InvalidArg as i32;
    }
    let idx = v.heap_index();
    let s = match vm.heap.get(idx) {
        HeapObj::Str(js) => js.to_lossy_string(),
        HeapObj::Cons { .. } => {
            vm.heap.flatten(idx);
            match vm.heap.get(idx) {
                HeapObj::Str(js) => js.to_lossy_string(),
                _ => return ZippStatus::InvalidArg as i32,
            }
        }
        _ => return ZippStatus::InvalidArg as i32,
    };
    if !out_buf.is_null() {
        unsafe { *out_buf = ZippOwnedBuf::from_string(s) };
    }
    ZippStatus::Ok as i32
}

extern "C" fn host_vm_str_to_latin1(
    vm: *mut c_void,
    val: ZippVal,
    out_buf: *mut ZippOwnedBuf,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let v = Value::from_bits(val);
    let s = match vm.to_js_string(v) {
        Ok(s) => s,
        Err(e) => {
            vm.plugin_last_error = Some(e.0);
            return ZippStatus::RuntimeError as i32;
        }
    };
    let bytes: Vec<u8> = if s.is_ascii() {
        s.into_bytes()
    } else {
        s.chars().map(|c| (c as u32 & 0xFF) as u8).collect()
    };
    if !out_buf.is_null() {
        unsafe { *out_buf = ZippOwnedBuf::from_vec(bytes) };
    }
    ZippStatus::Ok as i32
}

extern "C" fn host_vm_to_string(
    vm: *mut c_void,
    val: ZippVal,
    out_buf: *mut ZippOwnedBuf,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let v = Value::from_bits(val);
    match vm.to_js_string(v) {
        Ok(s) => {
            if !out_buf.is_null() {
                unsafe { *out_buf = ZippOwnedBuf::from_string(s) };
            }
            ZippStatus::Ok as i32
        }
        Err(e) => {
            vm.plugin_last_error = Some(e.0);
            ZippStatus::RuntimeError as i32
        }
    }
}

extern "C" fn host_vm_to_number(vm: *mut c_void, val: ZippVal, out_num: *mut f64) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let v = Value::from_bits(val);
    match vm.to_number_coerce(v) {
        Ok(n) => {
            if !out_num.is_null() {
                unsafe { *out_num = n };
            }
            ZippStatus::Ok as i32
        }
        Err(e) => {
            vm.plugin_last_error = Some(e.0);
            ZippStatus::RuntimeError as i32
        }
    }
}

extern "C" fn host_vm_truthy(vm: *mut c_void, val: ZippVal) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    if vm.truthy(Value::from_bits(val)) {
        1
    } else {
        0
    }
}

extern "C" fn host_vm_alloc_bigint_i64(vm: *mut c_void, n: i64) -> ZippVal {
    let vm = unsafe { vm_mut(vm) };
    vm.make_bigint(n as i128).bits()
}

extern "C" fn host_vm_alloc_bigint_u64(vm: *mut c_void, n: u64) -> ZippVal {
    let vm = unsafe { vm_mut(vm) };
    vm.make_bigint(n as i128).bits()
}

extern "C" fn host_vm_alloc_array(
    vm: *mut c_void,
    vals: *const ZippVal,
    len: usize,
) -> ZippVal {
    let vm = unsafe { vm_mut(vm) };
    let items = if vals.is_null() || len == 0 {
        Vec::new()
    } else {
        let slice = unsafe { std::slice::from_raw_parts(vals, len) };
        slice.iter().map(|&b| Value::from_bits(b)).collect()
    };
    vm.alloc_array_current_realm(items).bits()
}

extern "C" fn host_vm_is_array(vm: *mut c_void, val: ZippVal) -> u8 {
    let vm = unsafe { vm_mut(vm) };
    let v = Value::from_bits(val);
    if v.is_heap() && matches!(vm.heap.get(v.heap_index()), HeapObj::Array(_)) {
        1
    } else {
        0
    }
}

extern "C" fn host_vm_array_len(vm: *mut c_void, arr: ZippVal) -> i64 {
    let vm = unsafe { vm_mut(vm) };
    let v = Value::from_bits(arr);
    if !v.is_heap() {
        return -1;
    }
    match vm.heap.get(v.heap_index()) {
        HeapObj::Array(a) => a.len() as i64,
        _ => -1,
    }
}

extern "C" fn host_vm_array_get(
    vm: *mut c_void,
    arr: ZippVal,
    idx: usize,
    out_val: *mut ZippVal,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let v = Value::from_bits(arr);
    if !v.is_heap() {
        return ZippStatus::InvalidArg as i32;
    }
    let val = match vm.heap.get(v.heap_index()) {
        HeapObj::Array(a) => a
            .get(idx)
            .copied()
            .filter(|x| !x.is_hole())
            .unwrap_or(Value::UNDEFINED),
        _ => return ZippStatus::InvalidArg as i32,
    };
    if !out_val.is_null() {
        unsafe { *out_val = val.bits() };
    }
    ZippStatus::Ok as i32
}

extern "C" fn host_vm_array_set(
    vm: *mut c_void,
    arr: ZippVal,
    idx: usize,
    val: ZippVal,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let v = Value::from_bits(arr);
    if !v.is_heap() {
        return ZippStatus::InvalidArg as i32;
    }
    let hidx = v.heap_index();
    let new_v = Value::from_bits(val);
    match vm.heap.get_mut(hidx) {
        HeapObj::Array(a) => {
            if idx >= a.len() {
                a.resize(idx + 1, Value::HOLE);
            }
            a[idx] = new_v;
        }
        _ => return ZippStatus::InvalidArg as i32,
    }
    vm.heap.write_barrier_val(hidx, new_v);
    ZippStatus::Ok as i32
}

extern "C" fn host_vm_array_push(vm: *mut c_void, arr: ZippVal, val: ZippVal) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let v = Value::from_bits(arr);
    if !v.is_heap() {
        return ZippStatus::InvalidArg as i32;
    }
    let hidx = v.heap_index();
    let new_v = Value::from_bits(val);
    match vm.heap.get_mut(hidx) {
        HeapObj::Array(a) => a.push(new_v),
        _ => return ZippStatus::InvalidArg as i32,
    }
    vm.heap.write_barrier_val(hidx, new_v);
    ZippStatus::Ok as i32
}

extern "C" fn host_vm_alloc_object(vm: *mut c_void) -> ZippVal {
    let vm = unsafe { vm_mut(vm) };
    let h = vm.heap.alloc(HeapObj::Object(Box::new(ObjMap::new())));
    vm.realm_tag_new(h);
    Value::heap(h).bits()
}

extern "C" fn host_vm_get_prop(
    vm: *mut c_void,
    obj: ZippVal,
    key_ptr: *const u8,
    key_len: usize,
    out_val: *mut ZippVal,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let key = if key_ptr.is_null() || key_len == 0 {
        ""
    } else {
        std::str::from_utf8(unsafe { std::slice::from_raw_parts(key_ptr, key_len) }).unwrap_or("")
    };
    match vm.get_prop(Value::from_bits(obj), key) {
        Ok(v) => {
            if !out_val.is_null() {
                unsafe { *out_val = v.bits() };
            }
            ZippStatus::Ok as i32
        }
        Err(e) => {
            vm.plugin_last_error = Some(e.0);
            ZippStatus::RuntimeError as i32
        }
    }
}

extern "C" fn host_vm_set_prop(
    vm: *mut c_void,
    obj: ZippVal,
    key_ptr: *const u8,
    key_len: usize,
    val: ZippVal,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let key = if key_ptr.is_null() || key_len == 0 {
        ""
    } else {
        std::str::from_utf8(unsafe { std::slice::from_raw_parts(key_ptr, key_len) }).unwrap_or("")
    };
    match vm.set_prop(Value::from_bits(obj), key, Value::from_bits(val), false) {
        Ok(_) => ZippStatus::Ok as i32,
        Err(e) => {
            vm.plugin_last_error = Some(e.0);
            ZippStatus::RuntimeError as i32
        }
    }
}

extern "C" fn host_vm_has_prop(
    vm: *mut c_void,
    obj: ZippVal,
    key_ptr: *const u8,
    key_len: usize,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let key = if key_ptr.is_null() || key_len == 0 {
        ""
    } else {
        std::str::from_utf8(unsafe { std::slice::from_raw_parts(key_ptr, key_len) }).unwrap_or("")
    };
    let k = vm.alloc_str(key.to_owned());
    if vm.has_property(Value::from_bits(obj), k) {
        1
    } else {
        0
    }
}

extern "C" fn host_vm_own_keys(
    vm: *mut c_void,
    obj: ZippVal,
    out_arr: *mut ZippVal,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    match vm.object_own_property_names(Value::from_bits(obj)) {
        Ok(arr) => {
            if !out_arr.is_null() {
                unsafe { *out_arr = arr.bits() };
            }
            ZippStatus::Ok as i32
        }
        Err(e) => {
            vm.plugin_last_error = Some(e.0);
            ZippStatus::RuntimeError as i32
        }
    }
}

extern "C" fn host_vm_get_global(
    vm: *mut c_void,
    name_ptr: *const u8,
    name_len: usize,
    out_val: *mut ZippVal,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let name = if name_ptr.is_null() || name_len == 0 {
        ""
    } else {
        std::str::from_utf8(unsafe { std::slice::from_raw_parts(name_ptr, name_len) }).unwrap_or("")
    };
    let val = vm.global_by_name(name).unwrap_or(Value::UNDEFINED);
    if !out_val.is_null() {
        unsafe { *out_val = val.bits() };
    }
    ZippStatus::Ok as i32
}

extern "C" fn host_vm_set_global(
    vm: *mut c_void,
    name_ptr: *const u8,
    name_len: usize,
    val: ZippVal,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let name = if name_ptr.is_null() || name_len == 0 {
        ""
    } else {
        std::str::from_utf8(unsafe { std::slice::from_raw_parts(name_ptr, name_len) }).unwrap_or("")
    };
    let v = Value::from_bits(val);
    if let Some(slot) = vm
        .program
        .global_names
        .iter()
        .position(|n| n == name)
        .filter(|&slot| slot < vm.globals.len())
    {
        vm.globals[slot] = v;
        vm.bump_global_gen(slot as u32);
    }
    if vm.global_this != 0 {
        if let HeapObj::Object(m) = vm.heap.get_mut(vm.global_this) {
            m.set(name, v);
        }
        vm.heap.bump_version(vm.global_this);
        vm.heap.write_barrier_val(vm.global_this, v);
    }
    ZippStatus::Ok as i32
}

extern "C" fn host_vm_call(
    vm: *mut c_void,
    callee: ZippVal,
    this_val: ZippVal,
    args: *const ZippVal,
    argc: u32,
    out_val: *mut ZippVal,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let mut vals = Vec::with_capacity(argc as usize);
    if !args.is_null() && argc > 0 {
        let slice = unsafe { std::slice::from_raw_parts(args, argc as usize) };
        for &b in slice {
            vals.push(Value::from_bits(b));
        }
    }
    match vm.call_value(Value::from_bits(callee), Value::from_bits(this_val), &vals) {
        Ok(v) => {
            if !out_val.is_null() {
                unsafe { *out_val = v.bits() };
            }
            ZippStatus::Ok as i32
        }
        Err(e) => {
            vm.plugin_last_error = Some(e.0);
            ZippStatus::RuntimeError as i32
        }
    }
}

extern "C" fn host_vm_register_native(
    vm: *mut c_void,
    name_ptr: *const u8,
    name_len: usize,
    arity: u8,
    func: ZippNativeFn,
    user_data: *mut c_void,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let name = if name_ptr.is_null() || name_len == 0 {
        ""
    } else {
        std::str::from_utf8(unsafe { std::slice::from_raw_parts(name_ptr, name_len) }).unwrap_or("")
    };
    match vm.register_plugin_native(name, arity, func, user_data) {
        Ok(_) => ZippStatus::Ok as i32,
        Err(e) => {
            vm.plugin_last_error = Some(e);
            ZippStatus::InternalError as i32
        }
    }
}

extern "C" fn host_vm_throw_error(vm: *mut c_void, msg_ptr: *const u8, msg_len: usize) {
    let vm = unsafe { vm_mut(vm) };
    let msg = if msg_ptr.is_null() || msg_len == 0 {
        "Error".to_owned()
    } else {
        String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(msg_ptr, msg_len) })
            .into_owned()
    };
    vm.plugin_last_error = Some(msg);
}

extern "C" fn host_compile_js_to_zbc(
    src_ptr: *const u8,
    src_len: usize,
    is_module: u8,
    out_zbc: *mut ZippOwnedBuf,
    out_err: *mut ZippOwnedBuf,
) -> i32 {
    #[cfg(not(any(
        feature = "zbc-codec",
        not(any(target_arch = "wasm32", feature = "wasm-lite"))
    )))]
    {
        let _ = (src_ptr, src_len, is_module, out_zbc);
        if !out_err.is_null() {
            unsafe { *out_err = ZippOwnedBuf::from_string("ZBC codec disabled in wasm-lite".into()) };
        }
        return ZippStatus::NotSupported as i32;
    }
    #[cfg(any(
        feature = "zbc-codec",
        not(any(target_arch = "wasm32", feature = "wasm-lite"))
    ))]
    {
        let src = if src_ptr.is_null() || src_len == 0 {
            ""
        } else {
            match std::str::from_utf8(unsafe { std::slice::from_raw_parts(src_ptr, src_len) }) {
                Ok(s) => s,
                Err(e) => {
                    if !out_err.is_null() {
                        unsafe { *out_err = ZippOwnedBuf::from_string(format!("UTF-8 error: {e}")) };
                    }
                    return ZippStatus::CompileError as i32;
                }
            }
        };
        match crate::compile_only(src, is_module != 0) {
            Ok(prog) => match crate::bytecode_codec::encode(&prog, None) {
                Some(bytes) => {
                    if !out_zbc.is_null() {
                        unsafe { *out_zbc = ZippOwnedBuf::from_vec(bytes) };
                    }
                    ZippStatus::Ok as i32
                }
                None => {
                    if !out_err.is_null() {
                        unsafe {
                            *out_err = ZippOwnedBuf::from_string("ZBC encode failed".into())
                        };
                    }
                    ZippStatus::CompileError as i32
                }
            },
            Err(e) => {
                if !out_err.is_null() {
                    unsafe { *out_err = ZippOwnedBuf::from_string(e) };
                }
                ZippStatus::CompileError as i32
            }
        }
    }
}

extern "C" fn host_run_zbc_program(
    zbc_ptr: *const u8,
    zbc_len: usize,
    natives: *const ZippNativeDecl,
    natives_len: usize,
    stream_stdout: u8,
    out_stdout: *mut ZippOwnedBuf,
    out_err: *mut ZippOwnedBuf,
) -> i32 {
    #[cfg(not(any(
        feature = "zbc-codec",
        not(any(target_arch = "wasm32", feature = "wasm-lite"))
    )))]
    {
        let _ = (zbc_ptr, zbc_len, natives, natives_len, stream_stdout, out_stdout);
        if !out_err.is_null() {
            unsafe { *out_err = ZippOwnedBuf::from_string("ZBC codec disabled in wasm-lite".into()) };
        }
        return ZippStatus::NotSupported as i32;
    }
    #[cfg(any(
        feature = "zbc-codec",
        not(any(target_arch = "wasm32", feature = "wasm-lite"))
    ))]
    {
        let bytes = if zbc_ptr.is_null() || zbc_len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(zbc_ptr, zbc_len) }
        };
        let program = match crate::bytecode_codec::decode(bytes, None) {
            Ok(p) => p,
            Err(e) => {
                if !out_err.is_null() {
                    unsafe { *out_err = ZippOwnedBuf::from_string(format!("ZBC decode error: {e}")) };
                }
                return ZippStatus::CompileError as i32;
            }
        };
        if let Err(e) = zipp_bytecode::validate::validate_program(&program) {
            if !out_err.is_null() {
                unsafe {
                    *out_err = ZippOwnedBuf::from_string(format!("ZBC validation error: {e}"))
                };
            }
            return ZippStatus::CompileError as i32;
        }
        // This runs one program. A module's requests are other files', which
        // only the loader links: `compile_to_js` gives it the text to.
        if !program.module_imports.is_empty()
            || !program.module_reexports.is_empty()
            || !program.module_star_reexports.is_empty()
            || !program.module_ns_reexports.is_empty()
        {
            if !out_err.is_null() {
                let text = "SyntaxError: a compiled program cannot import other modules; the host links the modules of a language that compiles to JavaScript";
                unsafe { *out_err = ZippOwnedBuf::from_string(text.into()) };
            }
            return ZippStatus::NotSupported as i32;
        }
        // Top-level await suspends the program: it ends when its body does.
        let awaits = program.functions.first().is_some_and(|main| {
            use crate::bytecode::Instr;
            main.code.iter().any(|i| matches!(i, Instr::Await { .. } | Instr::ForAwaitNext { .. }))
        });
        use std::mem::ManuallyDrop;
        let program = ManuallyDrop::new(program);
        let arena = ManuallyDrop::new(crate::vm::eval_arena::EvalArena::default());
        let mut vm = ManuallyDrop::new(Vm::new_with_arena(&program, &arena));
        vm.host_262 = false;
        if stream_stdout != 0 {
            vm.console_sink = Some(Box::new(|stream, line| {
                use std::io::Write;
                match stream {
                    ConsoleStream::Stdout => {
                        let _ = writeln!(std::io::stdout().lock(), "{line}");
                    }
                    ConsoleStream::Stderr => {
                        let _ = writeln!(std::io::stderr().lock(), "{line}");
                    }
                }
            }));
        }
        if !natives.is_null() && natives_len > 0 {
            let decls = unsafe { std::slice::from_raw_parts(natives, natives_len) };
            for d in decls {
                let name = unsafe { d.name.as_str() };
                if let Err(e) = vm.register_plugin_native(name, d.arity, d.func, d.user_data) {
                    if !out_err.is_null() {
                        unsafe { *out_err = ZippOwnedBuf::from_string(e) };
                    }
                    return ZippStatus::InternalError as i32;
                }
            }
        }
        if program.global_names.iter().any(|g| g == "__zipp_ngpu_up") {
            let gpu_attach = AUTO_GPU_ATTACH.load(std::sync::atomic::Ordering::Acquire);
            if !gpu_attach.is_null() {
                let attach_fn: AutoAttachFn = unsafe { std::mem::transmute(gpu_attach) };
                let _ = attach_fn(host_vtable_ptr(), (&mut *vm as *mut Vm) as *mut c_void);
            } else if LAZY_GPU_ATTACH.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
                let name = crate::vm::native::HOST_CALL_NAME;
                let _ = vm.register_plugin_native(name, 4, lazy_gpu_call, std::ptr::null_mut());
            }
        }
        let status = match if awaits { vm.run_module() } else { vm.run() } {
            Ok(_) => {
                if !out_stdout.is_null() {
                    let text = if stream_stdout == 0 {
                        let mut out = String::new();
                        for line in &vm.output {
                            out.push_str(line);
                            out.push('\n');
                        }
                        if !vm.plugin_raw_output.is_empty() {
                            out.push_str(&vm.plugin_raw_output);
                        }
                        out
                    } else {
                        String::new()
                    };
                    unsafe { *out_stdout = ZippOwnedBuf::from_string(text) };
                }
                // `exit(4)` ends these languages' programs without an error.
                match exit_code(&mut vm, "__zipp_php_exit_status").or_else(|| exit_code(&mut vm, "__zipp_rs_exit_status")) {
                    Some(code) if code != 0 => {
                        if !out_err.is_null() {
                            unsafe { *out_err = ZippOwnedBuf::from_string(format!("__ZIPP_EXIT_CODE__:{code}")) };
                        }
                        ZippStatus::RuntimeError as i32
                    }
                    _ => ZippStatus::Ok as i32,
                }
            }
            Err(e) => {
                let mut msg = e.0;
                if let Some(v) = exit_value(&mut vm, "__zipp_py_exit_status") {
                    if let Some(code) = as_exit_code(v) {
                        msg = format!("__ZIPP_EXIT_CODE__:{code}");
                    } else if v.is_heap() {
                        if let Ok(text) = vm.to_js_string(v) {
                            msg = format!("__ZIPP_EXIT_TEXT__:{text}");
                        }
                    }
                } else if let Some(code) = exit_code(&mut vm, "__zipp_rs_exit_status") {
                    // A panic, which the runtime has already reported.
                    msg = format!("__ZIPP_EXIT_CODE__:{code}");
                }
                if !out_err.is_null() {
                    unsafe { *out_err = ZippOwnedBuf::from_string(msg) };
                }
                ZippStatus::RuntimeError as i32
            }
        };
        // The heap's own statistics are printed as it is dropped.
        let leave = LEAVE_HEAP.swap(false, std::sync::atomic::Ordering::Relaxed) && crate::env_var_os("ZIPP_GCSTATS").is_none();
        if leave {
            vm.plugin_states.clear();
        } else {
            // SAFETY: each is dropped once, the VM before what it borrows.
            unsafe {
                ManuallyDrop::drop(&mut vm);
                ManuallyDrop::drop(&mut { arena });
                ManuallyDrop::drop(&mut { program });
            }
        }
        status
    }
}

extern "C" fn host_vm_eval_zbc_funcs(
    vm: *mut c_void,
    zbc_ptr: *const u8,
    zbc_len: usize,
    out_val: *mut ZippVal,
) -> i32 {
    #[cfg(not(any(
        feature = "zbc-codec",
        not(any(target_arch = "wasm32", feature = "wasm-lite"))
    )))]
    {
        let _ = (vm, zbc_ptr, zbc_len, out_val);
        return ZippStatus::NotSupported as i32;
    }
    #[cfg(any(
        feature = "zbc-codec",
        not(any(target_arch = "wasm32", feature = "wasm-lite"))
    ))]
    {
        let vm = unsafe { vm_mut(vm) };
        let bytes = if zbc_ptr.is_null() || zbc_len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(zbc_ptr, zbc_len) }
        };
        let protos = match crate::bytecode_codec::decode_functions(bytes) {
            Ok(p) => p,
            Err(e) => {
                vm.plugin_last_error = Some(format!("ZBC decode_functions error: {e}"));
                return ZippStatus::CompileError as i32;
            }
        };
        if protos.is_empty() {
            if !out_val.is_null() {
                unsafe { *out_val = ZIPP_VAL_UNDEFINED };
            }
            return ZippStatus::Ok as i32;
        }
        let base_id = (vm.main_func_count + vm.eval_funcs.len()) as u32;
        let count = protos.len() as u32;
        #[cfg(all(feature = "python", jit_native))]
        vm.jit.python_functions_installed(base_id as usize, &protos);
        for f in protos {
            let node = vm.eval_arena.funcs.push(vm.eval_func_tail, f);
            vm.eval_func_tail = Some(node);
            vm.note_code_stores(&node.value);
            vm.install_func(&node.value);
        }
        let top_id = base_id + count - 1;
        let fn_val = Value::heap(vm.heap.alloc(HeapObj::Func(top_id)));
        vm.realm_tag_new(fn_val.heap_index());
        if !out_val.is_null() {
            unsafe { *out_val = fn_val.bits() };
        }
        ZippStatus::Ok as i32
    }
}

extern "C" fn host_vm_eval_js(
    vm: *mut c_void,
    src_ptr: *const u8,
    src_len: usize,
    out_val: *mut ZippVal,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let src = if src_ptr.is_null() || src_len == 0 {
        ""
    } else {
        match std::str::from_utf8(unsafe { std::slice::from_raw_parts(src_ptr, src_len) }) {
            Ok(s) => s,
            Err(e) => {
                vm.plugin_last_error = Some(format!("SyntaxError: invalid UTF-8: {e}"));
                return ZippStatus::CompileError as i32;
            }
        }
    };
    match vm.do_eval(
        src,
        false,
        false,
        None,
        None,
        false,
        false,
        Value::UNDEFINED,
        None,
        true,
        None,
        Vec::new(),
        None,
        None,
        None,
        None,
    ) {
        Ok(v) => {
            if !out_val.is_null() {
                unsafe { *out_val = v.bits() };
            }
            ZippStatus::Ok as i32
        }
        Err(e) => {
            vm.plugin_last_error = Some(e.0);
            ZippStatus::RuntimeError as i32
        }
    }
}

extern "C" fn host_vm_write_stdout(_vm: *mut c_void, ptr: *const u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        use std::io::Write;
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        let _ = std::io::stdout().lock().write_all(bytes);
    }
}

extern "C" fn host_vm_write_stderr(_vm: *mut c_void, ptr: *const u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        use std::io::Write;
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        let _ = std::io::stderr().lock().write_all(bytes);
    }
}

extern "C" fn host_vm_json_parse(
    vm: *mut c_void,
    ptr: *const u8,
    len: usize,
    out_val: *mut ZippVal,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let bytes = if ptr.is_null() || len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    };
    match vm.json_parse(bytes) {
        Ok(v) => {
            if !out_val.is_null() {
                unsafe { *out_val = v.bits() };
            }
            ZippStatus::Ok as i32
        }
        Err(e) => {
            vm.plugin_last_error = Some(e.0);
            ZippStatus::RuntimeError as i32
        }
    }
}

extern "C" fn host_vm_json_stringify(
    vm: *mut c_void,
    val: ZippVal,
    out_buf: *mut ZippOwnedBuf,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    match vm.call_native(native::JSON_STRINGIFY, Value::UNDEFINED, &[Value::from_bits(val)]) {
        Ok(v) => {
            if v.is_undefined() {
                if !out_buf.is_null() {
                    unsafe { *out_buf = ZippOwnedBuf::from_string("undefined".into()) };
                }
                return ZippStatus::Ok as i32;
            }
            match vm.to_js_string(v) {
                Ok(s) => {
                    if !out_buf.is_null() {
                        unsafe { *out_buf = ZippOwnedBuf::from_string(s) };
                    }
                    ZippStatus::Ok as i32
                }
                Err(e) => {
                    vm.plugin_last_error = Some(e.0);
                    ZippStatus::RuntimeError as i32
                }
            }
        }
        Err(e) => {
            vm.plugin_last_error = Some(e.0);
            ZippStatus::RuntimeError as i32
        }
    }
}

extern "C" fn host_vm_microtask_checkpoint(vm: *mut c_void) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    vm.microtask_checkpoint(false);
    ZippStatus::Ok as i32
}

extern "C" fn host_vm_is_sandbox(_vm: *mut c_void) -> u8 {
    if cfg!(feature = "safe-sandbox") {
        1
    } else {
        0
    }
}

extern "C" fn host_vm_plugin_state_get(vm: *mut c_void, key: u64) -> *mut c_void {
    let vm = unsafe { vm_mut(vm) };
    vm.plugin_states
        .get(&key)
        .map_or(std::ptr::null_mut(), |e| e.ptr)
}

extern "C" fn host_vm_plugin_state_set(
    vm: *mut c_void,
    key: u64,
    ptr: *mut c_void,
    drop_fn: Option<extern "C" fn(*mut c_void)>,
) {
    let vm = unsafe { vm_mut(vm) };
    if ptr.is_null() {
        vm.plugin_states.remove(&key);
    } else {
        vm.plugin_states.insert(
            key,
            PluginStateEntry {
                ptr,
                drop_fn,
                trace_fn: None,
            },
        );
    }
}

extern "C" fn host_vm_plugin_state_set_rooted(
    vm: *mut c_void,
    key: u64,
    ptr: *mut c_void,
    drop_fn: Option<extern "C" fn(*mut c_void)>,
    trace_fn: Option<ZippGcTraceFn>,
) {
    let vm = unsafe { vm_mut(vm) };
    if ptr.is_null() {
        vm.plugin_states.remove(&key);
    } else {
        vm.plugin_states.insert(
            key,
            PluginStateEntry {
                ptr,
                drop_fn,
                trace_fn,
            },
        );
    }
}

extern "C" fn host_vm_root_push(vm: *mut c_void, val: ZippVal) -> u32 {
    let vm = unsafe { vm_mut(vm) };
    let prev = vm.host_result_roots.len();
    if prev >= u32::MAX as usize - 1 {
        return u32::MAX;
    }
    let v = Value::from_bits(val);
    if v.is_heap() {
        vm.host_result_roots.push(v);
    }
    prev as u32
}

extern "C" fn host_vm_root_pop(vm: *mut c_void, prev_depth: u32) {
    let vm = unsafe { vm_mut(vm) };
    let target = prev_depth as usize;
    if target < vm.host_result_roots.len() {
        vm.host_result_roots.truncate(target);
    }
}

extern "C" fn host_vm_func_count(vm: *mut c_void) -> u32 {
    let vm = unsafe { vm_mut(vm) };
    (vm.main_func_count + vm.eval_funcs.len()) as u32
}

extern "C" fn host_vm_global_slot(
    vm: *mut c_void,
    name_ptr: *const u8,
    name_len: usize,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let name = if name_ptr.is_null() || name_len == 0 {
        ""
    } else {
        std::str::from_utf8(unsafe { std::slice::from_raw_parts(name_ptr, name_len) }).unwrap_or("")
    };
    vm.program
        .global_names
        .iter()
        .position(|n| n == name)
        .map_or(-1, |idx| idx as i32)
}

extern "C" fn host_vm_write_output(vm: *mut c_void, ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    let vm = unsafe { vm_mut(vm) };
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    if vm.console_sink.is_some() {
        use std::io::Write;
        let _ = std::io::stdout().lock().write_all(bytes);
    } else {
        vm.plugin_raw_output
            .push_str(&String::from_utf8_lossy(bytes));
    }
}

extern "C" fn host_vm_typed_array_region(
    vm: *mut c_void,
    name_ptr: *const u8,
    name_len: usize,
    out_ptr: *mut usize,
    out_count: *mut usize,
    out_kind: *mut u8,
    out_err: *mut ZippOwnedBuf,
) -> i32 {
    let vm = unsafe { vm_mut(vm) };
    let name = if name_ptr.is_null() || name_len == 0 {
        ""
    } else {
        match std::str::from_utf8(unsafe { std::slice::from_raw_parts(name_ptr, name_len) }) {
            Ok(s) => s,
            Err(e) => {
                if !out_err.is_null() {
                    unsafe { *out_err = ZippOwnedBuf::from_string(format!("TypeError: {e}")) };
                }
                return ZippStatus::InvalidArg as i32;
            }
        }
    };
    match crate::embed::HostCtx::typed_array_region(vm, name) {
        Ok((ptr, count, kind)) => {
            if !out_ptr.is_null() {
                unsafe { *out_ptr = ptr };
            }
            if !out_count.is_null() {
                unsafe { *out_count = count };
            }
            if !out_kind.is_null() {
                unsafe { *out_kind = kind };
            }
            ZippStatus::Ok as i32
        }
        Err(e) => {
            if !out_err.is_null() {
                unsafe { *out_err = ZippOwnedBuf::from_string(e) };
            }
            ZippStatus::RuntimeError as i32
        }
    }
}

static HOST_VTABLE: ZippHostWithFeatures = ZippHostWithFeatures {
    base: ZippHostVtable {
        struct_size: ZippHostWithFeatures::STRUCT_SIZE,
        ..HOST_PREFIX
    },
    features: if cfg!(feature = "python") { ZippHostWithFeatures::PYTHON_OPS } else { 0 },
};

const HOST_PREFIX: ZippHostVtable = ZippHostVtable {
    abi_version: ZIPP_PLUGIN_ABI_VERSION,
    struct_size: ZippHostVtable::STRUCT_SIZE,
    vm_alloc_str: host_vm_alloc_str,
    vm_alloc_latin1: host_vm_alloc_latin1,
    vm_str_to_utf8: host_vm_str_to_utf8,
    vm_str_to_latin1: host_vm_str_to_latin1,
    vm_to_string: host_vm_to_string,
    vm_to_number: host_vm_to_number,
    vm_truthy: host_vm_truthy,
    vm_alloc_bigint_i64: host_vm_alloc_bigint_i64,
    vm_alloc_bigint_u64: host_vm_alloc_bigint_u64,
    vm_alloc_array: host_vm_alloc_array,
    vm_is_array: host_vm_is_array,
    vm_array_len: host_vm_array_len,
    vm_array_get: host_vm_array_get,
    vm_array_set: host_vm_array_set,
    vm_array_push: host_vm_array_push,
    vm_alloc_object: host_vm_alloc_object,
    vm_get_prop: host_vm_get_prop,
    vm_set_prop: host_vm_set_prop,
    vm_has_prop: host_vm_has_prop,
    vm_own_keys: host_vm_own_keys,
    vm_get_global: host_vm_get_global,
    vm_set_global: host_vm_set_global,
    vm_call: host_vm_call,
    vm_register_native: host_vm_register_native,
    vm_throw_error: host_vm_throw_error,
    compile_js_to_zbc: host_compile_js_to_zbc,
    run_zbc_program: host_run_zbc_program,
    vm_eval_zbc_funcs: host_vm_eval_zbc_funcs,
    vm_eval_js: host_vm_eval_js,
    vm_write_stdout: host_vm_write_stdout,
    vm_write_stderr: host_vm_write_stderr,
    vm_json_parse: host_vm_json_parse,
    vm_json_stringify: host_vm_json_stringify,
    vm_microtask_checkpoint: host_vm_microtask_checkpoint,
    vm_is_sandbox: host_vm_is_sandbox,
    vm_plugin_state_get: host_vm_plugin_state_get,
    vm_plugin_state_set: host_vm_plugin_state_set,
    vm_root_push: host_vm_root_push,
    vm_root_pop: host_vm_root_pop,
    vm_plugin_state_set_rooted: host_vm_plugin_state_set_rooted,
    vm_func_count: host_vm_func_count,
    vm_global_slot: host_vm_global_slot,
    vm_write_output: host_vm_write_output,
    vm_typed_array_region: host_vm_typed_array_region,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zipp_plugin_api::abi::{ZippGcMarkFn, ZippNativeDecl, ZippOwnedBuf, ZippSlice};

    #[test]
    fn host_vtable_abi_v2_header_compatible() {
        let vt = host_vtable();
        assert_eq!(vt.abi_version, ZIPP_PLUGIN_ABI_VERSION);
        assert_eq!(vt.struct_size, ZippHostVtable::STRUCT_SIZE);
        let host = host_vtable_ptr();
        assert!(unsafe { (*host).is_compatible() });
        assert_eq!(
            unsafe { ZippHostWithFeatures::supports(host, ZippHostWithFeatures::PYTHON_OPS) },
            cfg!(feature = "python")
        );
        assert!(!unsafe { ZippHostWithFeatures::supports(vt, ZippHostWithFeatures::PYTHON_OPS) });
        assert!(vt.is_compatible());
    }

    fn compile_js_for_test(src: &str) -> crate::bytecode::Program {
        let ast = crate::front::parse_auto(src).unwrap();
        crate::compile::compile_program(&ast, src).unwrap()
    }

    #[test]
    fn root_push_pop_preserves_young_object_across_gc() {
        let prog = compile_js_for_test("var anchor = 1;");
        let arena = crate::vm::eval_arena::EvalArena::default();
        let mut vm = Vm::new_with_arena(&prog, &arena);
        let vm_ptr = (&mut vm as *mut Vm) as *mut c_void;
        let vt = host_vtable();

        // Allocate an object with a property; root it via vm_root_push.
        let obj = (vt.vm_alloc_object)(vm_ptr);
        let depth = (vt.vm_root_push)(vm_ptr, obj);
        let msg = "survives-gc";
        let s = (vt.vm_alloc_str)(vm_ptr, msg.as_ptr(), msg.len());
        let key = "tag";
        assert_eq!(
            (vt.vm_set_prop)(vm_ptr, obj, key.as_ptr(), key.len(), s),
            ZippStatus::Ok as i32
        );

        // Force both minor and full major GC cycles while the handle is rooted.
        vm.collect_minor_now();
        vm.collect_major_now();

        // Verify the rooted object and its string property are still intact.
        let mut out_val: ZippVal = ZIPP_VAL_UNDEFINED;
        assert_eq!(
            (vt.vm_get_prop)(vm_ptr, obj, key.as_ptr(), key.len(), &mut out_val),
            ZippStatus::Ok as i32
        );
        let mut buf = ZippOwnedBuf::empty();
        assert_eq!(
            (vt.vm_str_to_utf8)(vm_ptr, out_val, &mut buf),
            ZippStatus::Ok as i32
        );
        assert_eq!(buf.to_string_and_free(), "survives-gc");

        (vt.vm_root_pop)(vm_ptr, depth);
        assert_eq!(vm.host_result_roots.len(), depth as usize);
    }

    struct RootedPluginBox {
        cached: ZippVal,
        drops: *const AtomicUsize,
    }

    extern "C" fn trace_rooted_box(ptr: *mut c_void, mark: ZippGcMarkFn, ctx: *mut c_void) {
        let st = unsafe { &*(ptr as *const RootedPluginBox) };
        mark(ctx, st.cached);
    }

    extern "C" fn drop_rooted_box(ptr: *mut c_void) {
        let boxed = unsafe { Box::from_raw(ptr as *mut RootedPluginBox) };
        unsafe { (*boxed.drops).fetch_add(1, Ordering::SeqCst) };
    }

    #[test]
    fn rooted_plugin_state_survives_gc_and_drops_on_vm_drop() {
        let drops = AtomicUsize::new(0);
        {
            let prog = compile_js_for_test("var g = 42;");
            let arena = crate::vm::eval_arena::EvalArena::default();
            let mut vm = Vm::new_with_arena(&prog, &arena);
            let vm_ptr = (&mut vm as *mut Vm) as *mut c_void;
            let vt = host_vtable();

            let cached = (vt.vm_alloc_object)(vm_ptr);
            let depth = (vt.vm_root_push)(vm_ptr, cached);
            let s = (vt.vm_alloc_str)(vm_ptr, b"plugin-state".as_ptr(), 12);
            assert_eq!(
                (vt.vm_set_prop)(vm_ptr, cached, b"k".as_ptr(), 1, s),
                ZippStatus::Ok as i32
            );

            let state = Box::into_raw(Box::new(RootedPluginBox {
                cached,
                drops: &drops as *const AtomicUsize,
            })) as *mut c_void;
            (vt.vm_plugin_state_set_rooted)(
                vm_ptr,
                0xABCD_1234,
                state,
                Some(drop_rooted_box),
                Some(trace_rooted_box),
            );
            // Pop temporary stack root: object is now ONLY reachable via trace_rooted_box!
            (vt.vm_root_pop)(vm_ptr, depth);

            // Trigger both minor and major GC.
            vm.collect_minor_now();
            vm.collect_major_now();

            // Verify cached object is still alive and readable.
            let got_ptr = (vt.vm_plugin_state_get)(vm_ptr, 0xABCD_1234);
            assert_eq!(got_ptr, state);
            let st_ref = unsafe { &*(got_ptr as *const RootedPluginBox) };
            let mut out_val = ZIPP_VAL_UNDEFINED;
            assert_eq!(
                (vt.vm_get_prop)(vm_ptr, st_ref.cached, b"k".as_ptr(), 1, &mut out_val),
                ZippStatus::Ok as i32
            );
            let mut buf = ZippOwnedBuf::empty();
            assert_eq!(
                (vt.vm_str_to_utf8)(vm_ptr, out_val, &mut buf),
                ZippStatus::Ok as i32
            );
            assert_eq!(buf.to_string_and_free(), "plugin-state");

            // Check vm_func_count & vm_global_slot helpers.
            assert!((vt.vm_func_count)(vm_ptr) >= 1);
            assert!((vt.vm_global_slot)(vm_ptr, b"g".as_ptr(), 1) >= 0);
            assert_eq!(
                (vt.vm_global_slot)(vm_ptr, b"does_not_exist_xyz".as_ptr(), 18),
                -1
            );
        }
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    extern "C" fn raw_write_native(
        host: *const ZippHostVtable,
        vm: *mut c_void,
        _user_data: *mut c_void,
        argc: u32,
        argv: *const ZippVal,
        out_ret: *mut ZippVal,
    ) -> i32 {
        let host = unsafe { &*host };
        if argc >= 1 {
            let v = unsafe { *argv };
            let mut buf = ZippOwnedBuf::empty();
            if (host.vm_to_string)(vm, v, &mut buf) == 0 {
                let s = buf.to_string_and_free();
                (host.vm_write_output)(vm, s.as_ptr(), s.len());
            }
        }
        unsafe { *out_ret = ZIPP_VAL_UNDEFINED };
        ZippStatus::Ok as i32
    }

    #[test]
    fn write_output_preserves_exact_bytes_in_captured_mode() {
        let vt = host_vtable();
        let src = "__raw('hello'); __raw(' world');";
        let mut zbc = ZippOwnedBuf::empty();
        let mut err = ZippOwnedBuf::empty();
        assert_eq!(
            (vt.compile_js_to_zbc)(src.as_ptr(), src.len(), 0, &mut zbc, &mut err),
            ZippStatus::Ok as i32
        );
        let zbc_bytes = zbc.to_vec_and_free();
        let decl = ZippNativeDecl {
            name: ZippSlice::from_static_str("__raw"),
            arity: 1,
            func: raw_write_native,
            user_data: std::ptr::null_mut(),
        };
        let mut out = ZippOwnedBuf::empty();
        let rc = (vt.run_zbc_program)(
            zbc_bytes.as_ptr(),
            zbc_bytes.len(),
            &decl,
            1,
            0,
            &mut out,
            &mut err,
        );
        assert_eq!(rc, ZippStatus::Ok as i32, "err={}", err.to_string_and_free());
        assert_eq!(out.to_string_and_free(), "hello world");
    }

    extern "C" fn double_f32_ta_native(
        host: *const ZippHostVtable,
        vm: *mut c_void,
        _user_data: *mut c_void,
        _argc: u32,
        _argv: *const ZippVal,
        out_ret: *mut ZippVal,
    ) -> i32 {
        let host = unsafe { &*host };
        let name = b"__test_ta";
        let mut ptr: usize = 0;
        let mut count: usize = 0;
        let mut kind: u8 = 0;
        let mut err = ZippOwnedBuf::empty();
        let rc = (host.vm_typed_array_region)(
            vm,
            name.as_ptr(),
            name.len(),
            &mut ptr,
            &mut count,
            &mut kind,
            &mut err,
        );
        if rc != ZippStatus::Ok as i32 {
            let msg = err.to_string_and_free();
            (host.vm_throw_error)(vm, msg.as_ptr(), msg.len());
            return ZippStatus::RuntimeError as i32;
        }
        assert_eq!(count, 4);
        assert_eq!(kind, 7); // Float32
        let slice = unsafe { std::slice::from_raw_parts_mut(ptr as *mut f32, count) };
        for x in slice.iter_mut() {
            *x *= 2.0;
        }
        unsafe { *out_ret = ZIPP_VAL_UNDEFINED };
        ZippStatus::Ok as i32
    }

    #[test]
    fn typed_array_region_roundtrips_f32_bytes() {
        let vt = host_vtable();
        let src = "globalThis.__test_ta = new Float32Array([1.5, 2.5, -3.0, 4.0]); __double_ta(); console.log(Array.from(__test_ta).join(','));";
        let mut zbc = ZippOwnedBuf::empty();
        let mut err = ZippOwnedBuf::empty();
        assert_eq!(
            (vt.compile_js_to_zbc)(src.as_ptr(), src.len(), 0, &mut zbc, &mut err),
            ZippStatus::Ok as i32
        );
        let zbc_bytes = zbc.to_vec_and_free();
        let decl = ZippNativeDecl {
            name: ZippSlice::from_static_str("__double_ta"),
            arity: 0,
            func: double_f32_ta_native,
            user_data: std::ptr::null_mut(),
        };
        let mut out = ZippOwnedBuf::empty();
        let rc = (vt.run_zbc_program)(
            zbc_bytes.as_ptr(),
            zbc_bytes.len(),
            &decl,
            1,
            0,
            &mut out,
            &mut err,
        );
        assert_eq!(rc, ZippStatus::Ok as i32, "err={}", err.to_string_and_free());
        assert_eq!(out.to_string_and_free().trim(), "3,5,-6,8");
    }
}
