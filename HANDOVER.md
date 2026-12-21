# ZIPP performance handover

**Start with Defuddle’s selector preparation.** The goal is warm-call parity with
Node.js on the unmodified [application suite](bench/apps/README.md). WebforAI
and LinkeDOM are the other two targets. Keep Python, PHP and Rust in the
regression checks when changing shared VM code.

The latest measured code is `714bf8a3` on `dev`. The work is committed locally.
Use that revision as the next baseline. Round 87 compared it with `af9e6da4`.
The CLI still reports version 0.0.50, so use commit IDs and binary hashes to
identify the builds.

## What the last measurements showed

Windows x64, Rust 1.92.0 MSVC, ordinary Cargo release, Node.js 24.19.0.
Each app ran in 30 balanced blocks with Node and both ZIPP builds. Negative
changes mean less elapsed time. Intervals are 95% whole-block bootstrap estimates.

| Warm workload | New ZIPP vs previous ZIPP | New ZIPP vs Node |
|---|---:|---:|
| Defuddle | −3.9% [−6.8%, +8.2%] | +33.3% [+28.1%, +38.3%] |
| WebforAI | +1.2% [−6.9%, +4.6%] | +38.2% [+19.6%, +44.8%] |
| LinkeDOM | −2.9% [−10.1%, +5.6%] | +2.2% [−4.7%, +16.7%] |

**No app showed a conclusive warm speedup over the previous build.** LinkeDOM
finished the whole process 21.8% sooner than Node, but its warm interval is too
wide to establish parity. The first 18 blocks overlapped diagnostics on other
cores. The last 12 ran separately. WebforAI changed direction between runs.
Even the previous Defuddle binary went from 34 to 51 ms. Re-run the baseline
alongside every candidate and avoid comparing percentages from different days.

These percentages use the median of the time ratios within each block. For
each process take the median of its warm calls, then divide by the reference
process median in the same block. The runner's printed ratio divides the two
overall medians and can differ. Save the JSON for paired analysis.

## Next experiments, in order

1. **Defuddle and selector compilation.** LinkeDOM `prepareMatch` took 75%
   longer than Node. Repeated full-document queries took only 34–39% of Node's
   time. Separate short queries from long walks. Profile `parseSelector`,
   `finalizeSubselector`, `compileToken` and `querySelectorAll` by name. Count
   allocations per preparation and attribute writes in `emit_mega_set_prop_stub`
   in [proto_mem.rs](crates/zipp-vm/src/codegen/proto_mem.rs). Test whether
   fewer temporary captures or fewer slow property writes improve the full app.
2. **WebforAI.** Sample `coll_lookup`, `_runParsingLoop` and `metrics` separately.
   Break down lookup hits and fallbacks by key type in `emit_coll_lookup_stub`,
   [jit_coll_lookup_direct](crates/zipp-vm/src/vm/helpers_misc.rs) and
   [coll_lookup_proven_fast](crates/zipp-vm/src/vm/collections.rs). Check receiver
   identity, overridden methods and collection mutations on any new fast path.
3. **parse5 and DOM construction.** Replay the original 5,264 tokens and the
   varied-text tape. Tree construction still took about 4.5–4.8× Node's time.
   Separate element creation, stack maintenance and text insertion. For
   LinkeDOM inspect the Node constructor's batched property writes and
   `emit_new_class_stub`. Confirm gains in WebforAI or LinkeDOM before drawing
   conclusions from a helper benchmark.

## Changes to preserve and experiments to avoid repeating

- `45d929c7` delays allocation of eligible private empty arrays in
  [defer.rs](crates/zipp-vm/src/lang/js/compile/defer.rs). Before the first
  observable use the length is zero. Once materialized, preserve identity
  across callbacks, loop backedges and deoptimization. The change saved about
  4,023 arrays per 4,031 selector requests and 11.8% of the counted array
  allocations in Defuddle. [object_param_copies](crates/zipp-vm/src/capture.rs)
  also avoids a shared cell for unwritten flat object parameters. Closure
  counts barely moved. Keep getter order, default initializers, writes and
  direct eval covered.
- `714bf8a3` keeps an optimized direct call (D3) for captured two-argument
  `Array.lastIndexOf` in [emit.rs](crates/zipp-vm/src/codegen/opt/emit.rs) and
  `jit_d3_captured_last_index`. All 966 observed searches hit the starting
  index. Guard the actual intrinsic and live element and fall back before any
  coercion or getter. Formatting reconstruction took 45.8% less time in
  isolation. Full tree replay improvements were inconclusive.
- `845ecfd4` and `af9e6da4` retained guarded string-table reads and short
  string comparisons. Inlining a field append before a later guard lost the
  restartable call path. A bailout must never execute the write twice.
