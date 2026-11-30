# ZIPP documentation

ZIPP, the Zippy Interpreter for Polyglot Programming, is a portable polyglot
runtime: one modular virtual machine for JavaScript, TypeScript, Python 3.13, PHP 8.x, Rust, and Lua 5.4 today. The
[root README](../README.md) is the short introduction and download guide.
Everything else:

| Document | What it covers |
|---|---|
| [`ARCHITECTURE.md`](ARCHITECTURE.md) | How ZIPP works: one modular C-ABI v2 plugin VM, six languages, from source text to machine code |
| [`PLUGIN_ABI_STABILITY.md`](PLUGIN_ABI_STABILITY.md) | The C-ABI v2 dynamic plugin contract, SHA-256 manifest verification (`--strict-plugins`), and host vtable |
| [`REFERENCE.md`](REFERENCE.md) | The technical reference: build and workspace, command-line goals, conformance, frontend design, runtime and object model, tiers, embedding |
| [Embed kit](../crates/zipp-wasm/embed-kit/README.md) | Loading the WebAssembly engines and sandboxing programs: permissions, limits, Workers |
| [WebAssembly engines](../crates/zipp-wasm/README.md) | The engines' API, variants, host channels and resource limits |
| [`PROFILES.md`](PROFILES.md) | Which build to use: the modular JIT CLI, the hardened native runner, the WebAssembly engines |
| [`PERFORMANCE.md`](PERFORMANCE.md) | Release v0.0.44 benchmarks (matched apps, 4-way interpreter vs V8 `--jitless`, PGO+PGSO, WASM) and the canonical captures against Node, Bun, Deno and QuickJS |
| [`CORRECTNESS.md`](CORRECTNESS.md) | Test262 and language coverage |
| [`GPU.md`](GPU.md) | Dynamic `zipp_plugin_gpu` (wgpu WebGPU) for native CLI, Torch on the browser GPU, the GPU lab, GPU graphs from JavaScript and Python |
| [`NODE.md`](NODE.md) | Running Node programs: Node's globals, npm packages, CommonJS, the core modules |
| [`python/RUNNING.md`](python/RUNNING.md) | Running Python projects |
| [`python/FRONTEND.md`](python/FRONTEND.md) | Python on ZIPP: scope, integration contract, compiler and runtime |
| [`python/TORCH_COMPATIBILITY.md`](python/TORCH_COMPATIBILITY.md) | The supported `torch` surface |
| [`PHP.md`](PHP.md) | PHP 8.x on ZIPP: dual-mode templates, CoW arrays, OOP, pure-Rust GD/AES, built-in HTTP SAPI server & Worker Mode |
| [`RUST.md`](RUST.md) | Rust on ZIPP: scripts, `#[test]` runner, `async`/`await`, `serde_json`, TCP & HTTP/1.1 backend Worker Server |
| [`LANGUAGES.md`](LANGUAGES.md) | How the languages share one engine via C-ABI v2 plugins and shared bytecode (`zipp-bytecode`), adding a language |
| [`LANGUAGE_INTEROP.md`](LANGUAGE_INTEROP.md) | Opt-in Python / JavaScript interoperability |
| [`DEVELOPMENT.md`](DEVELOPMENT.md) | Building, local verification, measuring a change, working rules |
| [`PERF_ROADMAP.md`](PERF_ROADMAP.md) | The current performance board and open targets |
| [`releases/`](releases/) | Release notes, one file per version |
| [`../bench/README.md`](../bench/README.md) | Benchmark suites, publication rules, the PGO boundary |
| [`../SECURITY.md`](../SECURITY.md) | Security model and reporting |
| [`archive/`](archive/README.md) | Dated history: the [previous README](archive/README-through-0.0.25.md), session logs, the experiment ledger, validation records, audits, design studies |

`assets/` holds the images and video the README and landing page use.