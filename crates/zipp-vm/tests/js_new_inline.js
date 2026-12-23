// Constructions the optimizing tier builds in line (`Builder::inline_new`):
// each function below is run hot, then once with what its guards must notice.
// Prints `ok`.
const N = typeof SHORT === 'number' ? 60 : 3000;
const bad = [];
function check(name, got, want) {
  if (got !== want) bad.push(`${name}: ${got}, want ${want}`);
}
// The instance as text: its class, its own keys in order, their values.
function show(o) {
  if (o === null || typeof o !== 'object') return typeof o === 'function' ? `fn(${o()})` : typeof o === 'string' ? JSON.stringify(o) : Object.is(o, -0) ? '-0' : String(o);
  if (Array.isArray(o)) return `[${o.map(show).join()}]`;
  const p = Object.getPrototypeOf(o);
  const name = p === Object.prototype ? '' : p.constructor.name;
  return `${name}{${Reflect.ownKeys(o).map(k => `${String(k)}:${show(o[k])}`).join()}}`;
}
// `f(i)` for i below N, then `last` runs and the results of the final calls.
function hot(name, f, want, last) {
  let r;
  for (let i = N - 3; i >= 3; i--) f(i);
  for (let i = 0; i < 3; i++) r = f(i);
  for (let i = 0; i < 40; i++) r = f(7);
  check(name, show(r), want);
  if (last) last(f);
}

// ── plain bodies ──
class Two { constructor(a, b) { this.a = a; this.b = b; } }
hot('two', i => new Two(i, 'x'), 'Two{a:7,b:"x"}');
class Dflt { constructor(a, b = 4, c = a + 1) { this.a = a; this.b = b; this.c = c; } }
hot('default given', i => new Dflt(i, 5, 6), 'Dflt{a:7,b:5,c:6}');
hot('default missing', i => new Dflt(i), 'Dflt{a:7,b:4,c:8}', f => {
  check('default of a double', show(f(0.5)), 'Dflt{a:0.5,b:4,c:1.5}');
  check('default of a string', show(f('q')), 'Dflt{a:"q",b:4,c:"q1"}');
});
hot('default undefined', i => new Dflt(i, undefined, null), 'Dflt{a:7,b:4,c:null}');
class Lits { constructor(x) { this.l = []; this.o = {}; this.p = [x, x + 1]; this.n = null; this.t = true; this.f = 1.5; } }
hot('literals', i => new Lits(i), 'Lits{l:[],o:{},p:[7,8],n:null,t:true,f:1.5}', f => {
  const a = f(1), b = f(1);
  a.l.push(9); a.o.z = 1;
  check('own literals', show(b), 'Lits{l:[],o:{},p:[1,2],n:null,t:true,f:1.5}');
  check('literals written', show(a), 'Lits{l:[9],o:{z:1},p:[1,2],n:null,t:true,f:1.5}');
});
class Obj { constructor(x) { this.o = { x, y: { z: x } }; } }
hot('object literal', i => new Obj(i), 'Obj{o:{x:7,y:{z:7}}}');
class From { constructor(o) { this.x = o.x; this.y = o.y; this.n = o.name; } }
{
  const src = { x: 1, y: 2, name: 'n' };
  hot('from object', () => new From(src), 'From{x:1,y:2,n:"n"}', f => {
    check('from another shape', show(new From({ y: 1 })), 'From{x:undefined,y:1,n:undefined}');
  });
  const get = o => new From(o);
  for (let i = 0; i < N; i++) get(src);
  let reads = 0;
  check('from a getter', show(get({ get x() { reads++; return 5; }, y: 2, name: 3 })), 'From{x:5,y:2,n:3}');
  check('getter once', reads, 1);
  let threw = '';
  try { get(null); } catch (e) { threw = e.constructor.name; }
  check('from null', threw, 'TypeError');
}
class Rewrite { constructor(x) { this.a = x; this.b = this.a + 1; this.a = this.b * 2; } }
hot('reads itself', i => new Rewrite(i), 'Rewrite{a:16,b:8}');
class Branch { constructor(x) { if (x > 5) { this.a = x; this.k = 'big'; } else { this.a = 0.5; this.k = 'small'; } this.z = this.a; } }
hot('branch', i => new Branch(i), 'Branch{a:7,k:"big",z:7}', f => check('branch small', show(f(2)), 'Branch{a:0.5,k:"small",z:0.5}'));
class Uneven { constructor(x) { if (x > 5) this.a = x; this.b = 1; } }
hot('keys on one side', i => new Uneven(i), 'Uneven{a:7,b:1}', f => check('keys on the other', show(f(2)), 'Uneven{b:1}'));
class Logic { constructor(x) { this.a = x || 'none'; this.b = x ?? 'nil'; this.c = x && x > 3; this.d = !x; } }
hot('logic', i => new Logic(i), 'Logic{a:7,b:7,c:true,d:false}', f => {
  check('logic 0', show(f(0)), 'Logic{a:"none",b:0,c:0,d:true}');
  check('logic undefined', show(f(undefined)), 'Logic{a:"none",b:"nil",c:undefined,d:true}');
});
class Sums { constructor(x, y) { this.s = x + y; this.d = x - y; this.m = x * y; this.r = Math.max(x, y); this.h = (x * 31 + y) | 0; } }
hot('arithmetic', i => new Sums(i, 2), 'Sums{s:9,d:5,m:14,r:7,h:219}', f => {
  check('overflow', show(new Sums(2147483647, 1)), 'Sums{s:2147483648,d:2147483646,m:2147483647,r:2147483647,h:2147483618}');
  check('strings', show(new Sums('3', 2)), 'Sums{s:"32",d:1,m:6,r:3,h:95}');
  check('doubles', show(new Sums(-0, 0)), 'Sums{s:0,d:-0,m:-0,r:0,h:0}');
});

