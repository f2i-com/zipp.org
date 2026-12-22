# zipp-wasm

A persistent ZIPP VM for browser hosts, over `wasm-bindgen`.

For [ZIPP v0.0.50](https://github.com/f2i-com/zipp.org/releases/tag/v0.0.50),
download the [embed kit](https://github.com/f2i-com/zipp.org/releases/download/v0.0.50/zipp-0.0.50-wasm-embed-kit.zip)
and [choose a module](#release-downloads). Start with JavaScript Lite
for a small script that needs neither `Intl` nor `Temporal`. The Full
JavaScript engine includes both APIs. The kit's `modules.json` records
the exact byte counts and SHA-256 digests of the published files. See the
[download sizes](../../docs/PROFILES.md#browser-downloads) for all eight modules.

## Building from source

`zipp js file.js` runs a script and exits. A UI runtime needs the opposite: compile
once, then read and write the script's top-level bindings, call its functions, and
deliver events — for as long as the page lives. That is what `Engine` is.

```sh
rustup +1.92.0 target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version '=0.2.126' --locked
cd crates/zipp-wasm
RUSTFLAGS='-Dwarnings -C link-arg=--max-memory=1073741824 -C link-arg=-zstack-size=16777216' \
  cargo +1.92.0 build --locked --release --target wasm32-unknown-unknown
wasm-bindgen --target web --out-dir pkg \
  --remove-name-section --remove-producers-section \
  target/wasm32-unknown-unknown/release/zipp_wasm.wasm
node tests/node/strip-target-features.cjs \
  pkg/zipp_wasm_bg.wasm pkg/zipp_wasm_bg.stripped.wasm
mv pkg/zipp_wasm_bg.stripped.wasm pkg/zipp_wasm_bg.wasm
# Verify the final post-processed artifact's memory and host-import surface.
node tests/node/check-wasm-memory.cjs pkg/zipp_wasm_bg.wasm
# Pre-compress. Serve this body with `Content-Encoding: br`; see below.
brotli -q 11 -f -o pkg/zipp_wasm_bg.wasm.br pkg/zipp_wasm_bg.wasm
```

## Build variants: ZIPP Lite, JavaScript, Python, and the torch package

The crate builds several variants. The default is JavaScript-only; the
`typescript` variant adds TypeScript behind `Engine.initSource(source,
"typescript")` (its types read and dropped, so it runs as the same
JavaScript would); the Python variants add the experimental Python-subset
frontend (`docs/python/FRONTEND.md`) behind `Engine.initSource(source,
"python")` alongside the unchanged JavaScript entry points. Torch is a package:
built into `all`, or added to `python` at run time from a second module,
`zipp_torch.wasm`, for hosts that want it.

| variant | features | entry points |
| --- | --- | --- |
| `lite` | `--profile lite --features lite`, [profile-guided](#the-profile-guided-lite-build) | JavaScript core; no Intl, Temporal, Python or Torch |
| `lite-plain` | `--profile lite --features lite` | the same, built once and without a profile: smaller and slower |
| `javascript` (default) | none | `initScript`, `initSource(src, "javascript")` |
| `typescript` | `--features typescript` | the above plus `initSource(src, "typescript")` |
| `php` | `--features php` | JavaScript and PHP, including `initPhpProject` |
| `rust` | `--features rust` | JavaScript and Rust, including `initRustProject` |
| `python` | `--features python-base` | JavaScript and `initSource(src, "python")` with optional torch via `addPythonPackage` |
| `torch` | `torch/` crate | `zipp_torch.wasm` + its loader `zipp_torch.js`: the torch package for `python` |
| `all` | `--features python` | `python` with torch built in: the same engine, one download |
| `interop` | `--features python-js-interop` | `all` plus the trusted Python/JavaScript interop |

```sh
cd crates/zipp-wasm
./build-variants.sh                   # javascript and all, into dist/<variant>/
./build-variants.sh python torch      # Python and a separate torch package
./build-variants.sh php rust          # separate PHP and Rust engines
./build-variants.sh lite              # ZIPP Lite as released, in dist/lite/
./build-variants.sh lite-plain        # ZIPP Lite without the profile
```

The script builds each engine in its own target directory, applies the
section stripping and memory/import checks above, and prints a raw / Brotli-11
size table. For each engine it compares the default Brotli output from the
size check with a second encoding using 128 KiB blocks. It verifies the smaller
download against the selected Wasm bytes before writing `.wasm.br`. A host can
tell the variants apart at runtime: `zippProfile().languages` is
`["javascript"]`, `["javascript","typescript"]` or `["javascript","python"]`,
`pythonPackages().torchBuiltIn` says whether torch is built in, and
`initSource(src, "python")` or `initSource(src, "typescript")` on a module
without that language fails with a clear message (naming the module that has
TypeScript) and disposes the engine like any failed initialization.
`tests/node/typescript-frontend.cjs`, in `run-boundary-suite.cjs`, adapts to
the artifact the same way.

### ZIPP Lite

Lite is a separate, opt-in WASM artifact. It retains the JavaScript parser,
Unicode regex and normalization, BigInt, eval/Function, collections, proxies,
typed arrays, promises and the Engine host API, including resource limits.
`Intl`, `Temporal`, and `Date.prototype.toTemporalInstant` are absent. Python
and Torch are excluded at compile time; combining `lite` and `python` is an error.
Full variants keep their existing language features. Releases carry it as
`zipp-<version>-javascript-lite.wasm` (0.0.22 to 0.0.25:
`zipp-wasm-<version>-web-lite.zip`); `./build-variants.sh lite` builds it from
the source.

Without ECMA-402, locale arguments are ignored: Number and BigInt format as
ordinary decimal strings; Date's locale methods use the corresponding UTC
string forms; case conversion uses the default Unicode mapping; localeCompare
uses canonical decomposition and code-point ordering, preserving lone surrogates.
These are deterministic core-language defaults, not locale-aware formatting.

`JSON.parse(zippProfile()).variant` reports `"lite"` or `"full"`, and
`omittedFeatures` lists Lite's exclusions. The `lite` Cargo profile uses
`opt-level = "z"` with the release profile's LTO and hardening. This explicitly trades
execution speed for size, and the profile below buys part of the speed back.
Use `--release --features lite` for the same feature set with
throughput-oriented optimization. Standard builds keep `--release`.

See [the latest size audit](../../docs/archive/validation/2026-10-09-engine-size-round11.md)
for measured sizes, speed tradeoffs and the remaining gap to QuickJS. To test
the built Lite package, generate a Node package with wasm-bindgen and run
`tests/node/lite.cjs` using `pkg-redirect.cjs` / `ZIPP_PKG` (see the Node test README).

#### The profile-guided Lite build

At `opt-level = "z"` the interpreter's small helpers stay calls. A profile
tells LLVM which of them are hot, and it inlines those alone. Releases after
0.0.51 ship Lite built this way; every other module keeps the plain build.

`pgo-build.sh` does it, for `build-variants.sh`, `embed-kit/build-release.sh`
and the release workflow alike. It compiles the source twice: first an
instrumented module, which runs the [PGO training
corpus](../../bench/pgo-training/README.md) under Node and is then discarded,
then the module that is kept. The profile always comes from the source being
built; none is checked in. A missing tool, a training program with the wrong
output, an empty profile or a function that does not match its profile stops
the build. The instrumented module's extra code (`src/pgo_capture.rs`) is
compiled only under a `cfg` that `pgo-build.sh` sets for it, and the build
checks that the kept module has none of it.

It needs one component beyond the setup above:

```sh
rustup component add llvm-tools --toolchain 1.92.0
```

`./build-variants.sh lite-plain` needs neither that nor the second build.

Measured on 22 December 2026 on commit 9b666a59 (after 0.0.51) with the
release's flags and post-processing, on Linux x86-64:

| variant | raw | Brotli-11 |
| --- | ---: | ---: |
| `lite-plain` | 2,540,649 | 778,812 |
| `lite` | 2,697,637 | 819,470 (+5.2%) |

Time of `lite` as a multiple of `lite-plain`'s on a warmed-up module, over
benchmark programs outside the training corpus (geometric mean, Windows
x86-64; the machine was busy, so single programs varied):

| host | time |
| --- | ---: |
| Node 24 | 0.74 |
| Chromium 153 | 0.75 |
| Firefox 155 | 0.86 |
| WebKit 26.6 | 0.84 to 0.92 |

Outputs, metered steps and guest memory are the same. The gain is for work
that lasts: a host that starts a process, runs one script for less than about
a second and exits sees little of it, and one such script was slower, because
the host is still compiling the larger functions. Starting the very first
script of a process takes a few milliseconds more. Node's own memory was 20 to
42 MB higher after a benchmark, for the same reason.
Two builds of one commit in one directory are byte-identical; another
directory gives the crates other names, and a module of slightly different
size, so compare builds made at the same path.

There is deliberately no Python-only variant. The engine is the JavaScript VM
and the Python runtime's helpers are themselves JavaScript that the VM
compiles, so a build without the JavaScript entry points still carries the
whole engine; measured, it came out 85 bytes *larger* on the wire than the
combined module. Measured on this source, same toolchain and post-processing
as the table above (Rust 1.92.0, wasm-bindgen 0.2.126, fat LTO, one codegen
unit, 24 September 2026, Windows x86-64):

| variant | raw | Brotli-11 | vs. JavaScript-only (wire) |
| --- | ---: | ---: | ---: |
| `javascript` | 5,747,880 | 1,327,957 | baseline |
| `python` | 7,562,298 | 1,694,759 | +366,802 (+28%) |
| `torch` (`zipp_torch.wasm`) | 2,043,372 | 377,930 | added to `python` on demand |
| `all` | 9,479,934 | 2,046,911 | +718,954 (+54%) |

`python` + `torch` is 2,072,689 bytes on the wire, 25,778 more than `all`
(the package carries its own copy of the kernels' support code and a manifest);
a page that never imports torch saves 377,930.

### Adding torch to `python`

```js
import init, * as zipp from "./zipp_wasm.js";        // the python variant
import { addTorch } from "./zipp_torch.js";           // dist/torch/
await init();
await addTorch(zipp, "./zipp_torch.wasm");            // a URL, Response, bytes or WebAssembly.Module
new zipp.Engine().initSource("import torch\n...", "python");
```

`addTorchSync(zipp, bytesOrModule)` does the same synchronously (Node, a
Worker that already holds the bytes). The package is process-wide (one per
wasm instance): add it once, before creating the engines that import torch.
Without it, `import torch` raises `ModuleNotFoundError` (`e.name == "torch"`)
saying how the host adds it; the rest of the Python library works.

The loader reads the package archive out of `zipp_torch.wasm` and calls
`addPythonPackage(archive, kernels)`. The engine checks the archive before it
registers anything: its format, the engine ABI it was built against (a hash of
the base runtime and the kernel wire format; `pythonPackages().engineAbi`), and
the SHA-256 of every file against the manifest; it refuses a mismatch with the
reason. Torch's Python modules then compile on first import like the bundled
library, its runtime JavaScript is compiled into the Python runtime, and each
native tensor kernel call goes to the package's module through one host
function (`kernels.zippTorchKernel(request)`, the one import the Python
engine adds to the audited surface): the arguments and the bytes they view go
over, the kernel runs there over them, and the written bytes and the step
charge come back. The kernels are the engine's own source compiled into that
module, so results are the same bits as `all`'s; `tests/node/python-plugin.cjs`
runs the torch suites against both and compares their output byte for byte.

A package is trusted code once added: its runtime JavaScript runs with the
Python runtime's own reach and its kernels run on the program's data. Pin
`zipp_torch.wasm` by hash (SRI, `SHA256SUMS`) exactly as you pin the engine,
and serve the pair from the same build: a package built from another engine
source is refused by the ABI check.

A Python state keeps every host-boundary limit of a JavaScript one (initial
source size, instruction budget, heap, output, dynamic-code gates) and adds the
frontend's own compile-time caps. It exposes no global slots — the only JS
bindings in a Python program are the private runtime bootstrap — and the
slot/`callFunction`/`evalInContext` methods reject it rather than reading that
bootstrap. `tests/node/python-frontend.cjs` holds both variants to this; it is
part of `run-boundary-suite.cjs` and adapts to the artifact's `languages`, so
the JavaScript-only gate proves the refusal path.

### Release downloads

From 0.0.26 a release publishes each module as one `.wasm` file, and the
[embed kit](embed-kit/README.md) (`zipp-<version>-wasm-embed-kit.zip`) as the
one way to load any of them:

| module | languages | linker stack |
| --- | --- | --- |
| `zipp-<version>-javascript.wasm` | JavaScript | 1 MiB |
| `zipp-<version>-javascript-lite.wasm` | JavaScript, without `Intl` and `Temporal` | 1 MiB |
| `zipp-<version>-javascript-typescript.wasm` | JavaScript + TypeScript | 1 MiB |
| `zipp-<version>-javascript-php.wasm` | JavaScript + PHP | 16 MiB |
| `zipp-<version>-javascript-rust.wasm` | JavaScript + Rust | 16 MiB |
| `zipp-<version>-javascript-python.wasm` | JavaScript + experimental Python, torch built in | 16 MiB |
| `zipp-<version>-javascript-python-base.wasm` | JavaScript + experimental Python, no torch | 16 MiB |
| `zipp-<version>-torch-package.wasm` | the torch package for `-python-base` | |

Each also comes as a Brotli `zipp-<version>-<engine>.wasm.br`, about a quarter of
the size, to serve with `Content-Encoding: br`.

Each engine module carries the wasm-bindgen bindings generated for it in a
`zipp.glue` custom section, without their comments and indentation
(`embed-kit/strip-glue.mjs`), and a `zipp.meta` record (format, variant,
version, commit, languages); the torch package carries the record alone.
The kit's `zipp.mjs` reads both, so it loads every module without a separate
glue file, and a module and its bindings cannot come from different builds.
Custom sections do not change what a module runs: the release workflow strips
them again and byte-compares the result with the module its Node boundary
suite tested (`embed-kit/package-variant.sh`). A host that wants the usual
wasm-bindgen pair recovers it, the module byte for byte:

```sh
node embed-kit/package.mjs extract zipp-<version>-javascript.wasm out/
# out/zipp_wasm.js, out/zipp_wasm_bg.wasm (the module as built), out/meta.json
```

The kit also holds the host SDK, the complete engine's TypeScript
declarations, `gpu-lab/` (the browser GPU adapter and its CPU WASM kernels) and
the Torch compatibility guide. Select GPU backends through that host adapter;
the engine itself does not access WebGL/WebGPU without a browser host. The
source build above uses a 16 MiB stack for every variant; release builds use
the sizes in this table. `embed-kit/build-release.sh <out-dir>` builds and
checks every module and the kit on a workstation the way the release does.

Releases 0.0.18 to 0.0.25 shipped each variant as a
`zipp-wasm-<version>-web*.zip` archive of the bindings, the module, the host
SDK and their checksums.

No release module enables the separate `python-js-interop` feature.
Python and Torch are experimental subsets, and GPU `torch.compile()` uses the
nonstandard asynchronous `submit()` callback contract. It captures and uploads
on each call; persistent GPU models and GPU Conv2d training are not implemented.

### The Python surface of the combined module

| method | purpose |
| --- | --- |
| `initSource(source, "python")` | one file, as the `main` module |
| `initPythonProject(files, entry, argv?)` | a project folder: `files` maps root-relative paths to contents (a string for text, `{base64}` for a binary file; the original bare-module-name form still works), `entry` names the `.py` path or module that runs, `argv` becomes `sys.argv[1:]`. Every `.py` file is a module or package by folder, every file is readable through `open()`/`os`/`pathlib`, and only the modules the entry imports are compiled. Limits: 8 MiB per file; through this module, 16 MiB in total of converted host data, which is about 12 MiB of binary files once base64-encoded (the native CLI allows 64 MiB) |
| `takeFailedConsole()` | what a failed initialization printed before its error (a program's output ahead of a raise, a test report ahead of its non-zero exit), tagged like `takeConsole`; the one method that answers on a disposed engine, and it drains |
| `pythonCall("__zipp_py_vfs_changed", [])` | a JSON **string** describing files written or removed since the last call: `{"version":1,"changes":[...]}`. Parse it with `JSON.parse`; each change has `path` and either `base64` (including `""` for an empty file) or `deleted:true` for removal. The playground shows the changes in its tree |
| `pythonHas(name)` | whether the entry module defines a top-level function `name` |
| `pythonCall(name, args)` | call it with an array of host values (integers, strings, booleans, null, arrays) and get host data back; a throw leaves the engine usable and classifies as `guest` |
| `takeUi()` | drain the `ui` module's command buffer: `[["rect", x, y, w, h, color], ...]` |
| `setPythonInput(json)` | replace the input snapshot `ui.mouse()`/`clicked()`/`key()`/`button()`/`width()`/`height()` read: `{"mx","my","down","clicked","keys":{...},"w","h"}` |
| `takeHostRequests()` | drain the program's pending host requests: `[{id, kind, payload}, ...]`; today the one kind is `"gpu.execute"`, whose payload is a `zipp_gpu` compute graph (plain data, protocol version 1 or 2 — 2 as soon as the graph uses an operation, rank or broadcast the first version did not define) |
| `pythonCall("__zipp_py_deliver", [id, reply])` | answer a host request: `reply` is `{ok: true, value}` or `{ok: false, error: {code, message}}`; the program's callback runs inside this call, and the result is `true` when the id was pending |

`playground/` is a complete host over this surface (and over the JavaScript ABI
for `.js` projects): a project folder with subfolders and binaries, an
editor, program arguments, a console and a canvas driven by
`draw`/`update`/`on_click`/`on_key`. See `playground/README.md`.

The bundled `torch` subset (see `docs/python/FRONTEND.md`) runs
inside the engine on typed-array CPU kernels. Supported dense training steps
can opt into WebGPU or WebGL2 through asynchronous `torch.compile(training=True)`
submissions. CPU Conv2d and autograd remain available on the CPU; compiled GPU
Conv2d is not implemented. The lower-level `zipp_gpu` graphs (below) power the
Torch adapter and are also available directly.

#### GPU compute for Python programs

A Python program imports the bundled `zipp_gpu` library, records a float32
graph with tensor arithmetic (broadcasting `+ - * /`, `@` for matrices and
batches, activations, axis reductions, softmax, cross-entropy with its
gradient, SGD/momentum/Adam steps and `life`; see `gpu-lab/README.md`) and
calls `Graph.submit(callback, on_error=None, **outputs)`. The graph leaves the
engine as a `gpu.execute` host request; nothing inside the engine touches a
GPU. `gpu-lab/` (the vendored GPU Lab: `src/runtime.mjs` and its WebGPU,
WebGL2, compiled-WASM and JavaScript backends) executes it in the host, and
`gpu-lab/src/zipp-python-adapter.mjs` is the glue a host uses:

```javascript
import { createRuntime } from "./gpu-lab/src/runtime.mjs";
import { createPythonGPUAdapter } from "./gpu-lab/src/zipp-python-adapter.mjs";

const compute = await createRuntime({ backend: "auto" });   // webgpu → webgl2 → wasm → cpu-js
const adapter = createPythonGPUAdapter(engine, compute, { allowExecute: true, maxPending: 16 });
engine.initPythonProject(files, "main");
adapter.drain();                       // after every engine call: admits new gpu.execute requests
// ... each answer is delivered with pythonCall("__zipp_py_deliver", ...) once the
// asynchronous compute is done, outside any active engine call; call adapter.drain()
// again from onDelivered because a callback may submit more work.
adapter.invalidate(); await adapter.idle(); compute.dispose();   // teardown, in that order
```

The grant is explicit (`allowExecute`), requests are admitted one at a time
with pending and lifetime quotas (an over-quota request is refused through its
own `on_error`, after the current drain and the work ahead of it, so a callback
that resubmits cannot recurse into the host), an explicit backend choice is never
downgraded to a CPU implementation, a late result never reaches a disposed
engine, and the host validates every graph itself (shapes, node count, work
and allocation budgets) before a kernel runs. Tensor data moves as bytes: a
graph built from `torch` tensors sends its inputs as `Float32Array`s, the
adapter then asks the runtime for `Float32Array` outputs, and the engine takes
those straight into tensor storage. Natively (`zipp py`) the same `submit`
evaluates the graph on the engine's tensor kernels and under CPython with the
library's pure-Python float32 reference, with the same float32 results, and
reports `backend: "cpu-python"`.
`tests/node/python-gpu.cjs` holds the channel and the adapter to this over the
JavaScript reference and compiled-WASM backends; `playground/smoke.cjs` runs
the graphs through a real browser, records which backend answered, and checks
that an explicit WebGL2 request either runs on WebGL2 or is refused with a
reason. `gpu-lab/README.md` describes the vendored package and its own
standalone demo (`gpu-lab/demo/`), which stays useful as an isolated
diagnostic for a browser's GPU support.

### Conservative WASM post-processing

`build-variants.sh` and release packaging use `optimize-wasm.sh`, with
[Binaryen 125](https://github.com/WebAssembly/binaryen/releases/tag/version_125)
(`npm install --global binaryen@125.0.0`). After stripping metadata the
script removes unused arguments with `--dae`, then runs three rounds of
constant propagation, redundant-set elimination, cleanup and `-O1`.
Both variants fold common code before the second and third `-O1` passes.
Full builds use `--merge-similar-functions` and remove unused arguments
again. Lite runs `--gufa-optimizing`. Both then run a fourth folding round.
Lite then removes dead arguments and duplicate functions. Both inline tiny
functions at Binaryen size 1. For functions with a single caller, full builds
raise the limit to 34. Both run a fifth folding round and recompute the function
order before assigning indices by content. The full build uses `opt-level = "s"` for
the embedding layer and retains the throughput settings for the VM and
regex library.

Binaryen's `--reorder-functions` gives frequently referenced functions
short indices to shrink calls. Within each encoded index width,
`tests/node/order-functions.cjs` groups similar bodies to improve Brotli
compression. Full builds sort wider indices by signature, then place functions
with shared, uncommon byte sequences together to improve gzip compression.
Full builds group bodies of at least 12 bytes and ignore sequences shared
by more than 24 functions. Lite uses a limit of 32 functions.
Lite places bodies smaller than 1 KiB first within each index width.
Within each size class it sorts by signature and then by size in 4 KiB
increments. It groups shared sequences only among the larger bodies and
removes redundant branches after the final fold. Both variants finish at
shrink level 2 and optimization level 2 with block merging, local cleanup,
dead code removal, code folding, local merging and reordering, and stack
IR optimization. After Binaryen finishes, the packager shortens comparisons
of masked 64-bit values. When a mask clears only the low bits and the
comparison target has zeros in those positions, an unsigned right shift
can discard the same bits on both sides of an equality or inequality test.
Lite applies this rewrite to function bodies of at least 128 bytes.
It also shortens comparisons with the minimum signed 32-bit integer.
That value alone has exactly 31 trailing zero bits, so comparing
`i32.ctz` with 31 preserves equality and inequality even for zero.
Both builds can shorten unsigned 32-bit and 64-bit comparisons against
powers of two. For a 32-bit value, for example, `x < 2^24` is equivalent
to `(x >>> 24) == 0`, including when `x` is zero. The rewrite applies
only when the new sequence is shorter.
The packager then replaces repeated numeric literals with reads of private
immutable globals. It ranks literals by the number of bytes saved. When
one-byte indices fill up, Full can add up to 640 more globals and Lite up
to 192 more `i32` globals. Each must save space after accounting for the
definition and the wider index. For an unpooled 10-byte `i64` immediate, rotating its
bits left by 16 can produce a signed integer that fits in three bytes or
fewer. In that case the packager emits the shorter constant followed by
`i64.const 16` and `i64.rotr` to restore all 64 bits. A shorter immediate
with enough trailing zeros can use a one-byte signed multiplier and a
left shift. A mask of consecutive low bits can use an unsigned right shift
of `-1`. Both shift sequences take five bytes. These integer literal
rewrites apply in both builds regardless of function size.

The packager also looks for private helpers whose callers almost always
end in `unreachable`. If the last argument is an `i32`, callers can pass
a short offset from a common value. The helper restores the original
argument before its first instruction. Both builds encode constant arguments
at packaging time and count the cost of encoding computed arguments at
runtime. A reversible rotation preserves every bit of unaligned values
when the constants share trailing zeros. Exported functions and
functions reachable through tables or references keep their original
calling convention.

Full builds keep the candidate only when it is
smaller raw and no larger after Brotli quality 11. Lite passes
`--prefer-raw-size`: a saving of at least 64 KiB raw may increase Brotli size
by at most 0.1%, capped at 1 KiB. Both input and output must validate and
have identical import/export surfaces; the selected module retains the audited
1 GiB memory maximum. Release tests run on the selected bytes, and packaging
checks that the browser module is byte-identical to the tested Node module.

Measured on 2026-10-15 with Rust 1.92.0, wasm-bindgen 0.2.126 and Node 24.19.0,
on a Windows build of `3e8a5d07`, the code of release 0.0.25:

| Variant | Before post-processing, raw / Brotli | Selected, raw / Brotli |
| --- | ---: | ---: |
| Lite | 2,604,423 / 699,638 | 2,491,268 / 683,540 |
| JavaScript | 4,636,750 / 1,168,133 | 4,465,884 / 1,146,012 |
| Python-base | 6,396,546 / 1,563,599 | 6,186,350 / 1,535,746 |
| Python + Torch | 8,436,751 / 1,940,053 | 8,219,147 / 1,909,367 |

The torch package (`zipp_torch.wasm`), unchanged since 0.0.24, is
2,156,516 / 401,594.

These are module bytes, excluding JS glue; Brotli is the download size. The
modules grew by 0.6% to 1.8% after Brotli since 0.0.24, with the embedding
and interpreter work; see the
[0.0.25 record](../../docs/archive/validation/2026-10-15-release-0.0.25.md) for the
deltas, the speed screen and validation. The sixteenth pass's modules,
release 0.0.24's, were 2,450,334 / 671,251, 4,435,704 / 1,133,411,
6,146,540 / 1,524,284 and 8,178,282 / 1,898,530
([its record](../../docs/archive/validation/2026-10-14-engine-size-round16-r2.md)).
The fifteenth pass's modules, release 0.0.23's, were 2,573,530 / 697,741,
4,636,144 / 1,180,609, 6,331,117 / 1,566,620 and 8,254,998 / 1,918,013
([its audit](../../docs/archive/validation/2026-10-12-engine-size-round15.md)). The
fourteenth pass's modules were 2,573,185 / 694,745, 4,703,604 / 1,189,469,
6,379,257 / 1,578,173 and 8,303,296 / 1,929,593
([its audit](../../docs/archive/validation/2026-10-12-engine-size-round14.md)). The
thirteenth pass's, which release 0.0.22 was cut from, were
2,634,413 / 710,436, 4,876,583 / 1,227,452, 6,519,418 / 1,597,418 and
8,443,452 / 1,950,080
([its audit](../../docs/archive/validation/2026-10-10-engine-size-round13.md)); the
twelfth pass's 2,655,190 / 715,896, 4,898,060 / 1,228,986,
6,564,659 / 1,601,071 and 8,488,699 / 1,952,907; the eleventh pass's
2,654,515 / 716,795, 4,977,978 / 1,239,416, 6,644,132 / 1,612,708 and
8,568,374 / 1,963,702 ([its audit](../../docs/archive/validation/2026-10-09-engine-size-round11.md)
has the QuickJS gap); the ninth pass's 2,827,053 / 753,477,
5,220,442 / 1,290,210, 6,896,451 / 1,663,170 and 8,851,582 / 2,008,520.

Stronger optimization is not automatically better. Earlier `-O3` / `-Oz`
measurements reduced raw size but increased Brotli size and slowed execution.
Lite experiments also rejected `-O2` and function merging for larger compressed
size or slower execution. Do not substitute stronger flags without measuring both sizes and
runtime performance again.

Full builds retain release `opt-level = 3`; only Lite uses `opt-level = "z"`.
Lite still includes the JavaScript parser, compiler, interpreter, regular
expressions and core builtins; its declared omissions are unchanged.

### Why release uses one codegen unit with fat LTO

The release profile is one codegen unit with fat LTO (see the measurement in
`Cargo.toml`, 2026-09-05): the interpreter's hot path spans `zipp-vm`, the
regress fork and the allocator, and cross-crate inlining ran the integer
arithmetic rows 18-22% faster for a 280 KB smaller module. That superseded the
earlier four-codegen-unit policy below, which was chosen without LTO and is kept
as the historical screen it was; the tracked v0.0.12 landing-page module was
still built under it.

#### The earlier four-codegen-unit screen (historical)

Codegen-unit count changes both duplicate code and the layout V8 sees, so the
smallest module was not automatically the fastest one. The setting was selected
from this complete bounded screen; sizes are the final section-stripped
`wasm-bindgen --target web` module:

| release profile | raw | gzip-9 | brotli-11 | observed steady time vs previous default | decision |
| --- | ---: | ---: | ---: | ---: | --- |
| previous default: 16 CGUs, no LTO | 5,671,347 | 1,870,840 | 1,262,145 | baseline | control |
| 8 CGUs, no LTO | 5,618,617 | 1,862,076 | 1,259,931 | +0.87% | reject: slower aggregate; array rows regressed |
| **4 CGUs, no LTO** | **5,568,906** | **1,845,830** | **1,245,797** | **-0.95%** | **ship** |
| 1 CGU, no LTO | 5,285,536 | 1,789,022 | 1,222,240 | +2.01% | reject: slower aggregate |
| 1 CGU + ThinLTO | 5,284,887 | 1,789,214 | 1,223,108 | not timed | reject: only 649 raw bytes below CGU1, larger on the wire |
| 1 CGU + fat LTO | 5,284,887 | 1,789,320 | 1,223,314 | not timed | reject: only 649 raw bytes below CGU1, larger on the wire |

These are a historical, reproducible build-policy comparison, not a claim that
every browser workload gets 0.95% faster. All candidates used commit
`d71168a9fba3c4b97a05aaacbf14cf046dc65d38`, rustc 1.92.0, locked dependencies,
and `wasm-bindgen` 0.2.126 with the name and producers sections removed. gzip was
level 9; Brotli was quality 11. The accepted CGU4 and rejected CGU8 builds were
timed together under Node 24.12 / V8 13.6 over 11 successful steady-state rows:
one warm round, then six measured rounds of 13 samples, for 78 paired samples
per row, with all six module execution orders balanced. The table reports the
equal-row geomean; no aggregate confidence interval was computed. CGU4's three
largest observed slower rows were +3.76%, +2.84%, and +2.76%, and each per-row
95% interval crossed zero. CGU1 used a separate quiet two-way run with the same
warm-round and measured-sample counts and counterbalanced order. LTO was already
dominated on transfer size and was not given a throughput claim.

The historical v0.0.5 landing-page module was rebuilt from the selected profile
at engine commit `7cb72106c9591613b170ba057d3c07e1cee01379`. It was 5,595,833
bytes raw, 1,859,668 at gzip-9, and 1,254,075 at Brotli-11, with SHA-256
`f3d67856f5853c235c12ee62a1cc86032492012e3942c032a08d8d22df85ff0b`.

The tracked v0.0.12 production artifact uses the same pinned Rust 1.92.0,
wasm-bindgen 0.2.126, `opt-level=3`, and four-codegen-unit policy (a module
built from this source uses one codegen unit with fat LTO). It also keeps
the 1 GiB linked memory maximum, 1 MiB linked stack, and isolated
`safe-sandbox`, `meter-only`, `wasm-no-fs-loader`, and `wasm-single-agent`
features. Name, producers, and optional `target_features` sections are removed;
no `wasm-opt` pass is used. The exact tracked module is:

```text
raw         5,558,860 bytes
gzip-9      1,812,458 bytes
Brotli-11   1,248,649 bytes
SHA-256     bd8614fe5f3a3b8ef67f4b917cdefebb3fe69afa39a9804a0d3f6b0b6b267126
```

QuickJS-NG v0.16.2's official reactor is 1,528,293 bytes raw and 417,087 at
Brotli-11. Zipp is therefore `3.586×` as large raw and `2.958×` as large on the
wire. Boa's official module remains larger than Zipp's.

The direct v0.0.6 WASM attempt uses the exact, unscaled current v0.0.6 normal 13
and hostile 17 sources from the v0.0.6 Node/Bun/Deno reruns. It does **not**
establish a full speed ranking. Production Zipp WASM cannot load the two module
rows and validated only 7 / 28 scripts:
seventeen rows reached fixed production instruction or heap ceilings and four
ended in other engine errors. QuickJS-NG's official reactor cannot drain
pending jobs for three async rows. There were no comparable normal-suite rows
and only five comparable hostile rows.

On those five available rows, Zipp / QuickJS-NG was `0.9604×` persistent and
`0.9567×` adjusted, but Zipp led only `warm-router` (1 / 5 point wins). The
capture records `publishable:false` and `evidence_usable:false`; these are
available-row geomeans, not complete-suite aggregates. The separately sampled
compile medians were 5.080 ms for Zipp and 1.795 ms for QuickJS-NG;
instantiation/start medians were 0.397 ms and 1.676 ms. Their sums are not
measured end-to-end module-ready medians.

An older five-workload speed-kernel experiment measured `0.0954663913×`
QuickJS-NG persistent, but disabling its exact workload lanes measured
`1.8150248200×` QuickJS-NG and `0.1992205735×` Boa. The latter was a five-of-five
Zipp point win, but the control used a dirty-tree diagnostic candidate and no
Boa run exists for the current full source inventory. That contrast makes the
boundary explicit: it measures exact artifact specialization and adapter
lifecycle, not general interpreter speed. Native interpreter results likewise
do not predict wasm32 performance. Exact commands, validation failures, and
per-row results are in
[`../../bench/comparison/README.md`](../../bench/comparison/README.md).

### Compression is where the bytes actually are

The tracked v0.0.6 artifact is ~1.23 MB Brotli and ~1.83 MB gzip. Serving it as
gzip therefore costs about 592 KB per cold load — more than every build-level
saving here put together. Confirm what your origin actually sends:

```sh
curl -sS -o /dev/null -w '%{size_download}\n' \
  -H 'Accept-Encoding: gzip, deflate, br, zstd' https://<host>/wasm/zipp_wasm_bg.wasm
```

If that number is closer to the gzip figure than the brotli one, the origin is
negotiating gzip. Cloudflare in front of an origin passes the origin's encoding
through, and only emits brotli itself when `br` is the *sole* accepted encoding —
which no real browser sends. Serve the pre-compressed `.br` body explicitly.
`Content-Type: application/wasm` must survive that, or `instantiateStreaming`
falls back to the slower buffering path (the generated glue warns when it does).

Give it a `Cache-Control` too: without one the module is revalidated or refetched
per visit. The filename is not content-hashed, so `immutable` needs a hash in the
name first; until then a bounded `max-age` with revalidation is the honest
ceiling.

This crate is deliberately a separate Cargo workspace and lockfile. Cargo
unifies features inside one workspace; isolation prevents the native CLI's JIT
feature from being combined with `safe-sandbox`. It builds for any target (so
`cargo test --locked` here works), but only does anything on wasm32.

The browser artifact additionally selects zipp-vm's internal `meter-only`
profile. It retains step, heap, output, dynamic-code and regex limits but does
not compile the execution-proof trace recorder or cooperative abort polling into
WASM. The browser host enforces the wall-clock deadline by terminating the
Worker instead. This is an artifact profile rather than a generally composable
Cargo capability: `meter-only` deliberately removes trace-control methods even
though it implies `instrument`, so do not combine it into a native embedding
that consumes execution traces or expects an abort flag to be polled.

Two further artifact-internal profiles match this host surface.
`wasm-no-fs-loader` removes filesystem module-resolution machinery that the
browser API cannot configure; explicit loader APIs continue to fail closed.
`wasm-single-agent` removes the embedded test262 worker harness because browser
Workers are the isolation boundary. The implementation retains
SharedArrayBuffer, Atomics, and waiter behavior, but that retention does not
broaden the `safe-sandbox` guest-visible surface. Like `meter-only`, neither
feature belongs in a feature-unified general embedding.

## The two host channels

Everything the script can reach outside itself is defined in `src/preamble.js` as
ordinary JavaScript. It reaches the host through exactly two channels, and the
split is not stylistic:

- **`__zippHostCall(kind, ...args)` — synchronous.** Strings in, one string out;
  anything structured crosses as JSON. `db` and `localStorage` use it, because
  scripts call `db.query(...)` in the middle of an expression and cannot await.
  The bridge contract cannot await; its trusted host adapter can still perform
  arbitrary synchronous host work, so keep that adapter small and bounded.
- **A queue drained by `drainPendingHostCalls()` — asynchronous.** For
  `host.call(kind, args, cb)`, whose callback the host resolves later with
  `resolveHostCallback(id, result)`. An asynchronous bridge cannot be read inline.

  The drain is transactional: a request leaves the guest queue only once its
  host representation exists, so every accepted request is delivered exactly
  once, or stays queued for the next drain (when the per-drain request or byte
  allowance is used up), or, for a
  single request too large to cross even on its own, is rejected: removed, its
  callback invoked with a `RangeError`, never left pending for a request the
  host will not see. Ids are JavaScript Numbers end to end (no 32-bit
  truncation); `resolveHostCallback` returns whether a callback ran, so a late
  or duplicate completion is a visible no-op; `cancelHostCallback(id)` releases
  a pending callback without invoking it.

  Existing consumers can keep using the array-returning
  `drainPendingHostCalls()`. New hosts should use
  `drainPendingHostCallsStatus()`, which returns
  `{ calls, hasMore, stopReason }`; `stopReason` is `empty`, `request-limit`,
  `work-limit`, or `interrupted` when a recoverable helper failure is deferred.
  This distinguishes an empty queue from a bounded pass that made
  no deliveries while rejecting untransportable requests.

Console reads are transactional too. `takeOutput()` and `takeConsole()` convert
the largest prefix that fits, then consume exactly that prefix. A maximum-sized
backlog is therefore paginated across calls, and a conversion failure leaves it
available for retry.

The synchronous channel is default-deny per `Engine`. Installing a bridge object
does **not** grant authority. Before `initScript`, the host must explicitly set the
exact operations that tenant needs:

```js
const engine = new Engine();
engine.setSyncHostCapabilities(["db.query", "ls.getItem"]);
engine.setDbBridge(tenantScopedDb);
engine.setLocalStorageBridge(tenantScopedStorage);
engine.initScript(source);
```

The recognized names are `db.query`, `db.get`, `db.create`, `db.update`,
`db.delete`, `db.hardDelete`, `db.startSync`, `db.stopSync`, `db.getSyncStatus`,
`db.getSavedSyncRoom`, `ls.getItem`, `ls.setItem`, `ls.removeItem`, `ls.clear`,
`nav.clipboardWrite`, and `nav.clipboardRead`. Unknown names reject the complete
configuration, and all bridge handles and capability grants become immutable as
soon as initialization starts. Every call also has an exact operation-specific
arity. Unknown, unauthorized, wrong-arity, and malformed-JSON calls are rejected
before a bridge method runs.

### The app bridge: synchronous operations the application defines

The fixed operations cover storage and the clipboard. An application that
needs something else inline — a Worker host serving `fs.readFileSync` or a
blocking `fetch` from the page over shared memory, say — installs an app
bridge and grants its operations one by one:

```js
engine.setAppBridge({
  // kind arrives without its "app." prefix; args is an array of strings.
  call(kind, args) {
    if (kind === "fs.read") return { ok: files.get(args[0]) ?? null };
    return { err: `unknown operation ${kind}` };
  },
});
engine.setSyncHostCapabilities(["app.fs.read"]);
engine.initScript(`const text = host.callSync("fs.read", "notes.txt").ok;`);
```

- Guest code calls `host.callSync(kind, ...args)`, which is `__zippHostCall("app." + kind, ...args)`. It adds no new global, so a script's own `app` binding is unaffected.
- Kinds are lowercase dotted names (`app.fs.read`, `app.net.fetch`): up to the 64-byte kind limit, starting with a letter, using `a-z 0-9 . _ -`, with no empty segments. The shape is checked before anything is looked up.
- Each kind needs its own grant. A kind that isn't granted is refused with `SecurityError`, before the bridge is touched.
- The bridge decides how many arguments an operation takes. The synchronous envelope ceilings still apply: `MAX_SYNC_BRIDGE_ARGS` arguments and `MAX_SYNC_BRIDGE_BYTES` in total, in both directions.
- Whatever `call` returns crosses as JSON. A throw reaches the guest only as the opaque "host bridge call failed", so return errors as data to pass them on.
- As with `host.call` kinds, treat every kind and argument as guest-controlled: dispatch through your own allowlist, and never turn a kind into a property name, URL or command.

`tests/node/app-bridge.cjs` is the boundary check.

Clipboard access uses its own `setClipboardBridge` handle; a local-storage bridge
is never reused for it. The handle must be a synchronous host adapter with
`writeText`/`readText` methods, not the browser's Promise-returning Clipboard API
directly. Host exceptions are returned to the guest as an opaque error rather
than exposing backend messages. Operation grants still do not confer tenant or
row-level authorization: each bridge must independently restrict collections,
IDs, storage keys/prefixes, sync rooms, and the authenticated tenant. Bridge
objects are trusted host code: never accept one from a guest, and never
synchronously re-enter the same `Engine` from a bridge method. Prefer a frozen,
null-prototype adapter whose methods are frozen own data properties: method lookup
is dynamic, so getters, proxies, mutable prototypes, and later method replacement
would otherwise remain part of the trusted computing base.

`host.call` kinds are application-defined requests, not authority granted by the
engine. Treat every drained `kind` and argument as guest-controlled: the host must
apply its own exact allowlist before dispatch and must not turn a kind into a
dynamic property name, URL, command, or unrestricted API path. Queue IDs and
callback records are guest-controlled too. Bind every dispatch to an immutable
Worker/tenant generation, cancel or discard outstanding work when that Worker is
terminated, and never route a completion using only a guest-provided ID.

## Host lifetime policy

`Engine.dispose()` tears down one VM and frees what it owned: its compiled
program and the functions and classes its guest compiled at run time (`eval`,
`new Function`, class expressions inside an eval), which the engine's state
owns (#53), for the instance's allocator to reuse. It does not shrink the WASM
**instance** that hosted it: linear memory only grows, so the most any engine
used stays reserved until the instance is replaced. `zippInstanceUsage()`
keeps running totals over the instance's disposed engines (how many, and the
dynamic code they compiled); they are counts, not memory the instance still
holds. Its `retained*` fields are deprecated names for the `disposedDynamic*`
totals, from when that code was taken to outlive `dispose()`. The ecosystem
review of 14 September 2026 (ZP-01) made the instance's lifetime a contract,
verified by `tests/node/instance-recycling-soak.cjs` in the boundary suite:

1. Within one instance, batches of create → dynamic code → dispose grow the
   totals with every batch, while linear memory levels off after the first:
   the disposed engines' code is freed and reused. The live VM heap per
   engine, the instance's linear memory and the process RSS are three
   different numbers and are reported separately (RSS is never asserted:
   allocator reservation is not a leak).
2. A fresh instance starts its totals at zero and its linear memory at the
   initial size.

What the reviewed hosts do (the inventory is the review's, the policies are
theirs):

| Host | Instance | Recycled when | Wall clock |
| --- | --- | --- | --- |
| FormLogic browser sandbox (`formlogic/ui/src/lib/formlogic/engine.ts`) | one Worker per page | the Worker reports retained bytes over a budget or a lifetime evaluation count, at a quiet moment; also on watchdog kill | outside the guest (Worker.terminate) |
| Softn Worker runtime | one Worker per app | hard deadline, app switch/unmount | outside the guest |
| Softn sandbox executor | warm Worker | any error or 32 uses; engines now `dispose()` before `free()` so the account is measured | outside the guest |
| Softn main-thread runtime | one instance per page | never (page lifetime); documented weaker guarantee, warns when chosen implicitly | in-guest budget only |
| Softn PHP / FormLogic native runtime | one process per request | every request | outside the guest (PHP deadline + supervisor thread) |
| OAIY workflow runner | one Worker per run | every run | per-run teardown |

Hosts that serve more than one tenant from one instance must recycle at the
tenant boundary; per-engine ceilings never bound the instance.

## Values

Reads and writes cross as structured data — nested arrays and plain objects — not
JSON text and not `ToString`. Three rules, each because the alternative is worse:

- **Only data crosses.** Functions, classes, `Map`/`Set`/`Date`/`RegExp`, typed
  arrays other than `Float32Array`, and proxies read as `null`. A `Value` is a
  heap *index* whose meaning depends on the live VM, so handing one out would
  hand out a dangling reference the moment the collector moves. A
  `Float32Array` crosses as a copy of its elements, bit for bit: the host gets
  its own `Float32Array`, and one the host sends arrives as a fresh array — a
  numeric tensor costs its bytes, not one value per element.
- **Writes skip those slots.** Setting a global that currently holds a function is
  a no-op, so a host that reads every global, edits one field and writes them all
  back cannot destroy the script's own functions on the round trip.
- **Cycles read as `null`, depth is capped.** A graph the host cannot represent
  must not become a hang or a stack overflow.

Host-to-guest values should be copied plain arrays, plain data objects, and
primitives. Boundary inspection uses exception-catching operations throughout;
if a proxy trap or accessor throws (including a revoked proxy), the call returns a
controlled marshalling error and the `Engine` remains usable. A non-throwing
proxy can still run host JavaScript during inspection, so do not use proxies or
accessors as an authority boundary.

`JSON.stringify` can express none of the three: it *drops* function-valued
properties and *throws* on a cycle.

**Strings cross as their exact UTF-16 code units.** A guest string that is not
well-formed — it holds a lone surrogate — is rebuilt on the host from its exact
code units, and a host string holding one reaches the guest as itself; valid
pairs, mixed text and embedded NUL were always exact. That covers every rich
value: globals read and written, call arguments and results, event payloads,
host-call completions, the JSON projection and the rich eval, and the
fingerprint digests the exact bytes (a lone surrogate and U+FFFD are different
strings). The profile says so (`semantics.stringTransport: "utf16"`); it said
`"unicode-scalar"` before the 11 September 2026 audit's ZIPP-11. Two places stay
scalar and are documented as such: property KEYS (the engine stores keys as
UTF-8 text), and the synchronous bridge's string-in/string-out envelope and
the `initScript` source text, which cross as UTF-8 through wasm-bindgen — write
a lone surrogate there as a `\uXXXX` escape.

`evalInContext` is a **JSON projection**, not a rich-value read: the result goes
through the guest's `JSON.stringify` and is parsed on the host side. `undefined`,
a function or a symbol result is `undefined`; `NaN` and the infinities are
`null`; `-0` is `0`; a BigInt or a cycle is the guest's own `TypeError`;
`toJSON` and getters run; only own enumerable data crosses. A guest that has
replaced `JSON.stringify` gets a `SyntaxError` rather than a silent `undefined`.
Poll state through the slot/batch APIs, which neither compile nor project.

### Encoding binary data in JavaScript

Full and Lite support native Base64 conversion inside the guest. For a
typed array that shares a larger buffer, use its exact byte range.

```js
function encodeView(view) {
  const bytes = new Uint8Array(view.buffer, view.byteOffset, view.byteLength);
  return bytes.toBase64();
}

const encoded = encodeView(new Uint8Array([1, 2, 3]));
const decoded = Uint8Array.fromBase64(encoded);
```

This avoids building intermediate strings one character at a time. The
encoded string and any retained buffers still count toward the heap limit.
When measuring retained strings, read `engine.resourceUsage().heapBytes`
before accessing their characters. Reading a character can flatten a string
and release references to its intermediate fragments.

## Resource limits

Every `Engine` has fixed fail-closed ceilings. Cumulative counters are lifetime
limits rather than per-entry allowances, so repeatedly re-entering one VM cannot
reset them; size and nesting limits apply to each live value or operation:

The table is held to the artifact by `tests/node/profile-matches-readme.cjs`:
every figure below that the engine owns is read back from `zippProfile()`, the
JSON record the module exports of its own limits and semantics, so a host can
inspect what it loaded rather than trust this page. The rows the table does not
cover that way (regex, BigInt and nesting ceilings) come from `zipp-vm`'s own
constants. Four of them — the regex pattern size, the BigInt
magnitude, `join` recursion and JSON nesting — are `SandboxCaps::DEFAULT`,
which a native `zipp-vm` embedder of the `safe-sandbox` profile can move per
VM with `ScriptState::set_sandbox_caps`; this module keeps the defaults.

| Resource | Limit |
| --- | ---: |
| Initial guest source | 16,777,216 UTF-8 bytes, checked before preamble concatenation or compilation |
| One `evalInContext` expression | 65,490 UTF-8 bytes (plus its fixed 46-byte host wrapper) |
| Retained `evalInContext` wrapper source | 1,048,576 UTF-8 bytes total and 256 calls per engine |
| All runtime compilation (`eval`, `Function`, `ShadowRealm`, and host eval) | 65,536 UTF-8 bytes per complete source, 16,777,216 retained source bytes and 16,384 attempts total; at most 16,384 retained function definitions and 1,024 retained class definitions |
| Run-time global bindings | 1,024 slots per engine lifetime, shared by loaded ES modules' top-level declarations, global names first introduced by `eval`/`Function`, and ShadowRealm names; exhaustion throws a `RangeError` (native builds reserve 262,144) |
| Source syntax/compile nesting | 48 active recursive parser entries, 16 links in one iterative operator/member grammar chain, and 32 structural AST levels before recursive compiler/capture walks |
| VM execution | 50,000,000 bytecode instructions total by default, starting at guest top-level execution; a host may size the allowance through `setInstructionBudget`, before or after `initScript`, up to 2,000,000,000 |
| Payload-aware VM heap high-water | 536,870,912 bytes |
| WebAssembly linear memory | 1,073,741,824-byte link-time maximum |
| One materialized guest string | 134,217,728 WTF-8 bytes; concatenation and padding additionally stop at 67,108,864 UTF-16 units |
| One regular-expression pattern | 16,384 UTF-8/WTF-8 source bytes; 32 nested groups/Unicode sets and 64 explicit alternatives per disjunction; Unicode-property expansion limited to 32,768 intervals, 4,096 string alternatives, and 65,536 string code points; 4,194,304 retained compiled-program bytes; compile cache limited to 32 entries |
| One BigInt magnitude | 1,048,576 bits (approximately 128 KiB) |
| One eager dense array/result | 4,194,304 elements; larger spec-visible lengths remain sparse where supported, and `map` over an array-like or an array with holes stops at 131,072 |
| One `ArrayBuffer` | 134,217,728 bytes |
| JavaScript call frames | 4,096 active frames |
| Native VM re-entry | 32 simultaneous interpreter entries (`MAX_RUN_LOOP_DEPTH`: the outer run plus at most 31 nested callbacks, traps and builtin-resumed generators); a 33rd throws a catchable `RangeError`. The release gate runs `tests/node/native-depth.cjs` against both variants' stacks: 20 nested entries run and 200 are refused without a trap |
| Builtins calling builtins | 200 active calls (an accessor, iterator helper or conversion whose function is itself a builtin); one more throws a catchable `RangeError` |
| Proxy/prototype native meta-operation recursion | 32 guest-controlled transparent forwarding/prototype edges |
| Guarded array-like/list-building native loops | 67,108,864 guest-directed iterations, and work proportional to a length is charged to the instruction budget; recursive array flattening is capped at 64 active levels |
| Array `join`/`toString`/`toLocaleString` recursion | 4 active nested arrays; cycles contribute an empty element and deeper acyclic graphs throw `RangeError` |
| JSON parse/stringify nesting | 64 levels, with bounded traversal/output work |
| JSON replacer/object-key snapshots | 8,388,608 private allocation bytes per stringify, including key and container capacities |
| Lifetime console output | 8,388,608 UTF-8 bytes total, including newlines, each line charged the cost of its own entry |
| Synchronous host bridge | 64-byte kind, exact operation-specific arity (and never more than 16 arguments), 33,554,432 combined kind/argument bytes, and a 33,554,432-byte serialized reply |
| Host value conversion | 2,000,000 nodes and 16,777,216 string bytes per boundary crossing (`getGlobalsBatch`, `setGlobalsBatch`, `callFunction`, `dispatchEvent`, `evalInContext`; a `Float32Array` is one node and its elements are charged as string bytes, four each), plus 8 inspected property entries per node of that ceiling (16,000,000 in all: every entry of every object scanned, hidden and accessor entries included, charged before the scan); a fingerprint batch walks under the same 2,000,000-node, 16,777,216-byte, 16,000,000-entry budget — every element, hole, key and string byte charged, duplicate indices included — and answers `NaN` for what it cannot walk |
| Asynchronous `host.call` | 4,096 requests queued between drains, 65,536 callbacks awaiting a reply, and 4,194,304 UTF-16 code units per request (kind plus arguments), all checked before anything registers; one drain delivers at most 4,096 requests and 33,554,432 string bytes, leaves the rest queued, and rejects (with explicit settlement) a single request that does not fit that allowance on its own; a drain also ATTEMPTS at most 64 peeks, retries and rejections and 8,000,000 nodes and 134,217,728 string bytes of walking across them, counted whether or not an attempt succeeded, and leaves the rest for the next drain |
| `accel.make` binding spec | the public grammar only — `NAME=g:GLOBAL`, `NAME=c:GLOBAL`, `NAME=a:ID`, `NAME=n:NUMBER`, `NAME=t` — at most 8,192 bytes, 64 entries and 64-byte identifiers, names bound once (a set, not a scan), ids finite non-negative safe integers; the whole spec is validated before any region is resolved, regions are pinned as one transaction, and the engine's own `r:` region form is refused from guest text before the adapter sees the spec |

The instruction, dynamic-compilation and output counters are not credited when
an entry returns or when `takeOutput()` drains buffered lines. Dynamic source and
attempt counts are charged before parsing, so syntax errors consume the lifetime
allowance too. Successful runtime compilations need stable function/class
definitions; the concrete definition caps are checked before those allocations
are retained. The current stable-address allocations deliberately survive
`Engine.dispose()`, so the caps strictly bound one Engine's contribution, not the
sum from repeatedly constructing Engines in one WASM instance. Tear down and
recreate the dedicated Worker/WASM instance to reclaim them between untrusted
tenants; do not treat `dispose()` as compiler-allocation reclamation.

The heap figure counts the VM object table and owned payload capacities, checked
periodically during execution and after host writes/calls. It is conservative,
can overshoot by a bounded amount, and is not exact WASM memory/RSS or complete
compiler/dependency accounting. The separately configured WebAssembly maximum is
the final allocator backstop. The retained-source limits are conservative
source-size proxies for compilations the VM must keep alive, not exact
measurements of compiler allocations.

Initialization performs one preamble-plus-guest compilation, under the
CommonJS-shaped compatibility grammar (sloppy unless directed, top-level
`return` legal) stated in `zippProfile().semantics.parseGoal` rather than
inherited from process state. The guest's own directive prologue stays in
force: the parser reads `"use strict"` off the guest text before the two are
combined, so a strict guest gets strict assignment, receiver and early-error
semantics even though preamble statements precede it, a sloppy guest stays
sloppy, and an escaped or expression-position string is not a directive. A
guest hashbang and BOM are honoured. Preamble binding names
come from a compiler-checked static manifest, so filtering host-visible slots
does not retain a second preamble-only `ScriptState` allocation.

Positions are the guest's own. An error's `stack` and a syntax error from
`initScript` count lines and columns from the first character of the source
the host passed, as `zipp js` and Node count a file, so there is nothing to
correct: `preambleLines` is 0 (up to 0.0.28 positions were those of the
concatenation, and it returned the preamble's line count, one short of the
true shift). A syntax error reads `SyntaxError: unexpected token ';'\n    at
<anonymous>:2:9`. A frame of the preamble's own code is named
`zipp:preamble` (`at __zDispatchEvent (zipp:preamble:109:12)`, a line of the
embedded, comment-free preamble), so it cannot be mistaken for a line of the
guest's. `evalInContext` and `evalInContextRich` count from the expression,
column 1 being its first character, and leave the frames of their own
wrapper out.

`setScriptOrigin(name, lineOffset, columnOffset)`, called before
`initScript`, does what Node's `vm.Script` options `filename`, `lineOffset`
and `columnOffset` do: frames and syntax errors name the script `name`
instead of `<anonymous>`, `lineOffset` is added to every line and
`columnOffset` to the columns of the first line. A host that puts lines of
its own ahead of the code it was given passes minus their count, and the
code's line 1 is line 1 again; a position moved before line 1 is reported
without one.

An initialization failure, an initial/eval source-growth violation, or any VM
instruction/abort/heap/output/dynamic-compilation limit violation disposes the
engine and drops its guest state and bridge handles. This stays terminal even if
guest code catches the resulting error or a promise turns it into a rejection;
the host reads a typed recorder status rather than matching guest-controlled
exception text. A synchronous bridge envelope violation is a guest-visible
`RangeError` raised before the bridge method is called (or before an oversized
reply enters the VM). Ordinary script throws and host-value marshalling errors
remain recoverable.

## Notes

- `zippProfile()` returns the artifact's own record — engine, version,
  `profileVersion`, provenance (`source.sha`, the revision the release pipeline
  built from, `null` in an unlabelled local build; artifact hashes stay external
  in `SHA256SUMS`), isolated features, semantics (`callOrder`, `parseGoal`,
  `topLevelReturn`, `guestStrictMode`, `stringTransport`, `batchWriteArity`,
  `hostCallIdBits`, `consoleOutput`, `hostCallDrain`) and every limit above that
  the module owns — as JSON. Read it from the loaded module for a diagnostic
  panel or a compatibility check instead of copying figures from this page.
  Fields are only ever added.
- `evalInContextRich(expr)` is the rich-value form of `evalInContext`: the
  completion value crosses under the slot-read contract (`-0`, `NaN` and the
  infinities as themselves, functions and opaque objects as `null`, cycles as
  `null`, accessors not invoked, the conversion budget enforced), microtasks
  are drained as for `callFunction`, and the same lifetime ceilings apply.
- `resourceUsage()` reports what an engine retains and has spent — heap bytes,
  steps used, the eval and dynamic-compilation counters, retained dynamic
  function/class definitions, buffered and lifetime console figures, pinned
  buffers, and the compiled program's function count, bytecode bytes and
  retained source bytes. `zippInstanceUsage()` keeps running totals over the
  disposed engines of the whole WASM instance (`enginesLive`, and the
  `disposedDynamic*` counts and bytes of the dynamic code they compiled). An
  engine's compiled program (about 36 functions and 18 KB of bytecode for a
  small guest, dominated by the preamble) and its dynamic code are freed with
  the engine, so the totals are not memory the instance holds; linear memory,
  which never shrinks, is (see "Host lifetime policy").
- `host-sdk/` is the reference host adapter for browsers — one Worker and
  WASM instance per guest, generation-scoped messages, external deadlines
  that terminate the Worker, immutable capability setup, Worker-side bridges
  and eight error categories taken from the engine's own account of each
  failure (`lastErrorKind()` and `disposed`, never message text) — and
  `tests/browser/` runs it in real Chromium, Firefox and WebKit Workers
  against the exact stripped web package. The released web archive ships
  the directory beside the bindings at the same revision (`BUILD-INFO.txt`
  names the SDK version); its main-thread state handling is pinned by
  `tests/node/sdk-contract.mjs` in the boundary suite.
- `lastErrorKind()` is the engine's classification of the last error a
  method threw — `guest`, `conversion`, `usage`, `source` or `resource` —
  recorded where the error is built, and `disposed` is the trusted terminal
  signal. A guest `throw new Error("budget exceeded")` is `guest`; only the
  resource recorder produces `resource`.
- `takeOutput()` drains every console line — `log`/`info`/`debug` and
  `warn`/`error` — in the order it was written; `takeConsole()` returns the same
  lines as `{ stream: "stdout" | "stderr", text }` records. Either drains both
  buffers. (The two streams used to be concatenated, stdout first.)
- `setFingerprintSeed(lo, hi)` may be called before or after `initScript`; a
  seed set before is applied at initialization. Re-keying changes every digest,
  so a host that caches digests must discard them when it re-keys. Equal digests
  are probabilistic evidence of an equal marshalled value; `NaN` is never
  evidence of anything.
- `setGlobalsBatch(indices, values)` is strict: the two arrays must have the
  same length and an index may appear once, checked before any value is
  converted or any slot written. A hole in `values` is an explicit `undefined`.
- `window.dispatchEvent(event)` is a deliberately limited facade: it delivers
  `event` synchronously to the listeners registered on `window` for
  `String(event.type)` and always reports the event as not cancelled. There is
  no `Event` class, no bubbling or capture, no default actions and no DOM; a
  non-object argument is a `TypeError`.
- `setScriptOrigin(name, lineOffset, columnOffset)` must be called before
  `initScript` (after, it is a usage error, like the bridge setters). Every
  argument may be left out: no name is `<anonymous>`, and the offsets must be
  integers. See the positions paragraph above.
- `setInstructionBudget(steps)` may be called before `initScript`, in which case
  the allowance governs top-level execution and `_init`; called after, it
  resizes the running budget, and `renewInstructionBudget` then restores the
  size the host chose. A non-finite number selects the default, a fraction is
  truncated, zero and negatives clamp to one step, and anything above the
  maximum clamps to it.
- `Engine::new()` must not be constructed before the module's `start` function has
  run — wasm32 has no clock, `Vm::new` reads one, and an un-shimmed VM traps on
  construction. `wasm-bindgen(start)` handles this; nothing else should. The
  monotonic clock calls `performance.now` with the Performance object as its
  receiver, so a receiver-strict host is used rather than fallen back from.
- `callFunction` resolves by slot. `evalInContext` compiles fresh on every call and
  installs stable-address definitions, so it is for one-off host
  queries, never a per-frame path; the per-source, retained-source and call-count
  ceilings above enforce that boundary. Guest `eval`, `Function` constructors and
  `ShadowRealm.evaluate` share the VM-wide runtime-compilation ceilings rather
  than bypassing the host helper's counters.
- The engine is interpreter-only here and selects zipp-vm's `safe-sandbox`
  profile, which rejects unsafe Rust in the VM and its regex engine at compile
  time. The x86-64 and ARM64 JIT tiers emit native machine code and are excluded;
  js-sys's optional `unsafe-eval` constructors are disabled as well.
- Build from this directory (or the repository root) so the checked-in Cargo
  configuration links a 1 GiB maximum on the exported WebAssembly memory, above
  the VM's own 512 MiB accounting limit so exhaustion throws instead of trapping.
  Verify that maximum in any post-processed production artifact. This is a
  per-instance limit: the host must separately cap concurrent Workers and
  aggregate origin/process memory.
- Engine entry points are synchronous and this API has no wall-time preemption. Run
  untrusted WASM/script execution in a dedicated Web Worker and terminate the
  Worker when its deadline expires. A timer in that blocked Worker cannot fire:
  the deadline must run in a different responsive context and call
  `Worker.terminate()` rather than asking the guest Worker to cooperate. A native
  builtin, regex operation, JSON conversion, or host bridge implementation can
  perform substantial work as one VM instruction, so the instruction and
  approximate-heap meters are not an OS sandbox, an exact RSS cap, or a
  substitute for Worker termination.
