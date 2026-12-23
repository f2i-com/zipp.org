// Each row runs a case hot enough to compile it and prints one digest.
const N = 300;
const out = [];
function row(name, f) { let r; try { r = f(); } catch (e) { r = 'THROW ' + (e && e.name) + ': ' + (e && e.message); } console.log(name + ' = ' + (typeof r === 'string' ? r : JSON.stringify(r))); }
function rep(f) { let last, bad = 0; for (let i = 0; i < N; i++) { const s = JSON.stringify(f(i % 7)); if (i >= 7 && i % 7 === 0) { if (last !== undefined && s !== last) bad++; } if (i % 7 === 0) last = s; } return last + ' bad=' + bad; }
function drain(it) { const a = []; let r; let k = 0; while (!(r = it.next(k)).done && k < 50) { a.push(r.value); k++; } a.push('ret', r.value === undefined ? 'u' : r.value); return a; }

function* range(a, b) { for (let i = a; i < b; i++) yield i; return 'end' + b; }
row('forof', () => rep(k => { let t = 0; for (const x of range(0, 10 + k)) t += x; return t; }));
row('drain', () => rep(k => drain(range(k, k + 4))));
row('spread', () => rep(k => [...range(0, k)]));
row('destr', () => rep(k => { const [a, b, ...c] = range(k, k + 5); return [a, b, c]; }));
row('destr2', () => rep(k => { const [a, , b] = range(k, k + 5); return [a, b]; }));

function* sums() { let t = 0; while (true) { const x = yield t; if (x === undefined) return t; t += x; } }
row('send', () => rep(k => { const g = sums(); g.next(); let r; for (let i = 0; i < 20; i++) r = g.next(i + k); const e = g.next(); return [r, e, g.next(), g.next(1)]; }));

let log = [];
function* fin(k) { try { yield 1; if (k === 3) throw new Error('b' + k); yield 2; } catch (e) { log.push('c' + e.message); yield 'c'; } finally { log.push('f'); yield 'fy'; log.push('g'); } return 'r'; }
row('finally', () => rep(k => { log = []; const a = drain(fin(k)); return [a, log]; }));
row('break', () => rep(k => { log = []; let n = 0; for (const x of fin(k)) { if (++n > k % 3) break; } return [n, log]; }));
row('return', () => rep(k => { log = []; const g = fin(k); const a = []; for (let i = 0; i < k % 4; i++) a.push(g.next()); a.push(g.return('R'), g.next(), g.next(), g.return('Q')); return [a, log]; }));
row('throw', () => rep(k => { log = []; const g = fin(k); const a = []; for (let i = 0; i < k % 4; i++) a.push(g.next()); try { a.push(g.throw(new Error('T'))); a.push(g.next(), g.next()); } catch (e) { a.push('out ' + e.message); } a.push(g.next()); return [a, log]; }));

function* thrower(k) { let o = { v: 1 }; for (let i = 0; i < 10; i++) { if (i === k) o = null; yield o.v + i; } }
row('throws', () => rep(k => { const a = []; try { for (const x of thrower(k)) a.push(x); } catch (e) { a.push(e.name); } return a; }));
row('throws2', () => rep(k => { const g = thrower(k); const a = []; for (let i = 0; i < 12; i++) { try { a.push(g.next()); } catch (e) { a.push(e.name); } } return a; }));

let self; function* reent(k) { yield 1; try { self.next(); yield 'no'; } catch (e) { yield e.name; } yield k; }
row('reenter', () => rep(k => { self = reent(k); return drain(self); }));
function* reent2() { for (const x of self) yield x; }
row('reenter2', () => rep(k => { self = reent2(); const a = []; try { for (const x of self) a.push(x); } catch (e) { a.push(e.name); } a.push(self.next()); return a; }));

function* map(it, f) { for (const x of it) yield f(x); }
function* filter(it, f) { for (const x of it) if (f(x)) yield x; }
function* take(it, n) { if (n <= 0) return; let i = 0; for (const x of it) { yield x; if (++i >= n) return; } }
row('pipe', () => rep(k => { let t = []; for (const x of take(filter(map(range(0, 100), x => x * 3 + k), x => x % 2), 9)) t.push(x); return t; }));
row('pipeclose', () => rep(k => { log = []; function* src() { try { let i = 0; while (true) yield i++; } finally { log.push('closed'); } } const a = [...take(map(src(), x => x + k), 3)]; return [a, log]; }));

