'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const {Engine} = require(path.resolve(process.argv[2] || path.join(__dirname, 'pkg'), 'zipp_wasm.js'));
const source = ['builtin_subclass_payloads', 'builtin_subclass_identity']
  .map(name => fs.readFileSync(path.resolve(__dirname, '../../../zipp-vm/tests/fixtures', name + '.js'), 'utf8'))
  .join('\n');
const expected = [];
vm.runInNewContext(source, {console: {log: value => expected.push(String(value))}}, {microtaskMode: 'afterEvaluate'});
const e = new Engine();
try { e.initScript(source); assert.deepEqual(e.takeOutput(), expected); }
finally { e.dispose(); e.free(); }
console.log('intrinsic subclass copies, resizable views and user-constructor identity match Node');
