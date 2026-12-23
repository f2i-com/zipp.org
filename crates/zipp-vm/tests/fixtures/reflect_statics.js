// Reflect.get/set/has and Object.hasOwn called directly, in loops long enough to be compiled.
const N = 3000; const say = (k, ...v) => console.log(k + ': ' + v.map(String).join(' '));
const tr = (f) => { try { return f(); } catch (e) { return e.constructor.name + (e instanceof TypeError ? '' : ':' + e); } };
const sym = Symbol('s');
class A { #p = 1; constructor(v) { this.v = v; } get g() { return this.v * 2; } set g(x) { this.v = x; } static has(o) { return #p in o; } }
class B extends A { get g() { return Reflect.get(A.prototype, 'g', this) + 1; } set g(x) { Reflect.set(A.prototype, 'g', x + 1, this); } }
{ let s = 0, t = 0; const o = { a: 1, b: 2, get c() { return this.a + 10; }, [sym]: 5, 7: 70, 'x y': 3 }, keys = ['a', 'b', 'c', sym, 7, 'x y', 'zz', '7', 'toString'];
  for (let i = 0; i < N; i++) { const k = keys[i % 9], v = Reflect.get(o, k); s += typeof v === 'number' ? v : v === undefined ? 1000 : 100000; if (Reflect.has(o, k)) t += 1; if (Object.hasOwn(o, k)) t += 100; }
  say('kinds of key', s, t); }
{ let s = 0; const b = new B(3), plain = { v: 50 };
  for (let i = 0; i < N; i++) { b.g = i & 7; s += b.g + Reflect.get(b, 'g') + Reflect.get(b, 'g', plain) + Reflect.get(B.prototype, 'g', b); Reflect.set(B.prototype, 'g', i & 3, plain); s += plain.v; }
  say('receivers', s, b.v, plain.v); }
{ let s = ''; for (const r of [undefined, null, 1, 'str', true, sym]) for (const f of [() => Reflect.get(r, 'a'), () => Reflect.set(r, 'a', 1), () => Reflect.has(r, 'a'), () => Object.hasOwn(r, 'length')]) { let last; for (let i = 0; i < 40; i++) last = tr(f); s += String(last) + ','; } say('not objects', s); }
{ const o = { undefined: 9, a: 4 }; let s = 0; for (let i = 0; i < N; i++) { s += Reflect.get(o) + (Reflect.has(o) ? 1 : 0) + (Object.hasOwn(o) ? 1 : 0) + (Reflect.set(o) ? 1 : 0); o.undefined = 9; } say('missing arguments', s, tr(() => Reflect.get()), tr(() => Object.hasOwn()), tr(() => Reflect.has()), tr(() => Reflect.set())); 
  for (let i = 0; i < 50; i++) Reflect.set(o, 'a'); say('set without value', o.a, Reflect.get(o, 'a', undefined), Reflect.get({ get x() { 'use strict'; return typeof this; } }, 'x', undefined), Reflect.get(o, 'a', 1, 2, 3)); }
{ const log = []; const k = (n) => ({ toString() { log.push(n); return 'a'; } }); const o = { a: 1 }; let s = 0;
  for (let i = 0; i < N; i++) { s += Reflect.get(o, k('g')) + Reflect.has(o, k('h')) + Object.hasOwn(o, k('o')); Reflect.set(o, k('s'), { valueOf() { log.push('v'); return 1; } } && 1); } say('keys with code', s, log.length, log.slice(0, 9).join('')); 
  say('key throws', tr(() => Reflect.get(o, { toString() { throw new RangeError('no'); } })), tr(() => Object.hasOwn(null, { toString() { throw new RangeError('no'); } })), tr(() => Reflect.has(1, { toString() { throw new RangeError('no'); } }))); }
{ const calls = [0, 0, 0, 0, 0]; const inner = { a: 1, b: 2, get self() { return this; } };
  const h = { get(t, k, r) { calls[0]++; return Reflect.get(t, k, r); }, set(t, k, v, r) { calls[1]++; return Reflect.set(t, k, v, r); }, has(t, k) { calls[2]++; return Reflect.has(t, k); }, getOwnPropertyDescriptor(t, k) { calls[3]++; return Reflect.getOwnPropertyDescriptor(t, k); }, defineProperty(t, k, d) { calls[4]++; return Reflect.defineProperty(t, k, d); } };
  const p = new Proxy(inner, h), q = new Proxy(p, h), kid = Object.create(q); let s = 0;
  for (let i = 0; i < N; i++) { q.a = i; s += q.a + p.b + kid.a + ('b' in kid) + ('no' in q) + Object.hasOwn(q, 'a') + Object.hasOwn(p, 'no') + (Reflect.get(q, 'self') === q) + (Reflect.get(q, 'self', kid) === kid); kid.own = i; }
  say('proxies', s, calls, Object.keys(kid), kid.own); }
{ const arr = [1, 2, , 4]; let s = 0; const ta = new Uint8Array([5, 6, 7]);
  for (let i = 0; i < N; i++) { const j = i % 5; s += (Reflect.get(arr, j) ?? 100) + (Reflect.get(arr, String(j)) ?? 100) + Reflect.has(arr, j) + Object.hasOwn(arr, j) * 2 + Reflect.get(arr, 'length') + (Reflect.get(ta, j) ?? 50) + Reflect.has(ta, j) + Object.hasOwn(ta, String(j)) + Reflect.get(ta, 'length') + Object.hasOwn('abc', j); Reflect.set(ta, 1, i); Reflect.set(ta, 9, i); }
  say('arrays', s, ta, Reflect.set(arr, 'length', 2), arr, Reflect.set(arr, 6, 'x'), arr.length, Reflect.set(Object.freeze([1]), 0, 2), Reflect.set(arr, 0, 'r', {}), arr[0]); }
{ const fz = Object.freeze({ a: 1 }), ro = Object.defineProperty({}, 'r', { value: 1 }), ng = { get x() { return 1; } }, ne = Object.preventExtensions({}); let s = 0;
  for (let i = 0; i < N; i++) s += Reflect.set(fz, 'a', 2) + Reflect.set(ro, 'r', 2) * 10 + Reflect.set(ng, 'x', 1) * 100 + Reflect.set(ne, 'n', 1) * 1000 + Reflect.set(Object.create(ro), 'r', 5) * 1e4 + Reflect.set({}, 'n', 1) * 1e5; say('refused', s); }
{ // what is called is what the name meant before the arguments were read
  const real = Reflect.get; let s = 0, u = 0; const o = { a: 1 };
  for (let i = 0; i < N; i++) { s += Reflect.get(o, (Reflect.get = () => 100, 'a')); u += Reflect.get(o, (Reflect.get = real, 'a')); } say('replaced while called', s, u, Reflect.get === real); 
  Reflect.has = function (...a) { return this === Reflect && a.length; }; for (let i = 0; i < 60; i++) s = Reflect.has(1, 2, 3); say('replaced', s); delete Reflect.has; say('deleted', tr(() => Reflect.has(o, 'a')));
  const oh = Object.hasOwn; Object.hasOwn = (a, b) => b; for (let i = 0; i < 60; i++) s = Object.hasOwn(o, 'q'); Object.hasOwn = oh; say('hasOwn replaced', s, Object.hasOwn(o, 'q'));
  Object.defineProperty(Reflect, 'set', { get() { u++; return () => 'got'; }, configurable: true }); u = 0; for (let i = 0; i < 60; i++) s = Reflect.set(o, 'a', 2); say('getter', s, u, o.a); }
{ const f = (Reflect, Object) => Reflect.get(1, 2) + Object.hasOwn(3, 4); let s = 0; for (let i = 0; i < N; i++) s += f({ get: (a, b) => a + b }, { hasOwn: (a, b) => a * b }); say('shadowed', s); }
{ const get = Reflect.get, { hasOwn } = Object; const o = { a: 3 }; let s = 0; for (let i = 0; i < N; i++) s += get(o, 'a') + hasOwn(o, 'a') + Reflect.get.call(null, o, 'a') + Reflect.get(...[o, 'a']) + Reflect['get'](o, 'a') + Reflect?.get(o, 'a') + Reflect.get?.(o, 'a'); say('other spellings', s); }
{ // deep and with collections
  const mk = (n) => { let p = { v: n }; for (let i = 0; i < 6; i++) p = new Proxy(p, { get(t, k, r) { const junk = [k, { t }, 'x' + n]; return junk.length && Reflect.get(t, k, r); } }); return p; }; let s = 0; const ps = [1, 2, 3].map(mk); for (let i = 0; i < N; i++) s += ps[i % 3].v; say('deep', s);
  const loop = {}; const px = new Proxy(loop, { get(t, k, r) { return Reflect.get(r, k, r); } }); say('endless', tr(() => px.x).slice(0, 10)); }
