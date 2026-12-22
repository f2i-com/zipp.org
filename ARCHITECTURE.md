# ZIPP Redeveloped — Architecture Guide

`zipp_redeveloped` redesigns ZIPP from a monolithic multi-language binary into a **lean, ultra-fast ES2025 core VM + native JIT** paired with a **hardened, zero-dependency C-ABI v2 dynamic plugin system** and a **shared register bytecode crate (`zipp-bytecode`)** so **every** language plugin runs directly on the core VM with zero VM duplication.

For the normative C-ABI v2 memory-safety, rooting, and unloading contract, see [docs/PLUGIN_ABI_STABILITY.md](./docs/PLUGIN_ABI_STABILITY.md).
For machine-readable benchmark & binary artifact metrics, see [bench/results/latest.json](./bench/results/latest.json).

---

## 1. Architectural Overview

```
                     +-----------------------------------------------+
                     |               zipp.exe (Core)                 |
                     |            8.73 MB (-Os PGO default)          |
                     |                                               |
                     |  - Ultra-lean CLI (no serde_json / wgpu)      |
                     |  - Pure ES2025 Parser & Bytecode Compiler     |
                     |  - Shared ZBC IR & Codec (zipp-bytecode)      |
                     |  - NaN-Boxed Register VM + Inline Caches      |
                     |  - Generational Nursery Mark-Sweep GC + Roots |
                     |  - Tiered Native x86-64 / ARM64 JIT           |
                     |  - ECMA-262 / Temporal / Intl / RegExp        |
                     |  - Hardened C-ABI v2 Loader + SHA-256 Policy  |
                     +-----------------------+-----------------------+
                                             |
                      Stable C-ABI v2 (ZippPluginV1 + ZippHostVtable)
                      Pre-dlopen SHA-256 check | Process-lifetime pin
                      Zero overhead on plain JS (--no-plugins / sandbox)
                                             |
      +--------------+--------------+--------+-------+--------------+--------------+
      |              |              |                |              |              |
      v              v              v                v              v              v
zipp_lang_lua  zipp_plugin_node  zipp_lang_ts  zipp_lang_rust  zipp_lang_php  zipp_lang_python
   (648 KB)       (368.5 KB)      (628.0 KB)    (1,058.5 KB)    (1,135.0 KB)   (2,063.5 KB)
  Zero VM dup     Zero VM dup     Zero VM dup    Zero VM dup     Zero VM dup    Zero VM dup
```

### Design Principles

1. **Zero-Overhead Core**: Plain JavaScript (`zipp js`, `zipp mjs`, `zipp run app.js`) never invokes the plugin loader, never opens any `.dll`/`.so`, and pays zero memory, binary size, or startup latency penalty.
2. **100% Shared-VM / Zero-VM-Duplication Plugins (`crates/zipp-bytecode`)**: All 6 dynamic plugins (`lua`, `node`, `typescript`, `rust`, `php`, `python`) depend only on `zipp-plugin-api` (plus `zipp-bytecode` for direct `ZBC` emission) — **none** of them link `zipp-vm`! Every language frontend compiles to standard `ZBC` register bytecode and executes on core `zipp.exe`'s PGO-optimized VM, generational GC, and native JIT via `ZippHostVtable`. Combined plugin footprint dropped **-80.0%** from **26.46 MB** to **5.28 MB**.
3. **Hardened Plugin Security & Discovery Policy**:
   - Native plugins are trusted machine code, not sandboxed guest applications.
   - `./plugins/` (CWD) is **disabled by default** and requires explicit opt-in (`--allow-cwd-plugins` / `ZIPP_ALLOW_CWD_PLUGINS=1`).
   - Default discovery searches only `<exe_dir>/plugins/`, `$ZIPP_PLUGIN_DIR` (if explicitly configured), and `~/.zipp/plugins/` (or `%LOCALAPPDATA%\zipp\plugins`).
   - `--strict-plugins` (`ZIPP_PLUGIN_STRICT=1`) verifies every library's SHA-256 digest against `plugins.sha256` **before** loading it. The file is resolved to one absolute path and held open from the check until it is mapped, so the library that loads is the one that was verified.
   - `--no-plugins` (`ZIPP_NO_PLUGINS=1`), `--allow-plugins=<ids>` (`ZIPP_ALLOW_PLUGINS=<ids>`; an empty list allows nothing), and `--plugin-dir <dir>` give deterministic production controls.
   - `zipp sandbox` unconditionally sets `ZIPP_NO_PLUGINS=1` so untrusted sandboxed runs never load native plugins.
