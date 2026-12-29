/**
 * What a language model's graph is made of, in the forms the model plugins
 * write it (model-plugins/plugins/qwen3, gpt-neo): RMSNorm, attention around
 * its permutes, a carried cache written at a fed one-hot column, and a row or
 * two through a large matrix. A backend may compute any of these its own way
 * (src/backends/webgpu-llm.mjs); every backend has to give the same answer.
 */
import {builder, seeded} from './ml-cases.mjs';
import {decodeQ4K, decodeQ6K, FORMATS} from '../src/quant.mjs';

/** Blocks of `dtype` for `values` weights, and the float32 values they hold. */
export function quantized(dtype, values, seed) {
  const {bytes, block} = FORMATS[dtype], count = values / block, w = new Uint8Array(count * bytes);
  let state = seed >>> 0;
  const next = () => (state = (Math.imul(state, 1664525) + 1013904223) >>> 0) >>> 11;
  for (let i = 0; i < w.length; i++) w[i] = next() & 0xff;
  // Every f16 scale small and finite.
  for (let i = 0; i < count; i++) {
    const at = i * bytes;
    if (dtype === 'q4_k') { w[at + 1] = 0x20 | (next() & 7); w[at + 3] = 0x18 | (next() & 7); } else w[at + 209] = 0x20 | (next() & 7);
  }
  const floats = new Float32Array(values);
  (dtype === 'q4_k' ? decodeQ4K : decodeQ6K)(w, 0, values, floats);
  return {blocks: w, floats};
}
export const transposed = (data, rows, cols) => {
  const out = new Float32Array(data.length);
  for (let r = 0; r < rows; r++) for (let c = 0; c < cols; c++) out[c * rows + r] = data[r * cols + c];
  return out;
};

const rms = (g, x, weight, eps) => {
  const mean = g.op('mean', g.op('mul', x, x), undefined, {axis: -1, keepdim: true});
  return g.op('mul', g.op('div', x, g.op('sqrt', g.op('add', mean, eps))), weight);
};
/** [rows, 1, columns] of 0 and -1e9: row r sees the first `first + r` columns, `window` of them. */
const causal = (rows, columns, first, window = columns) => Float32Array.from({length: rows * columns}, (_, i) => {
  const r = Math.floor(i / columns), c = i % columns;
  return c < first + r && c >= first + r - window ? 0 : -1e9;
});

/** `[name, program]` for each of these on its own; a name starting 'exact ' is compared bit for bit. */
export function llmCases() {
  const cases = [], rnd = seeded(2024);
  const one = (name, build) => { const g = builder(); cases.push([name, g.program(build(g))]); };
  for (const shape of [[1, 1024], [4, 128], [3, 2, 64], [1, 4], [70, 8], [2, 7], [1, 1030]]) one(`rms norm of [${shape}]`, g => {
    const width = shape[shape.length - 1], x = g.random(shape, rnd), weight = g.random([width], rnd, 0.5, 1.5);
    return {result: rms(g, x, weight, g.full([], 1e-6))};
  });
  one('rms norm of zeros, and one whose mean is read elsewhere', g => {
    const eps = g.full([], 1e-6), weight = g.random([16], rnd), zero = g.input(Array(32).fill(0), [2, 16]), x = g.random([2, 16], rnd);
    const mean = g.op('mean', g.op('mul', x, x), undefined, {axis: -1, keepdim: true});
    return {zero: rms(g, zero, weight, eps), mean, result: g.op('mul', g.op('div', x, g.op('sqrt', g.op('add', mean, eps))), weight)};
  });
  for (const op of ['softmax', 'log_softmax']) for (const [rows, cols] of [[1, 128], [3, 200], [2, 1000], [70, 129]])
    one(`${op} of ${rows}x${cols}`, g => ({result: g.op(op, g.random([rows, cols], rnd, -6, 6), undefined, {axis: -1})}));

  // Qwen3's layout: q, k and v as [rows or columns, heads, dim].
  const attention = (g, {rows, heads, dim, columns, mask, scale, wrap = true}) => {
    const q = g.random([rows, heads, dim], rnd, -1, 1), k = g.random([columns, heads, dim], rnd, -1, 1), v = g.random([columns, heads, dim], rnd, -1, 1);
    let s = g.op('matmul', g.op('permute', q, undefined, {dims: [1, 0, 2]}), g.op('permute', k, undefined, {dims: [1, 2, 0]}));
    if (scale) s = g.op('mul', s, g.full([], scale));
    if (mask) s = g.op('add', s, g.input(mask.data, mask.shape));
    const out = g.op('matmul', g.op('softmax', s, undefined, {axis: -1}), g.op('permute', v, undefined, {dims: [1, 0, 2]}));
    return wrap ? g.op('permute', out, undefined, {dims: [1, 0, 2]}) : out;
  };
  for (const [rows, heads, dim, columns, first, window] of [[1, 16, 128, 256, 7], [1, 4, 8, 300, 300], [5, 3, 16, 64, 20], [1, 1, 4, 1, 1], [8, 2, 64, 600, 550], [1, 6, 12, 90, 80, 16]])
    one(`attention: ${rows} rows of ${heads} heads x ${dim} over ${columns} columns${window ? `, the last ${window} of them open` : ''}`, g => ({
      result: attention(g, {rows, heads, dim, columns, scale: 1 / Math.sqrt(dim), mask: {shape: [rows, columns], data: causal(rows, columns, first, window)}})}));
  one('attention without a mask, a scale or a permute after it', g => ({result: attention(g, {rows: 3, heads: 2, dim: 16, columns: 40, wrap: false})}));
  one('attention whose mask closes every column of one row', g => ({
    result: attention(g, {rows: 2, heads: 2, dim: 8, columns: 32, mask: {shape: [2, 32], data: causal(2, 32, 0)}})}));
  one('attention whose scores are read elsewhere', g => {
    const q = g.random([2, 3, 8], rnd), k = g.random([2, 8, 20], rnd), v = g.random([2, 20, 8], rnd), scores = g.op('matmul', q, k);
    return {scores, result: g.op('matmul', g.op('softmax', scores, undefined, {axis: -1}), v)};
  });
  // GPT-Neo's: q [heads, 1, dim], and caches [heads, columns, dim] read through one permute.
  one('attention over caches stored by head', g => {
    const [heads, dim, columns] = [4, 32, 100];
    const q = g.op('permute', g.random([1, heads, dim], rnd, -1, 1), undefined, {dims: [1, 0, 2]});
    const k = g.random([heads, columns, dim], rnd, -1, 1), v = g.random([heads, columns, dim], rnd, -1, 1);
    const s = g.op('add', g.op('matmul', q, g.op('permute', k, undefined, {dims: [0, 2, 1]})), g.input(causal(1, columns, 33), [1, columns]));
    return {result: g.op('permute', g.op('matmul', g.op('softmax', s, undefined, {axis: -1}), v), undefined, {dims: [1, 0, 2]})};
  });
  return cases;
}

