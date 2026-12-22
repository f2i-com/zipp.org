# ZIPP Plugin C-ABI Stability & Memory-Safety Contract (ABI v2)

This document is the normative specification for native dynamic plugins (`.dll`, `.so`, `.dylib`) loaded by `zipp` via `crates/zipp-plugin-api`. Native plugins execute **trusted machine code** in the host process address space — they are not sandboxed guest applications. Every plugin author MUST uphold the invariants below.

---

## 1. ABI Versioning, Layout Compatibility, and Discovery

1. **Single exported symbol**: Every plugin exports exactly one `extern "C"` symbol:
   ```c
   const ZippPluginV1 *zipp_plugin_entry(uint32_t abi_version);
   ```
2. **Version and struct-size handshake**:
   - The current ABI version is `ZIPP_PLUGIN_ABI_VERSION = 2`.
   - Both `ZippPluginV1` and `ZippHostVtable` carry a fixed two-word header:
     ```c
     uint32_t abi_version;
     uint32_t struct_size;
     ```
   - `LoadedPlugin::load` rejects any plugin whose `abi_version != ZIPP_PLUGIN_ABI_VERSION` or whose `struct_size != sizeof(ZippPluginV1)`.
   - Before dereferencing any host vtable slot, plugins MUST verify:
     ```c
     host != NULL && host->abi_version == ZIPP_PLUGIN_ABI_VERSION
         && host->struct_size >= sizeof(ZippHostVtable)
     ```
   - Minor additive extensions within the same major ABI version may ONLY append fields to the end of `ZippHostVtable` and increase `struct_size`. Existing field offsets, calling conventions (`extern "C"`), and `#[repr(C)]` enum discriminants are frozen for the lifetime of an ABI major version.
   - The optional [`ZippHostWithFeatures`](../crates/zipp-plugin-api/src/abi.rs) extension appends a `uint32_t features` mask after the complete v2 table. Hosts pass `host_vtable_ptr()` to plugin hooks and callbacks. The separate `host_vtable()` accessor exposes only the original prefix.
   - Plugins MUST check `struct_size >= sizeof(ZippHostWithFeatures)` before reading the mask. Use `ZippHostWithFeatures::supports` in Rust. Treat an absent mask as zero and ignore unknown bits.
   - Bit 0 (`PYTHON_OPS`) indicates that the host can execute Python instructions and supply native Python helpers when `Program::python_natives` is set. Without that bit, the Python plugin must emit standard bytecode and clear the flag.
3. **Static descriptor lifetime**:
   - The pointer returned by `zipp_plugin_entry` and every `ZippSlice` inside it (`id`, `display_name`, `version`, `description`, `names_csv`, `extensions_csv`) MUST point to immutable `'static` memory valid for as long as the shared library remains mapped.
   - `zipp_plugin_entry` MUST be pure metadata lookup: it must NOT spawn threads, mutate global host state, or assume any `Vm` exists yet.

---

## 2. Guest Value (`ZippVal`) Representation and Lifetimes

1. **Bit encoding**:
   - `ZippVal` is a 64-bit IEEE-754 quiet-NaN-boxed value identical bit-for-bit to `zipp_vm::value::Value::bits()`:
     - Non-tag IEEE-754 doubles (including canonical quiet NaN `0x7FF8_0000_0000_0000`) represent `Number`.
     - `0x7FF9_0000_0000_0000 | (u32)` = signed 32-bit `Int`.
     - `0x7FFA_0000_0000_0000 | (0 or 1)` = `Boolean`.
     - `0x7FFB_0000_0000_0000` = `null`.
     - `0x7FFC_0000_0000_0000` = `undefined`.
     - `0x7FFE_0000_0000_0000 | (slot_index: u32)` = managed heap reference (`Object`, `Array`, `String`, `Function`, `BigInt`, etc.).
   - Plugins MUST NEVER forge heap slot indices (`TAG_HEAP | arbitrary`) or inspect raw VM heap memory directly. All heap values MUST originate from `argv` or `ZippHostVtable` calls on the same `vm` instance.
2. **VM-scoped validity**:
   - A heap-tagged `ZippVal` is valid **only** for the specific `vm: *mut c_void` that produced it and **only** while it remains reachable from a GC root.
   - Passing a heap `ZippVal` created by one `Vm` into another `Vm` is **undefined behavior**.
   - Primitives (`Int`, `Bool`, `Null`, `Undefined`, `f64`) carry no heap reference and never require rooting.
3. **Return values and `argv`**:
   - Arguments passed in `argv[0..argc]` to a `ZippNativeFn` are rooted by the host VM for the **entire duration** of that `ZippNativeFn` invocation.
   - The single value written to `*out_ret` is read and rooted by the VM immediately upon return from `ZippNativeFn`.

---

## 3. Garbage Collection Safepoints and Rooting Rules

