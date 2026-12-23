// Constructors read as one straight body (`ctor_flat`): `new` of a class
// with a parent makes the finished instance when nothing in the chain runs
// user code. Everything the bodies would have done must still be seen.
let failures = 0;
function check(name, got, want) {
  if (got !== want) { failures++; console.log("FAIL " + name + ": got " + got + ", want " + want); }
}
const show = (o) => Object.keys(o).map((k) => k + "=" + String(o[k])).join(",");
const SHORT_RUN = typeof SHORT !== "undefined";
const N = SHORT_RUN ? 120 : 600;
// The last `i` is 599 in every mode.
function times(f) { let r; for (let i = 600 - N; i < 600; i++) r = f(i); return r; }

// Fields and stores in every position.
class Empty {}
class Field { a = 1; }
class Store { constructor(x) { this.a = x; } }
class Both { a = 1; constructor(x) { this.b = x; } }
class OnEmpty extends Empty { constructor(x) { super(); this.q = x; } }
class OnField extends Field { constructor(x) { super(); this.q = x; } }
class OnStore extends Store { constructor(x) { super(x); this.q = x + 1; } }
class Bare extends Store {}
class BareFields extends Store { z = 4; w = null; u; }
class OnBoth extends Both { z = 4; constructor(x) { super(x * 2); this.q = x; } }
class Three extends OnStore { constructor(x, y) { super(x); this.r = y; } }
class Deep extends BareFields { d = true; }
class Name extends Store { kind = "name"; constructor(x) { super("s"); this.t = "t"; this.n = x; } }
check("OnEmpty", times((i) => show(new OnEmpty(i))), "q=599");
check("OnField", times((i) => show(new OnField(i))), "a=1,q=599");
check("OnStore", times((i) => show(new OnStore(i))), "a=599,q=600");
check("Bare", times((i) => show(new Bare(i, 7))), "a=599");
check("BareFields", times((i) => show(new BareFields(i))), "a=599,z=4,w=null,u=undefined");
check("OnBoth", times((i) => show(new OnBoth(i))), "a=1,b=1198,z=4,q=599");
check("Three", times((i) => show(new Three(i, "y"))), "a=599,q=600,r=y");
check("Three short", times((i) => show(new Three(i))), "a=599,q=600,r=undefined");
check("Deep", times((i) => show(new Deep(i))), "a=599,z=4,w=null,u=undefined,d=true");
check("Name", times((i) => show(new Name(i))), "a=s,kind=name,t=t,n=599");
check("no argument", times(() => show(new OnStore())), "a=undefined,q=NaN");
check("string argument", times((i) => show(new OnStore("v" + i))), "a=v599,q=v5991");

// The same name at two levels is one property, where the parent put it.
class Again extends Both { b = "field"; a; constructor(x) { super(x); this.b2 = this.b; this.a = 9; } }
check("Again", times((i) => show(new Again(i))), "a=9,b=field,b2=field");

// Identity, class and prototype of what is made.
times((i) => {
  const o = new Three(i, 0);
  if (!(o instanceof Three && o instanceof OnStore && o instanceof Store)) check("instanceof", false, true);
  if (Object.getPrototypeOf(o) !== Three.prototype || o.constructor !== Three) check("prototype", false, true);
  const d = Object.getOwnPropertyDescriptor(o, "q");
  if (!(d.writable && d.enumerable && d.configurable)) check("descriptor", false, true);
});

// new.target: an abstract base, and a class that asks what it is.
class Abstract { constructor(x) { if (new.target === Abstract) throw new TypeError("abstract"); this.x = x; } }
class Concrete extends Abstract { constructor(x) { super(x); this.c = 1; } }
check("Concrete", times((i) => show(new Concrete(i))), "x=599,c=1");
let threw = 0;
times((i) => { try { new Abstract(i); } catch (e) { threw += e instanceof TypeError; } });
check("Abstract", threw, N);
class Which { constructor() { if (new.target !== Which) this.sub = 1; else this.own = 1; } }
class Sub extends Which {}
check("Which", times(() => show(new Which())), "own=1");
check("Sub", times(() => show(new Sub())), "sub=1");
check("Reflect.construct", times(() => show(Reflect.construct(Which, [], Sub))), "sub=1");
check("Reflect proto", Reflect.construct(OnStore, [1], Bare) instanceof Bare, true);

