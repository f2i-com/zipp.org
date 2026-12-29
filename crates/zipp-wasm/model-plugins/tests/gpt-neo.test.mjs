// The GPT-Neo plugin's cached path through ModelSession, on a small model with
// made-up weights, so that it needs no download: a prompt in chunks and
// generation after it must say what recomputing the whole context says.
import test from 'node:test';
import assert from 'node:assert/strict';
import {readFile, access} from 'node:fs/promises';

import {FileMapSource, PluginRegistry, ModelSession, seededRandom} from '../src/index.mjs';
import {sourceDirectory} from './helpers.mjs';

const runtimeURL = new URL('../../gpu-lab/src/runtime.mjs', import.meta.url);
const engineURL = new URL('../../dist/all/zipp_wasm.js', import.meta.url);
const wasmURL = new URL('../../dist/all/zipp_wasm_bg.wasm', import.meta.url);
const kernelsURL = new URL('../../gpu-lab/wasm/kernels.wasm', import.meta.url);
const exists = async url => { try { await access(url); return true; } catch { return false; } };
const ready = await exists(runtimeURL) && await exists(engineURL) && await exists(wasmURL) && await exists(kernelsURL);

const config = {
  model_type: 'gpt_neo', architectures: ['GPTNeoForCausalLM'], vocab_size: 257, max_position_embeddings: 64,
  hidden_size: 32, num_heads: 4, num_layers: 2, intermediate_size: 64, layer_norm_epsilon: 1e-5, window_size: 5,
  attention_types: [[['global', 'local'], 1]], activation_function: 'gelu_new', eos_token_id: 256, bos_token_id: 256,
};

/** A Safetensors file of float32 tensors. */
function safetensors(tensors) {
  const header = {}; let end = 0;
  for (const [name, {shape, data}] of Object.entries(tensors)) header[name] = {dtype: 'F32', shape, data_offsets: [end, end += data.byteLength]};
  let text = JSON.stringify(header); text += ' '.repeat((8 - text.length % 8) % 8);
  const out = new Uint8Array(8 + text.length + end);
  new DataView(out.buffer).setBigUint64(0, BigInt(text.length), true);
  out.set(new TextEncoder().encode(text), 8);
  for (const [name, {data}] of Object.entries(tensors)) out.set(new Uint8Array(data.buffer), 8 + text.length + header[name].data_offsets[0]);
  return out;
}
/** A checkpoint folder as published: config, tokenizer files and weights. */
function checkpoint() {
  const random = seededRandom(5), tensors = {}, d = config.hidden_size;
  const tensor = (name, shape, scale, mean = 0) => {
    tensors[name] = {shape, data: Float32Array.from({length: shape.reduce((a, b) => a * b, 1)}, () => mean + (random() - 0.5) * scale)};
  };
  tensor('transformer.wte.weight', [config.vocab_size, d], 1); tensor('transformer.wpe.weight', [config.max_position_embeddings, d], 1);
  for (let i = 0; i < config.num_layers; i++) {
    const h = `transformer.h.${i}.`, a = `${h}attn.attention.`;
    for (const p of ['q_proj', 'k_proj', 'v_proj', 'out_proj']) tensor(`${a}${p}.weight`, [d, d], 0.8);
    tensor(`${a}out_proj.bias`, [d], 0.2);
    for (const ln of ['ln_1', 'ln_2']) { tensor(`${h}${ln}.weight`, [d], 0.3, 1); tensor(`${h}${ln}.bias`, [d], 0.2); }
    tensor(`${h}mlp.c_fc.weight`, [config.intermediate_size, d], 0.8); tensor(`${h}mlp.c_fc.bias`, [config.intermediate_size], 0.2);
    tensor(`${h}mlp.c_proj.weight`, [d, config.intermediate_size], 0.8); tensor(`${h}mlp.c_proj.bias`, [d], 0.2);
  }
  tensor('transformer.ln_f.weight', [d], 0.3, 1); tensor('transformer.ln_f.bias', [d], 0.2);
  // GPT-2's alphabet: a printable character for each of the 256 bytes.
  const printable = b => (b >= 33 && b <= 126) || (b >= 161 && b <= 172) || (b >= 174 && b <= 255), vocab = {};
  for (let b = 0, more = 0; b < 256; b++) vocab[String.fromCodePoint(printable(b) ? b : 256 + more++)] = b;
  vocab['<|endoftext|>'] = 256;
  const bytes = text => new TextEncoder().encode(text);
  return new FileMapSource(new Map([['config.json', bytes(JSON.stringify(config))], ['vocab.json', bytes(JSON.stringify(vocab))],
    ['merges.txt', bytes('#version: 0.2\nqq qq\n')], ['model.safetensors', safetensors(tensors)]]));
}

test('GPT-Neo generates the same from caches, its prompt in chunks, as from the whole context',
  {skip: !ready && 'Needs dist/all built and the gpu-lab sibling'}, async t => {
  const zipp = await import(engineURL);
  await zipp.default({module_or_path: await readFile(wasmURL)});
  const {createRuntime} = await import(runtimeURL);
  const plugin = await new PluginRegistry().install(await sourceDirectory('../plugins/gpt-neo/'), {approve: () => true});
  const prompts = ['A prompt of more than two chunks, on this backend.', 'A prompt of more than two chunks, and more', 'short', 'A'];
  async function run(backend, cached) {
    const runtime = await createRuntime({backend, ...(backend === 'wasm' ? {wasmBytes: await readFile(kernelsURL)} : {})});
    const sizes = [];
    const host = {execute: (...a) => runtime.execute(...a), info: () => runtime.info(),
      ...(cached ? {prepare: async (...a) => { const s = await runtime.prepare(...a), go = s.run.bind(s);
        const tokens = a[0].nodes.find(n => n.op === 'input' && n.shape[1] === config.hidden_size).shape[0];
        s.run = (...b) => { sizes.push(tokens); return go(...b); }; return s; }} : {})};
    const session = await ModelSession.openNative({source: checkpoint(), plugin, engineFactory: () => new zipp.Engine(), runtime: host, approve: () => true});
    try {
      const out = [];
      for (const prompt of prompts) {
        sizes.length = 0;
        const seen = [], r = await session.generate(prompt, {maxNewTokens: 12, onToken: x => { seen.push(x.text); }});
        assert.equal(r.cached === true, cached, session.info.decodeUnavailable);
        if (r.tokens.length) assert.equal(seen.at(-1), r.text);
        assert.equal((await session.generate(prompt, {maxNewTokens: 12})).text, r.text, 'the same prompt again');
        out.push({tokens: r.tokens, text: r.text, reason: r.finishReason, steps: sizes.join(' ')});
      }
      return out;
    } finally { session.dispose(); runtime.dispose(); }
  }
  const answers = list => list.map(({steps, ...rest}) => rest);
  const whole = await run('cpu-js', false);
  assert.ok(whole.every(r => r.tokens.length > 0), 'every prompt generates something');
  for (const backend of ['cpu-js', 'wasm']) await t.test(backend, async () => {
    const cached = await run(backend, true);
    assert.deepEqual(answers(cached), answers(whole));
    assert.match(cached[0].steps, /^16 16 16 1 1 1/, 'the prompt ran in chunks');
  });
});
