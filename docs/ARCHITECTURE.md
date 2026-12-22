# How ZIPP works

## Python and JavaScript inside one VM

Enable the `python-js-interop` feature on `zipp-vm` for trusted projects
that need JavaScript evaluation from Python. The release plugin uses the
standard Python feature set.

```python
import javascript
print(javascript.eval("[1, 2, 3].map(x => x * 2)"))  # [2, 4, 6]
```

This uses Zipp's own JavaScript evaluator in the **same VM instance**, with copied
lists, dictionaries and scalar results. `from js import eval` is also available.
It is opt-in because JavaScript shares VM globals with the Python runtime.
There are no live cross-language object proxies or JavaScript `.py` imports yet.
See the [build instructions and contract](LANGUAGE_INTEROP.md).

## How it works

Follow a program from source text to running code. Zipp's lexers and parsers
(for JavaScript, TypeScript, Python 3.13, PHP 8.x, Rust and Lua 5.4), bytecode compilers,
NaN-boxed register VM, garbage collector, inline caches and native JITs are
implemented here, so you can explore each stage in one codebase.

```mermaid
flowchart LR
    A[JS / TS / Python / PHP / Rust / Lua source] --> B[Language lexer & parser]
    B --> C[Shared register bytecode]
    C --> D[Interpreter]
    D --> E[Hot-loop OSR]
    D --> F[Whole-function JIT]
    E --> G[x86-64 native code]
    F --> G
    D <--> H[GC, shapes, inline caches]
    G <--> H
```

x86-64 has the mature function, OSR, helper, inline-cache, integer, double, and
guarded reducer tiers (plus `ZIPP_PERF_MAP=1` Linux perf-map output with
sanitized JS function labels as of v0.0.40). ARM64 and Armv7 run the
interpreter. An [experimental ARM64 JIT](REFERENCE.md#arm64) is in the source
but not in the downloads. The Wasm
engines and the separately built native sandbox use the `safe-sandbox`
profile. See [execution profiles](PROFILES.md) for the differences.

## Native PHP and Python plugins

In v0.0.50, both plugins enable `precompile-runtime`
by default. Their [build helper](../plugins/runtime_seed.rs) compiles the
fixed JavaScript runtime into compressed bytecode. At startup the plugin
loads the global metadata and the entry point, then compiles the user's
program. It copies the remaining runtime functions directly into the
output and restores their source text from the bundled JavaScript. Each
build checks that this produces the same bytes as the ordinary compiler.
The host validates the complete ZBC before execution.

This trades a larger plugin for less startup work. Only the build script
depends on `zipp-vm`. The CLI's VM executes the program.

Building either plugin with `--no-default-features` leaves runtime
compilation to the host. This choice is independent of the CLI's
[`python-ops` feature](python/FRONTEND.md#native-plugin-execution).

## Workspace map

| Path | Purpose |
|---|---|
| [`crates/zipp-vm`](../crates/zipp-vm) | Core ES2025 VM, compiler, bytecode, interpreter, GC, JITs, C-ABI plugin host, and language parsers under `src/lang/`. |
| [`crates/zipp-bytecode`](../crates/zipp-bytecode) | Shared register bytecode format (`.zbc`) and serializer used by the VM and all plugins. |
| [`crates/zipp-plugin-api`](../crates/zipp-plugin-api) | Zero-dependency C-ABI v2 dynamic plugin contract, loader, and SHA-256 manifest verifier. |
| [`crates/zipp-cli`](../crates/zipp-cli) | Lean `zipp` CLI binary, dynamic plugin dispatcher (`js`/`mjs`/`ts`/`py`/`php`/`rs`/`lua`/`gpu`), and standalone `zipp sandbox`. |
| [`plugins/`](../plugins) | Dynamic C-ABI v2 plugins (`zipp-lang-ts`, `zipp-lang-python`, `zipp-lang-php`, `zipp-lang-rust`, `zipp-lang-lua`, `zipp-plugin-node`, `zipp-plugin-gpu` + `zipp-plugin-gpu-core`). |
| [`crates/zipp-regress`](../crates/zipp-regress) | Project-maintained ECMAScript regex engine, UTF-16 prefiltering, and conformance fixes. |
| [`crates/zipp-wasm`](../crates/zipp-wasm/README.md) | Browser/Worker WebAssembly engines (`javascript`, `lite`, `typescript`, `python`, `php`, `rust`), `addAppBridge` plugins, and embed kit. |
| [`zipp-pyparse`](../crates/zipp-vm/src/lang/python/parser) | Zipp's zero-unsafe Python 3.13 lexer, arena syntax tree, and parser. |
| [`zipp-phpparse`](../crates/zipp-vm/src/lang/php/parser) | Zipp's zero-unsafe dual-mode HTML + PHP 8.x lexer and parser. |
| [`zipp-rsparse`](../crates/zipp-vm/src/lang/rust/parser) | Zipp's zero-unsafe Rust 2021/2024 lexer, AST, and parser. |
| [`crates/zipp-sandbox`](../crates/zipp-sandbox/README.md) | Separately resolved hardened native runner (`#![forbid(unsafe_code)]`, no JIT, no plugins). |
