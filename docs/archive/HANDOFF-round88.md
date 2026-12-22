# ZIPP performance handover, Round 88

> Archived on 22 December 2026. It describes commit `74b36595`, before v0.0.51.
> The current one is [`HANDOVER.md`](../../HANDOVER.md).

**Start with Defuddle's `toMarkdown` (Domino + Turndown) and WebforAI's `parse5`.**
The goal is beating Node.js on warm, steady-state (`q4`), cold (`first`), and wall time on the unmodified [application suite](../../bench/apps/README.md) (`defuddle`, `webforai`, `linkedom`). Keep Python, PHP and Rust in the regression checks when changing shared VM code.

The latest measured code is `74b36595` on `dev`. The work is committed locally.
Use that revision as the next baseline. Round 88 (Waves 1–10) compared it with
`714bf8a3` (Round 87) and Node.js `v24.19.0`. The CLI still reports version
0.0.50, so use commit IDs and binary hashes to identify the builds:

- `target/bench-results/round88/wave10/zipp.exe` SHA-256: `EE6C92B8F14D873124E4D814F0A8C6714F911B8A39FCEC1E2FA5EFB056EEC7E7`
- `target/bench-results/round88/wave10/plugins/zipp_plugin_node.dll` SHA-256: `15E37C7274C8DE637ABE69A93781BDF60DCECF4D009D2680B4B573594F80FDF8`

## What the last measurements showed

Windows x64 (AMD Ryzen 9 9950X3D, CCD0 3D V-Cache `--mask 0xFFFF`), Rust 1.92.0
MSVC, unmodified Cargo `--release` (`lto = "fat"`, `codegen-units = 1`),
Node.js `v24.19.0`, quiet host CPU (~0% background load).

### Paired 64-iteration steady-state (11 alternating high-priority blocks)

Ratios are medians of within-block ratios (wins/11 where `< 1.0` means faster).

| App | Metric | Baseline (`714bf8a3`) | New (`74b36595`) | Node `v24.19.0` | New / Baseline | New / Node |
|---|---|---:|---:|---:|---:|---:|
| **LinkeDOM** | `gcyc` | 1.444 | **1.451** | 2.444 | 1.012× (4/11) | **0.602×** (11/11, −39.8%) |
| | `warm` | 0.94 ms | **0.93 ms** | 1.08 ms | 0.997× (7/11) | **0.900×** (9/11, −10.0%) |
| | `q4` | 0.85 ms | **0.84 ms** | 0.77 ms | 0.988× (8/11) | 1.088× (1/11) |
| | `first` | 9.64 ms | 9.65 ms | 7.39 ms | 1.017× (5/11) | 1.299× (0/11) |
| **Defuddle** | `gcyc` | 8.226 | **8.006** | 11.653 | **0.964×** (11/11) | **0.681×** (11/11, −31.9%) |
| | `warm` | 23.13 ms | **21.80 ms** | 21.69 ms | **0.941×** (11/11, −5.9%) | **1.006×** (5/11, +0.11 ms) |
| | `q4` | 22.63 ms | **21.47 ms** | 20.14 ms | **0.948×** (11/11, −5.2%) | 1.070× (0/11, was 1.129×) |
| | `best1` | 21.52 ms | **19.97 ms** | 17.86 ms | −1.55 ms | sub-20 ms |
| | `first` | 94.54 ms | 101.98 ms | 86.06 ms | 1.084× (1/11) | 1.185× (0/11) |
| **WebforAI** | `gcyc` | 6.518 | **6.440** | 9.586 | 0.992× (9/11) | **0.676×** (11/11, −32.4%) |
| | `warm` | 16.39 ms | **16.19 ms** | 16.17 ms | **0.983×** (11/11) | **1.003×** (4/11, +0.02 ms) |
| | `q4` | 16.16 ms | **15.86 ms** | 15.24 ms | **0.979×** (10/11) | 1.038× (2/11, was 1.066×) |
| | `first` | 93.50 ms | 94.98 ms | 73.22 ms | 1.019× (1/11) | 1.325× (0/11) |

### Official `bench/apps/bench.py` (`--reps 18 --iters 15 --mask 0xFFFF --imports all --verify-output`)

