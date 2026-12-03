//! A Map or Set whose entries die at the front: emptied and refilled, used
//! as a queue, or as a cache that evicts its oldest key.
//!
//! A deleted entry leaves a tombstone, and `clear` turns every slot into
//! one: a loop or an iterator that is part-way through holds a position,
//! and an entry added later must still be seen at a later one. Nothing
//! removes the tombstones, so such a collection's backing store is mostly a
//! run of dead slots at the front, and three things paid for that run on
//! every use:
//!
//! * `clear` filled every slot the collection had ever had,
//! * `keys().next()`, `for (x of set) { ...; break }`, `forEach`, spread,
//!   `Array.from`, destructuring and the set algebra stepped over every
//!   dead slot to reach the first live entry,
//! * a `clear` allocated a fresh search table.
//!
//! So the n-th `set.clear(); set.add(x)` cost n slot writes, and the n-th
//! `queue.delete(queue.values().next().value)` cost n slot reads: a
//! million rounds of either averaged 93 us a round.
//!
//! The collection's search index now knows where its dead prefix ends
//! (`CollIndex::head`, a lower bound that only moves forward: entries are
//! only ever appended). `clear` fills from there, every reader that starts
//! on a tombstone jumps there, and `clear` empties the table it has. The
//! tombstones themselves stay (their memory is the open half of this; see
//! the commit), so no position any loop holds changes meaning.
//!
//! Asked here, with Node 24's answers: a Set and a Map emptied and refilled
//! thousands of times and read every way each round; queues of one, six,
//! forty and seven hundred entries taken through an iterator, through a
//! loop in a compiled function and through a loop that stops at its first
//! entry; keys that are objects, and keys of every primitive kind; caches
//! that evict their oldest key; iterators made before entries die and
//! after, across a `clear`, across many, and one that had finished; loops
//! and `forEach` that delete, add and clear as they go; a generator paused
//! in a loop while the collection changes; every reader of a collection
//! whose front has died (spread, `Array.from`, the constructors,
//! destructuring with and without a rest element, `yield*`, the seven set
//! methods on either side, typed arrays, `AggregateError`); thirty
//! thousand random operations checked against a plain array, three times
//! for each kind; subclasses; and `for await`.
const PROGRAM: &str = r##"
// A Map or Set that is emptied and refilled, used as a queue, or as a cache that evicts its oldest key: what every kind of iteration sees while and after entries die. One line per check; compared with Node.
function log(s) { console.log(s); }
function show(v) {
  if (typeof v === 'symbol') return v.toString();
  if (Array.isArray(v)) return '[' + v.map(show).join(',') + ']';
  if (typeof v === 'string') return JSON.stringify(v);
  if (v instanceof Map) return 'Map' + show(Array.from(v));
  if (v instanceof Set) return 'Set' + show(Array.from(v));
  if (v && typeof v === 'object') return '{' + Object.keys(v).map(function (k) { return k + ':' + show(v[k]); }).join(',') + '}';
  return String(v);
}
var seed = 12345;
function rnd(n) { seed = (Math.imul(seed, 1103515245) + 12345) & 0x7fffffff; return (seed >>> 9) % n; }
function hash(h, s) { s = String(s); for (var i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) | 0; return h; }

// 1. empty and refill: one Set and one Map, thousands of times, read every way each round
var s1 = new Set(), m1 = new Map(), h1 = 0;
for (var r = 0; r < 3000; r++) {
  s1.clear(); m1.clear();
  var k = 1 + (r % 4);
  for (var j = 0; j < k; j++) { s1.add('c' + ((r + j) % 7)); m1.set('k' + ((r + j) % 5), r + j); }
  var parts = [s1.size, m1.size, Array.from(s1).join(' '), [...m1.keys()].join(' '), [...m1.values()].length, s1.has('c' + (r % 7)), m1.get('k' + (r % 5))];
  var f = ''; s1.forEach(function (v) { f += v; }); m1.forEach(function (v, key) { f += key; });
  for (var v of s1) f += v.length; for (var e of m1) f += e[0];
  h1 = hash(h1, parts.join() + f + s1.keys().next().value + m1.entries().next().value);
}
log('refill ' + h1 + ' ' + show(s1) + ' ' + show(m1));