/**
 * `take_rows` and `next_token` (version 5), for a backend that has them. The
 * expected token is the reference's own, so a draw is kept clear of a border
 * between two tokens by drawing from few, unlike logits.
 */
export function generationCases() {
  const cases = [], rnd = seeded(77), draw = () => rnd(0, 1);
  const input = (id, data, shape = [data.length]) => ({id, op: 'input', shape, data: Float32Array.from(data)});
  const choose = (name, logits, recent, settings) => cases.push([`next_token: ${name}`, {version: 5, nodes: [
    input(0, logits, [1, logits.length]), input(1, recent), input(2, settings), {id: 3, op: 'next_token', a: 0, b: 1, c: 2}], outputs: [{name: 'token', id: 3}]}]);
  const logits = size => Float32Array.from({length: size}, () => rnd(-12, 12)), empty = [-1, -1];
  for (const size of [1, 7, 300, 1024, 1025, 5000, 60000]) {
    const row = logits(size), some = [...row.keys()].sort((a, b) => row[b] - row[a]).slice(0, 6).concat(-1, -1);
    choose(`the highest of ${size}`, row, empty, [0, 0, 1, 1, 0]);
    choose(`the highest of ${size}, six penalised`, row, some, [0, 0, 1, 1.3, 0]);
    for (const [t, k, p] of [[0.8, 40, 0.95], [1, 1, 1], [1.5, 256, 1], [0.7, 200, 0.6], [2, 3, 0.01]])
      choose(`${size} logits, temperature ${t}, top-k ${k}, top-p ${p}`, row, some, [t, k, p, 1.1, draw()]);
  }
  choose('the first among equals', [1, 5, 2, 5, 5, 0], empty, [0, 0, 1, 1, 0]);
  choose('top-k among equals keeps the lowest ids', Array(600).fill(2), empty, [1, 3, 1, 1, 0.9]);
  choose('a draw of zero, and one just below one', [3, 2, 1], empty, [1, 3, 1, 1, 0]);
  choose('a draw just below one', [3, 2, 1], empty, [1, 3, 1, 1, 1 - 2 ** -24]);
  choose('a negative logit is penalised downwards', [-1, -1.05, -9], [0, -1], [0, 0, 1, 1.2, 0]);
  choose('a temperature near zero', [3, 2.9, 1], empty, [1e-6, 3, 1, 1, 0.5]);
  // Rows of a table in each of its forms, one row twice and the last one.
  const index = [3, 0, 8, 3];
  const rows = (name, table) => cases.push([`take_rows: ${name}`, {version: 5, nodes: [{id: 0, op: 'input', shape: [9, 512], ...table}, input(1, index), {id: 2, op: 'take_rows', a: 0, b: 1}], outputs: [{name: 'rows', id: 2}]}]);
  rows('float32', {data: Float32Array.from({length: 9 * 512}, () => rnd(-2, 2))});
  for (const dtype of ['q4_k', 'q6_k']) rows(dtype, {dtype, data: quantized(dtype, 9 * 512, 6).blocks});
  return cases;
}
/**
 * A session that feeds itself: token -> its row of a table -> a matmul -> the
 * next token, `recent` carried beside it. Run in one submission or many it
 * says the same.
 */