The host VM runs a **non-moving generational mark-and-sweep garbage collector** (young nursery + old generation, with slot recycling and ABA version counters).

1. **Which `ZippHostVtable` calls may trigger GC (safepoints)**:
   - **May trigger GC**: `vm_call`, `vm_eval_js`, `vm_eval_zbc_funcs`, `vm_get_prop`, `vm_set_prop`, `vm_has_prop`, `vm_own_keys`, `vm_to_string`, `vm_to_number`, `vm_str_to_latin1`, `vm_json_parse`, `vm_json_stringify`, `vm_microtask_checkpoint`, and any allocation helper (`vm_alloc_str`, `vm_alloc_latin1`, `vm_alloc_bigint_*`, `vm_alloc_array`, `vm_alloc_object`) if a safepoint runs afterward.
   - **Never trigger GC**: `vm_truthy`, `vm_is_array`, `vm_array_len`, `vm_array_get`, `vm_get_global`, `vm_throw_error`, `vm_is_sandbox`, `vm_func_count`, `vm_global_slot`, `vm_plugin_state_get`, `vm_root_push`, `vm_root_pop`.
2. **Temporary stack rooting (`vm_root_push` / `vm_root_pop`)**:
   - Any newly allocated or fetched heap `ZippVal` that a plugin holds in a local variable across a potential safepoint (for example, allocating two strings/objects before placing them into an array, or calling `vm_call` while holding an intermediate object) **MUST** be rooted:
     ```rust
     let mark = (host.vm_root_push)(vm, v1);
     // safe across vm_call / vm_alloc_* / vm_set_prop ...
     (host.vm_root_pop)(vm, mark); // restores root stack to depth before v1
     ```
   - `vm_root_push` pushes `val` onto the VM's `host_result_roots` stack and returns the **previous depth** (`u32::MAX` on root-stack overflow).
   - `vm_root_pop(vm, prev_depth)` truncates `host_result_roots` back to `prev_depth`. Calls MUST follow strict LIFO nesting and MUST be balanced on every return path (including error returns).
3. **Long-lived per-VM state rooting (`vm_plugin_state_set_rooted`)**:
   - A plugin that stores guest `ZippVal` values inside per-VM native state (e.g., cached constructors, runtime handles, interned guest tables) **MUST** register that state with `vm_plugin_state_set_rooted(vm, key, ptr, drop_fn, trace_fn)` rather than `vm_plugin_state_set`.
   - During every minor and major GC mark pass, the host invokes `trace_fn(ptr, mark_cb, mark_ctx)`. The plugin MUST call `mark_cb(mark_ctx, val)` for every live `ZippVal` stored in that state.
   - **Trace callback restrictions**: Inside `trace_fn`, the plugin MUST NOT allocate, call back into any `ZippHostVtable` function, mutate the VM, or unwind. It may ONLY iterate its state and call `mark_cb(mark_ctx, val)`.
4. **Write barriers**:
   - All host mutation APIs (`vm_array_set`, `vm_array_push`, `vm_set_prop`, `vm_set_global`) execute the nursery write barrier internally. Because plugins cannot write raw VM heap slots directly, generational invariants are preserved automatically when using `ZippHostVtable`.

---

## 4. Thread Safety, Affinity, and Re-Entrancy

1. **Single-threaded `Vm` affinity**:
   - A `vm: *mut c_void` handle is strictly `!Send` and `!Sync`. All `ZippHostVtable` methods taking `vm` MUST be called ONLY on the OS thread currently executing that `Vm`.
   - Plugins MUST NEVER send a `vm` pointer or `ZippVal` to a background thread.
   - Pure compiler entrypoints that do not take `vm` (`compile_js_to_zbc`, `run_zbc_program`, `compile_to_zbc`, `compile_to_js`) are thread-safe to invoke concurrently across independent calls, provided plugin-internal caches use proper synchronization (`Mutex`, `OnceLock`, atomics).
2. **Re-entrancy**:
   - Calling `vm_call`, `vm_eval_js`, `vm_get_prop`, or `vm_set_prop` from inside a `ZippNativeFn` may re-enter guest JavaScript and recursively invoke the same or another `ZippNativeFn` on the same thread.
   - Therefore, plugins MUST NEVER hold a Rust `RefCell::borrow_mut()` or non-reentrant `Mutex` lock across any `ZippHostVtable` call that can execute guest code (`vm_call`, `vm_eval_js`, `vm_get_prop`, `vm_set_prop`, `vm_to_string`, `vm_to_number`, `vm_microtask_checkpoint`).