// 2. a queue: add at the end, take from the front, on a Set and on a Map, small and large
function firstOf(c) { for (var x of c) return x; }
function queue(n, rounds) {
  var q = new Set(), m = new Map(), p = new Set(), w = new Map(), out = 0;
  for (var i = 0; i < n; i++) { q.add(i); m.set(i, 'v' + i); p.add('p' + i); w.set('w' + i, i); }
  for (var r = 0; r < rounds; r++) {
    var first = q.values().next().value; q.delete(first); q.add(n + r);
    var firstKey; for (var key of m.keys()) { firstKey = key; break; }
    m.delete(firstKey); m.set(n + r, 'v' + (n + r));
    var head = firstOf(p); p.delete(head); p.add('p' + (n + r));
    var le = firstOf(w), lead = le[0] + le[1]; w.delete(le[0]); w.set('w' + (n + r), r);
    out = hash(out, first + ':' + firstKey + ':' + q.size + ':' + m.size + ':' + head + ':' + lead + ':' + p.size + w.size);
    if (r % 997 === 0) out = hash(out, Array.from(q).slice(0, 3).join() + [...m].slice(-2).join());
  }
  var all = ''; q.forEach(function (v) { all += v + ','; });
  return out + ' ' + hash(0, all) + ' ' + m.keys().next().value + ' ' + [...q][0];
}
log('queue ' + queue(1, 5000) + ' | ' + queue(6, 5000) + ' | ' + queue(40, 20000) + ' | ' + queue(700, 9000));
function objQueue(rounds) {
  var q = new Set(), m = new Map(), out = 0, id = 0;
  for (var i = 0; i < 12; i++) { var o = { id: id++ }; q.add(o); m.set(o, o.id); }
  for (var r = 0; r < rounds; r++) {
    var a = firstOf(q); q.delete(a); var o = { id: id++ }; q.add(o);
    var b = m.keys().next().value; m.delete(b); m.set(o, o.id);
    out = hash(out, a.id + ':' + b.id + ':' + m.get(o) + ':' + q.has(a) + q.has(o) + m.has(b));
  }
  return out + ' ' + [...q].map(function (o) { return o.id; }).join() + ' ' + [...m.values()].join();
}
function mixed(rounds) {
  var keys = [0, -0, NaN, 1.5, 'a', true, null, undefined, 10n, 1e21, '', 'NaN', -1, 4294967296, 0.1 + 0.2, Symbol.iterator];
  var s = new Set(), m = new Map(), h = 0;
  for (var r = 0; r < rounds; r++) {
    var k = keys[(r * 7) % keys.length];
    s.delete(k); s.add(k); m.delete(k); m.set(k, r);
    if (s.size > 9) { s.delete(firstOf(s)); m.delete(m.keys().next().value); }
    if (r % 50 === 0) h = hash(h, [...s].map(show).join() + [...m.values()].join() + s.has(NaN) + m.has(0));
  }
  return h + ' ' + s.size + ' ' + m.size + ' ' + show([...s]) + ' ' + Object.is([...new Set([-0])][0], 0);
}
log('other keys ' + objQueue(6000) + ' | ' + mixed(6000));

// 3. a cache that moves a key to the end when it is read and evicts the oldest when full
function cache(limit, rounds, span) {
  var c = new Map(), hits = 0, evicted = 0, h = 0;
  for (var r = 0; r < rounds; r++) {
    var key = 'k' + rnd(span);
    if (c.has(key)) { var v = c.get(key); c.delete(key); c.set(key, v + 1); hits++; }
    else { c.set(key, 0); if (c.size > limit) { var oldest = c.keys().next().value; c.delete(oldest); evicted++; h = hash(h, oldest); } }
  }
  var order = ''; for (var e of c) order += e[0] + '=' + e[1] + ' ';
  return hits + ' ' + evicted + ' ' + h + ' ' + c.size + ' ' + hash(0, order);
}
log('cache ' + cache(4, 20000, 9) + ' | ' + cache(50, 40000, 120) + ' | ' + cache(300, 40000, 500));

