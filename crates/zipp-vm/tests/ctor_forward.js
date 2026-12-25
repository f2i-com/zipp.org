// Constructors that pass their arguments on: which arguments arrive, in which
// order the properties are made, and what happens once iterating an Array is
// no longer the built-in thing.
const log = (...a) => console.log(a.map(x => typeof x === 'string' ? x : JSON.stringify(x)).join(' '));
class A { constructor(a, b) { this.a = a; this.b = b; } }
class A0 { constructor() { this.z = 0; } }
class A3 { constructor(a, b, c) { this.c = c; this.b = b; this.a = a; } }
class All extends A { constructor(...args) { super(...args); this.t = 1; } }
class Only extends A { constructor(...args) { super(...args); } }
class Tail extends A { constructor(x, ...rest) { super(...rest); this.x = x; } }
class Head extends A3 { constructor(x, ...rest) { super(x, ...rest); this.x = x; } }
class Mid extends A3 { constructor(x, y, ...rest) { super(y, x, ...rest, 'last'); this.n = x; } }
class Two extends A3 { constructor(...p) { super(...p, ...p); } }
class Deep extends All { constructor(...args) { super(...args); this.d = 2; } }
class Deeper extends Deep { f = 'f'; constructor(q, ...args) { super(q, ...args); this.e = q; } }
class Impl extends Deep { }
class ImplF extends Tail { constructor(...a) { super('fixed', ...a); } }
class Args extends A { constructor() { super(...arguments); this.t = 1; } }
class Args1 extends A { constructor(p) { super(...arguments); this.p = p; } }
class ArgsW extends A { constructor(p) { p = 9; super(...arguments); this.p = p; } }
class Zero extends A0 { constructor(...args) { super(...args); this.o = 1; } }
class Write extends A { constructor(x, ...rest) { x = x + 1; super(x, ...rest); this.x = x; } }
class Reassign extends A { constructor(...rest) { rest = [7, 8]; super(...rest); this.r = 1; } }
class Keep extends A { constructor(...rest) { super(...rest); this.rest = rest; } }
class Len extends A { constructor(...rest) { super(...rest); this.n = rest.length; } }
class Item extends A { constructor(...rest) { super(rest[1], rest[0]); this.n = 1; } }
class Nested extends A { constructor(...rest) { super([...rest], rest); this.n = 1; } }
class Sum extends A { constructor(...rest) { super(...rest); this.s = this.a + this.b; } }
class Priv extends A { #p = 5; constructor(...rest) { super(...rest); this.q = this.#p; } get p() { return this.#p; } }
class Dflt extends A { constructor(x = 3, ...rest) { super(x, ...rest); this.x = x; } }
class Lit extends A { constructor(...rest) { super('s', ...rest); this.k = 'k'; } }
class Extra extends A { constructor(...rest) { super(1, 2, ...rest); this.k = null; } }
const kinds = { All, Only, Tail, Head, Mid, Two, Deep, Deeper, Impl, ImplF, Args, Args1, ArgsW, Zero, Write, Reassign, Keep, Len, Item, Nested, Sum, Priv, Dflt, Lit, Extra };
function make0(C) { return new C(); } function make1(C, a) { return new C(a); } function make2(C, a, b) { return new C(a, b); } function make5(C, a, b, c, d, e) { return new C(a, b, c, d, e); }
const run = {};
for (const k in kinds) run[k] = new Function('C', 'n', 'let r; for (let i = 0; i < n; i++) { r = [new C(), new C(i), new C(i, 2), new C(i, 2, 3), new C(i, "b", { q: i }, 4, 5)]; } return r;');
function all(n) { for (const k in kinds) log(k, run[k](kinds[k], n)); }
all(3); all(400); all(3000);
log(make0(All), make1(All, 1), make2(All, 1, 2), make5(Tail, 1, 2, 3, 4, 5));
log(new All(1, 2) instanceof A, Object.keys(new Deeper(1, 2, 3)).join(), new Priv(1, 2).p);
// The parent changes under a compiled constructor.
function hot(C, n) { let r; for (let i = 0; i < n; i++) r = new C(i, 2, 3); return r; }
hot(All, 5000);
class Other { constructor(a) { this.other = a; } }
Object.setPrototypeOf(All, Other); log(hot(All, 10)); Object.setPrototypeOf(All, A); log(hot(All, 10));
// A setter appears where a property was stored.
Object.defineProperty(A.prototype, 'a', { set(v) { this.hidden = v; }, configurable: true }); log(hot(All, 10)); delete A.prototype.a; log(hot(All, 10));
// Iteration of an Array changes: a spread sees it, passing on implicitly does not.
hot(All, 5000); hot(Args, 5000); hot(Impl, 5000); hot(Head, 5000);
const it = Array.prototype[Symbol.iterator], ip = Object.getPrototypeOf([][Symbol.iterator]()), next = ip.next;
Array.prototype[Symbol.iterator] = function* () { for (let i = this.length - 1; i >= 0; i--) yield this[i]; };
log(hot(All, 10), hot(Args, 10), hot(Impl, 10), hot(Head, 10));
Array.prototype[Symbol.iterator] = it; log(hot(All, 10), hot(Args, 10), hot(Head, 10));
let calls = 0; ip.next = function () { calls++; return next.call(this); };
const seen = [hot(All, 10), hot(Args, 10), hot(Head, 10)]; ip.next = next; log(seen, calls);
hot(All, 5000); log(hot(All, 10));
delete ip.next; let err; try { hot(All, 1); } catch (e) { err = e.constructor.name; } ip.next = next; log(err); log(hot(All, 10), hot(Deep, 10));
class Boom { constructor(a) { if (a === 77) throw new Error('boom ' + a); this.a = a; } } class Sub extends Boom { constructor(...x) { super(...x); this.s = 1; } }
let caught = 0; for (let i = 0; i < 4000; i++) try { new Sub(i % 100); } catch (e) { caught++; } log(caught);
