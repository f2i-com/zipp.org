# Zipp browser GPU Lab

Python-authored float32 graphs, executed by a JavaScript host through WebGPU,
WebGL2, compiled WASM kernels or a JavaScript reference backend. This package is
integrated into Zipp's Python-enabled browser playground.

## Run Python on the browser GPU

From `crates/zipp-wasm`, build `./build-variants.sh all`, start
`node playground/serve.cjs`, and open the printed playground URL. Choose
**Samples → Python: GPU compute**, select WebGL2 or WebGPU and Run. The example
runs vector arithmetic, matrix multiplication, a tiny explicit-weight network,
and an animated Game of Life grid. The console reports the actual backend.

Python compiles to Zipp bytecode and executes inside the WASM Worker. Its built-in
`zipp_gpu` module records graphs; `src/zipp-python-adapter.mjs` drains
`takeHostRequests()` and calls `pythonCall("__zipp_py_deliver", ...)` with results.
The bundled `torch` subset is eager CPU-only; experimental `torch.compile` records
supported GPU inference and training steps (dense layers with relu, gelu, sigmoid
or tanh, softmax, MSE or fused cross-entropy, SGD with momentum, Adam or AdamW,
comparisons and masks, where/masked_fill, clamp, hardtanh/relu6/leaky_relu,
maximum/minimum, dropout drawn on the device, and element selection: slices,
split/chunk, cat/stack, index_select/embedding lookups and gather).
General Python is not compiled to shaders. See the [Torch compatibility guide](../../../docs/python/TORCH_COMPATIBILITY.md).

## Use JavaScript directly

