# ZIPP Redeveloped

A **lightweight, modular, plugin-extensible polyglot VM** redesigned from `zipp.org` to be **significantly smaller**, **faster than Node.js v24.19.0**, **modular by default**, and **99.999% Test262-conformant**.

See [ARCHITECTURE.md](./ARCHITECTURE.md) for the C-ABI v1 plugin specification, VM extension host design, and guide to authoring new language plugins.

---

## Highlights & Measured Results (Windows x86-64, Node.js v24.19.0)

| Metric | Original `zipp.org` (JS+PHP) | **`zipp_redeveloped` (Default `release-s` PGO)** | vs Original / Node.js |
|---|---:|---:|---|
| **Core `zipp.exe` size** | 14.96 MB | **8.67 MB** (incl. ZLZ1 Node ESM/CJS runtime) | **-42.1% smaller** (and **-66%** vs full polyglot) |
| **Cold startup** (`examples/hello.js`, paired) | 10.0 ms | **10.5 ms** (Node.js: 36.4 ms) | **3.5x faster than Node.js** |
| **`bench/real`** (13 workloads, 5-rep interleaved) | 0.571x Node | **0.565x Node (13/13 wins)** | **1.77x faster than Node.js**, faster than `zipp.org` |
| **`bench/hostile`** (17 workloads, 5-rep interleaved) | 0.655x Node | **0.638x Node (14/17 wins)** | **1.57x faster than Node.js**, faster than `zipp.org` |
| **`bench/apps`** (3 unmodified npm apps, 7-rep) | 1.19–2.10x wall | **1.14–2.14x wall** (`release` PGSO: **1.10–1.92x**) | 100% Node-identical output; `-O3` PGSO beats `zipp.org` 9/9 by **-6.1% to -8.3%** wall |
| **Test262 conformance** (`2e58f87d`, full `test/`) | 96,563 / 96,564 | **96,563 / 96,564 (99.999%)** | **0 unexpected failures, 0 skips** |
| **Language & runtime modularity** | Monolithic compile-time features | **6 dynamic C-ABI v1 plugins (`.dll`/`.so`)** | Lazy per-language load; 0.0 ms cost on plain JS |

All benchmark outputs verified **100% byte-for-byte identical** to Node.js v24.19.0.

### Application Benchmark (`bench/apps`, 7-rep interleaved, uncached `ZIPP_CACHE_DIR=""`)

Unmodified npm packages (`linkedom 0.18.15`, `defuddle 0.19.6`, `webforai 5.1.0`) processing a 22 KB article page (1 cold + 15 warm iterations; ratios are `engine / Node v24.19.0`):

| App | Engine | First | Warm | Wall | First/Node | Warm/Node | Wall/Node |
|---|---|---:|---:|---:|---:|---:|---:|
| `linkedom` | Node.js v24.19.0 | 5.69 ms | 1.09 ms | 307.5 ms | 1.00x | 1.00x | 1.00x |
| `linkedom` | Old `zipp.org` (14.96 MB) | 13.04 ms | 3.11 ms | 366.3 ms | 2.29x | 2.85x | 1.19x |
| `linkedom` | **`zipp_redeveloped` (8.67 MB `-Os` PGO)** | 14.05 ms | 3.00 ms | 351.4 ms | 2.47x | 2.75x | **1.14x** |
| `linkedom` | **`zipp_redeveloped` (11.77 MB `-O3` PGSO)** | 12.75 ms | 2.87 ms | 338.0 ms | **2.24x** | **2.63x** | **1.10x** |
| `defuddle` | Node.js v24.19.0 | 69.43 ms | 22.69 ms | 705.5 ms | 1.00x | 1.00x | 1.00x |
| `defuddle` | Old `zipp.org` (14.96 MB) | 128.29 ms | 59.71 ms | 1339.0 ms | 1.85x | 2.63x | 1.90x |
| `defuddle` | **`zipp_redeveloped` (8.67 MB `-Os` PGO)** | 140.22 ms | 59.22 ms | 1335.3 ms | 2.02x | 2.61x | **1.89x** |
| `defuddle` | **`zipp_redeveloped` (11.77 MB `-O3` PGSO)** | 126.84 ms | 55.19 ms | 1257.3 ms | **1.83x** | **2.43x** | **1.78x** |
| `webforai` | Node.js v24.19.0 | 58.74 ms | 16.46 ms | 604.5 ms | 1.00x | 1.00x | 1.00x |
| `webforai` | Old `zipp.org` (14.96 MB) | 133.11 ms | 54.13 ms | 1268.7 ms | 2.27x | 3.29x | 2.10x |
| `webforai` | **`zipp_redeveloped` (8.67 MB `-Os` PGO)** | 136.00 ms | 56.80 ms | 1291.1 ms | 2.32x | 3.45x | 2.14x |
| `webforai` | **`zipp_redeveloped` (11.77 MB `-O3` PGSO)** | 122.85 ms | 50.08 ms | 1163.5 ms | **2.09x** | **3.04x** | **1.92x** |

