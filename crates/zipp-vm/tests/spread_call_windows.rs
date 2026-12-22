//! `new C(...list)`, `super(...list)` and `P.apply(this, arguments)` hand the
//! callee its arguments in the register file (`vm/engine/spread_args.rs`)
//! rather than in a copied list, and the list of a call whose one argument is
//! a spread, `f(...xs)`, is `xs` itself when it can be. The callee must see what the list held when
//! the call was made, whatever it does to the list afterwards, and every kind
//! of callee and list must behave as in the call written out: functions and
//! classes with rest parameters, defaults and their own `arguments`, natives,
//! bound functions, Proxies, targets that are no constructor, long lists,
//! holes, iterators, an `arguments` object whose formals were assigned,
//! `new.target`, errors out of the callee, a replaced `apply`.
//! The expected lines are Node 24's output for the same program.

const PROGRAM: &str = r##"
var out = [];
function log(label) { out.push(label + ": " + Array.prototype.slice.call(arguments, 1).join(" ")); }
function heat(f) { var r; for (var i = 0; i < 300; i++) r = f(i); return r; }
function attempt(f) { try { return String(f()); } catch (e) { return "threw " + e.constructor.name; } }
function churn() { var a = []; for (var i = 0; i < 40; i++) a.push({ i: i, s: "s" + i }); return a.length; }

// --- constructors -------------------------------------------------------
function F(a, b, c) { this.a = a; this.b = b; this.c = c; }
F.prototype.show = function () { return this.a + "," + this.b + "," + this.c; };
class C { x = 1; constructor(a, b) { this.a = a; this.b = b; this.n = arguments.length; } show() { return this.a + "," + this.b + "," + this.n + "," + this.x; } }
class Rest { constructor(a, ...more) { this.t = a + "|" + more.join("/"); } }
class Defaults { constructor(a = "da", b = a + "!") { this.t = a + b; } }
class D extends C { y = this.a; constructor(...args) { super(...args); this.z = args.length; } show() { return super.show() + ";" + this.y + ";" + this.z; } }
class Implicit extends C { }
class Lead extends C { constructor(a, ...args) { super("lead" + a, ...args); } }
class Tail extends C { constructor(...args) { super(...args, "tail"); } }
class Arrow extends C { constructor(...args) { const s = () => super(...args); s(); } }
class FromFn extends F { constructor(...args) { super(...args); } }
class NT { constructor(...a) { this.nt = new.target.name + a.length; } }
class NT2 extends NT { constructor(...a) { super(...a); } }
class Ret { constructor(a) { return { a: a, ret: true }; } }
class RetD extends Ret { f = "field"; constructor(...a) { super(...a); } }

for (const list of [[], [1], [1, 2], [1, 2, 3], [1, , 3], ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]]) {
  const n = list.length;
  log("function " + n, heat(() => new F(...list).show()));
  log("class " + n, heat(() => new C(...list).show()));
  log("rest " + n, heat(() => new Rest(...list).t));
  log("defaults " + n, heat(() => new Defaults(...list).t));
  log("derived " + n, heat(() => new D(...list).show()));
  log("implicit " + n, heat(() => new Implicit(...list).show()));
  log("lead " + n, heat(() => new Lead(...list).show()));
  log("tail " + n, heat(() => new Tail(...list).show()));
  log("arrow " + n, heat(() => new Arrow(...list).show()));
  log("from function " + n, heat(() => new FromFn(...list).show()));
  log("new.target " + n, heat(() => new NT(...list).nt), heat(() => new NT2(...list).nt));
  log("returned " + n, heat(() => { const r = new Ret(...list), d = new RetD(...list); return [r.a, r.ret, d.a, d.f, d instanceof Ret].join(); }));
}
log("two lists", heat((i) => new C(...[i, 1], ...[2]).show()));
log("string list", heat(() => new C(..."xyz").show()));
log("set list", heat(() => new C(...new Set(["p", "q"])).show()));
log("generator list", heat(() => new C(...(function* () { yield 1; yield 2; })()).show()));
log("natives", heat(() => [new Array(...[3]).length, new Array(...[3, 4]).join(), new Date(...[2020, 1, 2]).getMonth(), new Map(...[[[1, 2]]]).get(1), new Error(...["m"]).message, new Uint8Array(...[2]).length].join()));
class MyArr extends Array { constructor(...a) { super(...a); } }
class MyErr extends Error { constructor(...a) { super(...a); this.tag = a.length; } }
class MyMap extends Map { constructor(...a) { super(...a); } }
log("native parents", heat(() => [new MyArr(...[1, 2, 3]).join("-"), new MyArr(...[5]).length, new MyErr(...["bad"]).message, new MyErr("x").tag, new MyMap(...[[[1, "one"]]]).get(1)].join()));
const Bound = C.bind(null, "bound");
log("bound", heat(() => new Bound(...["x"]).show()));
let traps = 0;
const Prox = new Proxy(C, { construct(t, args, nt) { traps++; return Reflect.construct(t, args.concat("trap"), nt); } });
log("proxy", heat(() => new Prox(...["x"]).show()), traps);
class OfProx extends Prox { constructor(...a) { super(...a); } }
log("proxy parent", heat(() => new OfProx(...["x"]).show()), traps);
log("not a constructor", attempt(() => new (() => 1)(...[1])), attempt(() => new Math.max(...[1])), attempt(() => new (5)(...[1])), attempt(() => { const g = function* () { }; return new g(...[1]); }), attempt(() => { const m = { m() { } }; return new m.m(...[1]); }));
class NullParent extends null { constructor(...a) { super(...a); } }
log("null parent", attempt(() => new NullParent(...[1])));
class Twice extends C { constructor(...a) { super(...a); super(...a); } }
log("super twice", attempt(() => new Twice(...[1])));
class NoSuper extends C { constructor(...a) { } }
log("no super", attempt(() => new NoSuper(...[1])));
log("not iterable", attempt(() => new C(...5)), attempt(() => new C(...null)), attempt(() => new C(...{})));
log("class called", attempt(() => C.apply({}, [1])));

