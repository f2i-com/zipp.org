// async function semantics against Node: every row prints the last results and an order hash
const N = globalThis.GEN_N || 300;
let ord = 0; const mark = x => { ord = (Math.imul(ord, 31) + x) | 0; };
const rows = [];
const row = (n, f) => rows.push([n, f]);
const sleep = v => new Promise(r => setTimeout(r, 0, v));
row('simple', async i => { mark(i); const a = await i; mark(a + 1); return a + 1; });
row('chain', async i => { const f = async d => d === 0 ? i : 1 + await f(d - 1); return f(i % 12); });
row('loop', async i => { let s = 0; for (let k = 0; k < 20; k++) { s += await k; mark(s); } return s; });
row('loop promise', async i => { let s = 0; for (let k = 0; k < 8; k++) s += await Promise.resolve(k * i); return s; });
row('pending', async i => { let r; const p = new Promise(x => r = x); Promise.resolve().then(() => { mark(7); r(i); }); const v = await p; mark(v); return v * 2; });
row('catch', async i => { try { await Promise.reject(new Error('e' + i)); } catch (e) { mark(3); return e.message; } });
row('catch sync', async i => { try { if (i & 1) throw new TypeError('t' + i); await 1; return 'ok'; } catch (e) { return e.name + e.message; } });
row('finally', async i => { let s = ''; try { s += await 'a'; if (i & 1) return s + 'r'; s += 'b'; } finally { s += await 'f'; mark(s.length); if (i % 3 === 0) return s + 'F'; } return s; });
row('finally throw', async i => { const f = async () => { try { await null; throw new Error('x' + i); } finally { await null; mark(5); } }; try { await f(); } catch (e) { return e.message; } });
row('nested try', async i => { let o = ''; for (let k = 0; k < 6; k++) { try { try { if (k === 2) continue; if (k === 4) break; o += await k; if (k === 3) throw k; } finally { o += 'f'; await 0; } } catch (e) { o += 'c' + e; } } return o; });
row('labels', async i => { let o = 0; outer: for (let a = 0; a < 5; a++) { for (let b = 0; b < 5; b++) { if (b === 3) continue outer; if (a === 3) break outer; o += await (a * b); try { if (b === 2) continue outer; } finally { o++; } } } return o; });
row('return await', async i => { const g = async () => { await null; throw i; }; const h = async () => { try { return await g(); } catch (e) { return 'c' + e; } }; const k = async () => { try { return g(); } catch (e) { return 'never'; } }; let r = await h(); try { r += await k(); } catch (e) { r += 'o' + e; } return r; });
row('thenable', async i => { const t = { then(ok, no) { mark(9); i & 1 ? ok(i) : no('n' + i); } }; try { return 'v' + await t; } catch (e) { return 'c' + e; } });
row('thenable getter', async i => { let n = 0; const t = { get then() { n++; return undefined; } }; const r = await t; return (r === t) + ' ' + n; });
row('order', async i => { const l = []; const a = async t => { l.push(t + 1); await null; l.push(t + 2); await null; l.push(t + 3); }; const p = Promise.resolve().then(() => l.push('p1')).then(() => l.push('p2')).then(() => l.push('p3')); const x = a('a'), y = a('b'); l.push('s'); await Promise.all([x, y, p]); return l.join(); });
row('order settle', async i => { const l = []; const f = async () => { l.push('f'); return Promise.resolve(1).then(() => l.push('in')); }; f().then(() => l.push('f done')); (async () => { await new Promise(r => r(Promise.resolve())); l.push('nested'); })(); for (let k = 0; k < 6; k++) { await null; l.push(k); } return l.join(); });
class P0 { #v = 1; static s = 5; constructor(x) { this.x = x; } async m(k) { return this.x + await k; } async inc() { this.#v += await 1; return this.#v; } static async st(k) { return this.s + await k; } get g() { return this.x; } }
class P1 extends P0 { async m(k) { const a = await super.m(k); return a * 2 + super.g; } ar(k) { const f = async () => { await null; return this.x + k; }; return f(); } }
row('methods', async i => { const o = new P1(i), q = new P0(3); return [await o.m(2), await q.m(1), await o.ar(5), await o.inc(), await o.inc(), await P1.st(1)].join(); });
row('arguments', async i => { const f = async function (a, b) { arguments[0] = 9; await null; a++; const s = arguments[0] + arguments.length; await null; b = 4; return a + ',' + s + ',' + arguments[1] + ',' + [...arguments].join('/'); }; return f(i, 2, 3); });
row('strict arguments', async i => { 'use strict'; const f = async function (a) { arguments[0] = 9; await null; return a + ',' + arguments[0]; }; return f(i); });
row('defaults', async i => { const f = async (a, b = a + 1, { c = b, ...r } = { d: 1 }, ...z) => { await 0; return [a, b, c, JSON.stringify(r), z.length].join(); }; try { return await f(i) + await f(i, 2, { c: 3, e: 4 }, 5, 6); } catch (e) { return e.message; } });
row('defaults throw', async i => { const f = async (a = (() => { throw new Error('d' + i); })()) => a; try { const p = f(); mark(1); await p; } catch (e) { return e.message; } });
row('closures', async i => { const fs = []; for (let k = 0; k < 4; k++) { fs.push(async () => { await null; return k++; }); await k; } let o = ''; for (const f of fs) o += await f(), o += await f(); return o; });
row('var closure', async i => { var x = 0; const inc = () => { x++; }; for (let k = 0; k < 5; k++) { inc(); await inc(); } return x; });
row('destructure', async i => { const { a, b: [c, d = await 4] } = await { a: 1, b: [2] }; const [e, , f = await 7] = await [i, 1]; return [a, c, d, e, f].join(); });
row('spread', async i => { const f = (...a) => a.length + a[a.length - 1]; return f(...await [1, 2, 3], await i, ...[await 5]) + [...await 'xyz'].join('-'); });
row('template', async i => `${await i}-${await 'b'}-${(await { q: 1 }).q}`);
row('logical', async i => (await (i & 1)) && (await 'y') || ((await null) ?? (await 'z')));
row('assign', async i => { const o = { n: 1, a: [1, 2] }; o.n += await 2; o.a[await 1] *= await 3; o.z ??= await 'k'; let v = 1; v += await (v = 10, 5); return JSON.stringify(o) + v; });
row('for await', async i => { let s = 0; for await (const x of [1, Promise.resolve(2), i]) s += x; async function* g() { for (let k = 0; k < 4; k++) { mark(k); yield k; await null; } } for await (const x of g()) { if (x === 3) break; s += x * 10; } return s; });
row('for of await', async i => { let s = ''; for (const x of new Set([1, 2, 3])) { s += await x; } for (const [k, v] of new Map([[1, 2], [3, 4]])) s += k + await v; for (const k in { a: 1, b: 2 }) s += k + await k; return s; });
function* gen(n) { try { for (let i = 0; i < n; i++) yield i; } finally { mark(42); } }
row('gen in async', async i => { let s = 0; for (const x of gen(6)) { s += await x; if (x === 4) break; } for (const x of gen(3)) s += x; return s; });
row('iter close throw', async i => { try { for (const x of gen(6)) { await null; if (x === 2) throw 'q' + x; } } catch (e) { return e; } });
row('switch', async i => { switch (await (i % 4)) { case 0: return 'zero'; case await 1: mark(1); case 2: await null; return 'one-two'; default: return 'def' + await i; } });
row('while', async i => { let n = i % 7, s = 0; while (await n) { s += n--; } do { s += await 1; } while (s < 10); return s; });
row('race', async i => { const r = await Promise.race([sleepless(3, i), sleepless(1, 'w'), sleepless(2, 'l')]); return r; });
async function sleepless(n, v) { for (let k = 0; k < n; k++) await null; return v; }
row('all settled', async i => { const r = await Promise.allSettled([sleepless(1, 1), (async () => { throw i; })(), 3]); return JSON.stringify(r); });
row('any', async i => { try { return await Promise.any([Promise.reject(1), sleepless(2, 'a' + i)]); } catch (e) { return e.constructor.name; } });
class MyP extends Promise { static get [Symbol.species]() { return Promise; } }
row('subclass', async i => { const p = new MyP(r => r(i)); p.constructor = { [Symbol.species]: Promise }; const a = await p; const b = await MyP.resolve(3); return a + b; });
row('own then', async i => { const p = Promise.resolve(i); p.then = function (a, b) { mark(77); return Promise.prototype.then.call(this, v => a(v + 100), b); }; const f = async () => p; return (await p) + ',' + (await f()); });
row('ctor getter', async i => { const p = Promise.resolve(i); let n = 0; Object.defineProperty(p, 'constructor', { get() { n++; return Promise; } }); const v = await p; return v + ',' + n; });
row('ctor throws', async i => { const p = Promise.resolve(i); Object.defineProperty(p, 'constructor', { get() { throw new Error('ctor' + i); } }); try { await p; } catch (e) { return e.message; } });
row('bigint sym', async i => { const s = Symbol('s'); return String(await s) + (await 5n) + typeof (await undefined) + (await 'str'); });
row('new target', async i => { function C() { const f = async () => { await null; return new.target === C; }; this.p = f(); } return new C().p; });
row('recursion', async i => { const fib = async n => n < 2 ? n : await fib(n - 1) + await fib(n - 2); return fib(i % 8); });
row('mutual', async i => { const ev = async n => n === 0 ? true : od(n - 1), od = async n => n === 0 ? false : ev(n - 1); return ev(i % 15); });
row('stack', async i => { const f = async () => { await null; const e = new Error('s'); return e.stack.split('\n').length > 1 && /at f/.test(e.stack); }; return f(); });
row('eval', async i => { var q = i; const r = eval('q + 1'); await null; return r + eval('q'); });
row('mixed types', async i => { let v = await [1, 1.5, 'a', null, undefined, true, {}, [1]][i % 8]; return typeof v + (v + 1); });
row('props', async i => { const o = { a: { b: i } }; o.a.c = await o.a.b; const { a } = o; await null; a.d = a.b + a.c; delete a.b; return JSON.stringify(o) + ('b' in a); });
row('regexp', async i => { const m = /(\d+)-(?<n>\w+)/.exec(await `x${i}-ab`); await null; return m[1] + m.groups.n + 'aXbX'.replace(/X/g, await '.'); });
row('typed', async i => { const t = new Float64Array(4); for (let k = 0; k < 4; k++) t[k] = await (k / 2); let s = 0; for (const x of t) s += x; return s + new Uint8Array([await 300])[0]; });
row('deep sync', async i => { let s = 0; const f = n => n ? 1 + f(n - 1) : 0; for (let k = 0; k < 5; k++) { s += f(50); await null; } return s; });
row('big frame', async i => { let a = 1, b = 2, c = 3, d = 4, e = 5, f = 6, g = 7, h = 8, j = 9, k = 10, l = 11, m = 12; for (let q = 0; q < 6; q++) { a += await b; b ^= c; c += d; d -= await e; e += f; f ^= g; g += h; h -= j; j += k; k ^= l; l += m; m -= a; } return [a, b, c, d, e, f, g, h, j, k, l, m].join(); });
row('concurrent', async i => { const l = []; await Promise.all([1, 2, 3].map(async x => { for (let k = 0; k < x; k++) { l.push(x * 10 + k); await null; } return x; })); return l.join(); });
row('late catch', async i => { const p = (async () => { await null; throw new Error('late' + i); })(); const q = p.catch(e => e.message); return q; });
row('async in getter', async i => { const o = { get v() { return (async () => { await null; return this.w; })(); }, w: i }; return await o.v + await o['v']; });
row('uninit', async i => { try { await null; x; let x = 1; } catch (e) { return e.name; } });
row('const assign', async i => { const c = 1; try { await null; eval('c = 2'); } catch (e) { return e.name; } });
row('iife', async i => (async () => { let t = 0; for (let k = 0; k < 3; k++) t += await (async x => (await null, x * 2))(k); return t; })());
(async () => {
  for (const [name, f] of rows) {
    ord = 0; let last = [];
    for (let i = 0; i < N; i++) { let r; try { r = await f(i); } catch (e) { r = 'THROW ' + (e && e.message || e); } last.push(String(r)); mark(last[last.length - 1].length); }
    let h = 0; for (const s of last) for (let k = 0; k < s.length; k++) h = (Math.imul(h, 33) + s.charCodeAt(k)) | 0;
    console.log(name + ' = ' + last.slice(-3).join(' ; ') + ' #' + h + ' o' + ord);
  }
  // timers between, and the settle order of rejections
  let t = 0; for (let i = 0; i < 20; i++) t += await sleep(i); console.log('timers = ' + t);
  // a deep chain
  const d = async n => { if (n === 0) return 0; return 1 + await d(n - 1); }; console.log('deep = ' + await d(1500));
  // long in-place loop
  let s = 0; for (let i = 0; i < 50000; i++) s = (s + await i) | 0; console.log('long = ' + s);
})();
