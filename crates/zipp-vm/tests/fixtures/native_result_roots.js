// Built-ins that hold values of their own while they call back into the
// program: the callbacks here allocate enough to collect, and every value a
// built-in holds meanwhile is reachable from nowhere else.
let junk = null;
function churn() { for (let i = 0; i < CHURN; i++) junk = { i, p: [i, "x" + i] }; }
const el = (n) => ({ valueOf() { churn(); return n; }, toString() { churn(); return "s" + n; } });
const fresh = (n) => ({ v: n, s: "f" + n, p: [n] });
const ok = (o, n) => o !== undefined && o.v === n && o.s === "f" + n && o.p[0] === n;
// An iterable whose steps allocate and whose values nothing else holds.
const each = (n, make) => ({ [Symbol.iterator]() { let i = 0; return { next() { churn(); return i < n ? { value: make(i++), done: false } : { value: undefined, done: true }; } }; } });
function test(name, f) {
  let bad = 0, first = "";
  for (let r = 0; r < ROUNDS; r++) {
    let got;
    try { got = f(r); } catch (e) { got = e.name + ": " + e.message; }
    if (got !== true) { bad++; first ||= String(got); }
  }
  console.log(name, bad ? "BAD " + first : "ok");
}
const same = (a, b) => a === b || a + " is not " + b;
const all = (xs, n, at = (x) => x) => { if (xs.length !== n) return "length " + xs.length; for (let i = 0; i < n; i++) if (!ok(at(xs[i]), i)) return "element " + i; return true; };

// typed arrays under construction
test("typed array of objects", () => { const t = new Float64Array([el(1), el(2), el(3)]); return same(Object.prototype.toString.call(t) + t.join(), "[object Float64Array]1,2,3"); });
class F extends Float32Array {}
test("typed array subclass", () => { const t = new F([el(1), el(2)]); return same(t instanceof F && t.join(), "1,2"); });
test("typed array of an iterable", () => same(new Int16Array(each(5, (i) => el(i))).join(), "0,1,2,3,4"));
test("typed array from and of", () => same(Uint8Array.from([el(1), el(2)], (x) => { churn(); return x; }).join() + Uint8Array.of(el(3), el(4)).join(), "1,23,4"));
test("typed array fill, with, set", () => { const t = new Float64Array(3); t.fill(el(7)); t.set([el(8), el(9)], el(1)); return same(t.join() + t.with(el(0), el(5)).join(), "7,8,95,8,9"); });
test("typed array callbacks", () => { const t = Float64Array.of(3, 1, 2); return same([t.map((x) => { churn(); return x * 2; }).join(), t.filter((x) => { churn(); return x > 1; }).join(), t.toSorted((a, b) => { churn(); return a - b; }).join(), t.reduce((a, x) => { churn(); return { n: (a.n || 0) + x }; }, {}).n].join("|"), "6,2,4|3,2|1,2,3|6"); });

// spread, destructuring, array building
test("spread of an iterable", () => { const xs = [fresh(0), ...each(12, (i) => fresh(i + 1))]; return all(xs, 13); });
test("spread arguments", () => { const xs = ((...r) => r)(fresh(0), ...each(12, (i) => fresh(i + 1))); return all(xs, 13); });
test("destructuring", () => { const [a, b, ...rest] = each(6, fresh); return ok(a, 0) && ok(b, 1) && all([a, b, ...rest], 6); });
test("Array.from", () => all(Array.from(each(8, fresh), (o) => { churn(); return { v: o.v, s: o.s, p: o.p }; }), 8));
test("Array.from an array-like", () => { const o = { length: 5 }; for (let i = 0; i < 5; i++) Object.defineProperty(o, i, { get() { churn(); return fresh(i); } }); return all(Array.from(o), 5) === true && all(Array.prototype.slice.call(o), 5) === true && all(Array.prototype.concat.call([], ...Array.from(o)), 5); });
test("concat of getters", () => { const o = { length: 4, [Symbol.isConcatSpreadable]: true }; for (let i = 0; i < 4; i++) Object.defineProperty(o, i, { get() { churn(); return fresh(i); }, enumerable: true }); return all([].concat(o), 4); });
test("flat and flatMap", () => { const lazy = (n, i) => { const a = [0, 0]; for (let k = 0; k < 2; k++) Object.defineProperty(a, k, { get() { churn(); return fresh(i * 2 + k); } }); return a; }; return all([lazy(2, 0), lazy(2, 1)].flat(), 4) === true && all([0, 1, 2].flatMap((i) => { churn(); return [fresh(i * 2), fresh(i * 2 + 1)]; }), 6); });
class Sp extends Array { static get [Symbol.species]() { churn(); return Array; } }
test("species", () => { const s = new Sp(); for (let i = 0; i < 4; i++) s.push(i); return all(s.map((i) => { churn(); return fresh(i); }), 4) === true && all(s.splice(0, 4).map(fresh), 4); });
test("sort and toSorted", () => { const xs = Array.from({ length: 24 }, (_, i) => fresh(23 - i)); const cmp = (a, b) => { churn(); return a.v - b.v; }; return all(xs.toSorted(cmp), 24) === true && all(xs.sort(cmp), 24); });
test("join", () => same([el(1), el(2), [el(3), el(4)]].join("-"), "s1-s2-s3,s4"));