// The callee empties, refills and drops the list it was called with.
let shared = null;
class Emptied { constructor(a, b, c) { shared.length = 0; churn(); shared.push("no", "no", "no"); churn(); this.t = [a.v, b.v, c.v, arguments.length].join(); } }
class EmptiedD extends Emptied { constructor(...a) { shared = a; super(...a); } }
log("list emptied", heat((i) => { shared = [{ v: "a" + i }, { v: "b" + i }, { v: "c" + i }]; return new Emptied(...shared).t; }));
log("rest emptied", heat((i) => new EmptiedD({ v: "a" + i }, { v: "b" + i }, { v: "c" + i }).t));
class Throws { constructor(a) { churn(); if (a > 290) throw new RangeError("a" + a); this.a = a; } }
class ThrowsD extends Throws { constructor(...a) { super(...a); } }
{
  let thrown = 0, kept = 0;
  for (let i = 0; i < 300; i++) { const l = [i, 1, 2]; try { kept += new Throws(...l).a; } catch (e) { thrown += +e.message.slice(1); } try { kept += new ThrowsD(...l).a; } catch (e) { thrown += +e.message.slice(1); } }
  log("throws", thrown, kept);
}
const many = Array.from({ length: 5000 }, (_, i) => i);
class Sum { constructor(...a) { this.s = a.reduce((x, y) => x + y, 0) + ":" + a.length + ":" + arguments[4999]; } }
class SumD extends Sum { constructor(...a) { super(...a); } }
log("long list", heat(() => new Sum(...many).s), new SumD(...many).s);
const huge = new Array(70000).fill(1);
log("past the registers", new Sum(...huge).s, new SumD(...huge).s, (function () { return Sum2.apply(this, arguments); }).apply(null, huge));
function Sum2() { return arguments.length + ":" + arguments[69999]; }
function deep(n) { return n === 0 ? 0 : new Deep(...[n]).d; }
class Deep { constructor(n) { this.d = 1 + deep(n - 1); } }
log("recursion", deep(25), attempt(() => { const f = (n) => new (class { constructor(...a) { f(...a); } })(...[n]); f(1); }));