// 4. iterators made before the entries die, and after
var m4 = new Map([[1, 'a'], [2, 'b'], [3, 'c'], [4, 'd'], [5, 'e'], [6, 'f'], [7, 'g'], [8, 'h'], [9, 'i'], [10, 'j'], [11, 'k'], [12, 'l']]);
var early = m4.keys(), mid = m4.entries(), vals = m4.values();
mid.next(); mid.next(); mid.next(); vals.next();
for (var i = 1; i <= 8; i++) m4.delete(i);
var late = m4.keys();
m4.set(13, 'm'); m4.set(2, 'again');
log('before and after ' + show([...early]) + ' ' + show([...mid]) + ' ' + show([...vals]) + ' ' + show([...late]) + ' ' + show([...early]) + ' ' + m4.size);
var s4 = new Set(); for (var i = 0; i < 30; i++) s4.add(i);
var it4 = s4.values(); for (var i = 0; i < 10; i++) it4.next();
s4.clear();
var afterClear = s4.values();
s4.add('x'); s4.add('y');
log('across a clear ' + show([...it4]) + ' ' + show([...afterClear]) + ' ' + show(it4.next()) + ' ' + show([...s4]));
var s4b = new Set(); for (var i = 0; i < 30; i++) s4b.add(i);
var paused = s4b.values(); paused.next(); paused.next();
for (var round = 0; round < 50; round++) { s4b.clear(); s4b.add('r' + round); }
log('many clears ' + show([...paused]) + ' ' + show([...s4b]) + ' ' + s4b.size);
var done4 = new Set([1]).values(); done4.next(); done4.next();
log('finished stays finished ' + show(done4.next()));

// 5. a loop over the collection that deletes, adds and clears as it goes
function during(make) {
  var out = [];
  var a = make(20); var seenA = []; for (var x of a.keys()) { seenA.push(x); if (x % 3 === 0) a.delete(x + 1); if (x === 5) a.delete(0); } out.push(seenA.join());
  var b = make(20); var seenB = []; for (var y of b.keys()) { seenB.push(y); if (y < 3) { b.delete(y); if (b instanceof Map) b.set(y, 'back'); else b.add(y); } if (seenB.length > 60) break; } out.push(seenB.join());
  var c = make(12); var seenC = []; for (var z of c.keys()) { seenC.push(z); if (z === 4) { c.clear(); if (c instanceof Map) { c.set('n1', 1); c.set('n2', 2); } else { c.add('n1'); c.add('n2'); } } } out.push(seenC.join());
  var d = make(15); var seenD = []; d.forEach(function (v, key) { seenD.push(key); if (key === 2) { for (var q = 3; q < 12; q++) d.delete(q); } if (key === 13) { if (d instanceof Map) d.set(99, 9); else d.add(99); } }); out.push(seenD.join());
  var e = make(10); var seenE = []; e.forEach(function (v, key) { seenE.push(key); if (key === 1) { e.clear(); if (e instanceof Map) e.set('after', 1); else e.add('after'); } }); out.push(seenE.join());
  var f = make(10); var it = f.keys(), seenF = []; for (var step = it.next(); !step.done; step = it.next()) { seenF.push(step.value); f.delete(step.value); if (step.value === 3) for (var q = 4; q < 9; q++) f.delete(q); } out.push(seenF.join() + '/' + f.size);
  return out.join(' ; ');
}
log('during, set ' + during(function (n) { var s = new Set(); for (var i = 0; i < n; i++) s.add(i); return s; }));
log('during, map ' + during(function (n) { var m = new Map(); for (var i = 0; i < n; i++) m.set(i, i * 2); return m; }));