// ── methods, chains, fields ──
class Init { constructor(x) { this.init(x); this.done = true; } init(x) { this.a = x; this.reset(); } reset() { this.l = []; this.n = 0; } }
hot('methods', i => new Init(i), 'Init{a:7,l:[],n:0,done:true}', f => {
  Init.prototype.reset = function () { this.l = 'other'; };
  check('method replaced', show(f(7)), 'Init{a:7,l:"other",done:true}');
});
class Base { constructor(x) { this.a = x; } who() { return 'base'; } }
class Mid extends Base { m = [1]; constructor(x, y) { super(x + 1); this.y = y; } }
class Leaf extends Mid { k = 'leaf'; who() { return 'leaf' + super.who(); } }
hot('chain', i => new Leaf(i, 2), 'Leaf{a:8,m:[1],y:2,k:"leaf"}', f => {
  const v = f(1);
  check('chain is', v instanceof Base && v instanceof Mid && v.constructor === Leaf, true);
  check('chain method', v.who(), 'leafbase');
});
class Over extends Base { constructor(x) { super(x); this.setup(); } setup() { this.z = 1; } }
class Over2 extends Over { setup() { this.w = 2; } }
hot('override', i => new Over2(i), 'Over2{a:7,w:2}');
hot('no override', i => new Over(i), 'Over{a:7,z:1}');
class Fields { a = 1; b = this.a + 1; c = [this.b]; d; }
hot('fields', () => new Fields(), 'Fields{a:1,b:2,c:[2],d:undefined}');
class Shadow extends Base { a = 'mine'; constructor(x) { super(x); this.b = this.a; } }
hot('field over a parent key', i => new Shadow(i), 'Shadow{a:"mine",b:"mine"}');
class Abstract { constructor(x) { if (new.target === Abstract) throw new TypeError('abstract'); this.x = x; } }
class Concrete extends Abstract { constructor(x) { super(x); this.y = 1; } }
hot('abstract', i => new Concrete(i), 'Concrete{x:7,y:1}', () => {
  const f = () => new Abstract(1);
  let n = 0;
  for (let i = 0; i < 200; i++) try { f(); } catch (e) { if (e.message === 'abstract') n++; }
  check('abstract throws', n, 200);
});
class Range { constructor(lo, hi) { if (typeof lo !== 'number') throw new TypeError('lo: ' + lo); if (hi < lo) throw new RangeError(`${hi} < ${lo}`); this.lo = lo; this.hi = hi; } }
hot('validated', i => new Range(i, 5000), 'Range{lo:7,hi:5000}', f => {
  const say = g => { try { return show(g()); } catch (e) { return `${e.name}: ${e.message}`; } };
  check('range error', say(() => f(5001)), 'RangeError: 5000 < 5001');
  check('type error', say(() => f('z')), 'TypeError: lo: z');
  check('fine after', say(() => f(3)), 'Range{lo:3,hi:5000}');
});
class Ret { constructor(x) { this.a = x; if (x === 3) return { other: x }; } }
hot('returns', i => new Ret(i), 'Ret{a:7}', f => check('returned object', show(f(3)), '{other:3}'));