4. **First-Class Dynamic Natives, GC Rooting & Per-VM State**: `crates/zipp-vm/src/vm/plugin_host.rs` reserves native IDs `PLUGIN_NATIVE_BASE` (`0x8000..`) for dynamically registered plugin functions, supports explicit GC root stack frames (`vm_root_push` / `vm_root_pop`) and GC-traced per-VM rooted plugin state (`vm_plugin_state_set_rooted`, traced in both minor nursery and major mark-sweep collections), and guarantees deterministic `Drop` cleanup when a `Vm` exits.
5. **Process-Lifetime Plugin Pinning**: Once a plugin's code or callbacks are registered into the process, `LoadedPlugin::pin_for_process()` keeps the shared library mapped for the lifetime of the process so function pointers, `'static` descriptor slices, and TLS state can never dangle after `Vm` destruction.
6. **Production Switch Folding & PGO + PGSO Hybrid Build**: Over 400 internal development A/B environment switches (`ZIPP_NO_*`) are compile-time constant-folded in production builds (`not(feature = "dev-switches")`). Two-pass LLVM instrumentation PGO combined with LLVM Profile-Guided Size Optimization (`--pgso=true`) and `#[cold]` annotations keeps hot VM/GC/dispatch/RegExp paths at full speed while keeping the core binary at **8.73 MB** (`-Os` PGO) or **11.72 MB** (`-O3` PGSO).

---

## 2. Stable Plugin C-ABI v2 (`crates/zipp-plugin-api`)

Every dynamic plugin exports a single C symbol:

```rust
#[no_mangle]
pub extern "C" fn zipp_plugin_entry(abi_version: u32) -> *const ZippPluginV1
```

Key ABI v2 guarantees (full normative contract in [docs/PLUGIN_ABI_STABILITY.md](./docs/PLUGIN_ABI_STABILITY.md)):

