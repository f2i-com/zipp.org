// Callbacks of array methods, run in the function that calls them.
const out = [];
const text = x => typeof x === 'string' ? x : x === undefined ? 'undefined' : Object.is(x, -0) ? '-0' : JSON.stringify(x);
const show = (...v) => { let line = ''; for (const x of v) line += (line && ' ') + text(x); out.push(line); };
const heat = (f, ...args) => { let r; for (let i = 0; i < 3000; i++) r = f(...args); return r; };

function maps(a, k) { return a.map(x => x * k + 1); }
function withIndex(a) { return a.map((x, i) => x + i); }
function withArray(a) { return a.map((x, i, all) => all.length - i); }
function objects(a) { return a.map(x => ({ id: x, twice: x * 2 })); }
function keeps(a, k) { return a.filter(x => x > k); }
function evens(a) { return a.filter(x => x % 2 === 0); }
function sums(a) { return a.reduce((s, x) => s + x, 0); }
function joins(a) { return a.reduce((s, x) => s + '/' + x); }
function some(a, k) { return a.some(x => x === k); }
function every(a, k) { return a.every(x => x < k); }
function find(a, k) { return a.find(x => x.id === k); }
function index(a, k) { return a.findIndex(x => x === k); }
function branchy(a) { return a.map(x => { if (x < 0) return 'neg'; if (x === 0) return null; return x > 10 ? 'big' : x; }); }
function chain(a) { return a.map(x => x + 1).filter(x => x & 1).reduce((s, x) => s + x, 0); }
function nested(a) { return a.map(r => r.map(x => x * 2)); }
function truthy(a) { return a.filter(x => x); }
function plain(a) { return a.map(function (x) { return x + 1; }); }
function either(a, w) { return a.map(w ? x => x + 1 : x => x - 1); }
function thisArg(a, t) { return a.map(function (x) { return x + this.k; }, t); }

const all = [
  [maps, [1, 2, 3], 4], [withIndex, [5, 6, 7]], [withArray, [1, 2, 3, 4]], [objects, [1, 2]],
  [keeps, [1, 5, 9, 2], 3], [evens, [1, 2, 3, 4]], [sums, [1, 2, 3.5]], [joins, ['a', 'b', 'c']],
  [some, [1, 2, 3], 2], [some, [1, 2, 3], 9], [every, [1, 2, 3], 4], [every, [1, 2, 3], 2],
  [find, [{ id: 1 }, { id: 2 }], 2], [find, [{ id: 1 }], 7], [index, [4, 5, 6], 6], [index, [4], 6],
  [branchy, [-1, 0, 5, 50]], [chain, [1, 2, 3, 4, 5]], [nested, [[1, 2], [3]]],
  [truthy, [0, 1, '', 'x', null, undefined, NaN, -0, 2]], [plain, [1, 2]], [either, [1, 2], true], [thisArg, [1, 2], { k: 5 }],
];
for (const [f, ...args] of all) show(f.name, heat(f, ...args));

// The same calls with what the loop has not seen.
class Mine extends Array {}
const holes = [1, , 3];
const long = Array.from({ length: 200 }, (_, i) => i), at64 = long.slice(0, 64), at65 = long.slice(0, 65);
const grown = [1, 2, 3]; grown.extra = 1;
const named = [1, 2]; named.map = () => 'own map'; named.filter = () => 'own filter'; named.reduce = () => 'own reduce'; named.some = () => 'own some';
const odd = [[], [7], holes, [1.5, -0], ['a', 'b'], [1n, 2n].map(String), [{}, []], [undefined, null], [NaN], [2 ** 31 - 1, 2 ** 31], at64, at65, long, grown, named, Mine.from([4, 5]), { map: () => 'object', filter: () => 'object', reduce: () => 'object', some: () => 'object' }];
for (const a of odd) {
  for (const f of [maps, withIndex, withArray, keeps, evens, sums, joins, truthy, branchy, some]) {
    let r;
    try { r = f(a, 2); } catch (e) { r = e.name; }
    show(f.name, r, r instanceof Mine, Array.isArray(r) ? r.length + ' ' + (1 in r) : '');
  }
}
for (const f of [maps, sums, some, keeps]) for (const a of [null, undefined, 5, 'str']) { try { show(f(a, 1)); } catch (e) { show(e.name); } }
show(either([1, 2], false), either([1, 2], true));

// An effect of an element's own, and a throw half way: once each, in order.
const log = [];
const loud = n => ({ valueOf() { log.push(n); return n; } });
show(maps([loud(1), 2, loud(3)], 2), log.splice(0));
show(sums([loud(1), loud(2)]), log.splice(0));
const bad = { valueOf() { log.push('bad'); throw new Error('stop'); } };
try { maps([loud(1), bad, loud(3)], 2); } catch (e) { show(e.message, log.splice(0)); }
const getter = [{ id: 1 }, { get id() { log.push('get'); return 5; } }, { id: 3 }];
show(find(getter, 3) === getter[2], log.splice(0));
show(find([{ id: 1 }, null], 1), (() => { try { return find([{ id: 4 }, null], 1); } catch (e) { return e.name; } })());
// What an element's own code does to the Array while it is walked.
const shrinks = [1, { valueOf() { shrinks.length = 2; return 10; } }, 3, 4];
show(maps(shrinks, 1), shrinks.length);
const grows = [1, { valueOf() { grows.push(9); return 10; } }, 3];
show(sums(grows), grows.length);

// Results are arrays of their own.
const first = heat(maps, [1, 2, 3], 1), second = maps([1, 2, 3], 1);
first.push(9); first[0] = 'x';
show(first, second, first !== second);
const kept = [];
for (let i = 0; i < 5000; i++) { const r = objects([i, i + 1]); if (i % 1000 === 0) kept.push(r); }
show(kept);

// Methods replaced afterwards.
const proto = Array.prototype, was = { map: proto.map, filter: proto.filter, some: proto.some };
proto.map = function () { return 'patched'; };
show(maps([1], 1), keeps([5], 1));
proto.map = was.map;
show(maps([1], 1));
Object.defineProperty(proto, 2, { value: 'inherited', configurable: true });
show(maps([1, 2], 1), withIndex([1, 2, , 4]));
delete proto[2];
Object.defineProperty(Array, Symbol.species, { value: Mine, configurable: true });
show(maps([1, 2], 1) instanceof Mine, keeps([1, 2], 1) instanceof Mine);
console.log(out.join('\n'));