// ── one inside another ──
class Pt { constructor(x, y) { this.x = x; this.y = y; } }
class Box { constructor(x) { this.lo = new Pt(x, 0); this.hi = new Pt(x + 1, 0.5); } }
hot('nested', i => new Box(i), 'Box{lo:Pt{x:7,y:0},hi:Pt{x:8,y:0.5}}');
class Vec { constructor(x, y) { this.x = x; this.y = y; } add(o) { return new Vec(this.x + o.x, this.y + o.y); } scale(k) { return new Vec(this.x * k, this.y * k); } len2() { return this.x * this.x + this.y * this.y; } }
hot('returned by a method', i => new Vec(i, 1).add(new Vec(1, i)).scale(2), 'Vec{x:16,y:16}');
{
  const sum = n => { let v = new Vec(0, 0); const d = new Vec(1, 0.5); for (let i = 0; i < n; i++) v = v.add(d); return v; };
  for (let i = 0; i < 20; i++) sum(N);
  check('in a loop', show(sum(1000)), 'Vec{x:1000,y:500}');
}
const make = x => ({ w: new Pt(x, [x]) });
hot('inside a literal', i => make(i), '{w:Pt{x:7,y:[7]}}');
class Node1 { constructor(v, next) { this.v = v; this.next = next; } }
{
  const list = n => { let h = null; for (let i = 0; i < n; i++) h = new Node1(i, h); return h; };
  for (let i = 0; i < 20; i++) list(100);
  let s = 0, k = 0;
  for (let n = list(N * 4); n; n = n.next) { s += n.v; k++; }
  check('list', s, (N * 4) * (N * 4 - 1) / 2);
  check('list length', k, N * 4);
}
class Tree { constructor(d) { this.d = d; this.l = d > 0 ? new Tree(d - 1) : null; this.r = d > 0 ? new Tree(d - 1) : null; } }
{
  const size = t => t === null ? 0 : 1 + size(t.l) + size(t.r);
  let t;
  for (let i = 0; i < 30; i++) t = new Tree(6);
  check('constructs itself', size(t), 127);
}

// ── `this` handed on ──
class Child { constructor(owner, i) { this.owner = owner; this.i = i; } }
class Owner { constructor(i) { this.name = 'o' + i; this.child = new Child(this, i); this.end = 1; } }
{
  const f = i => new Owner(i);
  let r;
  for (let i = 0; i < N; i++) r = f(i);
  check('child of this', r.child.owner === r && r.child.i === N - 1 && r.name === 'o' + (N - 1) && r.end === 1, true);
}
class Cb { constructor(x) { this.x = x; this.f = () => this.x; this.g = () => this.y; this.y = x + 1; } }
{
  const f = i => new Cb(i);
  let r;
  for (let i = 0; i < N; i++) r = f(i);
  check('arrows', `${r.f()} ${r.g()}`, `${N - 1} ${N}`);
  r.x = 'moved';
  check('arrow sees a write', r.f(), 'moved');
  check('arrow keys', Object.keys(r).join(), 'x,f,g,y');
}
class Self { constructor(x) { this.me = this; this.x = x; this.y = this.me.x; this.l = [this]; this.z = this.l[0].x; this.o = { t: this }; this.w = this.o.t.x; } }
{
  const f = i => new Self(i);
  let r;
  for (let i = 0; i < N; i++) r = f(i);
  check('holds itself', r.me === r && r.y === N - 1 && r.z === N - 1 && r.w === N - 1 && r.l[0] === r, true);
}
class Depth { constructor(p) { this.p = p; this.d = p ? p.d + 1 : 0; this.root = p ? p.root : this; } }
{
  let r = null;
  for (let i = 0; i < N; i++) r = new Depth(i % 50 ? r : null);
  check('depth', r.d, (N - 1) % 50);
  check('root', r.root.d === 0 && r.root.root === r.root, true);
}