// --- the list is the array itself ---------------------------------------
{
  let xs = null;
  const refill = () => { xs.length = 0; churn(); xs.push("no", "no", "no", "no"); churn(); };
  const fresh = (i) => (xs = [{ v: "a" + i }, { v: "b" + i }, { v: "c" + i }]);
  function plain(a, b, c) { refill(); return a.v + b.v + c.v + arguments.length; }
  const rest = (...a) => { refill(); a.push({ v: "+" }); return a.map((x) => x.v).join("") + xs.length; };
  const o = { k: "K", m(a, b, c) { refill(); return this.k + a.v + b.v + c.v; } };
  const bound = function (z, a, b, c) { refill(); return z + a.v + b.v + c.v; }.bind(null, "z");
  const prox = new Proxy(plain, { apply(t, self, args) { refill(); return args.map((x) => x.v).join("-"); } });
  function* gen(a, b, c) { refill(); yield a.v + b.v; yield c.v; }
  const calls = {
    plain: () => plain(...xs), rest: () => rest(...xs), method: () => o.m(...xs), computed: () => o["m"](...xs), optional: () => o?.m?.(...xs),
    bound: () => bound(...xs), proxy: () => prox(...xs), generator: () => [...gen(...xs)].join(), super: () => new (class extends Array { constructor() { super(...xs); refill(); } })().map((x) => x.v).join(""),
    apply: () => plain.apply(null, xs), reflect: () => Reflect.apply(...[plain, null, xs]), tagged: () => ((s, ...v) => { refill(); return v.length; })`${1}`,
  };
  for (const [name, call] of Object.entries(calls)) log("changed by " + name, heat((i) => { fresh(i); return call(); }));
  let done = "";
  const lists = {
    async: (async (a, b, c) => { refill(); await null; churn(); done += a.v + b.v + c.v; }),
  };
  heat((i) => { fresh(i); if (i === 299) lists.async(...xs); });
  Promise.resolve().then(() => 0).then(() => { console.log("async " + done); });
  const num = (n, drop) => ({ valueOf() { if (drop) refill(); return n; } });
  log("Math", heat(() => { xs = [num(1, true), num(9), num(3), { valueOf() { churn(); return 7; } }]; return Math.max(...xs); }), heat(() => { xs = [num(4, true), num(9), num(3)]; return Math.min(...xs); }), heat(() => { xs = [num(3, true), num(4)]; return Math.hypot(...xs); }), heat(() => { xs = [num(2, true), num(5)]; return Math.pow(...xs); }));
  log("replacer", heat(() => { xs = [/b/g, () => { refill(); return "[" + churn() + "]"; }]; return "abcb".replace(...xs); }));
  log("sorter", heat(() => { xs = [(a, b) => { refill(); return a - b; }]; return [3, 1, 2].sort(...xs).join(""); }));
}
log("push itself", heat(() => { const a = [1, 2, 3]; const n = a.push(...a); return n + ":" + a.join(""); }));
log("push", heat(() => { const a = [1], b = [2, 3]; a.push(...b); b.push(...b, 9); a.push(...b); return a.join("") + b.join(""); }), heat(() => { const a = [], b = [1, , 3]; a.push(...b); return a.length + ":" + (1 in a) + a.join(); }));
log("extremes", heat(() => [Math.max(...[1, 5, 3]), Math.min(...[1, 5, -3]), Math.max(...[]), Math.min(...[]), Math.max(...[1, NaN, 3]), Math.max(...["7", 3]), Math.max(...[1, , 3]), Math.max(...[1.5, 1.25]), Math.hypot(...[3, 4]), Math.max(...[null, -1]), Math.abs(...[-4, 2]), Math.max(...[2 ** 40, 7])].join()), Object.is(Math.max(...[-0, 0]), 0), Object.is(Math.min(...[0, -0]), -0), attempt(() => Math.max(...[1, 2n])), attempt(() => Math.max(...[Symbol()])));
{
  const show = function () { return arguments.length + ":" + Array.prototype.map.call(arguments, String).join(); };
  class Sub extends Array { }
  class OwnIter extends Array { *[Symbol.iterator]() { yield "own"; } }
  const withProp = [1, 2]; withProp.extra = "x";
  const withIter = [1, 2]; withIter[Symbol.iterator] = function* () { yield "patched"; };
  const withGetter = [1, 2, 3]; Object.defineProperty(withGetter, 1, { get() { return "got"; } });
  const far = [1]; far[5000] = "far";
  const sources = {
    frozen: Object.freeze([1, 2]), "extra property": withProp, "own iterator": withIter, "index getter": withGetter, subclass: Sub.from([1, 2]), "subclass iterator": OwnIter.from({ length: 2 }),
    holes: [1, , 3], empty: [], "long hole": new Array(3), typed: new Uint8Array([4, 5]), string: "a\u{1F600}b", map: new Map([[1, 2]]), set: new Set([1, 2]), "array iterator": 0, "null prototype": Object.setPrototypeOf([1, 2], Array.prototype),
  };
  for (const [name, src] of Object.entries(sources)) log("spread " + name, heat(() => show(...(name === "array iterator" ? [7, 8].values() : src))));
  log("far", far.length, (function () { return arguments.length + String(arguments[5000]); })(...far));
  log("arguments", heat(() => (function (a, b) { a = "changed"; return show(...arguments); })(1, 2)), heat(() => (function () { arguments.length = 1; return show(...arguments); })(1, 2)), heat(() => (function () { "use strict"; return show(...arguments); })(1, 2)));
  log("rest forwarded", heat(() => ((...a) => show(...a))(1, 2, 3)), heat(() => ((...a) => { a[1] = "w"; return show(...a); })(1, 2, 3)));
  log("bad lists", attempt(() => show(...5)), attempt(() => show(...undefined)), attempt(() => show(...{})), attempt(() => show(...true)), attempt(() => (void 0)(...[1])), attempt(() => ({}).x(...[1])));
  log("order", (() => { const o = []; const f = () => (o.push("f"), () => o.push("call")); const it = () => (o.push("list"), { *[Symbol.iterator]() { o.push("iterate"); yield 1; } }); f()(...it()); return o.join(); })());
  log("eval", heat(() => eval(...["1 + 1", "ignored"])), heat(() => { globalThis.code = ["code.length = 0, 'ran ' + code.length + [...'abc'].map((c) => c + c)"]; return eval(...code); }));
  log("inherited", heat(() => { Array.prototype[1] = "up"; const r = show(...[1, , 3]) + show(...new Array(2)); delete Array.prototype[1]; return r; }));
  const savedIter = Array.prototype[Symbol.iterator];
  Array.prototype[Symbol.iterator] = function* () { yield "global"; yield this.length; };
  log("patched", heat(() => show(...[1, 2])));
  Array.prototype[Symbol.iterator] = savedIter;
  const ip = Object.getPrototypeOf([][Symbol.iterator]()), savedNext = ip.next;
  let steps = 0;
  ip.next = function () { steps++; return savedNext.call(this); };
  log("patched next", heat(() => show(...[1, 2])), steps);
  ip.next = savedNext;
  log("unpatched", heat(() => show(...[1, 2])));
}

