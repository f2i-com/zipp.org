// `obj[key]` and `obj[key](args)` with a string or symbol key, for each kind of
// receiver and of what the key names, in loops hot enough to be compiled.
const N = 400;
const sum = (f) => { let s = 0; for (let i = 0; i < N; i++) s += f(i); return s; };
const fail = (f) => { try { return "value " + String(f()); } catch (e) { return e.constructor.name + (/^from|^Cannot mix/.test(e.message) ? ": " + e.message : ""); } };
const tag = Symbol("tag"), other = Symbol.for("other"), own = Symbol("own");

class Base {
  constructor(x) { this.x = x; this[own] = x * 2; this.fn = function (a) { return this.x + a; }; this.arrow = (a) => x + a; }
  m(a = 1) { return this.x + a; }
  [tag](a) { return this.x * a; }
  get g() { return this.x + 100; }
  get getsFn() { return function (a) { return this.x - a; }; }
  static s(a) { return a * 3; }
  static [other](a) { return a * 5; }
  get [other]() { return this.x + 7; }
  *gen(a) { yield this.x; yield a; }
  async later(a) { return this.x + a; }
  toString() { return "B" + this.x; }
}
class Derived extends Base {
  m(a) { return super.m(a) * 2; }
  n(a) { return a; }
}
Base.prototype.data = 11;
Base.prototype[Symbol.for("pdata")] = 13;
const bs = Array.from({ length: 8 }, (_, i) => new Base(i));
const mixed = Array.from({ length: 8 }, (_, i) => (i % 3 === 0 ? new Derived(i) : i % 3 === 1 ? new Base(i) : { x: i, m(a) { return a - this.x; }, n(a) { return -a; } }));
const at = (o, k) => o[k];
const call = (o, k, ...a) => o[k](...a);

