# ZIPP benchmark guide

## Published v0.0.57 binaries

The [v0.0.57 comparison](comparison/0.0.57.md) covers the published Windows
downloads of v0.0.57 and v0.0.56, measured on 29 December 2026. Explore the [interactive charts](https://www.zipp.org/#benchmarks)
or inspect the [runtime captures](homepage/README.md), [web applications](comparison/0.0.57-apps.json),
[Rust programs](rust/README.md) and [WebAssembly sizes](comparison/0.0.57.md#webassembly-downloads).
The [release notes](../docs/releases/0.0.57.md#faster-javascript) show the calls
that this release makes faster.

## Published v0.0.56 binaries

The [v0.0.56 comparison](comparison/0.0.56.md) covers the published Windows
downloads of v0.0.56 and v0.0.55, with [web applications](comparison/0.0.56-apps.json)
and [WebAssembly sizes](comparison/0.0.56.md#webassembly-downloads).
The [release notes](../docs/releases/0.0.56.md#performance) show the loops that
this release makes faster.

## Published v0.0.55 binaries

The [v0.0.55 comparison](comparison/0.0.55.md) covers the published Windows
downloads of v0.0.55 and v0.0.54, with [web applications](comparison/0.0.55-apps.json)
and [WebAssembly sizes](comparison/0.0.55.md#webassembly-downloads).
The [release notes](../docs/releases/0.0.55.md#performance) also compare both
releases on Linux ARM64.

## Published v0.0.54 binaries

The [v0.0.54 comparison](comparison/0.0.54.md) covers the published Windows
downloads of v0.0.54 and v0.0.53, with [web applications](comparison/0.0.54-apps.json)
and [WebAssembly sizes](comparison/0.0.54.md#webassembly-downloads).
The [release notes](../docs/releases/0.0.54.md#performance) also compare both
releases on Linux ARM64.

## Published v0.0.53 binaries

The [v0.0.53 comparison](comparison/0.0.53.md) covers the published Windows
downloads of v0.0.53 and v0.0.52, with [web applications](comparison/0.0.53-apps.json)
and [WebAssembly sizes](comparison/0.0.53.md#webassembly-downloads).
The [release notes](../docs/releases/0.0.53.md#performance) also compare both
releases on Linux ARM64.

## Published v0.0.52 binaries

The [23 December comparison](comparison/0.0.52.md) covers the published Windows
downloads of v0.0.52 and v0.0.51, with [web applications](comparison/0.0.52-apps.json)
and [WebAssembly sizes](comparison/0.0.52.md#webassembly-downloads).
The [release notes](../docs/releases/0.0.52.md#performance) also compare the
JavaScript JIT on and off on Linux ARM64.

## Published v0.0.51 binaries

The [22 December comparison](comparison/0.0.51.md) uses the Windows
downloads and matching plugins from v0.0.50 and v0.0.51. Both releases
use the same application versions, including WebforAI 5.3.0.

[Application timings](comparison/0.0.51.md#web-applications) ·
[Runtime comparisons](comparison/0.0.51.md#javascript-runtimes) ·
[558 cases](comparison/0.0.51.csv) ·
[Peak memory](comparison/0.0.51-rss.json) ·
[Wasm sizes](comparison/0.0.51.md#webassembly-downloads)

## Published v0.0.50 binaries

The [release report](comparison/0.0.50.md) compares v0.0.50 and v0.0.49
on Windows x86-64 on 15 December 2026. It includes [558 paired comparisons](comparison/0.0.50.csv),
[six peak-memory tests](comparison/0.0.50-rss.json) and eight Wasm file sizes.
The [runtime charts](homepage/README.md) cover JavaScript, PHP, Python and
startup. The [Rust suite](rust/README.md) compares both plugins with optimized
native Rust on identical programs.

### Application timings

Median milliseconds per warm call, with 100 warm calls in each of six
processes per app and engine. Lower times are better.

| Application | v0.0.49 | v0.0.50 | Node.js 24.19.0 | Time vs v0.0.49 | Time vs Node.js |
| --- | ---: | ---: | ---: | ---: | ---: |
| LinkeDOM | 1.410 | 1.391 | 1.215 | −1.36% | +14.44% |
| Defuddle | 39.533 | 38.105 | 29.500 | −3.61% | +29.17% |
| WebforAI | 64.492 | 57.394 | 41.670 | −11.00% | +37.73% |

Node led all three warm calls. ZIPP finished the complete LinkeDOM run
in 498 ms versus 629 ms for Node. The [app suite](apps/README.md)
explains first calls, warm calls and launch-to-exit timing.
[All 54 observations](comparison/0.0.50-apps.json) and the
[previous release report](comparison/0.0.49.md) are available separately.

The release comparisons use the binaries users download. The canonical
four-engine PGO series has separate build and sampling rules below.
Keep development runs in `target/bench-results/` until reviewed.

## Quick start

Build the release CLI, create an ignored result directory, inspect the frozen
normal inputs, and list the hostile cases:

```powershell
cargo build --release -p zipp-cli
New-Item -ItemType Directory -Force target\bench-results | Out-Null
Get-ChildItem bench\real\*.js | Select-Object -ExpandProperty Name
python tools\bench_hostile.py --list
```

Run the retained suite against the installed engines:

```powershell
python tools\bench.py `
  --zipp target\release\zipp.exe `
  --engines node,bun,deno,zipp `
  --reps 15 `
  --bootstrap-samples 10000 `
  --json target\bench-results\real13.json
```

Run the full hostile corpus separately:

```powershell
python tools\bench_hostile.py `
  --zipp target\release\zipp.exe `
  --reps 15 `
  --bootstrap-samples 10000 `
  --json target\bench-results\hostile17.json
```

The runners reject dirty or non-HEAD Zipp binaries by default. Development
overrides such as `--allow-dirty-engine` preserve the reason in the artifact and
force `publishable:false`.

## Suite map

| Suite | Size | Purpose | Owner |
|---|---:|---|---|
| `bench/real` | 13 | Frozen cross-engine series: 10 retained headline rows plus 3 architecture diagnostics. | `tools/bench.py` |
| `bench/hostile` | 17 manifest cases / 22 code inputs | Generalisation stress: closures, shape churn, mixed locals, GC survival, async lifetimes, applications, modules, and vendored npm source. | `tools/bench_hostile.py` |
| `bench/apps` | 3 npm packages | Applications as published (linkedom, defuddle, webforai): first run, warm iteration and whole-process time against Node. The suite to read for application speed; see its [README](apps/README.md). | `bench/apps/bench.py` |
| Peak RSS | 6 generated shapes | Fresh-process retained-object memory A/B; no checked-in JS fixture. | `tools/bench_peak_rss.py` |
| `bench/scope` | 14 research fixtures | Dated scope/lowering investigations; useful for diagnosis, not a public score. | `bench/scope/run.py`, `sweep.py` |
| `bench/pgo-training` | 7 | Deterministic mechanism coverage used only to train PGO. These are never scored. | `tools/pgo.sh` |
| Root and `bench/long` micros | legacy | Small mechanism probes retained for regression research and PGO anti-leakage holdout coverage. | legacy shell runners |

The exact retained 10/3 split and hostile manifest membership are pinned by
benchmark-integrity tests. Changing either starts a new publication series.

A frozen source's own comments are corrected here rather than in the file,
since every capture records its SHA-256. `bench/real/property-ic-shapes.js`
says `diffShapes(n)` builds `n` distinct shapes, but it adds `i % 12` filler
properties before the one it reads, so it builds `min(n, 12)` key layouts: its
`read/diff/16` and `read/diff/1024` phases are 16 and 1,024 receivers over 12
layouts, not 1,024 layouts.

## Focused development A/Bs

Compare two binaries on one or more retained rows with exact counterbalancing:

```powershell
python tools\bench.py `
  --ab target\bench-binaries\old.exe target\bench-binaries\new.exe `
  --ab-env - - `
  --benches json-large,markdown-render `
  --reps 16 `
  --seed 0x5a172026 `
  --json target\bench-results\json-markdown-ab.json `
  --allow-nonhead-engine
```

Use a filtered hostile run to inspect one family or case:

```powershell
python tools\bench_hostile.py --families object-shape --reps 16
python tools\bench_hostile.py --categories modules,npm --reps 16
python tools\bench_hostile.py --features closures --reps 16
python tools\bench_hostile.py --cases npm-nanoid,reactish-reconcile --reps 16
```

Filtered runs are diagnostic by design. For an optimization expected below
10%, start with at least 16 balanced pairs; use 32 or an independent rerun when
the decision is marginal or layout-sensitive. Do not run unrelated CPU-heavy
work at the same time.

## Reading a report

- **Cold time** includes process launch and is the public headline.
- **Adjusted time** subtracts the paired empty-program launch. It is a sustained
  work diagnostic, not the publication gate; very short rows can produce an
  unavailable or unstable adjusted ratio.
- A ratio below `1.0×` means the numerator engine or new binary was faster.
- The percentile-bootstrap interval is descriptive. A narrow interval wholly
  below `1.0` is stronger directional evidence than a point estimate alone.
- Exact sign tests count strict paired wins and provide the inferential public
  all-row gate. The full cross-engine table uses a Bonferroni family-wise
  threshold.
- `ALL_CORRECT=1` means stdout bytes matched exactly. There is no output
  normalization.

Hostile reports provide both an ordinary row geomean and a category-balanced
geomean. The latter gives each manifest category equal weight so a category
with several cases cannot dominate the summary.

## Publication rules

A canonical public capture must, at minimum:

1. use the complete Node/Bun/Deno/Zipp engine order with Node as the baseline;
2. use the complete frozen suite or complete canonical hostile manifest;
3. use at least 15 repetitions and 10,000 bootstrap samples;
4. use a clean, HEAD-matching, provenance-stamped PGO Zipp binary;
5. preserve exact engine, source, input, harness, environment, and process
   health metadata before and after measurement;
6. report exact output on every observation; and
7. remain independently reviewable before its claims reach the root README.

The benchmark runners stage reviewed inputs into private read-only trees and
fail closed on drift. A diagnostic override can permit measurement; it can
never turn a noncanonical run into publishable evidence.

The most recent canonical four-engine PGO captures measured **v0.0.40** on
24 November 2026. Their findings apply to that build.

- [`real13_0cd3eab8_pgo_2026-11-24.json`](real13_0cd3eab8_pgo_2026-11-24.json)
- [`hostile/head_clean_0cd3eab8_pgo_2026-11-24.json`](hostile/head_clean_0cd3eab8_pgo_2026-11-24.json)

The prior 0.0.31 canonical pair (`fcfb1934`, 29 October 2026) stays here as an earlier series point:
- [`real13_fcfb1934_pgo_2026-10-29.json`](real13_fcfb1934_pgo_2026-10-29.json)
- [`hostile/head_clean_fcfb1934_pgo_2026-10-29.json`](hostile/head_clean_fcfb1934_pgo_2026-10-29.json)

Both report `publishable:true`, `ALL_CORRECT=1`, the complete four-engine order,
15 repetitions, 10,000 bootstrap samples, and empty failure and drift lists.
The previous canonical pair, `84012a2d` (2026-10-21, the 0.0.28 engine), stays here as a
prior series point:
[`real13_84012a2d_pgo_2026-10-21.json`](real13_84012a2d_pgo_2026-10-21.json)
and [`hostile/head_clean_84012a2d_pgo_2026-10-21.json`](hostile/head_clean_84012a2d_pgo_2026-10-21.json),
and so do the two before it, `f1739644` (2026-10-18, the 0.0.26 engine):
[`real13_f1739644_pgo_2026-10-18.json`](real13_f1739644_pgo_2026-10-18.json)
and [`hostile/head_clean_f1739644_pgo_2026-10-18.json`](hostile/head_clean_f1739644_pgo_2026-10-18.json),
and `fa8e3b86` (2026-10-15):
[`real13_fa8e3b86_pgo_2026-10-15.json`](real13_fa8e3b86_pgo_2026-10-15.json)
and [`hostile/head_clean_fa8e3b86_pgo_2026-10-15.json`](hostile/head_clean_fa8e3b86_pgo_2026-10-15.json).
The ones before those (`8229b3fc`, `c28781cf`, `b65aa353`, all
2026-09-02; `21288c1`, 2026-08-30; the publishable `14770703` pair of
2026-09-11, recorded without a headline claim) and every earlier routine
capture are condensed into [`history/`](history/README.md): one CSV row per
capture with its geomean, interval and per-row ratios. Git history keeps the
original files.

The interpreter-versus-interpreter tables come from
[`comparison/interp_real13_0cd3eab8_2026-11-24.json`](comparison/interp_real13_0cd3eab8_2026-11-24.json)
and [`comparison/interp_hostile17_fcfb1934_2026-10-29.json`](comparison/interp_hostile17_fcfb1934_2026-10-29.json),
diagnostic `run_native.py` runs of the same PGO binary with no native code
(`ZIPP_NOJIT=1 ZIPP_NO_RX_JIT=1`) against interpreters and JIT-off engine modes (see
[`comparison/README.md`](comparison/README.md)); the release build as downloaded
is measured in [`comparison/release_real13_fcfb1934_2026-10-29.json`](comparison/release_real13_fcfb1934_2026-10-29.json).
The Python frontend's runs against CPython are in [`python/`](python/README.md).

### Explicit all-30 view

The normal and hostile suites keep separate ownership and publication gates.
When one project-wide number is useful, the documented equal-row point is:

```text
G30 = exp((13 × ln(G13) + 17 × ln(G17)) / 30)
```

For the `fcfb1934` artifacts it is **0.629× Node**, **0.483× Bun** and
**0.422× Deno** (point estimates; no interval was computed for them). The
`84012a2d` pair gave 0.652× Node, 0.496× Bun and 0.434× Deno, the
`f1739644` pair 0.634× Node, 0.503× Bun and 0.438× Deno (point estimates), the
`fa8e3b86` pair 0.703× Node [0.700, 0.707], 0.548× Bun [0.544, 0.551] and
0.473× Deno [0.470, 0.477], and the `8229b3fc` pair 0.728× Node
[0.723, 0.730], 0.594× Bun [0.591, 0.598] and 0.460× Deno [0.458, 0.464], and
the earlier `c28781cf` pair 0.728776× Node, 0.602213× Bun and 0.469238× Deno.

Each bootstrap replicate draws one shared repetition-index multiset for all 13
normal rows and an independent shared multiset for all 17 hostile rows, then
recomputes every row median and the equal-row geomean. This preserves pairing
inside each capture without inventing pairing between two separately scheduled
suites. These intervals are descriptive, not hypothesis tests, and do not model
machine-to-machine variability.

The calculation uses 10,000 replicates and the harness's deterministic
`derived_seed(0x5a172026, "all-30", "cold", competitor)` convention. The
resulting seeds are 6046835812270333583 for Node, 3287513117674852669 for Bun,
and 12378474950957855952 for Deno, so an independent replay can reproduce the
reported percentiles exactly.

## PGO boundary

Build the measured Windows PGO executable from an x64 Visual Studio Developer
PowerShell using native Git Bash:

```powershell
& 'C:\Program Files\Git\bin\bash.exe' tools/pgo.sh
```

The seven training programs are self-contained, bounded, deterministic, and
structurally checked against every scored input. Every tracked JavaScript or
module benchmark outside `bench/pgo-training` enters the publication holdout,
including legacy and research fixtures. Adding, deleting, or moving a tracked
benchmark source therefore changes the PGO recipe and must be intentional.
See [`pgo-training/README.md`](pgo-training/README.md) for the full anti-leakage
contract.

## Adding or removing a workload

Before adding a workload:

- state the question it answers and why an existing case cannot answer it;
- make it deterministic, host-free, bounded, and self-checking;
- avoid wall time, network, ambient randomness, and machine-specific output;
- list every module and non-code dependency explicitly in the hostile manifest;
- verify identical output on Node and Zipp; and
- update the suite-membership integrity tests.

Before removing one, prove it is unselected, unreferenced, superseded, or
duplicated. Remember that deletion changes the PGO holdout recipe even when no
runner selects the file. Preserve useful historical measurements in
[`docs/archive`](../docs/archive/README.md), but do not retain generated routine
results in the tracked tree.

## Artifact policy

| Artifact | Location | Tracked? |
|---|---|---|
| Routine A/B or filtered diagnostic | `target/bench-results/*.json` | No |
| Temporary frozen executable | `target/bench-binaries/` | No |
| Reviewed canonical capture | `bench/*.json` or `bench/hostile/*.json` | Yes, deliberately promoted; the current one only |
| Reviewed release comparisons | `bench/comparison/<version>.md` and its linked data | Yes |
| Superseded capture | One row of `bench/history/*.csv` | Yes, condensed |
| Manifest, input, provenance, or license | Beside its suite | Yes |
| Historical narrative | `docs/archive/` | Yes |

Do not commit terminal transcripts such as `results.txt`, duplicate fixture
copies, or nonpublishable exploratory captures that no document references.
The full experiment ledger records the conclusion and kill reason without
requiring every raw scratch artifact to live forever.

## Security boundary

Benchmark inputs are reviewed, trusted programs. The runners are measurement
tools, not sandboxes, and must not execute an unreviewed third-party corpus.
For hostile input, follow [`SECURITY.md`](../SECURITY.md) and use the dedicated
WASM/Worker or hardened native execution profile plus any required OS boundary.

## Integrity tests

The CI benchmark job checks manifests, staging, provenance, PGO separation, and
harness behavior; it does not use noisy shared runners to publish timed scores.
Run the local integrity suite after changing a harness, manifest, or workload:

```powershell
python -m unittest tools.test_bench
```

See [`docs/PERF_ROADMAP.md`](../docs/PERF_ROADMAP.md) for current optimization targets and
the [historical ledger](../docs/archive/README.md) for prior experiments.
