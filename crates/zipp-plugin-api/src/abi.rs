//! C-ABI v2 contract between the core ZIPP VM host and dynamic language/runtime
//! plugins (`.dll` / `.so` / `.dylib`).
//!
//! Design invariants (normative spec in `docs/PLUGIN_ABI_STABILITY.md`):
//! - Both [`ZippHostVtable`] and [`ZippPluginV1`] carry `(abi_version, struct_size)`
//!   headers checked during plugin handshake.
//! - Every buffer allocated across a DLL boundary carries its own `free_fn`,
//!   preventing allocator/CRT mismatches on Windows.
//! - Guest JS/VM values pass as raw 64-bit NaN-boxed [`ZippVal`] bit patterns,
//!   zero-copy and identical to `zipp_vm::value::Value::bits()`.
//! - Explicit GC rooting (`vm_root_push`/`vm_root_pop` and traced per-VM state
//!   via `vm_plugin_state_set_rooted`) keeps heap values live across safepoints.
//! - Plugins that compile to ZIPP's shared register bytecode (`ZBC`) execute
//!   directly on the host VM and native JIT with zero VM duplication.

use std::ffi::c_void;

/// Current C-ABI version negotiated at `zipp_plugin_entry(abi_version)`.
pub const ZIPP_PLUGIN_ABI_VERSION: u32 = 2;

/// Symbol name exported by every dynamic ZIPP plugin shared library.
pub const ZIPP_PLUGIN_ENTRY_SYMBOL: &[u8] = b"zipp_plugin_entry\0";

/// Raw 64-bit NaN-boxed VM value (`zipp_vm::value::Value::to_bits()`).
pub type ZippVal = u64;

// NaN-boxing tag constants matching `zipp-vm/src/value.rs` bit-for-bit.
pub const QNAN_TAG_PREFIX: u64 = 0x7FF8_0000_0000_0000;
pub const TAG_MASK: u64 = 0xFFFF_0000_0000_0000;
pub const TAG_INT: u64 = 0x7FF9_0000_0000_0000;
pub const TAG_BOOL: u64 = 0x7FFA_0000_0000_0000;
pub const TAG_NULL: u64 = 0x7FFB_0000_0000_0000;
pub const TAG_UNDEFINED: u64 = 0x7FFC_0000_0000_0000;
pub const TAG_HEAP: u64 = 0x7FFE_0000_0000_0000;
pub const PAYLOAD_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

pub const ZIPP_VAL_UNDEFINED: ZippVal = TAG_UNDEFINED;
pub const ZIPP_VAL_NULL: ZippVal = TAG_NULL;
pub const ZIPP_VAL_FALSE: ZippVal = TAG_BOOL;
pub const ZIPP_VAL_TRUE: ZippVal = TAG_BOOL | 1;

#[inline]
pub const fn zipp_val_int(i: i32) -> ZippVal {
    TAG_INT | (i as u32 as u64)
}

#[inline]
pub const fn zipp_val_bool(b: bool) -> ZippVal {
    if b {
        ZIPP_VAL_TRUE
    } else {
        ZIPP_VAL_FALSE
    }
}

#[inline]
pub fn zipp_val_f64(n: f64) -> ZippVal {
    if n.is_nan() {
        return QNAN_TAG_PREFIX;
    }
    let i = n as i32;
    if (i as f64) == n && (i != 0 || n.is_sign_positive()) {
        return zipp_val_int(i);
    }
    n.to_bits()
}

#[inline]
pub const fn zipp_val_is_undefined(v: ZippVal) -> bool {
    v == ZIPP_VAL_UNDEFINED
}

#[inline]
pub const fn zipp_val_is_null(v: ZippVal) -> bool {
    v == ZIPP_VAL_NULL
}

#[inline]
pub const fn zipp_val_is_bool(v: ZippVal) -> bool {
    (v & TAG_MASK) == TAG_BOOL
}

