# Rust on ZIPP and native Rust

The [published Windows capture](0.0.53-windows.json) compares ZIPP
v0.0.53, v0.0.52 and optimized native Rust on eight programs.
Compared with v0.0.52, v0.0.53 took **1.47% more time** for the timed
work and **0.55% more time** from launch to exit. Each figure uses the
geometric mean of the per-program ratios of median times.

| Comparison | Work speed | Work wins | Launch to exit speed | Launch to exit wins |
| --- | ---: | ---: | ---: | ---: |
| v0.0.53 relative to v0.0.52 | 0.99× | 6/8 | 0.99× | 5/8 |
| Native Rust relative to v0.0.53 | 8.85× | 8/8 | 3.59× | 8/8 |

A speed above 1× favours the first engine named in the row. A win means
that engine had the lower unrounded median. Both tables below show
median milliseconds, so lower times are better.

## Measured work in milliseconds

| Program | Input | v0.0.52 | v0.0.53 | Native Rust |
| --- | ---: | ---: | ---: | ---: |
| [recurrence](recurrence.rs) | 1,000,000 | 6.601 | 10.156 | 2.494 |
| [fibonacci](fibonacci.rs) | 30 | 7.141 | 6.070 | 1.867 |
| [mandelbrot](mandelbrot.rs) | 120 | 1.649 | 1.389 | 0.418 |
| [vectors](vectors.rs) | 100,000 | 3.728 | 3.357 | 0.389 |
| [sieve](sieve.rs) | 50,000 | 1.785 | 1.710 | 0.079 |
| [histogram](histogram.rs) | 30,000 | 2.259 | 2.249 | 0.204 |
| [words](words.rs) | 1,500 | 2.482 | 2.433 | 0.264 |
| [queue](queue.rs) | 30,000 | 1.564 | 1.894 | 0.042 |

## Whole process in milliseconds

| Program | Input | v0.0.52 | v0.0.53 | Native Rust |
| --- | ---: | ---: | ---: | ---: |
| [recurrence](recurrence.rs) | 1,000,000 | 25.293 | 28.857 | 7.864 |
| [fibonacci](fibonacci.rs) | 30 | 25.047 | 24.024 | 7.388 |
| [mandelbrot](mandelbrot.rs) | 120 | 20.218 | 19.826 | 5.872 |
| [vectors](vectors.rs) | 100,000 | 22.194 | 22.016 | 5.661 |
| [sieve](sieve.rs) | 50,000 | 20.026 | 19.836 | 5.595 |
| [histogram](histogram.rs) | 30,000 | 20.557 | 20.859 | 5.592 |
| [words](words.rs) | 1,500 | 22.001 | 20.855 | 5.847 |
| [queue](queue.rs) | 30,000 | 19.951 | 20.547 | 5.462 |

The [startup check](startup.rs) prints `ok` and exits. It took 17.292 ms
in v0.0.52, 16.982 ms in v0.0.53 and 5.454 ms in native Rust. The averages
above exclude this check.

## How to read the comparison

- We used Windows 11 on a Ryzen 9 9950X3D, default priority, affinity
  mask `0xff` and rustc 1.92.0 on 24 December 2026. Background load varied.
- `current` and `previous` each use the CLI and Rust plugin shipped together
  in that release. The capture records SHA-256 digests for the CLIs, plugins,
  source files and native executables. The captures for [v0.0.52](0.0.52-windows.json)
  and [v0.0.51](0.0.51-windows.json) and the [development capture](2026-12-15-windows.json)
  document earlier runs.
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
  2,255,360 bytes in v0.0.52 and 2,255,360 bytes in v0.0.53.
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
python bench/rust/bench.py --zipp current=target/0.0.53/zipp.exe `
  --zipp previous=target/0.0.52/zipp.exe `
  --reps 21 --mask 0xff --out target/bench-results/rust.json
```

Use a multiple of the number of engines, including native Rust, for
`--reps`. The plugin must sit in the CLI's `plugins` directory.