// 6. a generator holding a loop over a collection while the collection changes between steps
function* walk(c) { for (var x of c) yield x; }
function* walkEntries(m) { for (var e of m.entries()) yield e[0] + '=' + e[1]; }
var s6 = new Set(); for (var i = 0; i < 16; i++) s6.add(i);
var g6 = walk(s6), got6 = [];
got6.push(g6.next().value, g6.next().value);
for (var i = 0; i < 10; i++) s6.delete(i);
got6.push(g6.next().value);
s6.clear(); s6.add('p'); s6.add('q');
got6.push(g6.next().value, g6.next().value, g6.next().done);
var m6 = new Map(); for (var i = 0; i < 16; i++) m6.set(i, i);
var h6 = walkEntries(m6), got6m = [h6.next().value];
for (var i = 0; i < 12; i++) m6.delete(i);
m6.set(0, 'zero');
got6m.push(h6.next().value); m6.delete(13);
for (var st = h6.next(); !st.done; st = h6.next()) got6m.push(st.value);
log('generator ' + show(got6) + ' ' + show(got6m));

// 7. everything that reads a collection, after its front has died
function front(n, dead) {
  var s = new Set(), m = new Map(), nums = new Set();
  for (var i = 0; i < n; i++) { s.add('s' + i); m.set('m' + i, i); nums.add(i); }
  for (var i = 0; i < dead; i++) { s.delete('s' + i); m.delete('m' + i); nums.delete(i); }
  var other = new Set(['s' + dead, 's' + (n - 1), 'zz']);
  var r = [s.size, m.size, [...s].length, Array.from(m).length, Array.from(s, function (v) { return v.length; }).length, new Set(s).size, new Map(m).size,
    s.values().next().value, m.keys().next().value, show(m.entries().next().value), Object.fromEntries(m)['m' + dead], JSON.stringify([...m.values()].slice(0, 2)),
    Math.max.apply(null, [...m.values()]), s.has('s0'), s.has('s' + dead), m.get('m0'), m.get('m' + (n - 1))];
  if (s.union) r.push([...s.union(other)].length, [...s.intersection(other)].join(), s.isSupersetOf(new Set(['s' + dead])), [...other.difference(s)].join(), s.isDisjointFrom(new Set(['s0'])));
  var a = [], b = []; s.forEach(function (v) { if (a.length < 2) a.push(v); }); for (var e of m) { if (b.length < 2) b.push(e[0]); }
  var d = [...s]; var first3 = d.slice(0, 3);
  var [d0, d1] = s, [e0, e1] = m;
  function* all(c) { yield* c; }
  r.push(d0, d1, show(e0), show(e1), [...m].length, show([...m][0]), ''.concat(...s).length, [...all(s)].slice(0, 2).join(), show([...all(m)][0]), show(Array.from(m)[0]), Array.from(s)[0], [...new Set(s)][0], [...new Map(m)].length, Array.from(s, function (v) { return v + '!'; })[0]);
  function ends(c) { var all = [...c]; return all.length + ':' + all.slice(0, 2).join() + '..' + all.slice(-2).join(); }
  var apart = new Set(['s' + (n - 1), 'yy']);
  if (s.union) r.push(ends(s.union(apart)), ends(s.symmetricDifference(apart)), ends(apart.symmetricDifference(s)), ends(s.union(other)), ends(s.symmetricDifference(other)), ends(other.symmetricDifference(s)), ends(other.union(s)), other.isSubsetOf(s), ends(s.difference(other)), ends(other.intersection(s)), ends(s.intersection(s)), s.isSubsetOf(s));
  var [dh, ...drest] = s, [mh, ...mrest] = m;
  r.push(dh, drest.length, drest[0], show(mh), mrest.length, show(mrest[0]), ends(new AggregateError(s).errors), new AggregateError(m).errors.length, show(new AggregateError(m).errors[0]), ends(new Uint16Array(nums)), new Float64Array(nums).length);
  return r.join(' ') + ' ' + a.join() + ' ' + b.join() + ' ' + first3.join();
}
log('dead front ' + front(6, 3) + ' | ' + front(40, 39) + ' | ' + front(400, 250) + ' | ' + front(30, 30));

