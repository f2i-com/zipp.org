# Homepage runtime comparisons

The homepage has two sets of Windows x86-64 measurements, each with its own
raw downloads. The [15 December preview](preview-2026-12-15/) is an
unreleased native build. The [published v0.0.49
CLI](https://github.com/f2i-com/zipp.org/releases/tag/v0.0.49) and matching
plugins were measured on 14 December 2026. Both used Windows 11 Pro with an
AMD Ryzen 9 9950X3D. All engines inherited the same CPU affinity mask
(`0xff`, eight logical processors). The machine was a shared desktop.
Compare a build to the reference in its own session. Small differences
can change across runs and hosts.

## Release captures

| Capture | Scripts | Reference engines | Runs per engine and script |
| --- | --- | --- | ---: |
| [JavaScript](0.0.49-javascript.json) | All 13 [real suite](../real/) scripts, including 3 diagnostics | Node.js 24.19.0, Bun 1.3.14, Deno 2.6.10 and Bellard’s QuickJS 2026-06-04 | 5 |
| [PHP](0.0.49-php.json) | [Integer summation, Fibonacci, order aggregation and text processing](php/) | PHP 8.4.15 CLI, `-n` | 6 |
| [Python](0.0.49-python.json) | All 30 [microbenchmarks](../../tools/python_bench/micro/) and 6 shared [larger programs](../../tools/python_bench/macro/) | CPython 3.13.14 | 6 |

## Development preview

The [JavaScript](preview-2026-12-15/javascript.json) comparison repeats
the same five-engine test. The [PHP](preview-2026-12-15/php.json) and
[Python](preview-2026-12-15/python.json) comparisons cover the same scripts
with 12 runs each. The three engines appear in each of the six possible
orders twice per script. The chart compares `local` (preview, SHA-256
prefix `43189fdc`) with `native` (PHP or CPython). The additional
`previous` engine (`ac5caa5d`) is an earlier development build. Both
report version 0.0.49. The released CLI has a different digest (`4c5c9e8d`).

The [startup check](preview-2026-12-15/startup.json) records 36 launches
per engine for scripts that print `ok` and exit. The source strings are in
the capture. Each launch order appears six times. These measurements
are separate from the suite scores. The [app capture](preview-2026-12-15/apps.json)
uses the updated npm lockfile with css-what 8.1.0. Each process imports all
three packages, then runs one app once cold and 100 times warm. The warm
score is the median of the six per-process medians.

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
The [web application comparison](../comparison/0.0.49.md) separately measures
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

Put `zipp.exe` and its matching `plugins/` in `target/0.0.49/`.
Install the reference runtimes listed above. Extract the [Bellard QuickJS
Windows binary](https://bellard.org/quickjs/binary_releases/quickjs-win-x86_64-2026-06-04.zip)
to `target/homejs/`. From the repository root, run the following in PowerShell.

```powershell
foreach ($suite in 'javascript','php','python') {
  py -3.13 bench/homepage/run.py $suite --zipp target/0.0.49/zipp.exe `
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
    --published target/0.0.49/zipp.exe --out "target/trial/$suite.json"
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

Keep preview data in its own dated folder. Update the preview hash and
folder in the importer and the raw download paths in the chart components.
Run the importer and `npm --prefix landing test` to check the charts and
guide against the captures. Keep the release files tied to the binaries
users can download.
