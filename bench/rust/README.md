# Rust on ZIPP and native Rust

The [published Windows capture](0.0.50-windows.json) compares ZIPP v0.0.50
with v0.0.49 and optimized native Rust. Across eight programs, v0.0.50 ran
the timed work **4.66×** as fast as v0.0.49 and finished **2.84×** as fast
from launch to exit. Native Rust led v0.0.50 by **12.52×** on work and
**3.21×** on whole processes. Each figure is the geometric mean of the
per-program median speed ratios.

## Measured work in milliseconds

| Program | Input | v0.0.49 | v0.0.50 | Native Rust |
| --- | ---: | ---: | ---: | ---: |
| [recurrence](recurrence.rs) | 1,000,000 | 42.803 | 6.990 | 2.500 |
| [fibonacci](fibonacci.rs) | 30 | 13.224 | 9.622 | 2.086 |
| [mandelbrot](mandelbrot.rs) | 120 | 9.337 | 5.624 | 0.417 |
| [vectors](vectors.rs) | 100,000 | 29.154 | 4.527 | 0.392 |
| [sieve](sieve.rs) | 50,000 | 9.583 | 2.966 | 0.079 |
| [histogram](histogram.rs) | 30,000 | 40.509 | 4.220 | 0.235 |
| [words](words.rs) | 1,500 | 27.784 | 3.110 | 0.353 |
| [queue](queue.rs) | 30,000 | 21.896 | 2.438 | 0.048 |

## Whole process in milliseconds

| Program | Input | v0.0.49 | v0.0.50 | Native Rust |
| --- | ---: | ---: | ---: | ---: |
| [recurrence](recurrence.rs) | 1,000,000 | 89.023 | 26.846 | 9.327 |
| [fibonacci](fibonacci.rs) | 30 | 55.761 | 27.752 | 9.059 |
| [mandelbrot](mandelbrot.rs) | 120 | 55.133 | 24.062 | 6.858 |
| [vectors](vectors.rs) | 100,000 | 75.370 | 22.731 | 8.150 |
| [sieve](sieve.rs) | 50,000 | 55.579 | 23.165 | 7.462 |
| [histogram](histogram.rs) | 30,000 | 86.698 | 23.444 | 6.343 |
| [words](words.rs) | 1,500 | 75.027 | 23.220 | 6.696 |
| [queue](queue.rs) | 30,000 | 66.056 | 22.659 | 6.858 |

The [startup check](startup.rs) prints `ok` and exits. It took 41.423 ms
in v0.0.49, 17.041 ms in v0.0.50 and 6.006 ms in native Rust. The averages
above exclude this check.

## How to read the comparison

- We used Windows 11 on a Ryzen 9 9950X3D, default priority, affinity
  mask `0xff` and rustc 1.92.0 on 15 December 2026. Other jobs were running.
- `current` and `previous` each use the CLI and Rust plugin shipped together
  in that release. The capture records SHA-256 digests for the CLIs, plugins,
  source files and native executables. The [development capture](2026-12-15-windows.json)
  remains available for comparisons between earlier plugin builds.

- All configurations receive identical .rs files and input sizes via argv. Each
  executable gets one untimed verification run with a smaller input, then
  21 fresh processes. The runner rotates launch order, disables ZIPP's disk
  cache and rejects differing output or failed runs. The OS file cache can
  be warm. All times are medians and lower is better.
- The programs time the function with `Instant`, after input parsing and
  before printing the result. This includes any JIT compilation inside the
  function. Whole-process time includes launching, loading, ZIPP source
  compilation, running, printing and exiting.
- `rustc --edition=2021 -C opt-level=3` compiles each executable once
  outside both timers. Each row records that single build in `compileMs`.
  Timings of very short functions are particularly sensitive to noise.
- The default plugin embeds a precompiled runtime. The Windows DLL grew
  from 1,085,440 to 1,363,968 bytes. For a smaller DLL, build
  `zipp-lang-rust` with `--no-default-features`. The benchmark uses native
  plugins and does not measure Wasm.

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
python bench/rust/bench.py --zipp current=target/0.0.50/zipp.exe `
  --zipp previous=target/0.0.49/zipp.exe `
  --reps 21 --mask 0xff --out target/bench-results/rust.json
```

Use a multiple of the number of engines, including native Rust, for
`--reps`. The plugin must sit in the CLI's `plugins` directory.