// 8. the same sequence of random operations on a collection and on a plain model of it
function model(rounds, span, useMap) {
  var c = useMap ? new Map() : new Set(), keys = [], h = 0, its = [];
  function has(k) { return keys.indexOf(k) >= 0; }
  for (var r = 0; r < rounds; r++) {
    var op = rnd(100), k = 'k' + rnd(span);
    if (op < 45) { if (!has(k)) keys.push(k); if (useMap) c.set(k, r); else c.add(k); }
    else if (op < 80) { var at = keys.indexOf(k); if (at >= 0) keys.splice(at, 1); if (c.delete(k) !== (at >= 0)) return 'delete answered wrongly at ' + r; }
    else if (op < 83) { keys.length = 0; c.clear(); }
    else if (op < 90) { its.push({ it: c.keys(), want: null }); if (its.length > 6) its.shift(); }
    else if (op < 96 && its.length) { var x = its[rnd(its.length)]; var step = x.it.next(); h = hash(h, step.done ? 'done' : step.value); }
    else { var first = c.keys().next(); if (first.done !== (keys.length === 0) || (!first.done && first.value !== keys[0])) return 'first key wrong at ' + r; if (!first.done && op === 99) { c.delete(first.value); keys.shift(); } }
    if (c.size !== keys.length) return 'size wrong at ' + r;
    if (r % 61 === 0) { var now = Array.from(c.keys()).join(); if (now !== keys.join()) return 'order wrong at ' + r + ': ' + now + ' / ' + keys.join(); h = hash(h, now); }
  }
  return 'agrees ' + h + ' ' + c.size;
}
log('model set ' + model(30000, 6, false) + ' | ' + model(30000, 40, false) + ' | ' + model(20000, 300, false));
log('model map ' + model(30000, 6, true) + ' | ' + model(30000, 40, true) + ' | ' + model(20000, 300, true));

// 9. subclasses, and a collection read through its prototype's methods held elsewhere
class Tokens extends Set { get value() { return [...this].join(' '); } replaceAll(list) { this.clear(); for (var t of list) this.add(t); return this; } }
var t9 = new Tokens(), h9 = 0;
for (var r = 0; r < 4000; r++) { t9.replaceAll(r % 3 ? ['a' + (r % 5), 'b'] : ['only']); h9 = hash(h9, t9.value + t9.size); }
class Registry extends Map { oldest() { return this.keys().next().value; } }
var r9 = new Registry(); for (var r = 0; r < 4000; r++) { r9.set(r, r); if (r9.size > 3) r9.delete(r9.oldest()); }
var keysOf = Map.prototype.keys, each = Set.prototype.forEach, joined = '';
each.call(t9, function (v) { joined += v; });
log('subclasses ' + h9 + ' ' + t9.value + ' ' + [...r9.keys()].join() + ' ' + keysOf.call(r9).next().value + ' ' + joined);

