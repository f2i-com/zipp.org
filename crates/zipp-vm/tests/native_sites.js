// Built-in methods called from compiled code: remembered by the site, and the memory given up when anything it rests on changes.
const same = (a, b) => (a === b || (a !== a && b !== b) ? 0 : 1);
const warm = (f, ...a) => { let r; for (let i = 0; i < 3000; i++) r = f(...a); return r; };
const show = (f, ...a) => { try { return f(...a); } catch (e) { return e.name; } };

// Dates: every field, valid, before 1970, invalid, a subclass, an own method.
const fields = ['FullYear', 'Month', 'Date', 'Hours', 'Minutes', 'Seconds', 'Milliseconds', 'Day'];
const year = (d) => d.getUTCFullYear(), month = (d) => d.getUTCMonth(), day = (d) => d.getUTCDate(), hours = (d) => d.getUTCHours();
const minutes = (d) => d.getUTCMinutes(), seconds = (d) => d.getUTCSeconds(), ms = (d) => d.getUTCMilliseconds(), week = (d) => d.getUTCDay();
const time = (d) => d.getTime(), value = (d) => d.valueOf(), iso = (d) => d.toISOString();
const all = [year, month, day, hours, minutes, seconds, ms, week, time, value];
const dates = [new Date(0), new Date(1e12), new Date(-1), new Date(-1e13), new Date(8.64e15), new Date(-8.64e15), new Date(951782400000), new Date(NaN)];
for (let i = 0; i < 400; i++) for (const f of all) for (const d of dates) f(d);
for (const d of dates) console.log(all.map((f) => f(d)).join(' '));
let bad = 0;
for (let i = 0; i < 4000; i++) {
  const t = (i * 7919 * 86399981) % 8.64e15 * (i & 1 ? -1 : 1), d = new Date(t), text = iso(d);
  const m = /^([+-]?\d+)-(\d\d)-(\d\d)T(\d\d):(\d\d):(\d\d)\.(\d+)Z$/.exec(text);
  bad += same(year(d), +m[1]) + same(month(d), m[2] - 1) + same(day(d), +m[3]) + same(hours(d), +m[4]) + same(minutes(d), +m[5]) + same(seconds(d), +m[6]) + same(ms(d), +m[7]) + same(time(d), t);
}
console.log(bad);
class Stamp extends Date { getUTCDay() { return 'mine'; } }
console.log(week(new Stamp(0)), year(new Stamp(0)), week(new Date(0)));
const odd = new Date(5); odd.getTime = () => 'own'; console.log(time(odd), time(new Date(5)));
const moved = new Date(6); Object.setPrototypeOf(moved, { getTime: () => 'other' }); console.log(time(moved), time(new Date(6)));
console.log(show(time, { getTime: Date.prototype.getTime }), show(time, {}), show(time, null), show(year, Object.create(Date.prototype)));
const kept = Date.prototype.getTime; Date.prototype.getTime = function () { return 'replaced'; }; console.log(time(new Date(7)));
Date.prototype.getTime = kept; console.log(time(new Date(7))); delete Date.prototype.getTime; console.log(show(time, new Date(7)));
Object.prototype.getTime = () => 'inherited'; console.log(time(new Date(7))); delete Object.prototype.getTime;
Object.defineProperty(Date.prototype, 'getTime', { get() { return () => 'got'; }, configurable: true }); console.log(time(new Date(7)));
Object.defineProperty(Date.prototype, 'getTime', { value: kept, writable: true, configurable: true }); console.log(time(new Date(7)));

// hasOwnProperty over layouts, kinds of key, and objects that have their own.
const has = (o, k) => o.hasOwnProperty(k);
const o = { a: 1, 5: 2 }, none = Object.create(null), child = Object.create(o), sym = Symbol('s'); o[sym] = 1;
warm(has, o, 'a'); warm(has, child, 'a');
console.log(has(o, 'a'), has(o, 'b'), has(o, 5), has(o, '5'), has(o, 6), has(o, sym), has(child, 'a'), has(o, 'hasOwnProperty'), o.hasOwnProperty(), has([1], 0), has('ab', 1), has(Math, 'max'), has(has, 'name'));
console.log(show(has, none, 'a'), show(has, { hasOwnProperty: () => 'own' }, 'a'), show(has, new (class { hasOwnProperty() { return 'class'; } })(), 'a'), show(has, new (class { a = 1; })(), 'a'));
console.log(show(has, o, { toString() { return 'a'; } }), show(has, o, { toString() { throw new RangeError('key'); } }), has(new Proxy(o, {}), 'a'));
let gets = 0; const lazy = { get a() { gets++; return 1; } }; console.log(warm(has, lazy, 'a'), gets);
const wide = {}; for (let i = 0; i < 300; i++) wide['k' + i] = i; delete wide.k7; console.log(warm(has, wide, 'k299'), has(wide, 'k7'));
Object.prototype.hasOwnProperty = ((real) => function (k) { return k === 'z' ? 'patched' : real.call(this, k); })(Object.prototype.hasOwnProperty);
console.log(has(o, 'z'), has(o, 'a'));

// A namespace's function: called, replaced, turned into an accessor, removed, put back.
const rnd = () => Math.random(); let low = 1, high = 0; for (let i = 0; i < 20000; i++) { const r = rnd(); if (r < low) low = r; if (r > high) high = r; }
console.log(low >= 0, low < 0.01, high < 1, high > 0.99, rnd() !== rnd());
const random = Math.random; Math.random = () => 4; console.log(rnd()); Math.random = random; console.log(rnd() < 1);
Object.defineProperty(Math, 'random', { get: () => () => 5, configurable: true }); console.log(rnd()); delete Math.random; console.log(show(rnd));
Math.random = random; console.log(rnd() < 1);
const call = (ns, x) => ns.go(x); const ns = { go: Math.abs }; warm(call, ns, -3); console.log(call(ns, -4)); ns.go = Math.sqrt; console.log(call(ns, 16)); ns.go = (x) => x + '!'; console.log(call(ns, 1));

// Numbers: methods by site, a replaced one, one of the program's.
const hex = (n, r) => n.toString(r), fix = (n, d) => n.toFixed(d), prec = (n, d) => n.toPrecision(d);
for (let i = 0; i < 3000; i++) { hex(i, 16); fix(i / 7, 2); prec(i / 7, 3); }
for (const n of [0, -0, 1, -1, 255, -255, 2 ** 31 - 1, -(2 ** 31), 2 ** 31, 1e21, 0.5, -0.1, NaN, Infinity]) console.log([2, 3, 8, 10, 16, 36, undefined].map((r) => hex(n, r)).join(' '), fix(n, 3), show(prec, n, 4));
console.log(show(hex, 5, 1), show(hex, 5, 37), show(hex, 5, 'x'), show(hex, 5, '16'), show(hex, 5, { valueOf: () => 2 }), show(fix, 5, 101), show(fix, 5, Symbol()));
Number.prototype.toFixed = function (d) { return typeof this + d; }; console.log(fix(1, 2)); Number.prototype.half = function () { return this / 2; };
const half = (n) => n.half(); warm(half, 4); console.log(half(5), half(5.5), show(half, 'x'));
