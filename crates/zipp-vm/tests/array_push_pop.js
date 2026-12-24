'use strict';
// `push` and `pop`, which compiled code does in place where they are the Arrays' own.
const out = []; const say = (...a) => out.push(a.join(' '));
const N = 400;
const show = v => typeof v === 'object' && v !== null ? JSON.stringify(v) : Object.is(v, -0) ? '-0' : String(v);
const hot = (name, f) => { let last, seen = new Set(); for (let i = 0; i < N; i++) { try { last = f(i); } catch (e) { last = e.constructor.name; } last = show(last); seen.add(last); } say(name, last, seen.size); };

// What is pushed, and how many.
hot('ints', () => { const a = []; for (let i = 0; i < 40; i++) a.push(i); return a; });
hot('doubles', () => { const a = []; for (let i = 0; i < 20; i++) a.push(i / 4); return a; });
hot('zeros', () => { const a = []; for (const x of [0, -0, NaN, Infinity]) { a.push(x * 1); a.push(-x); } return a.map(show); });
hot('bools', () => { const a = []; for (let i = 0; i < 10; i++) a.push(i > 4); return a; });
hot('strings', () => { const a = []; for (let i = 0; i < 10; i++) a.push('s' + i); return a; });
hot('objects', i => { const a = []; for (let k = 0; k < 10; k++) a.push({ k }); return a; });
hot('nothing', () => { const a = []; for (const x of [null, undefined, null]) a.push(x); return a.map(String); });
hot('closures', () => { const a = []; for (let i = 0; i < 9; i++) a.push(() => i); return a.map(f => f()); });
hot('two', () => { const a = []; for (let i = 0; i < 15; i++) a.push(i, i + 0.5); return a; });
hot('three', () => { const a = []; for (let i = 0; i < 9; i++) a.push(i, 'x', { i }); return a; });
hot('four', () => { const a = []; for (let i = 0; i < 9; i++) a.push(i, 1, 2, 3); return a.length; });
hot('none', () => { const a = [1]; let s = ''; for (let i = 0; i < 9; i++) s += a.push(); return s + a; });
hot('spread', () => { const a = []; for (let i = 0; i < 9; i++) a.push(...[i, i]); return a; });
hot('answers', () => { const a = []; let s = ''; for (let i = 0; i < 9; i++) s += a.push(i) + ',' + a.push(i, i) + ';'; return s; });
hot('answer is an int', () => { const a = []; let n = 0; for (let i = 0; i < 9; i++) n += a.push(i) * 2; return n; });

// Popped.
hot('pop', () => { const a = [1, 2.5, 'three', null, { four: 4 }]; const b = []; for (let i = 0; i < 7; i++) b.push(a.pop()); return b.map(show).join() + a.length; });
hot('stack', () => { const a = []; let t = 0; for (let i = 0; i < 50; i++) { a.push(i); a.push(i + 1); t += a.pop(); if (i & 1) t += a.pop(); } return t + ':' + a; });
hot('drained', () => { const a = [[1, [2, [3, 4]], 5], 6]; const o = []; while (a.length) { const x = a.pop(); if (Array.isArray(x)) for (const y of x) a.push(y); else o.push(x); } return o; });
hot('pop until undefined', () => { const a = [3, 2, 1]; let x, s = ''; while ((x = a.pop()) !== undefined) s += x; return s + a.length; });
hot('pop holes', () => { const a = [1, , 3, , ]; let s = ''; for (let i = 0; i < 4; i++) s += a.pop() + ','; return s + a.length; });
Array.prototype[1] = 'inherited'; hot('pop inherited', () => { const a = [1, , 3]; return [a.pop(), a.pop(), a.length, a.pop(), a.pop()]; }); delete Array.prototype[1];
hot('pop accessor', () => { const a = [1, 2, 3]; let n = 0; Object.defineProperty(a, 2, { configurable: true, get() { return ++n; } }); return [a.pop(), a.pop(), a.length]; });
hot('pop fixed element', () => { const a = [1, 2]; Object.defineProperty(a, 1, { value: 5, configurable: false }); try { a.pop(); } catch (e) { return e.constructor.name + a; } });
hot('pop with an argument', () => { const a = [1, 2, 3]; let s = ''; for (let i = 0; i < 3; i++) s += a.pop(i); return s; });

