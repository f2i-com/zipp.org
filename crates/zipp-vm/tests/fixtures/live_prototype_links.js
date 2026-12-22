// Property lookup, store, `in` and `instanceof` read the prototype links as they are now.
// property lookup, store and `in` over callables and exotic receivers
const show = (...a) => console.log(a.map((x) => typeof x === "function" ? "fn" : typeof x === "symbol" ? String(x) : x).join(" "));
const t = (f) => { try { const r = f(); return r === undefined ? "undefined" : r; } catch (e) { return e.name; } };
// static writes
{
  let n = 0;
  function F() {} Object.defineProperty(F, "k", { get() { return "g"; }, set(v) { n += v; this.seen = 1; } });
  Object.defineProperty(F, "ro", { value: 1 }); Object.defineProperty(F, "go", { get() { return 7; } }); F.w = 3;
  class C extends F {} class D extends C {}
  C.k = 5; D.k = 6; show(n, C.k, Object.hasOwn(C, "k"), Object.hasOwn(D, "k"), Object.hasOwn(D, "seen"));
  show(t(() => { "use strict"; C.ro = 2; return "ok"; }), C.ro, t(() => { "use strict"; D.go = 2; return "ok"; }), D.go);
  show(Reflect.set(C, "ro", 2), Reflect.set(D, "go", 1), Reflect.set(C, "k", 1), n, Reflect.set(C, "w", 9), F.w, C.w, Object.hasOwn(C, "w"));
  const E = Object.setPrototypeOf(class {}, D); E.k = 100; show(n, Object.hasOwn(E, "k"));
  class G extends C {} Object.setPrototypeOf(G, null); G.k = 1; show(n, Object.hasOwn(G, "k"), Object.hasOwn(G, "ro"));
  Object.defineProperty(Function.prototype, "fps", { set(v) { n = "fps" + v; }, configurable: true });
  class H {} H.fps = 4; show(n, Object.hasOwn(H, "fps")); Math.max.fps = 3; show(n); Map.fps = 2; show(n); (() => {}).fps = 1; show(n);
  class P extends new Proxy(F, { set(t, k, v, r) { n = k + v + (r === P); return true; } }) {} P.zed = 1; show(n, Object.hasOwn(P, "zed"));
  class S { static x = 1; static get y() { return 2; } static set z(v) { n = "z" + v; } } class S2 extends S {}
  S2.x = 5; show(S.x, S2.x, t(() => { "use strict"; S2.y = 1; return "ok"; })); S2.z = 8; show(n);
  Object.freeze(S); show(t(() => { "use strict"; S2.x = 6; return S2.x; }), t(() => { "use strict"; class S3 extends S {} S3.x = 6; return S3.x; }));
  show(t(() => { "use strict"; S2.name = "q"; }), t(() => { "use strict"; S2.length = 4; }), t(() => { "use strict"; S2.prototype = {}; }));
  show(t(() => { "use strict"; S2.caller = 1; }), t(() => { "use strict"; S2.arguments = 1; }));
}
// Reflect.set over every kind of target
{
  const kinds = { Map: () => new Map(), Set: () => new Set(), arr: () => [1, 2], ta: () => new Uint8Array(2), fn: () => function () {}, arrow: () => () => {}, date: () => new Date(0), re: () => /x/, prom: () => Promise.resolve(), gen: () => (function* () {})(), ab: () => new ArrayBuffer(2), dv: () => new DataView(new ArrayBuffer(2)), str: () => new String("ab"), num: () => new Number(1), err: () => new Error("x"), cls: () => class {}, args: () => (function () { return arguments; })(1, 2), it: () => [][Symbol.iterator](), wm: () => new WeakMap(), obj: () => ({}), nat: () => Math.max.bind(null) };
  for (const [k, mk] of Object.entries(kinds)) {
    let log = "";
    const p = Object.freeze({ z: 1, get g() { return 1; } }), q = { set s(v) { log += v + (this === cur ? "me" : "other"); }, __proto__: p };
    let cur = Object.setPrototypeOf(mk(), q);
    const r = [Reflect.set(cur, "z", 2), cur.z, Reflect.set(cur, "g", 2), Reflect.set(cur, "s", 3), log, Reflect.set(cur, "n", 4), cur.n, Object.hasOwn(cur, "n")];
    cur.s = 9; cur.z = 5; cur.m = 6; r.push(log, cur.z, cur.m, t(() => { "use strict"; cur.z = 1; return "ok"; }), t(() => { "use strict"; cur.g = 1; return "ok"; }));
    r.push("z" in cur, "nope" in cur, Reflect.has(cur, "g"), "toString" in cur, "n" in cur);
    const ks = []; for (const x in cur) ks.push(x); r.push(ks.join());
    const other = {}; r.push(Reflect.set(cur, "q", 1, other), other.q, Object.hasOwn(cur, "q"));
    Object.preventExtensions(cur); r.push(Reflect.set(cur, "late", 1), Reflect.set(cur, "n", 7), cur.n);
    const nul = Object.setPrototypeOf(mk(), null); r.push(typeof nul.toString, typeof nul.constructor, "toString" in nul, typeof nul.hasOwnProperty);
    class A { get g2() { return this === cur2; } m() { return 2; } } const cur2 = Object.setPrototypeOf(mk(), new A());
    r.push(cur2.g2, typeof cur2.m, "m" in cur2, "g2" in cur2, typeof cur2.toString);
    const cur3 = Object.setPrototypeOf(mk(), Map); r.push(typeof cur3.call, "call" in cur3, "groupBy" in cur3, typeof cur3.groupBy);
    const cur4 = Object.setPrototypeOf(mk(), new Proxy({}, { has(t, k) { return k === "magic"; }, get(t, k) { return k === "magic" ? 42 : undefined; } }));
    r.push("magic" in cur4, "other" in cur4, cur4.magic);
    show(k, ...r);
  }
}
{
  class A {} Function.prototype.zz = 1;
  const l = []; for (const f of [A, Map, Math.max, function () {}, () => {}, Math.max.bind(null), async () => {}, function* () {}]) { const ks = []; for (const k in f) ks.push(k); l.push([ks.join(), "name" in f, "length" in f, "call" in f, "toString" in f, "prototype" in f, "caller" in f, Reflect.has(f, "length"), "nope" in f].join("/")); }
  show(...l); delete Function.prototype.zz;
  class B extends A { static q = 1; static get w() { return 1; } } class C extends B {}
  show("q" in C, "w" in C, "q" in A, delete C.name, "name" in C, Object.hasOwn(C, "name"), C.name);
  show("a" in Object.create(C), "q" in Object.create(C), "prototype" in Object.create(C));
  show(t(() => Reflect.has(Object.create(Map), "groupBy")), "call" in Object.create(Map), "apply" in Object.create(Object));
}
{
  const ta = new Uint8Array(3), child = Object.create(ta);
  show(Reflect.set(child, 0, 5, ta), ta[0], Reflect.set(child, 9, 5, ta), Reflect.set(child, 1, 5), Object.hasOwn(child, 1), ta[1], Reflect.set(child, 9, 5), Object.hasOwn(child, 9));
  const o = Object.create(globalThis); show(Reflect.set(o, "undefined", 1), Object.hasOwn(o, "undefined"), Reflect.set(o, "parseInt", 1), Object.hasOwn(o, "parseInt"), typeof parseInt);
  const fr = Object.freeze([1, 2]); show(Reflect.set(fr, 0, 9), Reflect.set(fr, 5, 9), Reflect.set(fr, "x", 9), Reflect.set(Object.create(fr), 0, 9), Reflect.set(Object.create(fr), 7, 9), Reflect.set(fr, "length", 0));
  const s = new String("ab"); show(Reflect.set(s, 0, "x"), Reflect.set(s, "length", 1), Reflect.set(s, 5, "x"), s[5], Reflect.set(Object.create(s), 0, "x"));
  const re = /a/; show(Reflect.set(re, "lastIndex", 3), re.lastIndex, Reflect.set(re, "source", 1), Reflect.set(re, "flags", 1), re.source);
  function f(a) { return arguments; } const ar = f(1, 2); show(Reflect.set(ar, 0, 7), ar[0], Reflect.set(ar, "length", 1), ar.length);
  show(Reflect.set(f, "name", 1), f.name, Reflect.set(f, "length", 1), Reflect.set(f, "prototype", 5), f.prototype, Reflect.set(class {}, "prototype", 5));
  const recv = []; show(Reflect.set([1, 2, 3], "length", 0, recv), recv.length, Reflect.set({}, "length", 4, recv), recv.length, Reflect.set({}, 1, "b", recv), recv.join("|"));
  let log = []; const pr = new Proxy({}, { set(t, k, v, r) { log.push(k, v); return k !== "no"; } });
  const m = Object.setPrototypeOf(new Map(), pr); m.a = 1; show(log.join(), Object.hasOwn(m, "a"), Reflect.set(m, "no", 1), t(() => { "use strict"; m.no = 1; return "ok"; }));
}
Array.prototype.raw = 5; show([].raw, ((x) => x.raw.length)`a${1}b`); delete Array.prototype.raw;

