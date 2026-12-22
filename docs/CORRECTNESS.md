# Correctness and language coverage

The [v0.0.50 release checks](https://github.com/f2i-com/zipp.org/actions/runs/49437782021)
ran the unmodified core Test262 corpus at revision
`2e58f87d8350ad51224617a041c6e041d52f8444` (11 November 2026).
The core run includes staging tests. It passed **96,563 of 96,564**
executions (99.999%), with one expected failure and no skips.
The separate DateTimeFormat run passed all 492 ECMA-402 tests in that group.

| Validation profile | Passed | Failed | Skipped |
| --- | ---: | ---: | ---: |
| Original pinned core Test262 | 96,563 | 1 | 0 |
| Original DateTimeFormat ECMA-402 tests | 492 | 0 | 0 |

The one failure, `annexB/language/function-code/block-decl-func-skip-arguments.js`
in sloppy mode, asserts ES2017 wording that ES2018 deleted
([tc39/test262#5113](https://github.com/tc39/test262/issues/5113)); current Node
fails it too, and local regression tests cover the current semantics. It is the
only entry in the [expected-failure manifest](../tools/test262-expected-failures.txt):
the gate fails on any other failure, on an entry that starts passing, and on a
skip. The previous pin needed five test corrections and a second, patched run;
upstream has since fixed the Error-harness and immutable-buffer
inconsistencies four of them addressed, so that profile is retired. The German
formatting failures are fixed in the VM without test changes. Passing the
DateTimeFormat shard does not establish complete ECMA-402 coverage or universal
ICU parity.

## JavaScript checks for v0.0.50

Save these checks as `check.js` and run `zipp js check.js`. They also run
inside the [Full and Lite modules](PROFILES.md#browser-downloads).

### Retaining strings

Repeated appends can keep intermediate strings alive. ZIPP now compacts
small fragments during construction. This check keeps all 440 strings
alive and reads their lengths after construction. It needs no extra
`charCodeAt(0)` call to flatten them before storage.

```js
const saved = [];
for (let i = 0; i < 440; i++) {
  let text = "";
  for (let j = 0; j < 5000; j++) {
    text += "A".charAt(0) + "A".charAt(0);
  }
  saved.push(text);
}
console.log(saved.length, saved[439].length); // 440 10000
```

### Sorting a single value

With only one value, the default sort never needs to compare it. Both
methods now preserve the Symbol without trying to convert it to a string.

```js
const key = Symbol("key");
console.log([key].sort()[0] === key, [key].toSorted()[0] === key); // true true
```

### Encoding a byte range

For binary data, use the [built-in Base64 methods](../crates/zipp-wasm/README.md#encoding-binary-data-in-javascript).
A subarray lets the encoder skip padding bytes in the backing buffer.

```js
const data = new Uint8Array([0, 65, 66, 67, 255]);
const encoded = data.subarray(1, 4).toBase64();
console.log(encoded, Uint8Array.fromBase64(encoded).length); // QUJD 3
```

## Conformance history

Moving the pin found 236 executions the engine failed: the new stage 4
`Iterator.prototype.chunks`, `windows` and `includes`, the `take`/`drop` limit
bound, `Promise.try`'s unwrapped result and the test host's module-source
prototype. All are fixed; the iterator and Promise.try regression tests run in
every tier and under GC stress.

The 26 October 2026 pin (`0b4e0812`, one commit later) expects a DataView's
`byteLength` and `byteOffset` to read 0 once its buffer is detached or shrinks
beneath it, as a typed array's do (tc39/ecma262#3972, which has consensus).
The engine threw a `TypeError` there, failing 12 executions; it now answers
0, and the old pin's two detached-buffer tests, merged into one, leave the
corpus two executions smaller.

The 11 November 2026 pin (`2e58f87d`, +23 upstream commits, +336 core
executions and +2 DateTimeFormat executions) surfaced 18 new failures across
three spec edges: `break`/`continue` labels named `arguments`/`eval` in strict
mode (and class elements/static blocks), dangling `T`/`t` time designators in
`Temporal.Duration.from` (`"P1DT"`, `"PT"`), and generator-backed iterator
helpers (`map`, `filter`, `take`, `drop`, `flatMap`, `concat`) transitioning to
`completed` on abrupt completion. All 18 are fixed with local regression tests.

The [12 September 2026 correctness audit](archive/audits/2026-09-12-correctness.md)
recorded an earlier **95,939 / 95,942** result against corpus `defaaf1571`.
That older corpus has a different execution count. The audit tightened negative-test scoring and fixed 42
executions previously counted as passes despite reporting the wrong error type.
The runner's `--expected-failures` option now rejects unexpected failures, stale
expectations and skips; `--json` records the engine and corpus identities.
The former errored-module-cycle and deferred top-level-await failures are fixed.

The [deep follow-up audit](archive/audits/2026-09-12-follow-up.md) then exercises
re-entrant buffer operations, strict numeric coercion, Promise capabilities,
temporary GC roots, live collection iteration, weak references/finalization,
compiler metadata boundaries and hostile browser-host exceptions. Its focused
regressions run in both the ordinary and safe-sandbox profiles, and its weak
reference/finalization Test262 shards pass 603 of 603 executions.

## Test strategy and language coverage

The standing correctness strategy compares default JIT, interpreter-only,
forced-JIT, and majors-only-GC modes. A tier-differential fuzzer also generates
self-checking programs and compares Node, the interpreter, and tier-forcing
switches; benchmarks alone are never treated as proof of language correctness.

ES2015–ES2025 is essentially complete, including:

- classes, private elements, static blocks, and all eight decorator kinds;
- generators, async generators, promises, iterator helpers, and explicit
  resource management;
- 12 TypedArray kinds including `Float16Array`, `DataView`, shared memory, and
  atomics;
- `BigInt`, `Proxy`/`Reflect`, modern regular expressions, and `Temporal` with
  fifteen calendars;
- ES modules, dynamic/typed/deferred/source-phase imports, and top-level await;
- `eval`, `Function`, `ShadowRealm`, and browser-oriented embedding APIs (the
  WASM host SDK structured-clones data across its Worker boundary; guest code
  has no `structuredClone` global).

Code made by `eval` and `Function` is kept until its VM is dropped. A repeat of
the same `eval` runs the code already made, up to 4,096 sources of 1 KB each; a
program that evaluates an endless series of different sources grows by about
1 KB for each.

DateTimeFormat ships CLDR 48 data for `en`/`en-US`, `de`/`de-DE`, `ja`/`ja-JP`,
`zh`/`zh-CN` and `ar-EG`. Other Intl services
currently ship English locale data only. The detailed support notes and durable
architecture reference live in [`docs/REFERENCE.md`](REFERENCE.md).
