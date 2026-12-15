# Homepage runtime comparisons

The homepage compares two published Windows x86-64 downloads in each run.
`zipp` is [v0.0.50](https://github.com/f2i-com/zipp.org/releases/tag/v0.0.50)
and `previous` is [v0.0.49](https://github.com/f2i-com/zipp.org/releases/tag/v0.0.49).
Each CLI uses its own matching plugins. The 15 December 2026 tests ran on
a shared Windows 11 desktop with a Ryzen 9 9950X3D, default priority and
affinity mask `0xff`. Background load varied. Compare engines within each
capture and repeat narrow differences before drawing conclusions.

## Release captures

| Capture | Programs | Reference engines | Processes per engine and program |
| --- | --- | --- | ---: |
| [JavaScript](0.0.50-javascript.json) | 10 main [scripts](../real/) and 3 diagnostics | Node.js 24.19.0, Bun 1.3.14, Deno 2.6.10, Bellard QuickJS 2026-06-04 | 6 |
| [PHP](0.0.50-php.json) | [Integer summation, Fibonacci, order aggregation and text processing](php/) | PHP 8.4.15 CLI `-n` | 12 |
| [Python](0.0.50-python.json) | 30 [microbenchmarks](../../tools/python_bench/micro/) and 6 shared [larger programs](../../tools/python_bench/macro/) | CPython 3.13.14 | 12 |
| [Startup](0.0.50-startup.json) | Print `ok` and exit | PHP 8.4.15 CLI `-n` and CPython 3.13.14 | 36 |

See [the combined report](../comparison/0.0.50.md) for the JavaScript
ratios and [Rust](../rust/README.md) for native compilation and startup.
The [development preview](preview-2026-12-15/) and original v0.0.49
[JavaScript](0.0.49-javascript.json), [PHP](0.0.49-php.json) and
[Python](0.0.49-python.json) captures remain available separately.

## JavaScript

| Reference | All 13 speed | Wins | Main 10 speed | Wins |
| --- | ---: | ---: | ---: | ---: |
| Node.js 24.19.0 | 2.08× | 13/13 | 1.56× | 10/10 |
| Bun 1.3.14 | 2.33× | 13/13 | 1.79× | 10/10 |
| Deno 2.6.10 | 2.18× | 13/13 | 1.64× | 10/10 |
| Bellard QuickJS 2026-06-04 | 13.32× | 13/13 | 9.82× | 10/10 |
| ZIPP v0.0.49 | 1.05× | 8/13 | 1.05× | 6/10 |

Speeds compare v0.0.50 with each reference. The first pair of columns
covers all 13 scripts and the second excludes three diagnostic programs.

## PHP and Python

| Language | Reference | Programs | Work speed | Work wins | Launch to exit speed | Launch to exit wins |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Python | CPython 3.13.14 | 36 | 2.36× | 34/36 | 1.28× | 34/36 |
| Python | ZIPP v0.0.49 | 36 | 17.72× | 36/36 | 5.33× | 36/36 |
| PHP | PHP 8.4.15 `-n` | 4 | 4.65× | 4/4 | 2.73× | 4/4 |
| PHP | ZIPP v0.0.49 | 4 | 11.44× | 4/4 | 6.02× | 4/4 |

CPython led on `list_append` and `str_methods` during timed work. It led
on `str_methods` and `super_call` from launch to exit. PHP's integer
summation test had the largest effect on its four-script average.

The separate startup test took 63.807 ms for ZIPP Python and 73.492 ms for
CPython. ZIPP PHP took 32.364 ms and PHP took 37.522 ms. These are medians
and are excluded from the program averages.

## Measurement conditions

Each observation starts a fresh process. The runner rotates the starting engine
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
The [web application comparison](../comparison/0.0.50.md) separately measures
first calls, 100 warm calls and whole-process time for three npm applications.

The table gives each engine's median milliseconds per script. For a script,
relative speed is the selected reference's median divided by the engine's
median. For a suite, take the geometric mean of those speed ratios, giving each
script equal weight. A speed of 2× means half the time. The percentage change
in elapsed time is `100 × (1 / relative speed − 1)`. Win counts use unrounded
medians. The three diagnostic JavaScript scripts include a property-access
test with a particularly large effect on the overall ratio. Use the main
workloads filter to view the ten other scripts separately.

## Reproduce on Windows

Extract each `zipp.exe` and its matching `plugins/` under `target/0.0.49/` and `target/0.0.50/`.
Install the reference runtimes listed above. Extract the [Bellard QuickJS
Windows binary](https://bellard.org/quickjs/binary_releases/quickjs-win-x86_64-2026-06-04.zip)
to `target/homejs/`. From the repository root, run the following in PowerShell.

```powershell
foreach ($suite in 'javascript','php','python','startup') {
  py -3.13 bench/homepage/run.py $suite --zipp target/0.0.50/zipp.exe `
    --baseline target/0.0.49/zipp.exe `
    --quickjs target/homejs/qjs.exe --out "target/$suite.json"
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
    --published target/0.0.50/zipp.exe --out "target/trial/$suite.json"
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
