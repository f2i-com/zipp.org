//! The callback methods of arrays as compiled code calls them: `some`,
//! `every`, `find`, `findIndex`, `map`, `filter`, `forEach` on the short
//! arrays a DOM library and a selector engine pass (a class list of zero to
//! three names, a rule's tokens).
//!
//! A compiled call of one of them on a plain Array goes straight to the
//! method's driver (`Vm::array_cb_lane`, then `Vm::array_scan` or
//! `Vm::array_each`) where it went through `Vm::array_method`'s routing by
//! name; and a search with nothing left to ask its predicate about (an
//! empty array, or one the kernel finished) answers before a window is
//! opened for the predicate.
//!
//! What can go wrong is an array the lane takes that the routing would have
//! sent elsewhere, or an answer for an empty array that skips a step that
//! can be observed. Asked here: class lists and token lists in the loops
//! the libraries run; what the callback is given and the `this` it sees,
//! sloppy and strict; a callback that cannot be called (a TypeError, for an
//! empty array too); the answers when nothing ends the search, and that an
//! empty array calls nothing; arrays with holes, with an index on the
//! prototype, with named properties, with a getter for an element, frozen,
//! sealed and non-extensible ones, a length longer than the elements, an
//! element far past the end and a length of five million; numbers with
//! gaps; subclasses with and without methods of their own, a replaced
//! prototype, an own property of the method's name; species constructors;
//! the methods borrowed for array-likes, strings and `arguments`; the
//! prototype's methods replaced and restored; an array that grows, shrinks,
//! is rewritten, punched or emptied by its callback; a callback that
//! throws; what each method answers with; bound functions, built-ins,
//! a Proxy, a class, async and generator functions as callbacks; a
//! thousand numbers and a run that stops being numbers; calls inside
//! calls; and results kept while thousands more are made.
//!
//! The expected lines are Node 24's. With `some` of nothing answering true,
//! eight lines differ; with the lane taking an array that has a side table,
//! the `getter` line does; with it taking an array whose length is not its
//! element count, the `distant` line does. The drivers read each element
//! where it is and treat an absent one themselves, so the lane's question
//! about holes changes no line: it is there because the routing asks it.
const PROGRAM: &str = r##"
// The callback methods of arrays: some, every, find, findIndex, map, filter, forEach. One line per check; compared with Node.
function log(s) { console.log(s); }
function show(v) {
  if (typeof v === 'symbol') return v.toString();
  if (Array.isArray(v)) { var parts = []; for (var i = 0; i < v.length; i++) parts.push(i in v ? show(v[i]) : '<hole>'); return '[' + parts.join(',') + ']'; }
  if (typeof v === 'string') return JSON.stringify(v);
  if (typeof v === 'number' && v === 0 && 1 / v < 0) return '-0';
  if (typeof v === 'function') return 'fn:' + v.name;
  if (v && typeof v === 'object') return '{' + Object.keys(v).map(function (k) { return k + ':' + show(v[k]); }).join(',') + '}';
  return String(v);
}
function attempt(f) { try { return show(f()); } catch (e) { return 'throws ' + (e && e.constructor ? e.constructor.name : typeof e); } }
// N: the loops a library runs; H and Q: the checks that call seven methods a round, which a collection at every
// safe point makes slow.
var N = 600, H = 300, Q = 150;

