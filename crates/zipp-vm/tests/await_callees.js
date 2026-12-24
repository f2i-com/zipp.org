// `await` of calls that are waiting themselves: the order of everything that
// the caller, the callee and other jobs do, whoever else holds the promise.
let out = [];
const log = (...a) => out.push(a.join(' '));
const show = (v) => v === undefined ? 'u' : v instanceof Error ? 'E:' + v.message : v && typeof v === 'object' ? (v instanceof Promise ? 'promise' : JSON.stringify(v)) : String(v);
const later = (v, n = 1) => { let p = Promise.resolve(v); while (n--) p = p.then((x) => x); return p; };
const ticks = (name, n) => { let i = 0; const f = () => { log(name, i); if (++i < n) Promise.resolve().then(f); }; Promise.resolve().then(f); };
let held;
const calls = {
  async one(x) { await null; return x; },
  async two(x) { await null; log('two'); await 0; return x + 1; },
  async pends(x) { await null; await later(x, 3); return x; },
  async pendsFirst(x) { await later(x, 2); await null; return x; },
  async throws(x) { await null; throw new Error('t' + x); },
  async rejects(x) { await null; return Promise.reject(new Error('r' + x)); },
  async returnsPromise(x) { await null; return later(x); },
  async returnsThenable(x) { await null; return { then(r) { log('then'); r(x); } }; },
  async queues(x) { await null; Promise.resolve().then(() => log('job', x)); return x; },
  async queuesBefore(x) { Promise.resolve().then(() => log('before', x)); await null; return x; },
  async queuesMany(x) { await null; for (let i = 0; i < 3; i++) Promise.resolve(i).then((v) => log('many', v)); await null; log('go on'); return x; },
  async holds(x) { await null; held.then((v) => log('held', show(v)), (e) => log('held', show(e))); await null; return x; },
  async holdsPends(x) { await null; held.then((v) => log('held', show(v))); await later(0, 2); return x; },
  async holdsThrows(x) { await null; held.catch((e) => log('held', show(e))); throw new Error('h' + x); },
  async nested(x) { const a = await calls.one(x); const b = await calls.two(a); return a + b; },
  async deep(x) { return x > 0 ? 1 + await calls.deep(x - 1) : (await null, 0); },
  async deepAwait(x) { await null; return x > 0 ? 1 + await calls.deepAwait(x - 1) : 0; },
  async finals(x) { try { await null; return x; } finally { log('f1'); await null; log('f2'); } },
  async catches(x) { try { await calls.throws(x); } catch (e) { log('c', e.message); return await calls.one(x); } },
  async loops(x) { let s = 0; for (let i = 0; i < 3; i++) s += await calls.one(i); return s; },
  async all(x) { return (await Promise.all([calls.one(x), calls.two(x), x])).join(); },
  async gen(x) { const g = (async function* () { yield x; await null; yield x + 1; })(); const a = await g.next(); const b = await g.next(); const c = await g.next(); return show([a, b, c]); },
  async genAhead(x) { const g = (async function* () { await null; yield x; log('on'); yield x + 1; })(); const p = g.next(), q = g.next(); q.then((r) => log('q', show(r))); return show([await p, await q, await g.return(4)]); },
  async genThrows(x) { const g = (async function* () { await null; throw new Error('g'); })(); try { await g.next(); } catch (e) { log(e.message); } return show(await g.next()); },
};
const callers = {
  async plain(f) { for (let i = 0; i < 3; i++) log('=', show(await f(i))); },
  async holding(f) { for (let i = 0; i < 3; i++) { held = f(i); log('=', show(await held)); } },
  async first(f) { await null; for (let i = 0; i < 3; i++) { held = f(i); held.then((v) => log('early', show(v)), (e) => log('early', show(e))); log('=', show(await held)); } },
  async caught(f) { await null; for (let i = 0; i < 3; i++) { try { held = f(i); log('=', show(await held)); } catch (e) { log('x', e.message); } finally { log('done', i); } } },
  async between(f) { await null; for (let i = 0; i < 3; i++) { held = f(i); Promise.resolve().then(() => log('mine', i)); log('=', show(await held)); } },
  async late(f) { await null; for (let i = 0; i < 3; i++) { held = f(i); held.catch(() => { }); await null; log('=', show(await held)); } },
  async twice(f) { await null; const p = f(1), q = f(2); held = p; q.catch(() => { }); log('=', show(await p), show(await q)); },
  async inGenerator(f) { await null; const g = (async function* () { for (let i = 0; i < 3; i++) { held = f(i); yield await held; } })(); for await (const v of g) log('=', show(v)); },
  async yielded(f) { await null; const g = (async function* () { for (let i = 0; i < 3; i++) { held = f(i); yield held; } })(); for await (const v of g) log('=', show(v)); },
};
async function one(c, f, other) {
  held = Promise.resolve('none'); if (other) ticks('t', other);
  try { await callers[c](calls[f]); log('ok'); } catch (e) { log('caught', e.message); }
  await later(0, 24);
}
(async () => {
  let first;
  for (let round = 0; round < 6; round++) {
    out = [];
    for (const f in calls) for (const c in callers) for (const other of [0, 16]) { log('---', f, c, other); await one(c, f, other); }
    if (!round) { first = out.join('\n'); console.log(first); } else console.log(round, out.join('\n') === first);
  }
})();
