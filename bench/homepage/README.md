# Homepage runtime comparisons

The homepage compares two published Windows x86-64 releases. `zipp` is
[v0.0.52](https://github.com/f2i-com/zipp.org/releases/tag/v0.0.52) and
`previous` is [v0.0.51](https://github.com/f2i-com/zipp.org/releases/tag/v0.0.51).
Each CLI loads its matching plugins. The tests ran on 23 December 2026
using a shared Windows 11 desktop with a Ryzen 9 9950X3D, default priority
and affinity mask `0xff`. Background load varied. Compare engines within each
capture and repeat runs before drawing conclusions from small differences.

## Release captures

| Capture | Programs | Reference engines | Processes per engine and program |
| --- | --- | --- | ---: |
| [JavaScript](0.0.52-javascript.json) | 10 main [scripts](../real/) and 3 diagnostics | Node.js 24.19.0, Bun 1.3.14, Deno 2.6.10, Bellard QuickJS 2026-06-04 | 6 |
| [PHP](0.0.52-php.json) | [Integer summation, Fibonacci, order aggregation and text processing](php/) | PHP 8.4.15 CLI `-n` | 12 |
| [Python](0.0.52-python.json) | 30 [microbenchmarks](../../tools/python_bench/micro/) and 6 shared [larger programs](../../tools/python_bench/macro/) | CPython 3.13.14 | 12 |
| [Startup](0.0.52-startup.json) | Print `ok` and exit | PHP 8.4.15 CLI `-n` and CPython 3.13.14 | 36 |

See [the combined report](../comparison/0.0.52.md) for the application
timings and [Rust](../rust/README.md) for the comparison with native Rust.
The [v0.0.51 report](../comparison/0.0.51.md) covers an earlier run.
The [December development preview](preview-2026-12-15/) remains separate.

## JavaScript

Each speed is the reference time divided by the v0.0.52 time.
Values above 1× favour v0.0.52. A win means v0.0.52 had a lower
unrounded median. All 13 scripts measure time from launch to exit.

| Reference | All 13 speed | Wins | Main 10 speed | Wins |
| --- | ---: | ---: | ---: | ---: |
| Node.js 24.19.0 | 1.97× | 13/13 | 1.45× | 10/10 |
| Bun 1.3.14 | 2.22× | 12/13 | 1.68× | 9/10 |
| Deno 2.6.10 | 2.14× | 13/13 | 1.55× | 10/10 |
| Bellard QuickJS 2026-06-04 | 13.49× | 13/13 | 9.76× | 10/10 |
| ZIPP v0.0.51 | 1.00× | 7/13 | 1.00× | 6/10 |

Compared with v0.0.51, v0.0.52 took 0.48% more time on the ten main
scripts and 0.10% more time across all 13. The main set excludes
`polymorphic-objects-v2`, `property-ic-shapes` and `sparse-array-v2`.

## PHP and Python

| Language | Reference | Programs | Work speed | Work wins | Launch to exit speed | Launch to exit wins |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Python | CPython 3.13.14 | 36 | 2.32× | 35/36 | 1.57× | 36/36 |
| Python | ZIPP v0.0.51 | 36 | 0.99× | 16/36 | 1.50× | 36/36 |
| PHP | PHP 8.4.15 `-n` | 4 | 5.68× | 4/4 | 3.08× | 4/4 |
| PHP | ZIPP v0.0.51 | 4 | 1.02× | 2/4 | 1.03× | 3/4 |

The two releases ran the same programs with identical inputs.
On Python, v0.0.52 took 1.34% more time for the timed work
and 33.13% less time from launch to exit.
On PHP, v0.0.52 took 1.87% less time for the timed work
and 2.81% less time from launch to exit.

## Startup

The startup scripts print `ok` and exit. These are median milliseconds
across 36 fresh processes per engine. The suite averages exclude this check.
The Python script ran in a directory containing only that file.

| Language | v0.0.51 | v0.0.52 | Reference time | Reference engine |
| --- | ---: | ---: | ---: | --- |
| PHP | 19.856 | 20.341 | 24.359 | PHP 8.4.15 `-n` |
| Python | 46.604 | 28.026 | 41.954 | CPython 3.13.14 |

## Measurement conditions

Each observation starts a fresh process. The runner rotates launch order
by script and round. Every engine runs the same source and must return the same
complete stdout, normalising Windows line endings. The captures record the
executable, plugin, source and output SHA-256 digests. ZIPP's disk cache is
disabled. PHP runs without php.ini to exclude the installed Xdebug extension.
This also leaves OPcache and PHP JIT off. The Python comparison excludes the
eight Torch-specific workloads. QuickJS uses its interpreter. The other
JavaScript engines use their default JIT settings.

## Reading the charts

Whole-process time covers launch through exit, including compilation and
standard output. Work time is available for PHP and Python. Each script times
one workload using `hrtime(true)` or `time.perf_counter()`. The timed region can
include JIT compilation. These scripts do not perform separate warm-up calls.
The [web application comparison](../comparison/0.0.52.md) separately measures
first calls, 100 warm calls and whole-process time for three npm applications.

Each chart shows median milliseconds per script. For a script,
relative speed is the selected reference's median divided by the engine's
median. For a suite, take the geometric mean of those speed ratios, giving each
script equal weight. A speed of 2× means half the time. The percentage change
in elapsed time is `100 × (1 / relative speed − 1)`. Win counts use unrounded
medians. Use the main workloads filter to exclude the three diagnostics.

## Reproduce on Windows

Extract each `zipp.exe` and its matching `plugins/` under `target/0.0.51/` and `target/0.0.52/`.
Install the reference runtimes listed above. Extract the [Bellard QuickJS
Windows binary](https://bellard.org/quickjs/binary_releases/quickjs-win-x86_64-2026-06-04.zip)
to `target/homejs/`. From the repository root, run the following in PowerShell.

```powershell
foreach ($suite in 'javascript','php','python','startup') {
  py -3.13 bench/homepage/run.py $suite --zipp target/0.0.52/zipp.exe `
    --baseline target/0.0.51/zipp.exe `
    --quickjs target/homejs/qjs.exe --mask 0xff --out "target/$suite.json"
}
```

The runner resolves the native Bun executable before timing. With the
Microsoft Store Python package, use `py -3.13` to run the harness so the
child can execute the installed interpreter directly. An explicit path
to the interpreter can also be supplied via `--cpython`.

After reviewing a new capture, copy it into this directory and regenerate
the chart data with `python landing/scripts/import-benchmarks.py`.

## Compare an unreleased build locally

Keep the candidate CLI and its matching plugins in a separate directory.
For PHP and Python, `--published` adds the released ZIPP binary as a third
engine, rotating it through every round alongside the candidate and the
native runtime. Each capture includes separate digests for both builds
even when their version strings match.

```powershell
foreach ($suite in 'php','python') {
  py -3.13 bench/homepage/run.py $suite --zipp target/trial/zipp.exe `
    --published target/0.0.52/zipp.exe --out "target/trial/$suite.json"
}
```

Use these three-engine release comparisons for local review. To repeat the
development preview with two development builds, use `--previous` instead.
The app comparison requires the dependencies from `npm ci --prefix bench/apps`.

```powershell
py -3.13 bench/homepage/run.py javascript --zipp target/trial/zipp.exe `
  --quickjs target/homejs/qjs.exe --out target/javascript.json
foreach ($suite in 'php','python') {
  py -3.13 bench/homepage/run.py $suite --zipp target/trial/zipp.exe `
    --previous target/earlier/zipp.exe --out "target/$suite.json"
}
py -3.13 bench/apps/bench.py --zipp previous=target/earlier/zipp.exe `
  --zipp local=target/trial/zipp.exe --iters 100 --reps 6 --mask 0xff `
  --verify-output --json target/apps.json
```

Store development comparisons in their own dated folders. Keep the charts
on verified release captures. For a new release, update hashes and paths in
the importer and chart components, regenerate the data and run
`npm --prefix landing test` to compare the guide and charts with the raw files.