- **Version & struct-size handshake**: Both `ZippPluginV1` and `ZippHostVtable` begin with `{ abi_version: u32, struct_size: u32 }` (`ZIPP_PLUGIN_ABI_VERSION = 2`). Both sides validate exact version and struct size before dereferencing any vtable slot.
- **Allocator isolation**: Every heap buffer crossing the DLL boundary is wrapped in `ZippOwnedBuf { ptr, len, cap, free_fn }`, ensuring buffers are always freed by the module that allocated them.
- **Zero-copy values & explicit GC rooting**: Guest VM values pass as raw 64-bit NaN-boxed `ZippVal` bit patterns identical to `zipp_bytecode::value::Value::bits()`. `argv[0..argc]` and `*out_ret` are rooted by the VM; any heap `ZippVal` held across a GC-capable host call MUST be rooted via `vm_root_push`/`vm_root_pop` or stored via `vm_plugin_state_set_rooted`.
- **Full `ZippHostVtable`**: Exposes string/Latin-1/BigInt/array/object creation and access, property get/set/has/keys, global access, guest function invocation (`vm_call`), dynamic native registration (`vm_register_native`), exception throwing (`vm_throw_error`), JSON parse/stringify, microtask checkpointing, `compile_js_to_zbc`, `run_zbc_program`, `vm_eval_zbc_funcs`, `vm_eval_js`, `vm_write_output`, GC root stack (`vm_root_push`/`vm_root_pop`), and per-VM rooted/raw plugin state.
- **Built-in `ZLZ1` compression & SHA-256 (`crates/zipp-plugin-api/src/{lz.rs,sha256.rs}`)**: Zero-dependency pure-safe LZ4-style block codec (used by `zipp-plugin-node` and `zipp-lang-python`'s 78 stdlib/torch modules to cut payload sizes >3x) and pure-Rust FIPS 180-4 SHA-256 used for pre-`dlopen` manifest verification.

---

## 3. Writing a New Language Plugin

Any third-party language can plug into ZIPP with a small Rust crate (see `plugins/zipp-lang-lua` for one that compiles to JavaScript or `plugins/zipp-lang-php` / `plugins/zipp-lang-rust` / `plugins/zipp-lang-python` for direct `ZBC` bytecode compilation via `zipp-bytecode`):

1. Create a `cdylib` crate depending on `zipp-plugin-api` (and optionally `zipp-bytecode` if emitting `ZBC` directly).
2. Export `zipp_plugin_entry(abi_version: u32) -> *const ZippPluginV1` with `abi_version: ZIPP_PLUGIN_ABI_VERSION`, `struct_size: size_of::<ZippPluginV1>() as u32`, `kind: ZippPluginKind::Language`, `id`, `names_csv`, and `extensions_csv`.
3. Validate `host.abi_version == ZIPP_PLUGIN_ABI_VERSION && host.struct_size >= size_of::<ZippHostVtable>() as u32` before calling vtable hooks.
4. Implement `compile_to_zbc` / `compile_to_js` / `run_source`, compiling directly to `ZBC` (via `zipp-bytecode`) or lowering to ES2025 via `host.compile_js_to_zbc`, and execute via `host.run_zbc_program` with custom `ZippNativeDecl` host natives.
5. Drop the compiled `.dll` / `.so` / `.dylib` into `<zipp_dir>/plugins/` and regenerate `plugins.sha256` via `zipp plugin manifest <zipp_dir>/plugins > <zipp_dir>/plugins/plugins.sha256`.
6. Verify with `zipp --strict-plugins plugin list` and run via `zipp <yourlang> program.<ext>` or `zipp run program.<ext>`.

---

## 4. Workspace Layout

| Path | Role |
|---|---|
| `crates/zipp-plugin-api` | Zero-dependency C-ABI v2 contract, `ZLZ1` codec, SHA-256 verifier, hardened `PluginPolicy` + OS loader |
| `crates/zipp-bytecode` | Shared NaN-boxed `Value`, `Instr`, `FuncProto`, and `ZBC` binary codec shared by `zipp-vm` and plugins |
| `crates/zipp-vm` | Lean ES2025 register VM, generational nursery GC, native x86-64/ARM64 JIT, ABI v2 plugin host + rooting |
| `crates/zipp-cli` | Minimal CLI entrypoint (`js`, `mjs`, `run`, `plugin`, `sandbox`, `bc`, `ast`) with plugin security flags |
| `crates/zipp-regress` | ECMA-262 RegExp engine (Unicode property escapes, lookbehind, JIT, WASM compact/bounded-backtracking modes) |
| `crates/zipp-numparse` | Spec-exact fast float/integer string parsing |
| `crates/zipp-sandbox` | Hardened `#![forbid(unsafe_code)]` OS-isolated sandbox runner binary (`zipp sandbox`, plugins hard-disabled) |
| `crates/zipp-wasm` | Separately optimized & benchmarked WebAssembly build target (`lite`, `javascript`, `typescript`) |
| `plugins/zipp-lang-lua` | Zero-VM-duplication Lua 5.4 frontend plugin (`648 KB`) |
| `plugins/zipp-plugin-node` | Zero-VM-duplication Node.js runtime plugin (`368.5 KB`, `ZLZ1`-compressed polyfills) |
| `plugins/zipp-lang-ts` | Zero-VM-duplication TypeScript / TSX / JSX frontend plugin (`628.0 KB`) |
| `plugins/zipp-lang-rust` | Zero-VM-duplication Rust script / Cargo / `#[test]` plugin (`1,058.5 KB`, direct `ZBC`) |
| `plugins/zipp-lang-php` | Zero-VM-duplication PHP 8.x plugin (`1,135.0 KB`, direct `ZBC` + PHP runtime natives) |
| `plugins/zipp-lang-python` | Zero-VM-duplication Python 3.13 + 78 ZLZ1 stdlib/torch plugin (`2,063.5 KB`, direct `ZBC`) |
| `plugins/zipp-plugin-gpu-core` | Optional `wgpu` GPU compute accelerator crate |
| `docs/PLUGIN_ABI_STABILITY.md` | Normative C-ABI v2 stability, rooting, threading, callback lifetime & unloading specification |
| `tools/run_repro_bench.py` | Reproducible benchmark & artifact JSON report generator (`bench/results/latest.json`) |
| `tools/pgo_build.ps1` | Reproducible 4-stage LLVM PGO + PGSO release build script |
| `tools/build_all.ps1` | One-command build script for core + all 6 zero-VM-duplication dynamic plugins |