#[inline]
pub const fn zipp_val_as_bool(v: ZippVal) -> Option<bool> {
    if zipp_val_is_bool(v) {
        Some((v & 1) != 0)
    } else {
        None
    }
}

#[inline]
pub const fn zipp_val_is_int(v: ZippVal) -> bool {
    (v & TAG_MASK) == TAG_INT
}

#[inline]
pub const fn zipp_val_as_int(v: ZippVal) -> Option<i32> {
    if zipp_val_is_int(v) {
        Some(v as u32 as i32)
    } else {
        None
    }
}

#[inline]
pub const fn zipp_val_is_heap(v: ZippVal) -> bool {
    (v & TAG_MASK) == TAG_HEAP
}

#[inline]
pub const fn zipp_val_is_number(v: ZippVal) -> bool {
    zipp_val_is_int(v) || (v & QNAN_TAG_PREFIX) != QNAN_TAG_PREFIX || v == QNAN_TAG_PREFIX
}

#[inline]
pub fn zipp_val_as_f64(v: ZippVal) -> Option<f64> {
    if let Some(i) = zipp_val_as_int(v) {
        return Some(i as f64);
    }
    if (v & QNAN_TAG_PREFIX) != QNAN_TAG_PREFIX || v == QNAN_TAG_PREFIX {
        Some(f64::from_bits(v))
    } else {
        None
    }
}

/// Status codes returned across the C-ABI boundary.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZippStatus {
    Ok = 0,
    CompileError = 1,
    RuntimeError = 2,
    NotSupported = 3,
    InvalidArg = 4,
    InternalError = 5,
}

/// Plugin category.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZippPluginKind {
    /// A guest programming language compiling to ZIPP bytecode or VM execution.
    Language = 1,
    /// A runtime capability plugin (e.g., Node.js globals/fs, WebAssembly).
    Runtime = 2,
    /// A hardware/native accelerator plugin (e.g., GPU compute over wgpu).
    Accelerator = 3,
}

/// Borrowed byte slice safe across C-ABI.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ZippSlice {
    pub ptr: *const u8,
    pub len: usize,
}

unsafe impl Send for ZippSlice {}
unsafe impl Sync for ZippSlice {}

impl ZippSlice {
    pub const EMPTY: Self = Self {
        ptr: std::ptr::null(),
        len: 0,
    };

    #[inline]
    pub const fn from_bytes(b: &'static [u8]) -> Self {
        Self {
            ptr: b.as_ptr(),
            len: b.len(),
        }
    }

    #[inline]
    pub const fn from_static_str(s: &'static str) -> Self {
        Self::from_bytes(s.as_bytes())
    }

    #[inline]
    pub fn from_borrowed(b: &[u8]) -> Self {
        Self {
            ptr: b.as_ptr(),
            len: b.len(),
        }
    }

    /// # Safety
    /// Caller must ensure the underlying pointer remains valid for `'a`.
    #[inline]
    pub unsafe fn as_bytes<'a>(&self) -> &'a [u8] {
        if self.ptr.is_null() || self.len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }

    /// # Safety
    /// Caller must ensure the underlying pointer remains valid for `'a`.
    #[inline]
    pub unsafe fn as_str<'a>(&self) -> &'a str {
        std::str::from_utf8(unsafe { self.as_bytes() }).unwrap_or("")
    }
}

/// Heap buffer transferred across the DLL boundary with an explicit destructor
/// from the allocating module.
#[repr(C)]
pub struct ZippOwnedBuf {
    pub ptr: *mut u8,
    pub len: usize,
    pub cap: usize,
    pub free_fn: Option<extern "C" fn(*mut u8, usize, usize)>,
}

extern "C" fn rust_vec_free(ptr: *mut u8, len: usize, cap: usize) {
    if !ptr.is_null() && cap > 0 {
        unsafe {
            drop(Vec::from_raw_parts(ptr, len, cap));
        }
    }
}

impl Default for ZippOwnedBuf {
    fn default() -> Self {
        Self::empty()
    }
}

