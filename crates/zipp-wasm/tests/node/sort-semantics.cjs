// Ordering contracts exercised by the size-reduced compiler and shared
// TypedArray sorter. Run against any variant through pkg-redirect.cjs.
'use strict';
const assert = require('node:assert/strict');
const { Engine, zippProfile } = require('./pkg/zipp_wasm.js');
const engine = new Engine();
try {
  engine.initScript(`
    function check(value, name) { if (!value) throw new Error(name); }
    // Include equal decimal strings, a NUL after a prefix, and keys that
    // first differ beyond the eighth byte. Mixed equal keys stay stable.
    const keys = [1, '1', 10, '10', '1\\u0000', 0, -1, -10, 11, 2, -2,
      1234567891, 1234567890, -2147483648, 2147483647, 123456789, '1234567890'];
    const show = x => typeof x === 'string' ? '[' + x.replace('\\u0000', '!') + ']' : x;
    const order = '-1,-10,-2,-2147483648,0,1,[1],[1!],10,[10],11,123456789,1234567890,[1234567890],1234567891,2,2147483647';
    check(keys.toSorted().map(show).join() === order, 'toSorted integer prefixes');
    check(keys.sort().map(show).join() === order, 'sort integer prefixes');
    function key(x) { return Number.isNaN(x) ? 'nan' : Object.is(x, -0) ? '-0' : String(x); }
    for (const method of ['sort', 'toSorted']) {
      const symbol = Symbol('only');
      const poison = { toString() { throw new Error('unexpected conversion'); } };
      for (const value of [symbol, poison]) {
        check([value][method]()[0] === value, method + ' singleton');
        const sparse = [, undefined, value, undefined];
        const sorted = sparse[method](undefined);
        check(sorted.length === 4 && sorted[0] === value && sorted[1] === undefined &&
          sorted[2] === undefined && (2 in sorted), method + ' single defined value');
        check(method === 'sort' ? sorted === sparse && !(3 in sorted)
          : sorted !== sparse && (3 in sorted) && !(0 in sparse) && sparse[2] === value,
          method + ' preserves hole semantics');
      }
      let threw = false;
      try { [symbol, undefined, 1][method](); } catch (e) { threw = e instanceof TypeError; }
      check(threw, method + ' compared Symbol throws');
      check([undefined, symbol, 1][method](() => 0)[0] === symbol, method + ' custom comparator');
      const input = new Float64Array([NaN, 2, -0, 0, -3, NaN]);
      const result = input[method]();
      check(Array.from(result, key).join(',') === '-3,-0,0,2,nan,nan', method + ' numeric');
      check(method === 'sort' ? result === input : Number.isNaN(input[0]) && result !== input, method + ' identity');
      // Supply raw NaNs of both signs without first converting them to JS Numbers.
      const storage = new Float64Array([77, 0, Infinity, 0, -0, 0, -Infinity, 0, -0, 88]);
      const raw = new BigUint64Array(storage.buffer);
      raw[1] = 0xfff8000000000042n;
      raw[5] = 0x7ff0000000000001n;
      const portion = new Float64Array(storage.buffer, 8, 8);
      const ordered = portion[method]();
      check(Array.from(ordered, key).join() === '-Infinity,-0,-0,0,0,Infinity,nan,nan', method + ' Float64 offset');
      const bits = new BigUint64Array(ordered.buffer, ordered.byteOffset, ordered.length);
      check(bits[6] === 0x7ff8000000000000n && bits[7] === bits[6], method + ' canonical NaNs');
      check(storage[0] === 77 && storage[9] === 88, method + ' sentinels');
      if (method === 'toSorted') {
        check(ordered.buffer !== storage.buffer && raw[1] === 0xfff8000000000042n &&
          raw[5] === 0x7ff0000000000001n, 'toSorted preserves raw input');
      }
      const ties = new Int32Array([21, 11, 22, 12])[method]((a, b) => Math.floor(a / 10) - Math.floor(b / 10));
      check(Array.from(ties).join(',') === '11,12,21,22', method + ' stable ties');
      const visits = [];
      new Int32Array([3, 1, 2])[method]((a, b) => {
        visits.push(a + ':' + b);
        return { valueOf() { visits.push('coerce'); return a - b; } };
      });
      // Which pairs are compared is the engine's choice. Each result is
      // converted before the next call.
      check(visits.length >= 4 && visits.length % 2 === 0 &&
        visits.every((v, i) => (v === 'coerce') === (i % 2 === 1)), method + ' callback order');
      const marker = {};
      let caught = false;
      try { new Int32Array([2, 1])[method](() => ({ valueOf() { throw marker; } })); }
      catch (e) { caught = e === marker; }
      check(caught, method + ' abrupt coercion');
      for (const C of [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array,
                       Uint16Array, Int32Array, Uint32Array, Float16Array,
                       Float32Array, Float64Array]) {
        check(Array.from(new C([12, 2, 0, 4])[method]()).join(',') === '0,2,4,12', method + ' ' + C.name);
      }
      // Check that 64-bit values retain their full precision.
      for (const C of [BigInt64Array, BigUint64Array]) {
        const big = new C([4611686018427387904n, 4n, 2305843009213693952n, 0n])[method]();
        check(Array.from(big, String).join(',') === '0,4,2305843009213693952,4611686018427387904', method + ' BigInt order');
      }
    }
    const log = [];
    function dec(value, context) { log.push(context.name); }
    class Decorated {
      @dec field1;
      @dec method1() {}
      @dec static fieldS1;
      @dec static methodS1() {}
      @dec field2;
      @dec static methodS2() {}
      @dec method2() {}
      @dec static fieldS2;
    }
    check(log.join(',') === 'methodS1,methodS2,method1,method2,fieldS1,fieldS2,field1,field2', 'decorator groups');
    print('ordering contracts passed');
  `);
  assert.deepEqual(engine.takeOutput(), ['ordering contracts passed']);
} finally { engine.dispose(); engine.free(); }

