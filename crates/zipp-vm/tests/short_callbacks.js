// Callback methods of short arrays: compiled code runs the callback's direct
// entry from one small loop, and what cannot go that way takes over from the
// element it stopped at, with what was collected so far.
'use strict';
const N = 400;
const log = (...a) => console.log(...a);
const show = v => Array.isArray(v) ? '[' + Array.from({ length: v.length }, (_, i) => i in v ? show(v[i]) : '-').join() + ']' : typeof v === 'string' ? `'${v}'` : Object.is(v, -0) ? '-0' : v && typeof v === 'object' ? JSON.stringify(v) : String(v);
const tried = f => { try { return f(); } catch (e) { return e instanceof Error ? e.name : 'threw ' + show(e); } };
const rep = (f, n = N) => { let r; for (let i = 0; i < n; i++) r = f(i); return r; };

const METHODS = {
  map: (a, f) => a.map(f), filter: (a, f) => a.filter(f), forEach: (a, f) => a.forEach(f), some: (a, f) => a.some(f),
  every: (a, f) => a.every(f), find: (a, f) => a.find(f), findIndex: (a, f) => a.findIndex(f),
  reduce: (a, f) => a.reduce(f, 10), fold: (a, f) => a.reduce(f),
};
// Each element kind after the callback was compiled for small integers.
{
  const CALLBACKS = {
    inc: x => x + 1, odd: x => x % 2 === 1, big: x => x > 2, id: x => x, nth: (x, i) => i * 2 + x, last: (x, i, a) => a.length === i + 1,
    sum: (a, x) => a + x, sumAt: (a, x, i) => a + x * i, prop: x => x.q, neg: x => -x, str: x => 'v' + x, obj: x => ({ v: x }),
  };
  const ARRAYS = [[], [1], [1, 2, 3], [1, 2, 3, 4, 5, 6, 7, 8], [1, 2, 3, 4, 5, 6, 7, 8, 9], [1.5, 2.5, -0], [1, 2147483647, 1], [1, 'a', 3], [1, null, 2, undefined],
    [1, , 3], [, , 1], [true, false], ['x', '', 'yz'], [{ q: 1 }, { q: 0, z: 1 }, { z: 1, q: 'k' }], [1, 2n], [1, Symbol.iterator], [NaN, 1], [3, 4, { valueOf() { return 7; } }]];
  for (const m in METHODS) {
    const out = [];
    for (const c in CALLBACKS) {
      const call = METHODS[m], f = CALLBACKS[c];
      rep(i => tried(() => call(ARRAYS[2 + (i & 1)], f)));
      out.push(c + ':' + ARRAYS.map(a => { let r; for (let i = 0; i < 6; i++) r = tried(() => show(call(a, f))); return r; }).join(' '));
    }
    log(m + '\n ' + out.join('\n '));
  }
}
// thisArg, a callback that is no function, a missing one, and one on no elements.
{
  const T = { k: 10, up(a) { return a.map(function (x) { return x + this.k; }, this); }, arrow(a) { return a.map(x => x + this.k, { k: 0 }); } };
  log(show(rep(() => T.up([1, 2]))), show(rep(() => T.arrow([1, 2]))), show(rep(() => [1, 2].some(function () { return this === undefined; }))));
  const bad = (a, f) => a.map(f), badSome = (a, f) => a.some(f), badReduce = (a, f) => a.reduce(f), badFold = (a, f) => a.reduce(f, 'seed');
  const good = x => x;
  rep(i => { bad([1], good); badSome([1], good); badReduce([1, 2], good); badFold([1], good); });
  for (const a of [[], [1]]) for (const f of [undefined, null, 1, {}, 'f', class { }, Math.abs, good.bind(null), String, Boolean, new Proxy(good, {})]) log([bad, badSome, badReduce, badFold].map(g => tried(() => show(g(a, f)))).join(' '));
  log(tried(() => [].reduce(good)), tried(() => [, ,].reduce(good)), show([].reduce(good, undefined)), show([, 5].reduce(good)));
}
// The callback changes the array it is called over.
{
  const run = (m, a, f) => tried(() => show(METHODS[m](a, f)));
  const acts = {
    grow: a => (x, i) => { if (i === 1) a.push(9); return x > 0; }, shrink: a => (x, i) => { if (i === 1) a.length = 2; return x > 0 && x < 9; },
    empty: a => x => { a.length = 0; return x; }, later: a => (x, i) => { if (i === 0) a[2] = 'new'; return x; }, hole: a => (x, i) => { if (i === 0) delete a[1]; return x; },
    proto: a => (x, i) => { if (i === 0) a.extra = 1; return x; }, own: a => (x, i) => { if (i === 0) Object.defineProperty(a, 2, { get() { return 'got'; }, configurable: true }); return x; },
    sort: a => (x, i) => { if (i === 0) a.reverse(); return x; }, itself: a => (x, i) => { if (i === 0) a[0] = 100; return x; },
  };
  for (const k in acts) {
    let r; rep(i => { r = ['map', 'filter', 'some', 'every', 'find', 'findIndex'].map(m => { const a = [1, 2, 3, 4]; return run(m, a, acts[k](a)) + '/' + a.length; }); }, 60);
    log(k, r.join(' '));
  }
  const acc = rep(() => { const a = [1, 2, 3]; return a.reduce((s, x, i) => { if (i === 1) a.push(4), a[2] = 30; return s + x; }); }); log(acc);
}
// Throwing at an element, and what was called before.
{
  let seen = 0;
  const f = (x, i) => { seen++; if (x === 13) throw new RangeError('at ' + i); return x; };
  const call = (a, m) => METHODS[m](a, f), out = [];
  rep(i => call([1, 2, 3], ['map', 'some', 'every', 'filter', 'forEach', 'find'][i % 6]));
  for (const m of ['map', 'filter', 'forEach', 'some', 'every', 'find', 'reduce']) { seen = 0; let msg = 'none'; try { call([1, 0, 13, 4], m); } catch (e) { msg = e.message; } out.push(`${m}:${msg}:${seen}`); }
  log(out.join(' '));
  const g = x => x.a.b; const p = a => a.map(g); rep(() => p([{ a: { b: 1 } }, { a: { b: 2 } }]));
  log(tried(() => p([{ a: { b: 1 } }, {}, { a: { b: 3 } }])), tried(() => p([{ a: { b: 1 } }, null])), show(p([{ a: { b: 1 } }, { a: {} }])));
}
// Results are arrays of their own, and closures keep what they captured.
{
  const maps = []; rep(i => { const r = [i, i + 1].map(x => x * 2); r.push(i); maps.push(r); });
  log(show(maps[0]), show(maps[299]), new Set(maps).size);
  const none = rep(i => { const r = [i].filter(x => x < 0); r.push('p' + i); return r; }); log(show(none), show([1].filter(x => x < 0)), show(rep(() => [].map(x => x))));
  const by = k => a => a.map(x => x + k), two = [by(1), by('s')]; log(show(rep(i => two[i & 1]([1, 2])))); let k = 0; const live = a => a.filter(x => x > k); rep(i => { k = i % 3; live([1, 2]); }); k = 1; log(show(live([1, 2])));
  const objs = rep(i => [1, 2, 3].map(x => ({ x, s: 'a' + x + i }))); log(show(objs));
  const deep = n => [1, 2].map(x => n > 0 ? deep(n - 1).length + x : x); log(show(rep(() => deep(3), 50)));
  const strs = rep(i => ['a', 'b' + i, 'c'].map(s => s + s).filter(s => s !== 'aa').reduce((a, s) => a + '|' + s, '')); log(strs);
}
// Not plain arrays.
{
  class A extends Array { } const sub = A.from([1, 2, 3]), inc = x => x + 1, m = a => a.map(inc);
  rep(() => m([1, 2])); const r = rep(() => m(sub)); log(r instanceof A, show([...r]));
  log(show(m(Object.freeze([1, 2]))), show((function () { return Array.prototype.map.call(arguments, inc); })(4, 5)), show(Array.prototype.map.call('12', inc)));
  const own = [1, 2]; own.map = () => 'own'; log(m(own)); const other = [1, 2]; Object.setPrototypeOf(other, { map: f => 'proto ' + f(1) }); log(m(other));
  const sp = [1, 2]; sp.constructor = { [Symbol.species]: function (n) { this.made = n; } }; log(JSON.stringify(m(sp)));
  const c = Array.prototype.constructor; Array.prototype.constructor = { [Symbol.species]: function (n) { this.all = n; } }; log(JSON.stringify(rep(() => m([5, 6])))); Array.prototype.constructor = c; log(show(m([5, 6])));
  Array.prototype[1] = 'up'; log(show(m([1, , 3])), show([, ,].filter(x => x))); delete Array.prototype[1]; log(show(m([1, , 3])));
  const real = Array.prototype.map; Array.prototype.map = function (f) { return 'patched ' + this.length; }; log(m([1, 2])); Array.prototype.map = real; log(show(m([1, 2])));
}