impl ZippOwnedBuf {
    #[inline]
    pub const fn empty() -> Self {
        Self {
            ptr: std::ptr::null_mut(),
            len: 0,
            cap: 0,
            free_fn: None,
        }
    }

    pub fn from_vec(mut v: Vec<u8>) -> Self {
        let ptr = v.as_mut_ptr();
        let len = v.len();
        let cap = v.capacity();
        std::mem::forget(v);
        Self {
            ptr,
            len,
            cap,
            free_fn: Some(rust_vec_free),
        }
    }

    pub fn from_string(s: String) -> Self {
        Self::from_vec(s.into_bytes())
    }

    pub fn as_bytes(&self) -> &[u8] {
        if self.ptr.is_null() || self.len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }

    pub fn to_vec_and_free(mut self) -> Vec<u8> {
        let out = self.as_bytes().to_vec();
        self.free_in_place();
        out
    }

    pub fn to_string_and_free(self) -> String {
        String::from_utf8_lossy(&self.to_vec_and_free()).into_owned()
    }

    pub fn free_in_place(&mut self) {
        if let Some(f) = self.free_fn.take() {
            f(self.ptr, self.len, self.cap);
        }
        self.ptr = std::ptr::null_mut();
        self.len = 0;
        self.cap = 0;
    }
}

impl Drop for ZippOwnedBuf {
    fn drop(&mut self) {
        self.free_in_place();
    }
}

/// Callback signature for a native function registered by a plugin on the host VM.
pub type ZippNativeFn = extern "C" fn(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32;

/// Native binding declaration passed when running a compiled ZBC program on the host VM.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ZippNativeDecl {
    pub name: ZippSlice,
    pub arity: u8,
    pub func: ZippNativeFn,
    pub user_data: *mut c_void,
}

/// GC mark callback passed by the host VM to a plugin's [`ZippGcTraceFn`].
/// Plugins MUST call this for every live guest [`ZippVal`] stored in rooted
/// per-VM state and MUST NOT allocate or re-enter the VM inside `trace_fn`.
pub type ZippGcMarkFn = extern "C" fn(ctx: *mut c_void, val: ZippVal);

/// GC root-visitor callback registered with [`ZippHostVtable::vm_plugin_state_set_rooted`].
pub type ZippGcTraceFn = extern "C" fn(state: *mut c_void, mark: ZippGcMarkFn, ctx: *mut c_void);

/// Function table provided by the core ZIPP VM host to every loaded plugin.
///
/// Plugins use this vtable to manipulate guest VM values, root heap handles
/// across GC safepoints, invoke guest functions, register plugin native
/// functions, compile JS runtime seeds to ZBC, and execute compiled ZBC
/// programs directly on the core VM + native JIT.
#[repr(C)]
pub struct ZippHostVtable {
    pub abi_version: u32,
    pub struct_size: u32,

    // ---- Value / String / BigInt helpers ----
    pub vm_alloc_str: extern "C" fn(vm: *mut c_void, ptr: *const u8, len: usize) -> ZippVal,
    pub vm_alloc_latin1: extern "C" fn(vm: *mut c_void, ptr: *const u8, len: usize) -> ZippVal,
    pub vm_str_to_utf8:
        extern "C" fn(vm: *mut c_void, val: ZippVal, out_buf: *mut ZippOwnedBuf) -> i32,
    pub vm_str_to_latin1:
        extern "C" fn(vm: *mut c_void, val: ZippVal, out_buf: *mut ZippOwnedBuf) -> i32,
    pub vm_to_string:
        extern "C" fn(vm: *mut c_void, val: ZippVal, out_buf: *mut ZippOwnedBuf) -> i32,
    pub vm_to_number: extern "C" fn(vm: *mut c_void, val: ZippVal, out_num: *mut f64) -> i32,
    pub vm_truthy: extern "C" fn(vm: *mut c_void, val: ZippVal) -> i32,
    pub vm_alloc_bigint_i64: extern "C" fn(vm: *mut c_void, n: i64) -> ZippVal,
    pub vm_alloc_bigint_u64: extern "C" fn(vm: *mut c_void, n: u64) -> ZippVal,

