// `yield*` in an async generator over sync and async iterators: what each
// next, throw and return of the outer generator reads, calls and gives, and
// in which turn.
const out = [];
const log = (...a) => out.push(a.join(' '));
const show = (v) => v === undefined ? 'u' : v === null ? 'n' : v instanceof TypeError ? 'TypeError' : v instanceof Error ? 'E:' + v.message : typeof v === 'object' ? (v instanceof Promise ? 'promise' : '{' + Object.keys(v).map((k) => k + ':' + show(v[k])) + '}') : String(v);
const later = (v) => Promise.resolve().then(() => v), bad = (m) => { const p = Promise.reject(new Error(m)); p.catch(() => { }); return p; };
const base = (sym, extra, wrap = (r) => r) => ({ i: 0, next(...a) { log('next', a.length, show(a[0])); return wrap({ value: this.i++, done: this.i > 3 }); }, [sym]() { return this; }, ...extra });
const S = Symbol.iterator, A = Symbol.asyncIterator;
const kinds = {
  array: () => [1, later(2), 3], set: () => new Set([1, 2]), string: () => 'ab', empty: () => [], rejecting: () => [1, bad('elem'), 3],
  syncGen: () => (function* () { try { const x = yield 1; log('sent', show(x)); yield later(2); return later('end'); } finally { log('syncGen closed'); } })(),
  asyncGen: () => (async function* () { try { const x = yield 1; log('sent', show(x)); yield 2; return 'end'; } catch (e) { log('caught', show(e)); yield 'c'; } finally { log('asyncGen closed'); } })(),
  bareSync: () => base(S), bareAsync: () => base(A, {}, later),
  syncAll: () => base(S, { throw(e) { log('throw', show(e)); return { value: later('t'), done: false }; }, return(...a) { log('return', a.length, show(a[0])); return { value: later('r'), done: true }; } }),
  asyncAll: () => base(A, { async throw(e) { log('throw', show(e)); return { value: 't', done: true }; }, async return(v) { log('return', show(v)); return { value: 'r', done: false }; } }, later),
  syncDoneThrow: () => base(S, { throw(e) { return { value: later('td'), done: true }; } }),
  syncReturnOnly: () => base(S, { return(...a) { log('return', a.length); return {}; } }),
  syncReturnThrows: () => base(S, { return() { log('return'); throw new Error('close'); } }),
  asyncReturnOnly: () => base(A, { async return(...a) { log('return', a.length); return {}; } }, later),
  asyncReturnRejects: () => base(A, { return() { log('return'); return bad('close'); } }, later),
  primitiveThrow: () => base(S, { throw() { return 5; } }), uncallable: () => base(S, { throw: 5, return: 6 }),
  rejectingValue: () => base(S, { next() { return { value: bad('value'), done: false }; }, return() { log('closed'); return {}; } }),
  rejectingDone: () => base(S, { next() { return { value: bad('value'), done: true }; }, return() { log('closed'); return {}; } }),
  getters: () => base(S, { next() { return { get done() { log('done'); return false; }, get value() { log('value'); return 7; } }; } }),
  doneThrows: () => base(S, { next() { return { get done() { throw new Error('done'); } }; } }),
  primitiveStep: () => base(S, { next: () => 5 }), primitiveStepAsync: () => base(A, { next: () => 5 }),
  thenableValue: () => base(S, { next() { return { value: { then(r) { log('then'); r('T'); } }, done: this.i++ > 0 }; } }),
};
const drives = {
  walk: ['next', 'next', 'next', 'next', 'next'], throwFirst: ['throw'], throwAfter: ['next', 'throw', 'next', 'next'], returnAfter: ['next', 'return', 'next'],
  mixed: ['next', 'next', 'throw', 'return', 'next'],
};
async function* outer(src) { try { log('result', show(yield* src)); } catch (e) { log('outer caught', show(e)); yield 'recovered'; } return 'over'; }
async function drive(kind, steps, together) {
  const g = outer(kinds[kind]()); let turn = 0, live = true;
  const tick = () => { turn++; if (live && turn < 60) Promise.resolve().then(tick); };
  Promise.resolve().then(tick);
  const all = [];
  steps.forEach((m, i) => { all.push(() => (m === 'next' ? g.next('s' + i) : m === 'throw' ? g.throw(new Error('in')) : g.return('ret')).then((r) => log(m, show(r), '@' + turn), (e) => log(m, 'failed', show(e), '@' + turn))); });
  if (together) await Promise.all(all.map((f) => f())); else for (const f of all) await f();
  live = false; for (let i = 0; i < 62; i++) await null;
}
(async () => {
  for (const k in kinds) for (const d in drives) for (const t of [false, true]) { log('---', k, d, t); await drive(k, drives[d], t); }
  console.log(out.join('\n'));
  const cold = out.join('\n'); let same = 0;
  for (let i = 0; i < 6; i++) { out.length = 0; for (const k in kinds) for (const d in drives) for (const t of [false, true]) { log('---', k, d, t); await drive(k, drives[d], t); } if (out.join('\n') === cold) same++; }
  console.log(same);
})();