// ── effects that must happen once ──
let count = 0;
class Counted { constructor(x) { this.id = ++count; this.x = x; } }
{
  const f = i => new Counted(i);
  let r;
  for (let i = 0; i < N; i++) r = f(i);
  check('module counter', r.id === N && count === N, true);
}
let last = null, total = 0;
class Tracked { constructor(x) { this.prev = last; last = this; total += x; this.l = [total]; this.t = total; } }
{
  const f = i => new Tracked(i);
  let r, q;
  for (let i = 0; i < N; i++) { q = r; r = f(i); }
  check('writes itself to a variable', last === r && r.prev === q && q.prev.prev !== null, true);
  check('reads its write', r.t === N * (N - 1) / 2 && r.l[0] === r.t && total === r.t, true);
  f('s');
  check('writes a string', last.t, N * (N - 1) / 2 + 's');
}
let made = 0;
class Inner { constructor() { this.i = ++made; } }
class Outer { constructor(x) { this.a = new Inner(); if (x & 1) { made += 10; this.k = 'odd'; } else { made++; this.k = 'even'; } this.b = new Inner(); } }
{
  const f = i => new Outer(i);
  let r, want = 0;
  for (let i = 0; i < N; i++) { r = f(i); want += i & 1 ? 12 : 3; }
  check('writes on each branch', made, want);
  check('inner ids', r.b.i === want && r.a.i === want - (r.k === 'odd' ? 11 : 2), true);
  const make = () => { const o = new Inner(); return [o.i, new Inner().i]; };
  made = 0;
  for (let i = 0; i < N; i++) make();
  check('inside another function', made, 2 * N);
}
function later() { return new Early(); }
{
  let e = '';
  for (let i = 0; i < 100; i++) try { later(); } catch (x) { e = x.name; }
  check('before its declaration', e, 'ReferenceError');
}
class Early { constructor() { tdz = 1; this.z = 1; } }
{
  let n = 0;
  for (let i = 0; i < N; i++) try { later(); } catch (x) { n += x instanceof ReferenceError; }
  check('writes before the declaration', n, N);
}
let tdz = 0;
for (let i = 0; i < N; i++) later();
check('writes after it', tdz, 1);
class Static { static n = 0; constructor(x) { this.id = Static.n++; this.x = x | 0; } }
{
  const f = i => new Static(i);
  let r;
  for (let i = 0; i < N; i++) r = f(i);
  f('x');
  check('static counter', r.id === N - 1 && Static.n === N + 1, true);
}
const seen = [];
class Pushes { constructor(x) { this.x = x; seen.push(x); this.n = seen.length; } }
{
  const f = i => new Pushes(i);
  let r;
  for (let i = 0; i < N; i++) r = f(i);
  check('pushes once', r.n === N && seen.length === N, true);
}
class Writes { constructor(o) { this.x = o.v; o.v = this.x + 1; this.y = o.v; } }
{
  const o = { v: 0 }, f = () => new Writes(o);
  let r;
  for (let i = 0; i < N; i++) r = f();
  check('writes an argument', r.x === N - 1 && r.y === N && o.v === N, true);
}

// ── collections, plain functions ──
class Colls { constructor(x) { this.m = new Map(); this.s = new Set(); this.x = x; } }
{
  const f = i => new Colls(i);
  let r, q;
  for (let i = 0; i < N; i++) { q = r; r = f(i); }
  r.m.set('a', 1); r.s.add(2);
  check('collections', r.m.size + r.s.size + q.m.size + q.s.size, 2);
}
function Old(x) { this.a = x; this.l = []; this.k = 's'; }
Old.prototype.get = function () { return this.a; };
hot('function', i => new Old(i), 'Old{a:7,l:[],k:"s"}', f => {
  check('function method', f(5).get(), 5);
  Old.prototype = { constructor: { name: 'New' }, get() { return 'new'; } };
  const v = f(5);
  check('prototype replaced', v.get(), 'new');
  check('prototype is', Object.getPrototypeOf(v) === Old.prototype, true);
});

