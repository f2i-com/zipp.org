# Node harnesses for the wasm boundary

`cargo test` covers the engine and the Rust side of the embedding, but not the
wasm-bindgen boundary itself — marshalling, the bridge closures, the queue. These
run against a real wasm build under node.

```sh
cd crates/zipp-wasm
RUSTFLAGS='-Dwarnings -C link-arg=--max-memory=1073741824 -C link-arg=-zstack-size=1048576' \
  cargo +1.92.0 build --locked --release --target wasm32-unknown-unknown
wasm-bindgen --target nodejs --out-dir tests/node/pkg \
  target/wasm32-unknown-unknown/release/zipp_wasm.wasm
node tests/node/run-boundary-suite.cjs          # every required check, in order
node tests/node/host-contract.cjs                # or any one of them
SOFTN_REPO=../softn.com node tests/node/softn-snakegame.cjs
```

`run-boundary-suite.cjs` is the one list CI, the release workflow and the
security workflow all run, so the lanes cannot drift apart; `--list` prints it.

They all expect the generated glue at `tests/node/pkg/` (adjust the `require` at the
top of each file if you put it elsewhere).

- **check-wasm-memory.cjs** — verifies the final wasm-bindgen artifact still has
  exactly one unshared, non-memory64 linear memory capped at 1 GiB (16,384 pages) and only
  the audited host-import surface.
- **host-contract.cjs** — every method a UI host depends on: the symbol map and
  what it hides, structured global reads/writes, batching and the function-slot
  protection, the synchronous db/localStorage bridges, event dispatch, the
  `host.call` queue, and that a throw leaves the engine usable.
- **worker-deadline.cjs** — proves a responsive supervisor can terminate a
  Worker blocked in synchronous runaway WASM, then serve the next tenant in a
  fresh Worker/WASM instance.
- **syntax-corpus.cjs** — the hardened profile's parse-shape limits, checked
  against the artifact they are calibrated for. Parses the reduced real
  application sources in `tests/syntax-corpus/` (they must be accepted) and a
  set of deliberately over-deep shapes (they must come back as a SyntaxError
  with the instance still usable, never as a linear-memory trap). v0.0.1 shipped
  limits that rejected two working applications; the only browser check in the
  release workflow at the time parsed a three-token source.
- **audit-defaults.cjs** — the host-boundary defaults the 6 September 2026
  audit found wanting (accelerator spec grammar, the profile, pre-init
  instruction budgets, the clock receiver, prototype-named events, request
  normalization before registration).
- **audit-2026-09-11.cjs** — the 11 September 2026 audit's contracts against the
  artifact: the guest's `"use strict"` surviving the preamble, the transactional
  `host.call` drain with rejection-and-settlement, the fingerprint work budget,
  pre-init fingerprint seeds, accelerator spec validation before any pin,
  strict batch-write arity, the `evalInContext` JSON projection, Number-width
  callback ids with cancellation, chronological console output,
  `window.dispatchEvent`, and the profile's provenance and policy fields. The
  audit's own 15-case probe bundle ran red on v0.0.15 for 13 of them.
- **audit-2026-09-11-close.cjs** — the 11 September 2026 CLOSE audit's
  contracts (ZA-01..10) against the artifact: `lastErrorKind()`/`disposed`
  as the engine's own classification of every error (a guest throw naming a
  limit is `guest`, only the recorder is `resource`), long lone-surrogate
  strings crossing in bounded chunks with the engine usable afterwards,
  results surviving the microtasks they schedule, the drain transactional
  across the whole call (a later helper throw, a tampered queue, a
  rejection whose error reporting throws) and bounded in attempted work,
  hidden/accessor entries charged as inspected work, and retained dynamic
  metadata reported in bytes. The audit's own three-case WASM probe ran
  red on `1477070` for ZA-04 (an uncaught argument-count `RangeError` that
  also left the instance unusable).
