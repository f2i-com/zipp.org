# ZIPP Redeveloped — Architecture Guide

`zipp_redeveloped` redesigns ZIPP from a monolithic multi-language binary into a **lean, ultra-fast ES2025 core VM + native JIT** paired with a **zero-dependency C-ABI v1 dynamic plugin system**.

---

## 1. Architectural Overview

```
                    +-------------------------------------------+
                    |              zipp.exe (Core)              |
                    |                                           |
                    |  - Ultra-lean CLI (no serde_json/wgpu)    |
                    |  - Pure ES2025 Parser & Bytecode Compiler |
                    |  - NaN-Boxed Register VM + Inline Caches  |
                    |  - Generational Nursery Mark-Sweep GC     |
                    |  - Tiered Native x86-64 / ARM64 JIT       |
                    |  - ECMA-262 / Temporal / Intl / RegExp    |
                    |  - Zero-Dep Dynamic Loader + Host Vtable  |
                    +---------------------+---------------------+
                                          |
                          Stable C-ABI v1 (ZippPluginV1 + ZippHostVtable)
                          Zero overhead when running plain JavaScript
                                          |
        +----------------+----------------+----------------+----------------+
        |                |                |                |                |
        v                v                v                v                v
  zipp_lang_ts.dll  zipp_lang_lua.dll  zipp_plugin_node.dll  zipp_lang_php.dll  zipp_lang_rust.dll / zipp_lang_python.dll
  (~628 KB)         (~150 KB)          (~368 KB, ZLZ1)       (PHP 8.x)          (Rust / Python 3.13)
  Zero VM dup       Zero VM dup        Zero VM dup           Full PHP SAPI/OOP  Full Rust / Py3.13+torch
```

### Design Principles

1. **Zero-Overhead Core**: Plain JavaScript (`zipp js`, `zipp mjs`, `zipp run app.js`) never touches the plugin loader, never loads any `.dll`/`.so`, and pays zero memory, binary size, or startup latency penalty.
2. **Lazy Per-Language Plugin Loading**: Plugins are discovered from `<exe_dir>/plugins/`, `./plugins/`, `$ZIPP_PLUGIN_DIR`, and `~/.zipp/plugins/` (or `%LOCALAPPDATA%\zipp\plugins`), and loaded on demand by subcommand (`zipp ts`, `zipp lua`, `zipp node`, `zipp php`, `zipp rs`, `zipp py`), file extension, shebang (`#!/usr/bin/env python3`), or `zipp:language=<id>` directive.
3. **Zero-VM-Duplication Plugin Tier**: Languages and runtimes that compile to ZIPP's shared register bytecode (`ZBC`) or lower to ES2025 + host natives (`zipp-lang-lua`, `zipp-lang-ts`, `zipp-plugin-node`) depend **only** on `zipp-plugin-api` (zero `zipp-vm` linkage!) and execute directly on the host `zipp.exe` VM + native JIT via `ZippHostVtable`.
4. **First-Class Dynamic Natives & Per-VM State**: `crates/zipp-vm/src/vm/plugin_host.rs` reserves native IDs `PLUGIN_NATIVE_BASE` (`0x8000..`) for dynamically registered plugin host functions, wires their `.name` and `.length` metadata into `Function.prototype`, and provides per-VM opaque state slots with automatic `Drop` cleanup.
5. **Production Switch Folding**: Over 400 internal development A/B environment switches (`ZIPP_NO_*`) are compile-time constant-folded in production builds (`not(feature = "dev-switches")`), eliminating dead fallback branches and atomic loads from hot VM/JIT paths while keeping essential runtime, Test262 (`ZIPP_CAN_BLOCK`, `ZIPP_REPORT_UNHANDLED`), and profiler flags active.
6. **PGO + PGSO Hybrid Optimization**: Fair two-pass LLVM instrumentation PGO (JIT + interpreter passes over `bench/pgo-training/`) combined with LLVM Profile-Guided Size Optimization (`--pgso=true`) and `#[cold]` compiler/emitter annotations compiles hot VM/GC/dispatch/RegExp paths at full `-O3` with PGO block layout while optimizing cold JIT emitters, parser, bytecode codec, Temporal, and Intl paths for minimal binary size.

---