    // ---- Array & Object helpers ----
    pub vm_alloc_array:
        extern "C" fn(vm: *mut c_void, vals: *const ZippVal, len: usize) -> ZippVal,
    pub vm_is_array: extern "C" fn(vm: *mut c_void, val: ZippVal) -> u8,
    pub vm_array_len: extern "C" fn(vm: *mut c_void, arr: ZippVal) -> i64,
    pub vm_array_get:
        extern "C" fn(vm: *mut c_void, arr: ZippVal, idx: usize, out_val: *mut ZippVal) -> i32,
    pub vm_array_set:
        extern "C" fn(vm: *mut c_void, arr: ZippVal, idx: usize, val: ZippVal) -> i32,
    pub vm_array_push: extern "C" fn(vm: *mut c_void, arr: ZippVal, val: ZippVal) -> i32,
    pub vm_alloc_object: extern "C" fn(vm: *mut c_void) -> ZippVal,
    pub vm_get_prop: extern "C" fn(
        vm: *mut c_void,
        obj: ZippVal,
        key_ptr: *const u8,
        key_len: usize,
        out_val: *mut ZippVal,
    ) -> i32,
    pub vm_set_prop: extern "C" fn(
        vm: *mut c_void,
        obj: ZippVal,
        key_ptr: *const u8,
        key_len: usize,
        val: ZippVal,
    ) -> i32,
    pub vm_has_prop:
        extern "C" fn(vm: *mut c_void, obj: ZippVal, key_ptr: *const u8, key_len: usize) -> i32,
    pub vm_own_keys:
        extern "C" fn(vm: *mut c_void, obj: ZippVal, out_arr: *mut ZippVal) -> i32,

    // ---- Globals, Calls, Natives, Exceptions ----
    pub vm_get_global: extern "C" fn(
        vm: *mut c_void,
        name_ptr: *const u8,
        name_len: usize,
        out_val: *mut ZippVal,
    ) -> i32,
    pub vm_set_global: extern "C" fn(
        vm: *mut c_void,
        name_ptr: *const u8,
        name_len: usize,
        val: ZippVal,
    ) -> i32,
    pub vm_call: extern "C" fn(
        vm: *mut c_void,
        callee: ZippVal,
        this_val: ZippVal,
        args: *const ZippVal,
        argc: u32,
        out_val: *mut ZippVal,
    ) -> i32,
    pub vm_register_native: extern "C" fn(
        vm: *mut c_void,
        name_ptr: *const u8,
        name_len: usize,
        arity: u8,
        func: ZippNativeFn,
        user_data: *mut c_void,
    ) -> i32,
    pub vm_throw_error: extern "C" fn(vm: *mut c_void, msg_ptr: *const u8, msg_len: usize),

    // ---- Bytecode (ZBC) Compilation & Execution on Core VM + JIT ----
    pub compile_js_to_zbc: extern "C" fn(
        src_ptr: *const u8,
        src_len: usize,
        is_module: u8,
        out_zbc: *mut ZippOwnedBuf,
        out_err: *mut ZippOwnedBuf,
    ) -> i32,
    pub run_zbc_program: extern "C" fn(
        zbc_ptr: *const u8,
        zbc_len: usize,
        natives: *const ZippNativeDecl,
        natives_len: usize,
        stream_stdout: u8,
        out_stdout: *mut ZippOwnedBuf,
        out_err: *mut ZippOwnedBuf,
    ) -> i32,
    pub vm_eval_zbc_funcs: extern "C" fn(
        vm: *mut c_void,
        zbc_ptr: *const u8,
        zbc_len: usize,
        out_val: *mut ZippVal,
    ) -> i32,
    pub vm_eval_js: extern "C" fn(
        vm: *mut c_void,
        src_ptr: *const u8,
        src_len: usize,
        out_val: *mut ZippVal,
    ) -> i32,