// 1. the shapes the DOM and selector code calls: class lists of zero to three names, token lists of zero to three
var HIDDEN = new Set(['hidden', 'sr-only']);
var RE = /^hide-/;
var lists = [[], ['exp'], ['note-link', 'wide'], ['a', 'hidden', 'c'], [], ['hide-me'], ['hidden']];
function hasHidden(c) {
  if (!c.some(function (x) { return HIDDEN.has(x); })) return c.some(function (x) { return RE.test(x); });
  return !c.some(function (x) { return x === 'c'; });
}
var n1 = 0; for (var i = 0; i < N; i++) if (hasHidden(lists[i % 7])) n1++;
log('class lists ' + n1 + ' ' + lists.map(hasHidden).join());
var toks = [[{ type: 'tag', q: 3 }, { type: 'attribute', q: 1 }], [{ type: 'tag', q: 2 }], [{ type: 'attribute', q: 5 }, { type: 'tag', q: 3 }, { type: 'pseudo', q: 0 }], []];
function getQuality(t) { return t.q; }
function isTag(t) { return t.type === 'tag'; }
function rate(i) {
  var a = toks[i % 4];
  var found = a.find(isTag);
  return toks[i % 4].map(getQuality).join('/') + ':' + a.some(isTag) + ':' + a.every(isTag) + ':' + a.findIndex(isTag) + ':' + (found ? found.q : 'none') + ':' + toks[i % 4].filter(isTag).length;
}
var s1 = '', l1 = 0; for (var i = 0; i < N; i++) { var r1 = rate(i); l1 += r1.length; if (i >= N - 4) s1 += r1 + ' '; }
log('token lists ' + l1 + ' ' + s1);
function sums(i) { var t = 0; toks[i % 4].forEach(function (x, j) { t += x.q * (j + 1); }); lists[i % 7].forEach(function (x) { t += x.length; }); return t; }
var t1 = 0; for (var i = 0; i < N; i++) t1 += sums(i);
log('forEach sums ' + t1);

// 2. what the callback is given, and the `this` it sees
function given(a) { var out = []; a.forEach(function (v, i, arr) { out.push(v + ':' + i + ':' + (arr === a) + ':' + arguments.length); }); return out.join(); }
function givenAll(a) {
  var out = [];
  a.some(function (v, i, arr) { out.push('s' + v + i + (arr === a) + arguments.length); return false; });
  a.every(function (v, i, arr) { out.push('e' + v + i + (arr === a) + arguments.length); return true; });
  a.find(function (v, i, arr) { out.push('f' + v + i + (arr === a) + arguments.length); return false; });
  a.findIndex(function (v, i, arr) { out.push('x' + v + i + (arr === a) + arguments.length); return false; });
  a.map(function (v, i, arr) { out.push('m' + v + i + (arr === a) + arguments.length); return v; });
  a.filter(function (v, i, arr) { out.push('l' + v + i + (arr === a) + arguments.length); return true; });
  return out.join(' ');
}
var last = ''; for (var i = 0; i < H; i++) last = given(['p', 'q']) + ' | ' + givenAll(['z']);
log('given ' + last);
var holder = { tag: 'holder' };
function thisSloppy(a, t) { var seen = []; a.some(function () { seen.push(typeof this + (this === globalThis ? 'G' : '') + (this === t ? 'T' : '') + (this instanceof Number ? 'N' : '')); return false; }, t); return seen.join(); }
function thisStrict(a, t) { 'use strict'; var seen = []; a.every(function () { seen.push(this === t ? 'T' : String(this)); return true; }, t); return seen.join(); }
function thisEach(a, t) { 'use strict'; var seen = []; a.map(function () { seen.push(this === t ? 'T' : String(this)); return 0; }, t); a.filter(function () { seen.push(this === t ? 'T' : String(this)); return 0; }, t); a.forEach(function () { seen.push(this === t ? 'T' : String(this)); }, t); a.find(function () { seen.push(this === t ? 'T' : String(this)); }, t); a.findIndex(function () { seen.push(this === t ? 'T' : String(this)); }, t); return seen.join(''); }
var lexical = { run: function (a) { var self = this; return a.map(() => this === self).join(); } };
for (var i = 0; i < H; i++) last = thisSloppy([1], holder) + ' ' + thisSloppy([1], undefined) + ' ' + thisSloppy([1], 5) + ' ' + thisStrict([1, 2], holder) + ' ' + thisStrict([1], undefined) + ' ' + thisStrict([1], 5) + ' ' + thisEach([1], holder) + ' ' + thisEach([1], null) + ' ' + lexical.run([1, 2]);
log('this ' + last);

