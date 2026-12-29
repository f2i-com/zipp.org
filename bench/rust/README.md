# Rust on ZIPP and native Rust

The [published Windows capture](0.0.57-windows.json) compares ZIPP
v0.0.57, v0.0.56 and optimized native Rust on eight programs.
Compared with v0.0.56, v0.0.57 took **0.93% less time** for the timed
work and **0.21% less time** from launch to exit. Each figure uses the
geometric mean of the per-program ratios of median times.

| Comparison | Work speed | Work wins | Launch to exit speed | Launch to exit wins |
| --- | ---: | ---: | ---: | ---: |
| v0.0.57 relative to v0.0.56 | 1.01× | 5/8 | 1.00× | 4/8 |
| Native Rust relative to v0.0.57 | 8.75× | 8/8 | 3.41× | 8/8 |

A speed above 1× favours the first engine named in the row. A win means
that engine had the lower unrounded median. Both tables below show
median milliseconds, so lower times are better.

## Measured work in milliseconds

| Program | Input | v0.0.56 | v0.0.57 | Native Rust |
| --- | ---: | ---: | ---: | ---: |
| [recurrence](recurrence.rs) | 1,000,000 | 5.184 | 5.281 | 2.375 |
| [fibonacci](fibonacci.rs) | 30 | 4.792 | 4.747 | 1.482 |
| [mandelbrot](mandelbrot.rs) | 120 | 1.427 | 1.504 | 0.396 |
| [vectors](vectors.rs) | 100,000 | 3.140 | 2.795 | 0.375 |
| [sieve](sieve.rs) | 50,000 | 2.321 | 2.249 | 0.074 |
| [histogram](histogram.rs) | 30,000 | 2.376 | 2.365 | 0.202 |
| [words](words.rs) | 1,500 | 2.570 | 2.524 | 0.259 |
| [queue](queue.rs) | 30,000 | 1.906 | 1.972 | 0.040 |

## Whole process in milliseconds

| Program | Input | v0.0.56 | v0.0.57 | Native Rust |
| --- | ---: | ---: | ---: | ---: |
| [recurrence](recurrence.rs) | 1,000,000 | 23.642 | 24.340 | 8.204 |
| [fibonacci](fibonacci.rs) | 30 | 24.291 | 23.406 | 7.373 |
| [mandelbrot](mandelbrot.rs) | 120 | 21.020 | 20.643 | 6.333 |
| [vectors](vectors.rs) | 100,000 | 22.698 | 21.851 | 6.198 |
| [sieve](sieve.rs) | 50,000 | 20.924 | 21.259 | 5.571 |
| [histogram](histogram.rs) | 30,000 | 21.997 | 21.909 | 6.221 |
| [words](words.rs) | 1,500 | 22.298 | 22.315 | 6.445 |
| [queue](queue.rs) | 30,000 | 20.606 | 21.330 | 5.940 |

The [startup check](startup.rs) prints `ok` and exits. It took 17.966 ms
in v0.0.56, 17.722 ms in v0.0.57 and 5.514 ms in native Rust. The averages
above exclude this check.

## How to read the comparison

- We used Windows 11 on a Ryzen 9 9950X3D, default priority, affinity
  mask `0xff` and rustc 1.92.0 on 29 December 2026. Background load varied.
- `current` and `previous` each use the CLI and Rust plugin shipped together
  in that release. The capture records SHA-256 digests for the CLIs, plugins,
  source files and native executables. The captures for [v0.0.56](0.0.56-windows.json),
  [v0.0.55](0.0.55-windows.json), [v0.0.54](0.0.54-windows.json), [v0.0.53](0.0.53-windows.json),
  [v0.0.52](0.0.52-windows.json) and [v0.0.51](0.0.51-windows.json) and the
  [development capture](2026-12-15-windows.json) document earlier runs.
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
  2,329,600 bytes in v0.0.56 and 2,329,600 bytes in v0.0.57.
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
python bench/rust/bench.py --zipp current=target/0.0.57/zipp.exe `
  --zipp previous=target/0.0.56/zipp.exe `
  --reps 21 --mask 0xff --out target/bench-results/rust.json
```

Use a multiple of the number of engines, including native Rust, for
`--reps`. The plugin must sit in the CLI's `plugins` directory.
