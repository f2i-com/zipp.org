// CachedDecoder: a prompt in chunks and generation after it, over one set of
// weights and one set of caches -- against the same tokens one at a time.
//
//   ZIPP_QWEN3_MODEL=.../qwen3-0.6b-q4_k_m.gguf node --test tests/decoder.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import {readFile, open, stat, access} from 'node:fs/promises';
import {fileURLToPath} from 'node:url';

import {PluginRegistry, openGGUF, WeightStore, CachedDecoder, prepareDecode, stepInputs,
        resolveLimits, sampleLogits, seededRandom} from '../src/index.mjs';
import {sourceDirectory} from './helpers.mjs';
import {nextToken} from '../../gpu-lab/src/kernel-math.mjs';

const modelPath = process.env.ZIPP_QWEN3_MODEL
  ?? fileURLToPath(new URL('fixtures/tiny-qwen3.gguf', import.meta.url));
const runtimeURL = new URL('../../gpu-lab/src/runtime.mjs', import.meta.url);
const engineURL = new URL('../../dist/all/zipp_wasm.js', import.meta.url);
const wasmURL = new URL('../../dist/all/zipp_wasm_bg.wasm', import.meta.url);
const kernelsURL = new URL('../../gpu-lab/wasm/kernels.wasm', import.meta.url);
const exists = async url => { try { await access(url); return true; } catch { return false; } };
const ready = await exists(modelPath) && await exists(runtimeURL) &&
  await exists(engineURL) && await exists(wasmURL) && await exists(kernelsURL);
const reason = 'Needs dist/all built, the gpu-lab sibling, and tests/fixtures/tiny-qwen3.gguf';

const GB = 1024 * 1024 * 1024, CONTEXT = 32;
const hostLimits = resolveLimits({
  maxModelFileBytes: 8 * GB, maxModelBytes: 8 * GB, maxDecodedBytes: 4 * GB,
  maxBoundInputBytes: 4 * GB, maxTensorElements: 2 ** 31, maxDimension: 1 << 21,
  maxTensors: 4096, maxNodes: 8192, maxContext: 4096,
});
const computeLimits = {
  maxNodes: 8192, maxElements: 4194304, maxOutputElements: 200000000,
  maxLogicalBytes: 4 * GB, maxWork: 2 ** 46, maxDimension: 1 << 21, maxInputElements: 2 ** 31 - 1,
};
const argmax = a => { let best = 0; for (let i = 1; i < a.length; i++) if (a[i] > a[best]) best = i; return best; };