console.log("own", sum((i) => bs[i & 7]["x"]), sum((i) => bs[i & 7][own]));
{
  const read = (k) => { let s = 0; for (let i = 0; i < N; i++) { const v = bs[i & 7][k]; s += typeof v === "number" ? v : v === undefined ? 0.5 : v.name.length; } return s; };
  console.log("read", ["x", own, "m", tag, "g", other, "data", Symbol.for("pdata"), "nope", Symbol("nope"), "constructor", "toString", "hasOwnProperty", "#x", "__proto__x", "@@iterator", "0"].map(read).join());
  console.log("proto", sum((i) => bs[i & 7]["__proto__"] === Base.prototype ? 1 : 0));
}
{
  const run = (k, a) => { let s = 0; for (let i = 0; i < N; i++) s += bs[i & 7][k](a); return s; };
  console.log("call", ["m", tag, "fn", "arrow", "getsFn"].map((k) => run(k, 3)).join(), run("m"));
  const poly = (ks) => { let s = 0; for (let i = 0; i < N; i++) s += mixed[i & 7][ks[i % ks.length]](i); return s; };
  console.log("poly", poly(["m"]), poly(["m", "m", "m"]));
  const joined = (p, q) => { let s = 0; for (let i = 0; i < N; i++) s += bs[i & 7][p + q](1); return s; };
  console.log("joined", joined("ge", "tsFn"), joined("f", "n"));
}
// Built-ins, natives and bound functions picked by name.
{
  const text = (k, ...a) => { let s = ""; for (let i = 0; i < N; i++) s = "abcabc"[k](...a); return s; };
  console.log("string", text("indexOf", "c"), text("slice", 1, 3), text("toUpperCase"), text("at", -1), text(Symbol.iterator).next().value);
  const list = (k, a) => { let r; for (let i = 0; i < N; i++) r = [3, 1, 2][k](a); return r; };
  console.log("array", String(list("concat", 9)), list("indexOf", 2), list("join", "-"), String(list("map", (x) => x + 1)), list("push", 4), list(Symbol.iterator).next().value);
  const iter = (o) => { let n = 0; for (let i = 0; i < N; i++) { const it = o[Symbol.iterator](); while (!it.next().done) n++; } return n; };
  console.log("iterators", iter([1, 2]), iter(new Set([1])), iter(new Map([[1, 2], [3, 4]])), iter("héy"), iter({ *[Symbol.iterator]() { yield 1; yield 2; } }), iter(new Uint8Array(3)));
  const o = { bound: Base.prototype.m.bind({ x: 40 }), native: Math.max, tag: Object.prototype.toString, m: new Map([["k", 1]]), date: new Date(0) };
  console.log("natives", sum(() => o["bound"](2)), sum((i) => o["native"](i, 5)), call(o, "tag"), sum(() => o.m["get"]("k")), sum(() => o.date["getTime"]()));
  const num = (k, a) => { let s = ""; for (let i = 0; i < N; i++) s = (255)[k](a); return s; };
  console.log("number", num("toString", 16), num("toFixed", 1), true["toString"](), 5n["toString"]());
  const fn = (k) => { let s = 0; for (let i = 0; i < N; i++) s += function (a, b) { return this.v + a + (b | 0); }[k]({ v: 1 }, k === "apply" ? [i, 2] : i); return s; };
  console.log("function", fn("call"), fn("apply"));
}
// Built-in constructors from a table of them.
{
  const casts = { Number, String, Boolean, Array, Object, Date, Error, RegExp, Symbol, BigInt, own(v) { return [v]; } };
  const via = (k, v) => { let r; for (let i = 0; i < N; i++) r = casts[k](v); return r; };
  console.log("casts", via("Number", "4") + 1, via("String", 4) + 1, via("Boolean", ""), via("Array", 3).length, typeof via("Object", 1), typeof via("Date", 0), via("Error", "x").message, String(via("RegExp", "a+")), typeof via("Symbol", "q"), via("BigInt", 7), via("own", 1).length);
  console.log([Number, String, (x) => x + 1].map((_, i, all) => all[i]("5")).join(), fail(() => ({ Promise })["Promise"](() => {})), fail(() => ({ Map })["Map"]()));
}
// Static members, the global object, a namespace-like object, a proxy.
{
  const st = (k, a) => { let s = 0; for (let i = 0; i < N; i++) s += Derived[k](a); return s; };
  console.log("static", st("s", 2), st(other, 2));
  globalThis.pick = function (a) { return this === globalThis ? a : -1; };
  const gl = (k, a) => { let s = 0; for (let i = 0; i < N; i++) s += Number(globalThis[k](a)); return s; };
  console.log("global", gl("pick", 3), gl("parseInt", "12"), gl("Number", "4"));
  const seen = [];
  const px = new Proxy({ x: 5, f(a) { return a + this.x; } }, { get(t, k, r) { if (seen.length < 4) seen.push(String(k)); return Reflect.get(t, k, r); } });
  console.log("proxy", sum((i) => px["f"](i)), seen.join());
  const nul = Object.assign(Object.create(null), { f: (a) => a + 1 });
  console.log("null proto", sum((i) => nul["f"](i)), at(nul, "g"), at(nul, "toString"));
}
// Generators and async methods.
{
  let s = 0;
  for (let i = 0; i < N; i++) for (const v of bs[i & 7]["gen"](2)) s += v;
  let last;
  for (let i = 0; i < N; i++) last = bs[i & 7]["later"](1);
  last.then((v) => console.log("async", v));
  console.log("generator", s, last instanceof Promise);
}
// What fails, and with which message.
{
  const o = bs[1];
  const bad = (r, k) => fail(() => { let v; for (let i = 0; i < 60; i++) v = i < 59 ? bs[2]["m"](1) : r[k](1); return v; });
  console.log(["x", "nope", "g", "data"].map((k) => bad(o, k)).join(" | "));
  console.log(bad(null, "m"), "|", bad(undefined, "m"), "|", bad(o, 5), "|", bad(o, Symbol("q")), "|", bad("s", "nope"), "|", bad([], "nope"), "|", bad(Base, "nope"));
  const thrower = { m() { throw new RangeError("from m"); }, get g() { throw new RangeError("from g"); } };
  console.log(bad(thrower, "m"), "|", bad(thrower, "g"));
  console.log(bad({ C: Base }, "C"));
}
// A key that is an object is converted once, after the receiver is checked.
{
  let log = "";
  const key = { toString() { log += "k"; return "m"; } };
  let s = 0;
  for (let i = 0; i < 100; i++) s += bs[i & 7][key](1);
  console.log("object key", s, log.length, fail(() => null[key]()), log.length);
}
// The answers follow every change.
{
  class A { v() { return 1; } get w() { return 1; } }
  class B extends A {}
  const b = new B(), out = [];
  const v = (k) => { let s = 0; for (let i = 0; i < 200; i++) s += b[k](); return s; };
  const w = (k) => { let s = 0; for (let i = 0; i < 200; i++) s += b[k]; return s; };
  out.push(v("v"), w("w"), v("v"));
  A.prototype.v = function () { return 2; }; out.push(v("v"));
  B.prototype.v = () => 3; out.push(v("v"));
  b.v = () => 4; out.push(v("v"));
  delete b.v; out.push(v("v"));
  delete B.prototype.v; out.push(v("v"));
  Object.defineProperty(A.prototype, "w", { get() { return 5; }, configurable: true }); out.push(w("w"));
  Object.defineProperty(b, "w", { value: 6, configurable: true }); out.push(w("w"));
  delete b.w;
  Object.setPrototypeOf(b, { v: () => 7, w: 8 }); out.push(v("v"), w("w"));
  Object.setPrototypeOf(b, null); out.push(fail(() => v("v")), w("w"));
  console.log("changes", out.join());
}
{
  class A { }
  const a = new A(), k = "late", out = [];
  const r = () => { let s = 0; for (let i = 0; i < 200; i++) s += a[k] === undefined ? 0 : a[k]; return s; };
  out.push(r()); A.prototype.late = 1; out.push(r()); Object.prototype.late = 9; out.push(r()); delete A.prototype.late; out.push(r()); delete Object.prototype.late; out.push(r());
  console.log("late", out.join());
}
// Keys of every length, as the lookup by words sees them.
{
  class K {}
  const names = Array.from({ length: 40 }, (_, n) => "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH".slice(0, n + 1));
  for (const n of names) { K.prototype[n] = n.length; Object.defineProperty(K.prototype, n + "$", { value() { return n.length; } }); }
  const ks = new K();
  let s = 0;
  for (let r = 0; r < 20; r++) for (const n of names) s += ks[n] * ks[n + "$"]() + (ks[n + "!"] === undefined ? 1 : 0);
  console.log("lengths", s);
}
// Booleans in sums.
{
  const count = (xs) => { let n = 0, d = 0.5, m = 0; for (let i = 0; i < xs.length; i++) { n += xs[i] > 3; d += xs[i] === 2; m += +(xs[i] < 5) - (xs[i] !== 1) + !xs[i] * 2; } return [n, d, m, typeof n].join(); };
  const xs = Array.from({ length: 2000 }, (_, i) => i % 9);
  console.log("bool sums", count(xs), count(xs.map((x) => x + 0.5)), count(["4", "2", 1, null, undefined]));
  const plus = (start, xs) => { let s = start; for (let i = 0; i < xs.length; i++) s += xs[i] > 3; return s; };
  console.log(plus(0, xs), plus(2147483000, xs), plus("", xs).length, plus(null, xs), plus(undefined, xs), plus(true, xs), plus([], xs.slice(0, 5)), fail(() => plus(1n, xs)));
  const both = (xs) => { let a = 0, b = 0, c = 0; for (const x of xs) { const p = x > 3, q = x < 6; a += p + q; b += p - q; c += (p * q) + (p | q) + (p << 1) - -q; } return [a, b, c, typeof (true + true)].join(); };
  console.log(both(xs));
}
