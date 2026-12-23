// Run by js_running_loops.rs.
// Loops that move to other compiled code while they run: what is live in
// registers then (small ints, doubles, strings, objects), the handlers and
// iterators open around the loop, and what changes its mind afterwards.
const out = [];
const put = (n, v) => out.push(n + ': ' + v);
const N = 60000;
function ints() { let a = 0, b = 1; for (let i = 0; i < N; i++) { if (i & 1) a = (a + b) | 0; else b = (b ^ i) & 1023; } return a + ':' + b; }
function doubles() { let a = 0.5, b = 1; for (let i = 0; i < N; i++) { a = a * 0.999 + i; if (a > 1e4) a /= 3; b += a; } return b.toFixed(6); }
function toDouble() { let a = 1; for (let i = 0; i < N; i++) { a += 100000; } return a; }
function negZero() { let a = -0, c = 0; for (let i = 0; i < N; i++) { a = a * 1; if (Object.is(a, -0)) c++; } return c; }
function strings() { let s = '', n = 0; for (let i = 0; i < N; i++) { s += 'ab'[i & 1]; if (s.length > 50) { n += s.length; s = s.slice(40); } } return n + s; }
function objects() { let o = { x: 0, n: null }; for (let i = 0; i < N; i++) { o = { x: o.x + 1, n: i & 1 ? null : o.x }; } return o.x + ':' + o.n; }
function mixed() { let v = 1; let t = ''; for (let i = 0; i < N; i++) { if (i === 30000) v = 'z'; if (i === 45000) v = 2.5; t = typeof v; if (t === 'number') v = v + 1; } return v + t; }
function nested() { let s = 0; for (let i = 0; i < 300; i++) for (let j = 0; j < 200; j++) { if (j === i) continue; if (j > i + 90) break; s += i ^ j; } return s; }
function labelled() { let s = 0; outer: for (let i = 0; i < 400; i++) { for (let j = 0; j < 200; j++) { if (((i * j) & 127) === 126) continue outer; if (s > 2e6) break outer; s += j; } } return s; }
function whileLoop() { let i = 0, s = 0; while (true) { i++; if (i % 3 === 0) continue; s += i; if (i > N) break; } return s; }
function doLoop() { let i = 0, s = 0; do { s += i & 7; i++; } while (i < N); return s; }
function early(k) { for (let i = 0; i < N; i++) if (i * 3 === k) return i; return -1; }
function forOf() { const a = Array.from({ length: 500 }, (_, i) => i); let s = 0; for (let k = 0; k < 120; k++) for (const x of a) { if (x === 499 - k) break; s += x; } return s; }
let closed = 0;
const iter = (n) => ({ [Symbol.iterator]() { let i = 0; return { next() { return { value: i, done: i++ >= n }; }, return() { closed++; return {}; } }; } });
function customOf() { let s = 0; for (const x of iter(1e9)) { s += x & 15; if (x === N) break; } return s + ':' + closed; }
function inTry() { let s = 0, c = 0; for (let i = 0; i < N; i++) { try { if (i % 1000 === 999) throw i; s += 1; } catch (e) { c += e; } finally { s += 2; } } return s + ':' + c; }
function aroundTry() { let s = 0; try { for (let i = 0; i < N; i++) { s += i & 3; if (i === 50000) null.x; } } catch (e) { return e.name + s; } finally { s = -1; } }
function throughFinally() { let s = 0; for (let k = 0; k < 3; k++) { try { for (let i = 0; i < N; i++) { s += 1; if (i === 40000 + k) return0(s); } } finally { s += 5; } } return s; }
let got = 0; function return0(s) { got = s; }
function retFinally() { const l = []; const f = () => { try { for (let i = 0; i < N; i++) if (i === 41000) return i; } finally { l.push('f'); } }; return f() + l.join(); }
function closures() { const fs = []; let s = 0; for (let i = 0; i < N; i++) { if (i % 20000 === 7) fs.push(() => i + s); s += 1; } return fs.map((f) => f()).join(); }
function captured() { let s = 0; const inc = () => { s += 2; }; for (let i = 0; i < N; i++) { inc(); if (s & 4) s++; } return s; }
function deopts(v) { let s = 0; for (let i = 0; i < N; i++) { const x = i < 40000 ? i : v; s += x * 2; } return String(s); }
function arrays() { const a = []; for (let i = 0; i < N; i++) a[i] = i; let s = 0; for (let i = 0; i < a.length; i++) s += a[i]; for (let i = 0; i < N; i += 7) delete a[i]; let h = 0; for (let i = 0; i < N; i++) if (!(i in a)) h++; for (let i = 0; i < N; i++) if (a[i] === undefined) a[i] = -1; for (let i = 0; i < N; i++) s += a[i]; return s + ':' + h + ':' + a.length; }
function holesProto() { const a = new Array(N); for (let i = 0; i < N; i++) { if (i === 45000) Object.defineProperty(Array.prototype, 45001, { set(v) { got = 'set' + v; }, get() { return 'p'; }, configurable: true }); a[i] = i; } const r = a[45001] + ':' + Object.hasOwn(a, 45001) + got; delete Array.prototype[45001]; return r; }
class Sub extends Array {}
function holesSub() { const a = new Sub(N); let s = 0; for (let i = 0; i < N; i++) a[i] = i & 7; for (let i = 0; i < N; i++) s += a[i]; return s + (a instanceof Sub); }
function deletes() { const o = {}; const a = [1, 2, 3]; let s = 0; for (let i = 0; i < N; i++) { o['k' + (i & 3)] = i; s += delete o['k' + ((i + 1) & 3)] ? 1 : 0; a[i & 3] = i; delete a[(i + 1) & 3]; } return s + Object.keys(o).join() + a.length + Object.keys(a).join(); }
function deleteFrozen() { 'use strict'; const a = Object.freeze([1, 2]); let c = 0; for (let i = 0; i < 3000; i++) { try { delete a[i & 1]; } catch (e) { c++; } try { delete a[9]; c += 10; } catch (e) { c = NaN; } } return c; }
function fillFrozen() { 'use strict'; const a = Object.freeze([, 2]); const b = Object.seal([, 2]); const d = Object.preventExtensions([, 2]); let c = 0; for (let i = 0; i < 3000; i++) for (const x of [a, b, d]) try { x[0] = i; c++; } catch (e) { c += 0.5; } return c + JSON.stringify([a, b, d]); }
function readonlyLen() { 'use strict'; const a = [, 1, , 3]; Object.defineProperty(a, 'length', { writable: false }); let s = 0; for (let i = 0; i < 3000; i++) { a[i & 3] = i; delete a[i & 3]; s++; } a[0] = 5; try { a[4] = 1; } catch (e) { s += e.name; } return s + JSON.stringify(a); }
function withProcess(n) { if (n < 0) return typeof process; let s = 0; const a = new Array(n); for (let i = 0; i < n; i++) a[i] = i; for (let i = 0; i < n; i++) s += a[i]; return s; }
function lazyGlobal(n) { if (n < 0) return typeof notThere; let s = 0; for (let i = 0; i < n; i++) s += i & 1; return s; }
var g1 = 0; function globals(n) { for (let i = 0; i < n; i++) { g1 = (g1 + i) & 0xffff; if (i === 30000) globalThis.g1 = 5; } return g1; }
function swapped(n) { let s = 0; for (let i = 0; i < n; i++) { s += helper(i); if (i === 30000) helper = (x) => -x; } return s; }
var helper = (x) => x & 1;
function args() { let s = 0; for (let i = 0; i < N; i++) s += arguments[i % arguments.length]; return s; }
function dflt(a, b = a + 1, ...r) { let s = 0; for (let i = 0; i < N; i++) s += a + b + r.length; return s; }
function longBody(o) { let s = 0; for (let i = 0; i < N; i++) { switch (i % 7) { case 0: s += o.a; break; case 1: s -= o.b; break; case 2: s ^= 3; break; case 3: s += o.c.length; break; case 4: s += Math.max(i & 3, 2); break; case 5: if (s > 1e5) s = s >> 1; break; default: o.a = s & 7; } } return s + ':' + o.a; }
const list = { ints, doubles, toDouble, negZero, strings, objects, mixed, nested, labelled, whileLoop, doLoop, forOf, customOf, inTry, aroundTry, throughFinally, retFinally, closures, captured, arrays, holesProto, holesSub, deletes, deleteFrozen, fillFrozen, readonlyLen };
for (const k in list) for (let r = 0; r < 2; r++) put(k + r, list[k]());
put('early', [early(90000), early(1), early(150003)]);
for (const v of ['x', 1.5, null, undefined, { valueOf: () => 3 }]) put('deopts', deopts(v));
put('process', withProcess(N) + withProcess(-1).length * 0 + lazyGlobal(N) + lazyGlobal(-1));
for (let r = 0; r < 3; r++) put('globals' + r, globals(N));
put('swapped', swapped(N) + ' ' + swapped(100));
put('args', args(1, 2.5, 3)); put('dflt', dflt(1) + ' ' + dflt(1, 2, 3, 4));
put('long', longBody({ a: 1, b: 2, c: 'xyz' })); put('long2', longBody({ c: [1], b: 0.5, a: 9 }));
// the program's own loops
let top = 0; for (let i = 0; i < N; i++) { top = (top * 3 + i) & 0xfffff; }
var vtop = 0; for (var vi = 0; vi < N; vi++) { vtop += vi & 3; if (vi === 50000) { try { undefinedFn(); } catch (e) { vtop += e.name.length; } } }
put('top', top + ' ' + vtop + ' ' + vi);
function* gen() { let s = 0; for (let i = 0; i < N; i++) { s += i & 3; if (i % 30000 === 5) yield s; } return s; }
put('gen', [...gen()].join());
(async () => { let s = 0; for (let i = 0; i < N; i++) { s += i & 5; if (i % 30000 === 9) await null; } put('async', s); console.log(out.join('\n')); })();