test('a cached decoder runs a prompt in chunks and carries on from it', {skip: !ready && reason}, async t => {
  const zipp = await import(engineURL);
  await zipp.default({module_or_path: await readFile(wasmURL)});
  const {createRuntime} = await import(runtimeURL);
  const plugin = await new PluginRegistry().install(await sourceDirectory('../plugins/qwen3/'), {approve: () => true});
  const handle = await open(modelPath), size = (await stat(modelPath)).size, reads = [];
  const index = await openGGUF({
    size: () => size,
    async read(_name, offset, length) {
      const out = new Uint8Array(length); reads.push(length);
      assert.equal((await handle.read(out, 0, length, offset)).bytesRead, length, 'short read');
      return out;
    },
  }, 'model.gguf', null, hostLimits);
  const weights = new WeightStore([index], hostLimits);
  const engine = new zipp.Engine();
  const runtime = await createRuntime({backend: 'wasm', wasmBytes: await readFile(kernelsURL), limits: {...computeLimits, maxSessions: 8}});
  t.after(async () => { runtime.dispose(); weights.dispose(); engine.dispose(); await handle.close(); });
  engine.setSyncHostCapabilities([]);
  engine.setInstructionBudget(hostLimits.instructionBudget);
  engine.initPythonProject({...plugin.files}, plugin.entry, []);
  const call = (name, args) => { engine.renewInstructionBudget(); return JSON.parse(engine.pythonCall(name, args.map(x => JSON.stringify(x)))); };
  const config = call('zipp_model_config', [index.metadata(), index.strings('tokenizer.ggml.tokens').length]);
  const graph = tokens => call('zipp_model_decode_stage', [config, CONTEXT, null, null, null, tokens]);
  const words = [...index.tokenizer().encode('The capital of France is Paris, the capital of Italy is Rome, and the capital of Spain is')];

  // One token at a time, by hand: what everything below must equal.
  const plan = await prepareDecode(graph(1), weights, hostLimits);
  const alone = await runtime.prepare(plan.program, {typedOutputs: true});
  t.after(() => alone.dispose());
  async function reference(tokens) {
    let logits;
    for (const [position, token] of tokens.entries()) {
      logits = (await alone.run([await stepInputs(plan, weights, {position, token})], {readback: ['logits']})).outputs.logits.data;
    }
    return logits;
  }
  const open_ = options => CachedDecoder.open({runtime, weights, limits: hostLimits, graph, ...options});

  await t.test('every split of a prompt gives the logits of one token at a time', async () => {
    const decoder = await open_({chunk: 4, worth: 2});
    // Whole chunks, a padded one, a single token left over, and none at all.
    for (const length of [8, 11, 9, 5, 1]) {
      // A first token of its own, so that nothing is kept from the last one.
      const tokens = [words[length], ...words.slice(1, length)];
      assert.deepEqual((await decoder.prompt(tokens)).logits, await reference(tokens), `a prompt of ${length}`);
      assert.deepEqual(decoder.tokens, tokens);
    }
    assert.equal(decoder.chunkUnavailable, null);
    decoder.dispose();
  });

  await t.test('generation carries on from a chunked prompt', async () => {
    const decoder = await open_({chunk: 4, worth: 2}), tokens = words.slice(0, 10);
    let out = await decoder.prompt(tokens);
    for (let i = 0; i < 5; i++) {
      tokens.push(argmax(out.logits));
      out = await decoder.next(tokens.at(-1));
      assert.deepEqual(out.logits, await reference(tokens));
    }
    decoder.dispose();
  });

  await t.test('a prompt that begins with what the caches hold is run from where it differs', async () => {
    const decoder = await open_({chunk: 4, worth: 2}), run = [];
    const first = words.slice(0, 9);
    await decoder.prompt(first);
    const count = async tokens => {
      let pieces = 0;
      const out = await decoder.prompt(tokens, {between: () => { pieces++; }});
      run.push(pieces);
      assert.deepEqual(out.logits, await reference(tokens));
    };
    await count([...first, ...words.slice(9, 11)]);          // two more: a chunk
    await count([...first, ...words.slice(9, 11)]);          // the same again: its last token
    await count([...first.slice(0, 4), words[12]]);          // another ending: one token
    await count([words[3], ...words.slice(1, 8)]);           // nothing in common: two chunks
    assert.deepEqual(run, [1, 1, 1, 2]);
    decoder.dispose();
  });

  await t.test('a prompt stopped part-way leaves what it ran', async () => {
    const decoder = await open_({chunk: 4, worth: 2}), tokens = words.slice(0, 11);
    let pieces = 0;
    await assert.rejects(decoder.prompt(tokens, {between: () => { if (pieces++ === 1) throw Error('stop here'); }}), /stop here/);
    assert.deepEqual(decoder.tokens, tokens.slice(0, 4));
    assert.deepEqual((await decoder.prompt(tokens)).logits, await reference(tokens));
    decoder.dispose();
  });

  await t.test('chunks run several at a time end as chunks run one at a time', async () => {
    // Never slow enough to hold back: one chunk a run until one has been timed
    // (the second is put together before that), then two, then three.
    const decoder = await open_({chunk: 2, worth: 2, ahead: {steps: 1, chunks: 3, ms: 1e9, first: 1}}), long = [...words, ...words].slice(0, 23);
    const read = async (tokens, stop = Infinity) => {
      const at = [];
      const out = await decoder.prompt(tokens, {between: () => { at.push(decoder.position); if (at.length > stop) throw Error('stop here'); }});
      assert.deepEqual(out.logits, await reference(tokens));
      return at;
    };
    assert.deepEqual(await read(long), [0, 2, 4, 8, 14, 20, 22]);
    // Stopped while the next pieces are ready, then read on from there.
    await assert.rejects(read([words[5], ...long.slice(1)], 2), /stop here/);
    assert.deepEqual(decoder.tokens, [words[5], ...long.slice(1, 12)]);
    assert.deepEqual(await read([words[5], ...long.slice(1)]), [12, 18, 22]);
    decoder.dispose();
  });

  await t.test('a short prompt runs in small chunks, and the rest of a long one where a chunk is slow', async () => {
    // Which graphs are run, by the tokens they cover; a chunk of eight takes `ms` at least.
    let ran = [], made = [], warmed = [];
    const timed = ms => Object.create(runtime, {compiles: {value: true}, warm: {value: program => { warmed.push(covers(program)); }}, prepare: {value: async (program, options) => {
      const session = await runtime.prepare(program, options), size = covers(program); made.push(size);
      const run = session.run.bind(session);
      session.run = async (...args) => {
        ran.push(size);
        if (size === 8 && ms) await new Promise(done => setTimeout(done, ms));
        return run(...args);
      };
      const submit = session.submit.bind(session);
      session.submit = async (...args) => {
        ran.push(size);
        const {result} = await submit(...args);
        return {result: size === 8 && ms ? new Promise(done => setTimeout(done, ms)).then(() => result) : result};
      };
      return session;
    }}});
    const covers = program => [8, 3].find(size => program.nodes.some(n => n.op === 'input' && !n.data && n.shape[0] === size)) ?? 1;
    const read = async (decoder, tokens) => { ran = []; assert.deepEqual((await decoder.prompt(tokens)).logits, await reference(tokens), `${tokens.length} tokens`); return ran; };
    const from = (first, length) => [words[first], ...words.slice(1, length)], sizes = {chunk: 8, few: 3, worth: 2};

    const fast = await open_({runtime: timed(0), ...sizes});
    assert.deepEqual(warmed, [8]);
    assert.deepEqual(await read(fast, from(5, 11)), [8, 8], 'nothing says that a chunk is slow');
    assert.deepEqual(made, [1, 8]);
    assert.deepEqual(await read(fast, from(6, 5)), [8]);
    fast.dispose();

    made = []; warmed = [];
    const slow = await open_({runtime: timed(130), ...sizes, expect: 5});
    assert.deepEqual(warmed, [3], 'the first prompt is known to be short');
    assert.deepEqual(await read(slow, from(5, 5)), [3, 3]);
    assert.deepEqual(made, [1, 3], 'and has no use for the large graph');
    assert.deepEqual(await read(slow, from(6, 13)), [8, 3, 3]);
    assert.deepEqual(await read(slow, from(7, 15)), [8, 8], 'more than two small ones hold');
    assert.deepEqual(await read(slow, from(8, 10)), [8, 3]);
    assert.deepEqual(made, [1, 3, 8]);
    slow.dispose();

    // The next piece submitted while the last one runs, or not.
    for (const ahead of [null, {steps: 1, chunks: 2, ms: 40, first: 1, overlap: true}]) {
      for (const [ms, rest] of [[130, 3], [0, 8]]) {
        made = [];
        const learns = await open_({runtime: timed(ms), ...sizes, ahead});
        assert.deepEqual(await read(learns, from(5, 11)), [8, rest], `the first chunk took ${ms} ms or a little more`);
        assert.deepEqual(made, ms ? [1, 8, 3] : [1, 8]);
        assert.equal(learns.position, 11);
        learns.dispose();
      }
    }
    await assert.rejects(open_({chunk: 8, few: 9}), /Small prompt chunk/);
  });

  await t.test('where kernels are compiled, those of a prompt and of steps ahead are started on opening', async () => {
    const warmed = [], compiling = warm => Object.create(runtime, {compiles: {value: true}, warm: {value: warm}});
    const ahead = {steps: 2, ms: 1e9, first: 1}, tokens = words.slice(0, 9);
    const decoder = await open_({runtime: compiling(program => { warmed.push(program); }), chunk: 4, worth: 2, ahead});
    assert.equal(warmed.length, 2);
    assert.equal(warmed[1].version, 5, 'steps that choose their own token');
    assert.ok(warmed[0].nodes.some(n => n.op === 'input' && n.shape[0] === 4), 'the prompt graph covers its four tokens');
    assert.deepEqual((await decoder.prompt(tokens)).logits, await reference(tokens));
    decoder.dispose();
    // One that will not compile costs nothing until it is wanted.
    const other = await open_({runtime: compiling(() => { throw Error('no'); }), chunk: 4, worth: 2, ahead});
    assert.equal(other.chunkUnavailable, null);
    assert.deepEqual((await other.prompt(tokens)).logits, await reference(tokens));
    other.dispose();
  });

  await t.test('weights are read and held once for both graphs', async () => {
    reads.length = 0;
    const decoder = await open_({chunk: 4, worth: 2});
    const bytes = reads.reduce((a, b) => a + b, 0), held = runtime.info().residentBytes ?? null;
    reads.length = 0;
    await decoder.prompt(words.slice(0, 8));
    // The prompt graph is prepared here, and a gathered row comes from the
    // blocks the plan already has.
    assert.ok(reads.reduce((a, b) => a + b, 0) < bytes / 10, `${reads.length} reads after opening`);
    if (held !== null) assert.ok(runtime.info().residentBytes < held * 1.1);
    decoder.dispose();
  });

  await t.test('a failed read stops the others and is the one reported', async () => {
    let live = 0, most = 0, started = 0;
    const failing = Object.create(weights, {info: {value: name => weights.info(name)}, residentDtype: {value: name => weights.residentDtype(name)},
      tensor: {value: name => weights.tensor(name)},
      blocks: {value: async name => {
        most = Math.max(most, ++live); const at = started++;
        try { await new Promise(done => setTimeout(done, 1)); if (at === 5) throw Error(`cannot read number ${at}`); return await weights.blocks(name); } finally { live--; }
      }}});
    const template = graph(1), before = JSON.stringify(template);
    await assert.rejects(prepareDecode(template, failing, hostLimits), /cannot read number 5/);
    assert.equal(live, 0, 'nothing is still reading'); assert.equal(most, 4);
    assert.ok(started < 12, `${started} reads were started`);
    assert.equal(JSON.stringify(template), before, 'the template is the caller\'s');
  });

  await t.test('what it refuses, and what it does without chunks', async () => {
    const decoder = await open_({chunk: 4, worth: 2, graph: tokens => tokens === 1 ? graph(1) : null});
    const tokens = words.slice(0, 9), out = decoder.prompt(tokens);
    await assert.rejects(decoder.next(1), {code: 'BUSY'});
    assert.deepEqual((await out).logits, await reference(tokens));
    assert.match(decoder.chunkUnavailable, /builds no prompt chunks/);
    await assert.rejects(decoder.prompt([]), {code: 'CONTEXT'});
    await assert.rejects(decoder.prompt(Array.from({length: CONTEXT + 1}, () => 1)), {code: 'CONTEXT'});
    await decoder.prompt(Array.from({length: CONTEXT}, (_, i) => words[i % words.length]));
    assert.equal(decoder.position, CONTEXT);
    await assert.rejects(decoder.next(1), {code: 'CONTEXT'});
    decoder.dispose();
    const failing = await open_({chunk: 4, worth: 2, graph: tokens => { if (tokens > 1) throw Error('no chunk today'); return graph(1); }});
    assert.deepEqual((await failing.prompt(tokens)).logits, await reference(tokens));
    assert.match(failing.chunkUnavailable, /no chunk today/);
    failing.dispose();
  });

  const AHEAD = {steps: 6, ms: 1e9, first: 3};
  const all = async (decoder, prompt, options) => {
    const tokens = [], sizes = []; let step;
    for (const run = decoder.generate(prompt, options); !(step = await run.next()).done;) { tokens.push(...step.value.tokens); sizes.push(step.value.tokens.length); }
    return {tokens, sizes, why: step.value};
  };
  const lively = {temperature: 1.5, topK: 50, topP: 0.98, repetitionPenalty: 1.3};
  for (const overlap of [false, true]) await t.test(`several tokens a submission are the tokens the host would have chosen${overlap ? ', the next submission under way' : ''}`, async () => {
    const ahead = await open_({chunk: 4, worth: 2, ahead: {...AHEAD, chunks: 2, overlap}}), host = await open_({chunk: 4, worth: 2, ahead: null}), said = new Set();
    for (const [i, options] of [{}, {repetitionPenalty: 1.4}, lively, {...lively, penaltyWindow: 3}, {temperature: 0.8, topK: 1}, {...lively, penaltyWindow: 100},
      {temperature: 1, topK: 0, topP: 0.9}].entries()) {
      const prompt = words.slice(i, i + 9), run = decoder => all(decoder, prompt, {maxNewTokens: 14, ...options, random: seededRandom(i + 3)});
      const a = await run(ahead), h = await run(host);
      assert.deepEqual(a.tokens, h.tokens, JSON.stringify(options)); assert.equal(a.why, 'length'); assert.equal(a.tokens.length, 14);
      assert.ok(h.sizes.every(n => n === 1)); assert.deepEqual(ahead.tokens, host.tokens); assert.deepEqual(ahead.tokens, [...prompt, ...a.tokens.slice(0, -1)]);
      // Top-k 0 is every token there is, which only the host chooses from.
      assert.deepEqual(a.sizes, i === 6 ? Array(14).fill(1) : a.sizes); if (i !== 6) assert.ok(Math.max(...a.sizes) > 1, `${a.sizes}`);
      said.add(a.tokens.join(' '));
    }
    assert.ok(said.size > 4); assert.equal(ahead.selfFeedingUnavailable, null);
    // What it ran is really in the caches.
    assert.deepEqual((await ahead.next(5)).logits, await reference([...ahead.tokens]));
    ahead.dispose(); host.dispose();
  });
  for (const overlap of [false, true]) await t.test(`a stop inside a run, and the end of the context${overlap ? ', the next submission under way' : ''}`, async () => {
    const decoder = await open_({chunk: 4, worth: 2, ahead: {...AHEAD, chunks: 2, overlap}}), prompt = words.slice(0, 7), options = {...lively, maxNewTokens: 12};
    const whole = (await all(decoder, prompt, {...options, random: seededRandom(4)})).tokens, at = whole.findIndex((id, i) => i > 4 && whole.indexOf(id) === i);
    const cut = await all(decoder, prompt, {...options, stop: [whole[at]], random: seededRandom(4)});
    assert.equal(cut.why, 'stop'); assert.deepEqual(cut.tokens, whole.slice(0, at)); assert.deepEqual(decoder.tokens, [...prompt, ...cut.tokens]);
    // The device ran on past the stop. Nothing after it counts for the next prompt.
    const again = [...prompt, ...cut.tokens, 3, 1, 4];
    assert.deepEqual((await decoder.prompt(again)).logits, await reference(again));
    const full = await all(decoder, prompt, {...options, maxNewTokens: 1000});
    assert.equal(full.why, 'context'); assert.equal(decoder.position, CONTEXT); assert.equal(full.tokens.length, CONTEXT - prompt.length + 1);
    await assert.rejects(decoder.more(1), {code: 'CONTEXT'});
    assert.deepEqual(await all(decoder, prompt, {maxNewTokens: 0}), {tokens: [], sizes: [], why: 'length'});
    await decoder.prompt(prompt);
    await assert.rejects(decoder.more(1, {topP: 0}), {code: 'SAMPLING'}); await assert.rejects(decoder.more(1, {count: 0}), {code: 'LIMIT'});
    decoder.dispose();
  });
  await t.test('a repetition window forgets the token that leaves it, in the middle of a run too', async () => {
    const ahead = await open_({ahead: {steps: 16, ms: 1e9, first: 16, overlap: true}}), host = await open_({ahead: null});
    for (const penaltyWindow of [1, 2, 3, 5]) for (const seed of [1, 2, 3]) {
      const run = decoder => all(decoder, words.slice(0, 6), {maxNewTokens: 24, ...lively, repetitionPenalty: 4, penaltyWindow, random: seededRandom(seed)}), a = await run(ahead), h = await run(host);
      assert.deepEqual(a.tokens, h.tokens, `window ${penaltyWindow}, seed ${seed}`); assert.ok(Math.max(...a.sizes) >= 8, `${a.sizes}`);
    }
    ahead.dispose(); host.dispose();
  });
  await t.test('what was submitted ahead is only used where it is what was asked for', async () => {
    const ahead = await open_({chunk: 4, worth: 2, ahead: {steps: 4, chunks: 2, ms: 1e9, first: 4, overlap: true}}), host = await open_({chunk: 4, worth: 2, ahead: null});
    const prompt = words.slice(0, 8), drawn = seed => { const random = seededRandom(seed); return () => random(); };
    // Four at a time by the device, one at a time by the host, from the same draws.
    const both = async (token, options, seed) => {
      const a = await ahead.more(token, {...options, count: 20, random: drawn(seed)}), draws = drawn(seed), h = [];
      for (let last = token; h.length < a.tokens.length;) h.push(last = (await host.more(last, {...options, count: 1, random: draws})).tokens[0]);
      assert.deepEqual(a.tokens, h); assert.deepEqual(ahead.tokens, host.tokens);
      return a.tokens;
    };
    for (const decoder of [ahead, host]) await decoder.prompt(prompt);
    let got = await both(5, {}, 1);
    got = await both(got.at(-1), {}, 1);                                     // what was submitted, or as good
    got = await both(got.at(-1), lively, 2);                                 // other options
    got = await both(got.at(-1), {...lively, penaltyWindow: 2}, 2);          // another window
    got = await both((got.at(-1) + 1) % 7, {...lively, penaltyWindow: 2}, 3); // another token
    // The same token at the same position, of another conversation.
    const last = got.at(-1), other = ahead.tokens.map(id => (id + 1) % 7);
    for (const decoder of [ahead, host]) await decoder.prompt(other);
    await both(last, {...lively, penaltyWindow: 2}, 3);
    // A draw that cannot be used, for a token that comes later: these are given, and the next call says what is wrong.
    await ahead.prompt(prompt);
    let left = 6; const random = () => left-- > 0 ? 0.5 : 2, first = await ahead.more(1, {...lively, count: 20, random}), position = ahead.position;
    assert.equal(first.tokens.length, 4); await assert.rejects(ahead.more(first.tokens.at(-1), {...lively, count: 16, random}), {code: 'SAMPLING'});
    assert.equal(ahead.position, position); assert.equal((await ahead.more(first.tokens.at(-1), {...lively, count: 1, random: () => 0.5})).tokens.length, 1);
    ahead.dispose(); host.dispose();
  });
  for (const ahead of [AHEAD, {...AHEAD, overlap: true}]) await t.test(`a token the device cannot choose is the host's, and so is every one where it refuses the graph${ahead.overlap ? ', the next submission under way' : ''}`, async () => {
    // A runtime whose self-feeding sessions give `code` for their `nth` token, or refuse to be prepared.
    const spoilt = (nth, code) => new Proxy(runtime, {get(target, name) {
      if (name !== 'prepare') return typeof target[name] === 'function' ? target[name].bind(target) : target[name];
      return async (program, options) => {
        if (program.version === 5 && nth === null) throw Object.assign(Error('no such kernel'), {code: 'UNSUPPORTED'});
        const session = await target.prepare(program, options), run = session.run.bind(session), submit = session.submit.bind(session);
        const spoil = out => { if (nth-- === 0) out.steps[1].outputs.next_token.data[0] = code; return out; };
        if (program.version === 5) {
          session.run = async (steps, more) => spoil(await run(steps, more));
          session.submit = async (steps, more) => ({result: (await submit(steps, more)).result.then(spoil)});
        }
        return session;
      };
    }});
    const prompt = words.slice(0, 7), options = () => ({...lively, maxNewTokens: 12, random: () => 0.3}), host = await open_({ahead: null}), expected = await all(host, prompt, options());
    for (const nth of [0, 1, null]) {
      const decoder = await open_({runtime: spoilt(nth, -2), ahead}), got = await all(decoder, prompt, options());
      assert.deepEqual(got.tokens, expected.tokens, `${nth}`);
      if (nth === null) { assert.match(decoder.selfFeedingUnavailable, /UNSUPPORTED: no such kernel/); assert.ok(got.sizes.every(n => n === 1)); }
      decoder.dispose();
    }
    const broken = await open_({runtime: spoilt(0, -1), ahead});
    await assert.rejects(all(broken, prompt, options()), /Non-finite logits/);
    broken.dispose(); host.dispose();
  });
});