// What was read of the array before is read again after.
hot('length after', () => { const a = [1]; let s = 0; for (let i = 0; i < 20; i++) { s += a.length; a.push(i); s += a.length; a.pop(); s += a.length * 100; a.push(i); } return s; });
hot('element after', () => { const a = [5]; let s = ''; for (let i = 0; i < 12; i++) { s += a[a.length - 1]; a.push(i); s += a[a.length - 1]; } return s; });
hot('gone after', () => { const a = [1, 2, 3]; let s = ''; for (let i = 0; i < 4; i++) { s += a[2] + ','; a.pop(); s += a[2] + ';'; } return s; });
hot('refilled', () => { const a = [1, 2, 3]; let s = ''; for (let i = 0; i < 9; i++) { s += a[2]; a.pop(); a.push('n' + i); } return s; });
const alias = (a, b, n) => { let s = 0; for (let i = 0; i < n; i++) { s += a.length + a[0]; b.push(i); s += a[a.length - 1]; } return s; };
hot('other array', () => alias([1, 2], [3], 30)); hot('same array', () => { const a = [1, 2]; return alias(a, a, 30); });
hot('sometimes the same', i => { const a = [1, 2]; return alias(a, i % 40 === 39 ? a : [], 9); });
const copy = (a, b) => { for (let i = 0; i < a.length && b.length < 50; i++) b.push(a[i]); return b.length; };
hot('copy', () => copy([1, 2, 3], [])); hot('onto itself', () => { const a = [1, 2, 3]; return copy(a, a) + ':' + a; });
const drop = (a, b) => { let s = 0; for (let i = 0; i < a.length; i++) { s += a[i]; b.pop(); } return s + ':' + a.length; };
hot('pop another', () => drop([1, 2, 3, 4], [1, 2])); hot('pop the same', () => { const a = [1, 2, 3, 4]; return drop(a, a); });
hot('for of grows', () => { const a = [1]; let n = 0; for (const x of a) { if (a.length < 30) a.push(x + 1); n += x; } return n; });
hot('for of pops', () => { const a = [1, 2, 3, 4, 5]; let n = 0; for (const x of a) { a.pop(); n += x; } return n; });

// Arrays that may not change, or not that way.
const each = (name, make, f = a => { a.push(9); }) => hot(name, () => { const a = make(); let e = ''; for (let i = 0; i < 3; i++) try { e += show(f(a)) + ' '; } catch (x) { e += x.constructor.name + ' '; } return e + a.length + '|' + Array.from(a); });
const kinds = {
  plain: () => [1, 2], frozen: () => Object.freeze([1, 2]), sealed: () => Object.seal([1, 2]), closed: () => Object.preventExtensions([1, 2]),
  'fixed length': () => Object.defineProperty([1, 2], 'length', { writable: false }),
  named: () => Object.assign([1, 2], { name: 'x' }), 'own push': () => Object.assign([1, 2], { push: x => 'mine' + x }), 'own pop': () => Object.assign([1, 2], { pop: () => 'mine' }),
  'own both later': () => { const a = [1, 2]; a.push = () => 'p'; a.pop = () => 'q'; delete a.push; return a; },
  'no prototype methods': () => Object.setPrototypeOf([1, 2], {}), 'other prototype': () => Object.setPrototypeOf([1, 2], { __proto__: Array.prototype, push(x) { return 'other' + x; } }),
  long: () => { const a = [1, 2]; a.length = 70; return a; },
  args: () => (function () { return arguments; })(1, 2), like: () => ({ length: 2, 0: 1, 1: 2, push: Array.prototype.push, pop: Array.prototype.pop }),
  proxy: () => new Proxy([1, 2], {}), mine: () => ({ length: 0, push(x) { return 'm' + x; }, pop() { return 'mp'; } }), typed: () => new Uint8Array(2),
};
const p1 = a => a.push(9), p2 = a => a.push(8, 9.5), pp = a => a.pop();
for (const k in kinds) { each('push ' + k, kinds[k], a => a.push(9)); each('push two ' + k, kinds[k], a => a.push(8, 9.5)); each('pop ' + k, kinds[k], a => a.pop()); }
for (const k in kinds) { each('one site push ' + k, kinds[k], p1); each('one site push two ' + k, kinds[k], p2); each('one site pop ' + k, kinds[k], pp); }
hot('no object', i => { const a = i % 2 ? null : undefined; a.push(1); }); hot('a string', () => 'abc'.push(1)); hot('a number', () => (5).pop());
hot('too long', () => { const a = []; a.length = 4294967295; try { a.push(7); } catch (e) { return e.constructor.name + a.length + a[4294967295]; } });
hot('sparse', () => { const a = [1]; a[100000] = 2; a.push(3); return [a.length, a.pop(), a.pop(), a.length]; });