| App | Engine | `first` | `warm` | `wall` | `first/n` | `warm/n` | `wall/n` |
|---|---|---:|---:|---:|---:|---:|---:|
| **linkedom** | node | 7.42 ms | 1.50 ms | 323.8 ms | 1.00 | 1.00 | 1.00 |
| | **zipp** | 9.73 ms | **1.23 ms** | **295.0 ms** | 1.31 | **0.82** | **0.91** |
| **defuddle** | node | 86.02 ms | 23.88 ms | 780.9 ms | 1.00 | 1.00 | 1.00 |
| | **zipp** | 102.33 ms | **25.16 ms** | **784.9 ms** | 1.19 | 1.05 | **1.01** |
| **webforai** | node | 73.80 ms | 19.06 ms | 666.6 ms | 1.00 | 1.00 | 1.00 |
| | **zipp** | 95.19 ms | **19.93 ms** | **699.9 ms** | 1.29 | 1.05 | 1.05 |

### Subphase breakdown (quiet CPU, high priority, `74b36595` vs Node `v24.19.0`)

- **Defuddle**: `parseHTML` 0.92 vs 0.81 ms (+0.11 ms); **`parseAsync` 16.17 vs 16.81 ms (−0.64 ms faster than Node!)**; **`toMarkdown` 4.90 vs 2.64 ms (+2.26 ms — 100% of Defuddle's remaining gap!)**.
- **WebforAI**: **`parse` (`parse5`) 1.64 vs 0.81 ms (+0.83 ms)**; **`extract` 8.67 vs 9.31 ms (−0.64 ms faster!)**; **`toMdast` 2.11 vs 3.37 ms (−1.26 ms faster!)**; `exMdast` 0.26 vs 0.10 ms (+0.16 ms); **`toMd` 2.41 vs 1.93 ms (+0.48 ms, `p25` 2.03 ms)**.

**ZIPP has reached warm parity with Node.js across all three apps while burning 30–40% fewer CPU cycles.** The remaining opportunities to pull cleanly ahead of Node on `warm`, `q4`, and `first` are sharply localized below.

## Next experiments, in order

1. **Defuddle `toMarkdown` (4.90 ms vs Node 2.64 ms — +2.26 ms gap).**
   Isolated sub-steps on `74b36595` vs Node: `dominoCreateDoc` 2.05 vs 1.07 ms (+0.99 ms), `tdWalkElement` 2.09 vs 1.22 ms (+0.87 ms), `plainTdStr` 3.65 vs 1.68 ms (+1.97 ms), `fullToMd` 5.17 vs 2.98 ms (+2.20 ms).
   - **Expando property adds in `Node()` (`fn2042`) & Domino constructors (`<stub:mega_set>` = 1.7% of `fullToMd`, 1.6% of `dominoCreateDoc`)**: Turndown's `Node(node, options)` adds 4 new properties (`isBlock`, `isCode`, `isBlank`, `flankingWhitespace`) to every Domino DOM node across ~12 element shapes. Measure hit/miss rates of `jit_add_memo` in `emit_mega_set_prop_stub` ([proto_mem.rs](../../crates/zipp-vm/src/codegen/proto_mem.rs)) and check why `Op::SetPropAdd` falls back to `jit_set_prop_slow`.
   - **Domino `recursiveGetText` (`fn2344`, 1.2% of `fullToMd`, `0 inlined`)**: calls `node.childNodes` (`ContainerNode.prototype.childNodes` -> `this._ensureChildNodes(); return this._childNodes;`) twice per loop iteration and reads `node.nodeType`. Adding nested `c_proto_methods` for depth-0 getters (so `_ensureChildNodes` partially inlines inside `childNodes`) or hoisting `node.childNodes` across the loop would remove the call overhead.
   - **Turndown `collapseWhitespace` (`fn2032`)**: compiles with 17 inlines (`isPre`, `next`, `remove`, `isBlock`, `isVoid`, DOM getters), then deopts at `ip 10` (`isPre(element)`) and `ip 20` (`next(prev, element, isPre)`), evicting down to `0 inlined` (`85` region exits + `64` whole-fn exits in `fullToMd`). Diagnose why those two calls deopt.
   - **Domino HTML parser & GC (`12.1%` of `fullToMd`: `196` minors + `12` majors in 150 runs)**: top functions are `fn3117_in_body_mode` (3.0%), `fn2235__insertOrReplace` (1.9%), `fn2983_scanChars` (1.7%), `<stub:mega_prop_probe>` (1.9% in `fullToMd`), `Heap::free_slot_object` (1.2%), and `Heap::take_shell_and_slab_cell` (0.6%).
   - **`<stub:arr_search>` (1.1% of `fullToMd`)**: non-atom 2..8B ASCII needles (e.g. `"section"`, `"article"`) spill 4 callee-saved registers in `needle_str_non_atom` ([proto_mem.rs](../../crates/zipp-vm/src/codegen/proto_mem.rs)).

2. **WebforAI `parse5` (1.64 ms vs Node 0.81 ms — +0.83 ms gap) & `toMd` (+0.48 ms).**
   - `parse5` `PROF_PC` + `INTERPSTATS` hotspots: `fn184__runParsingLoop` (8.6%), `<stub:cross3_dyn>` (3.1%), `dispatch_body:3411` (`Instr::InitDataProp` in interpreter — **2.8%!**), `fn205__emitCurrentCharacterToken` (2.1%), `fn207__appendCharToCurrentCharacterToken` (1.9%, with **2,409 whole-fn exits at `ip 22`** -> `_createCharacterToken` `fn197` on pool miss in `d3-mut`), `fn362_insertText` (1.8%), `fn550__insertCharacters` (1.7%), and `fn77_h` stuck at `whole-fn` (1.0%).
   - GC accounts for **~15%** of `parse5` (`96` minors + `18` majors, `7.1M` swept slots, `2.8M` objects pooled/popped). Check whether inlined `AddStrPure(..., StrAddMode::Inline)` in [build.rs](../../crates/zipp-vm/src/codegen/opt/build.rs) (`!f.is_top`) can safely use `StrAddMode::Field` or reduce rope allocations, and identify which `parse5` function executes `InitDataProp` in the interpreter.

3. **Cold `first`-iteration latency (`+18.5%` to `+32.5%` vs Node) & LinkeDOM `q4` (0.84 vs 0.77 ms).**
   - Defuddle `first` increased from 94.5 ms (`714bf8a3`) to 102.0 ms (`74b36595`), largely from compiling larger Tier-O CFGs with inlined `IsProtoPoly` arms and nested getters. Profile `compile_opt` time per pass (`build`, `hoist`, `alloc`, `emit`) on Defuddle cold run to trim compile latency without hurting warm speed.
   - For LinkeDOM `q4` (0.84 vs 0.77 ms, `best1` 0.80 vs 0.63 ms), inspect `emit_new_class_stub`, Node constructor batched property writes, and `prepareMatch` / `parseSelector`.

## Changes to preserve and experiments to avoid repeating

- **`74b36595` (Waves 1–10)**:
  - **Polymorphic ES5 prototype inlining (`Op::IsProtoPoly` + `Op::LoadProtoSlot`)** in [codegen/mod.rs](../../crates/zipp-vm/src/codegen/mod.rs), [opt/build.rs](../../crates/zipp-vm/src/codegen/opt/build.rs), [opt/emit.rs](../../crates/zipp-vm/src/codegen/opt/emit.rs), [opt/hoist.rs](../../crates/zipp-vm/src/codegen/opt/hoist.rs), [vm/ic.rs](../../crates/zipp-vm/src/vm/ic.rs), and [vm/dispatch_cold.rs](../../crates/zipp-vm/src/vm/dispatch_cold.rs): inlines ES5 prototype getters, 1-hop 2/3-op forwarding getters (`nodeName -> tagName`), methods, and inherited data across arbitrary shapes/prototypes via top-4 inline checks + O(1) `shape_prop_memo` (`SHAPE_PROP_ES5_PROTO`) and `es5_proto_memo` fallbacks, plus nested depth-1 ES5 getter inlining and dominator GVN CSE.
  - **Preserve `if p.key_id != 0 { return None; }` in `shape_on_true_edge`** ([hoist.rs](../../crates/zipp-vm/src/codegen/opt/hoist.rs)): when O(1) `shape_prop_memo` fallback is active, the true arm of `IsProtoPoly` accepts shapes beyond `recv_shapes[0]`.
  - **Preserve 3-op forwarding getter pattern** (`[GetProp, Return] | [GetProp, Return, ReturnUndefined]`): JS functions compiled by `zipp-vm` end with an implicit `ReturnUndefined`.
  - **Preserve `es5_proto_memo_occupied`** ([vm/mod.rs](../../crates/zipp-vm/src/vm/mod.rs), [vm/helpers_misc.rs](../../crates/zipp-vm/src/vm/helpers_misc.rs), [vm/ic.rs](../../crates/zipp-vm/src/vm/ic.rs)): scanning full `es5_proto_memo` (4,096) + `shape_prop_memo` (16,384) per Tier-O compile cost ~9 ms of `first` latency on Defuddle. Keep sparse iteration and O(1) memo fallbacks instead.
  - **Deep ES5 prototype chains (`Walked::ChainDeepMiss`, `Walked::ChainDeepAcc`) & `guard_pure_getter`**: Domino elements have 5–7 prototype hops (`IC_MAX_HOPS = 4`). Keep `ChainDeepMiss`/`ChainDeepAcc` caching into `es5_proto_memo` and keep `PropSlow::InlineMega { allow_getter: false }` in `guard_pure_getter` (forcing `PropSlow::Deopt` causes 47+ deopt/eviction storms across Turndown/Defuddle rule filters).
  - **Zero-deopt 0-arg `Function.prototype.bind(thisArg)`** ([jit_calls.rs](../../crates/zipp-vm/src/vm/engine/jit_calls.rs)), **zero-FFI ES5 prototype `in` (`KSM_ES5_PROTO`)** ([proto_mem.rs](../../crates/zipp-vm/src/codegen/proto_mem.rs), [indexing_date.rs](../../crates/zipp-vm/src/vm/indexing_date.rs), [values.rs](../../crates/zipp-vm/src/vm/values.rs)), **pinned-length `StrictEqHSlow` and `StrictEqAtom` dst fast paths** ([emit.rs](../../crates/zipp-vm/src/codegen/opt/emit.rs)), and **Waves 1–9** ([inline_local.rs](../../crates/zipp-vm/src/lang/js/compile/inline_local.rs), global string-replace regex prefilter, frozen function export folding, inline `Op::IterToArray`, pooled `Object.create(null)`, loop-invariant `GetPropShape` LICM split, `Array` subclass/spread fast paths, typed-array/`for..of` hoisting, `Object.hasOwn` / `typeof` chains).
- **Experiments that regressed — do NOT repeat**:
  - **Blocking non-atoms from overwriting atoms in `packed_ascii_slots`** (`heap.rs:23987`): regressed `webforai.parse` by +0.68 ms (1.64 → 2.34 ms) and `defuddle.parseAsync` by +0.70 ms because `parse5` relies on `probe_packed_append` caching transient dynamic prefixes in `packed_ascii_slots`. Keep `StrictEqHSlow` / `StrictEqAtom` pinned-length checks instead.
  - **Raising `NURSERY_BUDGET_MAX` or disabling `nursery_marginal`**: A/B tested `ZIPP_NURSERY_YOUNG_BUDGET=65536`/`131072` and `ZIPP_NO_NURSERY_MARGINAL=1`. 131K hurt L1/L2 cache locality (`webforai` 16.18 → 21.11 ms median) and `no_marginal` regressed `defuddle` (22.58 → 23.87 ms). Keep the default adaptive controller.
- **Prior preserved baselines**:
  - `45d929c7` ([defer.rs](../../crates/zipp-vm/src/lang/js/compile/defer.rs), [capture.rs](../../crates/zipp-vm/src/capture.rs)): deferred private empty arrays and unwritten object parameter copies.
  - `714bf8a3`: D3 captured two-argument `Array.lastIndexOf` (`jit_d3_captured_last_index`).
  - `845ecfd4` and `af9e6da4`: guarded string-table reads, short string comparisons, and restartable non-tail field updates.
  - Discarded DOM prefetch & [selector reuse experiment](../../bench/apps/selector-reuse/README.md): keep separate from stock scores.

## Reproduce on Windows

Run PowerShell from the repository root with a clean benchmark environment.
Check for inherited `ZIPP_*` flags, especially `ZIPP_PLUGIN_DIR`. Keep the
lockfile, packages, workload, `Cargo.toml` release LTO settings, and import
order unchanged. Run `npm ci --prefix bench/apps` if dependencies are missing.

The saved Wave 10 baseline is `target/bench-results/round88/wave10/zipp.exe`
(with `plugins/zipp_plugin_node.dll`); Round 87's older baseline also remains
at `target/bench-results/round87/after/zipp.exe`. If local artifacts are
absent, rebuild the `74b36595` baseline from a clean checkout:

```powershell
$baseline = "target/bench-results/round88/wave10/zipp.exe"
if (-not (Test-Path -LiteralPath $baseline)) {
    git diff --quiet 74b36595 -- crates plugins Cargo.toml Cargo.lock
    if ($LASTEXITCODE) { throw "Build the baseline from a clean checkout of 74b36595" }
    cargo build --release -p zipp-cli -p zipp-plugin-node --target-dir target/baseline-74b36595
    if ($LASTEXITCODE) { throw "Baseline build failed" }
    $baseline = "target/baseline-74b36595/release/zipp.exe"
}
```

After editing a candidate, stage `zipp.exe` and `plugins/zipp_plugin_node.dll`
together in a fresh results directory and run paired comparisons:

```powershell
$out = "target/bench-results/round89"
New-Item -ItemType Directory -Path "$out/plugins" -Force | Out-Null
cargo build --release -p zipp-cli -p zipp-plugin-node
if ($LASTEXITCODE) { throw "Build failed" }
Copy-Item -Force target/release/zipp.exe "$out/zipp.exe"
Copy-Item -Force target/release/zipp_plugin_node.dll "$out/plugins/zipp_plugin_node.dll"
$candidate = "$out/zipp.exe"
foreach ($app in "defuddle", "webforai", "linkedom") {
    $iters = if ($app -eq "linkedom") { 100 } else { 64 }
    python bench/apps/bench.py --zipp "before=$baseline" --zipp "after=$candidate" `
        --verify-output --imports all --mask 0xFFFF --kinds $app `
        --reps 6 --iters $iters --json "$out/$app.json"
    if ($LASTEXITCODE) { throw "Benchmark failed for $app" }
}
```

Use 11–18 alternating reps on an idle host for confirmation runs. Watch for
stale DLLs in `plugins/` (the loader checks `<exe_dir>/plugins/` before
`<exe_dir>/`).

## Profiling and correctness

Note that `[profile.profiling]` in `Cargo.toml` inherits `lto = "fat"` and
`codegen-units = 1` (~6 min build). For fast profiling iterations (~3 min)
with full PDB symbols (usable with `llvm-symbolizer.exe`), override LTO/CGU on
the command line without touching `Cargo.toml`:

```powershell
cargo build --profile profiling --config 'profile.profiling.lto=false' --config 'profile.profiling.codegen-units=16' --target-dir target/prof-fast -p zipp-cli
```

In `profiling`/`release` builds (`is_prod_runtime_env` in `crates/zipp-vm/src/lib.rs`),
`ZIPP_JITLOG=1`, `ZIPP_PROF_PC=1`, `ZIPP_GCSTATS=1`, `ZIPP_INTERPSTATS=1`, and
`ZIPP_ICSTATS=1` all work; `ZIPP_OPT_IR` and `ZIPP_OPT_REJECT` require debug
builds (`cargo test` / `--features zipp-cli/dev-switches`). Always collect
profiles separately from timing runs, and always use unmodified `--release`
(fat LTO) for final timings.

Required test & feature matrix before committing:

```powershell
$env:RUST_MIN_STACK = '16777216'
cargo test -p zipp-vm --test wave34_fast_paths
$env:ZIPP_OPT_DEOPT_EVERY = '7'; cargo test -p zipp-vm --test wave34_fast_paths; Remove-Item Env:ZIPP_OPT_DEOPT_EVERY
$env:ZIPP_GC_STRESS = '1'; cargo test -p zipp-vm --test wave34_fast_paths; Remove-Item Env:ZIPP_GC_STRESS
$env:ZIPP_NO_NURSERY = '1'; cargo test -p zipp-vm --test wave34_fast_paths; Remove-Item Env:ZIPP_NO_NURSERY
cargo test -p zipp-vm --test inline_local_helper --test array_callback_lane --test atom_table_and_append --test copy_boxed_params --test d3_last_index --test defer_empty_array --test defer_local_closure --test object_param_captures
cargo test -p zipp-vm --lib
cargo test -p zipp-lang-python -p zipp-lang-php -p zipp-lang-rust
cargo check --workspace
cargo check -p zipp-vm --no-default-features
cargo check -p zipp-vm --no-default-features --features safe-sandbox
```

`74b36595` passed all 753 `zipp-vm` unit tests, all 14 `wave34_fast_paths`
tests across all 4 stress modes, all 8 other JIT integration suites, all
Python/PHP/Rust plugin tests, all 3 feature configurations with 0 warnings, and
18-rep `--verify-output` across all three apps.

## Local evidence

`target/bench-results/round88/` (ignored by Git) holds staged fat-LTO binaries
from intermediate waves (`wave4`–`wave7`, `wave89`) and the final baseline
(`wave10/zipp.exe` + `wave10/plugins/zipp_plugin_node.dll`). Round 87 artifacts
remain in `target/bench-results/round87/`.
