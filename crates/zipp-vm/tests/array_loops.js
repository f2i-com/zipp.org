'use strict';
// Loops over arrays whose steps compiled code reads by index.
const out = []; const say = (...a) => out.push(a.join(' '));
const N = 400;
const hot = (name, f) => { let last, seen = new Set(); for (let i = 0; i < N; i++) { last = f(i); seen.add(String(last)); } say(name, last, seen.size); };

const ints = Array.from({ length: 60 }, (_, i) => i), dbls = ints.map(x => x + 0.5), strs = ints.map(x => 's' + x), objs = ints.map(v => ({ v }));
const sum = a => { let s = 0; for (const x of a) s += x; return s; };
const join = a => { let s = ''; for (const x of a) s += x; return s.length; };
hot('ints', () => sum(ints)); hot('doubles', () => sum(dbls)); hot('strings', () => join(strs));
hot('fields', () => { let s = 0; for (const o of objs) s += o.v; return s; });
hot('empty', () => sum([])); hot('one', () => sum([7]));

// The kind of the elements changes at the same loop, and from step to step.
hot('kinds', i => sum(i % 50 === 49 ? dbls : ints)); hot('mixed', i => sum([1, 2.5, i > 300 ? '3' : 3, true, null]));
hot('overflow', () => sum([2147483647, 1, -5])); hot('minus zero', () => { let r = 0; for (const x of [0, -0]) r = 1 / x; return r; });
hot('nan', () => { let n = 0; for (const x of [NaN, 1, undefined]) if (x !== x) n++; return n; });

// Changed while the loop goes over it.
hot('grows', i => { const a = [1, 2, 3]; let n = 0; for (const x of a) { if (a.length < 40 + i % 3) a.push(x + 1); n += x; } return n; });
hot('shrinks', i => { const a = ints.slice(); let n = 0; for (const x of a) { a.pop(); n += x; } return n + a.length; });
hot('emptied', i => { const a = ints.slice(); let n = 0; for (const x of a) { if (x === 5 + i % 4) a.length = 0; n++; } return n; });
hot('shifted', () => { const a = ints.slice(); let s = ''; for (const x of a) { if (x % 3 === 0) a.shift(); s += x + ','; } return s; });
hot('spliced', () => { const a = ints.slice(0, 20); let s = ''; for (const x of a) { if (x % 5 === 0 && a.length < 40) a.splice(2, 1, 'p', 'q'); s += x; } return s; });
hot('swapped', () => { let a = [1, 2, 3], n = 0; for (const x of a) { a = [9, 9, 9, 9]; n += x; } return n; });
hot('assigned', () => { const a = [1, 2, 3, 4]; let k = 0, s = ''; for (a[k++] of [9, 8, 7]) s += a; return s; });
hot('own element', () => { const a = [1, 2, 3, 4]; for (a[0] of a); return a; });
hot('sorted', () => { const a = [5, 1, 4, 2, 3]; let s = ''; for (const x of a) { if (x === 1) a.sort(); s += x; } return s; });
hot('element set', () => { const a = [1, 2, 3, 4]; let s = ''; for (const x of a) { if (x === 1) { a[1] = 'two'; a[2] = 3.5; } s += x + ';'; } return s; });

// Holes read the prototype, whose element can be an accessor.
hot('holes', () => { let s = ''; for (const x of [1, , 3, , ]) s += String(x) + ','; return s; });
hot('long hole', () => { const a = [1]; a.length = 30; let n = 0; for (const x of a) if (x === undefined) n++; return n; });
hot('deleted', () => { const a = [1, 2, 3, 4, 5]; let s = ''; for (const x of a) { delete a[3]; s += x; } return s; });
Array.prototype[1] = 'proto'; hot('proto element', () => { let s = ''; for (const x of [1, , 3]) s += x; return s; }); delete Array.prototype[1];
let gets = 0; Object.defineProperty(Array.prototype, 2, { configurable: true, get() { gets++; return this.length; }, set(v) { Object.defineProperty(this, 2, { value: v, writable: true, enumerable: true, configurable: true }); } });
hot('proto getter', () => { let s = ''; for (const x of [1, 2, , 4]) s += x; return s; }); say('gets', gets); delete Array.prototype[2];
hot('own getter', i => { const a = [1, 2, 3, 4]; let n = 0, s = 0; if (i > 200) Object.defineProperty(a, 2, { get() { n++; return 30; } }); for (const x of a) s += x; return s + ':' + n; });
hot('getter throws', () => { const a = [1, 2, 3]; Object.defineProperty(a, 1, { get() { throw new Error('boom'); } }); let s = 0; try { for (const x of a) s += x; } catch (e) { return s + e.message; } });
hot('sparse', () => { const a = [1, 2]; a[5000] = 3; let n = 0, s = 0; for (const x of a) { n++; if (x) s += x; } return n + ':' + s; });