// Subclasses.
class Plain extends Array {} class Own extends Array { push(...x) { return super.push(...x.map(y => y * 2)); } pop() { return 'own ' + super.pop(); } } class Under extends Plain { pop() { return 'under'; } }
const fill = (a, n) => { for (let i = 0; i < n; i++) a.push(i); let s = ''; for (let i = 0; i < 3; i++) s += a.pop() + ','; return s + a.length + a.constructor.name; };
hot('subclass', () => fill(new Plain(), 12)); hot('subclass with its own', () => fill(new Own(), 12)); hot('subclass of a subclass', () => fill(new Under(), 12)); hot('an array again', () => fill([], 12));
hot('subclass changed', i => { if (i === 300) Plain.prototype.push = function (x) { this[this.length] = 'c' + x; }; return fill(new Plain(), 5); }); delete Plain.prototype.push;

// Split up: `push` is read before its argument is worked out.
const other = { v: 1, get g() { return this.v; } };
hot('argument reads', () => { const a = [], b = [{ v: 1 }, { v: 2 }]; for (let i = 0; i < 9; i++) a.push(b[i % 2].v + other.g); return a; });
hot('argument replaces push', () => { const a = [1]; const f = () => { a.push = () => 'new'; return 5; }; const r = a.push(f()); return [r, a.length, a.push(1)]; });
hot('argument pushes', () => { const a = [1]; for (let i = 0; i < 5; i++) a.push(a.push(i) + a.length); return a; });
hot('argument swaps the array', () => { let a = [1]; const b = a; a.push((a = [2], 3)); return [a, b]; });
hot('argument throws', () => { const a = [1]; try { a.push((() => { throw new Error('x'); })()); } catch (e) { return e.message + a; } });
hot('argument freezes', () => { const a = [1]; try { a.push((Object.freeze(a), 2)); } catch (e) { return e.constructor.name + a; } });
hot('argument empties', () => { const a = [1, 2, 3]; a.push((a.length = 0, 4)); return a; });