// 3. a callback that cannot be called: a TypeError, for an empty array too
var bads = [undefined, null, 1, 'f', {}, [], Symbol('s'), /re/];
function refuse(a, f) {
  var out = '';
  try { a.some(f); out += '-'; } catch (e) { out += e instanceof TypeError ? 's' : '?'; }
  try { a.every(f); out += '-'; } catch (e) { out += e instanceof TypeError ? 'e' : '?'; }
  try { a.find(f); out += '-'; } catch (e) { out += e instanceof TypeError ? 'f' : '?'; }
  try { a.findIndex(f); out += '-'; } catch (e) { out += e instanceof TypeError ? 'x' : '?'; }
  try { a.map(f); out += '-'; } catch (e) { out += e instanceof TypeError ? 'm' : '?'; }
  try { a.filter(f); out += '-'; } catch (e) { out += e instanceof TypeError ? 'l' : '?'; }
  try { a.forEach(f); out += '-'; } catch (e) { out += e instanceof TypeError ? 'o' : '?'; }
  return out;
}
var r3 = ''; for (var i = 0; i < N; i++) { var one = refuse(i & 1 ? [] : [1, 2], bads[i % 8]); if (i >= N - 16) r3 += one + ' '; }
log('not callable ' + r3 + refuse([], isTag) + ' ' + attempt(function () { return [].some(); }) + ' ' + attempt(function () { return [1].map(); }));

// 4. empty arrays and the answers when nothing ends the search
function empties(a) { return show([a.some(isTag), a.every(isTag), a.find(isTag), a.findIndex(isTag), a.map(getQuality), a.filter(isTag), a.forEach(isTag)]); }
for (var i = 0; i < H; i++) last = empties([]) + ' ' + empties([{ type: 'x', q: 1 }]) + ' ' + empties([{ type: 'tag', q: 7 }]);
log('answers ' + last);
var calls4 = 0; function counted() { calls4++; return true; }
for (var i = 0; i < N; i++) { [].some(counted); [].every(counted); [].find(counted); [].findIndex(counted); [].map(counted); [].filter(counted); [].forEach(counted); }
log('empty calls ' + calls4);