// The sampler as it was: it sorted the vocabulary for either cut.
function sorting(logits, {temperature, topK, topP, repetitionPenalty = 1, recent = [], random}) {
  let scores = logits;
  if (repetitionPenalty !== 1 && recent.length) {
    scores = Float32Array.from(logits);
    for (const id of new Set(recent)) scores[id] = scores[id] > 0 ? scores[id] / repetitionPenalty : scores[id] * repetitionPenalty;
  }
  let best = 0;
  for (let i = 1; i < scores.length; i++) if (scores[i] > scores[best]) best = i;
  if (temperature === 0) return best;
  let indices = Array.from({length: scores.length}, (_, i) => i);
  if (topK > 0 && topK < scores.length) indices = indices.sort((a, b) => scores[b] - scores[a] || a - b).slice(0, topK);
  if (topP < 1) {
    const plain = indices.map(i => Math.exp(scores[i] - scores[best]));
    const order = indices.map((id, at) => at).sort((a, b) => plain[b] - plain[a] || indices[a] - indices[b]);
    const total = plain.reduce((a, b) => a + b, 0), kept = [];
    let cumulative = 0;
    for (const at of order) { kept.push(indices[at]); cumulative += plain[at] / total; if (cumulative >= topP) break; }
    indices = kept;
  }
  const probs = indices.map(i => Math.exp((scores[i] - scores[best]) / temperature));
  const sum = probs.reduce((a, b) => a + b, 0);
  let pick = random() * sum;
  for (let i = 0; i < indices.length; i++) { pick -= probs[i]; if (pick < 0) return indices[i]; }
  return indices[indices.length - 1];
}