// --- apply(this, arguments) ---------------------------------------------
function P(a, b) { this.a = a; this.b = b; this.n = arguments.length; }
function sum() { var s = ""; for (var i = 0; i < arguments.length; i++) s += arguments[i] + ";"; return s; }
function Sub() { P.apply(this, arguments); this.own = 1; }
Sub.prototype = Object.create(P.prototype);
function show(o) { return o.a + "," + o.b + "," + o.n + "," + o.own; }
log("apply ctor", heat((i) => show(new Sub(i, "b"))), heat(() => show(new Sub())), heat(() => show(new Sub(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11))));
log("mapped", heat(() => (function (a, b) { a = "changed"; return sum.apply(this, arguments); })(1, 2)));
log("strict", heat(() => (function (a, b) { "use strict"; a = "changed"; return sum.apply(this, arguments); })(1, 2)));
log("written", heat(() => (function (a) { arguments[0] = "w"; arguments[1] = "x"; return a + sum.apply(this, arguments); })(1, 2)));
log("shorter", heat(() => (function () { arguments.length = 1; return sum.apply(this, arguments); })(1, 2)));
log("longer", heat(() => (function () { arguments.length = 3; return sum.apply(this, arguments); })(1, 2)));
log("deleted", heat(() => (function () { delete arguments[0]; return sum.apply(this, arguments); })(1, 2)));
log("getter", heat(() => (function () { Object.defineProperty(arguments, 0, { get() { return "got"; } }); return sum.apply(this, arguments); })(1, 2)));
log("captured", heat(() => (function (a) { const f = () => a; a = "cap"; return sum.apply(this, arguments) + f(); })(1, 2)));
log("callee writes", heat(() => (function (a) { (function (x) { x = "no"; arguments[0] = "no"; }).apply(this, arguments); return a + sum.apply(this, arguments); })(1, 2)));
log("sloppy this", heat(() => (function () { return (function () { return typeof this + (this === globalThis); }).apply(5, arguments); })(1)), heat(() => (function () { return (function () { return typeof this + (this === globalThis); }).apply(null, arguments); })(1)));
log("strict this", heat(() => (function () { return (function () { "use strict"; return typeof this + String(this); }).apply(5, arguments); })(1)));
// A captured target is called as a method of it, not as a function read first.
{
  const who = (x) => x === undefined ? "none" : x === globalThis ? "global" : typeof x === "object" ? "object" + (x && x.tag) : typeof x + String(x);
  const targets = {
    plain: function () { let s = who(this) + arguments.length; for (let i = 0; i < arguments.length; i++) s += ";" + arguments[i]; return s; },
    strict: function (a, b) { "use strict"; return who(this) + a + b + arguments.length; },
    rest: function (a, ...r) { return who(this) + a + r.join("/"); },
    arrow: (a, b) => a + "|" + b,
    writes: function (a) { a = "no"; arguments[1] = "no"; churn(); return a + arguments.length; },
    short: function (a) { return a; },
  };
  const wraps = {
    kept: (fn) => function () { const c = this, a = arguments; return fn.apply(c, a); },
    named: (fn) => function (x, y) { x = "x" + x; const r = fn.apply(this, arguments); return r + x + y; },
    named2: (fn) => function (x, y) { "use strict"; x = "x" + x; const r = fn.apply(this, arguments); return r + x + y; },
    cut: (fn) => function () { const a = arguments; a.length = 1; return fn.apply(this, a); },
    redefined: (fn) => function () { const a = arguments; Object.defineProperty(a, 0, { get() { return "got"; } }); return fn.apply(this, a); },
    list: (fn) => function (...r) { return fn.apply(this, r); },
    holes: (fn) => function (x) { return fn.apply(this, [x, , x]); },
    long: (fn) => function (x) { return fn.apply(this, new Array(40).fill(x)); },
    sparse: (fn) => function (x) { const l = [x]; l.length = 3; return fn.apply(this, l); },
    getter: (fn) => function (x) { const l = [x, 2]; Object.defineProperty(l, 1, { get() { return "got"; } }); return fn.apply(this, l); },
    like: (fn) => function (x) { return fn.apply(this, { length: 2, 0: x }); },
    none: (fn) => function () { return fn.apply(this); },
    own: (fn) => { const g = function () { return fn.apply(this, arguments); }; g.apply = () => "own"; return function () { return g.apply(this, arguments); }; },
  };
  for (const w in wraps) for (const k in targets) {
    const f = wraps[w](targets[k]), o = { tag: "o", f };
    log("wrapped " + w + " " + k, heat((i) => f(i & 1, "b")), heat(() => o.f("a", "b", "c")), heat(() => f.call(5, 1)));
  }
  const emptied = [{ v: 1 }, { v: 2 }];
  const drain = function (a, b) { emptied.length = 0; churn(); emptied.push({ v: 1 }, { v: 2 }); return a.v + b.v + arguments[1].v; };
  log("emptied", heat(() => ((fn) => fn.apply(null, emptied))(drain)));
  const thrower = function (a) { churn(); throw new RangeError("bad" + a); };
  const wrapped = wraps.kept(thrower);
  log("wrapped throws", heat(() => { try { return wrapped("x", {}); } catch (e) { return e.name + e.message; } }));
  const deep = wraps.kept(function (n) { return n === 0 ? "done" : deep(n - 1, n); });
  log("wrapped deep", heat(() => deep(20)), attempt(() => { const f = wraps.kept(function () { return f(1); }); return f(1); }));
}
log("rest callee", heat(() => (function () { return ((a, ...r) => a + ":" + r.join("/")).apply(this, arguments); })(1, 2, 3)));
log("native callee", heat(() => (function () { return Math.max.apply(this, arguments); })(1, 7, 3)), heat(() => (function () { return String.fromCharCode.apply(null, arguments); })(65, 66)));
log("bound callee", heat(() => (function () { return sum.bind(null, "b").apply(this, arguments); })(1, 2)));
log("proxy callee", heat(() => (function () { return new Proxy(sum, {}).apply(this, arguments); })(1, 2)));
log("class callee", attempt(() => (function () { return C.apply(this, arguments); })(1, 2)));
log("not callable", attempt(() => (function () { return Function.prototype.apply.apply({}, arguments); })(1, 2)));
log("generator callee", heat(() => (function () { return [...(function* () { yield* arguments; }).apply(this, arguments)].join(); })(1, 2)));
log("array list", heat(() => sum.apply(null, [1, , 3])), heat(() => sum.apply(null, new Array(2))), heat(() => sum.apply(null, { length: 2, 1: "l" })));
log("list errors", attempt(() => sum.apply(null, 1)), attempt(() => sum.apply(null, "s")), attempt(() => sum.apply(null, Symbol())));
log("inherited hole", heat(() => { Array.prototype[1] = "up"; const r = sum.apply(null, [1, , 3]) + show(new Sub(...[1, , 3])); delete Array.prototype[1]; return r; }));
{
  let thrown = 0;
  function bad(a) { churn(); throw new Error(a); }
  function call() { return bad.apply(this, arguments); }
  for (let i = 0; i < 300; i++) { try { call(i, {}, []); } catch (e) { thrown += +e.message; } }
  log("apply throws", thrown);
}
log("recursion through apply", attempt(() => { function f() { return f.apply(this, arguments); } return f(1); }), attempt(() => { function g(n) { return n === 0 ? "done" : g.apply(this, [n - 1]); } return g(200); }));
sum.apply = function (t, l) { return "own apply " + l.length; };
log("own apply", heat(() => (function () { return sum.apply(this, arguments); })(1, 2)));
delete sum.apply;
const savedApply = Function.prototype.apply;
Function.prototype.apply = function (t, l) { return "replaced " + l.length; };
log("replaced apply", heat(() => (function () { return sum.apply(this, arguments); })(1, 2)));
Function.prototype.apply = savedApply;
log("restored", heat(() => (function () { return sum.apply(this, arguments); })(1, 2)));
console.log(out.join("\n"));
"##;