// ── what the guards must notice ──
class Setter { constructor(x) { this.a = x; this.b = 1; } }
hot('before a setter', i => new Setter(i), 'Setter{a:7,b:1}', f => {
  let got = 0;
  Object.defineProperty(Setter.prototype, 'a', { set(v) { got = v; }, get() { return 'acc'; }, configurable: true });
  const v = f(9);
  check('setter ran', got, 9);
  check('setter keys', Object.keys(v).join(), 'b');
  delete Setter.prototype.a;
  check('setter gone', show(f(9)), 'Setter{a:9,b:1}');
});
class Proto2 { constructor(x) { this.q1 = x; } }
class Kid2 extends Proto2 { constructor(x) { super(x); this.q2 = x; } }
hot('before a setter up the chain', i => new Kid2(i), 'Kid2{q1:7,q2:7}', f => {
  Object.defineProperty(Object.prototype, 'q2', { set(v) { this.q3 = v; }, configurable: true });
  check('setter on Object.prototype', show(f(1)), 'Kid2{q1:1,q3:1}');
  delete Object.prototype.q2;
  check('and gone', show(f(1)), 'Kid2{q1:1,q2:1}');
});
class PA { constructor(x) { this.a = x; } }
class PB { constructor(x) { this.b = x; } }
class PC extends PA { constructor(x) { super(x); this.c = 1; } }
hot('before a new parent', i => new PC(i), 'PC{a:7,c:1}', f => {
  Object.setPrototypeOf(PC, PB);
  check('new parent', show(f(7)), 'PC{b:7,c:1}');
});
{
  const f = (C, x) => new C(x);
  for (let i = 0; i < N; i++) f(PA, i);
  check('another class', show(f(PB, 1)), 'PB{b:1}');
  check('and back', show(f(PA, 1)), 'PA{a:1}');
  let threw = 0;
  for (const c of [null, 5, () => 1]) try { f(c, 1); } catch (e) { threw += e instanceof TypeError; }
  check('not constructors', threw, 3);
  check('bound', show(f(PA.bind(null, 4))), 'PA{a:4}');
  check('proxy', show(f(new Proxy(PA, {}), 2)), 'PA{a:2}');
}
// Instances share a shape with ones the interpreter makes.
{
  const f = i => new Two(i, i);
  let s = 0;
  for (let i = 0; i < N; i++) { const o = i % 3 ? f(i) : Reflect.construct(Two, [i, i]); s += o.a + o.b; }
  check('one shape', s, N * (N - 1));
  const o = f(1);
  o.c = 2; delete o.a;
  check('grows and shrinks', show(o), 'Two{b:1,c:2}');
  check('frozen', Object.isFrozen(Object.freeze(f(2))), true);
}
// Many survive collections made while they are.
{
  const keep = [];
  for (let i = 0; i < N * 10; i++) { const b = new Box(i); if (i % 7 === 0) keep.push(b); }
  let s = 0;
  for (const b of keep) s += b.hi.x - b.lo.x + b.hi.y;
  check('kept', s, keep.length * 1.5);
}
var shown = 0;
// What runs after a write that is held back sees it: a function, an arrow, a
// getter or a method that reads the variable the constructor has just changed.
{
  const tag = () => made, twice = function () { return made * 2; };
  class H { get k() { return made; } m() { return made * 3; } }
  const h = new H();
  class A { constructor() { this.id = ++made; this.t = tag(); } }
  class B { constructor() { this.id = ++made; this.t = twice(); } }
  class C { constructor() { this.id = ++made; this.t = h.k; } }
  class D { constructor() { this.id = ++made; this.t = h.m(); } }
  class E { constructor() { this.id = ++made; this.t = this.r(); } r() { return this.q(); } q() { return tag(); } }
  class F { constructor() { this.id = ++shown; this.t = globalThis.shown; } }
  const loops = [
    [1, () => { for (let i = 0; i < N; i++) { const o = new A(); if (o.t !== o.id) return i; } }],
    [2, () => { for (let i = 0; i < N; i++) { const o = new B(); if (o.t !== o.id * 2) return i; } }],
    [3, () => { for (let i = 0; i < N; i++) { const o = new C(); if (o.t !== o.id) return i; } }],
    [4, () => { for (let i = 0; i < N; i++) { const o = new D(); if (o.t !== o.id * 3) return i; } }],
    [5, () => { for (let i = 0; i < N; i++) { const o = new E(); if (o.t !== o.id) return i; } }],
    [6, () => { for (let i = 0; i < N; i++) { const o = new F(); if (o.t !== o.id) return i; } }],
  ];
  for (const [n, f] of loops) check('sees the write ' + n, f(), undefined);
}
// The same with a getter that is found among many shapes.
{
  const make = i => { const C = class { get k() { return made; } }; const o = new C(); o['z' + i] = 1; return o; };
  const getters = [], plain = [];
  for (let i = 0; i < 40; i++) getters.push(make(i));
  for (let i = 0; i < 12; i++) plain.push({ ['a' + i]: 1, k: 7 });
  class A { constructor(o) { this.id = ++made; this.t = o.k; } }
  const f = (list, want) => {
    for (let i = 0; i < N; i++) { const o = new A(list[i % list.length]); if (o.t !== (want || o.id)) return i; }
  };
  for (const [list, want] of [[plain, 7], [getters], [getters.slice(0, 3)], [plain, 7], [getters]]) check('among shapes', f(list, want), undefined);
}
console.log(bad.length ? bad.join('\n') : 'ok');
