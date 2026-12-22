# ZIPP reference

Start with the [installation guide](../README.md), the
[v0.0.50 release notes](releases/0.0.50.md) or the
[documentation index](README.md). The [performance roadmap](PERF_ROADMAP.md)
tracks open work. The [earlier technical reference](archive/DOC-through-B252.md)
is preserved for historical context.

## Contents

- [Build and workspace](#build-and-workspace)
- [Command-line goals](#command-line-goals)
- [Conformance and language coverage](#conformance-and-language-coverage)
- [Frontend design](#frontend-design)
- [Runtime and object model](#runtime-and-object-model)
- [Native JITs](#native-jits)
- [Garbage collection](#garbage-collection)
- [Embedding](#embedding)
- [Security profiles](#security-profiles)
- [Source layout](#source-layout)
- [Development gate](#development-gate)
- [Performance evidence](#performance-evidence)

## Build and workspace

Building the ordinary CLI requires stable Rust.

```sh
git clone https://github.com/f2i-com/zipp.org.git zipp
cd zipp
cargo build --locked --release -p zipp-cli
./target/release/zipp js examples/hello.js
```

The ordinary Cargo release profile and the published binaries can use
different optimisation and training settings. Check the running binary
with `zipp --version --json`. The [release build workflow](../.github/workflows/release-build.yml)
records the toolchain and features for each platform.

| Path | Role |
|---|---|
| `crates/zipp-vm` | Core ES2025 lexer, parser, compiler, bytecode, interpreter, runtime, GC, native JITs, and C-ABI plugin host. |
| `crates/zipp-bytecode` | Shared register bytecode format (`.zbc`) and serializer. |
| `crates/zipp-plugin-api` | Zero-dependency C-ABI v2 dynamic plugin contract, loader, and SHA-256 manifest verifier. |
| `crates/zipp-cli` | Lean `zipp` command-line front end and dynamic plugin dispatcher. |
| `plugins/` | Dynamic C-ABI v2 plugins (`ts`, `python`, `php`, `rust`, `lua`, `node`, `gpu` + `zipp-plugin-gpu-core`). |
| `crates/zipp-regress` | Project-maintained ECMAScript regex engine fork. |
| `crates/zipp-wasm` | Separately resolved wasm32/browser embedding. |
| `crates/zipp-sandbox` | Separately resolved hardened native runner (no JIT, no plugins). |

The WASM and hardened runner workspaces are excluded from the root workspace on
purpose. Cargo unifies features within a workspace; including them would combine
the ordinary CLI's JIT with their interpreter-only `safe-sandbox` profile and
weaken the compile-time boundary.

Native code generation is feature-gated. Building the VM with
`cargo build --locked -p zipp-vm --no-default-features` selects the native
interpreter. wasm32 uses the interpreter. x86-64 has a native backend. So has
[ARM64](#arm64), behind the Cargo feature `jit-a64`.

## Command-line goals

```text
zipp js  file.js    CommonJS-shaped script goal, with ESM-shaped fallback
zipp mjs file.mjs   ES module goal, including top-level await
```

`zipp js` permits top-level `return`, matching the CommonJS-shaped source real
packages expect. `--script-goal` selects the pure ECMAScript Script goal used by
the test262 harness.

The ordinary CLI is for trusted programs. `zipp sandbox` and `zipp js
--sandbox` remain compatibility aliases with resource supervision, but their
executable still contains the native JIT machinery, and the hardened build's
regular-expression execution and backtrack-memory budgets are not compiled in,
so a catastrophic pattern runs until the wall-clock timeout instead of raising
a catchable `RangeError`. Use the separately built `zipp-sandbox` when
compile-time JIT/unsafe exclusion, or the full resource policy, matters.

`WebAssembly` runs on wasmi, an interpreter, or in the 64-bit release CLIs on
Wasmtime, which compiles it, whenever the JIT is on (`ZIPP_NOJIT=1`, which the
sandboxed child sets, keeps it on wasmi; so does `ZIPP_WASM_INTERP=1` alone).
Under a step budget or heap limit (an embedder's, or the sandbox's) its
instructions are charged to the budget and its memories and tables count
against the heap limit. A host's abort request stops it within milliseconds:
Wasmtime checks at each 5 ms epoch tick, wasmi between slices of its fuel.
The exception is a module's start function on wasmi, which wasmi cannot
resume, so there the request is seen at the start function's imports and
the step budget bounds it.

## Conformance and language coverage

The core Test262 corpus is pinned to
`2e58f87d8350ad51224617a041c6e041d52f8444`, including staging and excluding the
separate `intl402` suite. See the [correctness report](CORRECTNESS.md) for measured counts.
CI runs the unmodified corpus once against the
[expected-failure manifest](../tools/test262-expected-failures.txt), whose single
entry is an Annex B test carrying a superseded ES2017 expectation. Any other
failure, an entry that passes, or a skip fails the gate. No test is patched.

The German `String/internalUsage.js` modes now pass without test changes.
DateTimeFormat uses generated CLDR 48 data for `en`/`en-US`, `de`/`de-DE`,
`ja`/`ja-JP`, `zh`/`zh-CN` and `ar-EG`. Its original pinned ECMA-402 shard passes
492/492 executions without skips. Other Intl services currently ship English
locale data only; this is not a claim of complete ECMA-402 conformance.

One limitation there is about missing Unicode data rather than missing locales,
so it shows up even in English: `Intl.Segmenter` does not ship the UAX #29
`Grapheme_Cluster_Break` / `Word_Break` / `Sentence_Break` tables. Its
`grapheme` granularity therefore splits Hangul jamo sequences, regional-
indicator (flag) pairs and ZWJ/skin-tone emoji sequences into several segments,
and `sentence` returns the whole string as one segment.
`crates/zipp-vm/src/vm/segmenter.rs` states exactly which UAX #29 rules are and
are not implemented.

Errored module cycles, repeat dynamic import of those cycles, deferred-module
top-level-await ordering, module-source path handling, and cross-realm
`Array.from` / `TypedArray.from` behavior are fixed; older descriptions of those
items are historical.

Zipp implements modern ES2015–ES2025 language and runtime features, including:

- classes, private elements, static blocks, computed keys, and all eight
  decorator kinds;
- destructuring, spread/rest, generators, async generators, promises, iterator
  helpers, and `using` / `await using`;
- `Map`, `Set`, weak collections, weak references, and finalization registries;
- 12 TypedArray kinds including `Float16Array`, `DataView`, resizable and
  transferable buffers, shared memory, and atomics;
- `BigInt`, symbols, proxies, all 13 Reflect traps with invariant checks, and a
  real `console` global;
- modern RegExp syntax and behavior: named groups, lookbehind, `/d` indices,
  and `/v` Unicode sets;
- modules with top-level await, dynamic import, import attributes, and
  typed/deferred/source-phase forms;
- `eval`, `Function`, `ShadowRealm`, `Temporal`, and iterator/set proposals used
  by the pinned suite.

Temporal includes fifteen calendars. Twelve are closed-form; Chinese and Dangi
use astronomical calculation, and Umm al-Qura follows the required month data.
The IANA time-zone database is generated from pinned upstream data. Broad
Intl/CLDR locale coverage and some calendar/numbering-system behavior remain
platform gaps. The DateTimeFormat tables come from the official CLDR
release, with recorded hashes and the upstream Unicode license.

The conformance gate is intentionally multi-mode: default JIT,
interpreter-only, forced-JIT, and majors-only-GC runs must produce the same
failure identities. Tier-differential fuzzing additionally compares generated
self-checking programs across Node, the interpreter, and JIT-tier controls.

## Frontend design

`crates/zipp-vm/src/lang/js/parse` is a hand-written lexer and recursive-descent parser.
It owns its AST and strings, so parsed programs can be cached and shared without
an arena lifetime. The compiler builds a separate binding/scope model; parser
scope state exists only long enough to enforce static semantics and early
errors.

Several choices follow directly from ECMAScript rather than from parser style:

- A call can be represented as an assignment target because Annex B requires
  some sloppy call assignments to parse and fail at runtime.
- Strings use the engine's `StrVal`, preserving lone UTF-16 surrogates.
- Parenthesization is recorded only where it is observable instead of wrapping
  every expression in another node.
- Arrow/object/destructuring cover grammars are parsed as a permissive superset
  once; deferred errors are discharged when the grammar resolves.
- The lexer receives whether a regular expression is grammatically allowed,
  avoiding an unreliable “previous token” guess for `/`.
- Template scanning yields to the parser at `${` and resumes at the matching
  `}`, which naturally handles nested templates.

The frontend was built primarily for correct early errors. Binding collisions,
strict directive prologues, Annex B declaration positions, private-name
environments, parameter uniqueness, and class property-name rules depend on
context available while parsing and cannot be reconstructed reliably from a
context-free tree afterward.

## Runtime and object model

Values are NaN-boxed into 64 bits. Heap values carry stable slot indices; the
heap stores object payloads separately and maintains parallel generation and
version data used by guards, garbage collection, and inline caches.

Objects use shared shapes for stable layouts and dictionary behavior for
layouts that no longer benefit from shape sharing. Per-call-site caches guard
receiver identity or exact shape plus live versions and prototype-hop versions.
Every optimized property route has a precise slow fallback for accessors,
proxies, exotic objects, custom prototypes, mutation, and cross-realm cases.

The bytecode VM uses explicit register frames. Calls, exceptions, async jobs,
modules, realm state, and host hooks are runtime structures rather than Rust
stack recursion. This is also why native deoptimization can flush register
homes and resume the interpreter at an exact bytecode instruction.

## Native JITs

### x86-64

Hot loop backedges can enter OSR regions; hot functions can enter a
whole-function tier. A loop is offered to progressively broader plans:

| Tier | Representation | Typical work |
|---|---|---|
| SROA | promoted scalars | narrow local aggregate shapes |
| INT / INT-GPR | unboxed integers | arithmetic, comparisons, pinned arrays/strings, selected inlined calls |
| REGALLOC / DOUBLE | unboxed doubles in register homes | fractional numeric loops and typed access |
| MEM | boxed `Value`s | broad bytecode coverage with guarded inline caches and helpers |

Plans can pin immutable or version-guarded receiver facts at entry. Each access
rechecks the identity, version, kind, length, or bounds that licenses its direct
load. A failed proof takes the generic route or a precise side exit; it does not
turn a speculative assumption into JavaScript semantics.

Integer homes must preserve the exact-number boundary and cannot encode `-0`.
Operations that can leave the exact ±2^53 range, introduce negative zero, or
observe a different live intrinsic bail to the interpreter. Side exits flush
every live home, identify the exact resume instruction, and contribute to a
bounded deopt budget; repeatedly unstable regions are evicted.

Useful diagnostics include:

```text
ZIPP_JITLOG=1       tier decisions, deopts, evictions, and mechanisms
ZIPP_JITDECLINE=1   the planner check that rejected a region
ZIPP_PROF=1         runtime phase sampling
ZIPP_PROF_PC=1      Windows x86-64 emitted/native PC attribution
ZIPP_NOJIT=1        interpreter-only (presence checked; unset for JIT)
ZIPP_WASM_INTERP=1  WebAssembly on wasmi even with the JIT on
```

Feature-ablation environment probes are cached outside hot paths; calling
`std::env` in a per-operation path is itself large enough to invalidate a
microbenchmark.

### ARM64

The Linux ARM64 download has a JavaScript JIT. It translates the finished
x86-64 code of each body to ARM64 instructions (`codegen/a64.rs`), so every
tier reaches ARM64 without a second code generator. A body with an instruction
the translator does not know stays interpreted. Regular expressions and Python
have no native code on ARM64. WebAssembly modules are compiled with Wasmtime.

`ZIPP_A64_JIT=0` turns the JavaScript JIT off, and the program runs in the lite
loop and the loop runner. A build from source has the JIT with the Cargo
feature:

```sh
cargo build --release -p zipp-cli --features jit-a64
```

`ZIPP_A64_STATS=1` prints what was translated, and `ZIPP_A64_CHECK=1` checks
every call between compiled code and the runtime. A short program can be slower
than in the interpreter, since translating its code takes time that few runs win
back. On Windows ARM64 the JIT is off unless `ZIPP_A64_JIT=1`: only the unit
tests have run with it there.

The ARM64 workflow runs the unit tests on Linux, Windows and macOS runners with
the JIT on and off, and with `full=true` the whole native suite and Test262 on
Linux with the JIT on. A cross-compile proves only that the code builds.

## Garbage collection

The heap uses stable indices, a non-moving generational nursery, and mark-sweep
old space. Minor collections trace young reachability plus remembered
old-to-young edges; major collections trace the complete graph. Allocation,
promotion, recycled shells, write barriers, weak edges, finalizers, and external
payload accounting share the same stable slot identity.

The design basis and edge inventory remain in
[`docs/archive/NURSERY_DESIGN.md`](archive/NURSERY_DESIGN.md). That document began as a proposal but
its non-moving index-state nursery is now implemented; historical estimates in
it are not current benchmark claims.

Useful controls:

```text
ZIPP_NO_NURSERY=1          majors-only collector
ZIPP_GC_STRESS=1           collect on every allocation
ZIPP_NURSERY_VERIFY=1      compare minor liveness with a full mark
ZIPP_NURSERY_YOUNG_BUDGET  pin the young allocation budget
ZIPP_NO_NURSERY_ADAPT=1    disable adaptive budget sizing
```

## Embedding

`embed::ScriptState` keeps one compiled VM alive across host calls. It can
evaluate in the live global context, call functions, and address top-level
bindings by stable slot index.

Values cross the boundary as owned `HostValue` trees, never as VM-local
`Value`s. A `Value` contains a heap slot meaningful only inside its originating
live VM. Arrays and plain objects can be marshalled structurally; functions,
classes, maps, dates, proxies, cycles, and other non-data shapes cross as
`Opaque`. Writing a structural object back declines to overwrite opaque slots
or properties, preventing a host read/modify/write cycle from deleting methods
it could not represent.

Prefer `call_slot` in repeated host loops: a slot is a direct index. `call_global`
and `has_global_function` resolve the name the way a bare identifier read does —
program and eval-created bindings, the global object and its prototype chain,
then the builtins — on every call, reading the current binding rather than a
cached function value, and compile nothing (until the 11 September 2026 audit's
ZIPP-03 the name was evaluated as a fresh program per call, which spent the
dynamic-code allowance and interned a program for the VM's lifetime). Neither
name call drains microtasks; `call_slot` does. `compile_script_with_options`
states the grammar goal per compilation (`ScriptGoal::Compat` or `Pure`) instead
of inheriting the process-wide switch, and `compile_script_with_preamble`
compiles engine plumbing ahead of a guest while keeping the guest's own
`"use strict"` directive in force.

Under `safe-sandbox` the limits are per VM. `set_limits` attaches the
instruction meter, which `set_heap_limit`, `set_output_limit`,
`set_dynamic_code_limits` and `set_regex_step_limit` (the steps one regex
search may take before it throws a catchable `RangeError`) configure.
`set_sandbox_caps` moves the profile's fixed caps on what ordinary content can
make the engine do — regex pattern bytes (16 KiB), arrays nested in one `join`
(4), JSON nesting (64) and BigInt bits (2^20) — with or without a meter; each
is clamped to `SandboxCaps::MAX`, and the two depths need native stack on the
VM's thread in proportion. Reaching any of them throws a catchable
`RangeError`.

`crates/zipp-wasm` exposes this API through wasm-bindgen and installs host
bridges. wasm32 has no usable `std::time::Instant` implementation, so
`vm/clock.rs` accepts host clock hooks; native targets re-export standard time.
Untrusted browser runs need one dedicated Worker/WASM instance per tenant and a
host-enforced wall deadline. Destroying the Worker is the complete lifetime and
memory reclamation boundary.

## Security profiles

The ordinary CLI favors throughput and contains unsafe native code generation.
It is not the sole boundary for arbitrary hostile code.

The separately resolved native sandbox disables default VM features, enables
`safe-sandbox`, forbids unsafe engine/regex code at compile time, uses the secure
allocator profile, meters instructions and heap growth, caps output and runtime
compilation, confines opt-in imports, and supervises the child with a hard wall
deadline. It still runs as the invoking OS user.

The WASM profile additionally relies on WebAssembly memory isolation and a hard
linear-memory maximum, but wall time remains a host responsibility. Full threat
models, limits, import caveats, terminal sanitization, and deployment recipes
are in [`SECURITY.md`](../SECURITY.md) and the two runner READMEs.

## Source layout

```text
crates/zipp-vm/src/
  lang/             the languages (see LANGUAGES.md); lang/mod.rs holds
                    the `Language` trait and the table of languages
    js/parse/       JavaScript source -> owned AST
    js/compile/     AST -> register bytecode
    js/front.rs     the parse entry points, one per grammar
    python/         parser/ (the zipp-pyparse crate), frontend/,
                    runtime/ (JS), lib/ (bundled modules),
                    vm/ (Py* instructions, tables, tensors), jit/
  bytecode.rs       instruction definitions
  value.rs          NaN-boxed Value
  heap.rs           object storage, shapes, generations, GC substrate
  vm/               interpreter and runtime services
  codegen/          x86-64 plans and emission; a64.rs translates it to ARM64
  embed.rs          persistent host API

crates/zipp-cli/    ordinary command-line executable
crates/zipp-wasm/   browser/Worker embedding workspace
crates/zipp-sandbox hardened native workspace
tools/              conformance, PGO, benchmark, fuzz, and maintenance tools
bench/              scored, hostile, research, and training workloads
```

Large Rust modules are split with `tools/split_rs.py`; its output must
concatenate byte-identically to the original. `tools/remap_anchors.py` can
translate historical `file.rs:line` references after a split.

## Development gate

Minimum release checks for engine work:

```sh
cargo build --release
cargo test --workspace --release
cargo check -p zipp-vm --no-default-features
cargo check -p zipp-vm --no-default-features --features safe-sandbox
```

Changes to the separately resolved workspaces need their own locked release
tests. JIT, deopt, object-model, property, realm, or GC changes need targeted
Node parity cases, forced-tier/GC modes, and the tier-differential fuzz slice.

The full conformance gate runs `tools/run_test262.py` against a freshly rebuilt
release CLI, then compares the sorted failures with the checked-in expected
list. On Windows set `PYTHONUTF8=1`; otherwise one non-ASCII failure can abort
console decoding after the run has done its work.

```text
default
ZIPP_NOJIT=1
ZIPP_JIT_THRESHOLD=1
ZIPP_NO_NURSERY=1
```

All four must return the same expected identities. The forced-JIT pass matters:
most test262 programs are short and do not naturally cross the ordinary hotness
threshold, so default conformance alone cannot certify native helper paths.

Benchmark changes follow [`bench/README.md`](../bench/README.md). Routine outputs
belong under ignored `target/bench-results/`; public claims require a clean,
complete, provenance-stamped capture.

## Performance evidence

The [performance guide](PERFORMANCE.md) links to the published v0.0.50
application measurements, the release comparison across 558 cases and the
historical four-engine captures. Each uses its own executable hashes,
workloads and sampling method. The [benchmark guide](../bench/README.md)
explains when a new capture can replace an existing baseline.

The optional all-30 view is an explicitly derived equal-row aggregate. It does
not erase suite ownership: its point is
`exp((13 × ln(G13) + 17 × ln(G17)) / 30)`, and its descriptive bootstrap treats
the two separately captured suites as independent strata. Node point gaps
remain, so it is not an every-row superiority claim.

Current optimization evidence and next work live in `docs/PERF_ROADMAP.md`. Detailed
B001–B252 measurements and refutations live in the archive.

The distinction is deliberate:

- a same-binary off-switch A/B attributes a mechanism;
- a frozen old/new binary A/B checks final layout and generalisation;
- a filtered Node run prices the remaining row gap; and
- only a clean full PGO Node/Bun/Deno/Zipp capture updates public ratios.

Always report comparator identity, binary hash, commit/dirty state, switches,
repetitions and order, exact correctness, ratio and interval, and any unavailable
analysis. Keep neutral and negative results; they are part of the engineering
record, not failed documentation.
