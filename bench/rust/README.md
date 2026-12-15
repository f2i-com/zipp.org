# Rust on ZIPP and native Rust

Across eight Rust programs, the development plugin ran the timed work 4.71× as fast as the earlier plugin on the same CLI. Optimized native Rust ran the work 13.54× as fast as the preview. These are geometric means of per-program median speed ratios.

The preview ran the work 4.59× as fast as the published v0.0.49 build.
For the whole process the preview ran 2.35× as fast as v0.0.49 and
2.28× as fast as the earlier development plugin.
Native Rust ran 2.87× as fast as the preview end to end.

## Measured work in milliseconds

| Program | v0.0.49 | Earlier plugin | Preview | Native Rust |
| --- | ---: | ---: | ---: | ---: |
| Integer recurrence | 29.584 | 29.397 | 5.595 | 2.422 |
| Fibonacci (30) | 9.421 | 9.833 | 5.843 | 1.509 |
| Mandelbrot | 8.406 | 8.666 | 4.473 | 0.402 |
| Vector indexing | 35.772 | 34.685 | 4.917 | 0.508 |
| Prime sieve | 11.170 | 11.401 | 3.164 | 0.107 |
| Histogram | 47.253 | 51.071 | 6.409 | 0.216 |
| Word count | 35.508 | 38.114 | 5.529 | 0.283 |
| Rolling sum | 29.064 | 29.046 | 2.864 | 0.042 |

## Whole process in milliseconds

| Program | v0.0.49 | Earlier plugin | Preview | Native Rust |
| --- | ---: | ---: | ---: | ---: |
| Integer recurrence | 93.570 | 90.533 | 38.071 | 14.738 |
| Fibonacci (30) | 71.465 | 69.524 | 38.251 | 13.674 |
| Mandelbrot | 71.897 | 71.170 | 38.463 | 12.947 |
| Vector indexing | 103.016 | 97.939 | 38.656 | 13.010 |
| Prime sieve | 74.456 | 71.409 | 35.976 | 12.926 |
| Histogram | 115.545 | 114.683 | 39.967 | 13.150 |
| Word count | 102.424 | 100.659 | 41.054 | 13.860 |
| Rolling sum | 95.879 | 92.371 | 35.633 | 12.531 |

A separate program that prints `ok` and exits took 58.49 ms with the earlier plugin, 29.96 ms in the preview and 11.81 ms as a native executable. This check is excluded from the averages. The published v0.0.49 pair took 60.02 ms.

## Effect of the latest changes

The capture also includes the previous development plugin (`prior`).
The earlier plugin (`before`) is the baseline from the beginning of the Rust work.
The current preview ran 1.46× as fast as `prior` for measured work and
1.10× as fast end to end. The startup check for `prior` took 29.90 ms.
Background load varied. Three work medians (integer recurrence, Mandelbrot and the sieve)
were slightly slower in the current preview, all by less than 2%. The startup check
was within 1% of the previous preview. These small differences need a quieter
host to resolve.

| Program | Previous preview (ms) | Current preview (ms) | Relative speed |
| --- | ---: | ---: | ---: |
| Integer recurrence | 5.498 | 5.595 | 0.98× |
| Fibonacci (30) | 5.868 | 5.843 | 1.00× |
| Mandelbrot | 4.441 | 4.473 | 0.99× |
| Vector indexing | 6.270 | 4.917 | 1.28× |
| Prime sieve | 3.130 | 3.164 | 0.99× |
| Histogram | 15.801 | 6.409 | 2.47× |
| Word count | 13.129 | 5.529 | 2.37× |
| Rolling sum | 8.043 | 2.864 | 2.81× |

## How to read the comparison

- The [capture](2026-12-15-windows.json) was made on a Ryzen 9 9950X3D,
  Windows 11 x64, affinity mask `0xff`. Background jobs were running, so all
  timed and verification processes ran with Windows Above Normal priority.
  Native builds used default priority. Results are specific to this machine
  and these eight small programs. The native compiler was rustc 1.92.0.
- `release` uses the published v0.0.49 CLI and plugin. `before`, `prior` and
  `preview` share the same development CLI. Only the Rust plugin changed.
  This isolates the effect of the Rust changes from earlier VM improvements.
  The JSON records CLI, plugin, script and native binary SHA-256 digests.
- All configurations receive identical .rs files and input sizes via argv. Each
  executable gets one untimed verification run with a smaller input, then
  20 fresh processes. The runner rotates launch order, disables ZIPP's disk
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
  from 1,084,928 to 1,362,432 bytes. For a smaller DLL, build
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
both `--above-normal` and `--mask` on other platforms. On Windows, choose a mask
that matches the available processors.

```powershell
python bench/rust/bench.py --zipp before=before/zipp.exe `
  --zipp prior=prior/zipp.exe --zipp preview=preview/zipp.exe --zipp release=release/zipp.exe `
  --reps 20 --mask 0xff --above-normal --out target/bench-results/rust.json
```

Use a multiple of the number of engines, including native Rust, for
`--reps`. The plugin must sit in the CLI's `plugins` directory.