// 5. receivers that are not plain arrays
function all(a, tagOf) {
  var seen = [];
  var out = [];
  out.push(a.some(function (v, i) { seen.push('s' + i + tagOf(v)); return false; }));
  out.push(a.every(function (v, i) { seen.push('e' + i + tagOf(v)); return true; }));
  out.push(a.find(function (v, i) { seen.push('f' + i + tagOf(v)); return false; }));
  out.push(a.findIndex(function (v, i) { seen.push('x' + i + tagOf(v)); return false; }));
  out.push(show(a.map(function (v, i) { seen.push('m' + i + tagOf(v)); return tagOf(v); })));
  out.push(show(a.filter(function (v, i) { seen.push('l' + i + tagOf(v)); return true; })));
  a.forEach(function (v, i) { seen.push('o' + i + tagOf(v)); });
  return out.join(' ') + ' <' + seen.join('') + '>';
}
function tagOf(v) { return v === undefined ? 'U' : String(v); }
var holes = [1, , 3];
for (var i = 0; i < H; i++) last = all(holes, tagOf);
log('holes ' + last);
Array.prototype[1] = 'P';
for (var i = 0; i < H; i++) last = all(holes, tagOf);
log('holes over a prototype index ' + last);
delete Array.prototype[1];
for (var i = 0; i < H; i++) last = all(holes, tagOf);
log('holes again ' + last);
var named = [1, 2]; named.extra = 'x'; named['-1'] = 'neg';
for (var i = 0; i < H; i++) last = all(named, tagOf);
log('named ' + last);
var gets = 0, getter = [1, 2, 3]; Object.defineProperty(getter, 1, { get: function () { gets++; return 'G'; }, enumerable: true, configurable: true });
for (var i = 0; i < Q; i++) last = all(getter, tagOf);
log('getter ' + last + ' ' + gets);
var frozen = Object.freeze([4, 5]); var sealed = Object.seal([6]); var fixed = Object.preventExtensions([7, 8]);
for (var i = 0; i < H; i++) last = all(frozen, tagOf) + ' | ' + all(sealed, tagOf) + ' | ' + all(fixed, tagOf);
log('frozen ' + last);
var longer = [1, 2]; longer.length = 5;
var sparse = []; sparse[40] = 'far'; sparse[2] = 'near';
for (var i = 0; i < Q; i++) last = all(longer, tagOf) + ' | ' + sparse.some(function (v) { return v === 'far'; }) + sparse.findIndex(function (v) { return v === 'far'; }) + sparse.filter(function () { return true; }).length + sparse.map(function (v) { return v; }).length;
log('longer ' + last);
var far = ['a', 'b']; far[3000] = 'far';
var huge = ['a', 'b', 'c']; huge.length = 5000000;
function distant() {
  var n = 0; far.forEach(function () { n++; });
  return [far.some(function (v) { return v === 'far'; }), far.every(function (v) { return v !== 'far'; }), far.findIndex(function (v) { return v === 'far'; }), far.findIndex(function (v) { return v === undefined; }), far.filter(function () { return true; }).length, far.map(function (v) { return v; }).length, n,
    huge.findIndex(function (v) { return v === undefined; }), huge.some(function (v) { return v === 'c'; }), huge.find(function (v, i) { return i === 4; }), huge.every(function (v) { return v !== 'b'; }), huge.findIndex(function (v, i) { return i === 7; })].join();
}
for (var i = 0; i < 40; i++) last = distant();
log('distant ' + last);
var gaps = [1, 2, , 4, , 6];
function gapped(a) { var limit = 3; return show(a.map(function (x) { return x * 2; })) + show(a.filter(function (x) { return x > limit; })) + a.some(function (x) { return x === undefined; }) + a.every(function (x) { return x > 0; }) + a.find(function (x) { return x === undefined; }) + a.findIndex(function (x) { return x === undefined; }) + a.findIndex(function (x) { return x === 6; }); }
for (var i = 0; i < H; i++) last = gapped(gaps);
log('gaps in numbers ' + last);
class Own extends Array { some() { return 'own some'; } map() { return 'own map'; } find() { return 'own find'; } }
class Plain extends Array {}
var own = Own.from([1, 2]), plain = Plain.from([1, 2, 3]);
function sub(a) { var m = a.map(function (v) { return v * 2; }), f = a.filter(function (v) { return v > 1; }); return show([a.some(isTag), a.find(isTag), a.every(function (v) { return v > 0; }), a.findIndex(function (v) { return v === 2; })]) + ' ' + (typeof m === 'string' ? m : m.constructor.name + show(Array.from(m))) + ' ' + f.constructor.name + show(Array.from(f)); }
for (var i = 0; i < H; i++) last = sub(own) + ' | ' + sub(plain);
log('subclass ' + last);
var reproto = [1, 2]; Object.setPrototypeOf(reproto, { some: function () { return 'proto some'; }, forEach: function () { return 'proto forEach'; }, __proto__: Array.prototype });
var shadow = [1, 2]; shadow.some = function () { return 'own property'; }; shadow.map = 5;
function other(a) { return show(a.some(isTag)) + ' ' + show(a.forEach(isTag)) + ' ' + attempt(function () { return a.map(function (v) { return v; }); }) + ' ' + show(a.every(function (v) { return v > 0; })); }
for (var i = 0; i < H; i++) last = other(reproto) + ' | ' + other(shadow) + ' | ' + other([1, 2]);
log('other receivers ' + last);
var species = [1, 2, 3]; species.constructor = { [Symbol.species]: function (n) { this.made = n; } };
var noSpecies = [1, 2]; noSpecies.constructor = undefined;
var badSpecies = [1]; badSpecies.constructor = 7;
function spec(a) { return attempt(function () { var m = a.map(function (v) { return v + 1; }); return [Array.isArray(m), m.made, m[0], m[2]]; }) + ' ' + attempt(function () { var f = a.filter(function (v) { return v > 1; }); return [Array.isArray(f), f.made, f[0]]; }) + ' ' + show(a.some(function (v) { return v === 2; })); }
for (var i = 0; i < Q; i++) last = spec(species) + ' | ' + spec(noSpecies) + ' | ' + spec(badSpecies);
log('species ' + last);
var like = { length: 3, 0: 'a', 2: 'c' };
function borrowed() {
  var A = Array.prototype, out = [];
  out.push(A.some.call(like, function (v) { return v === 'c'; }), A.every.call(like, function (v) { return v !== undefined; }), A.find.call(like, function (v) { return v === undefined; }), A.findIndex.call(like, function (v) { return v === 'c'; }));
  out.push(show(A.map.call('ab', function (v) { return v + v; })), show(A.filter.call(like, function () { return true; })));
  (function () { out.push(show(A.map.call(arguments, function (v) { return v * 2; }))); })(1, 2);
  return out.join(' ');
}
for (var i = 0; i < Q; i++) last = borrowed();
log('borrowed ' + last);
var realSome = Array.prototype.some, realMap = Array.prototype.map;
function patched(a) { return show(a.some(isTag)) + show(a.map(getQuality)) + show(lists[1].some(function (x) { return x === 'exp'; })); }
for (var i = 0; i < H; i++) last = patched(toks[1]);
var before = last;
Array.prototype.some = function () { return 'patched some'; }; Array.prototype.map = function () { return 'patched map'; };
for (var i = 0; i < H; i++) last = patched(toks[1]);
var during = last;
Array.prototype.some = realSome; Array.prototype.map = realMap;
for (var i = 0; i < H; i++) last = patched(toks[1]);
log('patched ' + before + ' ' + during + ' ' + last);