// 10. an async loop over a collection whose front has died, and one that loses entries as it goes
(async function () {
  var s = new Set(), m = new Map(), got = [];
  for (var i = 0; i < 20; i++) { s.add(i); m.set(i, 'v' + i); }
  for (var i = 0; i < 12; i++) { s.delete(i); m.delete(i); }
  for await (var x of s) { got.push(x); if (x === 14) { s.delete(15); s.add(99); } }
  for await (var e of m) { got.push(e[0] + e[1]); if (e[0] === 13) { m.delete(14); m.delete(15); } }
  s.clear(); s.add('z');
  for await (var y of s) got.push(y);
  log('for await ' + got.join());
})();
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn collection_churn_answers_as_node() {
    let expected: &[&str] = &[
        r##"refill -833861334 Set["c3","c4","c5","c6"] Map[["k4",2999],["k0",3000],["k1",3001],["k2",3002]]"##,
        r##"queue 1271386162 50424241 5000 5000 | 2014740320 627322941 5000 5000 | -2147368248 1447379096 20000 20000 | -16961690 -1158730494 9000 9000"##,
        r##"other keys -1067675660 6000,6001,6002,6003,6004,6005,6006,6007,6008,6009,6010,6011 6000,6001,6002,6003,6004,6005,6006,6007,6008,6009,6010,6011 | -281812000 9 9 [0,10,Symbol(Symbol.iterator),null,4294967296,"a","NaN",NaN,1e+21] true"##,
        r##"cache 8734 11262 -1682690177 4 124758473 | 16697 23253 433491427 50 -541928502 | 23690 16010 -80028836 300 1135059933"##,
        r##"before and after [9,10,11,12,13,2] [[9,"i"],[10,"j"],[11,"k"],[12,"l"],[13,"m"],[2,"again"]] ["i","j","k","l","m","again"] [9,10,11,12,13,2] [] 6"##,
        r##"across a clear ["x","y"] ["x","y"] {value:undefined,done:true} ["x","y"]"##,
        r##"many clears ["r49"] ["r49"] 1"##,
        r##"finished stays finished {value:undefined,done:true}"##,
        r##"during, set 0,2,3,5,6,8,9,11,12,14,15,17,18 ; 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1 ; 0,1,2,3,4,n1,n2 ; 0,1,2,12,13,14,99 ; 0,1,after ; 0,1,2,3,9/0"##,
        r##"during, map 0,2,3,5,6,8,9,11,12,14,15,17,18 ; 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0,1 ; 0,1,2,3,4,n1,n2 ; 0,1,2,12,13,14,99 ; 0,1,after ; 0,1,2,3,9/0"##,
        r##"generator [0,1,10,"p","q",true] ["0=0","12=12","14=14","15=15","0=zero"]"##,
        r##"dead front 3 3 3 3 3 3 3 s3 m3 ["m3",3] 3 [3,4] 5 false true  5 4 s3,s5 true zz true s3 s4 ["m3",3] ["m4",4] 3 ["m3",3] 6 s3,s4 ["m3",3] ["m3",3] s3 s3 3 s3! 4:s3,s4..s5,yy 3:s3,s4..s4,yy 3:yy,s3..s3,s4 4:s3,s4..s5,zz 2:s4,zz..s4,zz 2:zz,s4..zz,s4 4:s3,s5..zz,s4 false 1:s4..s4 2:s3,s5..s3,s5 3:s3,s4..s4,s5 true s3 2 s4 ["m3",3] 2 ["m4",4] 3:s3,s4..s4,s5 3 ["m3",3] 3:3,4..4,5 3 s3,s4 m3,m4 s3,s4,s5 | 1 1 1 1 1 1 1 s39 m39 ["m39",39] 39 [39] 39 false true  39 2 s39 true zz true s39  ["m39",39] undefined 1 ["m39",39] 3 s39 ["m39",39] ["m39",39] s39 s39 1 s39! 2:s39,yy..s39,yy 1:yy..yy 1:yy..yy 2:s39,zz..s39,zz 1:zz..zz 1:zz..zz 2:s39,zz..s39,zz false 0:.. 1:s39..s39 1:s39..s39 true s39 0  ["m39",39] 0 undefined 1:s39..s39 1 ["m39",39] 1:39..39 1 s39 m39 s39 | 150 150 150 150 150 150 150 s250 m250 ["m250",250] 250 [250,251] 399 false true  399 151 s250,s399 true zz true s250 s251 ["m250",250] ["m251",251] 150 ["m250",250] 600 s250,s251 ["m250",250] ["m250",250] s250 s250 150 s250! 151:s250,s251..s399,yy 150:s250,s251..s398,yy 150:yy,s250..s397,s398 151:s250,s251..s399,zz 149:s251,s252..s398,zz 149:zz,s251..s397,s398 151:s250,s399..s397,s398 false 148:s251,s252..s397,s398 2:s250,s399..s250,s399 150:s250,s251..s398,s399 true s250 149 s251 ["m250",250] 149 ["m251",251] 150:s250,s251..s398,s399 150 ["m250",250] 150:250,251..398,399 150 s250,s251 m250,m251 s250,s251,s252 | 0 0 0 0 0 0 0   undefined  [] -Infinity false false   3  false s30,s29,zz true   undefined undefined 0 undefined 0  undefined undefined   0  2:s29,yy..s29,yy 2:s29,yy..s29,yy 2:s29,yy..s29,yy 3:s30,s29..s29,zz 3:s30,s29..s29,zz 3:s30,s29..s29,zz 3:s30,s29..s29,zz false 0:.. 0:.. 0:.. true  0  undefined 0 undefined 0:.. 0 undefined 0:.. 0   "##,
        r##"model set agrees 1935658011 2 | agrees 844616259 4 | agrees -1507542355 17"##,
        r##"model map agrees -518002083 4 | agrees -180385562 2 | agrees -189527080 4"##,
        r##"subclasses 1430371686 only 3997,3998,3999 3997 only"##,
        r##"for await 12,13,14,16,17,18,19,99,12v12,13v13,16v16,17v17,18v18,19v19,z"##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with the JIT compiling at once, with no native code, with
/// Tier O leaving its code at every third guard, with a collection at every
/// safe point, and with each switch below.
#[test]
fn collection_churn_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("no opt", "ZIPP_NO_OPT", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("collection_churn_answers")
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

/// What an operation costs must not grow with the number of entries that
/// died before it. Each workload runs `n` rounds and then `6 * n` on fresh
/// collections: six times the rounds may take about six times as long.
/// Before the change they took thirty-six times (every round paid for all
/// the rounds before it); the bound is fifteen, plus 40 ms for the clock.
#[test]
fn collection_churn_cost_does_not_grow_with_the_dead() {
    let src = r#"
      function time(f, n) { var t = Date.now(); f(n); return Date.now() - t; }
      function refill(n) { var s = new Set(), m = new Map(); for (var i = 0; i < n; i++) { s.clear(); s.add(i & 3); m.clear(); m.set('a', i); m.set('b', i); } return s.size + m.size; }
      function queue(n) { var s = new Set(), m = new Map(); for (var i = 0; i < 50; i++) { s.add(i); m.set(i, i); } for (var i = 0; i < n; i++) { s.add(50 + i); s.delete(s.values().next().value); m.set(50 + i, i); for (var e of m) { m.delete(e[0]); break; } } return s.size + m.size; }
      function evict(n) { var c = new Map(); for (var i = 0; i < n; i++) { c.set('k' + i, i); if (c.size > 64) c.delete(c.keys().next().value); } return c.size; }
      function each(n) { var s = new Set(), m = new Map(), sum = 0; for (var i = 0; i < 20; i++) { s.add(i); m.set(i, i); } for (var i = 0; i < n; i++) { s.add(20 + i); s.delete(i); m.set(20 + i, i); m.delete(i); if (i % 8 === 0) { s.forEach(function (v) { sum += v; }); m.forEach(function (v) { sum += v; }); var [a] = s, [b] = m; sum += [...s].length + Array.from(m).length + a + b[0]; } } return sum; }
      function objects(n) { var q = new Set(); for (var i = 0; i < 30; i++) q.add({ i: i }); for (var i = 0; i < n; i++) { for (var o of q) { q.delete(o); break; } q.add({ i: i }); } return q.size; }
      var N = 12000;
      [refill, queue, evict, each, objects].forEach(function (f) { f(1500); console.log(f.name + ' ' + time(f, N) + ' ' + time(f, 6 * N)); });
    "#;
    let out = run_ok(src);
    assert_eq!(out.len(), 5, "{out:?}");
    for line in &out {
        let mut parts = line.split(' ');
        let name = parts.next().expect("name");
        let short: u64 = parts.next().and_then(|t| t.parse().ok()).expect("first time");
        let long: u64 = parts.next().and_then(|t| t.parse().ok()).expect("second time");
        assert!(
            long <= 15 * short + 40,
            "{name}: {short} ms for n rounds, {long} ms for six times as many"
        );
    }
}
