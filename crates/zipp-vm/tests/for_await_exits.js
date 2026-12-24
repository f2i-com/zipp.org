// The turns a `for await` loop takes to end early, and what it reads.
const out = [];
const log = (...a) => out.push(a.join(' '));
// Runs `f` beside a counter of turns and logs the turn it ends in.
async function turns(name, f) {
  let n = 0, over = false;
  const tick = () => { n++; if (!over && n < 40) Promise.resolve().then(tick); };
  Promise.resolve().then(tick);
  let how;
  try { how = 'gave ' + await f(); } catch (e) { how = 'threw ' + (e instanceof TypeError ? "a TypeError" : e && e.message || e); }
  over = true;
  log(name, how, 'turn', n);
  for (let i = 0; i < 45; i++) await null;
}
function* gen(n) { try { for (let i = 0; i < n; i++) yield i; } finally { log('gen closed'); } }
async function* agen(n) { try { for (let i = 0; i < n; i++) yield i; } finally { log('agen closed'); } }
const iter = (ret, extra) => ({ i: 0, next() { return { value: this.i++, done: false }; }, [Symbol.iterator]() { return this; }, ...(ret ? { return: ret } : {}), ...extra });
const aiter = (ret, extra) => ({ i: 0, async next() { return { value: this.i++, done: false }; }, [Symbol.asyncIterator]() { return this; }, ...(ret ? { return: ret } : {}), ...extra });
const seen = { get done() { log('done read'); return true; }, get value() { log('value read'); return 5; } };
const sources = {
  array: () => [1, 2, 3], set: () => new Set([1, 2, 3]), map: () => new Map([[1, 2], [3, 4]]), string: () => 'abc',
  entries: () => [1, 2].entries(), gen: () => gen(3), agen: () => agen(3), helper: () => gen(3).map(x => x + 1),
  bare: () => iter(), nullReturn: () => iter(null, { return: null }), badReturn: () => iter(null, { return: 5 }),
  withReturn: () => iter(function (...a) { log('return', a.length); return { value: 1, done: true }; }),
  returnReads: () => iter(() => seen),
  returnPrimitive: () => iter(() => 7), returnUndefined: () => iter(() => undefined),
  returnThrows: () => iter(() => { throw new Error('from return'); }),
  returnGetter: () => iter(null, { get return() { log('return read'); throw new Error('from getter'); } }),
  returnRejects: () => iter(() => ({ value: Promise.reject(new Error('late')), done: true })),
  returnPromise: () => iter(() => ({ value: Promise.resolve(3), done: true })),
  returnDoneThrows: () => iter(() => ({ get done() { throw new Error('done threw'); } })),
  asyncBare: () => aiter(), asyncReturn: () => aiter(async (...a) => { log('areturn', a.length); return {}; }),
  asyncReturnPrimitive: () => aiter(async () => 7), asyncReturnPlain: () => aiter(() => ({})),
  asyncReturnThrows: () => aiter(() => { throw new Error('from return'); }),
  asyncReturnRejects: () => aiter(() => Promise.reject(new Error('from return'))),
};
const leave = {
  async break(s) { for await (const x of s) { break; } return 'b'; },
  async return(s) { for await (const x of s) { return 'r'; } },
  async throw(s) { for await (const x of s) { throw new Error('body'); } },
  async outer(s) { a: for (const q of [1, 2]) { for await (const x of s) { continue a; } } return 'o'; },
  async nested(s) { a: for await (const q of s) { for await (const x of [1, 2]) { break a; } } return 'n'; },
  async pattern(s) { for await (const { x } of s) { for await (const { y: { z } } of s) { } } return 'p'; },
};
// What the loop itself reads.
const reads = {
  async nextOnce() { let n = 0, k = 0; const it = { get next() { n++; return async () => ({ value: k, done: k++ > 3 }); }, [Symbol.asyncIterator]() { return this; } }; for await (const x of it) { } return n; },
  async nextOnceSync() { let n = 0, k = 0; const it = { get next() { n++; return () => ({ value: k, done: k++ > 3 }); }, [Symbol.iterator]() { return this; } }; for await (const x of it) { } return n; },
  async nextReplaced() { const r = [], it = aiter(); for await (const x of it) { r.push(x); it.next = async () => ({ value: 'other', done: x > 5 }); if (x === 'other' || r.length > 4) break; } return r; },
  async primitiveStep() { for await (const x of { [Symbol.asyncIterator]: () => ({ next: () => 5 }) }) { return 'in'; } return 'after'; },
  async primitiveStepSync() { for await (const x of { [Symbol.iterator]: () => ({ next: () => 5 }) }) { return 'in'; } return 'after'; },
  async undefinedStep() { for await (const x of { [Symbol.asyncIterator]: () => ({ next: async () => undefined }) }) { return 'in'; } return 'after'; },
  async nextThrows() { for await (const x of iter(null, { next() { throw new Error('next threw'); } })) { } },
  async nextThrowsAsync() { for await (const x of aiter(null, { next() { throw new Error('next threw'); } })) { } },
  async nextMissing() { for await (const x of { [Symbol.iterator]: () => ({}) }) { } },
  async nextMissingAsync() { for await (const x of { [Symbol.asyncIterator]: () => ({}) }) { } },
  async emptyArray() { for await (const x of []) { } return 'e'; },
  async wholeArray() { let s = 0; for await (const x of [1, 2, 3]) s += x; return s; },
  async promises() { let s = 0; for await (const x of [1, Promise.resolve(2), 3]) s += x; return s; },
  async arrayWithReturn() { const a = [1, 2]; a.return = () => { log('array return called'); return {}; }; for await (const x of a) break; return 'ok'; },
};
(async () => {
  for (const how in leave) for (const s in sources) await turns(how + ' ' + s, () => leave[how](sources[s]()));
  for (const r in reads) await turns(r, reads[r]);
  // The same once the functions are compiled.
  const mark = out.length;
  for (let i = 0; i < 300; i++) for (const s of ['array', 'gen', 'withReturn', 'asyncReturn']) for (const how of ['break', 'return', 'nested']) await leave[how](sources[s]());
  out.length = mark;
  for (const how in leave) for (const s in sources) await turns(how + ' ' + s, () => leave[how](sources[s]()));
  let h = 0; for (const l of out) for (let i = 0; i < l.length; i++) h = (Math.imul(h, 31) + l.charCodeAt(i)) | 0;
  console.log(out.join('\n')); console.log(out.length, h);
})();
