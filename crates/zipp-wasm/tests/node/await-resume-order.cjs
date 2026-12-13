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
  function start() { work(); seen += 's'; }
  function result() { return seen; }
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