// strings
test("string arguments", () => same(["ab".padStart(el(6), el(1)), "ab".padEnd(el(5), el(2)), "a-b-c".replaceAll("-", el(3)), "abc".concat(el(4), el(5)), String(el(6)), "a,b".split(","), "abcabc".indexOf(el(7)), "x".repeat(el(3))].join("|"), "s1s1ab|abs2s|as3bs3c|abcs4s5|s6|a,b|-1|xxx"));
test("String.raw and templates", () => same(String.raw({ raw: { length: 3, get 0() { churn(); return "a" + junk.i; }, get 1() { churn(); return el(1); }, 2: "c" } }, el(2), el(3)) + `${el(4)}${el(5)}`, "a" + (CHURN - 1) + "s2s1s3cs4s5"));
test("replace with a function", () => same("a1b2c3".replace(/([a-z])(\d)/g, (m, a, b) => { churn(); return b + a + "."; }) + "xyx".replaceAll("x", (m) => { churn(); return m + junk.i; }), "1a.2b.3c.x" + (CHURN - 1) + "yx" + (CHURN - 1)));
class R extends RegExp { exec(s) { churn(); const m = super.exec(s); churn(); return m; } get flags() { churn(); return super.flags; } }
test("a subclassed RegExp", () => same(["a1b22".replace(new R("\\d+", "g"), (m) => { churn(); return "<" + m + ">"; }), "a1b22".match(new R("\\d+", "g")).join(), "a1b22c".split(new R("\\d+")).join(), [..."a1b22".matchAll(new R("\\d+", "g"))].map((m) => m[0] + m.index).join()].join("|"), "a<1>b<22>|1,22|a,b,c|11,223"));

// keyed collections and grouping
test("Map and Set of an iterable", () => { const m = new Map(each(6, (i) => [fresh(i), fresh(i)])), s = new Set(each(6, fresh)); return all([...m.keys()], 6) === true && all([...m.values()], 6) === true && all([...s], 6); });
test("set algebra", () => { const like = (xs) => ({ size: el(xs.length), has(x) { churn(); return xs.includes(x); }, keys() { let i = 0; return { next() { churn(); return i < xs.length ? { value: xs[i++], done: false } : { done: true }; } }; } }); const a = new Set([1, 2, 3]); return same([a.union(like([3, 4])), a.intersection(like([2, 3, 9])), a.difference(like([1])), a.symmetricDifference(like([3, 5]))].map((s) => [...s].join()).join("|") + a.isSubsetOf(like([1, 2, 3, 4])) + a.isSupersetOf(like([1])) + a.isDisjointFrom(like([7])), "1,2,3,4|2,3|2,3|1,2,5truetruetrue"); });
test("groupBy", () => { const g = Object.groupBy(each(9, fresh), (o) => { churn(); return "k" + o.v % 3; }), m = Map.groupBy(each(9, fresh), (o) => { churn(); return o.v % 3; }); return ok(g.k0[2], 6) && ok(g.k2[1], 5) && ok(m.get(1)[2], 7) && m.size === 3 && all([...g.k0, ...g.k1, ...g.k2].sort((a, b) => a.v - b.v), 9); });
test("groupBy with a built-in", () => same(JSON.stringify([Object.groupBy(["a", "b", "a"], String), Object.groupBy([1, 2, 1], Number)]), '[{"a":["a","a"],"b":["b"]},{"1":[1,1],"2":[2]}]'));
test("fromEntries, assign, defineProperties", () => { const o = Object.fromEntries(each(5, (i) => [el(i), fresh(i)])); const src = {}; for (let i = 0; i < 4; i++) Object.defineProperty(src, "q" + i, { get() { churn(); return fresh(i); }, enumerable: true }); const a = Object.assign({}, src), sp = { ...src }; return all(Object.values(o), 5) === true && all(Object.values(a), 4) === true && all(Object.values(sp), 4) === true && all(Object.entries(src).map((e) => e[1]), 4); });