## 2. Stable Plugin C-ABI v1 (`crates/zipp-plugin-api`)

Every dynamic plugin exports a single C symbol:

```rust
#[no_mangle]
pub extern "C" fn zipp_plugin_entry(abi_version: u32) -> *const ZippPluginV1
```

Key ABI guarantees (`crates/zipp-plugin-api/src/abi.rs`):

- **Allocator isolation**: Every heap buffer crossing the DLL boundary is wrapped in `ZippOwnedBuf { ptr, len, cap, free_fn }`, ensuring buffers are always freed by the module that allocated them.
- **Zero-copy values**: Guest VM values pass across the boundary as raw 64-bit NaN-boxed `ZippVal` bit patterns identical to `zipp_vm::value::Value::bits()`.
- **Full `ZippHostVtable`**: Exposes string/Latin-1/BigInt/array/object creation and access, property get/set/has/keys, global access, guest function invocation (`vm_call`), dynamic native registration (`vm_register_native`), exception throwing (`vm_throw_error`), JSON parse/stringify, microtask checkpointing, `compile_js_to_zbc`, `run_zbc_program`, `vm_eval_zbc_funcs`, `vm_eval_js`, and per-VM plugin state.
- **Built-in `ZLZ1` compression (`crates/zipp-plugin-api/src/lz.rs`)**: Zero-dependency pure-safe LZ4-style block codec used by plugins (such as `zipp-plugin-node`) to shrink embedded JS/stdlib payloads by >3x with microsecond decompression.

---

## 3. Writing a New Language Plugin

Any third-party language can plug into ZIPP in ~100 lines of Rust (see `plugins/zipp-lang-lua` for a complete working example):

1. Create a `cdylib` crate depending only on `zipp-plugin-api`.
2. Export `zipp_plugin_entry(abi_version: u32) -> *const ZippPluginV1` with `kind: ZippPluginKind::Language`, `id`, `names_csv`, and `extensions_csv`.
3. Implement `compile_to_zbc` / `compile_to_js` / `run_source` using `host.compile_js_to_zbc` and `host.run_zbc_program` (optionally passing custom `ZippNativeDecl` runtime functions).
4. Drop the compiled `.dll` / `.so` / `.dylib` into `<zipp_dir>/plugins/`.
5. Run immediately with `zipp <yourlang> program.<ext>` or `zipp run program.<ext>` — verify with `zipp plugin list` and `zipp plugin info <yourlang>`.

---

## 4. Workspace Layout

| Path | Role |
|---|---|
| `crates/zipp-plugin-api` | Zero-dependency C-ABI v1 contract, `ZLZ1` codec, OS dynamic loader |
| `crates/zipp-vm` | Lean ES2025 register VM, generational GC, native x86-64/ARM64 JIT, plugin host |
| `crates/zipp-cli` | Minimal CLI entrypoint (`js`, `mjs`, `run`, `plugin`, `sandbox`, `bc`, `ast`) |
| `crates/zipp-regress` | ECMA-262 RegExp engine (Unicode property escapes, lookbehind, JIT) |
| `crates/zipp-numparse` | Spec-exact fast float/integer string parsing |
| `crates/zipp-sandbox` | Hardened OS-isolated sandbox runner binary (`zipp sandbox`) |
| `crates/zipp-wasm` | Optional WebAssembly build target |
| `plugins/zipp-lang-ts` | Zero-VM-duplication TypeScript / TSX / JSX frontend plugin |
| `plugins/zipp-lang-lua` | Zero-VM-duplication Lua 5.4 frontend plugin |
| `plugins/zipp-plugin-node` | Zero-VM-duplication Node.js runtime plugin (`ZLZ1`-compressed polyfills) |
| `plugins/zipp-lang-php` | Full PHP 8.x dynamic language plugin |
| `plugins/zipp-lang-rust` | Full Rust script / Cargo / `#[test]` dynamic language plugin |
| `plugins/zipp-lang-python` | Full Python 3.13 + stdlib + torch dynamic language plugin |
| `plugins/zipp-plugin-gpu-core` | Optional `wgpu` GPU compute accelerator crate |
| `tools/pgo_build.ps1` | Reproducible 4-stage LLVM PGO + PGSO release build script |
| `tools/build_all.ps1` | One-command build script for core + all dynamic plugins |
