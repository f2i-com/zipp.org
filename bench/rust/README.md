# Rust on ZIPP and native Rust

The [published Windows capture](0.0.55-windows.json) compares ZIPP
v0.0.55, v0.0.54 and optimized native Rust on eight programs.
Compared with v0.0.54, v0.0.55 took **22.06% more time** for the timed
work and **2.03% more time** from launch to exit. Each figure uses the
geometric mean of the per-program ratios of median times.

| Comparison | Work speed | Work wins | Launch to exit speed | Launch to exit wins |
| --- | ---: | ---: | ---: | ---: |
| v0.0.55 relative to v0.0.54 | 0.82× | 3/8 | 0.98× | 3/8 |
| Native Rust relative to v0.0.55 | 9.39× | 8/8 | 3.53× | 8/8 |

A speed above 1× favours the first engine named in the row. A win means
that engine had the lower unrounded median. Both tables below show
median milliseconds, so lower times are better.

## Measured work in milliseconds

| Program | Input | v0.0.54 | v0.0.55 | Native Rust |
| --- | ---: | ---: | ---: | ---: |
| [recurrence](recurrence.rs) | 1,000,000 | 5.059 | 5.066 | 2.350 |
| [fibonacci](fibonacci.rs) | 30 | 4.989 | 4.784 | 1.467 |
| [mandelbrot](mandelbrot.rs) | 120 | 1.293 | 3.222 | 0.390 |
| [vectors](vectors.rs) | 100,000 | 2.586 | 2.688 | 0.361 |
| [sieve](sieve.rs) | 50,000 | 1.085 | 2.010 | 0.068 |
| [histogram](histogram.rs) | 30,000 | 2.152 | 2.149 | 0.193 |
| [words](words.rs) | 1,500 | 2.180 | 2.179 | 0.245 |
| [queue](queue.rs) | 30,000 | 1.746 | 1.870 | 0.040 |

## Whole process in milliseconds

| Program | Input | v0.0.54 | v0.0.55 | Native Rust |
| --- | ---: | ---: | ---: | ---: |
| [recurrence](recurrence.rs) | 1,000,000 | 21.406 | 21.640 | 7.246 |
| [fibonacci](fibonacci.rs) | 30 | 21.792 | 21.365 | 6.461 |
| [mandelbrot](mandelbrot.rs) | 120 | 17.918 | 20.262 | 5.400 |
| [vectors](vectors.rs) | 100,000 | 19.532 | 19.715 | 5.662 |
| [sieve](sieve.rs) | 50,000 | 18.398 | 18.791 | 4.941 |
| [histogram](histogram.rs) | 30,000 | 19.061 | 18.940 | 5.323 |
| [words](words.rs) | 1,500 | 19.113 | 19.018 | 5.189 |
| [queue](queue.rs) | 30,000 | 18.308 | 18.815 | 4.973 |

The [startup check](startup.rs) prints `ok` and exits. It took 15.392 ms
in v0.0.54, 15.672 ms in v0.0.55 and 4.848 ms in native Rust. The averages
above exclude this check.

## How to read the comparison

- We used Windows 11 on a Ryzen 9 9950X3D, default priority, affinity
  mask `0xff` and rustc 1.92.0 on 25 December 2026. Background load varied.
- `current` and `previous` each use the CLI and Rust plugin shipped together
  in that release. The capture records SHA-256 digests for the CLIs, plugins,
  source files and native executables. The captures for [v0.0.54](0.0.54-windows.json),
  [v0.0.53](0.0.53-windows.json), [v0.0.52](0.0.52-windows.json) and
  [v0.0.51](0.0.51-windows.json) and the [development capture](2026-12-15-windows.json) document earlier runs.
- All configurations receive identical `.rs` files and input sizes via arguments.
  Each executable gets one untimed verification run with a smaller input, then
  21 fresh processes. The runner rotates launch order, disables ZIPP's disk
  cache and rejects differing output or failed runs. The OS file cache can
  be warm.
- The programs time the function with `Instant`, after input parsing and
  before printing the result. This includes any JIT compilation inside the
  function. Whole-process time includes launching, loading, ZIPP source
  compilation, running, printing and exiting.
- `rustc --edition=2021 -C opt-level=3` compiles each executable once
  outside both timers. Each row records that single build in `compileMs`.
  Timings of very short functions are particularly sensitive to noise.
- The default plugin embeds a precompiled runtime. The Windows DLL was
  2,328,576 bytes in v0.0.54 and 2,328,064 bytes in v0.0.55.
  To build a smaller DLL, compile `zipp-lang-rust` with `--no-default-features`.
  The benchmark measures native plugins only.

## Run locally

Use Python 3.10+, rustc and a ZIPP installation with its matching Rust
plugin. Run from the repository root. The output goes under the ignored
`target` directory.

```sh
python bench/rust/bench.py --zipp local=path/to/zipp --reps 12 --out target/bench-results/rust.json
```

To compare several versions, provide each CLI separately. On Windows the
capture used the following options with the actual local paths. Omit
`--mask` on other platforms. On Windows, choose a mask
that matches the available processors.

```powershell
python bench/rust/bench.py --zipp current=target/0.0.55/zipp.exe `
  --zipp previous=target/0.0.54/zipp.exe `
  --reps 21 --mask 0xff --out target/bench-results/rust.json
```

Use a multiple of the number of engines, including native Rust, for
`--reps`. The plugin must sit in the CLI's `plugins` directory.