    // ---- I/O, JSON, Microtasks, Per-VM Plugin State ----
    pub vm_write_stdout: extern "C" fn(vm: *mut c_void, ptr: *const u8, len: usize),
    pub vm_write_stderr: extern "C" fn(vm: *mut c_void, ptr: *const u8, len: usize),
    pub vm_json_parse: extern "C" fn(
        vm: *mut c_void,
        ptr: *const u8,
        len: usize,
        out_val: *mut ZippVal,
    ) -> i32,
    pub vm_json_stringify:
        extern "C" fn(vm: *mut c_void, val: ZippVal, out_buf: *mut ZippOwnedBuf) -> i32,
    pub vm_microtask_checkpoint: extern "C" fn(vm: *mut c_void) -> i32,
    pub vm_is_sandbox: extern "C" fn(vm: *mut c_void) -> u8,
    pub vm_plugin_state_get: extern "C" fn(vm: *mut c_void, key: u64) -> *mut c_void,
    pub vm_plugin_state_set: extern "C" fn(
        vm: *mut c_void,
        key: u64,
        ptr: *mut c_void,
        drop_fn: Option<extern "C" fn(*mut c_void)>,
    ),

    // ---- ABI v2: GC Rooting & Shared-VM Bytecode/Output Helpers ----
    /// Push a guest value onto the VM's GC-traced root stack.
    /// Returns the previous root-stack depth token (`u32::MAX` on overflow).
    pub vm_root_push: extern "C" fn(vm: *mut c_void, val: ZippVal) -> u32,
    /// Restore the VM's GC-traced root stack to `prev_depth` (LIFO with `vm_root_push`).
    pub vm_root_pop: extern "C" fn(vm: *mut c_void, prev_depth: u32),
    /// Attach per-VM plugin state with both a destructor and a GC root tracer.
    pub vm_plugin_state_set_rooted: extern "C" fn(
        vm: *mut c_void,
        key: u64,
        ptr: *mut c_void,
        drop_fn: Option<extern "C" fn(*mut c_void)>,
        trace_fn: Option<ZippGcTraceFn>,
    ),
    /// Current total function count (`main + eval`) in the VM, for dynamic ZBC compilation.
    pub vm_func_count: extern "C" fn(vm: *mut c_void) -> u32,
    /// Global slot index of `name` in `vm.program.global_names`, or `-1` if absent.
    pub vm_global_slot:
        extern "C" fn(vm: *mut c_void, name_ptr: *const u8, name_len: usize) -> i32,
    /// Write guest output bytes respecting the VM's stdout streaming vs buffered mode.
    pub vm_write_output: extern "C" fn(vm: *mut c_void, ptr: *const u8, len: usize),
    /// Resolve and pin a global TypedArray's live backing buffer `(ptr, count, kind)`
    /// for zero-copy accelerator I/O (e.g. `zipp_plugin_gpu`). Returns `ZippStatus::Ok`
    /// on success or `ZippStatus::RuntimeError` with error text in `out_err`.
    pub vm_typed_array_region: extern "C" fn(
        vm: *mut c_void,
        name_ptr: *const u8,
        name_len: usize,
        out_ptr: *mut usize,
        out_count: *mut usize,
        out_kind: *mut u8,
        out_err: *mut ZippOwnedBuf,
    ) -> i32,
}

/// Optional ABI v2 tail. Hosts advertising this size keep the original
/// `ZippHostVtable` prefix and append the features of the running VM.
#[repr(C)]
pub struct ZippHostWithFeatures {
    pub base: ZippHostVtable,
    pub features: u32,
}

impl ZippHostWithFeatures {
    pub const STRUCT_SIZE: u32 = std::mem::size_of::<Self>() as u32;
    /// The host can execute the Python bytecode instructions and supplies
    /// the Python runtime helpers when `Program::python_natives` is set.
    pub const PYTHON_OPS: u32 = 1;