// Leaving, going on, and the loops around it.
hot('break', i => { let s = 0; for (const x of ints) { if (x > i % 7) break; s += x; } return s < 100; });
hot('continue', () => { let s = 0; for (const x of ints) { if (x & 1) continue; s += x; } return s; });
hot('continue two', () => { let s = 0; for (const x of ints) { if (x & 1) continue; if (x % 3 === 0) { s++; continue; } s += x; } return s; });
hot('return', () => { const f = k => { for (const x of ints) if (x === k) return 'at ' + x; return 'none'; }; return f(30) + f(99); });
hot('labels', () => { let s = 0; outer: for (const x of ints) { for (const y of ints) { if (y > x) continue outer; if (x > 40) break outer; s += y; } } return s; });
hot('nested same', () => { const a = [1, 2, 3]; let s = ''; for (const x of a) for (const y of a) s += x * y + ','; return s; });
hot('rows', () => { let s = 0; for (const r of [[1, 2], [3.5], [], ['4']]) for (const x of r) s += x; return s; });
hot('throws', i => { let s = 0; try { for (const x of ints) { if (x === 9) throw x; s += x; } } catch (e) { s += e; } finally { s++; } return s; });
hot('finally', () => { let s = 0; for (const x of ints) { try { if (x & 1) continue; s += x; } finally { s++; } } return s; });
hot('conditions', () => { let a = 0, b = 0; for (const x of dbls) if (x > 10) a += x; else b -= x; return a + ':' + b; });
hot('var after', () => { let n = 0; for (var x of ints) n++; return x + n; });
hot('var untouched', () => { var x = 'kept'; for (x of []); return x; });
hot('captured', () => { const fs = []; for (const x of [1, 2, 3]) fs.push(() => x); let s = 0; for (const f of fs) s = s * 10 + f(); return s; });
hot('reassigned', () => { let s = 0; for (let x of ints) { x *= 2; s += x; } return s; });
hot('pairs', () => { let s = 0; for (const [k, v] of [[1, 2], [3, 4], [5]]) s += k + (v ?? 10); return s; });
hot('objects apart', () => { let s = ''; for (const { v, w = 'd' } of [{ v: 1 }, { v: 2, w: 3 }]) s += v + w; return s; });

// Other things at the same loop.
const count = a => { let n = 0; for (const x of a) n += typeof x === 'number' ? x : 1; return n; };
const later = { length: 0, i: 0, [Symbol.iterator]() { let i = 0; return { length: 0, 0: 'no', next: () => ({ done: i === 4, value: i++ }) }; } };
class Sub extends Array { } class Own extends Array { *[Symbol.iterator]() { yield 100; yield 200; } }
const others = [ints, new Set(ints), 'text', new Uint8Array([1, 2, 3]), later, Sub.from([1, 2, 3]), Own.from([1, 2]), ints.values(), new Map([[1, 2]]), (function* () { yield 1; yield 2; })(), new Proxy([1, 2, 3], {}), Object.freeze([4, 5]), (function () { return arguments; })(1, 2, 3), new Float64Array([1.5, 2.5])];
hot('any iterable', i => count(others[i % others.length]));
for (const o of others) { const f = new Function('a', 'let n = 0; for (const x of a) n += typeof x === "number" ? x : 1; return n;'); let r; for (let i = 0; i < 200; i++) r = f(i < 150 ? ints : o); say('after arrays', r); }
for (const bad of [null, undefined, 5, {}]) { const f = new Function('a', 'let n = 0; for (const x of a) n += x; return n;'); let r; for (let i = 0; i < 200; i++) try { r = f(i < 150 ? ints : bad); } catch (e) { r = e.name; } say('not iterable', r); }

// In generators and async functions, and a loop entered while it runs.
hot('generator', () => { const g = function* (a) { for (const x of a) yield x * 2; }; let s = 0; for (const x of g(ints)) s += x; return s; });
{ let s = 0; const big = Array.from({ length: 50000 }, (_, i) => i & 255); for (const x of big) s += x; say('long', s); s = 0; for (const x of big) { if (s > 1e6) big.length = 0; s += x; } say('cut short', s > 1e6, big.length); }
{ let s = 0; const big = Array.from({ length: 50000 }, (_, i) => i < 40000 ? i & 15 : i < 45000 ? 0.25 : '1'); for (const x of big) s = +x + s; say('long kinds', s); }

// The iterator taken apart: a loop that has started keeps its `next`.
const AI = Object.getPrototypeOf([][Symbol.iterator]()), next = AI.next, iter = Array.prototype[Symbol.iterator];
hot('next replaced', i => { let s = ''; for (const x of [1, 2, 3]) { if (i > 200 && x === 1) AI.next = function () { const r = next.call(this); if (!r.done) r.value *= 10; return r; }; s += x; } for (const x of [1, 2, 3]) s += x; AI.next = next; return s; });
hot('iterator replaced', i => { if (i > 200) Array.prototype[Symbol.iterator] = function* () { yield this.length; }; let s = 0; for (const x of [5, 6, 7]) s += x; Array.prototype[Symbol.iterator] = iter; return s; });
(async () => { let s = 0; for (let i = 0; i < 100; i++) for (const x of ints) { if (x === 50) await null; s += x; } say('async', s); console.log(out.join('\n')); })();
