// Object rest by the source's layout: which keys are left, in what order, as what properties.
const show = (o) => { const d = Object.getOwnPropertyDescriptors(o); return Reflect.ownKeys(d).map((k) => `${String(k)}=${typeof d[k].value === 'object' && d[k].value ? 'obj' : String(d[k].value)}${d[k].writable ? 'w' : ''}${d[k].enumerable ? 'e' : ''}${d[k].configurable ? 'c' : ''}`).join(' ') + (Object.getPrototypeOf(o) === Object.prototype ? '' : ' !proto') + (Object.isExtensible(o) ? '' : ' !ext'); };
const A = (o) => { const { a, ...r } = o; return r; };
const AB = (o) => { const { a, b, ...r } = o; return r; };
const B = ({ b, ...r }) => r;
const All = ({ ...r }) => r;
const K = (o, k) => { const { [k]: x, ...r } = o; return r; };
const Q = (o) => { const { 'x-y': q, 0: z, ...r } = o; return r; };
const Def = ({ a = 'dflt', b: { c } = { c: 'cc' }, ...r }) => [a, c, r];
const fs = { A, AB, B, All, Q };
class P { constructor() { this.a = 1; this.b = 2; this.c = 3; } get g() { return 1; } m() {} }
class PP extends P { #h = 5; d = 4; h() { return this.#h; } }
const big = (n) => { const o = {}; for (let i = 0; i < n; i++) o['k' + i] = i; o.a = 'A'; return o; };
const sym = Symbol('s'), log = [];
const makers = {
  plain: () => ({ a: 1, b: 2, c: 3 }),
  other: () => ({ c: 3, b: 2, a: 1 }),
  noA: () => ({ b: 2, c: 3 }),
  only: () => ({ a: 1 }),
  onlyAB: () => ({ a: 1, b: 2 }),
  empty: () => ({}),
  inst: () => new P(),
  sub: () => new PP(),
  frozen: () => Object.freeze({ a: 1, b: 2, c: 3 }),
  sealed: () => Object.seal({ a: 1, b: 2, c: 3 }),
  hiddenC: () => Object.defineProperty({ a: 1, b: 2, c: 3 }, 'c', { enumerable: false }),
  hiddenLate: () => Object.defineProperty({ a: 1, b: 2 }, 'c', { value: 3 }),
  readonly: () => Object.defineProperty({ a: 1, b: 2, c: 3 }, 'c', { writable: false }),
  getter: () => ({ a: 1, get b() { log.push('b'); return 'gb'; }, c: 3 }),
  getterA: () => ({ get a() { log.push('a'); return 'ga'; }, b: 2, c: 3 }),
  defGet: () => Object.defineProperty({ a: 1, b: 2, c: 3 }, 'c', { get() { log.push('c'); return 'gc'; } }),
  symbol: () => ({ a: 1, [sym]: 's', b: 2, c: 3 }),
  index: () => ({ b: 2, 7: 'seven', a: 1, 0: 'zero', c: 3 }),
  dash: () => ({ 'x-y': 1, a: 1, '01': 'x', '-1': 'y', '@@z': 'z', '@q': 'q' }),
  nullp: () => Object.assign(Object.create(null), { a: 1, b: 2, c: 3 }),
  inherit: () => Object.assign(Object.create({ z: 1, c: 'proto' }), { a: 1, b: 2 }),
  protoKey: () => JSON.parse('{"a":1,"__proto__":{"evil":1},"c":3}'),
  protoSet: () => ({ a: 1, __proto__: { z: 9 }, c: 3 }),
  deleted: () => { const o = { a: 1, b: 2, c: 3, d: 4 }; delete o.b; return o; },
  readded: () => { const o = { a: 1, b: 2, c: 3 }; delete o.a; o.a = 9; return o; },
  b16: () => big(16), b17: () => big(17), b31: () => big(31), b32: () => big(32), b60: () => big(60),
  array: () => ['x', 'y'], str: () => 'hey', num: () => 5, fn: () => Object.assign(() => 1, { a: 1, b: 2 }),
  proxy: () => new Proxy({ a: 1, b: 2, c: 3 }, { ownKeys(t) { log.push('keys'); return Reflect.ownKeys(t); }, get(t, k) { log.push('get ' + String(k)); return t[k]; }, getOwnPropertyDescriptor(t, k) { log.push('desc ' + String(k)); return Reflect.getOwnPropertyDescriptor(t, k); } }),
  undef: () => ({ a: undefined, b: undefined, c: null }), date: () => Object.assign(new Date(0), { a: 1, b: 2 }), map: () => new Map([[1, 2]]), args: () => (function () { return arguments; })('p', 'q'),
};
const seen = {};
for (let round = 0; round < 60; round++) for (const m in makers) for (const f in fs) {
  log.length = 0; const src = makers[m](), before = show(Object(src)); log.length = 0;
  const r = fs[f](src), got = show(r) + ' | ' + log.join(), key = m + '.' + f;
  if (seen[key] === undefined) { seen[key] = got; console.log(key, got); } else if (seen[key] !== got) console.log('CHANGED', round, key, got);
  if (r === src) console.log('SAME', key);
  // Changing the copy leaves its source, and the next copy of that layout, alone.
  for (const k of Object.keys(r)) r[k] = 'changed'; r.extra = 1; delete r.c; if (round % 7 === 0) Object.freeze(r);
  if (show(Object(src)) !== before) console.log('SOURCE', key);
}
// One place in the code, many layouts; many places, one layout.
let sum = 0; for (let i = 0; i < 20000; i++) { const o = i & 1 ? { a: i, b: 1, c: 2 } : i & 2 ? { b: i, a: 1 } : { q: i, a: 2, z: 3 }; const { a, ...r } = o; for (const k in r) sum += r[k]; sum += Object.keys(r).length * a & 7; } console.log(sum);
const same = { a: 1, b: 2, c: 3, d: 4 }; let t = 0; for (let i = 0; i < 9000; i++) { const { a, ...x } = same, { b, ...y } = same, { c, d, ...z } = same, { ...w } = same; t += Object.keys(x).join('') === 'bcd' && Object.keys(y).join('') === 'acd' && Object.keys(z).join('') === 'ab' && Object.keys(w).join('') === 'abcd'; } console.log(t);
for (let i = 0; i < 3000; i++) { K(makers.plain(), 'abc'[i % 3]); Def(makers.noA()); } console.log(show(K(makers.plain(), 'b')), show(K(makers.symbol(), sym)), show(K(makers.index(), 7)), show(K(makers.plain(), 'zz')), JSON.stringify(Def({ a: 0, b: { c: 1, d: 2 }, e: 5 })), JSON.stringify(Def({ e: 5 })));
for (const bad of [null, undefined]) for (const f in fs) try { fs[f](bad); console.log('none'); } catch (e) { console.log(f, e.name); }
// Copies stay whole while others are made, and hold what they hold.
const keep = []; for (let i = 0; i < 30000; i++) { const r = A({ a: i, b: { i }, c: 's' + i }); if (i % 100 === 0) keep.push(r); } console.log(keep.every((r, i) => r.b.i === i * 100 && r.c === 's' + i * 100), keep.length);
// A copy grows as any object does, and its prototype is looked up afresh.
const g = A(makers.plain()); g.a = 'new'; g.z = 1; console.log(show(g), Object.keys(g).join()); Object.prototype.inh = 'p'; console.log(A(makers.plain()).inh, show(A(makers.plain()))); delete Object.prototype.inh;
Object.defineProperty(Object.prototype, 'b', { set() { console.log('setter ran'); }, configurable: true }); console.log(show(A(makers.plain()))); delete Object.prototype.b;
const nest = ({ p: { a, ...in1 }, ...out }) => [in1, out]; for (let i = 0; i < 500; i++) nest({ p: { a: 1, b: 2 }, q: 3 }); console.log(JSON.stringify(nest({ p: { a: 1, b: 2 }, q: 3 })));