    /// # Safety
    /// `host` must be null or a host table valid for its advertised size.
    pub unsafe fn supports(host: *const ZippHostVtable, feature: u32) -> bool {
        !host.is_null()
            && (*host).abi_version == ZIPP_PLUGIN_ABI_VERSION
            && (*host).struct_size >= Self::STRUCT_SIZE
            && (*host.cast::<Self>()).features & feature != 0
    }
}

/// Static plugin descriptor returned by `zipp_plugin_entry(abi_version)`.
#[repr(C)]
pub struct ZippPluginV1 {
    pub abi_version: u32,
    pub struct_size: u32,
    pub kind: ZippPluginKind,
    /// Canonical lowercase identifier (e.g. `"typescript"`, `"php"`, `"rust"`, `"python"`, `"lua"`).
    pub id: ZippSlice,
    /// Human-readable display name (e.g. `"PHP 8.x"`).
    pub display_name: ZippSlice,
    /// Semver string (e.g. `"0.1.0"`).
    pub version: ZippSlice,
    /// Short one-line summary.
    pub description: ZippSlice,
    /// Comma-separated CLI / `--lang` names (e.g. `"typescript,ts"`).
    pub names_csv: ZippSlice,
    /// Comma-separated file extensions without dots (e.g. `"ts,mts,cts,tsx,jsx"`).
    pub extensions_csv: ZippSlice,
    /// Optional shebang basename matcher (`cmd` is e.g. `"python3"` or `"php"`).
    pub shebang_match: Option<extern "C" fn(cmd_ptr: *const u8, cmd_len: usize) -> u8>,

    /// Compile guest source into ZIPP register bytecode (`ZBC`) bytes to run directly
    /// on the core VM + JIT.
    pub compile_to_zbc: Option<
        extern "C" fn(
            host: *const ZippHostVtable,
            src_ptr: *const u8,
            src_len: usize,
            file_ptr: *const u8,
            file_len: usize,
            out_zbc: *mut ZippOwnedBuf,
            out_err: *mut ZippOwnedBuf,
        ) -> i32,
    >,

    /// Compile/lower guest source into plain JavaScript source for the core VM.
    ///
    /// The host calls it for the file it was given and for every file of the
    /// plugin's extensions that a module imports or a script requires. The
    /// text may end in an inline source map (`//# sourceMappingURL=data:`), by
    /// which positions are reported, with an extra boolean member
    /// `"x_zipp_module"`: whether the text is an ES module or a script,
    /// decided by the file's name and its package when it is absent.
    pub compile_to_js: Option<
        extern "C" fn(
            host: *const ZippHostVtable,
            src_ptr: *const u8,
            src_len: usize,
            file_ptr: *const u8,
            file_len: usize,
            out_js: *mut ZippOwnedBuf,
            out_err: *mut ZippOwnedBuf,
        ) -> i32,
    >,

    /// Optional hook to register plugin native functions & globals onto an existing host VM.
    pub attach_vm: Option<extern "C" fn(host: *const ZippHostVtable, vm: *mut c_void) -> i32>,

    /// Execute a guest source program (may compile to ZBC and call `host.run_zbc_program`,
    /// or run via its own specialized language engine).
    pub run_source: Option<
        extern "C" fn(
            host: *const ZippHostVtable,
            src_ptr: *const u8,
            src_len: usize,
            file_ptr: *const u8,
            file_len: usize,
            argc: u32,
            argv: *const ZippSlice,
            stream_stdout: u8,
            out_stdout: *mut ZippOwnedBuf,
            out_err: *mut ZippOwnedBuf,
        ) -> i32,
    >,

    /// Optional full CLI entrypoint for language-specific flags (`zipp php -S ...`,
    /// `zipp rs --test`, `zipp py --bc ...`). Returns process exit code.
    pub run_cli: Option<
        extern "C" fn(
            host: *const ZippHostVtable,
            argc: u32,
            argv: *const ZippSlice,
        ) -> i32,
    >,
}