### Size / Speed Build Profile Frontier

Choose the exact trade-off you want via [tools/pgo_build.ps1](./tools/pgo_build.ps1):

| Profile | Size | `.text` / `.rdata` | `bench/real` (13) | `bench/hostile` (17) | Wins vs Node |
|---|---:|---:|---:|---:|---:|
| `release-small` + PGO (`-Oz`) | **7.11 MB** (-52.5%) | 5.93 MB / 1.03 MB | 0.630x | 0.681x | 23 / 28 |
| **`release-s` + PGO (`-Os`, default)** | **8.67 MB (-42.1%)** | **~7.3 MB / ~1.1 MB** | **0.565x** | **0.638x** | **27 / 30** |
| `release` + `--force-pgso` + PGO (`-O3`) | **11.77 MB** (-21.3%) | ~10.5 MB / ~1.1 MB | **0.506x** | **0.607x** | **27 / 28** |
| `release` + PGO max-speed (`-O3`) | 14.17 MB (-5.3%) | 13.00 MB / 1.03 MB | **0.489x** | **0.583x** | **28 / 28** |

---

## Modular Dynamic Plugins (`target/release/plugins/`)

Core `zipp.exe` ships **pure ES2025 + JIT + zero-dependency C-ABI v1 plugin host**. Every extra language and runtime plugs in dynamically from `plugins/`:

| Plugin | Library | Size | Architecture | Extensions / Commands |
|---|---|---:|---|---|
| **Lua 5.4** | `zipp_lang_lua.dll` | **150 KB** | Zero VM duplication (compiles onto core VM + JIT) | `.lua` / `zipp lua` |
| **Node.js Runtime** | `zipp_plugin_node.dll` | **369 KB** | Zero VM duplication (`ZLZ1`-compressed polyfills on core VM + JIT) | `.cjs` / `zipp node` |
| **TypeScript / JSX** | `zipp_lang_ts.dll` | **628 KB** | Zero VM duplication (full TS/TSX/JSX frontend on core VM + JIT) | `.ts,.mts,.cts,.tsx,.jsx` / `zipp ts` |
| **Rust** | `zipp_lang_rust.dll` | **6.97 MB** | Full Rust script, Cargo project & `#[test]` frontend | `.rs` / `zipp rs` |
| **PHP 8.x** | `zipp_lang_php.dll` | **7.36 MB** | Full PHP 8.x (HTML templates, OOP, SPL, GD, AES, OPcache) | `.php,.phtml` / `zipp php` |
| **Python 3.13** | `zipp_lang_python.dll` | **10.39 MB** | Full Python 3.13 (23 stdlib modules, `torch`, native JIT) | `.py,.pyw` / `zipp py` |

---

## Quick Start

```powershell
# Inspect core binary and discovered plugins
.\target\release\zipp.exe --version
.\target\release\zipp.exe plugin list
.\target\release\zipp.exe plugin info typescript

# Run plain ES2025 JavaScript (zero plugin overhead)
.\target\release\zipp.exe js examples\hello.js

# Run any plugin language directly or via extension/shebang auto-dispatch
.\target\release\zipp.exe run examples\ts\demo.ts
.\target\release\zipp.exe run examples\lua\demo.lua
.\target\release\zipp.exe run examples\node\demo.cjs
.\target\release\zipp.exe run examples\php\demo.php
.\target\release\zipp.exe run examples\rust\hello.rs
.\target\release\zipp.exe run examples\python\fibonacci.py
```

---

## Building from Source

```powershell
# Build core zipp.exe + all 6 plugins (fast non-PGO)
.\tools\build_all.ps1

# Build the PGO + PGSO core (8.30 MB default) + all 6 plugins
.\tools\build_all.ps1 -Pgo

# Build alternative PGO profiles (requires rustup component llvm-tools)
.\tools\pgo_build.ps1 -Profile release-small                           # 7.11 MB (-Oz + PGO)
.\tools\pgo_build.ps1 -Profile release-s -PgsoMode cold                # 8.30 MB (-Os + PGO, default)
.\tools\pgo_build.ps1 -Profile release -PgsoMode force-pgso            # 11.44 MB (-O3 + force-pgso + PGO)
.\tools\pgo_build.ps1 -Profile release -PgsoMode off                   # 14.17 MB (-O3 + PGO, 28/28 sweep)
```

---

## Verification Commands

```powershell
# Plugin API unit tests (C-ABI + ZLZ1 codec)
cargo test -p zipp-plugin-api

# Full Test262 conformance gate (96,564 executions)
python tools\run_test262.py --t262 <path-to-test262> `
  --zipp target\release\zipp.exe `
  --expected-failures tools\test262-expected-failures.txt --jobs 16
```
