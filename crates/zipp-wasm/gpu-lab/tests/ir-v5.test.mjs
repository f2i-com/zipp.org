import test from 'node:test';
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {createRuntime} from '../src/runtime.mjs';
import {validateProgram, VERSION_FIVE_OPS} from '../src/graph.mjs';
import {nextToken} from '../src/kernel-math.mjs';
import {decodeQ4K, decodeQ6K} from '../src/quant.mjs';
import {generationCases, quantized, selfFedSession} from './llm-cases.mjs';

const wasmBytes = await readFile(new URL('../wasm/kernels.wasm', import.meta.url));
const cpu = await createRuntime({backend: 'cpu-js'}), wasm = await createRuntime({backend: 'wasm', wasmBytes});
const input = (id, data, shape = [data.length]) => ({id, op: 'input', shape, data: Float32Array.from(data)});
const code = expected => error => error.code === expected;
const chosen = async (logits, recent, settings) => (await cpu.execute({version: 5, nodes: [input(0, logits), input(1, recent), input(2, settings),
  {id: 3, op: 'next_token', a: 0, b: 1, c: 2}], outputs: [{name: 'token', id: 3}]})).outputs.token.data[0];

test('version 5 adds take_rows and next_token, the same on cpu-js and wasm', async () => {
  assert.deepEqual([...VERSION_FIVE_OPS], ['take_rows', 'next_token']);
  for (const [name, program] of generationCases()) {
    const a = (await cpu.execute(program)).outputs, b = (await wasm.execute(program)).outputs;
    for (const key of Object.keys(a)) assert.deepEqual(b[key].data, a[key].data, name);
  }
});
test('take_rows reads a table as values or as blocks, and only by indices it was given', async () => {
  for (const [dtype, decode] of [['q4_k', decodeQ4K], ['q6_k', decodeQ6K]]) {
    const {blocks} = quantized(dtype, 5 * 256, 3), all = new Float32Array(5 * 256); decode(blocks, 0, 5 * 256, all);
    const program = {version: 5, nodes: [{id: 0, op: 'input', shape: [5, 256], dtype, data: blocks}, input(1, [4, 0]), {id: 2, op: 'take_rows', a: 0, b: 1}], outputs: [{name: 'r', id: 2}]};
    assert.deepEqual((await cpu.execute(program)).outputs.r.data, [...all.subarray(4 * 256), ...all.subarray(0, 256)]);
    program.nodes[1] = input(1, [5, 0]);
    assert.throws(() => validateProgram(program), code('NUMBER'));
  }
  const table = input(0, [1, 2, 3, 4], [2, 2]), take = {id: 2, op: 'take_rows', a: 0, b: 1}, outputs = [{name: 'r', id: 2}];
  for (const index of [input(1, [0, 1], [2, 1]), input(1, [0.5]), input(1, [-1])])
    assert.throws(() => validateProgram({version: 5, nodes: [table, index, take], outputs}), error => ['SHAPE', 'NUMBER'].includes(error.code));
  // An index is an input: nothing else says its values are whole and in range.
  assert.throws(() => validateProgram({version: 5, nodes: [table, input(1, [0]), {id: 2, op: 'neg', a: 1}, {id: 3, op: 'take_rows', a: 0, b: 2}], outputs}), code('NUMBER'));
});
test('a carried index comes from a next_token over no more tokens than the table has rows', () => {
  const build = (rows, op) => ({version: 5, nodes: [input(0, Array(rows * 2).fill(1), [rows, 2]), {id: 1, op: 'input', shape: [1], carry: 'token'},
    {id: 2, op: 'take_rows', a: 0, b: 1}, input(3, [1, 2, 3, 4, 5, 6, 7, 8], [2, 4]), {id: 4, op: 'matmul', a: 2, b: 3}, input(5, [-1]), input(6, [0, 0, 1, 1, 0]),
    op ?? {id: 7, op: 'next_token', a: 4, b: 5, c: 6}], outputs: [{name: 'token', id: 7}]});
  assert.equal(validateProgram(build(4), {}, {session: true}).nodes[1].indexBound, 4);
  assert.throws(() => validateProgram(build(3), {}, {session: true}), code('NUMBER'));
  assert.throws(() => validateProgram(build(4, {id: 7, op: 'neg', a: 1}), {}, {session: true}), code('NUMBER'));
});
test('next_token: its settings in their order, and what it does with values that are none', async () => {
  assert.equal(await chosen([0.5, 3, 2.9], [-1], [0, 0, 1, 1, 0]), 1);
  assert.equal(await chosen([0.5, 3, 2.9], [1, 1, -1], [0, 0, 1, 1.1, 0]), 2, 'a token seen twice is penalised once');
  assert.equal(await chosen([4, 3, 2, 1], [-1], [1, 2, 1, 1, 0.9999]), 1, 'top-k is the only cut');
  assert.equal(await chosen([4, 3, 2, 1], [-1], [50, 4, 0.6, 1, 0.9999]), 0, 'the nucleus is measured before the temperature');
  assert.equal(await chosen([4, 3, 2, 1], [-1], [50, 4, 0.7, 1, 0.9999]), 1);
  for (const bad of [NaN, Infinity, -Infinity]) assert.equal(nextToken(Float32Array.of(1, bad, 2), [-1], [0, 0, 1, 1, 0]), -1);
  for (const nodes of [[input(0, [1, 2, 3, 4], [2, 2]), input(1, [-1]), input(2, [0, 0, 1, 1, 0])], [input(0, [1, 2]), input(1, [-1]), input(2, [0, 0, 1])]])
    assert.throws(() => validateProgram({version: 5, nodes: [...nodes, {id: 3, op: 'next_token', a: 0, b: 1, c: 2}], outputs: [{name: 'token', id: 3}]}), code('SHAPE'));
});
test('a session feeds itself: eight steps in a run are eight runs of one', async () => {
  for (const rt of [cpu, wasm]) for (const settings of [[0, 0, 1, 1.4, 0], [1, 30, 0.9, 1.2, 0.7]]) {
    const spec = selfFedSession(), said = [], start = {token: 3, recent: [3, -1, -1, -1]};
    const steps = Array.from({length: 8}, (_, i) => spec.step(i, settings, i === 0 ? start : undefined));
    for (const runs of [[steps], steps.map(s => [s])]) {
      const session = await rt.prepare(spec.program), tokens = [];
      for (const run of runs) for (const step of (await session.run(run, {readback: ['token']})).steps) tokens.push(step.outputs.token.data[0]);
      session.dispose(); said.push(tokens);
    }
    assert.deepEqual(said[0], said[1], rt.backend); assert.ok(new Set(said[0]).size > 3, `${said[0]}`);
  }
});
