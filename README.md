<p align="center">
  <img src="docs/assets/zipp-hero.svg" alt="ZIPP: Zippy Interpreter for Polyglot Programming. Portable Polyglot Runtime." width="100%">
</p>

<h1 align="center">ZIPP</h1>

<p align="center">
  <strong>Zippy Interpreter for Polyglot Programming</strong><br>
  A portable, modular polyglot runtime: one fast virtual machine for JavaScript, TypeScript, Python, PHP 8.x, Rust and Lua.
</p>

<p align="center">
  <a href="https://www.zipp.org/">Website</a> ·
  <a href="https://www.zipp.org/playground/">Playground</a> ·
  <a href="#get-zipp">Download</a> ·
  <a href="#performance">Benchmarks</a> ·
  <a href="#embed-it-in-a-web-page-or-nodejs">Embed</a> ·
  <a href="docs/README.md">Docs</a> ·
  <a href="https://www.zipp.org/journal/">Journal</a>
</p>

---

**[ZIPP v0.0.50](https://github.com/f2i-com/zipp.org/releases/tag/v0.0.50) · 15 December 2026**

The native Python, PHP and Rust plugins now precompile their bundled runtimes.
This release also improves Python dictionary and string operations, PHP loops and Rust collections.
**Python scripts run from disk can now write project files.** Review the [project guide](docs/python/RUNNING.md#running-a-project) before upgrading.

[Release notes](docs/releases/0.0.50.md) · [Benchmarks](bench/README.md) · [Run examples in your browser](https://www.zipp.org/playground/)

**ZIPP compiles every language it supports into one shared register bytecode and runs it
on one virtual machine, written in Rust.** JavaScript, TypeScript, Python, PHP 8.x,
Rust and Lua programs run on the same engine, with the same sandbox, the same limits and the
same embedding API, wherever that engine goes: a lean native CLI with dynamic C-ABI v2
language & GPU plugins on Windows and Linux, a Rust library, or WebAssembly in browsers,
Node.js, Deno and Bun.

**Languages today: JavaScript (with TypeScript and JSX), Python 3.13, PHP 8.x, Rust and Lua 5.4.**

- **JavaScript** is complete and modern: ES2025, passing **99.999% of test262**: 96,563 / 96,564 executions of the official conformance suite,
  unmodified (pinned to `2e58f87d83`).
- **TypeScript and TSX** run as they are: the parser reads the
  types and drops them, and lowers `enum`, `namespace`, parameter
  properties and JSX as tsc emits them, with no transpile step.
- **Python 3.13** compiles straight to ZIPP bytecode (no CPython inside), with
  `async`/`await`, `except*`, PEP 695 type parameters, 23 Apache-2.0 stdlib
  modules added in v0.0.38 (`html.parser`, `urllib`, `datetime`, `tomllib`,
  `unittest`, `logging`, `zlib`/`ZIP_DEFLATED`, etc.), raw byte-for-byte CLI
  stdout/stderr streaming past 64 KiB, native x86-64 JIT fast paths,
  unmodified `html2text`/`markdownify`/`beautifulsoup4`/`PyYAML` support, and a bundled
  `torch` subset for tensors, autograd and training.
- **PHP 8.x** compiles directly into ZIPP bytecode with dual-mode HTML
  templates, CoW arrays, OOP/traits/enums/attributes/Reflection, Composer PSR-4
  autoloading (verified across Laravel 11, Slim 4 and CakePHP 5), pure-Rust GD
  image processing (PNG/JPEG/WebP/GIF) and OpenSSL AES (`AES-128/256-CBC/CTR/GCM`),
  `glob`, selective x86-64 JIT and disk OPcache. The native v0.0.50 plugin runs
  scripts and templates. The browser WebAssembly module supports `PhpApp` and
  `PDO`/`mysqli` over host SQL bridges ([PHP on ZIPP](docs/PHP.md)).
- **Rust** runs scripts, multi-file Cargo projects, `#[test]` suites, and
  HTTP/1.1 Axum/SQLx backend servers directly on the ZIPP VM and native JIT
  with zero external `rustc`/`cargo` invocation, plus a browser WebAssembly
  module ([Rust on ZIPP](docs/RUST.md)).
- **Lua 5.4** runs via a standalone 150 KB dynamic plugin (`zipp_lang_lua`)
  compiling directly onto ZIPP's shared bytecode, VM and JIT.

The virtual machine is built to take more languages: each native frontend ships
as a zero-VM-duplication C-ABI v2 dynamic plugin (`plugins/`) that compiles to
ZIPP bytecode and executes on the single host VM and JIT
([how a language plugs in](docs/LANGUAGES.md), [plugin ABI stability](docs/PLUGIN_ABI_STABILITY.md)).

## Why ZIPP

| | |
| --- | --- |
| **One VM, many languages** | JavaScript, TypeScript, Python, PHP 8.x, Rust and Lua share one runtime, one object model and one garbage collector. Write the part that suits each language in that language. |
| **Performance** | A register VM with inline caches and a native JIT on x86-64 and Arm64. [Compare both Windows releases with Node.js](#performance) or [explore the wider suites](docs/PERFORMANCE.md). |
| **Correct** | 99.999% of the pinned test262 corpus, unmodified; the one failure is a documented upstream expectation. [Correctness](docs/CORRECTNESS.md) |
| **Sandboxed by default** | Embedded programs reach nothing you have not allowed: no storage, files, network or host functions until you grant each one, with step and time limits. Powers multi-VM browser app containers like [SoftN](https://softn.com) and [FormLogic](https://formlogic.com) ([live container demo](https://www.zipp.org/container-demo/)). |
| **Portable** | Windows (x86-64), Linux (x86-64, arm64, armv7), and WebAssembly for every browser and server runtime. One `.wasm` file per engine. |

## Get ZIPP

Every [release](https://github.com/f2i-com/zipp.org/releases) publishes plain
files, checksummed in its `SHA256SUMS`:

| File | What it is |
| --- | --- |
| `zipp-0.0.50-windows-x86_64-portable.exe` | Windows command line (lean ES2025 core + JIT + C-ABI v2 plugin loader). Run it from anywhere. |
| `zipp-0.0.50-windows-x86_64-installer.msi` | The same, installed for your user and added to `PATH` (no administrator rights needed). |
| `zipp-0.0.50-windows-x86_64-plugins.zip` | Dynamic C-ABI v2 plugins (`ts`, `py`, `php`, `rs`, `lua`, `node`, `gpu`) + `plugins.sha256` manifest. Extract `plugins/` beside `zipp.exe`. |
| `zipp-0.0.50-linux-x86_64`, `-linux-arm64`, `-linux-armv7` | Linux command line for x86-64, 64-bit Arm and 32-bit Arm (hard float), built against glibc 2.35. |
| `zipp-0.0.50-linux-<arch>-plugins.tar.gz` | Dynamic C-ABI v2 plugins and `plugins.sha256`. The GPU plugin is included on x86-64 and Arm64 only. |
| `zipp-0.0.50-javascript.wasm` | The JavaScript engine for browsers and server runtimes. |
| `zipp-0.0.50-javascript-typescript.wasm` | The same with TypeScript and TSX. |
| `zipp-0.0.50-javascript-lite.wasm` | The same without `Intl` and `Temporal`, built for size. |
| `zipp-0.0.50-javascript-python.wasm` | JavaScript and Python, with torch built in. |
| `zipp-0.0.50-javascript-python-base.wasm` + `zipp-0.0.50-torch-package.wasm` | JavaScript and Python, with torch as a separate add-on. |
| `zipp-0.0.50-javascript-php.wasm` | JavaScript and PHP 8.x, with `PhpApp` SAPI and SQL bridge support. |
| `zipp-0.0.50-javascript-rust.wasm` | JavaScript and Rust, with Axum/SQLx worker-boot support. |
| `zipp-0.0.50-<engine>.wasm.br` | Each of those `.wasm` files compressed with Brotli: about a quarter of the size. Serve it with `Content-Encoding: br` (the browser decodes it); the plain `.wasm` is the default. |
| `zipp-0.0.50-wasm-embed-kit.zip` | `zipp.mjs`, the one file that loads and sandboxes any of the `.wasm` engines, with types, examples and docs. |

**Windows** (PowerShell):

```powershell
$version = '0.0.50'
Invoke-WebRequest "https://github.com/f2i-com/zipp.org/releases/download/v$version/zipp-$version-windows-x86_64-portable.exe" -OutFile zipp.exe
.\zipp.exe js .\app.js
```

Or download and open `zipp-0.0.50-windows-x86_64-installer.msi`, then use
`zipp` in a new terminal.

**Linux**:

```sh
version=0.0.50
arch=x86_64   # or arm64, armv7
curl -fL -o zipp "https://github.com/f2i-com/zipp.org/releases/download/v$version/zipp-$version-linux-$arch"
chmod +x zipp
./zipp js app.js
```

## Run programs

For TypeScript, Python, PHP, Rust, Lua or GPU support, extract the matching
`plugins` archive beside the executable. Keep the `plugins/` directory and its
`plugins.sha256` file together. The commands below assume `zipp` is on your
`PATH` and the example files are available from a checkout.

```sh
zipp js app.js                                     # a JavaScript script
zipp mjs app.mjs                                   # a JavaScript module (import/export, top-level await)
zipp app.ts                                        # TypeScript, or app.tsx / app.jsx
zipp py examples/python/project/main.py           # pass the Python entry file
zipp php app.php                                   # a PHP 8.x script or template
zipp php -r 'echo 6 * 7;'                          # print 42
zipp rs examples/rust/issue_tracker                # a Rust script or Cargo project directory
zipp rs --test examples/rust/hello.rs              # run Rust tests
zipp lua examples/lua/demo.lua                     # Lua 5.4 via zipp_lang_lua plugin
zipp gpu probe                                     # probe native WebGPU hardware via zipp_plugin_gpu
zipp --strict-plugins plugin list                  # verify plugins.sha256 and list installed plugins
zipp --help
```

### Modular dynamic plugins (C-ABI v2)

The native `zipp` CLI keeps only the ES2025 VM, JIT, and zero-dependency C-ABI v2
loader in the core binary — running `zipp js` touches zero plugins and imports
zero GPU system DLLs. Language frontends (`ts`, `py`, `php`, `rs`, `lua`),
Node runtime helpers (`node`), and the `wgpu` WebGPU accelerator (`gpu`) load on
demand from `<exe_dir>/plugins/`:

- `--strict-plugins` / `ZIPP_PLUGIN_STRICT=1` enforces SHA-256 verification
  against `plugins/plugins.sha256` before `LoadLibraryW`/`dlopen` and restricts
  discovery to trusted directories.
- `--no-plugins` / `ZIPP_NO_PLUGINS=1` (also hard-set in `zipp sandbox`)
  disables all native plugin loading unconditionally.
- `zipp plugin manifest <dir>` generates a `plugins.sha256` integrity manifest.

`zipp app.js` (and `.mjs`, `.ts`, `.tsx`) runs a program the way `node`
does: with Node's globals, npm packages from `node_modules`, CommonJS and
the core modules most packages reach for ([what is there](docs/NODE.md));
`ZIPP_NO_NODE=1` gives the plain ECMAScript environment. `WebAssembly` is
there too, compiled to machine code by Wasmtime in the 64-bit command lines.

The native command line uses its JIT on x86-64 and runs the program as
trusted code. To run code you do not trust natively, build the separate
hardened runner, [`zipp-sandbox`](crates/zipp-sandbox/README.md): no JIT, no
`unsafe` code, and enforced instruction, heap, output and wall-clock limits.

## Embed it in a web page or Node.js

You need two files from the [release](https://github.com/f2i-com/zipp.org/releases/tag/v0.0.50):

1. **One engine `.wasm`.** Pick the smallest that runs your language:

   | You need | Download |
   | --- | --- |
   | JavaScript, smallest (no `Intl`, no `Temporal`) | `zipp-0.0.50-javascript-lite.wasm` |
   | JavaScript, complete | `zipp-0.0.50-javascript.wasm` |
   | JavaScript and TypeScript | `zipp-0.0.50-javascript-typescript.wasm` |
   | JavaScript and Python | `zipp-0.0.50-javascript-python-base.wasm` |
   | JavaScript and Python with torch | `zipp-0.0.50-javascript-python.wasm`, or the `-base` engine plus `zipp-0.0.50-torch-package.wasm` when only some pages need torch |
   | JavaScript and PHP 8.x | `zipp-0.0.50-javascript-php.wasm` |
   | JavaScript and Rust | `zipp-0.0.50-javascript-rust.wasm` |

2. **`zipp.mjs`**, the loader, from
   [`zipp-0.0.50-wasm-embed-kit.zip`](https://github.com/f2i-com/zipp.org/releases/download/v0.0.50/zipp-0.0.50-wasm-embed-kit.zip).
   It loads any of the engines.

Put both next to your page, serve the folder over HTTP (`python -m http.server`
or `npx serve`; a page opened as `file://` cannot load modules), and start
with nothing allowed:

```js
import { loadZipp } from "./zipp.mjs";

const zipp = await loadZipp("./zipp-0.0.50-javascript.wasm");
const sandbox = await zipp.createSandbox();       // nothing is permitted
try {
  const { output } = await sandbox.run('console.log("Hello from ZIPP")');
  console.log(output);                            // ["Hello from ZIPP"]
} finally {
  await sandbox.close();
}
```

For Python, load a `-python` engine and pass `{ language: "python" }` to
`createSandbox`. For full-stack PHP 8.x or Rust backends in the browser, load
`zipp-0.0.50-javascript-php.wasm` (`PhpApp` SAPI + `PDO`/`mysqli`) or
`zipp-0.0.50-javascript-rust.wasm` (Axum/SQLx worker-boot) and attach host
capabilities through composable `addAppBridge(namespace, bridge)` plugins (for
example XDB SQLite), sharing the guest VM's instruction budget without expanding
the audited 51-function WASM import surface. Then grant only what the program
needs, one permission at a time:

```js
const sandbox = await zipp.createSandbox({
  limits: { instructions: 50_000_000, timeoutMs: 5000 },
  permissions: { network: ["https://api.example.com/"] },   // fetch() may reach this origin only
});
```

**What a sandbox does.**

- **Each sandbox is one program in its own engine and its own Worker** (a
  worker thread in Node). The program cannot see your page, its DOM,
  `localStorage` or cookies, or Node's `process`, `require` and file system.
- **Everything outside it is denied until you grant it.** JavaScript
  programs can be given private storage (`storage`), a map of files
  (`files`), `fetch` to listed URLs (`network`) and functions you choose
  (`host`). Python programs, in this release, can be given only `files`,
  which become their importable modules.
- **Three kinds of limit, enforced in different places.** The step budget
  (`limits.instructions`, 50 million by default) is counted inside the engine
  and stops runaway computation anywhere. The time limit (`limits.timeoutMs`,
  30 seconds by default) is enforced from outside by ending the Worker, so it
  needs the default isolation: with `isolate: false` the program runs on your
  thread, and only the step budget can stop a loop. Memory, string, output
  and nesting ceilings are fixed in the engine (`zipp.profile.limits` lists
  them).
- **Network access is an allowlist.** List origins
  (`"https://api.example.com"`) or URL prefixes
  (`"https://example.com/data/"`); `network: true` allows any http(s) URL.
  Either way, requests carry no cookies or credentials, the Fetch standard's
  forbidden headers are dropped, a redirect fails unless you allow redirects
  (and then only to listed URLs), and each request has a time and size limit.
- **`zipp.run(code)` is not a sandbox.** It runs the program on the calling
  thread with nothing permitted and the default step budget, but with no
  Worker and no time limit: use it for trusted code and quick checks, and
  `createSandbox()` for anything else.

This is layered protection, not a guarantee: WebAssembly's memory isolation,
an engine built without `unsafe` code or a JIT, default-deny capabilities, a
Worker per program, and limits. Keep your page's Content-Security-Policy (the
loader needs `script-src 'self' blob: 'wasm-unsafe-eval'` and
`worker-src 'self' blob:`), and read [SECURITY.md](SECURITY.md) for the
threat model. The [embed kit guide](crates/zipp-wasm/embed-kit/README.md) has
every option, the [WebAssembly engine reference](crates/zipp-wasm/README.md)
the engine's full API, and [embedding](docs/REFERENCE.md#embedding) the Rust
API.

## Python, torch and the GPU

The Python frontend runs folders of modules, a bundled `torch` subset (eager
CPU tensors, autograd, training) and, experimentally, `torch.compile` onto the
browser's WebGPU or WebGL2, WebAssembly SIMD kernels, or a native GPU through
wgpu. Try it in the [playground](https://www.zipp.org/playground/); the
[GPU guide](docs/GPU.md), [running Python](docs/python/RUNNING.md),
[Python frontend](docs/python/FRONTEND.md) and
[torch compatibility](docs/python/TORCH_COMPATIBILITY.md) pages have the
detail.

## Performance

The [15 December 2026 report](bench/comparison/0.0.50.md) compares the
published Windows x86-64 downloads on the same desktop. Both releases
used their own plugins. Background load varied, so small differences
may change on another run.

### Python, PHP and Rust

Speeds below compare v0.0.50 with each reference. A speed of 2× means
the program took half as long. Each program has equal weight.

| Language | Reference | Programs | Work speed | Work wins | Launch to exit speed | Launch to exit wins |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Python | CPython 3.13.14 | 36 | 2.36× | 34/36 | 1.28× | 34/36 |
| PHP | PHP 8.4.15 `-n` | 4 | 4.65× | 4/4 | 2.73× | 4/4 |
| Rust | ZIPP v0.0.49 | 8 | 4.66× | 8/8 | 2.84× | 8/8 |

The [Python and PHP tests](bench/homepage/README.md) also measured startup
separately. Python printed a line and exited in 63.8 ms versus CPython’s
73.5 ms. PHP took 32.4 ms versus 37.5 ms in the native CLI. Integer summation
had a large effect on the four-program PHP average. [Optimized native Rust](bench/rust/README.md)
led ZIPP by 12.52× on timed work and 3.21× including startup.

### JavaScript applications

In the [13-script comparison](bench/homepage/README.md#javascript), ZIPP had
lower launch-to-exit medians than Node.js on all 13. Its speed relative to
Node was 1.56× on the ten main scripts and 2.08× including three diagnostics.
The npm applications below do more work in each process.

Median milliseconds per warm call across six fresh processes per engine,
each with one first call and 100 timed warm calls. Lower is better.

| Application | v0.0.49 | v0.0.50 | Node.js 24.19.0 | Time vs v0.0.49 | Time vs Node.js |
| --- | ---: | ---: | ---: | ---: | ---: |
| LinkeDOM | 1.410 | 1.391 | 1.215 | −1.36% | +14.44% |
| Defuddle | 39.533 | 38.105 | 29.500 | −3.61% | +29.17% |
| WebforAI | 64.492 | 57.394 | 41.670 | −11.00% | +37.73% |

Compared with v0.0.49, all three apps took less time per warm call and
from launch to exit. Node led on first and warm calls. ZIPP finished the
complete LinkeDOM process in 498 ms versus Node’s 629 ms.

[First calls and whole processes](bench/comparison/0.0.50.md#web-applications) ·
[Raw timings](bench/comparison/0.0.50-apps.json) ·
[Node, Bun, Deno and QuickJS](bench/comparison/0.0.50.md#javascript-runtimes)

### WebAssembly downloads

| Engine | v0.0.49 bytes | v0.0.50 bytes | v0.0.49 Brotli | v0.0.50 Brotli |
| --- | ---: | ---: | ---: | ---: |
| JavaScript Lite | 2,582,607 | 2,582,881 | 786,666 | 786,531 |
| JavaScript Full | 4,301,317 | 4,302,764 | 1,242,528 | 1,243,383 |

[All eight downloads](docs/PROFILES.md#browser-downloads) ·
[Peak memory](bench/comparison/0.0.50.md#peak-memory) ·
[558-case comparison](bench/comparison/0.0.50.md#broader-comparison)

## How it is built

```mermaid
flowchart LR
    JS[JavaScript / TypeScript] --> B[Shared register bytecode]
    PY[Python 3.13] --> B
    PHP[PHP 8.x] --> B
    RS[Rust] --> B
    LUA[Lua] --> B
    B --> VM[Interpreter]
    VM --> JIT[Native JIT: x86-64, arm64]
    VM <--> RT[One runtime: objects, GC, inline caches]
    VM --> E[CLI · Rust library · WebAssembly]
```

| Path | What it holds |
| --- | --- |
| [`crates/zipp-vm`](crates/zipp-vm) | Core ES2025 VM: parser, compiler, bytecode, interpreter, GC, JITs, C-ABI plugin host, and language parsers under `src/lang/`. |
| [`crates/zipp-bytecode`](crates/zipp-bytecode) | Shared register bytecode format (`.zbc`) and serializer used by the VM and all plugins. |
| [`crates/zipp-plugin-api`](crates/zipp-plugin-api) | Zero-dependency C-ABI v2 plugin contract, loader, and SHA-256 manifest verifier. |
| [`crates/zipp-cli`](crates/zipp-cli) | Lean `zipp` CLI binary + dynamic plugin dispatcher + standalone `zipp sandbox`. |
| [`plugins/`](plugins) | Dynamic C-ABI v2 plugins (`zipp-lang-ts`, `zipp-lang-python`, `zipp-lang-php`, `zipp-lang-rust`, `zipp-lang-lua`, `zipp-plugin-node`, `zipp-plugin-gpu` + `zipp-plugin-gpu-core`). |
| [`crates/zipp-wasm`](crates/zipp-wasm/README.md) | The WebAssembly engines and the [embed kit](crates/zipp-wasm/embed-kit/README.md). |
| [`crates/zipp-sandbox`](crates/zipp-sandbox/README.md) | Separately resolved hardened native runner (`#![forbid(unsafe_code)]`, no JIT, no plugins). |
| [`crates/zipp-regress`](crates/zipp-regress) | Project-maintained ECMAScript regular-expression engine. |

[How ZIPP works](docs/ARCHITECTURE.md) follows a program from source to
machine code.

## Build from source

```sh
git clone https://github.com/f2i-com/zipp.org.git zipp
cd zipp
cargo build --locked --release -p zipp-cli
./target/release/zipp js app.js
```

To build the core CLI together with all 7 dynamic plugins and `plugins/plugins.sha256` on Windows:

```powershell
.\tools\build_all.ps1
.\target\release\zipp.exe --strict-plugins plugin list
```

You need stable Rust (releases build with 1.92) and a C toolchain (the MSVC Build
Tools on Windows). [Development](docs/DEVELOPMENT.md) covers the tests,
benchmarks and the WebAssembly build; `crates/zipp-wasm/embed-kit/build-release.sh`
builds every WebAssembly release file locally.

## Documentation

| | |
| --- | --- |
| [Docs index](docs/README.md) | Everything, in one list |
| [Reference](docs/REFERENCE.md) | Architecture, language support, embedding, the CLI |
| [PHP on ZIPP](docs/PHP.md) | PHP 8.x plugin, templates, framework tests and browser hosting |
| [Rust on ZIPP](docs/RUST.md) | Rust frontend, Cargo projects, `#[test]` runner, Axum/SQLx worker server |
| [Execution profiles](docs/PROFILES.md) | Which build to use for trusted and untrusted code |
| [Security](SECURITY.md) | The threat model and how to report a problem |
| [Release notes](docs/releases/) | What changed in each version |
| [Archive](docs/archive/README.md) | History, including the [previous README](docs/archive/README-through-0.0.25.md) |

## Contributing

Bug reports with a small example, the expected output and your ZIPP version
are the most useful contribution. Browse the
[issues](https://github.com/f2i-com/zipp.org/issues) or the
[performance roadmap](docs/PERF_ROADMAP.md), and see
[Development](docs/DEVELOPMENT.md) before changing the engine: keep output
exact, measure every optimization, and report what did not work too.

## License

[Apache-2.0](LICENSE-APACHE).