// 6. the array changes while it is walked
function grows(m) { var a = [1, 2, 3], c = 0; a[m](function (v) { c++; if (c < 10) a.push(v + 10); return m === 'every'; }); return c + ':' + a.length; }
function shrinks(m) { var a = [1, 2, 3, 4], seen = []; a[m](function (v, i) { seen.push(v === undefined ? 'U' : v); if (i === 0) a.length = 2; return m === 'every'; }); return seen.join(''); }
function rewrites(m) { var a = [1, 2, 3], seen = []; a[m](function (v, i) { seen.push(v); if (i === 0) { a[1] = 'two'; a[2] = { o: 1 }; } return m === 'every'; }); return seen.map(function (v) { return typeof v === 'object' ? 'obj' : v; }).join(''); }
function punches(m) { var a = [1, 2, 3], seen = []; a[m](function (v, i) { seen.push(v === undefined ? 'U' : v); if (i === 0) delete a[1]; return m === 'every'; }); return seen.join(''); }
function empties2(m) { var a = [1, 2, 3], seen = []; a[m](function (v, i) { seen.push(v === undefined ? 'U' : v); if (i === 0) { a.length = 0; a.push('n'); } return m === 'every'; }); return seen.join(''); }
var methods = ['some', 'every', 'find', 'findIndex', 'map', 'filter', 'forEach'];
function changing() { return methods.map(function (m) { return m + '=' + grows(m) + '/' + shrinks(m) + '/' + rewrites(m) + '/' + punches(m) + '/' + empties2(m); }).join(' '); }
for (var i = 0; i < Q; i++) last = changing();
log('changing ' + last);
function direct(i) {
  var a = [1, 2, 3, 4], seen = '';
  a.some(function (v, j) { seen += v === undefined ? 'U' : v; if (j === 0) a.length = 2; return false; });
  var b = [1, 2, 3];
  b.find(function (v, j) { seen += v === undefined ? 'U' : v; if (j === 0) delete b[1]; return false; });
  var c = [1, 2, 3];
  c.map(function (v, j) { seen += v; if (j === 0) c.push(9); return v; });
  var d = [1, 2, 3];
  var kept = d.filter(function (v, j) { if (j === 0) d[2] = 30; return v > 1; });
  var e = [5, 6];
  e.forEach(function (v, j) { seen += v; if (j === 0) e[1] = 'six'; });
  var f = [1, 2];
  var again = f.every(function (v) { return f.some(function (w) { return w === v; }); });
  return seen + ':' + kept.join() + ':' + again + ':' + i % 2;
}
for (var i = 0; i < H; i++) last = direct(i);
log('changing direct ' + last);

// 7. a callback that throws: the error reaches the caller, and the array is as it was left
function Stop(at) { this.at = at; }
function until(m, k) { var a = [1, 2, 3, 4], c = 0; try { a[m](function (v, i) { c++; if (i === k) throw new Stop(i); return m === 'every'; }); return m + ' finished ' + c; } catch (e) { return (e instanceof Stop ? 'S' + e.at : 'other') + c + a.length; } }
function throwing() { return methods.map(function (m) { return until(m, 2) + until(m, 0) + until(m, 9); }).join(' '); }
for (var i = 0; i < Q; i++) last = throwing();
log('throwing ' + last);
function caughtInside(i) { var n = 0; try { [1, 2, 3].forEach(function (v) { try { if (v === 2) throw new RangeError('two'); n += v; } finally { n += 100; } }); } catch (e) { n += e instanceof RangeError ? 1000 : -1; } return n + [i].map(function (v) { return v & 1; })[0]; }
var c7 = 0; for (var i = 0; i < N; i++) c7 += caughtInside(i);
log('thrown in forEach ' + c7);

