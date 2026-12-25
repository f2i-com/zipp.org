// `for...in` over objects of one layout shares one list of keys.
const out = [];
const log = (w, v) => out.push(w + ': ' + v);
const keys = o => { const r = []; for (const k in o) r.push(k); return r.join('|'); };
const vals = o => { let s = ''; for (const k in o) s += k + '=' + String(o[k]) + ';'; return s; };
const again = (f, n = 400) => { let r; for (let i = 0; i < n; i++) r = f(i); return r; };
const mk = i => ({ a: i, b: i + 1, c: i + 2 });
// Many objects of the layout, nested and interleaved.
log('same', again(i => vals(mk(i))));
log('nested', again(i => { let s = ''; const o = mk(i), p = mk(9); for (const k in o) for (const q in p) s += k + q; return s; }));
log('self nested', again(() => { let s = ''; const o = mk(1); for (const k in o) for (const q in o) s += k + q; return s; }));
// Keys deleted, added and changed during the loop.
log('delete ahead', again(i => { const o = mk(i), r = []; for (const k in o) { r.push(k); if (k === 'a') delete o.b; } return r.join('|') + keys(o); }));
log('delete behind', again(i => { const o = mk(i), r = []; for (const k in o) { r.push(k); if (k === 'b') delete o.a; } return r.join('|') + keys(o); }));
log('delete and add back', again(i => { const o = mk(i), r = []; for (const k in o) { r.push(k); if (k === 'a') { delete o.b; o.b = 7; } } return r.join('|') + keys(o); }));
log('delete all', again(i => { const o = mk(i), r = []; for (const k in o) { r.push(k); for (const q in o) delete o[q]; } return r.join('|') + '/' + keys(o); }));
log('delete each', again(i => { const o = mk(i), r = []; for (const k in o) { r.push(k); delete o[k]; } return r.join('|') + '/' + keys(o); }));
log('add', again(i => { const o = mk(i), r = []; for (const k in o) { r.push(k); if (r.length < 9) o['n' + k] = 1; } return r.slice(0, 3).join('|') + '/' + keys(o); }));
log('other object changes', again(i => { const o = mk(i), p = mk(i), r = []; for (const k in o) { r.push(k); delete p[k]; } return r.join('|') + '/' + keys(p); }));
log('variable replaced', again(i => { let o = mk(i); const r = []; for (const k in o) { r.push(k); o = { z: 1 }; } return r.join('|') + '/' + keys(o); }));
log('hidden', again(i => { const o = mk(i), r = []; for (const k in o) { r.push(k); Object.defineProperty(o, 'a', { enumerable: false }); } return r.join('|') + '/' + keys(o); }));
log('to a dictionary', again(i => { const o = mk(i), r = []; for (const k in o) { r.push(k); if (k === 'a') { for (let j = 0; j < 40; j++) o['x' + j] = j; for (let j = 0; j < 40; j++) delete o['x' + j]; delete o.b; } } return r.join('|') + '/' + keys(o); }, 60));
log('moved to a prototype', again(i => { const o = mk(i), r = []; for (const k in o) { r.push(k); if (k === 'a') { Object.setPrototypeOf(o, { b: 1 }); delete o.b; } } return r.join('|') + '/' + keys(o); }));
// Leaving early, and going on in another loop.
log('break', again(i => { let r = ''; for (const k in mk(i)) { r += k; if (k === 'b') break; } for (const k in mk(i)) { if (k === 'a') continue; r += k; } return r; }));
log('return', again(i => (() => { for (const k in mk(i)) if (k > 'a') return k; })()));
log('throw', again(i => { let r = ''; try { for (const k in mk(i)) { r += k; if (k === 'b') throw k; } } catch (e) { r += '!' + e; } finally { for (const k in mk(i)) r += k; } return r; }));
const gen = function* (o) { for (const k in o) { const x = yield k; if (x) delete o[x]; } };
log('generator', again(i => { const g = gen(mk(i)); let r = g.next().value; r += g.next('b').value; return r + g.next().done; }));
log('two generators', again(i => { const g = gen(mk(i)), h = gen(mk(i)); return g.next().value + h.next().value + g.next('c').value + h.next().value + g.next().done + h.next().value; }));
log('closures', again(i => { const f = []; for (const k in mk(i)) f.push(() => k); return f.map(g => g()).join(); }));
// Attributes, accessors, symbols, index keys and layouts that differ.
const get = { get g() { return 5; }, s: 1 };
log('getter', again(() => vals(get)));
log('symbol', again(i => vals({ [Symbol.iterator]: 1, q: i, [Symbol('x')]: 2 })));
log('indices', again(i => keys({ b: 1, 2: i, a: 2, 1: 3, '01': 4, '-1': 5 })));
log('partly hidden', again(i => keys(Object.defineProperty({ p: 1, q: i }, 'h', { value: 1, enumerable: false }))));
log('frozen', again(i => vals(Object.freeze(mk(i)))));
log('empty', again(() => keys({})) + '.');
log('layouts', again(i => { let s = ''; for (const o of [{ a: 1 }, { b: 1 }, { a: 1, b: 2 }, { b: 1, a: 2 }, {}, { a: 5 }]) s += keys(o) + ','; return s; }));
const many = again(i => { const o = {}; for (let j = 0; j <= i % 300; j++) o['k' + j] = j; let n = 0; for (const k in o) n += o[k]; return n; }, 700);
log('long', many);
// What is no plain object.
log('others', again(() => [keys(null), keys(undefined), keys(5), keys('ab'), keys([4, , 5]), keys(new Map([[1, 2]])), keys(() => 1), keys(new Uint8Array(2)), keys(Object('xy')), keys(true)].join(',')));
log('arguments', again(i => (function () { return keys(arguments); })(i, 2)));
const px = new Proxy({ a: 1, b: 2 }, { ownKeys: () => ['b', 'a'], getOwnPropertyDescriptor: (t, k) => ({ value: 1, enumerable: k !== 'q', configurable: true }) });
log('proxy', again(() => keys(px)));
log('over a proxy', again(i => { const o = Object.create(new Proxy({ up: 1 }, {})); o.a = i; const r = []; for (const k in o) { r.push(k); if (k === 'a') delete o.a; } return r.join(); }));
// Prototypes.
const base = { up: 1, a: 2 };
log('inherited', again(i => { const o = Object.create(base); o.a = i; o.z = 1; return keys(o); }));
log('literal proto', again(i => keys({ __proto__: base, y: i })));
log('no proto', again(i => { const o = Object.create(null); o.a = i; o.b = 1; return vals(o); }));
function F() { this.f = 1; }
log('constructor', again(() => keys(new F())));
F.prototype.shown = 1;
log('constructor with a key', again(() => keys(new F())));
// Classes: their methods never show, what is put on a prototype does.
class A { #p = 1; a = 1; m() { return this.#p; } get v() { return 1; } static s = 1; }
class B extends A { b = 2; n() {} }
class N extends null { constructor() { return Object.create(N.prototype); } }
log('class', again(() => keys(new A()) + ',' + vals(new B())));
log('class deletes', again(() => { const o = new B(), r = []; for (const k in o) { r.push(k); delete o.b; } return r.join('|'); }));
log('class gets a prototype', again(() => { const o = new B(); return keys(o) + (B.prototype === Object.getPrototypeOf(o)); }));
A.prototype.late = 1;
log('class with a key', again(() => keys(new A()) + ',' + keys(new B())));
Object.defineProperty(B.prototype, 'n', { enumerable: true });
log('method shown', again(() => keys(new A()) + ',' + keys(new B())));
delete A.prototype.late;
log('key gone', again(() => keys(new A()) + ',' + keys(new B())));
Object.setPrototypeOf(B.prototype, { other: 1 });
log('class moved', again(() => keys(new A()) + ',' + keys(new B())));
log('class of null', again(() => keys(new N())) + '.');
class C { x = 1; }
const cs = [new C(), new C()];
log('fresh class', again(() => cs.map(keys).join()));
Object.setPrototypeOf(cs[0], { own: 1 });
log('one moved', again(() => cs.map(keys).join()));
class D { x = 1; } const d = new D(); log('before', again(() => keys(d)));
D.prototype.first = 1; log('after', again(() => keys(d)));
class E extends Array {} const e = E.from([1, 2]); e.x = 1; log('array class', again(() => keys(e)));
class G extends F {} log('class of a function', again(() => keys(new G())));
// `Object.prototype` gets and loses a key, also inside a loop.
Object.prototype.everywhere = 1;
log('top key', again(i => keys(mk(i)) + ',' + keys(d) + ',' + keys({})));
Object.defineProperty(Object.prototype, 'everywhere', { enumerable: false });
log('top hidden', again(i => keys(mk(i)) + ',' + keys({}) + '.'));
delete Object.prototype.everywhere;
log('top gone', again(i => keys(mk(i)) + ',' + keys({}) + '.'));
log('top inside', again(i => { const o = mk(i), r = []; for (const k in o) { r.push(k); Object.prototype.inside = 1; } r.push('/', keys(o)); delete Object.prototype.inside; r.push('/', keys(o)); return r.join('|'); }));
log('shadowed by the top', again(i => { const o = { toString: 1, a: i }, r = []; for (const k in o) { r.push(k); if (k === 'a') delete o.toString; else delete o.a; } return r.join('|') + '/' + keys(o); }));
// The list stays what it is when keys are kept and changed.
log('kept', again(i => { const r = []; for (const k in mk(i)) r.push(k); r[0] += 'x'; r.length = 2; return r.join() + keys(mk(i)); }));
log('copy', again(i => { const s = mk(i), t = {}; for (const k in s) if (Object.prototype.hasOwnProperty.call(s, k)) t[k] = s[k]; return JSON.stringify(t); }));
// Garbage: lists stay when their objects go.
let total = 0;
for (let i = 0; i < 60000; i++) { const o = { a: i, ['d' + i % 50]: 1, list: [i] }; for (const k in o) total += k.length; }
log('garbage', total);
var g1 = { x: 1, y: 2 }, seen = '';
for (var i = 0; i < 3000; i++) { seen = ''; for (var name in g1) seen += name; }
log('globals', seen + name);
console.log(out.join('\n'));