// Conversions and arithmetic in the arguments keep their meaning.
let calls = 0;
const odd = { valueOf() { calls++; return 5; } };
check("valueOf", times((i) => show(new OnStore(i === 599 ? odd : i))).endsWith("q=6"), true);
check("valueOf once", calls, 1);
class Arith extends Store { constructor(x, y) { super(x * y - 1); this.m = (x | 0) + (y >>> 1); this.d = x / y; } }
check("Arith", times((i) => show(new Arith(i, 4))), "a=2395,m=601,d=149.75");
check("Arith text", times(() => show(new Arith("6", 4))), "a=23,m=8,d=1.5");
check("Arith -0", times(() => Object.is(new Arith(-0, 1).d, -0)), true);

// One class expression, several parents: each `new` runs its own parent.
const mix = (Base, tag) => class extends Base { constructor(x) { super(x); this.tag = tag; } };
const plain = (Base) => class extends Base { m = 1; };
const MixA = mix(Store, "A"), MixB = mix(Both, "B"), PlA = plain(Store), PlB = plain(Both);
check("mix", times((i) => show(new MixA(i)) + ";" + show(new MixB(i)) + ";" + show(new PlA(i)) + ";" + show(new PlB(i))),
  "a=599,tag=A;a=1,b=599,tag=B;a=599,m=1;a=1,b=599,m=1");
const many = [];
for (let k = 0; k < 80; k++) many.push(mix(k & 1 ? Store : Both, k));
check("many", times((i) => { const C = many[i % 80]; return show(new C(i)) === (i % 80 & 1 ? `a=${i},tag=${i % 80}` : `a=1,b=${i},tag=${i % 80}`); }), true);

// Changes to the chain after the instances were made the fast way.
function make(C, x) { let o; for (let i = 0; i < N; i++) o = new C(x); return o; }
class P1 { constructor(x) { this.a = x; } }
class C1 extends P1 { constructor(x) { super(x); this.b = 2; } }
check("before setter", show(make(C1, 1)), "a=1,b=2");
let seen = 0;
Object.defineProperty(P1.prototype, "b", { set(v) { seen += v; }, get() { return "got"; }, configurable: true });
check("setter", show(make(C1, 1)) + ";" + new C1(1).b, "a=1;got");
check("setter calls", seen, 2 * (N + 1));
delete P1.prototype.b;
check("setter gone", show(make(C1, 1)), "a=1,b=2");
Object.defineProperty(Object.prototype, "a", { value: 0, writable: false, configurable: true });
let refused = 0;
for (let i = 0; i < N; i++) try { new C1(1); } catch (e) { refused += e instanceof TypeError; }
check("read-only", refused, N);
delete Object.prototype.a;
check("read-only gone", show(make(C1, 3)), "a=3,b=2");

