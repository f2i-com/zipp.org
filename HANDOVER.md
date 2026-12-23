# ZIPP performance handover

The goal is to beat Node.js on the unmodified [application suite](bench/apps/README.md)
(LinkeDOM, Defuddle, WebforAI): first call, warm calls and whole process. Check
Python, PHP, Rust and Lua when you change shared VM code.

Round 89 (22 December 2026) followed v0.0.51. It was mostly correctness work, on
top of which the speed work continues. The Round 88 measurements and experiments
are in [the archive](docs/archive/HANDOFF-round88.md).

## Where things stand

Windows x86-64, lower quartile in milliseconds over 64 (LinkeDOM) or 32 processes
per engine, release build of `5df71f23` (v0.0.52) against v0.0.51:

| App | Warm v0.0.51 / now / Node | First v0.0.51 / now / Node |
| --- | --- | --- |
| LinkeDOM | 0.91 / 0.88 / 0.92 | 9.1 / 8.0 / 5.7 |
| Defuddle | 25.5 / 23.4 / 23.5 | 92.6 / 77.1 / 87.8 |
| WebforAI | 20.0 / 18.6 / 24.1 | 101.0 / 73.3 / 84.1 |

Over 132 programs the time is level with v0.0.51, and 28% less than Node's
(measured on the build of `4e7def32`). Other work on the computer moved single
comparisons by up to 15%: compare Node's own times between runs before you trust
a difference.

Linux ARM64, GitHub runner, plain build of `f6dbf472`, warm JIT off / on / Node:
LinkeDOM 15.3 / 2.8 / 2.2, Defuddle 300 / 80 / 48, WebforAI 161 / 66 / 48. Runners
differ by half between runs, so compare only within one. With the JIT off, warm
LinkeDOM is about a quarter slower there than at `f4607af9`. Nobody has looked
into that yet.

## What Round 89 changed

- **Rooting.** Built-ins that call user code root what they hold with
  `with_host_roots`, `push_host_root` and `held_list`. Do not go back to
  suspending the collector for a whole call (`gc_lock_guard` around user code):
  programs then grew to over 1 GB.
- **Admission.** A built-in that takes memory in proportion to a length admits it
  first and charges the step budget, with and without the JIT.
- **`cfg(jit_native)`** (`crates/zipp-vm/build.rs`) says that a native JavaScript
  tier is compiled in. Use it instead of spelling out architectures. WebAssembly
  compiled by Wasmtime (`wasm-jit`) is independent of it.
- **ARM64 JIT** (`crates/zipp-vm/src/codegen/a64.rs`). The finished x86-64 code of
  a body is translated when it is published. A new `call rax` or `jmp rax` that
  targets compiled code must be marked with `mark_body`; `ZIPP_A64_CHECK=1` finds
  a missing mark. See [the reference](docs/REFERENCE.md#arm64).
- **Helper threads.** Tier O and Tier C make their code on helper threads.
  `ZIPP_NO_OPT_THREAD=1` and `ZIPP_NO_MEM_THREAD=1` turn that off. `ZIPP_JITLOG=1`
  does too, unless `ZIPP_OPT_THREAD=1` is set. A test that counts compiled calls
  has to turn it off.
- **`o[k]` that runs program code** (`note_index_bail`, `jit_index_bail`). After four
  bails a Tier C body is remade with a call behind the fast path. Arrays under a
  number key do not count, or the reducers below are never reached.
- **Declared stacks.** A host that does not call `set_native_stack_bytes` has only
  the depth limit, and endless recursion can overflow a small thread. Tests that
  recurse declare 64 MB.
- **Tables that compiled code indexes** need the same size on every processor: the
  emitted probe checks no bound. One was smaller on ARM64 and was read past its
  end. Tie the size to the shift with a `const` assertion.
- **Exact-shape reducers** (`crates/zipp-vm/src/vm/enum_stream.rs` and others)
  recognise loops by their instructions. A compiler change that adds or moves one
  can switch them off without an error. Their `mechanism_is_not_vacuous` tests
  notice.

## Next, in order

1. **Defuddle.** Warm calls are only level with Node. Look at its short-lived objects
   and closures, mainly css-what's `parseSelector`, and `toMarkdown` (Domino and
   Turndown).