// In small functions that are compiled into their callers.
class Queue {
  constructor() { this.items = []; this.n = 0; }
  add(x) { this.items.push(x); } put(x) { return this.items.push(x); } two(x, y) { this.items.push(x, y); return this; } take() { return this.items.pop(); }
  counted(x) { this.n++; this.items.push(x); } after(x) { this.items.push(x); this.n = this.items.length; return this.n; } maybe(x) { if (x % 3) this.items.push(x); else this.n++; }
}
hot('method', () => { const q = new Queue(); for (let i = 0; i < 12; i++) q.add(i); return q.items; });
hot('method answers', () => { const q = new Queue(); let s = 0; for (let i = 0; i < 12; i++) s += q.put(i / 2); return s + ':' + q.items; });
hot('method pushes two', () => { const q = new Queue(); for (let i = 0; i < 6; i++) q.two(i, '' + i).two(i, i); return q.items; });
hot('method pops', () => { const q = new Queue(); let s = ''; for (let i = 0; i < 12; i++) { q.add(i); if (i % 4 === 3) s += q.take() + q.take(); } return s + ':' + q.items; });
hot('method counts', () => { const q = new Queue(); for (let i = 0; i < 12; i++) { q.counted(i); q.after(i); q.maybe(i); } return [q.n, q.items]; });
hot('method, other lists', i => { const q = new Queue(); if (i > 350) q.items = i % 2 ? Object.freeze([1]) : { push(x) { this.last = x; }, pop() { return this.last; } }; let e = ''; for (let k = 0; k < 4; k++) try { q.add(k); e += q.take(); } catch (x) { e += x.constructor.name; } return i > 350 ? e : e; });
const add = (a, x) => a.push(x), take = a => a.pop();
hot('function', () => { const a = []; let s = 0; for (let i = 0; i < 12; i++) { s += add(a, i); if (i % 3 === 0) s += take(a) * 100; } return s + ':' + a; });
hot('function, other receivers', i => { const t = i % 50 === 49 ? new Own() : i % 50 === 48 ? { push: x => 'o' + x, pop: () => 'oo' } : []; return add(t, 4) + ':' + take(t); });
// Each push happens once, whatever comes next leaves compiled code.
hot('once', i => { const a = []; let s = 0; for (let k = 0; k < 20; k++) { a.push(k); s += (i % 60 === 59 && k === 9 ? '7' : k) - 0; const o = i % 70 === 69 && k === 11 ? { z: 1, w: 2 } : { w: 2 }; s += o.w; } return a.length + ':' + a; });
hot('once in a method', i => { const q = new Queue(); let s = 0; for (let k = 0; k < 20; k++) { q.add(k); s += (i % 60 === 59 && k === 9 ? 2147483647 : 1); s |= 0; } return q.items.length; });
hot('popped once', i => { const a = Array.from({ length: 30 }, (_, k) => i % 60 === 59 && k === 20 ? k + 0.5 : k); let s = 0; for (let k = 0; k < 20; k++) s += a.pop() | 0; return a.length + ':' + s; });

// Young values in old arrays.
const old = []; for (let i = 0; i < 20000; i++) { old.push({ i, s: 'v' + i }); if (i % 5 === 4) old.push([old.pop().i]); }
let junk = 0; for (let i = 0; i < 60000; i++) junk += [i, { i }].length;
say('kept', old.length, old.every((o, i) => Array.isArray(o) ? o[0] === i : o.i === i && o.s === 'v' + i), junk);
const nested = Array.from({ length: 50 }, () => []); for (let i = 0; i < 20000; i++) nested[i % 50].push('n' + i, { i });
say('nested', nested.every((l, k) => l.length === 800 && l.every((x, j) => j % 2 ? x.i === (j >> 1) * 50 + k : x === 'n' + ((j >> 1) * 50 + k))));