function* tree(n) { if (n) { yield* tree(n - 1); yield n; yield* tree(n - 1); } return n; }
row('tree', () => rep(k => [...tree(k % 5)]));
function* del(k) { const r = yield* range(0, k); yield 'r=' + r; const s = yield* [7, 8]; yield s === undefined ? 'u' : s; }
row('delegate', () => rep(k => drain(del(k))));
function* delsend() { const r = yield* sums(); return ['got', r]; }
row('delsend', () => rep(k => { const g = delsend(); g.next(); let r; for (let i = 0; i < 10; i++) r = g.next(i + k); return [r, g.next()]; }));
function* deltry(k) { try { yield* fin(k); } catch (e) { yield 'outer ' + e.message; } finally { log.push('of'); } }
row('delthrow', () => rep(k => { log = []; const g = deltry(k); const a = [g.next()]; a.push(g.throw(new Error('X')), g.next(), g.next(), g.next()); return [a, log]; }));
row('delreturn', () => rep(k => { log = []; const g = deltry(k); const a = [g.next()]; a.push(g.return(5), g.next(), g.next()); return [a, log]; }));

class Coll { #a; constructor(a) { this.#a = a; } *[Symbol.iterator]() { for (let i = 0; i < this.#a.length; i++) yield this.#a[i]; } *pairs() { let i = 0; for (const x of this) yield [i++, x]; } static *st(k) { yield this.name; yield k; } }
class Sub extends Coll { *pairs() { yield 'sub'; yield* super.pairs(); } }
row('class', () => rep(k => [[...new Coll([1, k, 3])], [...new Coll([k]).pairs()], [...new Sub([k, 2]).pairs()], [...Coll.st(k)], [...Sub.st(k)]]));

function* args() { yield arguments.length; for (const a of arguments) yield a; arguments[0] = 'z'; yield arguments[0]; }
row('arguments', () => rep(k => [...args(k, 2, 3)]));
function* sloppyArgs(a, b) { arguments[0] = 'm'; yield a; a = 'n'; yield arguments[0]; b = b + 1; yield [b, arguments[1]]; }
row('mapped', () => rep(k => [...sloppyArgs(k, 2)]));
function* rest(a, ...r) { yield a; yield r; for (const x of r) yield x; }
row('rest', () => rep(k => [...rest(k, 2, 3, k)]));
function* defs(a = 5, { b = 6, c } = { c: 7 }) { yield a; yield b; yield c; }
row('defaults', () => rep(k => [[...defs()], [...defs(k)], [...defs(k, { b: 1, c: k })]]));
function* evals(k) { var q = k; eval('var w = q + 1'); yield w; eval('w = w * 2'); yield w; yield eval('q'); }
row('eval', () => rep(k => [...evals(k)]));
function* thisgen() { yield this === undefined ? 'u' : typeof this; yield this && this.v; }
row('this', () => rep(k => [[...thisgen.call({ v: k })], [...thisgen.call(5)]]));
function* nt() { yield new.target === undefined; }
row('newtarget', () => rep(k => { let e; try { new nt(); } catch (x) { e = x.name; } return [[...nt()], e]; }));

function* poly(k) { let x = k; for (let i = 0; i < 12; i++) { if (i === 5) x = x + 0.5; if (i === 8) x = 's' + x; if (i === 10) x = { toString() { return 'obj'; } } + ''; yield x; } }
row('poly', () => rep(k => [...poly(k)]));
function* big(k) { let a = 2147483640 + k, b = 1n << 60n; for (let i = 0; i < 6; i++) { a += i; b *= 3n; yield a | 0; yield String(b); yield a; } }
row('overflow', () => rep(k => [...big(k)]));
function* clos(k) { const fs = []; for (let i = 0; i < 4; i++) { fs.push(() => i * k); yield fs.length; } let s = 0; for (const f of fs) s += f(); yield s; let z = 1; const inc = () => ++z; yield inc(); yield z; }
row('closures', () => rep(k => [...clos(k)]));
function* sw(k) { for (let i = 0; i < 5; i++) { switch ((i + k) % 4) { case 0: yield 'a'; break; case 1: yield 'b'; case 2: yield 'c'; break; default: continue; } yield '-'; } lab: for (;;) { for (;;) { yield 'x'; break lab; } } }
row('switch', () => rep(k => [...sw(k)].join('')));
function* strs(k) { let s = ''; for (let i = 0; i < 20; i++) { s += String.fromCharCode(97 + (i + k) % 26); if (i % 5 === 0) yield s; } return s; }
row('strappend', () => rep(k => drain(strs(k))));
function* chars(str) { let acc = ''; for (let i = 0; i < str.length; i++) { acc += str[i]; if (str[i] === ' ') { yield acc; acc = ''; } } yield acc; }
row('chars', () => rep(k => [...chars('the quick brown fox ' + k + ' jumps')]));
function* nestedtry(k) { for (let i = 0; i < 4; i++) { try { try { if (i === k % 4) throw i; yield i; } finally { log.push('i' + i); } } catch (e) { yield 'e' + e; continue; } yield 'n'; } }
row('nestedtry', () => rep(k => { log = []; return [[...nestedtry(k)], log]; }));
function* yieldargs(k) { const o = { f(a, b, c) { return [a, b, c].join(); } }; const r = o.f(yield 1, yield 2, k + (yield 3)); yield r; const p = [yield 4, ...(yield 5)]; yield p; yield { x: yield 6, [yield 7]: 8 }; yield `${yield 8}-${yield 9}`; }
row('yieldargs', () => rep(k => { const g = yieldargs(k); const a = []; const s = [0, 'a', 'b', 4, 0, 'd', [1, 2], 0, 'xx', 'key', 0, 't1', 't2', 0]; for (const v of s) a.push(g.next(v)); return a; }));

function* inf() { let a = 0, b = 1; for (;;) { yield a; [a, b] = [b, a + b]; } }
row('fib', () => rep(k => { const a = []; for (const x of inf()) { if (a.length > 20 + k) break; a.push(x); } return a; }));
row('protonext', () => { const P = Object.getPrototypeOf(Object.getPrototypeOf(range(0, 1))); const orig = P.next; let n = 0; const go = () => { let t = 0; for (const x of range(0, 5)) t += x; return t; }; for (let i = 0; i < N; i++) go(); P.next = function (v) { n++; return orig.call(this, v); }; const a = go(); P.next = orig; return [a, n, go()]; });
function sumOf(g) { let t = 0; for (const x of g) t += x; return t; }
row('mixednext', () => { for (let i = 0; i < 40 * N; i++) { sumOf(range(0, 5)); sumOf([1, 2]); sumOf(new Set([3])); } const g = range(0, 5); const o = g.next; let n = 0; g.next = function () { n++; return o.call(this); }; const r = [sumOf(g), n]; const h = range(0, 3); h[Symbol.iterator] = () => [7, 8][Symbol.iterator](); r.push(sumOf(h), sumOf(range(0, 5))); return r; });
row('protoswap', () => { function* q(k) { yield k; yield k + 1; } const r = []; for (let i = 0; i < 4 * N; i++) sumOf(q(1)); const GP = Object.getPrototypeOf(q.prototype); Object.setPrototypeOf(q.prototype, Object.assign(Object.create(GP), { next() { return { done: true }; } })); r.push(sumOf(q(1))); Object.setPrototypeOf(q.prototype, Object.assign(Object.create(GP), { [Symbol.iterator]() { return [40, 2][Symbol.iterator](); } })); r.push(sumOf(q(1))); Object.setPrototypeOf(q.prototype, GP); r.push(sumOf(q(1))); q.prototype[Symbol.iterator] = function* () { yield 100; }; r.push(sumOf(q(1))); delete q.prototype[Symbol.iterator]; r.push(sumOf(q(1))); const IP = Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]())); const oi = IP[Symbol.iterator]; IP[Symbol.iterator] = function () { return [9][Symbol.iterator](); }; r.push(sumOf(q(1))); IP[Symbol.iterator] = oi; r.push(sumOf(q(1))); return r; });
row('ownnext', () => rep(k => { const g = range(0, 5); const o = g.next; let c = 0; g.next = function () { c++; return o.call(this); }; let t = 0; for (const x of g) t += x; return [t, c]; }));
row('ownmid', () => rep(k => { const g = range(0, 5); let t = 0; for (const x of g) { t += x; if (x === 2) g.next = () => ({ done: true }); } return t; }));
row('stepinside', () => rep(k => { const g = range(0, 12); const a = []; for (const x of g) { a.push(x); if (x % 3 === 0) a.push(g.next()); } return a; }));
row('retinside', () => rep(k => { const g = range(0, 12); const a = []; for (const x of g) { a.push(x); if (x === k) a.push(g.return('q')); } return a; }));

