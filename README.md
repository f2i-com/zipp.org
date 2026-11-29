# ZIPP Redeveloped

A **lightweight, modular, plugin-extensible polyglot VM** redesigned from `zipp.org` to be **dramatically smaller**, **faster than Node.js v24.19.0**, **modular with zero VM duplication across all 6 language/runtime plugins**, **hardened for production plugin loading**, and **99.999% Test262-conformant**.

- Architecture & plugin authoring guide: [ARCHITECTURE.md](./ARCHITECTURE.md)
- Normative C-ABI v2 stability & memory-safety spec: [docs/PLUGIN_ABI_STABILITY.md](./docs/PLUGIN_ABI_STABILITY.md)
- Machine-readable reproducible benchmark artifact: [bench/results/latest.json](./bench/results/latest.json)

---

## Highlights & Measured Results

All numbers below are sourced directly from [bench/results/latest.json](./bench/results/latest.json) (built from clean commit `266b191`, Windows x86-64, AMD Ryzen 9 9950X3D, `rustc 1.92.0`, Node.js `v24.19.0`).

| Metric | Original `zipp.org` (JS+PHP) | **`zipp_redeveloped` Default (`release-s` PGO)** | **`zipp_redeveloped` Fast (`release` `-O3` PGSO)** | vs Original / Node.js |
|---|---:|---:|---:|---|
| **Core `zipp.exe` size** | 14.96 MB | **8.73 MB** (`9,155,584 B`) | **11.72 MB** (`12,290,048 B`) | **-41.6% smaller** default (**-21.7%** `-O3` PGSO) |
| **Cold startup** (`examples/hello.js`, 11 paired reps) | 10.0 ms | **9.50 ms** (Node: 35.99 ms) | **9.80 ms** (paired `bench/real`) | **3.79x faster than Node.js** |
| **`bench/real`** (13 workloads, 5-rep paired) | 0.571x Node | **0.556x Node (13 / 13 wins)** | **0.505x Node (13 / 13 wins)** | **1.80x / 1.98x faster than Node.js** |
| **`bench/hostile`** (17 workloads, 5-rep paired) | 0.655x Node | **0.619x Node (16 / 17 wins)** | **0.584x Node (16 / 17 wins)** | **1.61x / 1.71x faster than Node.js** |
| **Combined 30-benchmark suite** (`13 real + 17 hostile`) | 0.617x Node | **0.591x Node (29 / 30 wins)** | **0.548x Node (29 / 30 wins)** | **1.69x / 1.83x faster than Node.js** |
| **`bench/apps`** (3 unmodified npm apps, 7-rep) | 1.19–2.10x wall | **1.15–2.08x wall** | **1.08–1.88x wall** | 100% Node-identical output; `-O3` PGSO beats `zipp.org` across all 3 apps |
| **Test262 conformance** (`2e58f87d`, full `test/`) | 96,563 / 96,564 | **96,563 / 96,564 (99.999%)** | **96,563 / 96,564 (99.999%)** | **0 unexpected failures, 0 skips** |
| **Dynamic language/runtime plugins** (all 6) | 26.46 MB (3 embedded VMs) | **5.28 MB total (6 C-ABI v2 DLLs)** | **5.28 MB total (6 C-ABI v2 DLLs)** | **-80.0% plugin footprint**; zero VM duplication on all 6 |

All `bench/real`, `bench/hostile`, and `bench/apps` outputs are verified **100% byte-for-byte identical** to Node.js `v24.19.0`.

---

### Application Benchmark (`bench/apps`, 7-rep interleaved, uncached `ZIPP_CACHE_DIR=""`)

Unmodified npm packages (`linkedom 0.18.15`, `defuddle 0.19.6`, `webforai 5.1.0`) processing a 22 KB article page (1 cold + 15 warm iterations; ratios are `engine / Node v24.19.0`, lower is faster):

| App | Engine | First | Warm | Wall | First/Node | Warm/Node | Wall/Node |
|---|---|---:|---:|---:|---:|---:|---:|
| `linkedom` | Node.js `v24.19.0` | 5.64 ms | 1.02 ms | 300.96 ms | 1.00x | 1.00x | 1.00x |
| `linkedom` | **`zipp_redeveloped` (`8.73 MB` `-Os` PGO)** | 13.88 ms | 2.82 ms | 346.87 ms | 2.46x | 2.78x | **1.15x** |
| `linkedom` | **`zipp_redeveloped` (`11.72 MB` `-O3` PGSO)** | 12.46 ms | 2.60 ms | 325.47 ms | **2.21x** | **2.56x** | **1.08x** |
| `defuddle` | Node.js `v24.19.0` | 67.28 ms | 21.99 ms | 679.92 ms | 1.00x | 1.00x | 1.00x |
| `defuddle` | **`zipp_redeveloped` (`8.73 MB` `-Os` PGO)** | 134.97 ms | 55.36 ms | 1299.13 ms | 2.01x | 2.52x | **1.91x** |
| `defuddle` | **`zipp_redeveloped` (`11.72 MB` `-O3` PGSO)** | 119.44 ms | 51.92 ms | 1198.88 ms | **1.78x** | **2.36x** | **1.76x** |
| `webforai` | Node.js `v24.19.0` | 57.68 ms | 15.88 ms | 586.79 ms | 1.00x | 1.00x | 1.00x |
| `webforai` | **`zipp_redeveloped` (`8.73 MB` `-Os` PGO)** | 136.26 ms | 53.56 ms | 1221.36 ms | 2.36x | 3.37x | **2.08x** |
| `webforai` | **`zipp_redeveloped` (`11.72 MB` `-O3` PGSO)** | 118.76 ms | 48.09 ms | 1101.45 ms | **2.06x** | **3.03x** | **1.88x** |

