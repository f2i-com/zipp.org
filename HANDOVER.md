# ZIPP performance handover

The goal is to beat Node.js on the unmodified [application suite](bench/apps/README.md)
(LinkeDOM, Defuddle, WebforAI): first call, warm calls and whole process. Check
Python, PHP, Rust and Lua when you change shared VM code.

Round 92 (25 December 2026) followed v0.0.54: speed work on classes, `async` code,
iterators and arrays, and wrong results that v0.0.54 also gave. The Round 88
measurements and experiments are in [the archive](docs/archive/HANDOFF-round88.md).

v0.0.56 followed on the same day. v0.0.55 ran the inner loops of a function that
runs once out of memory, up to three times slower, wherever the optimizing tier
might have taken the function later (`Jit::regions_first`). Neither `bench/apps` nor
the small programs hold such a loop, `bench/rust/mandelbrot.rs` does: run
`bench/rust/bench.py` against the last release before every release.

v0.0.57 (29 December 2026, Round 93) made four things faster: functions assigned to
a class's prototype (`Vm::class_live_method`), sloppy methods on objects without a
shared layout (`heap::object_tags`), array callbacks given by name (`opt::callback_at`)
and arrow callbacks that read a property, whose closure is not made any more
(`op_allows_virt_fs`). Keeping ready-made objects over a minor collection was tried
again, did not help the applications and was dropped. The measurements below are
older. Time a build against a copy of itself first: on a busy computer two identical
builds differed by up to 7%.

v0.0.58 (30 December 2026) changes no engine code but PHP's database errors
(`lang/php/runtime/db.js`; `php_with_sql` in `tests/php_backend.rs` attaches a stand-in
database). The rest of it is the GPU lab and the model plugins.

## Where things stand

Windows x86-64, lower quartile in milliseconds over 64 (LinkeDOM) or 32 processes
per engine, release build of `9517b275` against v0.0.54:

| App | Warm v0.0.54 / now / Node | First v0.0.54 / now / Node |
| --- | --- | --- |
| LinkeDOM | 0.88 / 0.84 / 0.91 | 8.4 / 8.1 / 5.8 |
| Defuddle | 29.5 / 27.7 / 27.7 | 85.1 / 86.1 / 90.5 |
| WebforAI | 21.7 / 22.1 / 28.0 | 78.2 / 80.0 / 87.0 |

Over 100 calls Defuddle takes 1.05 times Node's time. 113 smaller programs take 4%
less time than v0.0.54: `push` 54% less, `class-features` 43%,
`destructuring-spread` 27%, `await-sustained` 16%, `numbers-format-parse` 15%.
`long/object` takes 7% longer, in the profile-guided build only. The 36 small Python
programs are back at the speed of v0.0.53. Other work on the computer moved single
comparisons by up to 30%: repeat a difference before you trust it.

Linux ARM64, GitHub runner, built as released, `9517b275` against v0.0.54, median
in milliseconds:

| App | Warm v0.0.54 / now / Node | First v0.0.54 / now / Node |
| --- | --- | --- |
| LinkeDOM | 1.35 / 1.24 / 1.37 | 10.5 / 10.4 / 6.4 |
| Defuddle | 33.1 / 32.3 / 28.2 | 89.0 / 89.4 / 84.7 |
| WebforAI | 37.2 / 37.3 / 32.7 | 100.1 / 101.6 / 85.4 |

Runners differ by half between runs, so compare only within one:
`gh workflow run arm64-native.yml --ref dev -f compare=<full commit id>`.

## What Round 92 changed

- **Leaving loops with a label.** `break` and `continue` out of nested `for...of`
  loops go through a block behind the loop, so the body's `finally` runs first and
  an error from `return()` is not caught by the loop's own body (v0.0.54 could loop
  for ever there). `tests/labelled_exits.js` and `tests/for_await_exits.js`.
- **Private names** are spelled `@@#x` inside the engine, apart from the property
  `"#x"`. Members of a class's first evaluation live in the object's own map and are
  read by slot; a class evaluated again keeps them aside.
- **Class stamps.** Compiled code checks a stamp of the one class it uses
  (`Vm::class_epochs`), not a counter that every new class moves.
- **Objects that never leave a function** are kept in registers
  (`ZIPP_NO_OPT_LOCAL_OBJECTS=1`). They are made when compiled code gives up.
- **Async.** `start_async` runs the body at once and makes the activation at the first
  real `await`. A `for await` step runs its jobs in place when none is waiting
  (`async_iter_op`).
- **Arrays in Tier O.** Loops over arrays, `push`, `pop`, appends and callbacks that
  change nothing are written into the function (`ZIPP_NO_OPT_ARRAY_FNS=1`,
  `ZIPP_NO_OPT_CALLBACK_INLINE=1`). A loop with a hand-written vector form still
  belongs to its region (`Jit::has_kernel_region`).
- **Remembered built-ins.** A method call site remembers the built-in it found
  (`vm/engine/native_site.rs`), and `hasOwnProperty`, `toString.call` and the number
  tests answer without writing the frame (`vm/engine/native_ask.rs`).
- **Constructors that forward** `super(...args)` are built as one straight body with
  their parents (`vm/engine/ctor_flat.rs`, `ZIPP_NO_FLAT_REST=1`).

Rules that came out of its bugs:

- An operation of Tier O that writes its frame state after a call must be listed in
  `Op::state_after_call`, and one whose slow path calls out in `d3_op_makes_call`.
- What a value was converted to for one operator is no fact about the value: only an
  operator that converts the same way may use it.
