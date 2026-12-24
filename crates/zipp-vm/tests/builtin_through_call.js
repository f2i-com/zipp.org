'use strict';
const out = []; const show = v => typeof v === 'string' ? v : v instanceof Set || v instanceof Map ? '{' + [...v].map(show).join() + '}' : JSON.stringify(v) ?? String(v);
const log = (n, v) => out.push(n + ': ' + show(v)); const hot = (n, f, reps = 3000) => { let r; for (let i = 0; i < reps; i++) r = f(i); log(n, r); };
const tried = f => { try { return f(); } catch (e) { return e.name; } };
const { toString, hasOwnProperty: own } = Object.prototype; const { add, has } = Set.prototype; const { get, set, has: mhas } = Map.prototype; const { push } = Array.prototype;
class Tag { get [Symbol.toStringTag]() { return 'Mine'; } } class Plain {} class Sub extends Plain {} class Arr extends Array {} class Err extends Error {} class SetTag extends Set {} function* gen() {} async function asy() {}
const kinds = { undef: undefined, nul: null, num: 1, dbl: 1.5, nan: NaN, bool: true, str: 'a', empty: '', rope: 'a'.repeat(20) + 'b'.repeat(20), sym: Symbol('x'), big: 1n, huge: 1n << 80n, obj: {}, full: { a: 1 }, nullp: Object.create(null), arr: [], sub: new Arr(), args: (function () { return arguments; })(1), fn: () => 1, func: function () {}, cls: Plain, method: { m() {} }.m, gen, asy, itr: gen(), native: Math.max, bound: (() => 1).bind(null), date: new Date(0), re: /a/, err: new Error('x'), suberr: new Err('x'), map: new Map(), set: new Set(), setsub: new SetTag(), wm: new WeakMap(), prom: Promise.resolve(1), ta: new Uint8Array(1), ab: new ArrayBuffer(1), dv: new DataView(new ArrayBuffer(1)), json: JSON, math: Math, refl: Reflect, tag: new Tag(), plain: new Plain(), subp: new Sub(), box: Object(1), boxs: Object('a'), boxb: Object(false), proxy: new Proxy({}, {}), parr: new Proxy([], {}), pfn: new Proxy(function () {}, {}), own: { [Symbol.toStringTag]: 'Own' }, notstr: { [Symbol.toStringTag]: 5 }, up: Object.create({ [Symbol.toStringTag]: 'Up' }), op: Object.prototype, ap: Array.prototype, fp: Function.prototype, sp: String.prototype, np: Number.prototype, bp: Boolean.prototype, dp: Date.prototype, rp: RegExp.prototype, pp: Plain.prototype, arrup: Object.setPrototypeOf([], { [Symbol.toStringTag]: 'ArrUp' }), fnown: Object.assign(() => 1, { [Symbol.toStringTag]: 'FnOwn' }), arrown: Object.assign([1], { [Symbol.toStringTag]: 'ArrOwn' }), plainfn: Object.assign(() => 1, { x: 1 }) };
for (const k in kinds) hot('tag ' + k, () => toString.call(kinds[k]));
hot('no this', () => [toString.call(), (0, toString)()]); hot('a mix', i => toString.call([1, 'a', {}, [], null][i % 5]));
hot('compare', i => ['[object Array]', '[object Object]'].map(t => [[], {}].filter(v => toString.call(v) === t).length)); hot('sliced', () => toString.call([]).slice(8, -1).toLowerCase()); hot('joined', () => { let s = toString.call({}); s += '!'; return s + toString.call({}); });
// The property appears and goes, at a warm site.
const t = v => toString.call(v); const o = {}, a = [], p = new Plain(), f = () => 1;
hot('before', () => [t(o), t(a), t(p), t(f), t(1), t('s')]);
for (const [n, h] of [['Object', Object.prototype], ['Array', Array.prototype], ['Plain', Plain.prototype], ['Function', Function.prototype], ['Number', Number.prototype], ['String', String.prototype]]) {
  Object.defineProperty(h, Symbol.toStringTag, { value: 'on ' + n, configurable: true }); hot('on ' + n, () => [t(o), t(a), t(p), t(f), t(1), t('s')], 300);
  Object.defineProperty(h, Symbol.toStringTag, { get() { return 'got ' + typeof this.valueOf(); }, configurable: true }); hot('getter on ' + n, () => [t(o), t(a), t(p), t(f), t(1), t('s')], 300);
  delete h[Symbol.toStringTag]; hot('off ' + n, () => [t(o), t(a), t(p), t(f), t(1), t('s')], 300);
}
o[Symbol.toStringTag] = 'mine'; hot('own', () => t(o)); delete o[Symbol.toStringTag]; hot('own gone', () => t(o)); hot('stringifies', () => [String({}), `${{ a: 1 }}`, {} + '', [{}].join()]);
// Collections.
const K = ['a', 'b', -0, 0, NaN, 1, '1', null, undefined, 'x' + 'y'];
hot('add', () => { const s = new Set(); for (const k of K) add.call(s, k); return [[...s].length, add.call(s, 'a') === s, Object.is([...s][2], 0), has.call(s, NaN), has.call(s, -0), has.call(s, 'z')]; });
hot('add to subclass', () => { const s = new SetTag(); for (const k of K) add.call(s, k); return [s.size, has.call(s, 'xy')]; });
hot('map', () => { const m = new Map(); for (const k of K) set.call(m, k, k); return [m.size, set.call(m, 1, 2) === m, get.call(m, 1), get.call(m, 'none') === undefined, mhas.call(m, NaN), mhas.call(m, 'none'), Object.is([...m.keys()][2], 0), get.call(m, 'x' + 'y')]; });
hot('fewer arguments', () => [add.call(new Set()).size, has.call(new Set([undefined])), set.call(new Map(), 1).get(1) === undefined, get.call(new Map([[undefined, 4]])), mhas.call(new Map())]);
hot('more arguments', () => [add.call(new Set(), 1, 2, 3).size, push.call([], 1, 2, 3), has.call(new Set([1]), 1, 2, 3), own.call({ a: 1 }, 'a', 'b')]);
hot('wrong receivers', () => [() => add.call(new Map(), 1), () => has.call([], 1), () => get.call(new Set(), 1), () => set.call({}, 1), () => add.call(null, 1), () => add.call(), () => get.call(new WeakMap(), {}), () => own.call(null, 'a'), () => push.call(Object.freeze([]), 1)].map(tried));
hot('own', () => [own.call({ a: 1 }, 'a'), own.call({ a: 1 }, 'b'), own.call([1], 0), own.call([1], 'length'), own.call('abc', 1), own.call('abc', 'length'), own.call({ 1: 1 }, 1), own.call({ [Symbol.iterator]: 1 }, Symbol.iterator), own.call(new Plain(), 'constructor'), own.call(Plain, 'prototype'), own.call({ null: 1 }, null), own.call(1, 'x')]);
hot('push', () => { const x = [1]; const n = push.call(x, 2); push.call(x); push.call(x, 3, 4); const l = { length: 1 }; push.call(l, 'v'); return [n, x, l]; });
hot('push objects', i => { const x = []; push.call(x, { i: i & 1 }); return x; }); const keep = []; for (let i = 0; i < 20000; i++) { push.call(keep, { i }); if (keep.length > 500) keep.length = 0; } log('kept', keep.slice(0, 3));
const live = new Set(); for (let i = 0; i < 20000; i++) { add.call(live, { i }); if (live.size > 300) live.clear(); } log('live', [...live].slice(0, 2)); const lm = new Map(); for (let i = 0; i < 20000; i++) { set.call(lm, i % 50, { i }); } log('live map', [...lm].slice(0, 2));
// `call` replaced.
const call = Function.prototype.call; let n = 0; const g = s => add.call(s, 1).size; hot('call before', () => g(new Set())); Function.prototype.call = function (...x) { n++; return Reflect.apply(this, x[0], x.slice(1)); }; hot('call counted', () => g(new Set()), 50); Function.prototype.call = call; hot('call after', () => g(new Set())); log('counted', n);
add.call = () => ({ size: 'own call' }); hot('own call', () => g(new Set())); delete add.call; hot('own call gone', () => g(new Set()));
hot('Reflect', () => [Reflect.apply(toString, [], []), Reflect.apply(has, new Set([1]), [1]), toString.apply({}), add.apply(new Set(), [1]).size, toString.bind([])()]);
console.log(out.join('\n'));
