'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const vm = require('node:vm');
const {Engine} = require(path.resolve(process.argv[2] || path.join(__dirname, 'pkg'), 'zipp_wasm.js'));

// Cross the inline resume budget twice, then interleave a second activation
// and a queued reaction. Both the first await and every queued job must yield.
const source = `
  let seen = '';
  async function other() { seen += 'a'; await null; seen += 'b'; }
  async function work() {
    let sum = 0;
    for (let i = 0; i < 2200; i++) sum += await i;
    seen += sum;
    other();
    Promise.resolve().then(() => { seen += 'p'; });
    const x = await 'x';
    seen += x;
    const y = await Promise.resolve('y');
    seen += y;
  }
  let total = 0;
  async function add(n) {
    for (let i = 0; i < n; i++) total += await i;
  }
  function start() {
    work();
    add(1301);
    Promise.resolve().then(() => { seen += total; total = 42; });
    seen += 's';
  }
  function result() { return seen + '|' + total; }
`;
const context = vm.createContext({}, {microtaskMode: 'afterEvaluate'});
vm.runInContext(source + ';start()', context);
const expected = vm.runInContext('result()', context);
const engine = new Engine();
try {
  engine.initScript(source);
  engine.callFunction('start', []);
  assert.equal(engine.callFunction('result', []), expected);
} finally {
  engine.dispose();
  engine.free();
}

// Local and direct global accumulators have different costs. Determine the
// fixed overhead with a single iteration before any prefix can be folded.
function checkReduction(src, n, budget, exhaust = false) {
  const e = new Engine();
  try {
    const init = e.initScript(src);
    assert.ok(!init?.error, init?.error);
    assert.equal(e.setInstructionBudget(budget), true);
    const start = () => e.callFunction('start', [n]);
    if (exhaust) {
      assert.throws(start);
      assert.equal(e.lastErrorKind(), 'resource');
      assert.equal(e.renewInstructionBudget(), false);
      return;
    }
    start();
    const steps = e.resourceUsage().stepsUsed;
    assert.equal(e.renewInstructionBudget(), true);
    assert.equal(e.callFunction('result', []), 0.25 + n * (n - 1) / 2);
    return steps;
  } finally {
    e.dispose();
    e.free();
  }
}

for (const [mode, step] of [['local', 5], ['global', 7], ['sync', 6]]) {
  const src = `"use strict";
    let globalSum = 0.25;
    ${mode === 'sync' ? '' : 'async '}function reduce(n) {
      ${mode === 'local' ? 'let localSum = 0.25;' : ''}
      for (let i = 0; i < n; i++)
        ${mode === 'local' ? 'localSum' : 'globalSum'} += ${mode === 'sync' ? '' : 'await '}i;
      ${mode === 'local' ? 'globalSum = localSum;' : ''}
    }
    function start(n) { reduce(n); }
    function result() { return globalSum; }
  `;
  const fixed = checkReduction(src, 1, 100) - step;
  for (const n of [17, 1025, 1026, 14003]) {
    const exact = fixed + n * step;
    assert.equal(checkReduction(src, n, exact), exact);
    checkReduction(src, n, exact - 1, true);
  }
  for (const budget of [65535, 65536, 65537]) {
    checkReduction(src, 14003, budget, true);
  }
}
