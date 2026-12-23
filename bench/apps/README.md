# Application benchmark

Three npm packages, used exactly as published, each doing the job it was
written for on one 22 KB article page. This is the suite to read for "how
fast does ZIPP run an application": the rows in `bench/real` and
`bench/hostile` are single programs of a few dozen functions, and an engine
can be ahead on every one of them and several times behind here.

| Workload | Package | What one iteration does |
|---|---|---|
| `linkedom` | linkedom 0.18.15 | parses the page into a DOM, then runs two selector queries |
| `defuddle` | defuddle 0.19.6 (over linkedom) | finds the article in the page and writes it as Markdown |
| `webforai` | webforai 5.3.0 | converts the page to Markdown through its own parser |

The separate [selector reuse experiment](selector-reuse/README.md) compares
parsed selectors and compiled predicates in isolated copies of LinkeDOM.
It is opt-in and excluded from the published application benchmark.

## Windows release comparison

The [v0.0.51 report](../comparison/0.0.51.md#web-applications) compares
both released CLIs and Node.js on WebforAI 5.3.0, Defuddle 0.19.6 and
LinkeDOM 0.18.15. The [108 observations](../comparison/0.0.51-apps.json)
cover 12 fresh processes per app and engine, each with one first call
and 100 warm calls.

Since 23 December 2026 the lockfile overrides `domutils` to 4.1.2, which
fixes six security advisories. LinkeDOM's selectors use that package, so
these results and newer ones ran slightly different code.

### Earlier results

The v0.0.50 comparison used WebforAI 5.1.0. Version 5.3.0 removes the
parse5 dependency and changes the workload. Run both engines with the same
lockfile when measuring an upgrade.

On 15 December 2026, v0.0.50 reduced warm-call time from v0.0.49 by
1.36% for LinkeDOM, 3.61% for Defuddle and 11.00% for WebforAI.
All three whole processes also finished sooner. LinkeDOM’s first call
took 3.32% longer. Node.js 24.19.0 won all three first and warm calls.
ZIPP finished the full LinkeDOM process in 498 ms versus Node’s 629 ms.

The [release report](../comparison/0.0.50.md) and [54 observations](../comparison/0.0.50-apps.json)
cover six fresh processes per app and engine, each with 100 warm calls after
the first. Full outputs matched Node in a separate check. The shared desktop
had variable load. Compare timings within this capture.

## Running it

```sh
cd bench/apps
npm ci                      # the three packages, at the versions the lockfile pins
cd ../..
python bench/apps/bench.py --zipp target/release/zipp.exe
```

`run.mjs` loads all three packages, as in earlier measurements. It runs
the selected workload once cold and 15 times warm, checks that each warm
result equals the cold result, and prints one JSON line. `bench.py` starts
a fresh process for each observation, interleaves Node and the ZIPP builds
over seven repetitions, and reports medians and ratios to Node. Compare
two builds with `--zipp old=a.exe --zipp new=b.exe`, or one build under a
switch with `--zipp-env nojit:ZIPP_NOJIT=1`.

For Node and two builds, six repetitions cover all six engine orders.
With one build, Node and ZIPP alternate which runs first.

Use `--json results.json` to keep the individual timings and the SHA-256
of each executable. The runner checks the hashes again after the last
observation so rebuilding a binary during a run is detectable.

Use `--verify-output` to compare each engine's complete result with Node's
in a separate process before timing each application. These runs are
excluded from first, warm and wall time.

`--imports app` selects a dedicated entry point that statically imports
only the packages used by the selected workload. This measures the
process startup cost of running the application on its own. Both import
modes use the same article, workload and timer. Compare wall times within
the same import mode and iteration count. For a longer warm run, use
`--iters 100` or `--iters 500`. For example:

```sh
python bench/apps/bench.py --zipp target/release/zipp.exe --imports app --verify-output --iters 100
```

### Four-way interpreter vs. JIT mode (`--four-way` / `--node-jitless`)

To separate interpreter efficiency from JIT acceleration, pass `--four-way` (or `--node-jitless` to add `node --jitless` alongside any custom `--zipp` set). `--four-way` interleaves four configurations — `node`, `node --jitless`, `zipp`, and `zipp` with `ZIPP_NOJIT=1` (which disables every native compilation tier, including the regex JIT) — and prints the decomposition ratios $R_I = T_{\text{zipp-nojit}} / T_{\text{node-jitless}}$, $S_J = T_{\text{zipp-nojit}} / T_{\text{zipp}}$, $R_F = T_{\text{zipp}} / T_{\text{node}}$, and $S_{\text{V8}} = T_{\text{node-jitless}} / T_{\text{node}}$ (also saved under `"four_way_ratios"` when `--json` is passed):

```sh
python bench/apps/bench.py --zipp target/release/zipp.exe --four-way --iters 30 --reps 3 --verify-output --json four-way.json
```

On commit `f883f8a` (`release` `-O3` PGSO, `12.30 MB`, Node.js `v24.19.0`, Ryzen 9 9950X3D, Windows, `--iters 30 --reps 3 --verify-output`, 100% Node-identical output), warm median times and ratios are:

| App | `node` | `node --jitless` | `zipp` (JIT) | `ZIPP_NOJIT=1` | $R_I$ (warm / wall) | $S_J$ (warm) | $R_F$ (warm / wall) |
|---|---:|---:|---:|---:|---:|---:|---:|
| `linkedom` | 1.05 ms | 4.78 ms | 1.94 ms | 6.31 ms | `1.32x` / **`0.98x`** | `3.25x` | `1.84x` / **`1.07x`** |
| `defuddle` | 21.24 ms | 94.96 ms | 41.74 ms | 132.07 ms | `1.39x` / `1.34x` | `3.16x` | `1.97x` / `1.67x` |
| `webforai` | 14.99 ms | 166.14 ms | 35.14 ms | 83.67 ms | **`0.50x`** / **`0.50x`** | `2.38x` | `2.34x` / `1.86x` |
| **3-app geomean** | — | — | — | — | **`0.97x`** / **`0.87x`** | `2.90x` | `2.04x` / `1.49x` |

Each row reports three measurements.

- **first** measures the first workload invocation after module loading.
- **warm** takes the median warm invocation in each process, then the
  median across processes.
- **wall** measures the whole process from launch to exit, including
  imports, one cold invocation and the selected number of warm invocations.

## Rules

- The packages are not patched, bundled or reordered. A workload that needs a
  change to run is a bug in the engine, to be fixed there.
- Each timed process reports the output length and the first and last 80
  JS string code units. Every observation must match the first Node
  observation, including subsequent Node runs. A failed process or a
  mismatch stops the run with a nonzero exit status.
- On Windows, `--mask` sets each child's CPU affinity. An invalid mask
  stops the run. The default `0xFFFF` gives Node's helper threads and ZIPP
  the same eight physical cores on the benchmark machine. Choose a mask for
  your topology, or use `--mask 0` to inherit affinity. On Linux, set
  affinity on the runner with `taskset`.
- ZIPP's code cache is off (`ZIPP_CACHE_DIR` empty), so a first run is one.
- Record the build profile, Node version, iteration count and import mode
  with a result. The plain release and profile-guided builds can give
  different ratios.

## Comparing the performance builds

Build the baseline and candidate in their respective source trees. Give
each revision a separate `-WorkDir` and `-OutBin` when running
`tools/pgo_build.ps1 -Profile release -PgsoMode force-pgso`. Each build
trains on `bench/pgo-training` in JIT and interpreter modes. The three
scored npm packages are separate from that corpus. Keep the same Node
compatibility plugin available beside both executables.

```sh
python bench/apps/bench.py --zipp before=before.exe --zipp after=after.exe --verify-output --reps 6 --iters 100 --json apps-100.json
```

On 30 November 2026, the baseline at `644233ca` and the working tree
were built separately with Rust 1.92.0 and compared with Node 24.19.0 on
a Ryzen 9 9950X3D running Windows. The application runs used six
interleaved fresh processes per engine, full output verification,
affinity `0xFFFF` and the ZIPP code cache disabled. The table and the
15-iteration comparison immediately below it use the default all-package imports.

For 100 warm invocations per process, times are median milliseconds per
invocation. The last column divides the updated ZIPP time by Node's.

| App | Node | ZIPP baseline | ZIPP updated | Less time than baseline | Updated / Node |
|---|---:|---:|---:|---:|---:|
| LinkeDOM | 0.82 | 2.30 | 2.23 | 3.1% | 2.73× |
| Defuddle | 19.63 | 49.12 | 47.56 | 3.2% | 2.42× |
| WebforAI | 14.04 | 40.78 | 39.96 | 2.0% | 2.85× |

With the default 15 warm iterations, median first-call time went from
12.60 to 11.79 ms for LinkeDOM, 121.15 to 115.97 ms for Defuddle and
119.80 to 114.77 ms for WebforAI. Warm time went from 2.40 to 2.46 ms,
54.54 to 50.78 ms and 45.57 to 45.24 ms, respectively. The executable
grew from 12,383,232 to 12,411,392 bytes.

With `--imports app --iters 15`, LinkeDOM's process wall time held at
about 136 ms, Defuddle went from 1,065 to 1,027 ms, and WebforAI went
from 893 to 898 ms. Each app's full output matched Node in both import
modes.

Across 12 paired runs of each workload in `bench/real` and
`bench/hostile`, the geometric mean of the per-workload median wall-time
ratios improved by about 0.6% in each suite. The largest individual
slowdown was 1.9% on `regex-log-scan`. All 720 timed outputs matched Node.

## Earlier plain-release measurements

HEAD `ed5be457` (0.0.41), plain release build, 26 November 2026, Ryzen 9
9950X3D, Windows 11, Node 24.19.0; ratios are ZIPP / Node:

| Workload | first | warm | wall |
|---|---:|---:|---:|
| `linkedom` | 1.88x | 4.06x | 1.19x |
| `defuddle` | 2.17x | 5.05x | 2.91x |
| `webforai` | 2.29x | 4.89x | 2.62x |

With the JIT off (`ZIPP_NOJIT=1`) the warm ratios are 10.6x, 10.2x and 17.2x.
A profile of the warm loops puts 29 to 32% of the time in compiled code and
most of the rest in the runtime helpers it calls: allocation, property reads
that miss their cache, calls between compiled functions, and collection.
