# Rust on ZIPP and native Rust

The [published Windows capture](0.0.52-windows.json) compares ZIPP
v0.0.52, v0.0.51 and optimized native Rust on eight programs.
Compared with v0.0.51, v0.0.52 took **16.86% less time** for the timed
work and **6.66% more time** from launch to exit. Each figure uses the
geometric mean of the per-program ratios of median times.

| Comparison | Work speed | Work wins | Launch to exit speed | Launch to exit wins |
| --- | ---: | ---: | ---: | ---: |
| v0.0.52 relative to v0.0.51 | 1.20× | 7/8 | 0.94× | 0/8 |
| Native Rust relative to v0.0.52 | 7.56× | 8/8 | 3.33× | 8/8 |

A speed above 1× favours the first engine named in the row. A win means
that engine had the lower unrounded median. Both tables below show
median milliseconds, so lower times are better.

## Measured work in milliseconds

| Program | Input | v0.0.51 | v0.0.52 | Native Rust |
| --- | ---: | ---: | ---: | ---: |
| [recurrence](recurrence.rs) | 1,000,000 | 5.178 | 5.024 | 2.435 |
| [fibonacci](fibonacci.rs) | 30 | 5.519 | 5.252 | 1.563 |
| [mandelbrot](mandelbrot.rs) | 120 | 1.871 | 1.393 | 0.414 |
| [vectors](vectors.rs) | 100,000 | 3.691 | 2.743 | 0.409 |
| [sieve](sieve.rs) | 50,000 | 2.232 | 1.176 | 0.082 |
| [histogram](histogram.rs) | 30,000 | 2.848 | 2.225 | 0.199 |
| [words](words.rs) | 1,500 | 2.475 | 2.355 | 0.261 |
| [queue](queue.rs) | 30,000 | 1.665 | 1.899 | 0.040 |

## Whole process in milliseconds

| Program | Input | v0.0.51 | v0.0.52 | Native Rust |
| --- | ---: | ---: | ---: | ---: |
| [recurrence](recurrence.rs) | 1,000,000 | 21.351 | 23.721 | 8.308 |
| [fibonacci](fibonacci.rs) | 30 | 22.786 | 23.429 | 7.754 |
| [mandelbrot](mandelbrot.rs) | 120 | 18.045 | 19.752 | 5.988 |
| [vectors](vectors.rs) | 100,000 | 19.808 | 21.344 | 5.674 |
| [sieve](sieve.rs) | 50,000 | 18.607 | 19.206 | 5.856 |
| [histogram](histogram.rs) | 30,000 | 19.790 | 20.627 | 5.987 |
| [words](words.rs) | 1,500 | 19.804 | 21.159 | 5.917 |
| [queue](queue.rs) | 30,000 | 18.189 | 19.672 | 5.590 |

The [startup check](startup.rs) prints `ok` and exits. It took 16.859 ms
in v0.0.51, 17.051 ms in v0.0.52 and 5.576 ms in native Rust. The averages
above exclude this check.

## How to read the comparison

- We used Windows 11 on a Ryzen 9 9950X3D, default priority, affinity
  mask `0xff` and rustc 1.92.0 on 23 December 2026. Background load varied.
- `current` and `previous` each use the CLI and Rust plugin shipped together
  in that release. The capture records SHA-256 digests for the CLIs, plugins,
  source files and native executables. The [v0.0.51 capture](0.0.51-windows.json)
  and [development capture](2026-12-15-windows.json) document earlier runs.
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
  1,365,504 bytes in v0.0.51 and 2,255,360 bytes in v0.0.52.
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
python bench/rust/bench.py --zipp current=target/0.0.52/zipp.exe `
  --zipp previous=target/0.0.51/zipp.exe `
  --reps 21 --mask 0xff --out target/bench-results/rust.json
```

Use a multiple of the number of engines, including native Rust, for
`--reps`. The plugin must sit in the CLI's `plugins` directory.