class P2 { constructor(x) { this.a = x; } }
class P3 { constructor(x) { this.other = x; } }
class C2 extends P2 { constructor(x) { super(x); this.b = 2; } }
class C3 extends P2 {}
check("parent", show(make(C2, 1)) + ";" + show(make(C3, 1)), "a=1,b=2;a=1");
Object.setPrototypeOf(C2, P3);
Object.setPrototypeOf(C3, P3);
check("parent swapped", show(make(C2, 1)) + ";" + show(make(C3, 1)), "other=1,b=2;other=1");
Object.setPrototypeOf(C2, function () {}.bind());
let notCtor = 0;
Object.setPrototypeOf(C2, Object.create(null));
for (let i = 0; i < 20; i++) try { new C2(1); } catch (e) { notCtor += e instanceof TypeError; }
check("parent not a constructor", notCtor, 20);
Object.setPrototypeOf(C2, P2);
check("parent back", show(make(C2, 1)), "a=1,b=2");
class C4 extends P2 { constructor(x) { super(x); this.b = 2; } }
make(C4, 1);
Object.setPrototypeOf(C4.prototype, { set b(v) { this.viaSet = v; } });
check("prototype swapped", show(make(C4, 1)), "a=1,viaSet=2");
Object.freeze(C3.prototype);
check("frozen prototype", show(make(C3, 1)), "other=1");

// Bodies this must leave alone.
class Early extends Store { constructor(x) { if (x === 1) { super(x); return; } super(2); this.e = x; } }
check("two super calls", times((i) => show(new Early(i % 2))), "a=1");
class NoSuper extends Store { constructor(x) { if (x) super(x); } }
let unbound = 0;
for (let i = 0; i < 40; i++) try { new NoSuper(i % 2); } catch (e) { unbound += e instanceof ReferenceError; }
check("no super call", unbound, 20);
class Before extends Store { constructor(x) { try { this.a; } catch (e) { x = e.name; } super(x); } }
check("this before super", times((i) => show(new Before(i))), "a=ReferenceError");
class Gives { constructor(x) { return { given: x }; } }
class Takes extends Gives { f = 1; constructor(x) { super(x); this.t = 2; } }
check("parent returns an object", times((i) => show(new Takes(i))), "given=599,f=1,t=2");
class Returns extends Store { constructor(x) { super(x); return x & 1 ? { r: x } : undefined; } }
check("returns", times((i) => show(new Returns(i))), "r=599");
class Secret extends Store { #p = 3; constructor(x) { super(x); this.s = this.#p; } has(o) { return #p in o; } }
class OnSecret extends Secret { constructor(x) { super(x); this.o = 1; } }
check("private", times((i) => show(new OnSecret(i)) + new Secret(1).has(new OnSecret(1))), "a=599,s=3,o=1true");
class Accessor { set v(x) { this.stored = x * 2; } }
class Uses extends Accessor { constructor(x) { super(); this.v = x; } }
class Hides extends Accessor { v = 1; }
check("inherited setter", times((i) => show(new Uses(i))), "stored=1198");
check("field over a setter", times(() => show(new Hides())), "v=1");
class Calls extends Store { constructor(x) { super(x); this.init(); } init() { this.i = this.a + 1; } }
check("method", times((i) => show(new Calls(i))), "a=599,i=600");
class Arr extends Array { constructor() { super(); this.tag = 1; } }
check("built-in parent", times(() => { const a = new Arr(); a.push(1); return a.length + a.tag; }), 2);
function Old(x) { this.a = x; }
class OnOld extends Old { constructor(x) { super(x); this.b = 1; } }
check("function parent", times((i) => show(new OnOld(i))), "a=599,b=1");

// Many live instances through collections, a loop and a recursion.
const kept = [];
for (let i = 0; i < (SHORT_RUN ? 2000 : 30000); i++) { const o = new Name("n" + i); if (i % 97 === 0) kept.push(o); }
check("kept", kept.every((o, k) => o.n === "n" + k * 97 && o.kind === "name" && o.a === "s"), true);
class Tree extends Store { constructor(d, l, r) { super(d); this.l = l; this.r = r; } }
const tree = (d) => d === 0 ? new Tree(0, null, null) : new Tree(d, tree(d - 1), tree(d - 1));
const count = (t) => t === null ? 0 : 1 + count(t.l) + count(t.r);
check("tree", count(tree(SHORT_RUN ? 7 : 12)), SHORT_RUN ? 255 : 8191);

console.log(failures === 0 ? "ok" : failures + " failures");
