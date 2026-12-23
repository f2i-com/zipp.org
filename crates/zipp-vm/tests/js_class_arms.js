// Run by js_class_arms.rs.
// Class methods, getters and setters that differ per receiver, `super`
// members, and what changes them while the loops that use them run.
const out = [];
const put = (n, v) => out.push(n + ': ' + v);
class S {
  constructor(v) { this._v = v | 0; }
  area() { return this._v + 1; }
  self() { return this; }
  add(a, b = 2) { return this._v + a + b; }
  get v() { return this._v; }
  set v(x) { this._v = x | 0; }
  get kind() { return 's'; }
}
class A extends S { area() { return super.area() * 3; } get kind() { return 'a' + super.kind; } }
class B extends S {
  constructor(v) { super(v); this.side = v * 2; }
  area() { return super.area() * 4 + this.side; }
  add(a) { return a - this.side; }
  get v() { return super.v * 2; }
  set v(x) { super.v = x; }
}
class C extends S { area() { return super.area() + 0.5; } get v() { return super.v; } set v(x) { super.v = x + 1; } }
class D extends B { area() { return 'd' + super.area(); } set v(x) { super.v = x * 2; } get v() { return super.v + 1; } get kind() { return 7; } }
const make = () => [new A(1), new B(2), new C(3), new D(4)];
function calls(o, n) { let t = ''; let s = 0; for (let i = 0; i < n; i++) { const r = o[i & 3].area(); if (typeof r === 'number') s += r; else t = r; } return s + t; }
function gets(o, n) { let s = 0; for (let i = 0; i < n; i++) s += o[i & 3].v; return s; }
function kinds(o, n) { let c = 0, last; for (let i = 0; i < n; i++) { last = o[i & 3].kind; c += typeof last === 'string' ? last.length : last; } return c + String(last); }
function sets(o, n) { let s = 0; for (let i = 0; i < n; i++) { const x = o[i & 3]; x.v = (i & 1023) - 7; s = (s + x._v) | 0; } return s; }
function trip(o, n) { let s = 0; for (let i = 0; i < n; i++) { const x = o[i & 3]; x.v = i; s = (s + x.v) | 0; } return s; }
function adds(o, n) { let s = 0; for (let i = 0; i < n; i++) s += o[i & 3].add(i & 7); return s; }
const all = (tag, o, n = 4000) => {
  for (const f of [calls, gets, kinds, sets, trip, adds]) {
    let r;
    try { r = f(o, n); } catch (e) { r = 'throws ' + e.name; }
    put(tag + '.' + f.name, r);
  }
};
const o = make();
for (let k = 0; k < 6; k++) all('warm' + k, o);
all('one', [o[1], o[1], o[1], o[1]]);
// receivers of other kinds
all('plain', [o[0], { v: 5, _v: 1, kind: 'p', area() { return this.v; }, add: (a) => a * 100 }, o[2], o[3]]);
all('string', [o[0], 'str', o[2], o[3]]);
all('missing', [o[0], {}, o[2], o[3]]);
all('undefined', [o[0], undefined, o[2], o[3]]);
all('back', o);
// values the setters convert
let log = 0;
function odd(o, xs, n) { let s = ''; for (let i = 0; i < n; i++) { const x = o[i & 3]; x.v = xs[i % xs.length]; s = String(x._v) + String(x.v); } return s; }
for (let k = 0; k < 4; k++) put('odd' + k, odd(o, [1, 2.5, '3', null, undefined, true, { valueOf() { log++; return 6; } }, -1e300, NaN], 3000) + ' ' + log);
try { odd(o, [1, Symbol('q')], 9); } catch (e) { put('symbol', e.name + ' ' + o.map((x) => x._v)); }
// a frozen and a sealed receiver, a read-only field
const f = make();
Object.freeze(f[1]); Object.seal(f[2]); Object.defineProperty(f[3], '_v', { writable: false });
for (let k = 0; k < 3; k++) all('frozen' + k, f);
put('frozen', f.map((x) => x._v));
// an own property that hides the class's
const own = make();
Object.defineProperty(own[1], 'v', { value: 40, writable: true, enumerable: true });
own[0].area = () => 1000;
for (let k = 0; k < 3; k++) all('own' + k, own);
put('ownkeys', own.map((x) => Object.keys(x)).join('|'));
// members replaced, removed and added while hot
const chg = make();
all('chg', chg);
S.prototype.area = function () { return this._v + 100; };
all('chg.super', chg);
C.prototype.area = function () { return -this._v; };
all('chg.own', chg);
delete A.prototype.area;
all('chg.deleted', chg);
Object.defineProperty(S.prototype, 'v', { get() { return this._v * 10; }, set(x) { this._v = x - 1; }, configurable: true });
all('chg.accessor', chg);
Object.defineProperty(S.prototype, 'v', { set(x) { this.w = x; } });
all('chg.setter', chg);
Object.defineProperty(S.prototype, 'v', { get: undefined, set: undefined, configurable: true });
all('chg.none', chg);
delete S.prototype.v;
all('chg.gone', chg);
put('chg.w', chg.map((x) => x.w + ' ' + x._v + ' ' + Object.keys(x)));
class S2 { area() { return 5; } get v() { return 6; } set v(x) { this.z = x; } get kind() { return 'two'; } add() { return 1; } }
Object.setPrototypeOf(B.prototype, S2.prototype);
all('chg.proto', chg);
// changed in the middle of one loop
class P { constructor(v) { this.x = v; } m() { return this.x; } get g() { return this.x; } set g(v) { this.x = v; } }
class Q extends P { m() { return super.m() + 1; } get g() { return super.g + 1; } set g(v) { super.g = v + 1; } }
class R extends P { m() { return super.m() + 2; } }
function mid(o, n, at, act) { let s = 0; for (let i = 0; i < n; i++) { if (i === at) act(); const x = o[i % 3]; s += x.m(); x.g = i & 15; s += x.g; } return s; }
const pq = [new P(1), new Q(2), new R(3)];
for (let k = 0; k < 4; k++) put('mid' + k, mid(pq, 3000, -1));
put('mid.m', mid(pq, 6000, 3001, () => { P.prototype.m = function () { return this.x * 2; }; }));
put('mid.q', mid(pq, 6000, 3001, () => { Q.prototype.m = function () { return 50; }; }));
put('mid.get', mid(pq, 6000, 3001, () => { Object.defineProperty(P.prototype, 'g', { get() { return 9; }, set(v) { this.x = v; }, configurable: true }); }));
put('mid.set', mid(pq, 6000, 3001, () => { Object.defineProperty(P.prototype, 'g', { get() { return this.x; }, set(v) { this.x = -v; }, configurable: true }); }));
put('mid.reproto', mid(pq, 6000, 3001, () => { Object.setPrototypeOf(R.prototype, { m() { return 3; }, get g() { return 4; }, set g(v) { this.x = v; } }); }));
try { put('mid.throw', mid(pq, 6000, 3001, () => { P.prototype.m = function () { if (this.x === 9) throw new RangeError('nine'); return 1; }; })); } catch (e) { put('mid.throw', e.name + e.message); }
// a class evaluated more than once: its `super` is each evaluation's own
const mk = (base) => class extends base { m() { return super.m() + 1; } get g() { return super.g + 1; } set g(v) { super.g = v; } };
class T1 { constructor() { this.x = 1; } m() { return 10; } get g() { return this.x; } set g(v) { this.x = v; } }
class T2 { constructor() { this.x = 2; } m() { return 20; } get g() { return -this.x; } set g(v) { this.x = v * 3; } }
const K1 = mk(T1), K2 = mk(T2), K3 = mk(K1);
const ks = [new K1(), new K2(), new K3()];
for (let k = 0; k < 4; k++) put('twice' + k, mid(ks, 3000, -1));
// static members through `super`, and accessors that call
class U { static m() { return this.n; } static get g() { return this.n; } static set g(v) { this.n = v; } }
class V extends U { static m() { return super.m() + 1; } static get g() { return super.g + 1; } static set g(v) { super.g = v; } }
U.n = 1; V.n = 2;
for (let k = 0; k < 3; k++) put('static' + k, mid([U, V, V], 3000, -1));
class W { #p = 1; get g() { return this.#p; } set g(v) { this.#p = v; } m() { return this.#p; } }
class X extends W { get g() { const a = super.g; return a + [1, 2].length; } set g(v) { if (v > 5) super.g = v; else super.g = 0; } m() { let t = 0; for (let i = 0; i < 3; i++) t += super.m(); return t; } }
for (let k = 0; k < 4; k++) put('busy' + k, mid([new W(), new X(), new X()], 3000, -1));
// a method that was only ever run for a compiled caller, then changes kind
class Y { constructor(v) { this.a = v; } t() { return this.a + 1; } }
class Z extends Y { t() { return super.t() * 2; } }
const yz = [new Y(1), new Z(2)];
function run(o, n) { let s = 0; for (let i = 0; i < n; i++) s += o[i & 1].t(); return s; }
for (let k = 0; k < 5; k++) put('leaf' + k, run(yz, 2000));
yz[0].a = 1.5; put('leaf.f', run(yz, 2000));
yz[1].a = 'q'; put('leaf.s', String(run(yz, 9)));
yz[1].a = 7n; try { run(yz, 2000); } catch (e) { put('leaf.big', e.name); }
yz[1].a = 1; put('leaf.i', run(yz, 2000));
// depth
class R0 { d(n) { return n === 0 ? 0 : this.d(n - 1) + 1; } }
class R1 extends R0 { d(n) { return super.d(n) + 1; } }
put('rec', (() => { const o = [new R0(), new R1()]; let s = 0; for (let i = 0; i < 400; i++) s += o[i & 1].d(20); return s; })());
try { new R1().d(1e6); } catch (e) { put('deep', e.name); }
console.log(out.join('\n'));