export function selfFedSession({vocab = 300, width = 256, dtype = 'q4_k', recent = 4} = {}) {
  const table = {shape: [vocab, width], ...(dtype === 'f32' ? {data: quantized('q4_k', vocab * width, 9).floats} : {dtype, data: quantized(dtype, vocab * width, 9).blocks})};
  const nodes = [], add = n => nodes.push({id: nodes.length, ...n}) - 1;
  const weight = add({op: 'input', ...table}), token = add({op: 'input', shape: [1], carry: 'token'}), past = add({op: 'input', shape: [recent], carry: 'recent'});
  const mark = add({op: 'input', shape: [recent]}), settings = add({op: 'input', shape: [5]}), nudge = add({op: 'input', shape: [1, width]});
  // Unlike logits for unlike rows: with the table itself as the head, its longest row wins every time.
  const signs = seeded(8), head = add({op: 'input', shape: [vocab, width], data: Float32Array.from({length: vocab * width}, () => signs(-1, 1))});
  const row = add({op: 'add', a: add({op: 'take_rows', a: weight, b: token}), b: nudge}), one = add({op: 'full', shape: [], value: 1});
  const list = add({op: 'add', a: add({op: 'mul', a: past, b: add({op: 'sub', a: one, b: mark})}), b: add({op: 'mul', a: mark, b: token})});
  const next = add({op: 'next_token', a: add({op: 'matmul', a: row, b: head, transposed: true}), b: list, c: settings});
  const rnd = seeded(31);
  return {program: {version: 5, nodes, outputs: [{name: 'token', id: next}, {name: 'recent', id: list}]},
    /** Step `i`'s inputs; the first of a run is also given the token and the recent ones. */
    step(i, settingsOf, start) {
      const at = Float32Array.from({length: recent}, (_, j) => +(start === undefined && j === i % recent));
      return {inputs: {[mark]: at, [settings]: Float32Array.from(settingsOf), [nudge]: Float32Array.from({length: width}, () => rnd(-0.5, 0.5)),
        ...(start ? {[token]: Float32Array.of(start.token), [past]: Float32Array.from(start.recent)} : {})}};
    }};
}

/**
 * Matmuls that must agree in every bit on one backend: a weight as blocks, as
 * the float32 values they hold, stored the other way round, and read through a
 * transpose. `[name, {output: program}]`.
 */
export function exactMatmuls() {
  const out = [], rnd = seeded(77);
  for (const dtype of ['q4_k', 'q6_k'])
    for (const [m, k, n] of [[1, 256, 4], [1, 1024, 37], [2, 512, 7], [3, 256, 16], [1, 3072, 64], [2, 1280, 129], [7, 768, 33], [20, 1024, 50], [70, 512, 130]]) {
      const {blocks, floats} = quantized(dtype, n * k, m * 131 + k + n);
      const a = Float32Array.from({length: m * k}, () => rnd(-1, 1)), x = {id: 0, op: 'input', shape: [m, k], data: a};
      const turned = transposed(floats, n, k);
      const program = (...rest) => ({version: 2, nodes: [x, ...rest], outputs: [{name: 'result', id: rest.length}]});
      out.push([`${dtype} ${m}x${k}x${n}`, {
        blocks: program({id: 1, op: 'input', shape: [n, k], dtype, data: blocks}, {id: 2, op: 'matmul', a: 0, b: 1, transposed: true}),
        decoded: program({id: 1, op: 'input', shape: [n, k], data: floats}, {id: 2, op: 'matmul', a: 0, b: 1, transposed: true}),
        plain: program({id: 1, op: 'input', shape: [k, n], data: turned}, {id: 2, op: 'matmul', a: 0, b: 1}),
        through: program({id: 1, op: 'input', shape: [n, k], data: floats}, {id: 2, op: 'transpose', a: 1}, {id: 3, op: 'matmul', a: 0, b: 2}),
        after: program({id: 1, op: 'input', shape: [n, k], data: floats}, {id: 2, op: 'matmul', a: 0, b: 1, transposed: true}, {id: 3, op: 'transpose', a: 2}, {id: 4, op: 'transpose', a: 3}),
      }]);
    }
  return out;
}