// Elements added by index: the one past the end, holes, and what is neither.
const fill2 = (a, from, n, mk) => { for (let i = from; i < n; i++) a[i] = mk(i); return a; };
hot('fill', () => fill2([], 0, 40, i => i)); hot('fill doubles', () => fill2([], 0, 12, i => i / 2)); hot('fill objects', () => fill2([], 0, 9, i => ({ i }))); hot('fill strings', () => fill2(['a'], 1, 9, i => 's' + i));
hot('fill over', () => fill2([9, 9, 9, 9], 0, 9, i => i * 2)); hot('fill holes', () => fill2(new Array(12), 0, 12, i => i + 1)); hot('fill a few holes', () => fill2([1, , 3, , 5], 1, 8, i => 'h' + i));
hot('fill past the end', () => { const a = fill2([1, 2], 5, 8, i => i); return a.length + ':' + Object.keys(a); });
hot('at the length', () => { const a = []; for (let i = 0; i < 20; i++) a[a.length] = i; return a; }); hot('at the length, answers', () => { const a = [1]; let s = ''; for (let i = 0; i < 5; i++) s += (a[a.length] = i * 3) + ','; return s + a; });
hot('backwards', () => { const a = []; for (let i = 9; i >= 0; i--) a[i] = i; return a; });
hot('double keys', () => { const a = []; for (let i = 0; i < 9; i += 0.5) a[i] = i; return a.length + ':' + Object.keys(a).length; }); hot('whole double keys', () => { const a = []; let k = 0.5; for (let i = 0; i < 9; i++) { a[k - 0.5] = i; k += 1; } return a; });
hot('negative keys', () => { const a = []; for (let i = -2; i < 4; i++) a[i] = i; return a.length + ':' + Object.keys(a); }); hot('string keys', () => { const a = []; for (let i = 0; i < 5; i++) { a['' + i] = i; a['k' + i] = i; } return a.length + ':' + Object.keys(a); });
hot('read back', () => { const a = [], b = [7]; let s = ''; for (let i = 0; i < 9; i++) { s += a.length + '' + b[0]; a[i] = i; b[0] = a[i] + a.length; } return s; });
hot('the other array', () => { const a = [1, 2, 3], b = []; for (let i = 0; i < a.length; i++) b[i] = a[i] * 2; return b; }); hot('the same by index', () => { const a = [1]; for (let i = 0; i < a.length && i < 20; i++) a[i + 1] = a[i] + 1; return a; });
const put = (a, i, v) => { a[i] = v; return a.length; };
hot('put', i => { const t = i % 50; const a = t === 49 ? new Uint8Array(3) : t === 48 ? { length: 1 } : t === 47 ? 'abc'.split('') : [5]; let s = ''; for (let k = 0; k < 4; k++) try { s += put(a, k, k + 0.25) + ','; } catch (e) { s += e.constructor.name; } return s + Array.from(a); });
const set3 = a => { for (let k = 1; k < 4; k++) a[k] = 'v' + k; };
for (const k in kinds) if (k !== 'typed') { each('index ' + k, kinds[k], a => { for (let j = 1; j < 4; j++) a[j] = 'w' + j; }); each('one site index ' + k, kinds[k], set3); }
hot('subclass by index', () => { const a = new Plain(); for (let i = 0; i < 9; i++) a[i] = i; return a.length + a.constructor.name + a; });
Object.defineProperty(Array.prototype, 3, { configurable: true, get() { return 'g3'; }, set(v) { this.got = v; } }); hot('setter under an index', () => { const a = []; for (let i = 0; i < 5; i++) a[i] = i; return [a.length, a.got, a[3], Object.keys(a).length]; }); delete Array.prototype[3]; hot('no setter again', () => { const a = []; for (let i = 0; i < 5; i++) a[i] = i; return a; });
const olds = []; for (let i = 0; i < 20000; i++) olds[i] = { i }; const holes = new Array(20000); for (let i = 0; i < 20000; i++) holes[i] = 'h' + i; for (let i = 0; i < 40000; i++) junk += [{ i }].length;
say('kept by index', olds.length, olds.every((o, i) => o.i === i), holes.every((o, i) => o === 'h' + i), junk);

// The built-in ones changed, and changed back.
const real = [Array.prototype.push, Array.prototype.pop];
const use = () => { const a = [1, 2]; const q = new Queue(); q.items = a; return [a.push(3), a.pop(), q.put(4), q.take(), a.length].join(); };
hot('built in', use);
Array.prototype.push = function (x) { return 'P' + real[0].call(this, x); }; hot('push replaced', use); Array.prototype.push = real[0]; hot('push back', use);
Array.prototype.pop = function () { return 'Q' + real[1].call(this); }; hot('pop replaced', use); Array.prototype.pop = real[1]; hot('pop back', use);
Object.defineProperty(Array.prototype, 2, { configurable: true, get() { return 'g'; }, set(v) { this.caught = v; } }); hot('setter on the prototype', () => { const a = [1, 2]; const r = a.push(3); return [r, a.length, a.caught, a[2], a.pop()]; }); delete Array.prototype[2];
hot('mid loop', i => { const a = []; let s = ''; for (let k = 0; k < 9; k++) { if (i === 390 && k === 5) Array.prototype.push = function (x) { s += 'r'; return real[0].call(this, x + 100); }; a.push(k); } Array.prototype.push = real[0]; return s + a; });
delete Array.prototype.pop; hot('pop deleted', () => [1].pop()); Object.defineProperty(Array.prototype, 'pop', { value: real[1], writable: true, configurable: true }); hot('pop defined', () => [1, 2].pop());
console.log(out.join('\n'));
