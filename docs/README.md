# ZIPP documentation

[Download ZIPP v0.0.49](https://github.com/f2i-com/zipp.org/releases/tag/v0.0.49) · [Release notes](releases/0.0.49.md) · [Benchmarks](../bench/comparison/0.0.49.md) · [Playground](https://www.zipp.org/playground/)

## Start here

- **Run a script.** Follow the [installation guide](../README.md), then run `zipp js examples/hello.js` from the repository root. It prints `hello, world`.
- **Add another language.** Place the matching archive’s inner `plugins/` directory beside the executable. Run `zipp --strict-plugins plugin list` to inspect the installed plugins. [Try a command for each language](LANGUAGES.md#try-the-native-plugins).
- **Embed ZIPP in a web app.** [Choose an engine](PROFILES.md#browser-downloads), then follow the [embed kit example](../crates/zipp-wasm/embed-kit/README.md#quick-start). The kit includes the loader. Download the Wasm module separately.
- **Upgrade from v0.0.48.** Replace the CLI and plugin directory together, or update the browser loader and module URLs together. See the [JavaScript examples](CORRECTNESS.md#javascript-checks-for-v0049) and [published module sizes](PERFORMANCE.md#published-wasm-sizes).

## Guides and reference

| Document | What it covers |
|---|---|
| [`ARCHITECTURE.md`](ARCHITECTURE.md) | How ZIPP works: one modular C-ABI v2 plugin VM, six languages, from source text to machine code |
| [`PLUGIN_ABI_STABILITY.md`](PLUGIN_ABI_STABILITY.md) | The C-ABI v2 dynamic plugin contract, SHA-256 manifest verification (`--strict-plugins`), and host vtable |
| [`REFERENCE.md`](REFERENCE.md) | The technical reference: build and workspace, command-line goals, conformance, frontend design, runtime and object model, tiers, embedding |
| [Embed kit](../crates/zipp-wasm/embed-kit/README.md) | Loading the WebAssembly engines and sandboxing programs: permissions, limits, Workers |
| [WebAssembly engines](../crates/zipp-wasm/README.md) | The engines' API, variants, host channels and resource limits |
| [`PROFILES.md`](PROFILES.md) | Which build to use: the modular JIT CLI, the hardened native runner, the WebAssembly engines |
| [`PERFORMANCE.md`](PERFORMANCE.md) | v0.0.49 application measurements, published Wasm sizes and historical comparisons with Node, Bun, Deno and QuickJS |
| [`CORRECTNESS.md`](CORRECTNESS.md) | Test262 and language coverage |
| [`GPU.md`](GPU.md) | Dynamic `zipp_plugin_gpu` (wgpu WebGPU) for native CLI, Torch on the browser GPU, the GPU lab, GPU graphs from JavaScript and Python |
| [`NODE.md`](NODE.md) | Running Node programs: Node's globals, npm packages, CommonJS, the core modules |
| [`python/RUNNING.md`](python/RUNNING.md) | Running Python projects |
| [`python/FRONTEND.md`](python/FRONTEND.md) | Python on ZIPP: scope, integration contract, compiler and runtime |
| [`python/TORCH_COMPATIBILITY.md`](python/TORCH_COMPATIBILITY.md) | The supported `torch` surface |
| [`PHP.md`](PHP.md) | PHP 8.x scripts, templates, arrays, classes and browser hosting |
| [`RUST.md`](RUST.md) | Rust scripts, Cargo projects, tests and HTTP applications |
| [`LANGUAGES.md`](LANGUAGES.md) | How the languages share one engine via C-ABI v2 plugins and shared bytecode (`zipp-bytecode`), adding a language |
| [`LANGUAGE_INTEROP.md`](LANGUAGE_INTEROP.md) | Opt-in Python / JavaScript interoperability |
| [`DEVELOPMENT.md`](DEVELOPMENT.md) | Building, local verification, measuring a change, working rules |
| [`PERF_ROADMAP.md`](PERF_ROADMAP.md) | The current performance board and open targets |
| [`releases/`](releases/) | Release notes, one file per version |
| [`../bench/README.md`](../bench/README.md) | Benchmark suites, publication rules, the PGO boundary |
| [`../SECURITY.md`](../SECURITY.md) | Security model and reporting |
| [`archive/`](archive/README.md) | Dated history: the [previous README](archive/README-through-0.0.25.md), session logs, the experiment ledger, validation records, audits, design studies |

`assets/` holds the images and video the README and landing page use.