// 8. what the methods answer with
var objs = [{ id: 1 }, { id: 2 }, { id: 3 }];
function answers() {
  var m = objs.map(function (o) { return o; }), f = objs.filter(function (o) { return o.id !== 2; });
  return [m !== objs, m[0] === objs[0], m.length, f.length, f[1] === objs[2], objs.find(function (o) { return o.id === 2; }) === objs[1], objs.findIndex(function (o) { return o.id === 9; }), objs.find(function (o) { return o.id === 9; }), objs.forEach(function () { return 1; }),
    objs.some(function (o) { return 'truthy'; }), objs.every(function (o) { return 0; }), objs.some(function () { return NaN; }), objs.every(function () { return {}; }), objs.findIndex(function (o) { return o.id; }), objs.filter(function (o) { return o.id - 1; }).length, show(objs.map(function () {})), show([1, 2].map(function (v) { return [v]; }))].join();
}
for (var i = 0; i < H; i++) last = answers();
log('answers of each ' + last);

// 9. callbacks of other kinds
var bound = function (base, v) { return base + v; }.bind(null, 10);
var boundPred = function (limit, v) { return v > limit; }.bind(null, 1);
class Klass { constructor() { this.made = 1; } }
var proxied = new Proxy(function (v) { return v * 3; }, {});
function kinds() {
  var a = [0, 1, 2];
  return [show(a.map(bound)), a.some(boundPred), a.every(boundPred), a.findIndex(boundPred), show(a.filter(Boolean)), a.some(Boolean), a.every(Boolean), a.find(Boolean), a.findIndex(Boolean), show(a.map(String)), show(a.map(Number.isInteger)), show(['1', '2', '3'].map(parseInt)), show(a.map(proxied)),
    attempt(function () { return a.map(Klass); }), a.every(async function () { return false; }), a.some(function* () { yield 1; }), show(a.map(Math.sqrt)), show([[1], [2, 3]].map(function (x) { return x.length; })), show(a.filter(function (v) { return this.min <= v; }, { min: 1 }))].join(' ');
}
for (var i = 0; i < H; i++) last = kinds();
log('kinds ' + last);

// 10. arrays of numbers, long enough for the fused loops, and ones that stop being numbers
var nums = []; for (var i = 0; i < 1000; i++) nums.push(i);
var mixed = nums.slice(0, 40).concat(['s', 1.5, null, { v: 1 }], nums.slice(40, 60));
function numeric(a) {
  var limit = 900;
  return [a.map(function (x) { return x * 2; }).length, a.filter(function (x) { return x % 3 === 0; }).length, a.some(function (x) { return x > limit; }), a.every(function (x) { return x >= 0; }), a.find(function (x) { return x === 50; }), a.findIndex(function (x) { return x < 0; }), a.findIndex(function (x) { return x === 41; }),
    a.map(function (x) { return x + 1; })[41], show(a.map(function (x) { return typeof x; }).filter(function (t) { return t !== 'number'; }))].join();
}
for (var i = 0; i < 60; i++) last = numeric(nums) + ' | ' + numeric(mixed);
log('numeric ' + last);