2. **First calls.** LinkeDOM's first call is behind Node.
3. **ARM64 first calls.** Translating the code costs 13 ms in LinkeDOM's first
   run and 51 ms in Defuddle's (`ZIPP_A64_STATS=1`), so LinkeDOM's first call is
   slower than in the interpreter. Translate less, or later. Regular expressions
   and Python have no native code there. On Windows ARM64 the JIT is off by
   default until the whole suite has run with it.
4. **Languages.** PHP `BigInt` paths in the JIT, PHP start-up, inline leaf calls
   in Python, and `bench/rust` before and after the Rust changes.
5. **Wasm.** Superinstructions in the metered interpreter.
6. **Small slowdowns.** `hostile17/async-lived` takes about 12% longer than in v0.0.51
   and `expansion/class-features` 3 to 8%.

## Do not repeat

- Blocking non-atoms from overwriting atoms in `packed_ascii_slots`: WebforAI's
  parser lost 0.68 ms and Defuddle 0.70 ms.
- A larger nursery (`NURSERY_BUDGET_MAX`) or no `nursery_marginal`: worse cache
  use in both apps.
- A profile-guided *size* build of the full JavaScript Wasm module: 56 KB
  smaller, but building strings took 31% longer.
- Keep `p.key_id != 0` declining in `shape_on_true_edge` (`opt/hoist.rs`), the
  sparse scan of `es5_proto_memo_occupied`, and `allow_getter: false` in
  `guard_pure_getter`. The archive says why.

## Measure

Use published binaries or the release workflow's profile-guided builds. A plain
`cargo build --release` is slower and ranks changes differently. Ship `zipp` and
its plugins together: the loader takes the plugins beside the executable first.

```powershell
npm ci --prefix bench/apps
foreach ($app in "defuddle", "webforai", "linkedom") {
    python bench/apps/bench.py --zipp "before=$baseline" --zipp "after=$candidate" `
        --verify-output --imports all --mask 0xFFFF --kinds $app --reps 12 --iters 64
}
```

Clear inherited `ZIPP_*` variables, run on an idle computer and alternate the
engines, as `bench.py` does.

## Profile and test

For symbols without the long link:

```powershell
cargo build --profile profiling --config 'profile.profiling.lto=false' --config 'profile.profiling.codegen-units=16' --target-dir target/prof-fast -p zipp-cli
```

`ZIPP_JITLOG=1`, `ZIPP_PROF_PC=1`, `ZIPP_GCSTATS=1`, `ZIPP_INTERPSTATS=1` and
`ZIPP_ICSTATS=1` work in release builds. `ZIPP_OPT_IR` and `ZIPP_OPT_REJECT` need
`--features zipp-cli/dev-switches`.

Before a commit that touches the engine:

```powershell
$env:RUST_MIN_STACK = '16777216'
cargo test -p zipp-vm
cargo test -p zipp-regress --features utf16,rx-jit   # after a regex change
$env:ZIPP_OPT_DEOPT_EVERY = '7'; cargo test -p zipp-vm --test wave34_fast_paths; Remove-Item Env:ZIPP_OPT_DEOPT_EVERY
$env:ZIPP_GC_STRESS = '1'; cargo test -p zipp-vm --test wave34_fast_paths; Remove-Item Env:ZIPP_GC_STRESS
cargo check -p zipp-vm --no-default-features --features safe-sandbox
cargo check -p zipp-vm --no-default-features --features wasm-lite --target wasm32-unknown-unknown
cargo check -p zipp-vm --target aarch64-pc-windows-msvc --features jit-a64
```

CI, Security and the release build run on GitHub only when they are dispatched.
Python's native tests run only there or with `--features python`. The release
build is the only one that compiles the ARM downloads, and it runs the Wasm
boundary checks on every package. `arm64-native.yml` with `full=true` runs the
native suite and Test262 on ARM64 Linux with the JIT on.