- **audit-2026-09-15-ml-transport.cjs** — binary tensor transport: a guest
  `Float32Array` reads as a host `Float32Array` bit for bit (views, nesting,
  an unchanged echo keeping the guest's array), a host one arrives as a fresh
  array or, in a Python state, as float32 tensor storage, other typed arrays
  still read as `null`, and a detached or over-budget array is a controlled
  error that leaves the engine usable.
- **sdk-contract.mjs** — the reference host adapter's main-thread contract
  under a mocked Worker and deterministic timers (ZA-01/02/03): envelope-
  based categories, send-failure cleanup, monotonic death, no operation
  posted before `ready`, validated deadlines, exactly-once settlement. No
  engine build needed; the Worker half runs in `tests/browser/`.
- **density-stats.cjs** — the density harness's aggregation against small
  exact pooled references (ZA-11): pooled percentiles, named per-worker
  summaries, hostile cycles apart from useful units, idle workers, failures.
- **resource-usage.cjs** — `resourceUsage()`/`zippInstanceUsage()` and the
  rich eval: a 200-engine create/run/dispose churn in one instance, reporting
  what the instance retains next to the process RSS delta (ZIPP-06 stage 1).
- **bench-density.cjs** — the workload-density measurement (ZIPP-20): N
  worker_threads, each with its own WASM instance, run engine-shaped scenarios
  (turnover, idle frames, state sync, call bursts, allocation-heavy work, and a
  hostile tenant beside `sync` peers) for a fixed window at 1/2/4/8 instances,
  in synchronized load / measure / snapshot / teardown phases (ZA-12),
  reporting useful units, POOLED per-unit latency percentiles beside the
  named worst-worker p99 and mean-of-medians (ZA-11), CPU seconds per
  useful unit, hostile cycles apart, RSS with every instance alive, the
  engine heap estimate, cold-start and disposal cost, and what each
  instance retains — raw figures, no headline. Not part of the boundary
  suite; run it on an otherwise idle host.
- **profile-matches-readme.cjs** — holds the README's resource table to the
  figures `zippProfile()` reports.
- **softn-snakegame.cjs** — a real SoftN bundle's `.logic`, unmodified, driven the
  way its runtime drives it: `_init`, listener registration, arrow keys through
  `window.__snakeNextDir`, the tick loop, eating, game over, and a high score
  surviving a reload. The load-bearing assertion is the read-spread-write of
  `window` followed by a key dispatch that still reaches its handler — the shape
  that silently unregistered every listener before `host_in_over` existed.
- **bench-compiler-modes.cjs** — compares fresh-engine compilation of 80
  functions using register classes, optional instruction operands and argument
  windows. Each timed lifecycle executes one function and checks its result
  against Node. Run `node --no-liftoff bench-compiler-modes.cjs BASE_NODE_DIR
  CANDIDATE_NODE_DIR` on an idle host, repeat with both package orders, and
  inspect individual cases as well as the raw samples. This is a focused
  startup screen, not a general throughput guarantee.
- **order-functions.cjs** gives each function a name corresponding to its
  order within its encoded index width. Full builds sort one-byte indices by
  body and wider indices by signature then body. They group bodies of at
  least 12 bytes by shared 12-byte sequences present in at most 24 functions.
  This improves gzip compression while keeping a deterministic order.
  With `--prefer-raw-size`, Lite places bodies smaller than 1 KiB first, then
  sorts each class by signature, 4 KiB size group and body. It groups shared
  sequences only among the larger bodies, with a limit of 32 functions per
  sequence. Both layouts preserve the short
  indices assigned by `--reorder-functions`. Full builds first merge similar
  functions. Lite removes dead arguments and duplicate functions. Both inline
  tiny functions before ordering, with a higher limit for single-use functions
  in full builds.
  `wasm-opt --reorder-functions-by-name` applies the order and drops the names.
- **hoist-constants.cjs** shortens masked 64-bit equality and inequality
  tests and unsigned power-of-two bounds before pooling frequent constants.
  For unsigned lower bounds it uses the leading-zero count to test whether
  the value has a bit set at or above the required position.
  Lite also shortens equality and inequality tests against the minimum signed
  32-bit integer using `i32.ctz`. Appending private
  immutable globals preserves existing indices. Non-finite floats stay intact.
  An unpooled 64-bit integer can use a shorter literal with a right rotation,
  left shift or unsigned right shift in any function. Lite skips the masked
  comparison rewrite below 128 bytes. In bodies of at least 128 bytes, both builds
  shorten finite double constants when an integer conversion or single-precision
  promotion preserves every bit, including the sign of zero.
  Full builds first select up to 120 literals, including comparison constants
  produced by shifts. With `--prefer-raw-size`, Lite selects up to 123 literals.
  It considers encodings of four bytes or more and shorter literals in
  memory stores, local assignments, returns and block ends.
  Both builds fill spare one-byte indices with common offsets in trap calls
  and exclude rewritten arguments from the savings estimate.
  Once the one-byte slots fill, both builds consider two-byte indices
  only when they save space after accounting for the global definition
  and shorter literal encodings. Full reassigns the short indices to the
  constants that benefit most compared with a wide index or an inline
  literal, then adds up to 1,024 constants with wide indices. Lite keeps
  its short indices in place and adds up to 384 numeric constants. Both builds
  order the wider entries by encoded bytes to improve compression. Full
  groups high bytes first within each numeric type. Both profiles can
  share an immutable address base for static loads across a 128-byte range. The load keeps
  its alignment and uses a single offset byte. Addresses exceeding 32 bits
  retain their original trapping behaviour.
  Both builds can use relative offsets for
  the last argument of a private helper called mostly on trap paths.
  Callers with computed arguments apply the same reversible rotation and
  subtraction at runtime. The size estimate includes these instructions
  and the helper's restoration code.
  **hoist-constants.test.cjs** checks numeric edge cases, the one-byte
  index boundary, wider indices, argument recovery and indirect and exported calls.
- **strip-glue.test.mjs** — checks that `embed-kit/strip-glue.mjs`, which
  takes the comments and indentation out of the bindings a release module
  carries, keeps every separator a program needs, refuses what it cannot read
  for certain, and leaves the glue in `pkg/` working.
- **select-smaller-wasm-policy.cjs** — verifies that full builds retain the
  strict download-size rule and Lite's explicit raw-size preference stays
  within its minimum saving and maximum download-growth limits. Run with Node;
  no engine build is needed.