// 11. calls inside calls, and results kept while many more are made
function deep(n) { return n === 0 ? 0 : [n].map(function (x) { return deep(x - 1) + 1; })[0]; }
function nest(a) { return a.some(function (x) { return a.every(function (y) { return a.filter(function (z) { return z <= y; }).length > 0 && x >= 0; }); }); }
var d11 = 0;
try {
    for (var i = 0; i < 40; i++) d11 += deep(60);
} catch (e) {
    // The sandbox bounds nested native callbacks. Check recovery too.
    if (!(e instanceof RangeError)) throw e;
    d11 = e.name + "/" + deep(10);
}
log('nested ' + d11 + ' ' + nest([1, 2, 3]) + ' ' + nest([]));
var kept = [];
for (var i = 0; i < 4000; i++) { var m11 = lists[i % 7].map(function (x) { return x + i; }); var f11 = toks[i % 4].filter(isTag); if (i % 500 === 0) kept.push(m11, f11.length, lists[i % 7].find(function (x) { return x.length > 2; })); }
log('kept ' + show(kept));
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn array_callback_lane_answers_as_node() {
    let expected: &[&str] = &[
        r##"class lists 170 false,false,false,false,false,true,true"##,
        r##"token lists 12000 3/1:true:false:0:3:1 2:true:true:0:2:1 5/3/0:true:false:1:3:1 :false:true:-1:none:0 "##,
        r##"forEach sums 5869"##,
        r##"given p:0:true:3,q:1:true:3 | sz0true3 ez0true3 fz0true3 xz0true3 mz0true3 lz0true3"##,
        r##"this objectT objectG objectN T,T T T TTTTT TTTTT true,true"##,
        r##"not callable sefxmlo sefxmlo sefxmlo sefxmlo sefxmlo sefxmlo sefxmlo sefxmlo sefxmlo sefxmlo sefxmlo sefxmlo sefxmlo sefxmlo sefxmlo sefxmlo ------- throws TypeError throws TypeError"##,
        r##"answers [false,true,undefined,-1,[],[],undefined] [false,false,undefined,-1,[1],[],undefined] [true,true,{type:"tag",q:7},0,[7],[{type:"tag",q:7}],undefined]"##,
        r##"empty calls 0"##,
        r##"holes false true  -1 ["1",<hole>,"3"] [1,3] <s01s23e01e23f01f1Uf23x01x1Ux23m01m23l01l23o01o23>"##,
        r##"holes over a prototype index false true  -1 ["1","P","3"] [1,"P",3] <s01s1Ps23e01e1Pe23f01f1Pf23x01x1Px23m01m1Pm23l01l1Pl23o01o1Po23>"##,
        r##"holes again false true  -1 ["1",<hole>,"3"] [1,3] <s01s23e01e23f01f1Uf23x01x1Ux23m01m23l01l23o01o23>"##,
        r##"named false true  -1 ["1","2"] [1,2] <s01s12e01e12f01f12x01x12m01m12l01l12o01o12>"##,
        r##"getter false true  -1 ["1","G","3"] [1,"G",3] <s01s1Gs23e01e1Ge23f01f1Gf23x01x1Gx23m01m1Gm23l01l1Gl23o01o1Go23> 1050"##,
        r##"frozen false true  -1 ["4","5"] [4,5] <s04s15e04e15f04f15x04x15m04m15l04l15o04o15> | false true  -1 ["6"] [6] <s06e06f06x06m06l06o06> | false true  -1 ["7","8"] [7,8] <s07s18e07e18f07f18x07x18m07m18l07l18o07o18>"##,
        r##"longer false true  -1 ["1","2",<hole>,<hole>,<hole>] [1,2] <s01s12e01e12f01f12f2Uf3Uf4Ux01x12x2Ux3Ux4Um01m12l01l12o01o12> | true40241"##,
        r##"distant true,false,3000,2,3,3001,3,3,true,,false,7"##,
        r##"gaps in numbers [2,4,<hole>,8,<hole>,12][4,6]falsetrueundefined25"##,
        r##"subclass ["own some","own find",true,1] own map Own[2] | [false,undefined,true,1] Plain[2,4,6] Plain[2,3]"##,
        r##"other receivers "proto some" "proto forEach" [1,2] true | "own property" undefined throws TypeError true | false undefined [1,2] true"##,
        r##"species [false,3,2,4] [false,0,2] true | [true,undefined,2,undefined] [true,undefined,2] true | throws TypeError throws TypeError false"##,
        r##"borrowed true true  2 ["aa","bb"] ["a","c"] [2,4]"##,
        r##"patched true[2]true "patched some""patched map""patched some" true[2]true"##,
        r##"changing some=3:6/12/1twoobj/13/1 every=3:6/12/1twoobj/13/1 find=3:6/12UU/1twoobj/1U3/1UU findIndex=3:6/12UU/1twoobj/1U3/1UU map=3:6/12/1twoobj/13/1 filter=3:6/12/1twoobj/13/1 forEach=3:6/12/1twoobj/13/1"##,
        r##"changing direct 121U31235six:2,30:true:1"##,
        r##"throwing S234S014some finished 4 S234S014every finished 4 S234S014find finished 4 S234S014findIndex finished 4 S234S014map finished 4 S234S014filter finished 4 S234S014forEach finished 4"##,
        r##"thrown in forEach 720900"##,
        r##"answers of each true,true,3,2,true,true,-1,,,true,false,false,true,0,2,[undefined,undefined,undefined],[[1],[2]]"##,
        r##"kinds [10,11,12] true false 2 [1,2] true false 1 1 ["0","1","2"] [true,true,true] [1,NaN,NaN] [0,3,6] throws TypeError true true [0,1,1.4142135623730951] [1,2] [1,2]"##,
        r##"numeric 1000,334,true,true,50,-1,41,42,[] | 64,21,false,false,50,-1,45,2.5,["string","object","object"]"##,
        if cfg!(feature = "safe-sandbox") {
            "nested RangeError/10 true false"
        } else {
            "nested 2400 true false"
        },
        r##"kept [[],1,undefined,["a500","hidden500","c500"],1,"hidden",["hidden1000"],1,"hidden",["note-link1500","wide1500"],1,"note-link",["hide-me2000"],1,"hide-me",["exp2500"],1,"exp",[],1,undefined,[],1,undefined]"##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

#[test]
fn array_callback_lane_answers_for_singleton_maps() {
    let got = run_ok(
        r#"
        "use strict";
        function map(a, cb, ctx) { return a.map(cb, ctx); }
        function score(x, i, a) { return x.n + i + a.length + this.bias; }
        const ctx = {bias: 3};
        let result;
        for (let i = 0; i < 800; i++) result = map([{n:i}], score, ctx);
        console.log(result[0], 0 in map(new Array(1), score, ctx));
        const a = [{n:1}];
        let log = "";
        Object.defineProperty(a, "constructor", {get() {
            log += "ctor ";
            return {get [Symbol.species]() {
                log += "species ";
                a[0] = {n:10};
                return class Custom extends Array {};
            }};
        }});
        try { map(a, 42, ctx); } catch (e) { console.log(e instanceof TypeError, log.length); }
        const b = map(a, score, ctx);
        console.log(log + b.constructor.name, b[0]);
        let count = 0;
        function visit(v) { ++count; if (v < 0) throw v; return v; }
        for (let i = 0; i < 800; i++) map([i], visit);
        try { map([-7], visit); } catch (e) { console.log(e, count); }
        "#,
    );
    assert_eq!(got, ["803 false", "true 0", "ctor species Custom 14", "-7 801"]);
}

/// The same answers with the JIT compiling at once, with no native code, with
/// Tier O leaving its code at every third guard, with a collection at every
/// safe point, through `Vm::array_method`'s routing and with no search kernel.
#[test]
fn array_callback_lane_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("routed", "ZIPP_NO_ARRAY_CB_LANE", "1"),
        ("no kernel", "ZIPP_NO_SCAN_KERNEL", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("array_callback_lane_answers")
            .arg("--nocapture")
            .env(key, value)
            .output()
            .expect("spawn mode child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{name} mode failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !stdout.contains("running 0 tests"),
            "the filter matched nothing in {name} mode"
        );
    }
}

#[test]
fn late_shadowing_and_callback_throw_are_observed_once() {
    let out = zipp_vm::run(
        r#"
"use strict";
function callMap(a, cb, that) { return a.map(cb, that); }
function callSome(a, cb) { return a.some(cb); }
let visits = 0;
function count(v) { visits++; return this.base + v; }
const receiver = {base: 30};
let last;
for (let i = 0; i < 500; i++) {
    last = callMap([1,2,3], count, receiver);
    if (!callSome(last, x => x === 32)) throw "missing";
}
console.log(last.join(), visits);
const a = [1,2,3];
let gets = 0;
Object.defineProperty(a, "map", {get() {
    gets++;
    return function(cb, that) { return cb.call(that, this[1] * 10); };
}});
console.log(callMap(a, count, receiver), gets, visits);
const b = [3,4,5];
Object.setPrototypeOf(b, {some() { return this[2] * 2; }});
console.log(callSome(b, null));
let caught = 0;
try {
    callMap([4,5,6], (v, i) => { caught++; if (i === 1) throw v; return v; }, null);
} catch (e) { console.log(e, caught); }
const old = Array.prototype.map;
let shadow;
try {
    Array.prototype.map = function() { return this.length * 17; };
    shadow = callMap([1,2], null, null);
} finally { Array.prototype.map = old; }
console.log(shadow, callMap([7], count, receiver).join(), visits);
"#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["31,32,33 1500", "50 1 1501", "10", "5 2", "34 37 1502"]);
}
