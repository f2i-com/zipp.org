'use strict';
const out = []; const log = (n, v) => out.push(n + ': ' + (typeof v === 'string' ? v : JSON.stringify(v)));
const hot = (n, f, reps = 3000) => { let r; for (let i = 0; i < reps; i++) r = f(i); log(n, r); };
const { keys } = Object;
const S = Symbol('s');
class P { #x = 1; constructor() { this.a = 1; this.b = 2; } get x() { return this.#x; } static s = 1; }
const make = [
  () => ({}), () => ({ a: 1 }), () => ({ a: 1, b: 2, c: 3 }), () => ({ a: 1, b: 2, c: 3, d: 4 }), () => ({ a: 1, b: 2, c: 3, d: 4, e: 5 }),
  () => ({ z: 1, 10: 2, 2: 3, y: 4 }), () => ({ [S]: 1, a: 2 }), () => new P(), () => P, () => [1, 2, 3], () => [1, , 3],
  () => Object.assign([1], { q: 1 }), () => Object.create({ inherited: 1 }, { own: { value: 1, enumerable: true }, hid: { value: 2 } }),
  () => Object.assign(Object.create(null), { n: 1, m: 2 }), () => Object.freeze({ f: 1, g: 2 }), () => function f() {}, () => new Map([[1, 2]]),
  () => { const o = { a: 1, b: 2, c: 3 }; delete o.a; return o; }, () => { const o = {}; for (let i = 0; i < 40; i++) o['k' + i] = i; return o; },
  () => new Proxy({ a: 1, b: 2 }, { ownKeys: () => ['b', 'a'] }), () => 'str', () => 5, () => new String('ab'), () => new Uint8Array(3),
  () => ({ get g() { throw new Error('read'); }, h: 1 }), () => (function () { return arguments; })(1, 2),
];
const forIn = o => { const r = []; for (const k in o) r.push(k); return r; };
const forOf = o => { const r = []; for (const k of keys(o)) r.push(k); return r; };
make.forEach((m, i) => {
  hot('keys ' + i, () => keys(m())); hot('Object.keys ' + i, () => Object.keys(m())); hot('for-in ' + i, () => forIn(m())); hot('for-of ' + i, () => forOf(m()));
  const o = m(); hot('same ' + i, () => keys(o).length + Object.keys(o).length + forIn(o).length);
});
// Each list is its own.
hot('fresh lists', i => { const o = { a: 1, b: 2 }; const x = keys(o), y = Object.keys(o); x.push('c'); y.length = 0; x[0] = 'q'; return [x, y, keys(o), Object.keys(o), x === y, forIn(o)]; });
hot('empty lists', i => { const o = {}; const x = keys(o), y = Object.keys(o); x.push(i & 1); return [x.length, y, keys(o), forIn(o)]; });
hot('grown list', i => { const x = keys({ a: 1 }); for (let j = 0; j < 20; j++) x.push(j); return [x.length, x[0], x[20], keys({ a: 1 })]; });
hot('list methods', i => keys({ b: 1, a: 2, c: 3 }).sort().map(k => k + k).concat(keys({ z: 1 })).reverse().join());
// for-in: changes while running.
hot('deleted ahead', () => { const o = { a: 1, b: 2, c: 3 }, r = []; for (const k in o) { r.push(k); if (k === 'a') delete o.b; } return r; });
hot('added while running', () => { const o = { a: 1, b: 2 }, r = []; for (const k in o) { r.push(k); if (r.length < 9) o['n' + r.length] = 1; } return r.slice(0, 2); });
hot('nested', () => { const o = { a: 1, b: 2, c: 3 }; let r = ''; for (const j in o) for (const k in o) { if (k === 'c') break; if (j === 'b') continue; r += j + k; } return r; });
hot('nested, inner delete', () => { const o = { a: 1, b: 2, c: 3 }; let r = ''; for (const j in o) for (const k in o) { r += j + k; delete o.b; } return r; });
hot('throws out', i => { const o = { a: 1, b: 2 }; try { for (const k in o) if (k === 'b') throw k + (i & 1); } catch (e) { return e; } });
hot('values', () => { const o = { a: 1, b: 2, c: 3 }; let s = 0; for (const k in o) s += o[k]; return s; });
hot('nullish', () => [forIn(null), forIn(undefined), forIn(''), forIn('xy'), forIn(3)]);
function C() { this.own = 1; } C.prototype.up = 1;
hot('prototype', () => forIn(new C()));
// for-of over an array that starts empty.
const later = []; let seen = '';
for (let i = 0; i < 3000; i++) { for (const v of later) seen += v; if (i === 2990) later.push('x'); if (i === 2995) later.push('y'); }
log('empty, then not', seen);
hot('grows while running', () => { const a = []; let n = 0; for (const v of a) n++; a.push(1); for (const v of a) { n++; if (a.length < 5) a.push(v); } return n; });
hot('hole', () => { const r = []; for (const v of [, 1]) r.push(v === undefined); return r; });
// Object.prototype gains an enumerable property, then loses it.
const o3 = { a: 1 };
const f3 = () => forIn(o3).concat(forIn({})).join();
hot('before', f3); Object.prototype.extra = 1; hot('during', f3); hot('keys during', () => keys({})); delete Object.prototype.extra; hot('after', f3);
const q = { m: 1 }; hot('own proto before', () => forIn(q)); Object.setPrototypeOf(q, { up: 1 }); hot('own proto after', () => forIn(q));
Object.defineProperty(q, 'm', { enumerable: false }); hot('hidden', () => [keys(q), forIn(q)]);
// The iterator of arrays replaced.
const next = Object.getPrototypeOf([][Symbol.iterator]()).next; const ip = Object.getPrototypeOf([][Symbol.iterator]());
const sum = a => { let n = 0; for (const v of a) n += v; return n; };
hot('sum before', () => sum([]) + sum([1, 2]));
let calls = 0; ip.next = function () { calls++; return next.call(this); }; hot('sum counted', () => sum([]) + sum([1, 2]), 100); ip.next = next; log('calls', calls);
const own = []; own[Symbol.iterator] = function* () { yield 7; }; hot('own iterator', () => sum(own) + sum([]));
// Object.keys replaced.
const K = Object.keys; Object.keys = o => ['replaced']; hot('replaced', () => Object.keys({ a: 1 }).concat(keys({ a: 1 }))); Object.keys = K;
hot('errors', () => [null, undefined].map(v => { try { return keys(v); } catch (e) { return e.name; } }));
hot('with a receiver', () => keys.call(null, { a: 1 }).concat(Reflect.apply(keys, 1, [{ b: 1 }]), [{ c: 1 }].map(keys)[0]));
hot('new', () => { try { return new keys({}); } catch (e) { return e.name; } });
console.log(out.join('\n'));