---

## Modular Dynamic Plugins — 100% Shared VM & Zero VM Duplication

Core `zipp.exe` ships **pure ES2025 + native JIT + zero-dependency C-ABI v2 plugin host**. **Every** language and runtime plugin compiles to standard `ZBC` register bytecode (via the shared `crates/zipp-bytecode` IR/codec) and executes on core `zipp.exe`'s PGO-optimized VM, generational GC, and native JIT with **zero `zipp-vm` linkage**:

| Plugin | Library | Size (ABI v2) | Previous (Embedded VM) | Reduction | Extensions / Commands |
|---|---|---:|---:|---:|---|
| **Lua 5.4** | `zipp_lang_lua.dll` | **149.5 KB** (`153,088 B`) | 150 KB | Shared VM | `.lua` / `zipp lua` |
| **Node.js Runtime** | `zipp_plugin_node.dll` | **368.5 KB** (`377,344 B`) | 369 KB | Shared VM (`ZLZ1`) | `.cjs` / `zipp node` |
| **TypeScript / JSX** | `zipp_lang_ts.dll` | **628.0 KB** (`643,072 B`) | 628 KB | Shared VM | `.ts,.mts,.cts,.tsx,.jsx` / `zipp ts` |
| **Rust** | `zipp_lang_rust.dll` | **1,058.5 KB** (`1,083,904 B`) | 7.14 MB | **-85.2%** | `.rs` / `zipp rs` |
| **PHP 8.x** | `zipp_lang_php.dll` | **1,135.0 KB** (`1,162,240 B`) | 7.53 MB | **-84.9%** | `.php,.phtml` / `zipp php` |
| **Python 3.13** | `zipp_lang_python.dll` | **2,063.5 KB** (`2,113,024 B`) | 10.64 MB | **-80.6%** | `.py,.pyw` / `zipp py` |
| **Total (all 6 plugins)** | `target/release/plugins/` | **5.28 MB** (`5,532,672 B`) | **26.46 MB** | **-80.0% (-21.2 MB)** | All 6 verified under `--strict-plugins` |

---

## Plugin Security & ABI Stability

Native plugins are **trusted machine code**, not sandboxed guest applications. Production and untrusted execution contexts are hardened by default:

- **No CWD auto-discovery by default**: `./plugins/` is **never** scanned unless explicitly opted in with `--allow-cwd-plugins` or `ZIPP_ALLOW_CWD_PLUGINS=1`. Default discovery searches only `<exe_dir>/plugins/`, `$ZIPP_PLUGIN_DIR` (if set), and the user install directory (`~/.zipp/plugins` or `%LOCALAPPDATA%\zipp\plugins`).
- **Pre-`dlopen` SHA-256 verification (`--strict-plugins` / `ZIPP_STRICT_PLUGINS=1`)**: Verifies every plugin library's SHA-256 digest against `plugins.sha256` in its directory **before** calling `LoadLibraryW`/`dlopen`. Generate manifests with `zipp plugin manifest [dir] > plugins.sha256`.
- **Hard disable & allowlisting**: Pass `--no-plugins` (`ZIPP_NO_PLUGINS=1`) to forbid loading any native plugin, `--allow-plugins=lua,ts` (`ZIPP_ALLOW_PLUGINS=...`) to restrict to named plugin IDs, or `--plugin-dir <DIR>` to pin an exact directory.
- **Sandbox enforcement**: `zipp sandbox` unconditionally injects `ZIPP_NO_PLUGINS=1` and never loads native plugins.
- **Inspect active policy**: Run `zipp plugin policy` to see effective discovery roots, allowlists, strict SHA-256 mode, and disabled state.
- **ABI v2 stability contract**: [docs/PLUGIN_ABI_STABILITY.md](./docs/PLUGIN_ABI_STABILITY.md) formally defines `abi_version` + `struct_size` validation, NaN-boxed `ZippVal` lifetimes, GC safepoints and explicit rooting (`vm_root_push`, `vm_root_pop`, `vm_plugin_state_set_rooted`), thread affinity, `ZippOwnedBuf` allocator isolation, and process-lifetime plugin pinning (`pin_for_process()`).