// JSON
test("JSON.stringify", () => same(JSON.stringify({ a: { toJSON() { churn(); return { x: [1, { toJSON: () => { churn(); return "in"; } }] }; } }, b: [new Boolean(true), el(1)] }, (k, v) => { churn(); return typeof v === "number" ? { n: String(v) } : v; }, el(2)).length > 40, true));
test("JSON.parse with a reviver", () => same(JSON.stringify(JSON.parse('{"a":[1,2,{"b":"c"}],"d":{"e":[3]}}', function (k, v) { churn(); return typeof v === "number" ? { k, v } : Array.isArray(v) ? [...v, k] : v; })), '{"a":[{"k":"0","v":1},{"k":"1","v":2},{"b":"c"},"a"],"d":{"e":[{"k":"0","v":3},"e"]}}'));

// calls, arithmetic, iterators
test("apply and construct", () => { const o = { length: 4 }; for (let i = 0; i < 4; i++) Object.defineProperty(o, i, { get() { churn(); return fresh(i); } }); const f = (...r) => r; return all(f.apply(null, o), 4) === true && all(Reflect.apply(f, null, o), 4) === true && all(Reflect.construct(function (...r) { return r; }, o), 4); });
test("BigInt arithmetic", () => { const b = (n) => ({ valueOf() { churn(); return n; } }); return same([b(2n ** 70n) + b(1n), b(2n ** 80n) * b(3n), b(7n ** 40n) / b(7n ** 39n), b(2n ** 90n) - b(1n), b(5n) ** b(40n), b(2n ** 70n) << b(3n), b(2n ** 70n) > b(2n ** 69n)].join(), [2n ** 70n + 1n, 2n ** 80n * 3n, 7n, 2n ** 90n - 1n, 5n ** 40n, 2n ** 73n, true].join()); });
test("iterator helpers", () => { const it = Iterator.from(each(20, fresh)).filter((o) => { churn(); return o.v % 2 === 0; }).map((o) => { churn(); return { v: o.v / 2, s: "f" + o.v / 2, p: [o.v / 2] }; }).drop(0).take(6); return all(it.toArray(), 6) === true && all(Iterator.from([0, 2]).flatMap((i) => { churn(); return [fresh(i), fresh(i + 1)]; }).toArray(), 4); });
test("dates", () => same(new Date(el(5)).getTime() + new Date(el(2020), el(1), el(3)).getMonth() + Date.UTC(el(1970), el(0), el(2)), 5 + 1 + 86400000));
test("a proxy's traps", () => { const p = new Proxy({}, { ownKeys() { churn(); return ["a", "b"].map((k) => k + ""); }, getOwnPropertyDescriptor(t, k) { churn(); return { value: 1, enumerable: true, configurable: true }; }, get(t, k) { churn(); return fresh(k === "a" ? 0 : 1); } }); return all(Object.values(p), 2) === true && same(Object.keys(p).join() + JSON.stringify({ ...p }).length, "a,b59"); });

// settling promises: a `then` getter collects while the awaiting code is held only by the wait
(async () => {
  const thenable = (n) => ({ get then() { churn(); return (res) => { churn(); res(fresh(n)); }; } });
  let bad = 0;
  const one = async (n) => { const keep = fresh(n); const got = await thenable(n + 1); churn(); return ok(keep, n) && ok(got, n + 1); };
  for (let r = 0; r < ROUNDS; r++) if (!(await one(r))) bad++;
  const gen = async function* (n) { const keep = fresh(n); for (let i = 0; i < 3; i++) { yield thenable(i); churn(); } if (!ok(keep, n)) bad++; };
  for (let r = 0; r < ROUNDS; r++) { let i = 0; for await (const o of gen(r)) if (!ok(o, i++)) bad++; }
  const res = await Promise.all(each(6, (i) => thenable(i)));
  if (all(res, 6) !== true) bad++;
  const settled = await Promise.allSettled(each(3, (i) => (i === 1 ? Promise.reject(fresh(i)) : fresh(i))));
  if (all(settled, 3, (x) => x.value ?? x.reason) !== true) bad++;
  console.log("await and combinators", bad ? "BAD " + bad : "ok");
})();
