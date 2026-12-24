// Closures and paused generators go on sharing their parameters with `arguments`.
function f1(a) { const g = () => a; return [g, arguments]; } { const [g, x] = f1(1); x[0] = 5; console.log(1, g(), x[0]); }
function f2(a) { const g = () => a, h = v => { a = v; }; return [g, arguments, h]; } { const [g, x, h] = f2(1); x[0] = 5; console.log(2, g(), x[0]); h(7); console.log(2, g(), x[0]); }
function f3(a) { const x = arguments; k = x; return () => a; } let k; { const g = f3(1); k[0] = 5; console.log(3, g(), k[0]); }
function f4(a) { k = arguments; return function () { return a++; }; } { const g = f4(1); k[0] = 5; console.log(4, g(), k[0], g(), k[0]); }
function f5(a, b) { k = arguments; const o = { get() { return a + b; }, set(v) { a = v; } }; return o; } { const o = f5(1, 2); k[1] = 9; console.log(5, o.get()); o.set(4); console.log(5, k[0], o.get()); k[0] = 1; console.log(5, o.get()); }
function f6(a) { k = arguments; Promise.resolve().then(() => console.log(6, a, k[0])); } f6(1); k[0] = 'later';
function* f7(a) { k = arguments; yield a; k[0] = 3; yield a; a = 4; yield k[0]; } console.log(7, [...f7(1)].join());
function f8(a) { 'use strict'; k = arguments; return () => a; } { const g = f8(1); k[0] = 5; console.log(8, g()); }
function f9(a) { k = arguments; delete k[0]; k[0] = 3; return () => a; } { const g = f9(1); k[0] = 5; console.log(9, g()); }
function f10(a) { k = arguments; Object.defineProperty(k, 0, { writable: false }); const g = () => a; a = 6; return g; } { const g = f10(1); console.log(10, g(), k[0]); }
function f11(a) { k = arguments; return () => { a = 8; return k[0]; }; } { const g = f11(1); console.log(11, g()); }
function* g1(a, b) { k = arguments; a = 2; yield 'x'; yield a + ':' + b + ':' + k[0]; a++; yield k[0]; return a; }
{ const it = g1(1, 5); it.next(); console.log('g1', k[0], k[1]); k[0] = 9; k[1] = 8; console.log(it.next().value, k[0]); console.log(it.next().value, k[0]); k[0] = 40; console.log(it.next().value, k[0]); k[0] = 1; console.log(k[0]); }
function* g2(a) { k = arguments; const f = () => a; yield f; a = 7; yield f; yield a; }
{ const it = g2(1); const f = it.next().value; k[0] = 4; console.log('g2', f()); it.next(); console.log(f(), k[0]); k[0] = 6; console.log(f(), it.next().value); it.next(); k[0] = 11; console.log(f(), k[0]); }
// Many of them alive at once, through collections.
{ const all = []; for (let i = 0; i < 3000; i++) { all.push(f5(i, 1), k); const it = g1(i, i); it.next(); all.push(it, k); k[1] = { i }; } let s = 0; for (let i = 0; i < all.length; i += 4) { all[i].set(i); s += all[i + 1][0] === i && all[i].get() === i + 1 && all[i + 3][0] === 2 && all[i + 2].next().value === '2:[object Object]:2' ? 1 : 0; } console.log('many', s); }
async function h1(a) { k = arguments; a = 2; await 0; console.log('h1 resumed', a, k[0]); a = 5; await 0; return a; }
const p1 = h1(1); console.log('h1', k[0]); k[0] = 'set'; const p2 = p1.then(v => { console.log('h1 done', v, k[0]); });
async function h2(a) { k = arguments; const f = () => a; await 0; k[0] = 3; console.log('h2', f(), a); return f; }
p2.then(() => { const p = h2(1); k[0] = 2; return p; }).then(f => { k[0] = 12; console.log('h2 after', f(), k[0]); });
function* g3(a) { k = arguments; delete k[0]; k[0] = 5; yield a; k[0] = 6; yield a; } { const it = g3(1); it.next(); k[0] = 7; console.log('g3', it.next().value, k[0]); }
function f12(a) { k = arguments; Object.freeze(k); const g = () => a; a = 3; return g; } { const g = f12(1); console.log(12, g(), k[0]); }
function f13(a, b, c) { k = arguments; return { g: () => [a, b, c], s: (x, y, z) => { a = x; b = y; c = z; } }; } { const o = f13(1, 2); o.s(5, 6, 7); console.log(13, [...k], k.length, k[2]); k[1] = 'k'; k[2] = 'no'; console.log(o.g().join(), JSON.stringify(k), Object.values(k).join(), Array.prototype.slice.call(k).join()); const [x, y] = k; console.log(x, y, Math.max.apply(null, k), k.hasOwnProperty(0), Object.getOwnPropertyDescriptor(k, 0).value); delete k[0]; o.s(1, 1, 1); console.log([...k].join(), o.g().join()); Object.defineProperty(k, 1, { value: 'dp' }); console.log(o.g().join()); Object.defineProperty(k, 1, { value: 'ro', writable: false }); o.s(4, 4, 4); console.log(k[1], o.g().join()); }
function f14(a) { k = arguments; const g = () => a; throw g; } try { f14(1); } catch (g) { k[0] = 'thr'; console.log(14, g()); }
function f15(a) { k = arguments; return () => ++a; } { const g = f15(0); let t = 0; for (let i = 0; i < 3000; i++) { g(); t += k[0]; k[0] += 1; } console.log(15, t, k[0], g()); }
// `arguments` in async generators.
async function* q(a) { k = arguments; console.log(Object.prototype.toString.call(arguments), Array.isArray(arguments), arguments.length, typeof arguments.callee, Object.getPrototypeOf(arguments) === Object.prototype, arguments instanceof Array); a = 2; yield a; yield [a, k[0], arguments[0]].join(); arguments[0] = 6; yield a; const f = () => a; yield f; a = 8; }
async function* qs(a) { 'use strict'; console.log(Object.prototype.toString.call(arguments)); try { arguments.callee; } catch (e) { console.log(e.name); } a = 3; yield arguments[0]; }
async function* qr(...r) { console.log(arguments.length, r.length, JSON.stringify(arguments)); yield 1; }
p2.then(async () => { const it = q(1, 'x'); await it.next(); console.log('q', k[0]); k[0] = 5; console.log((await it.next()).value); console.log((await it.next()).value); const f = (await it.next()).value; k[0] = 7; console.log(f()); await it.next(); console.log(f(), k[0]); k[0] = 9; console.log(f());
  for await (const v of qs(1)) console.log(v); for await (const v of qr(1, 2)) console.log(v); });