- The discarded DOM prefetch slowed single-document traversal by 5–7%.
  The [selector reuse experiment](bench/apps/selector-reuse/README.md) uses a
  private copy of LinkeDOM. Keep it separate from stock scores. Generic caching
  can expose stale context, DOM mutations, function identity and observable
  getters or RegExp state.

## Reproduce on Windows

Run PowerShell from the repository root with a clean benchmark environment.
Check for inherited `ZIPP_*` flags, especially `ZIPP_PLUGIN_DIR`. The runner
disables the code cache. Keep the lockfile, packages, workload and import
order unchanged. Run `npm ci --prefix bench/apps` if dependencies are missing.

The saved baseline is `target/bench-results/round87/after/zipp.exe` with its
`plugins` directory. **Round 87's `before` is the older build.** If local
artifacts are absent, run this first block before making changes, with the
runtime sources at `714bf8a3`. Keep the executable and Node plugin together.

```powershell
$baseline = "target/bench-results/round87/after/zipp.exe"
if (-not (Test-Path -LiteralPath $baseline)) {
    git diff --quiet 714bf8a3 -- crates plugins Cargo.toml Cargo.lock
    if ($LASTEXITCODE) { throw "Build the baseline from a clean checkout of 714bf8a3" }
    cargo build --release -p zipp-cli -p zipp-plugin-node --target-dir target/baseline-714bf8a3
    if ($LASTEXITCODE) { throw "Baseline build failed" }
    $baseline = "target/baseline-714bf8a3/release/zipp.exe"
}
```

After editing the candidate, run the following in the same shell. Choose a
fresh results directory for each experiment.

```powershell
$out = "target/bench-results/round88"
New-Item -ItemType Directory -Path $out -Force | Out-Null
cargo build --release -p zipp-cli -p zipp-plugin-node --target-dir "$out/cargo"
if ($LASTEXITCODE) { throw "Build failed" }
$candidate = "$out/cargo/release/zipp.exe"
node --version
& $baseline --version
& $candidate --version
foreach ($app in "defuddle", "webforai", "linkedom") {
    $iters = if ($app -eq "linkedom") { 100 } else { 64 }
    python bench/apps/bench.py --zipp "before=$baseline" --zipp "after=$candidate" `
        --verify-output --imports all --mask 0xFFFF --kinds $app `
        --reps 6 --iters $iters --json "$out/$app.json"
    if ($LASTEXITCODE) { throw "Benchmark failed for $app" }
}
```

Six blocks cover all six engine orders once. For a confirmation run increase
to 18 or 30 and keep other builds and diagnostics idle. Use `--mask 0` to
inherit affinity on a different topology. The runner checks executable hashes.
Compare the Node DLL hashes separately. The loader checks `plugins/` before
the executable directory, so watch for stale copies.

## Profiling and correctness

For same-binary experiments, `--zipp-env` reuses the first `--zipp` executable.

```powershell
cargo build --profile profiling -p zipp-cli -p zipp-plugin-node --features zipp-cli/dev-switches
if ($LASTEXITCODE) { throw "Profiling build failed" }
python bench/apps/bench.py --zipp on=target/profiling/zipp.exe `
    --zipp-env off:ZIPP_NO_DEFER_EMPTY_ARRAY=1 --kinds defuddle --verify-output --reps 6 --iters 64
```

The other switches are
`ZIPP_NO_OBJECT_PARAM_COPIES` and `ZIPP_NO_D3_LAST_INDEX`. Production releases
compile out internal switches. Use ordinary releases for final timings.
Collect `ZIPP_PROF_PC=1` and `ZIPP_GCSTATS=1` separately from timing runs.
GC statistics change allocation paths. Function IDs can change between builds.

```powershell
cargo test -p zipp-vm --test defer_empty_array --test object_param_captures --test d3_last_index
cargo test -p zipp-vm --test defer_local_closure --test atom_table_and_append --test copy_boxed_params
cargo check -p zipp-vm --no-default-features
cargo check -p zipp-vm --no-default-features --features safe-sandbox
```

Round 87 passed 113 selected integration tests and 20 selected unit tests.
The release matched Node on 14,233 broader cases, 6,530 selector cases and
the three complete application outputs. Recheck forced deoptimization, GC
stress and the nursery-disabled path when changing allocation or D3 behavior.

## Local evidence

`target/bench-results/round87/` is ignored by Git. Start with `summary.md`
and `results.json`. The directory also contains `combined-*.json`,
`allocation-results.json`, `profile-*.txt`, the `selector/trial/`, `dom/` and
`tree/` reports, and `zipp-windows-x64.zip`. The developer trial includes
the rejected prefetch. The packaged release excludes it. Some local scripts
depend on earlier rounds and fixed hashes. Use a new output directory and the
tracked [runner](bench/apps/bench.py) for a fresh comparison.
