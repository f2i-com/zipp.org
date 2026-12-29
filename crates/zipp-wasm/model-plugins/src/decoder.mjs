import {check, integer} from './common.mjs';
import {prepareDecode, stepInputs} from './decode.mjs';

/**
 * How many tokens a prompt chunk covers, and the fewest worth running as one:
 * a short chunk is padded, and costs what a full one does. Measured on
 * Qwen3-0.6B: a chunk of 64 takes about four single steps on WebGPU and eight
 * on WebGL2, and on WASM, where every row is work, a chunk of 16 takes six.
 * `cpu` is for any other backend.
 */
export const PROMPT_CHUNK = Object.freeze({
  webgpu: Object.freeze({tokens: 64, worth: 6}), webgl2: Object.freeze({tokens: 64, worth: 9}),
  cpu: Object.freeze({tokens: 16, worth: 7}),
});
/** A chunk graph is prepared for a prompt this many times what is worth a chunk. */
const PREPARE_FOR = 2;

/**
 * A model decoding from caches it keeps on the device: a prompt a chunk at a
 * time, then a token at a time.
 *
 * Two prepared graphs over one model. The decode graph covers one position;
 * the prompt graph covers `chunk` of them and reads every weight once for all.
 * They are sessions that `share`: the weights are on the device once, and the
 * caches one writes are the caches the other reads, so nothing is copied when
 * a prompt ends and generation begins.
 *
 * `graph(tokens)` is the plugin's decode template covering that many
 * positions: a decode step for 1, and null for more from a plugin that builds
 * no chunks (its prompts then go a token at a time).
 *
 * It remembers which tokens the caches hold. A prompt that begins with them --
 * the next turn of a conversation -- is only run from where it differs.
 */
export class CachedDecoder {
  #runtime; #weights; #limits; #graph; #chunk; #worth; #one; #many; #tokens = []; #busy = false;
  constructor(token, fields) {
    check(token === OPEN, 'HOST', 'Use CachedDecoder.open()');
    ({runtime: this.#runtime, weights: this.#weights, limits: this.#limits, graph: this.#graph,
      chunk: this.#chunk, worth: this.#worth, one: this.#one} = fields);
  }
  static async open({runtime, weights, limits, graph, chunk, worth}) {
    check(typeof runtime?.prepare === 'function', 'HOST', 'This runtime cannot prepare a plan');
    const usual = PROMPT_CHUNK[runtime.info?.().backend] ?? PROMPT_CHUNK.cpu;
    chunk ??= usual.tokens; worth ??= Math.max(2, Math.ceil(chunk * usual.worth / usual.tokens));
    integer(chunk, 1, 4096, 'Prompt chunk'); integer(worth, 2, 4096, 'Tokens worth a chunk');
    const plan = await prepareDecode(await graph(1), weights, limits);
    check(plan.tokens === 1, 'SHAPE', 'A decode graph covers one token');
    // The plan's arrays are its own or the weight store's, and neither is written to.
    const session = await runtime.prepare(plan.program, {resident: plan.resident, typedOutputs: true, owned: true});
    return new CachedDecoder(OPEN, {runtime, weights, limits, graph, chunk: Math.min(chunk, plan.context), worth, one: {plan, session}});
  }
  get context() { return this.#one.plan.context; }
  get plan() { return this.#one.plan; }
  /** The tokens the caches hold, which is where the next one goes. */
  get tokens() { return [...this.#tokens]; }
  get position() { return this.#tokens.length; }
  /** Why prompts go a token at a time, if a chunk graph was wanted and could not be had. */
  chunkUnavailable = null;
  /** The prompt graph, prepared when a prompt is first long enough to want it. */
  async #prompts(count) {
    if (this.#many !== undefined || count < this.#worth * PREPARE_FOR || this.#chunk < this.#worth) return this.#many ?? null;
    this.#many = null;
    try {
      const template = await this.#graph(this.#chunk);
      if (template) {
        const plan = await prepareDecode(template, this.#weights, this.#limits, {like: this.#one.plan});
        check(plan.tokens === this.#chunk && plan.context === this.context, 'SHAPE', 'The prompt graph is not a chunk of the decode graph');
        const session = await this.#runtime.prepare(plan.program, {resident: plan.resident, typedOutputs: true, owned: true, share: this.#one.session});
        this.#many = {plan, session};
      } else this.chunkUnavailable = 'This plugin builds no prompt chunks';
    } catch (error) { this.chunkUnavailable = `${error.code ?? 'ERROR'}: ${error.message ?? error}`; }
    return this.#many;
  }
  /** Runs `tokens` from the current position; `{logits, stats, backend}` after the last. */
  async #run(tokens, between) {
    let out = null;
    const many = await this.#prompts(tokens.length);
    for (let at = 0; at < tokens.length;) {
      await between?.();
      const left = tokens.length - at, count = many && left >= this.#worth ? Math.min(left, many.plan.tokens) : 1;
      const {plan, session} = count > 1 ? many : this.#one, position = this.#tokens.length, ids = tokens.slice(at, at + count);
      const step = await stepInputs(plan, this.#weights, count > 1 ? {position, tokens: ids, count} : {position, token: ids[0]});
      // Only the last token's logits are read: they are a vocabulary wide.
      const result = await session.run([step], {readback: left === count ? ['logits'] : [], owned: true});
      this.#tokens.push(...ids); at += count;
      if (left === count) out = {logits: result.outputs.logits, stats: result.stats, backend: result.backend};
    }
    check(out.logits?.data instanceof Float32Array && out.logits.shape.length === 2 && out.logits.shape[0] === 1, 'SHAPE',
      'A decode graph must return logits shaped [1, vocab_size]');
    return {...out, logits: out.logits.data};
  }
  async #alone(work) {
    check(!this.#busy, 'BUSY', 'Await the previous step');
    this.#busy = true;
    try { return await work(); } finally { this.#busy = false; }
  }
  #fits(count) {
    check(this.#tokens.length + count <= this.context, 'CONTEXT',
      `${this.#tokens.length + count} tokens do not fit a context of ${this.context}`);
  }
  /**
   * The logits after `tokens`, a whole prompt from position 0. What the caches
   * already hold of it is kept. `between` runs before each piece of work and
   * may throw to stop there (what has been run stays usable).
   */
  prompt(tokens, {between} = {}) {
    return this.#alone(async () => {
      check(Array.isArray(tokens) && tokens.length > 0, 'CONTEXT', 'A prompt has at least one token');
      let same = 0;
      while (same < tokens.length - 1 && same < this.#tokens.length && tokens[same] === this.#tokens[same]) same++;
      // Nothing to clear: a position is written before any mask opens it.
      this.#tokens.length = same;
      this.#fits(tokens.length - same);
      return this.#run(tokens.slice(same), between);
    });
  }
  /** The logits after one more token. */
  next(token) {
    return this.#alone(() => { this.#fits(1); return this.#run([token]); });
  }
  dispose() { this.#many?.session.dispose(); this.#one.session.dispose(); }
}
const OPEN = Symbol('open');