- A plain store to an existing data property does not move the object's version. A
  remembered lookup has to read the slot again.
- `ZIPP_OPT_DEOPT_EVERY=17 ZIPP_JIT_THRESHOLD=2` finds what the test suite does not.
- A test that counts how often a mechanism ran depends on the garbage its program
  makes. `shell_cell` needed new phases when `for...in` stopped making lists.
- On ARM64 a region is made on a helper thread, so where it takes a loop over differs
  from run to run. A test that fails there once in twenty runs is still a fault:
  repeat it with core dumps on before you call it flaky.

## What Round 91 changed

- **Elements in Tier O** (`ZIPP_NO_OPT_TA_LANE=1` turns it off). Typed arrays, plain
  arrays and `DataView` are read and written by the optimised code itself: address
  and length are looked up once and hoisted. A loop that such a loop encloses waits
  for its body instead of becoming a region.
- **Arrays that change kind.** An element access is compiled for the one kind it
  met. When it meets another it gives up only that (`ELEM_KIND_BIT`), and such
  evictions do not count towards `ALL_SITES`, which makes a whole body slow.
- **Vector loops stay in regions** (`vector_loop_shape`). Products and sums over
  `Float32Array` and `Float64Array` run several elements at a time there. Tier O
  has no such code, and when it took those loops first WebforAI ran at a third of
  its speed.
- **Constructors in Tier O** (`ZIPP_NO_OPT_CTOR_INLINE=1`). The bodies are written
  into the caller, the fields stay plain values, and the instance is allocated at
  the end. Everything held there must be safe to run again, because a failed guard
  runs the whole `new` as a call. A write a constructor makes to anything else is
  held back until the instance exists, so nothing between the two may read it.
- **Static members** (`vm/engine/statics.rs`, `ZIPP_NO_OPT_STATICS=1`). The slot is
  found at compile time and guarded by the class and the version of its statics.
  Overwriting a static that holds a function has to step the version.
- **Narrowed numbers.** An element that is read straight as an int32 must stay whole
  when a frame state other than the operation's own holds it: the interpreter may
  continue with a function that is not the built-in one.
- **Serde in the Rust plugin** (`lang/rust/frontend/serde.rs`, `runtime/serde.js`).
  JSON is read and written by type descriptors. Functions that take a `Deserializer`
  or `Serializer` get an object with its methods, and generic ones are compiled for
  each JSON type. `tests/rust_programs/*.txt` is the output of rustc with the real
  crates. A new runtime file must also be listed in
  `plugins/zipp-lang-rust/build.rs`.

## What Round 90 changed

- **v0.0.52 loses array elements** (`d1960eaa`). `jit_set_prop_miss` stores a plain
  array's `length` itself, and the loop compiler went on with the length it had
  pinned. Anything a helper may change about a pinned array has to end in
  `emit_cross_refetch_ta`.
- **Bodies for running loops** (`codegen/opt/osr.rs`, `vm/opt_osr.rs`). A loop that
  runs long gets a Tier O body of its own. On entry it clears the window registers
  it writes (`release_loop_entry`): they are roots, and an old list node there
  keeps the whole list alive. Strict loops that add to a global stay in their
  region, which keeps the global in a register.
- **Class members** that differ by receiver, `super` getters, setters and methods
  are inlined in Tier O (`ic_class_arms`, `guard_super`).
- **Generators and async functions** compile (`ZIPP_NO_JS_GEN_JIT=1` and
  `ZIPP_NO_ASYNC_JIT=1` turn that off).
- **Tests.** Scripts that run compiled code declare their stack, because a debug
  build overflows a test thread's 2 MB. `RUST_MIN_STACK` hides that locally. When
  a tier starts to inline what a unit test watches, the test can pass for the
  wrong reason: remove the fix and see it fail.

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

1. **Defuddle.** It throws away about 156,000 objects per call, mostly arrays,
   closures and cells of the selector compiler (css-what's `parseSelector`,
   css-select's `compileToken`); the collector takes 2.3 ms of 24. The generic
   property and call stubs cost as much. A property set on a new function takes
   55 ns, and Defuddle does that 4,000 times per call.
2. **First calls.** LinkeDOM's first call is behind Node.
3. **ARM64.** Warm calls take 0.9 to 1.15 times Node's time and first calls 1.05 to
   1.6 times. Most of the translation runs on the helper threads now
   (`ZIPP_A64_STATS=1`). Regular expressions
   and Python have no native code there. On Windows ARM64 the JIT is off by
   default until the whole suite has run with it.
4. **Languages.** PHP `BigInt` paths in the JIT, PHP start-up, inline leaf calls
   in Python, and `bench/rust` before and after the Rust changes.
5. **Wasm.** Superinstructions in the metered interpreter.
6. **Benchmarks behind Node.** Of 108 programs these take more than 1.1 times
   Node's time, whole process: `old-to-young` 1.7, `generators-iterators` 1.5,
   `regex-unicode-sticky` and `large-heap-churn` 1.2, `recursion-shapes`,
   `class-features` and `numbers-format-parse` 1.15. Wrappers such as
   `(...args) => f(...args)` take 8 times Node's time.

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

Run it after every change to the compiler: the small benchmarks did not show that
WebforAI had become three times slower.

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

Run Test262 before you push a change to the JIT. It takes about four minutes and
found the lost elements:

```powershell
python tools/run_test262.py --t262 $test262 --zipp $zipp --jobs 14 --timeout 120 `
    --expected-failures tools/test262-expected-failures.txt
```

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