Browser ES modules can import `createRuntime` from `src/runtime.mjs` and call
`await runtime.execute(graph)`. No Python or Zipp VM is required for that path.
See the [complete JavaScript and Python examples](../../../docs/GPU.md#gpu-computing-from-javascript-and-python).
Guest JavaScript inside Zipp uses the separate explicit host queue adapter;
it is not automatically granted browser APIs by the stock playground.

## Diagnostic demo

`python scripts/serve.py` serves `demo/` with no npm install. It runs graphs
previously exported from `../../zipp-vm/src/lang/python/lib/shared/zipp_gpu.py`, rather than executing the displayed
Python source. Use the project playground above to run/edit Python itself.
The native `examples/run_native.py` harness uses installed CPython and Node.

## Backends and limits

`auto` tries WebGPU, WebGL2, compiled WASM, then JavaScript. Failed initialization
attempts are reported by `runtime.info().fallbackAttempts`. Explicit backend
selection fails if unavailable. Hardware GPU paths reject recognized software
renderers. Browser/OS policy selects one adapter; this does not pool GPUs.

Graph IR v2 (stage 1: MLP classification training and inference), v3
(masks, selection and on-device random numbers) and v4 (element selection by
position and by index) cover, on every backend, float32 tensors of rank 0-4:

| Family | Operations |
|---|---|
| Sources | `input`, `full`; v3: `uniform` (see below) |
| Elementwise | `add`, `sub`, `mul`, `div` with NumPy broadcasting; `neg`, `exp`, `log`, `sqrt`, `tanh`, `sigmoid`, `relu`, `positive` (ReLU mask), `gelu` and `gelu_grad` |
| v3 elementwise | `maximum`, `minimum` (NaN from either side; a tie, -0 against +0 included, returns `a`, as PyTorch does); comparisons `eq`, `ne`, `lt`, `le`, `gt`, `ge` returning float32 1/0 masks (a NaN operand satisfies only `ne`); all with NumPy broadcasting |
| v3 selection | `where` with `c`, `a`, `b` (three-way broadcasting): `a` where `c` is nonzero (a NaN counts as nonzero), `b` where it is +0 or -0 |
| Shape | `reshape` (shares storage), `permute`, `transpose` (matrices) |
| v4 slices | `slice` (`a`, `begin`, `stride`, `shape`, one entry per axis of `a`): out[i] = a[begin + i * stride] per axis, a stride any nonzero integer (a negative one walks backwards); `slice_scatter` (`a`, `b`, `begin`, `stride`): a copy of `a` with that box (b's shape) replaced by `b`. Every position the box touches must lie inside `a` |
| v4 indexing | `index_select` (`a`, index `b`, `axis`): along the axis, position k is a's position b[k] (b 1-D); `gather` (`a`, index `b`, `axis`): each output element reads a at its own position with the axis coordinate replaced by b's value there (b has a's rank and is no larger off the axis); `index_add` (`a`, `b`, index `c`, `axis`) and `scatter_add` (`a`, `b`, index `c`, `axis`): a copy of `a` plus every source element added where the index sends it |
| Reductions | `sum`, `mean` over one `axis` (with `keepdim`) or the whole tensor |
| Rows | `softmax`, `log_softmax` over the last axis (max-subtracted) |
| Linear algebra | `matmul`: [M,K]@[K,N] and batched [B,M,K]@[B,K,N] (a batch of 1 or a matrix broadcasts) |
| Integer linear algebra | `matmul_fixed`: the same product over int16 quants and an exact integer sum, `transposed` only. The weight is quantized per step, or once beforehand as an `i16` input with its scales. cpu-js and wasm; the GPU backends refuse it. See [docs/FIXED-POINT.md](docs/FIXED-POINT.md) |
| Losses | `cross_entropy` (mean over rows, integer class targets) and `cross_entropy_grad` = (softmax - onehot)/N |
| Optimizers | `sgd_update`, `momentum_update`, `adam_m`, `adam_v`, `adam_update` (PyTorch's update order) |
| Other | toroidal `life` |

`uniform` (`shape`, `seed` an integer in [0, 2^32), `step` an integer in
[1, 2^31], default 1) is a counter-based generator: element i is
`mix(mix(i ^ k2) + k1) >> 8` times 2^-24, with k1 = `mix(seed ^ 0x9e3779b9)`,
k2 = `mix(step ^ k1)` and `mix` Chris Wellons' lowbias32 hash, all in 32-bit
unsigned arithmetic. It is integer-exact, so every backend (and `zipp_gpu`'s
Python reference) draws the same float32 bits in [0, 1); it is not PyTorch's
random stream. A prepared session evaluates it at the recorded `step` plus the
session step minus one, as it advances `adam_update`, so one recorded dropout
mask (`ge(uniform, p)`) is fresh at every step. Comparisons, `maximum`,
`minimum`, `where` and `uniform` are exact on every backend; the browser harness
holds WebGPU and WebGL2 to bit equality with cpu-js on them (under ANGLE's
Direct3D backend `x < y ? y : x` lost a tied zero's sign, so the shaders decide
ties before ordering).

The two v4 accumulations have a fixed order, which is part of the protocol:
each output element is its base value, then every contribution that lands on
it in ascending index position (for `scatter_add`, ascending position along the
axis), one float32 addition at a time, left to right. That is PyTorch's CPU
order for `index_add_`, `scatter_add_` and the embedding gradient, so the
gradient of an `index_select` (an `index_add` into zeros) or a `gather` (a
`scatter_add` into zeros) is the same float32 bits on every backend, added in
the order PyTorch adds them; the GPU shaders walk each output's contributors
in that order rather than using atomics. An index is data every kernel addresses memory
with, so it must be an `input` (static or fed per session step, read through
reshapes) of integers in [0, extent): static data is checked when the graph is
validated and a fed index at every upload, against the smallest extent any
node indexes with it (`describe()` reports it as `indexBound`); the kernels
also clamp defensively. `slice`, `slice_scatter`, `index_select` and `gather`
move values without arithmetic, so signed zeros survive, and the browser
harness holds WebGPU and WebGL2 to bit equality with cpu-js on all six
operations (including the accumulation-order case: 1 + 2^-24 + 2^-24 is 1 left
to right and 1 + 2^-23 the other way).

GELU is the exact-erf form 0.5*x*(1 + erf(x/sqrt(2))). No backend language has
erf, so all of them evaluate one shared approximation (a Taylor series below 0.5
and Numerical Recipes' erfc fit above it, fractional error below 1.2e-7); see
`src/kernel-math.mjs`. MSE needs no fused op: `sub`, `mul` and `mean` express it
and its gradient. Optimizer nodes return the next value of a tensor, so a whole
training step (forward, loss, backward and update of every parameter and moment)
runs on the device as one graph; the next step feeds those outputs back as inputs.

Only named outputs are read back. Inputs and outputs are finite float32: NaN
produced inside a graph (overflow, then `inf - inf`) propagates through ReLU and
the reductions and fails readback with `NUMBER` on every backend, including the
GPUs checked here. One graph runs at a time; await it before submitting another.
Dispose the runtime after outstanding work finishes. Protocol versions 1 to 5
are accepted; each adds operations and every older graph means the same
thing under a newer version. `zipp_gpu.Graph.program()` labels a graph 2 only
once it uses something version 1 did not define (a new operation, rank above
two, broadcasting beyond a scalar operand, an axis reduction or a batched
matmul), 3 only once it uses `maximum`, `minimum`, a comparison, `where` or
`uniform`, and 4 only once it uses `slice`, `slice_scatter`, `index_select`,
`index_add`, `gather` or `scatter_add`, so graphs an older host understands
still arrive labelled the way it expects and an older host refuses a newer
graph instead of misreading it.

Default validation limits include 512 nodes, 4,194,304 elements per tensor,
65,536 per dimension, 64 MiB summed **logical** node storage, 100 million
estimated operations and 64 outputs. A backend may raise the work budget
(SIMD WASM 400M, WebGL2 500M, WebGPU 1G) and lower size limits to what its
device holds; host limits passed to `createRuntime({limits: ...})` always win,
and `runtime.info().limits` reports the result. `maxWebGLTextureBytes`
separately limits live WebGL textures to 128 MiB, including padding, reduction
scratch and pooled textures. WebGL2 stores one scalar per R32F texel (4 bytes)
where R32F is renderable and falls back to RGBA32F (16 bytes). The result reports
`stats.webglTexturePeakBytes`. This is requested texture storage, not a bound on
all driver VRAM, shader objects or CPU staging/readback memory.

The GPU backends record each execution as one WebGPU command buffer (one submit,
one readback map; a session step of more than 160 dispatches is submitted in
parts, so that the device works while the rest is recorded) or one run of WebGL
draws, reuse buffers and textures across
executions, and key pipelines by kernel with shapes passed as uniforms. Driver
errors are checked once per execution; `createRuntime({debug: true})` restores
per-dispatch WebGL error/framebuffer checks and per-node WebGPU error scopes.

Limits are host policy. The adapter also bounds pending requests, refuses work
over quota through the program's own error callback (asynchronously, so a
callback that resubmits cannot recurse), and rejects work after tenant invalidation.

## Source map

- `src/graph.mjs`: protocol, shapes and work/size validation.
- `src/runtime.mjs`, `src/backends/`: scheduling, shaders, fallback kernels and cleanup; `webgpu-llm.mjs` has the language-model kernels.
- `src/kernel-math.mjs`: the scalar definitions (erf-based GELU, sigmoid, NaN-keeping ReLU) every backend implements.
- `src/zipp-python-adapter.mjs`: actual Python host bridge.
- `src/zipp-adapter.mjs`, `src/zipp-guest.js`: opt-in JavaScript guest integration.
- `../../zipp-vm/src/lang/python/lib/shared/zipp_gpu.py`: native Python graph authoring/export library.
- `src/quant.mjs`: Q4_K block decoding, a port of ggml's own, checked against
  the `f2i-gguf-quants` crate rather than only against itself. An `input` node may
  declare `dtype: 'q4_k'` and carry blocks instead of values; a `matmul` with
  `transposed: true` reads them as it goes. The weight stays 144 bytes per 256
  values on the device — 7.1 times smaller — and the result is bit for bit what
  the same matmul over decoded values gives, because decoding is exact. All four
  backends do this; each has its own decoder, and each is held to that equality
  (WebGPU's kernels for language models aside, see below).
  `scripts/check-gpu-matmul.cjs` measures the two GPU ones in a real browser.
- `docs/FIXED-POINT.md`: `matmul_fixed`, the one operation here that is *not*
  float32. Both sides are quantized to int16 with a per-row scale and the
  products are summed as integers, so cpu-js and wasm reach the same answer by
  construction rather than by agreeing about rounding order — which is what a
  proof system over a prime field needs, and what lets a redundant-execution
  check compare for equality instead of within a tolerance. It costs 1.8e-04
  median relative error against `matmul`. Quantising the weight once at bind
  time -- `quantizeWeight`, an `i16` input and its scales -- gives bit-identical
  results and, at m = 1, runs *faster* than the float32 matmul (0.21 ms against
  0.30) by skipping the decode, for 3.56 times the resident bytes. WebGPU and
  WebGL2 have no 64-bit integer to accumulate in and refuse the graph rather
  than returning zeros.
- `wasm/kernels.wasm`: the COMMITTED binary of the freestanding kernels, built
  from `../rust/zipp-kernels` (`no_std` Rust, SIMD, no allocator, no imports).
  `npm test`, the Node GPU suites and the `javascript-python` release archive
  all load this exact blob. Rebuild it with `scripts/build_wasm.sh` — cargo
  alone, no separate link step, `--locked`, Rust 1.92.0 — and commit the source
  change and the new binary together. The build does not depend on where it ran
  -- recorded paths are remapped and symbol names stripped, and a Linux and a
  Windows build are byte-identical -- so CI rebuilds it and fails if the result
  differs from what is committed.
  `backend-bits.test.mjs` holds the compiled module to bit-for-bit equality with
  the JavaScript reference over whole training steps.
- `tests/`: numerical checks, allocation/lifecycle mocks and browser cases; `tests/ml-cases.mjs`
  holds the per-operation fixtures, the MLP training-step generator and the prepared
  dropout MLP and embedding/slice session shared with the browser; `tests/ir-v3.test.mjs`
  covers version 3 (NaN, ties and signed zeros, the generator's known answers and
  statistics, per-step draws) and `tests/ir-v4.test.mjs` version 4 (validation, each
  operation against an independent coordinate-wise statement, the accumulation order,
  fed and bounds-checked index inputs, cpu-js and wasm bit for bit) and
  `tests/ir-v5.test.mjs` version 5 (choosing a token, rows of a table in its blocks).
- `docs/INTEGRATION.md`, `docs/ARCHITECTURE.md`, `docs/VALIDATION.md`: contracts and evidence.

## Check and rebuild

```sh
npm test
py -3.13 tests/test_python.py
python examples/run_native.py
python scripts/browser_smoke.py        # real WebGPU/WebGL2 in Chrome (Playwright); REQUIRE_GPU=1 to insist
```

After building a Python-enabled Node package in `../tests/node/pkg`, run
`node ../tests/node/python-frontend.cjs`, `node ../tests/node/python-gpu.cjs`
and `node ../tests/node/python-training.cjs`.
The dedicated Python CI lane builds this artifact explicitly and asserts Python
is enabled. Real WebGL2/WebGPU execution requires browser hardware: use
`scripts/browser_smoke.py` (serves this directory on 127.0.0.1, runs every case on
every backend against the JavaScript reference plus an MNIST-sized training step,
and writes `docs/browser-validation.json`), the demo's **Check all backends**, or
`landing/scripts/smoke-browser.py` with `REQUIRE_GPU=1`. On hybrid-GPU Windows
machines Chrome ignores `powerPreference`; the script passes
`--force_high_performance_gpu` (override with `GPU_FLAGS`). A missing GPU is not a
successful GPU check.

Rebuild the standalone kernel with `sh scripts/build_wasm.sh`: cargo with Rust
1.92.0 and the `wasm32-unknown-unknown` target. A Linux build and a Windows one
(Git Bash) produce the same bytes (built with `+simd128`; browsers without
WebAssembly SIMD fall back to JavaScript).
The kernel module is separate from Zipp WASM; rebuilding it does not rebuild Python.

## Sessions that share tensors

`runtime.prepare(program, {share: session})` prepares a second graph over tensors
a live session already holds: an input given the very array one of its inputs was
given (a weight) is not uploaded again, and an input that carries an output of
the same name and shape is the same tensor, so a run of either session advances
it for both. That is how a graph over 64 tokens of a prompt and a graph over one
token work on one language model and one set of caches. A failed run leaves the
sessions that share its carried tensors unusable, and a tensor is freed when the
last session holding it is disposed. `owned: true` hands the program's arrays
over instead of having them copied; nothing may write to them afterwards.

`session.submit(steps, options)` is `run` for a host that keeps the device busy: it
resolves once the steps are submitted, to `{result}`, a promise of what `run`
returns. The next run, of this session or another, may be submitted before that
settles and starts from what this one leaves; the device then has no gap between
them. Results settle in order. After one fails, every later one fails too, and the
session is poisoned. Only WebGPU overlaps runs; elsewhere the steps have run when
`submit` resolves.

Two calls let a host use the time it would spend waiting. `session.run(steps,
{meanwhile})` calls `meanwhile` once, when every step is submitted: the moment to
put the next run's inputs together. `runtime.warm(program)` starts compiling the
kernels a session of that program will run and returns at once, without uploading
or running anything; `runtime.compiles` says whether the backend has any to compile.

## A step that feeds itself

Version 5 has the two operations a language model needs to go from one token to
the next without its host. `take_rows` (a: a table `[N, K]`, float32 or still in
its Q4_K or Q6_K blocks; b: a 1-D index) gives rows of it. `next_token` (a: the
logits; b: up to 1,024 recent tokens, -1 for none; c: temperature, top-k from 1 to
256, top-p, repetition penalty and a draw from [0, 1)) gives the token's index, or
-1 where a logit is not finite, or -2 where more than 1,024 tokens tie for a place
and the device leaves the choice to its host. An index a session carries may be
another step's `next_token`, so one `session.run` of sixteen steps generates
sixteen tokens. They run on WebGPU, WASM and cpu-js; WebGL2 reports `UNSUPPORTED`.

## A language model's step on WebGPU

`src/backends/webgpu-llm.mjs` has kernels for what a cached decode step is made
of, found in the graph by shape rather than by new operations, so the same graph
runs everywhere: a product of one or two rows with a wide matrix (float32, Q4_K
or Q6_K blocks), RMSNorm, attention over a carried cache (it reads only the
columns the fed mask leaves open), a softmax of 128 columns or more, and the
one-hot cache write, done in place. What would otherwise wait for each other is
put together: up to three products of the same row in one dispatch, products with
the elementwise chain that reads them, and the queries' and keys' norms, rotation
and cache write. A layer of Qwen3 is 8 dispatches instead of 19;
`runtime.impl.beside = false` gives each its own again (a product has the same bits
either way). A session starts compiling its kernels before it uploads its weights.

A prompt's chunk of 16 rows or more has kernels of its own. Its products over
quantized weights go in tiles of 16 rows by 64 outputs, with K shared out among
several of them where there are few, which a second kernel adds up; its attention takes eight rows of a head at a time, which
share their reads of the keys and values. Attention of a few rows over more than 256
open columns is split into pieces of 128 columns. A fed input of 65,536 values or
more that is nearly all zeros (a rotation matrix a token) is uploaded as its other
values.

How many invocations share the sum of one output of a single row depends on the
product's two dimensions, so that a large weight gives each of them more to do. On an
RTX 5090 a Q4_K weight of 9728 by 2560 takes 12 µs, about 1,200 GB/s of it.

A small GPU has other limits: how many reads it can start, and what its caches hold.
So blocks are read 16 bytes at a time and not decoded first: a scale is applied to
the sum of 16 or 32 products. Tiles that need the same weights run one after another.
Qwen3 0.6B on the Radeon built into a desktop Ryzen (two cores, shared memory) takes
24 ms a token and 380 ms for a chunk of 64, and took 39 and 505 without this.

The kernels' sums are taken in another order than
the nodes they replace, so they agree with the other backends within this
package's tolerance and not in bits. So do a quantized weight and its decoded values with one or two rows
and from 16 on; between those the two have the same bits; `runtime.impl.llm = false` turns them off.

This remains an experimental graph engine: no general kernel fusion, persistent
cross-request tensors, float16, convolutions or general shader compiler. Apart
from those kernels WebGPU fuses only what keeps every element's arithmetic unchanged (`src/fusion.mjs`: elementwise chains, computed in the small matmul they read; transposes read by
matmuls; one-dispatch sums and cross-entropy with its gradient; Adam's three updates, two
parameters per dispatch). Matrix products are tiled only on WebGPU
(16x16 workgroup tiles, and register-blocked 64x64 or 128x128 tiles for large
products) and register-blocked in the SIMD WASM kernels. Measured timings are in `docs/VALIDATION.md`; at MNIST
scale a step is dominated by host transfers, not GPU arithmetic. Source and
kernels are Apache-2.0; see LICENSE and NOTICE.