const WANT: &str = r##"function 0: undefined,undefined,undefined
class 0: undefined,undefined,0,1
rest 0: undefined|
defaults 0: dada!
derived 0: undefined,undefined,0,1;undefined;0
implicit 0: undefined,undefined,0,1
lead 0: leadundefined,undefined,1,1
tail 0: tail,undefined,1,1
arrow 0: undefined,undefined,0,1
from function 0: undefined,undefined,undefined
new.target 0: NT0 NT20
returned 0: ,true,,field,false
function 1: 1,undefined,undefined
class 1: 1,undefined,1,1
rest 1: 1|
defaults 1: 11!
derived 1: 1,undefined,1,1;1;1
implicit 1: 1,undefined,1,1
lead 1: lead1,undefined,1,1
tail 1: 1,tail,2,1
arrow 1: 1,undefined,1,1
from function 1: 1,undefined,undefined
new.target 1: NT1 NT21
returned 1: 1,true,1,field,false
function 2: 1,2,undefined
class 2: 1,2,2,1
rest 2: 1|2
defaults 2: 3
derived 2: 1,2,2,1;1;2
implicit 2: 1,2,2,1
lead 2: lead1,2,2,1
tail 2: 1,2,3,1
arrow 2: 1,2,2,1
from function 2: 1,2,undefined
new.target 2: NT2 NT22
returned 2: 1,true,1,field,false
function 3: 1,2,3
class 3: 1,2,3,1
rest 3: 1|2/3
defaults 3: 3
derived 3: 1,2,3,1;1;3
implicit 3: 1,2,3,1
lead 3: lead1,2,3,1
tail 3: 1,2,4,1
arrow 3: 1,2,3,1
from function 3: 1,2,3
new.target 3: NT3 NT23
returned 3: 1,true,1,field,false
function 3: 1,undefined,3
class 3: 1,undefined,3,1
rest 3: 1|/3
defaults 3: 11!
derived 3: 1,undefined,3,1;1;3
implicit 3: 1,undefined,3,1
lead 3: lead1,undefined,3,1
tail 3: 1,undefined,4,1
arrow 3: 1,undefined,3,1
from function 3: 1,undefined,3
new.target 3: NT3 NT23
returned 3: 1,true,1,field,false
function 10: a,b,c
class 10: a,b,10,1
rest 10: a|b/c/d/e/f/g/h/i/j
defaults 10: ab
derived 10: a,b,10,1;a;10
implicit 10: a,b,10,1
lead 10: leada,b,10,1
tail 10: a,b,11,1
arrow 10: a,b,10,1
from function 10: a,b,c
new.target 10: NT10 NT210
returned 10: a,true,a,field,false
two lists: 299,1,3,1
string list: x,y,3,1
set list: p,q,2,1
generator list: 1,2,2,1
natives: 3,3,4,1,2,m,2
native parents: 1-2-3,5,bad,1,one
bound: bound,x,2,1
proxy: x,trap,2,1 300
proxy parent: x,trap,2,1 600
not a constructor: threw TypeError threw TypeError threw TypeError threw TypeError threw TypeError
null parent: threw TypeError
super twice: threw ReferenceError
no super: threw ReferenceError
not iterable: threw TypeError threw TypeError threw TypeError
class called: threw TypeError
list emptied: a299,b299,c299,3
rest emptied: a299,b299,c299,3
throws: 5310 84390
long list: 12497500:5000:4999 12497500:5000:4999
past the registers: 70000:70000:1 70000:70000:1 70000:1
recursion: 25 threw RangeError
changed by plain: a299b299c2993
changed by rest: a299b299c299+4
changed by method: Ka299b299c299
changed by computed: Ka299b299c299
changed by optional: Ka299b299c299
changed by bound: za299b299c299
changed by proxy: a299-b299-c299
changed by generator: a299b299,c299
changed by super: a299b299c299no
changed by apply: a299b299c2993
changed by reflect: a299b299c2993
changed by tagged: 1
Math: 9 3 5 32
replacer: a[40]c[40]
sorter: 123
push itself: 6:123123
push: 1232323923239 3:true1,,3
extremes: 5,-3,-Infinity,Infinity,NaN,7,NaN,1.5,5,0,4,1099511627776 true true threw TypeError threw TypeError
spread frozen: 2:1,2
spread extra property: 2:1,2
spread own iterator: 1:patched
spread index getter: 3:1,got,3
spread subclass: 2:1,2
spread subclass iterator: 1:own
spread holes: 3:1,undefined,3
spread empty: 0:
spread long hole: 3:undefined,undefined,undefined
spread typed: 2:4,5
spread string: 3:a,😀,b
spread map: 1:1,2
spread set: 2:1,2
spread array iterator: 2:7,8
spread null prototype: 2:1,2
far: 5001 5001far
arguments: 2:changed,2 1:1 2:1,2
rest forwarded: 3:1,2,3 3:1,w,3
bad lists: threw TypeError threw TypeError threw TypeError threw TypeError threw TypeError threw TypeError
order: f,list,iterate,call
eval: 2 ran 0aa,bb,cc
inherited: 3:1,up,32:undefined,up
patched: 2:global,2
patched next: 2:1,2 900
unpatched: 2:1,2
apply ctor: 299,b,2,1 undefined,undefined,0,1 1,2,11,1
mapped: changed;2;
strict: 1;2;
written: ww;x;
shorter: 1;
longer: 1;2;undefined;
deleted: undefined;2;
getter: got;2;
captured: cap;2;cap
callee writes: 11;2;
sloppy this: objectfalse objecttrue
strict this: number5
wrapped kept plain: global2;1;b objecto3;a;b;c objectundefined1;1
wrapped kept strict: global1b2 objectoab3 objectundefined1undefined1
wrapped kept rest: global1b objectoab/c objectundefined1
wrapped kept arrow: 1|b a|b 1|undefined
wrapped kept writes: no2 no3 no1
wrapped kept short: 1 a 1
wrapped named plain: global2;x1;bx1b objecto3;xa;b;cxab objectundefined1;x1x1undefined
wrapped named strict: globalx1b2x1b objectoxab3xab objectundefinedx1undefined1x1undefined
wrapped named rest: globalx1bx1b objectoxab/cxab objectundefinedx1x1undefined
wrapped named arrow: x1|bx1b xa|bxab x1|undefinedx1undefined
wrapped named writes: no2x1b no3xab no1x1undefined
wrapped named short: x1x1b xaxab x1x1undefined
wrapped named2 plain: global2;1;bx1b objecto3;a;b;cxab objectundefined1;1x1undefined
wrapped named2 strict: none1b2x1b objectoab3xab number51undefined1x1undefined
wrapped named2 rest: global1bx1b objectoab/cxab objectundefined1x1undefined
wrapped named2 arrow: 1|bx1b a|bxab 1|undefinedx1undefined
wrapped named2 writes: no2x1b no3xab no1x1undefined
wrapped named2 short: 1x1b axab 1x1undefined
wrapped cut plain: global1;1 objecto1;a objectundefined1;1
wrapped cut strict: global1undefined1 objectoaundefined1 objectundefined1undefined1
wrapped cut rest: global1 objectoa objectundefined1
wrapped cut arrow: 1|undefined a|undefined 1|undefined
wrapped cut writes: no1 no1 no1
wrapped cut short: 1 a 1
wrapped redefined plain: global2;got;b objecto3;got;b;c objectundefined1;got
wrapped redefined strict: globalgotb2 objectogotb3 objectundefinedgotundefined1
wrapped redefined rest: globalgotb objectogotb/c objectundefinedgot
wrapped redefined arrow: got|b got|b got|undefined
wrapped redefined writes: no2 no3 no1
wrapped redefined short: got got got
wrapped list plain: global2;1;b objecto3;a;b;c objectundefined1;1
wrapped list strict: global1b2 objectoab3 objectundefined1undefined1
wrapped list rest: global1b objectoab/c objectundefined1
wrapped list arrow: 1|b a|b 1|undefined
wrapped list writes: no2 no3 no1
wrapped list short: 1 a 1
wrapped holes plain: global3;1;undefined;1 objecto3;a;undefined;a objectundefined3;1;undefined;1
wrapped holes strict: global1undefined3 objectoaundefined3 objectundefined1undefined3
wrapped holes rest: global1/1 objectoa/a objectundefined1/1
wrapped holes arrow: 1|undefined a|undefined 1|undefined
wrapped holes writes: no3 no3 no3
wrapped holes short: 1 a 1
wrapped long plain: global40;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1 objecto40;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a;a objectundefined40;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1
wrapped long strict: global1140 objectoaa40 objectundefined1140
wrapped long rest: global11/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1 objectoaa/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a objectundefined11/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1/1
wrapped long arrow: 1|1 a|a 1|1
wrapped long writes: no40 no40 no40
wrapped long short: 1 a 1
wrapped sparse plain: global3;1;undefined;undefined objecto3;a;undefined;undefined objectundefined3;1;undefined;undefined
wrapped sparse strict: global1undefined3 objectoaundefined3 objectundefined1undefined3
wrapped sparse rest: global1/ objectoa/ objectundefined1/
wrapped sparse arrow: 1|undefined a|undefined 1|undefined
wrapped sparse writes: no3 no3 no3
wrapped sparse short: 1 a 1
wrapped getter plain: global2;1;got objecto2;a;got objectundefined2;1;got
wrapped getter strict: global1got2 objectoagot2 objectundefined1got2
wrapped getter rest: global1got objectoagot objectundefined1got
wrapped getter arrow: 1|got a|got 1|got
wrapped getter writes: no2 no2 no2
wrapped getter short: 1 a 1
wrapped like plain: global2;1;undefined objecto2;a;undefined objectundefined2;1;undefined
wrapped like strict: global1undefined2 objectoaundefined2 objectundefined1undefined2
wrapped like rest: global1 objectoa objectundefined1
wrapped like arrow: 1|undefined a|undefined 1|undefined
wrapped like writes: no2 no2 no2
wrapped like short: 1 a 1
wrapped none plain: global0 objecto0 objectundefined0
wrapped none strict: globalundefinedundefined0 objectoundefinedundefined0 objectundefinedundefinedundefined0
wrapped none rest: globalundefined objectoundefined objectundefinedundefined
wrapped none arrow: undefined|undefined undefined|undefined undefined|undefined
wrapped none writes: no0 no0 no0
wrapped none short:   
wrapped own plain: own own own
wrapped own strict: own own own
wrapped own rest: own own own
wrapped own arrow: own own own
wrapped own writes: own own own
wrapped own short: own own own
emptied: 5
wrapped throws: RangeErrorbadx
wrapped deep: done threw RangeError
rest callee: 1:2/3
native callee: 7 AB
bound callee: b;1;2;
proxy callee: 1;2;
class callee: threw TypeError
not callable: threw TypeError
generator callee: 1,2
array list: 1;undefined;3; undefined;undefined; undefined;l;
list errors: threw TypeError threw TypeError threw TypeError
inherited hole: 1;up;3;1,up,3,1
apply throws: 44850
recursion through apply: threw RangeError done
own apply: own apply 2
replaced apply: replaced 2
restored: 1;2;
async a299b299c299"##;

/// On a stack of the command line's size: the program recurses to the limit.
fn run() -> String {
    let run = || {
        let out = zipp_vm::run(PROGRAM).expect("source compiles");
        assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
        out.output.join("\n")
    };
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(run)
        .expect("spawn the program's thread")
        .join()
        .expect("the program's thread")
}

#[test]
fn staged_arguments() {
    assert_eq!(run(), WANT);
}

/// The same in a child without the JIT (the switch is read once per process).
#[test]
fn staged_arguments_without_the_jit() {
    if std::env::var_os("ZIPP_NOJIT").is_some() {
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .args(["staged_arguments", "--exact"])
        .env("ZIPP_NOJIT", "1")
        .output()
        .expect("spawn the test executable");
    assert!(out.status.success(), "without the JIT:\n{}", String::from_utf8_lossy(&out.stdout));
}