3. **No-unwind boundary**:
   - All functions crossing the C-ABI (`zipp_plugin_entry`, `ZippNativeFn`, `shebang_match`, `compile_to_*`, `attach_vm`, `run_*`, `drop_fn`, `trace_fn`, `ZippOwnedBuf::free_fn`) are `extern "C"`.
   - Panicking or throwing a C++ exception across the C-ABI boundary is **immediate undefined behavior**. Rust plugins MUST either compile with `panic = "abort"` or wrap fallible bodies in `std::panic::catch_unwind` and report failures via `ZippStatus::InternalError` + `vm_throw_error`.

---

## 5. Callback, `user_data`, and Buffer Lifetimes

1. **Native callback (`ZippNativeFn`) and `user_data` lifetimes**:
   - Native functions registered via `vm_register_native` or `run_zbc_program`'s `ZippNativeDecl` slice remain callable for the **entire lifetime of that `Vm`**, including after the guest script stores a reference to the native function and invokes it later (e.g., via microtasks or callbacks).
   - Consequently:
     - `ZippNativeDecl.func` and `ZippNativeDecl.user_data` MUST remain valid until the `Vm` is dropped.
     - For `run_zbc_program`, the `natives` array pointer itself is read synchronously before execution starts, whereas each entry's `func` and `user_data` must outlive the `run_zbc_program` call.
     - Dynamic per-VM context should be stored via `vm_plugin_state_set_rooted` (which runs `drop_fn` deterministically when the `Vm` drops) rather than leaked in `user_data`.
2. **Allocator isolation (`ZippOwnedBuf`)**:
   - Host and plugin DLLs may link separate CRT heaps or custom allocators (e.g., `mimalloc` in `zipp.exe` vs system allocator in a third-party DLL).
   - Every `ZippOwnedBuf` carries the allocating module's own `free_fn`. Callers MUST release `ZippOwnedBuf` exclusively through `free_fn` (`free_in_place` / `Drop`) and MUST NEVER call `free()`/`Vec::from_raw_parts()` directly from the opposite side of the DLL boundary.
   - `ZippSlice` parameters (`src_ptr`, `argv`, `name_ptr`, etc.) are borrowed strictly for the duration of the single C-ABI call and MUST NOT be retained after the call returns.

---

## 6. Plugin Unloading and Process-Lifetime Pinning

Unloading a native shared library (`FreeLibrary` / `dlclose`) while ANY pointer into its `.text` or `.rodata` remains live causes immediate crash/exploitation on subsequent call or destructor execution. Live pointers include:

- Registered `ZippNativeFn` function pointers in `Vm::plugin_natives`
- Per-VM `PluginStateEntry::drop_fn` and `trace_fn` callbacks
- `ZippOwnedBuf::free_fn` pointers still owned by the host
- Thread-local destructors or static caches allocated inside the plugin

**Normative unloading rules**:

1. **Metadata-only probing (`LoadedPlugin::load` without execution)**:
   - If a plugin is loaded solely to inspect `ZippPluginV1` metadata (e.g., `zipp plugin list` / `info`) and **no** executable hook (`attach_vm`, `compile_to_zbc`, `compile_to_js`, `run_source`, `run_cli`) is ever called, `LoadedPlugin::drop` may safely call `FreeLibrary`/`dlclose` once all references to its `ZippPluginV1` have ended.
2. **Execution pinning (process lifetime)**:
   - The host MUST call `LoadedPlugin::pin_for_process()` **before** invoking any executable hook (`attach_vm`, `compile_to_zbc`, `compile_to_js`, `run_source`, `run_cli`).
   - Once pinned, `LoadedPlugin::drop` intentionally retains the OS library mapping until process exit (zero `dlclose`/`FreeLibrary` after code execution).
   - Plugins are therefore **never hot-unloaded** after executing code inside a host process. Hosts requiring plugin hot-reload or strict isolation MUST spawn a child process.

---

## 7. Security Boundary

Native plugins are **trusted native code**. They are NOT sandboxed guest applications:

- `zipp sandbox` and `zipp js --sandbox` unconditionally enforce `ZIPP_NO_PLUGINS=1` and never call `LoadLibraryW`/`dlopen`.
- Auto-discovery from the current working directory (`./plugins`) and raw executable directory (`<exe_dir>`) is **disabled by default** to prevent CWD DLL hijacking.
- Production and multi-tenant hosts should run with `--no-plugins` (for pure JS) or `--strict-plugins` paired with an explicit `--allow-plugins=<ids>` allowlist and a verified `plugins.sha256` SHA-256 manifest (`zipp plugin manifest`).
- `--allow-plugins=` and `ZIPP_ALLOW_PLUGINS=""` are lists with nothing on them: no plugin loads. Leave the variable unset for no restriction.
- The library is held open while it is verified and mapped. On Windows it cannot be written, replaced or deleted meanwhile; on Linux it is mapped through the open descriptor, so a file put in its place is not the one that runs. Its owner can still write into the file itself on Linux: keep plugin directories writable only by accounts you trust.