/**
 * A two-layer decode step over carried caches, as a prepared session: `tokens`
 * rows a step, attention over what the caches hold, and a projection through
 * a Q4_K weight. `feeds(step)` are a step's inputs (`write` overrides its
 * write columns); outputs 'logits' and the caches. `like`: another of these,
 * whose weights it uses.
 */
export function decodeSession({tokens = 1, context = 24, heads = 2, dim = 16, layers = 2, byHead = false, seed = 5, like} = {}) {
  const rnd = seeded(seed), nodes = [], hidden = heads * dim, wide = 256;
  // The model's weights in the order they are bound: `like`'s own arrays for another graph over it.
  const weights = [], bound = make => { weights.push(like ? like.weights[weights.length] : make()); return weights[weights.length - 1]; };
  const op = (name, attrs) => nodes.push({id: nodes.length, op: name, ...attrs}) - 1;
  const random = (shape, scale = 1) => op('input', {shape, data: bound(() => Float32Array.from({length: shape.reduce((x, y) => x * y, 1)}, () => rnd(-scale, scale)))});
  const x0 = op('input', {shape: [tokens, hidden]}), mask = op('input', {shape: [tokens, 1, context]}), write = op('input', {shape: [context, tokens]});
  const ones = op('full', {shape: [], value: 1}), eps = op('full', {shape: [], value: 1e-6}), outputs = [];
  const written = tokens === 1 ? write : op('matmul', {a: write, b: op('full', {shape: [tokens, 1], value: 1})});
  // Broadcast against [context, heads * dim], or [heads, context, dim].
  const keep = op('sub', {a: ones, b: written});
  const norm = (x, width) => { const w = random([width], 1), mean = op('mean', {a: op('mul', {a: x, b: x}), axis: -1, keepdim: true});
    return op('mul', {a: op('div', {a: x, b: op('sqrt', {a: op('add', {a: mean, b: eps})})}), b: w}); };
  let x = x0;
  for (let layer = 0; layer < layers; layer++) {
    const n = norm(x, hidden), made = {};
    for (const part of ['q', 'k', 'v']) made[part] = op('matmul', {a: n, b: random([hidden, hidden], 0.4), transposed: true});
    const cached = {};
    for (const part of ['k', 'v']) {
      const name = `${part}${layer}`, shape = byHead ? [heads, context, dim] : [context, hidden];
      const cache = op('input', {shape, carry: name, data: new Float32Array(context * hidden)});
      const value = byHead ? op('permute', {a: op('reshape', {a: made[part], shape: [tokens, heads, dim]}), dims: [1, 0, 2]}) : made[part];
      cached[part] = op('add', {a: op('mul', {a: cache, b: keep}), b: op('matmul', {a: write, b: value})});
      outputs.push({name, id: cached[part]});
    }
    const view = (id, dims) => op('permute', {a: byHead ? id : op('reshape', {a: id, shape: [context, heads, dim]}), dims});
    const q = op('permute', {a: op('reshape', {a: made.q, shape: [tokens, heads, dim]}), dims: [1, 0, 2]});
    const scores = op('mul', {a: op('matmul', {a: q, b: view(cached.k, byHead ? [0, 2, 1] : [1, 2, 0])}), b: op('full', {shape: [], value: 1 / Math.sqrt(dim)})});
    const masked = op('add', {a: scores, b: op('reshape', {a: mask, shape: [1, tokens, context]})});
    const mixed = op('matmul', {a: op('softmax', {a: masked, axis: -1}), b: byHead ? cached.v : view(cached.v, [1, 0, 2])});
    x = op('add', {a: x, b: op('reshape', {a: op('permute', {a: mixed, dims: [1, 0, 2]}), shape: [tokens, hidden]})});
  }
  const up = op('matmul', {a: norm(x, hidden), b: random([wide, hidden], 0.3), transposed: true});
  const weight = bound(() => quantized('q4_k', 40 * wide, seed + 1).blocks);
  outputs.unshift({name: 'logits', id: op('matmul', {a: up, b: op('input', {shape: [40, wide], dtype: 'q4_k', data: weight}), transposed: true})});
  const feeds = (step, {write: chosen, position = step * tokens} = {}) => ({inputs: {
    [x0]: Float32Array.from({length: tokens * hidden}, () => rnd(-1, 1)), [mask]: causal(tokens, context, position + 1),
    [write]: chosen ?? Float32Array.from({length: context * tokens}, (_, i) => +(Math.floor(i / tokens) === position + i % tokens))}});
  return {program: {version: 2, nodes, outputs}, weights, feeds, caches: outputs.slice(1).map(o => o.name), cacheInputs: nodes.filter(n => n.carry).map(n => n.id), context, hidden, tokens};
}