test('sampling without sorting the vocabulary draws what sorting it did', () => {
  const next = seededRandom(7), draws = seededRandom(11);
  const shapes = [
    n => Float32Array.from({length: n}, () => (next() - 0.5) * 30),
    n => Float32Array.from({length: n}, () => Math.round(next() * 6)),      // ties everywhere
    n => new Float32Array(n),                                               // nothing but ties
    n => Float32Array.from({length: n}, () => (next() - 0.5) * 6e38),
    n => Float32Array.from({length: n}, (_, i) => (i === n >> 1 ? 25 : next() * 4)),
    n => Array.from({length: n}, () => next() * 1e-3),
  ];
  let drawn = 0;
  for (const make of shapes) for (const n of [1, 2, 3, 17, 400, 3000]) for (const topK of [0, 1, 2, 16, 40, n - 1, n]) {
    if (topK > n) continue;
    const logits = make(n);
    for (const topP of [1, 0.95, 0.5, 1e-6, 0.999999]) for (const temperature of [0, 0.01, 0.7, 1, 100]) {
      const r = draws(), recent = [0, n - 1, n >> 1, 0], options = {temperature, topK, topP, random: () => r};
      for (const repetitionPenalty of [1, 1.3]) {
        assert.equal(sampleLogits(logits, {...options, recent, repetitionPenalty}), sorting(logits, {...options, recent, repetitionPenalty}),
          JSON.stringify({n, topK, topP, temperature, repetitionPenalty, r}));
        // gpu-lab's `next_token` is the same choice, among at most 256 tokens and by rank.
        if (temperature === 0 || (topK >= 1 && topK <= 256 && topK < n)) assert.equal(nextToken(Float32Array.from(logits), recent, [temperature, topK, topP, repetitionPenalty, r]),
          sampleLogits(Float32Array.from(logits), {...options, recent, repetitionPenalty}), JSON.stringify({n, topK, topP, temperature, repetitionPenalty, r}));
        drawn++;
      }
    }
  }
  assert.ok(drawn > 9000);
  assert.throws(() => sampleLogits([1, Infinity]), /Non-finite/);
});