function deep(n) { return n === 0 ? range(0, 3) : (function* () { for (const x of deep(n - 1)) yield x + 1; })(); }
row('deep', () => rep(k => [...deep(20 + k)]));
row('stack', () => { let last = 0; function* f(n) { last = n; for (const x of f(n + 1)) yield x; } try { for (const x of f(0)); } catch (e) { return e.name + ' ' + (last > 50); } return 'none'; });
row('errstack', () => { function* boom() { yield 1; throw new Error('kaboom'); } let r; for (let i = 0; i < N; i++) { try { for (const x of boom()) { } } catch (e) { r = e.message + ' ' + /boom/.test(e.stack); } } return r; });
let glob = 0; function* globs(k) { for (let i = 0; i < 5; i++) { glob += k; yield glob; } }
row('globals', () => rep(k => { glob = 0; const a = []; for (const x of globs(k)) { a.push(x); glob += 100; } return [a, glob]; }));
function* tdz(k) { if (k > 3) { try { yield zz; } catch (e) { yield e.name; } } let zz = k; yield zz; }
row('tdz', () => rep(k => [...tdz(k)]));
const objgen = { *a() { yield 1; }, *['b' + 1]() { yield 2; }, async *c() { yield 3; } };
row('objgen', () => rep(k => [[...objgen.a()], [...objgen.b1()], typeof objgen.c().next]));
function* objs(k) { for (let i = 0; i < 40; i++) yield { i, s: 'x' + i, a: [i, k] }; }
row('objs', () => rep(k => { let t = 0; const keep = []; for (const o of objs(k)) { t += o.i + o.a[1] + o.s.length; if (o.i % 9 === 0) keep.push(o); } return [t, keep]; }));
row('entries', () => rep(k => { const m = new Map([[1, k], ['b', 3]]); const g = (function* () { for (const [a, b] of m) yield [b, a]; for (const [i, v] of [5, 6].entries()) yield i * v; yield* m.keys(); })(); return [...g]; }));
row('interleave', () => rep(k => { const gs = [range(0, 5), range(10, 13), fin(k), sums()]; log = []; const a = []; for (let r = 0; r < 7; r++) for (const g of gs) { const s = g.next(r); a.push(s.done ? '.' : s.value); } return a.join(); }));
row('from', () => rep(k => [Array.from(range(0, k)), Array.from(range(0, 4), x => x * k), Math.max(...range(0, 5 + k)), new Set(range(0, k)).size, Object.fromEntries((function* () { yield ['a', k]; yield ['b', 1]; })())]));
row('proto', () => { function* g() { yield 1; } g.prototype.hello = function () { return 'hi' + this.next().value; }; const r = g().hello(); g.prototype = null; return [r, typeof g().next]; });
row('tostr', () => { const g = range(0, 1); return [String(g), typeof g, g[Symbol.iterator]() === g, Object.prototype.toString.call(range)]; });
(async () => {
  async function* ag(k) { try { for (let i = 0; i < 4; i++) { yield i + k; await null; } } finally { log.push('af'); } }
  let a = []; log = []; for (let i = 0; i < 40; i++) { let t = 0; for await (const x of ag(i % 3)) { t += x; if (x === 4) break; } a.push(t); }
  console.log('asyncgen = ' + a.join() + ' ' + log.length);
  async function f(k) { let t = 0; for (const x of range(0, 5)) { t += await x; } try { await Promise.reject(new Error('n' + k)); } catch (e) { t += e.message; } return t; }
  a = []; for (let i = 0; i < 60; i++) a.push(await f(i % 4)); console.log('async = ' + a.slice(-6).join());
})();

(() => {
  function* range(a, b) { for (let i = a; i < b; i++) yield i; }
  function sum(g) { let t = 0; for (const x of g) t += x; return t; }
  for (let i = 0; i < 20000; i++) sum(range(0, 5)); for (let i = 0; i < 20000; i++) sum([1, 2, 3]); for (let i = 0; i < 20000; i++) sum(range(0, 5));
  let n = 0; const g = range(0, 5); const o = g.next; g.next = function () { n++; return o.call(this); };
  console.log('replaced next = ' + sum(g) + ' ' + n);
})();