(() => {
class A{}
function f(o){return o.b}
const a=new A();
f(a);
A.prototype.b=1;
console.log(f(a),a.b);

})();
(() => {
function F() {} F.prototype.old = 1;
class C extends F {}
const c = new C();
F.prototype = { size: 1 };
console.log(c.old, new C().old, c.size);

})();
(() => {
class A { constructor() { this.a = 1; } }
class B extends A { b = 2; }
Object.setPrototypeOf(B, { c: 1 });
let r; try { r = JSON.stringify(new B()); } catch (e) { r = e.name; }
console.log(r);

})();
(() => {
// instanceof and a parent's prototype replaced after the class was defined
function F() {} F.prototype.a = 1;
const old = F.prototype;
class C extends F { m() { return 1; } }
class D extends C {}
const c0 = new C(), d0 = new D();
const probe = (tag) => { let r = []; for (let i = 0; i < 300; i++) r = [c0 instanceof F, d0 instanceof F, new C() instanceof F, new D() instanceof F, c0 instanceof C, d0 instanceof C, d0 instanceof D, c0 instanceof D, c0.a, d0.a, c0.b, d0.b, Object.getPrototypeOf(C.prototype) === old, Object.getPrototypeOf(C.prototype) === F.prototype, old.isPrototypeOf(d0), F.prototype.isPrototypeOf(c0)]; console.log(tag, r.join()); };
probe("0");
F.prototype = { b: 2 };
probe("1");
class E extends F {} const e = new E();
console.log(e instanceof F, e.a, e.b, e instanceof C, Object.getPrototypeOf(E.prototype) === F.prototype);
F.prototype = old; probe("2");
Object.setPrototypeOf(C.prototype, { z: 1 }); probe("3"); console.log(c0.z, d0.z, c0 instanceof Object);
Object.setPrototypeOf(D, F); probe("4");
Object.defineProperty(F, Symbol.hasInstance, { value: () => "yes", configurable: true }); probe("5"); delete F[Symbol.hasInstance];
// a class whose parent's prototype is replaced before its own is ever read
function G() {} class H extends G {} G.prototype = { q: 5 }; const h = new H(); console.log(h.q, h instanceof G, h instanceof H, Object.getPrototypeOf(H.prototype) === G.prototype);
function K() {} const kp = K.prototype; class L extends K {} class M extends L {} K.prototype = null; const m = new M(); let r; try { r = m instanceof K; } catch (x) { r = x.name; } console.log(r, m instanceof L, Object.getPrototypeOf(L.prototype) === kp);
// bound and builtin parents
const BF = F.bind(null); let e1; try { class X extends BF {} } catch (x) { e1 = x.name; } console.log(e1);
BF.prototype = { bp: 1 }; class Y extends BF {} console.log(new Y().bp, new Y() instanceof F, Object.getPrototypeOf(Y.prototype) === BF.prototype); BF.prototype = {}; console.log(new Y().bp);
class Z extends Map {} console.log(new Z() instanceof Map, Object.getPrototypeOf(Z.prototype) === Map.prototype);
let gets = 0; const Pd = new Proxy(function () {}, { get(t, k) { if (k === "prototype") gets++; return t[k]; } }); class Q extends Pd {} new Q().toString; new Q(); Q.prototype; console.log(gets);

})();
(() => {
class A { m() { return 2; } }
const a = Object.setPrototypeOf([1], new A());
console.log(typeof a.toString, typeof a.hasOwnProperty, typeof a["toString"], typeof a.valueOf, typeof a.constructor, a.constructor === A);
const g = Object.setPrototypeOf((function* () {})(), new A());
console.log(typeof g.toString, typeof g.m, "m" in g, typeof g.next);
const g2 = Object.setPrototypeOf((function* () {})(), { get q() { return this === g2; }, m2() {} });
console.log(typeof g2.toString, typeof g2.m2, "m2" in g2, g2.q, typeof g2.next);
function f() { return arguments; } const ar = f(1, 2); ar.length = 1; console.log(ar.length); console.log(Reflect.set(ar, "length", 0), ar.length, ar[0]);

})();
(() => {
function f(s, n) { let r = ""; for (let i = 0; i < n; i++) r += typeof s[i]; return r; }
function g(s, i) { return s[i]; }
let c = 0;
for (let k = 0; k < 3000; k++) { c += f("abc", 6).length; if (g("abc", k % 8) === undefined) c++; }
console.log(c);
String.prototype[9] = "P"; String.prototype[4] = "Q";
Object.defineProperty(String.prototype, 5, { get() { "use strict"; return typeof this + this.length; }, configurable: true });
for (const s of ["abc", "h\u00e9", "ab" + "c".repeat(1)]) console.log(s[9], s["9"], s[4], s[5], s[7], g(s, 9), g(s, 4), g(s, 5), g(s, 7));
console.log(f("abc", 11), "abc".length, "abc"[1.5], "abc"[-1]);
c = 0; for (let k = 0; k < 3000; k++) { if (g("abc", k % 10) === undefined) c++; } console.log(c);
Object.setPrototypeOf(String.prototype, { 7: "seven", __proto__: Object.prototype }); console.log("abc"[7], g("abc", 7));

})();
(() => {
const t = (f) => { try { return String(f()); } catch (e) { return e.name; } };
console.log(t(() => Object.setPrototypeOf(10n, {}) === 10n), t(() => Object.setPrototypeOf(10n ** 40n, {}) === 10n ** 40n), t(() => Object.setPrototypeOf(Symbol.iterator, null) === Symbol.iterator),
  t(() => Object.setPrototypeOf("a", {})), t(() => Object.setPrototypeOf(true, {})), t(() => Object.setPrototypeOf(5, 6)), t(() => Object.setPrototypeOf(null, {})));
const re = Object.setPrototypeOf(/a/gi, /b/m);
console.log(re.source, re.flags, re.global, re.multiline, String(re), re.test("xA"), re.lastIndex, "bab".replace(re, "-"));
const own = Object.setPrototypeOf(/a/g, Object.setPrototypeOf([1, 2], { source: "s", get flags() { return this === own; } }));
console.log(own.source, own.flags, own.global, own.length, own[1], own.test);
const none = Object.setPrototypeOf(/a/g, null); console.log(none.source, none.flags, none.global, none.lastIndex);
const src = Object.getOwnPropertyDescriptor(RegExp.prototype, "source"), re2 = /q/y;
delete RegExp.prototype.source; Object.prototype.source = "inherited"; console.log(re2.source); delete Object.prototype.source; console.log(re2.source);
Object.defineProperty(RegExp.prototype, "source", src); console.log(re2.source, re2.flags);

})();
