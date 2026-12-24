// Steps of async generators read by `for await` and `yield*`, with and without
// other jobs waiting: the order of everything both sides and the other jobs do.
let out = [];
const log = (...a) => out.push(a.join(' '));
const later = (v, n = 1) => { let p = Promise.resolve(v); while (n--) p = p.then((x) => x); return p; };
const ticks = (name, n) => { let i = 0; const f = () => { log(name, i); if (++i < n) Promise.resolve().then(f); }; Promise.resolve().then(f); };
const show = (r) => r === undefined ? 'u' : r && typeof r === 'object' ? JSON.stringify(r) : String(r);
let self;
const gens = {
  async *plain() { for (let i = 0; i < 4; i++) { log('make', i); yield i; } return 'end'; },
  async *awaits() { for (let i = 0; i < 4; i++) { const v = await i; log('a', v); await null; yield v; } },
  async *pending() { for (let i = 0; i < 4; i++) { const v = await later(i, i); log('p', v); yield v; } },
  async *promises() { yield later(1); yield Promise.resolve(2); try { yield Promise.reject(new Error('r')); } catch (e) { log('in', e.message); yield 'after'; } },
  async *throws() { yield 1; await 0; throw new Error('gen'); },
  async *throwsFirst() { throw new Error('first'); },
  async *closes() { try { yield 1; yield 2; yield 3; } finally { log('fin'); await 0; log('fin2'); } },
  async *queues() { for (let i = 0; i < 3; i++) { Promise.resolve().then(() => log('job', i)); yield i; } },
  async *queuesLate() { for (let i = 0; i < 3; i++) { await 0; Promise.resolve().then(() => log('job', i)); yield i; } },
  async *asksItself() { const g = self; yield 'x'; g.next('own').then((r) => log('own', show(r))); log('sent', show(yield 'a')); log('sent', show(yield 'b')); yield 'c'; },
  async *asksItselfLate() { const g = self; await 0; g.next('own').then((r) => log('own', show(r))); g.next('own2').then((r) => log('own2', show(r))); log('sent', show(yield 'a')); await 0; log('sent', show(yield 'b')); yield 'c'; },
  async *asksThenPends() { const g = self; await 0; g.next(7).then((r) => log('own', show(r))); await later(0, 2); log('sent', show(yield 'a')); yield 'b'; },
  async *asksThenThrows() { const g = self; await 0; g.next().then((r) => log('own', show(r))); throw new Error('t'); },
  async *asksThenEnds() { const g = self; await 0; g.next().then((r) => log('own', show(r))); g.return(5).then((r) => log('ret', show(r))); return 9; },
  async *returnsItself() { const g = self; yield 1; await 0; g.return('early').then((r) => log('ret', show(r))); try { yield 2; } finally { log('cleanup'); } },
  async *thenables() { yield { then(r) { log('then'); r('T'); } }; yield 2; },
  async *nested() { for await (const v of gens.awaits()) { log('n', v); yield v * 2; } },
  async *delegates() { log('got', show(yield* gens.plain())); yield* gens.awaits(); yield* [later(8), 9]; },
  async *deep() { yield* (async function* () { yield* gens.nested(); yield* gens.closes(); })(); },
  async *patched() { yield 1; await 0; let n = 0; Object.defineProperty(Object.prototype, 'then', { configurable: true, get() { if (n++ < 3) log('then read'); return undefined; } }); yield 2; await 0; delete Object.prototype.then; yield 3; },
  async *callsBack() { const me = async () => { for await (const v of gens.plain()) log('inner', v); return 'cb'; }; yield me(); log('mid'); yield await me(); },
  async *stack() { let d = 0; const f = (n) => n ? f(n - 1) : ++d; for (let i = 0; i < 3; i++) { f(50); yield d; } },
};
const reads = {
  async all(g) { for await (const v of g) log('v', show(v)); },
  async slow(g) { for await (const v of g) { log('v', show(v)); await later(0, 2); } },
  async early(g) { for await (const v of g) { log('v', show(v)); if (v === 2 || v === 'b') break; } log('left'); },
  async queueing(g) { for await (const v of g) { log('v', show(v)); Promise.resolve().then(() => log('between')); } },
  async after(g) { await 0; await 0; for await (const v of g) log('v', show(v)); },
  async byHand(g) { for (let i = 0; i < 6; i++) { const r = await g.next(i); log('r', show(r)); } },
  async together(g) { const a = [g.next(1), g.next(2), g.return('q'), g.next(3)]; for (const p of a) log('r', show(await p)); },
  async through(g) { const h = (async function* () { return yield* g; })(); for await (const v of h) log('v', show(v)); },
};
async function one(g, r, other) {
  self = gens[g](); if (other) ticks('t', other);
  try { await reads[r](self); log('ok'); } catch (e) { log('caught', e.message); } finally { delete Object.prototype.then; }
  await later(0, 30);
}
(async () => {
  let first;
  for (let round = 0; round < 5; round++) {
    out = [];
    for (const g in gens) for (const r in reads) for (const other of [0, 25]) { log('---', g, r, other); await one(g, r, other); }
    if (!round) { first = out.join('\n'); console.log(first); } else console.log(round, out.join('\n') === first);
  }
})();
