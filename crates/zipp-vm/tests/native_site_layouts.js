// A builtin that a method call finds on receivers of many layouts.
const out = [];
const heat = (f, n = 3000) => { for (let i = 0; i < n; i++) f(i); };
const show = v => typeof v === 'string' ? JSON.stringify(v) : String(v);
const has = (o, k) => o.hasOwnProperty(k), en = (o, k) => o.propertyIsEnumerable(k), pro = (p, o) => p.isPrototypeOf(o), loc = o => o.toLocaleString();
const make = i => { const o = {}; for (let k = 0; k <= i % 11; k++) o['p' + k] = k; return o; };
// 2, 4 and 11 layouts at one site.
for (const n of [1, 2, 4, 5, 11]) {
  let t = 0; const f = i => { const o = make(i % n); return (o.hasOwnProperty('p0') ? 1 : 0) + (o.hasOwnProperty('p3') ? 2 : 0) + (o.hasOwnProperty('p' + i % 11) ? 4 : 0); };
  heat(i => { t = (t * 7 + f(i)) | 0; }); out.push(n + ' ' + t);
}
// Objects that have a property of the name themselves, after ones that have not.
const plain = [{ a: 1 }, { b: 1 }, { a: 1, b: 1 }], own = { c: 1, hasOwnProperty: k => 'own ' + k }, get = { get hasOwnProperty() { return () => 'got'; } };
const ask = o => { try { return o.hasOwnProperty('a'); } catch (e) { return e.name; } };
heat(i => ask(plain[i % 3])); out.push([...plain, own, get, ...plain].map(ask).map(show).join());
heat(i => ask([...plain, own, get][i % 5]), 600); out.push([...plain, own, get, ...plain].map(ask).map(show).join());
// Other receivers at the same site.
class A { constructor() { this.a = 1; } } class B extends A { hasOwnProperty(k) { return 'B' + super.hasOwnProperty(k); } }
const dict = { a: 1, z: 1 }; delete dict.z; const child = Object.create(plain[0]), bare = Object.create(null), frozen = Object.freeze({ a: 1, q: 2 });
const mixed = [5, 'text', true, null, undefined, [1], () => 1, new Date(0), new Map(), new A(), new B(), dict, child, bare, frozen, Symbol('s'), 3n, new Proxy({ a: 1 }, {}), Math, JSON, /x/, new Error('e'), globalThis];
out.push(mixed.map(ask).map(show).join()); heat(i => ask(mixed[i % mixed.length]), 1500); out.push(mixed.map(ask).map(show).join());
heat(i => ask([1, plain[0], 2.5, plain[1], new Date(i)][i % 5])); out.push([1, plain[0], 2.5, plain[1]].map(ask).map(show).join());
// Other methods, a changing key, results of a loop.
heat(i => { en(make(i), 'p3'); pro(plain[i % 3], child); has(make(i), 'p' + i % 5); });
out.push([en(make(3), 'p3'), en(make(2), 'p3'), pro(plain[0], child), pro(plain[1], child), has(make(9), 'p9'), has(make(8), 'p9')].join());
const text = v => { try { return v.toString() + v.valueOf(); } catch (e) { return e.name; } };
heat(i => text([{ a: 1 }, { b: 1 }, 7, new Date(0)][i % 4]).length); out.push([{ a: 1 }, { b: 1 }, 7].map(text).join());
// The chain changes.
const report = tag => out.push(tag + ' ' + plain.map(ask).map(show).join() + ' ' + show(ask(child)));
report('before'); const { hasOwnProperty } = Object.prototype;
Object.prototype.hasOwnProperty = k => 'P' + k; report('patched'); heat(i => ask(plain[i % 3])); report('hot'); Object.prototype.hasOwnProperty = hasOwnProperty; report('back');
plain[0].hasOwnProperty = () => 'mine'; report('own'); heat(i => ask(plain[i % 3])); delete plain[0].hasOwnProperty; report('gone');
Object.setPrototypeOf(plain[1], { hasOwnProperty: () => 'near' }); report('proto'); Object.setPrototypeOf(plain[2], null); report('null');
console.log(out.join('\n'));
