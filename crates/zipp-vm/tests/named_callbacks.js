// Array methods given a function by its name, called until compiled, then with
// elements, arrays and functions of other kinds.
const show = v => { try { return JSON.stringify(v, (k, x) => x === undefined ? 'undefined' : typeof x === 'function' ? 'fn' : Object.is(x, -0) ? '-0' : x !== x ? 'NaN' : x); } catch (e) { return e.name; } };
const attempt = f => { try { return show(f()); } catch (e) { return e.name + ': ' + (e.tag || ''); } };
let log = [], hits = 0;

function isNode(v) { return typeof v === 'object' && v !== null && v.type === 1; }
function rank(t) { switch (t.kind) { case 'tag': return 30; case 'any': return 50; case 'list': hits++; return Math.min(...t.data.map(rank)); default: return -1; } }
function add(a, b) { return a + b; }
function second(v, i) { return i; }
function whole(v, i, a) { return a.length + i; }
function self() { return this === undefined ? 'u' : typeof this; }
function strictSelf() { 'use strict'; return this === undefined ? 'u' : typeof this; }
function counting(v) { hits++; return v; }
function picky(v) { if (v > 90) { const e = new Error('no'); e.tag = 'picky' + v; throw e; } return v * 2; }
function rare(v) { if (v === 13) { hits++; log.push('rare'); return [13].concat(hits); } return v + 1; }
function setting(v) { if (v.k === 5) { v.seen = (v.seen || 0) + 1; return v.seen; } return v.k; }
function deep(t) { return t.k === 'x' || (Array.isArray(t.d) && t.d.some(deep)); }
const arrow = v => v > 2;
var swapped = arrow;
let later = function (v) { return v * 10; };
class K { static twice(v) { return v * 2; } }

const T = {
  filter: a => a.filter(isNode).length, find: a => show(a.find(isNode)), some: a => a.some(isNode), every: a => a.every(isNode),
  at: a => a.findIndex(isNode), ranks: a => a.map(rank), sum: a => a.reduce(add), seeded: a => a.reduce(add, 'z'),
  second: a => a.map(second), whole: a => a.map(whole), self: a => a.map(self), strict: a => a.map(strictSelf), mine: a => a.map(self, 'me'),
  counted: a => a.map(counting), picky: a => a.map(picky), rare: a => a.map(rare), setting: a => a.map(setting), deep: a => a.some(deep),
  arrow: a => a.filter(arrow), swapped: a => a.filter(swapped), later: a => a.map(later), klass: a => a.map(K), twice: a => a.map(K.twice),
  twoPasses: a => a.filter(arrow).map(picky), none: a => a.map(undefinedName),
};
const nodes = () => [{ type: 1, kind: 'tag' }, { type: 2, kind: 'any' }, { type: 1, kind: 'zz' }];
const nums = () => [1, 2, 3, 4];
const warm = { filter: nodes, find: nodes, some: nodes, every: nodes, at: nodes, ranks: nodes, setting: () => [{ k: 1 }, { k: 2 }], deep: () => [{ k: 'a', d: 1 }, { k: 'x', d: 2 }] };
const line = (n, name, a) => { hits = 0; log = []; const r = attempt(() => T[name](a)); console.log(n, name, r, hits, log.join()); };

function heat() { for (const name in T) { const m = warm[name] || nums; for (let i = 0; i < 700; i++) try { T[name](m()); } catch (e) {} } }
function round(n) {
  for (const name in T) {
    line(n, name, (warm[name] || nums)());
    line(n, name, []); line(n, name, [undefined]); line(n, name, [, 3]); line(n, name, [1.5, 'q', null]);
    line(n, name, [95, 1]); line(n, name, [1, 13, 95]); line(n, name, [12, 13, 14]);
    line(n, name, [{ kind: 'tag' }, { kind: 'list', data: [{ kind: 'any' }, { kind: 'tag' }] }, { kind: 'list', data: [] }]);
    line(n, name, [{ k: 4 }, { k: 5 }, { k: 5, seen: 7 }]); line(n, name, [{ k: 1, d: [{ k: 'x' }] }]);
    line(n, name, Array.from({ length: 70 }, (_, i) => i % 9)); line(n, name, new Uint8Array([1, 2, 3])); line(n, name, { length: 1, 0: 1 });
  }
}
heat(); round('first');
swapped = v => v < 3; later = v => [v]; heat(); round('changed');
swapped = null; later = Math.sqrt; round('odd');
later = async v => v; line('async', 'later', nums()); later = function* (v) { yield v; }; line('generator', 'later', nums());
later = K.twice; line('static', 'later', nums()); later = (0).toFixed; line('native', 'later', nums()); later = rare.bind(null, 1); line('bound', 'later', nums());
class Sub extends Array {} line('subclass', 'arrow', Sub.of(1, 5)); console.log(T.arrow(Sub.of(1, 5)) instanceof Sub);
const old = Array.prototype.filter; Array.prototype.filter = function (f) { return ['mine', f === arrow]; }; line('replaced', 'arrow', nums()); Array.prototype.filter = old; line('restored', 'arrow', nums());