// Fill through a byte view so setup does not box the 64-bit words. Every
// element exceeds the immediate BigInt range. The subview leaves a guard
// word at both ends. Charge only the new backing store for toSorted.
for (const method of ['sort', 'toSorted']) {
  for (const kind of ['BigInt64Array', 'BigUint64Array']) {
    const vm = new Engine();
    try {
      const bytes = 4096 * 8;
      vm.initScript(`
        const raw = new Uint8Array(${bytes} + 16);
        const input = new ${kind}(raw.buffer, 8, 4096);
        raw.fill(0x61, 8, raw.length - 8);
        for (let i = 15; i < raw.length - 8; i += 16) raw[i] = 0xe1;
        let sorted;
        function run() { sorted = input.${method}(); return sorted.length; }
        function check() {
          const view = new Uint8Array(sorted.buffer, sorted.byteOffset, sorted.byteLength);
          return [raw[7], view[7], view[view.length - 1], raw[raw.length - 1]].join();
        }
      `);
      const before = vm.resourceUsage().heapBytes;
      assert.equal(vm.callFunction('run', []), 4096);
      const extra = vm.resourceUsage().heapBytes - before;
      const destination = method === 'sort' ? 0 : bytes;
      assert.ok(extra <= destination + 8192, `${kind}.${method} allocated ${extra} guest bytes`);
      assert.equal(vm.callFunction('check', []),
        kind === 'BigInt64Array' ? '0,225,97,0' : '0,97,225,0');
    } finally { vm.dispose(); vm.free(); }
  }
}

// Each merge of two equal, sorted runs consumes the left run first.
// That gives n / 2 comparisons per level and two ticks per comparison.
// Measure the fixed cost on a singleton, which never calls the comparator.
function numericSort(n, budget, exhausted = false, interleave = false) {
  const vm = new Engine();
  try {
    vm.initScript(`
      const a = Array.from({length: ${n}}, (_, i) =>
        ${interleave} ? (2 * i) % ${n} + (i >= ${n / 2} ? 1 : 0) : i);
      function sortNumbers() {
        a.sort((x, y) => x - y);
        return a[0] + a[a.length - 1];
      }
    `);
    assert.equal(vm.setInstructionBudget(budget), true);
    const call = () => vm.callFunction('sortNumbers', []);
    if (exhausted) {
      assert.throws(call);
      assert.equal(vm.lastErrorKind(), 'resource');
      assert.equal(vm.renewInstructionBudget(), false);
    } else {
      assert.equal(call(), n - 1);
      return vm.resourceUsage().stepsUsed;
    }
  } finally { vm.dispose(); vm.free(); }
}
const fixed = numericSort(1, 100);
for (const n of [2, 8, 8192]) {
  // A long array is sorted in a copy, and copying 64 elements is a step.
  const exact = fixed + n * Math.log2(n) + (n < 8192 ? 0 : n / 64);
  assert.equal(numericSort(n, exact), exact);
  numericSort(n, exact - 1, true);
}
// Two sorted halves containing the evens and odds require n - 1
// comparisons in the final merge, instead of n / 2. Test with room
// to batch all comparisons and with a stop in the very last pair.
for (const n of [32, 128, 1024]) {
  const exact = fixed + n * Math.log2(n) + n - 2;
  assert.equal(numericSort(n, exact + 100, false, true), exact);
  assert.equal(numericSort(n, exact, false, true), exact);
  numericSort(n, exact - 1, true, true);
}
// Stop on both sides of a heap poll while inside the comparison loop.
for (let budget = 65533; budget <= 65539; ++budget) numericSort(8192, budget, true);

if (JSON.parse(zippProfile()).languages.includes('python')) {
  // More than 32 candidates, mixing immediate and allocating integers, with
  // repeated constants and negatives. Hoisting must preserve the result even
  // when it reaches its register budget partway through the priority groups.
  const terms = Array.from({ length: 40 }, (_, i) => i % 2 ? BigInt(i) : (1n << 65n) + BigInt(i));
  terms.push(-7n, -((1n << 70n) + 1n), terms[0]);
  const expected = terms.reduce((a, b) => a + b, 0n) * 3n;
  const py = new Engine();
  try {
    py.initSource(`def f():\n    total = 0\n    for i in range(3):\n        total += ${terms.join(' + ')}\n    return total\nprint(f())\n`, 'python');
    assert.deepEqual(py.takeOutput(), [String(expected)]);
  } finally { py.dispose(); py.free(); }
}
console.log('stable grouping and TypedArray ordering passed');