unsafe impl Sync for ZippPluginV1 {}

impl ZippHostVtable {
    /// Expected byte size of [`ZippHostVtable`] for [`ZIPP_PLUGIN_ABI_VERSION`].
    pub const STRUCT_SIZE: u32 = std::mem::size_of::<Self>() as u32;

    /// Validate that a host vtable passed across the C-ABI matches the compiled ABI.
    #[inline]
    pub fn is_compatible(&self) -> bool {
        self.abi_version == ZIPP_PLUGIN_ABI_VERSION && self.struct_size >= Self::STRUCT_SIZE
    }
}

impl ZippPluginV1 {
    /// Expected byte size of [`ZippPluginV1`] for [`ZIPP_PLUGIN_ABI_VERSION`].
    pub const STRUCT_SIZE: u32 = std::mem::size_of::<Self>() as u32;
}

/// Signature of every plugin library's single exported symbol `zipp_plugin_entry`.
pub type ZippPluginEntryFn = extern "C" fn(abi_version: u32) -> *const ZippPluginV1;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_header_offsets_and_sizes() {
        assert_eq!(core::mem::offset_of!(ZippHostVtable, abi_version), 0);
        assert_eq!(core::mem::offset_of!(ZippHostVtable, struct_size), 4);
        assert_eq!(core::mem::offset_of!(ZippPluginV1, abi_version), 0);
        assert_eq!(core::mem::offset_of!(ZippPluginV1, struct_size), 4);
        assert!(ZippHostVtable::STRUCT_SIZE as usize >= 32 * core::mem::size_of::<usize>());
        assert!(ZippPluginV1::STRUCT_SIZE as usize >= 10 * core::mem::size_of::<usize>());
    }

    #[test]
    fn zipp_val_encoding_roundtrip() {
        assert!(zipp_val_is_undefined(ZIPP_VAL_UNDEFINED));
        assert!(zipp_val_is_null(ZIPP_VAL_NULL));
        assert_eq!(zipp_val_as_bool(zipp_val_bool(true)), Some(true));
        assert_eq!(zipp_val_as_bool(zipp_val_bool(false)), Some(false));
        assert_eq!(zipp_val_as_int(zipp_val_int(-42)), Some(-42));
        assert_eq!(zipp_val_as_int(zipp_val_int(0)), Some(0));
        assert_eq!(zipp_val_as_f64(zipp_val_f64(3.25)), Some(3.25));
        assert!(zipp_val_as_f64(zipp_val_f64(f64::NAN)).unwrap().is_nan());
        assert_eq!(zipp_val_as_f64(zipp_val_f64(-0.0)).unwrap().is_sign_negative(), true);
        assert!(zipp_val_is_heap(TAG_HEAP | 123));
        assert!(!zipp_val_is_number(TAG_HEAP | 123));
    }

    #[test]
    fn owned_buf_frees_cleanly() {
        let b = ZippOwnedBuf::from_string("hello-abi".into());
        assert_eq!(b.as_bytes(), b"hello-abi");
        assert_eq!(b.to_string_and_free(), "hello-abi");
    }

    #[test]
    fn borrowed_host_buffer_is_released_at_scope_exit() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static FREES: AtomicUsize = AtomicUsize::new(0);
        extern "C" fn release(ptr: *mut u8, len: usize, cap: usize) {
            FREES.fetch_add(1, Ordering::Relaxed);
            rust_vec_free(ptr, len, cap);
        }
        {
            let mut b = ZippOwnedBuf::from_vec(vec![1, 2, 3]);
            b.free_fn = Some(release);
            assert_eq!(b.as_bytes(), &[1, 2, 3]);
            assert_eq!(FREES.load(Ordering::Relaxed), 0);
        }
        assert_eq!(FREES.load(Ordering::Relaxed), 1);
    }
}