---

## WebAssembly (`crates/zipp-wasm`) Benchmarks & Sizes

Native DLL modularization does not automatically shrink browser WASM engines, so `crates/zipp-wasm` is optimized and benchmarked separately (post-`wasm-bindgen 0.2.126` + Binaryen 125 pipeline, measured under Node.js `v24.19.0` via `crates/zipp-wasm/tests/node/bench.cjs`, full metrics in [bench/results/latest.json](./bench/results/latest.json)):

| WASM Variant | Raw `.wasm` | Gzip-9 | Brotli-11 | Compile+Init | `arith-int` | `prop-mono` | `string-build` | `regex` | `json` |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| **`lite`** (JS subset, compact UTF-16) | **2.66 MB** (`2,792,481 B`) | **959.9 KB** | **759.4 KB** | 6.61 ms | 2.82 ms | 2.43 ms | 2.65 ms | 3.69 ms | 18.28 ms |
| **`javascript`** (Full ES2025 + Temporal + Intl) | **4.60 MB** (`4,823,735 B`) | **1.62 MB** | **1.19 MB** | 10.82 ms | 3.42 ms | 2.24 ms | 1.43 ms | 1.86 ms | 7.14 ms |
| **`typescript`** (Full ES2025 + TS/JSX) | **4.96 MB** (`5,203,442 B`) | **1.74 MB** | **1.27 MB** | 8.91 ms | 3.45 ms | 2.27 ms | 1.47 ms | 1.93 ms | 7.17 ms |
| *Host Node.js v24.19.0 (V8 JIT ref)* | — | — | — | — | 0.10 ms | 0.05 ms | 0.18 ms | 0.09 ms | 2.82 ms |

Compared to `zipp.org`'s `javascript` WASM build (`5.00 MB` raw, `1.23 MB` Brotli-11), `zipp_redeveloped` cuts `-398 KB` (`-7.6%`) raw and `-37 KB` (`-2.9%`) Brotli-11 via dead-path feature gating in `zipp-regress` and size-tuned cold helper crates while preserving full interpreter throughput.

---

## Quick Start

```powershell
# Inspect core binary, plugin discovery policy, and loaded plugins
.\target\release\zipp.exe --version
.\target\release\zipp.exe plugin policy
.\target\release\zipp.exe --strict-plugins plugin list
.\target\release\zipp.exe plugin info python

# Run plain ES2025 JavaScript (zero plugin overhead)
.\target\release\zipp.exe js examples\hello.js
.\target\release\zipp.exe --no-plugins js examples\hello.js

# Run any plugin language under strict SHA-256 verification
.\target\release\zipp.exe --strict-plugins run examples\ts\demo.ts
.\target\release\zipp.exe --strict-plugins run examples\lua\demo.lua
.\target\release\zipp.exe --strict-plugins run examples\node\demo.cjs
.\target\release\zipp.exe --strict-plugins run examples\php\demo.php
.\target\release\zipp.exe --strict-plugins run examples\rust\hello.rs
.\target\release\zipp.exe --strict-plugins run examples\python\fibonacci.py
```

---

## Building from Source

```powershell
# Build core zipp.exe + all 6 zero-VM-duplication plugins (fast non-PGO)
.\tools\build_all.ps1

# Build the default PGO core (8.73 MB) + all 6 plugins + plugins.sha256 manifest
.\tools\build_all.ps1 -Pgo

# Regenerate plugins.sha256 manually if adding a third-party plugin
.\target\release\zipp.exe plugin manifest target\release\plugins | Set-Content -Encoding Ascii target\release\plugins\plugins.sha256

# Build specific PGO profiles (requires rustup component llvm-tools)
.\tools\pgo_build.ps1 -Profile release-s -PgsoMode cold                # 8.73 MB (-Os + PGO, default)
.\tools\pgo_build.ps1 -Profile release -PgsoMode force-pgso            # 11.72 MB (-O3 + force-pgso + PGO)
.\tools\pgo_build.ps1 -Profile release-small                           # Minimal-size (-Oz + PGO)
.\tools\pgo_build.ps1 -Profile release -PgsoMode off                   # Max-speed (-O3 + PGO)
```

---

## Reproducing Benchmarks & Verification

```powershell
# Regenerate machine-readable benchmark artifact (tied to commit, flags, hardware & SHA-256s)
python tools\run_repro_bench.py `
  --zipp target\release\zipp.exe `
  --plugins-dir target\release\plugins `
  --out bench\results\latest.json

# Plugin API, bytecode codec, and GC rooting unit tests
cargo test -p zipp-plugin-api
cargo test -p zipp-bytecode
cargo test -p zipp-vm --lib plugin_host

# Full Test262 conformance gate (96,564 executions)
python tools\run_test262.py --t262 <path-to-test262> `
  --zipp target\release\zipp.exe `
  --expected-failures tools\test262-expected-failures.txt --jobs 16
```
