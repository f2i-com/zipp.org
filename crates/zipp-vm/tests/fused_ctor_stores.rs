//! A constructor's stores, `this.ownerDocument = d; this.localName = l;
//! this.nodeType = t; this.parentNode = null; this[NEXT] = null; this[PREV] =
//! null`: appends to a new object, one after another.
//!
//! Each was a call of its own stub in compiled code: the stub looks the
//! store up in a table by shape, class and key, checks the class and the
//! chain are as they were, appends one value and moves the object to its
//! next shape. Six stores, six times that. Tier O now makes a run of two or
//! more such stores to `this` with nothing between them one check and one
//! commit (`Op::AddRun`): the class and the shape are looked up once, in a
//! table of proofs for the whole run; the values are stored in a row and the
//! shape, key list, lengths and version are set once, to what the last
//! store would have left. When the check fails nothing has changed, and the
//! stores run as they were built. `ZIPP_NO_ADD_RUN=1` turns it off.
//!
//! A run is proved for a class and a starting shape the way each store's
//! own slow path proves an append: the instance does not hold the key, no
//! class of its chain declares it, and no object past them has a setter or
//! a read-only property of that name. The proof holds while the class and
//! the chain are unchanged.
//!
//! With it, compiled code no longer checks `this` twice in one register
//! (`ZIPP_NO_THIS_CHECK_ELIDE=1`): after `super()` returned, every use of
//! `this` asked again whether it had.
//!
//! The symbols must be constants of another module, as in
//! `tests/const_key_literal.rs`.
//!
//! Asked here, with Node 24's answers: nodes four classes deep; one
//! constructor under forty classes and four starting shapes, some of which
//! answer a store themselves, and under six hundred (more proofs than the
//! table keeps); a setter in the chain from the start, added later and
//! taken away, on a parent class, on the class itself and on
//! `Object.prototype`, for names and for symbols; stores that must throw
//! (read-only up the chain, a getter with no setter, an object that takes
//! no more); `super()` returning another object, a proxy among them; an
//! instance that already holds the key, has an element, an attribute or a
//! deleted property; values of every kind; objects grown old before their
//! stores; more stores than a run holds, and an object that outgrows its
//! room; one key twice and a deletion between stores; `this` before
//! `super()`, `super()` twice, from an arrow, and another `new.target`; the
//! class's chain changed under running code; a base class's own stores, a
//! function's, and a method's on every kind of receiver, the realm's own
//! objects included; every way of reading back what the stores made; an
//! instance given another prototype first; reads by code that remembers
//! what an object had; work between the stores; stores in a branch, a
//! generator and an async function; a change past the classes
//! (`Object.prototype` gaining a setter, then a read-only property) as the
//! first change after a proof; a prototype given between the stores, and
//! the names a function's own objects reserve; an ordinary object put under
//! the classes while the constructor is hot, then given a setter;
//! arithmetic between the stores that leaves compiled code once in a while;
//! and a reader that reaches the object through another one, or lists and
//! prints it, before its stores and after.
#![cfg(not(feature = "wasm-no-fs-loader"))]

const DEP: &str = r##"
export const SA = Symbol('sa'), SB = Symbol('sb'), SC = Symbol('sc'), SD = Symbol('sd'), SE = Symbol('se');
export const N = 600;
export const doc = { title: 'd' };
"##;

const MAIN: &str = r##"
import { SA, SB, SC, SD, SE, N, doc } from './dep.mjs';
const say = (name, v) => console.log(name + ': ' + v);
const kname = k => (typeof k === 'symbol' ? '@' + k.description : k);
const keysOf = o => Reflect.ownKeys(o).map(kname).join(',');
const flags = (o, k) => { const d = Object.getOwnPropertyDescriptor(o, k); return d ? (d.writable ? 'w' : '-') + (d.enumerable ? 'e' : '-') + (d.configurable ? 'c' : '-') : 'none'; };

// 1. four classes deep: names and symbols, the shape a DOM library's nodes have.
class T0 { constructor() {} }
class N0 extends T0 {
  constructor(d, l, t) { super(); this.ownerDocument = d; this.localName = l; this.nodeType = t; this.parentNode = null; this[SA] = null; this[SB] = null; }
}
class P0 extends N0 { constructor(d, l, t) { super(d, l, t); this[SC] = null; this[SD] = this; } }
class E0 extends P0 { constructor(d, l) { super(d, l, 1); this[SE] = null; this.x = 1.5; this.y = l; } }
class X0 extends N0 { constructor(d, l) { super(d, l, 3); this.data = l; this[SE] = d; } }
{
  let s = 0, last = null, text = null, ok = 0;
  for (let i = 0; i < N * 4; i++) {
    last = new E0(doc, 'n' + (i & 7));
    s += last.nodeType + last.x + last.y.length;
    if (last[SD] === last && last[SA] === null && last.ownerDocument === doc && last.parentNode === null) ok++;
    if (i % 3 === 0) { text = new X0(doc, 't' + i); s += text.nodeType + text.data.length; if (text[SE] === doc && text[SB] === null) ok++; }
  }
  say('deep', s + ' ' + ok + ' ' + keysOf(last) + ' ' + flags(last, 'localName') + flags(last, SB) + flags(last, 'y')
    + ' ' + JSON.stringify(last, (k, v) => (k === 'ownerDocument' ? undefined : v)) + ' ' + Object.keys(last).length + ' ' + keysOf(text));
}

// 2. one constructor, forty classes and four starting shapes; some classes answer a store themselves.
class MB { constructor(a, e) { if (e & 1) this.r = a; if (e & 2) this[SB] = e; } }
class MM extends MB { constructor(a, e) { super(a, e); const s1 = a + 1, t = 'c' + e; this.a = a; this.b = e; this[SA] = s1; this.c = t; } }
const special = k => (k % 10 === 3 ? class extends MM { set b(v) { this.viaB = v; } }
  : k % 10 === 5 ? class extends MM { set [SA](v) { this.viaSA = v; } }
  : k % 10 === 7 ? class extends MM { get c() { return 'cc'; } }
  : k % 10 === 8 ? class extends MM { set zz1(v) {} }
  : k % 10 === 9 ? class extends MM { get zz2() { return 1; } }
  : class extends MM { set zz3(v) {} });
{
  const classes = [];
  for (let k = 0; k < 40; k++) classes.push(special(k));
  let s = 0, errs = 0; const seen = new Set();
  for (let r = 0; r < 60; r++) {
    for (let k = 0; k < classes.length; k++) {
      try {
        const o = new classes[k](r, (k + r) & 3);
        s += o.a + (o.b | 0) + (o.viaB | 0) + (o[SA] | 0) + (o.viaSA | 0) + o.c.length + (o.r | 0) + (o[SB] | 0);
        if (r > 55) seen.add(keysOf(o));
      } catch (e) { errs++; }
    }
  }
  say('many', s + ' ' + errs + ' ' + [...seen].sort().join(' | '));
}

// 3. the same constructor under six hundred classes: more proofs than the table keeps.
{
  const classes = [];
  for (let k = 0; k < 600; k++) classes.push(special(k));
  let s = 0, errs = 0; const seen = new Set();
  for (let r = 0; r < 12; r++) {
    for (let k = 0; k < classes.length; k++) {
      try {
        const o = new classes[k](r, (k + r) & 3);
        s += o.a + (o.b | 0) + (o.viaB | 0) + (o[SA] | 0) + (o.viaSA | 0) + o.c.length + (o.r | 0) + (o[SB] | 0);
        if (r > 9) seen.add(keysOf(o));
      } catch (e) { errs++; }
    }
  }
  say('crowd', s + ' ' + errs + ' ' + [...seen].sort().join(' | '));
}

// 4. a setter in the class chain from the start; one added later; one taken away.
{
  class S0 { set b(v) { this._b = v * 2; } }
  class S1 extends S0 { constructor(i) { super(); const b = i + 1, c = i + 2; this.a = i; this.b = b; this.c = c; } }
  let s = 0, o = null;
  for (let i = 0; i < N; i++) { o = new S1(i); s += o.a + o._b + o.c; }
  const first = keysOf(o);
  class L0 {}
  class L1 extends L0 { constructor(i) { super(); const b = i + 1, c = i + 2; this.a = i; this.b = b; this.c = c; } }
  let hits = 0; const shapes = [];
  for (let i = 0; i < N; i++) { o = new L1(i); s += o.a + o.b + o.c; }
  shapes.push(keysOf(o));
  Object.defineProperty(L0.prototype, 'b', { set(v) { hits += v; }, configurable: true });
  for (let i = 0; i < N; i++) { o = new L1(i); s += o.a + (o.b === undefined ? 1 : 0) + o.c; }
  shapes.push(keysOf(o));
  delete L0.prototype.b;
  for (let i = 0; i < N; i++) { o = new L1(i); s += o.a + o.b + o.c; }
  shapes.push(keysOf(o));
  Object.defineProperty(L1.prototype, 'a', { set(v) { hits += 2; }, configurable: true });
  for (let i = 0; i < N; i++) { o = new L1(i); s += (o.a === undefined ? 3 : 0) + o.b + o.c; }
  shapes.push(keysOf(o));
  delete L1.prototype.a;
  for (let i = 0; i < N; i++) { o = new L1(i); s += o.a + o.b + o.c; }
  shapes.push(keysOf(o));
  Object.defineProperty(Object.prototype, 'c', { set(v) { hits += 1; }, configurable: true });
  for (let i = 0; i < N; i++) { o = new L1(i); s += o.a + o.b + (o.hasOwnProperty('c') ? 100 : 0); }
  shapes.push(keysOf(o));
  delete Object.prototype.c;
  for (let i = 0; i < N; i++) { o = new L1(i); s += o.a + o.b + o.c; }
  shapes.push(keysOf(o));
  say('setters', s + ' ' + hits + ' ' + first + ' ' + shapes.join(' | '));
}

// 5. the same for symbols.
{
  class Y0 { set [SB](v) { this.sb = v; } }
  class Y1 extends Y0 { constructor(i) { super(); const b = i + 1, c = i + 2; this[SA] = i; this[SB] = b; this[SC] = c; } }
  let s = 0, o = null;
  for (let i = 0; i < N; i++) { o = new Y1(i); s += o[SA] + o.sb + o[SC]; }
  const first = keysOf(o);
  class Z0 {}
  class Z1 extends Z0 { constructor(i) { super(); const b = i + 1, c = i + 2; this[SA] = i; this[SB] = b; this[SC] = c; } }
  let hits = 0; const shapes = [];
  for (let i = 0; i < N; i++) { o = new Z1(i); s += o[SA] + o[SB] + o[SC]; }
  shapes.push(keysOf(o));
  Object.defineProperty(Z0.prototype, SC, { set(v) { hits += v; }, configurable: true });
  for (let i = 0; i < N; i++) { o = new Z1(i); s += o[SA] + o[SB] + (o[SC] === undefined ? 1 : 0); }
  shapes.push(keysOf(o));
  delete Z0.prototype[SC];
  for (let i = 0; i < N; i++) { o = new Z1(i); s += o[SA] + o[SB] + o[SC]; }
  shapes.push(keysOf(o));
  Object.defineProperty(Object.prototype, SA, { set(v) { hits += 3; }, configurable: true });
  for (let i = 0; i < N; i++) { o = new Z1(i); s += (Object.getOwnPropertySymbols(o).length) + o[SB] + o[SC]; }
  shapes.push(keysOf(o));
  delete Object.prototype[SA];
  for (let i = 0; i < N; i++) { o = new Z1(i); s += o[SA] + o[SB] + o[SC]; }
  shapes.push(keysOf(o));
  say('symbol setters', s + ' ' + hits + ' ' + first + ' ' + shapes.join(' | '));
}

// 6. a store that must throw: read-only up the chain, a getter with no setter, an object that takes no more.
{
  class R0 {}
  class R1 extends R0 { constructor(i) { super(); this.a = i; this.b = i; this.c = i; } }
  let s = 0, errs = '', o = null, held = null;
  const run = () => { for (let i = 0; i < N; i++) { try { o = new R1(i); s += o.a + o.b + o.c; } catch (e) { if (i === N - 1) errs += e.constructor.name + ' '; } } };
  run();
  Object.defineProperty(R0.prototype, 'b', { value: 7, writable: false, configurable: true });
  run();
  Object.defineProperty(R0.prototype, 'b', { get() { return 9; }, configurable: true });
  run();
  delete R0.prototype.b;
  run();
  class X1 { constructor(f) { if (f) { held = this; Object.preventExtensions(this); } } }
  class X2 extends X1 { constructor(f) { super(f); this.a = 1; this.b = 2; this[SA] = 3; } }
  let shut = 0;
  for (let i = 0; i < N; i++) { try { o = new X2(i % 97 === 5); s += o.a + o.b + o[SA]; } catch (e) { shut++; s += keysOf(held).length; } }
  class W0 { constructor(f) { if (f) { held = this; Object.freeze(this); } else if (f === 0) { Object.seal(this); held = this; } } }
  class W1 extends W0 { constructor(f) { super(f); this.a = 1; this.b = 2; } }
  for (let i = 0; i < N; i++) { try { o = new W1(i % 89 === 3 ? true : i % 83 === 2 ? 0 : false); s += o.a + o.b; } catch (e) { shut++; s += keysOf(held).length; } }
  class V8 { constructor(f) { this.pre = 1; if (f) { held = this; Object.preventExtensions(this); } } }
  class V9 extends V8 { constructor(f) { super(f); this[SA] = 1; this[SB] = 2; this.z = 3; } }
  for (let i = 0; i < N; i++) { try { o = new V9(i % 71 === 4); s += o[SA] + o[SB] + o.z; } catch (e) { shut++; s += keysOf(held).length + (Object.isExtensible(held) ? 50 : 0); } }
  say('refused', s + ' ' + errs + shut + ' ' + keysOf(o));
}

// 7. `super()` gave another object: a plain one, a proxy, one with a setter above it.
{
  const trace = [];
  const above = { set b(v) { this.viaSetter = v; } };
  class O0 {
    constructor(k) {
      if (k === 1) return { own: 1 };
      if (k === 2) return new Proxy({}, { set(t, p, v) { trace.push(kname(p)); t[p] = v; return true; }, defineProperty(t, p, d) { trace.push('def ' + kname(p)); return Reflect.defineProperty(t, p, d); } });
      if (k === 3) return Object.create(above);
      if (k === 4) return [10, 20];
      if (k === 5) return function f() {};
      if (k === 6) return new O0(0);
      if (k === 7) return new Map();
    }
  }
  class O1 extends O0 { constructor(k) { super(k); this.a = 1; this[SA] = 2; this.b = 3; this.c = this; } }
  let s = 0; const shapes = new Set();
  for (let i = 0; i < N * 2; i++) {
    const k = i % 11 < 8 ? i % 11 : 0;
    const o = new O1(k);
    s += o.a + o[SA] + (o.b | 0) + (o.c === o ? 1 : 0) + (o.viaSetter | 0) + (o instanceof O1 ? 1 : 0);
    if (i < 60) shapes.add(k + ':' + keysOf(o));
  }
  say('returned', s + ' ' + trace.length + ' ' + trace.slice(0, 8).join(',') + ' ' + [...shapes].sort().join(' | '));
}

// 8. the instance has the key already, or is no longer a plain list of values.
{
  class A0 {
    constructor(m) {
      if (m === 1) Object.defineProperty(this, 'b', { set(v) { this.bb = v; }, configurable: true });
      else if (m === 2) this.a = 'old';
      else if (m === 3) Object.defineProperty(this, 'c', { value: 1, writable: false });
      else if (m === 4) this[0] = 'el';
      else if (m === 5) Object.defineProperty(this, 'pre', { value: 1, enumerable: false, writable: true, configurable: true });
      else if (m === 6) this.pre = 1;
      else if (m === 7) { this.pre = 1; this.gone = 2; delete this.gone; }
      else if (m === 8) { this.pre = 1; Object.defineProperty(this, 'pre', { writable: false }); }
      else if (m === 9) this[4294967295] = 'big';
    }
  }
  class A1 extends A0 { constructor(m, i) { super(m); const b = i + 1, c = i + 2; this.a = i; this.b = b; this.c = c; this[SA] = m; } }
  let s = 0, errs = 0; const shapes = new Set();
  for (let i = 0; i < N * 2; i++) {
    const m = i % 13 < 10 ? i % 13 : 0;
    try {
      const o = new A1(m, i);
      s += o.a + (o.b | 0) + (o.bb | 0) + o.c + o[SA] + Object.keys(o).length;
      if (i > N * 2 - 80) shapes.add(m + ':' + keysOf(o) + flags(o, 'a') + flags(o, 'pre'));
    } catch (e) { errs++; }
  }
  say('present', s + ' ' + errs + ' ' + [...shapes].sort().join(' | '));
}

// 9. values of every kind, computed before the stores.
{
  class V0 {}
  class V1 extends V0 {
    constructor(a, b) {
      super();
      const x = a * 1.5, y = a + b, t = 'k' + a, o = { a }, arr = [a, b], big = 2 ** 40 + a, neg = -0, cls = V0, f = a / 3;
      this.x = x; this.y = y; this.t = t; this.me = this; this.u = undefined; this.o = o; this.arr = arr; this.big = big; this.neg = neg; this.nan = NaN; this.yes = true; this.sym = SA; this.fn = cls; this[SA] = x; this[SB] = b; this.f = f;
    }
  }
  class V2 extends V0 { constructor(a, b) { super(); const x = a * 1.5, y = a + b, z = a | 0, w = b >>> 1, q = a > b; this.x = x; this.y = y; this.z = z; this.w = w; this.q = q; this[SC] = z; } }
  let s = 0, o = null, p = null;
  for (let i = 0; i < N * 2; i++) {
    o = new V1(i, i % 2 ? i + 0.5 : i);
    p = new V2(i + 0.25, i);
    s += o.x + o.y + o.t.length + (o.me === o ? 1 : 0) + (o.u === undefined ? 1 : 0) + o.o.a + o.arr[1] + o.big % 1000 + (Object.is(o.neg, -0) ? 1 : 0) + (o.nan !== o.nan ? 1 : 0) + (o.yes ? 1 : 0) + (o.sym === SA ? 1 : 0) + (o.fn === V0 ? 1 : 0) + o[SA] + o[SB] + Math.round(o.f * 3);
    s += p.x + p.y + p.z + p.w + (p.q ? 1 : 0) + p[SC];
  }
  say('values', s + ' ' + keysOf(o) + ' ' + keysOf(p) + ' ' + typeof p.z + typeof p.q);
}

// 10. objects that have grown old before their stores, and values that must be kept for them.
{
  let junk = null;
  class G0 { constructor(i) { if (i % 61 === 7) { for (let k = 0; k < 3000; k++) junk = { k, s: 'j' + k }; } } }
  class G1 extends G0 { constructor(i) { super(i); const kid = { v: i, name: 'kid' + i }, list = [i, i + 1], tag = 'g' + i; this.kid = kid; this.list = list; this[SA] = kid; this.tag = tag; } }
  const kept = [];
  for (let i = 0; i < N * 2; i++) { const o = new G1(i); if (i % 7 === 0 || i % 61 === 7) kept.push(o); }
  for (let k = 0; k < 20000; k++) junk = [k, 'x' + k];
  let s = 0;
  for (const o of kept) s += o.kid.v + o.list[1] + o[SA].name.length + o.tag.length + (o.kid === o[SA] ? 1 : 0);
  say('old', s + ' ' + kept.length + ' ' + keysOf(kept[kept.length - 1]) + ' ' + (junk.length));
}

// 11. more stores than one run holds, an object with many properties before them, and one that outgrows its room.
{
  class B0 { f0 = 0; f1 = 1; f2 = 2; f3 = 3; f4 = 4; f5 = 5; f6 = 6; f7 = 7; f8 = 8; f9 = 9; f10 = 10; f11 = 11; f12 = 12; f13 = 13; f14 = 14; f15 = 15; f16 = 16; }
  class B1 extends B0 {
    constructor(i) {
      super();
      this.a0 = i; this.a1 = i; this.a2 = i; this.a3 = i; this.a4 = i; this.a5 = i; this.a6 = i; this.a7 = i; this.a8 = i; this.a9 = i;
      this.a10 = i; this.a11 = i; this.a12 = i; this.a13 = i; this.a14 = i; this.a15 = i; this.a16 = i; this.a17 = i; this.a18 = i; this.a19 = i;
      this.a20 = i; this.a21 = i; this.a22 = i; this.a23 = i; this.a24 = i; this.a25 = i; this.a26 = i; this.a27 = i; this.a28 = i; this.a29 = i;
      this[SA] = i; this[SB] = i; this[SC] = i; this[SD] = i; this[SE] = i;
    }
  }
  class B2 { constructor(i) { this.a = i; this.b = i; this.c = i; this.d = i; this.e = i; this.f = i; this.g = i; this.h = i; this.i = i; this.j = i; this.k = i; this.l = i; this.m = i; this.n = i; this.o = i; this.p = i; this.q = i; this.r = i; } }
  class B3 { constructor(i) { this.a = i; this.b = i; this.c = i; this.d = i; this.e = i; this.f = i; this.g = i; this.h = i; this.i = i; this.j = i; this.k = i; this.l = i; this.m = i; this.n = i; this.o = i; this.p = i; this.q = i; this.r = i; this.s = i; this.t = i; this.u = i; this.v = i; this.w = i; this.x = i; this.y = i; this.z = i; this.a1 = i; this.b1 = i; this.c1 = i; this.d1 = i; this.e1 = i; this.f1 = i; this.g1 = i; this.h1 = i; this.i1 = i; this.j1 = i; } }
  // Sized for what its constructor stores; `fill` stores past that.
  class Cap { constructor(i) { this.u = i; this.v = -i; } fill(a, q) { this.p = a; this.q = q; this[SC] = a; return this; } }
  class Cap4 { constructor(i) { this.u = i; this.v = -i; this.w = i; this.x = 7; } fill(a, q) { this.p = a; this.q = q; return this; } }
  let s = 0, o = null, q = null, w = null, c = null;
  for (let i = 0; i < N; i++) {
    o = new B1(i); q = new B2(i); w = new B3(i);
    let t = 0; for (const k in o) t += o[k]; for (const k in q) t += q[k]; for (const k in w) t += w[k];
    s += t + o[SA] + o[SE];
    const caps = [new Cap(i), new Cap(i + 1), new Cap(i + 2), new Cap4(i), new Cap4(i + 1), new Cap4(i + 2)];
    for (let k = 0; k < caps.length; k++) caps[k].fill(100 + k, 200 + i);
    for (c of caps) { for (const k in c) t += c[k]; t += c.u * 3 + c.v + (c[SC] | 0) + c.p + c.q + (c.w | 0) + (c.x | 0); }
    s += t;
  }
  say('long', s + ' ' + Object.keys(o).length + ' ' + Reflect.ownKeys(o).length + ' ' + keysOf(q) + ' ' + Object.keys(w).length + ' ' + keysOf(c));
}

// 12. one key twice, an overwrite among the stores, a deletion between them.
{
  class D0 {}
  class D1 extends D0 { constructor(i) { super(); const j = i + 1, k = i + 2, l = i + 3, m = i + 4; this[SA] = i; this[SA] = j; this[SB] = k; this.a = i; this.a = l; this.b = m; } }
  class D2 extends D0 { constructor(i) { super(); const j = i + 1, k = i + 2, l = i + 3, m = i + 4; this.a = i; this.b = j; delete this.a; this.c = k; this.a = l; this.d = m; } }
  class D3 extends D0 { constructor(i) { super(); const j = i + 1; this.a = i; this.b = j; this.a = j; this.c = i; this.d = j; this.b = i; } }
  let s = 0, o = null, p = null, q = null;
  for (let i = 0; i < N; i++) { o = new D1(i); p = new D2(i); q = new D3(i); s += o[SA] + o[SB] + o.a + o.b + p.a + p.b + p.c + p.d + q.a * 2 + q.b * 3 + q.c + q.d; }
  say('twice', s + ' ' + keysOf(o) + ' ' + keysOf(p) + ' ' + keysOf(q));
}

// 13. `this` before `super()`, `super()` twice, `super()` from an arrow, another new.target.
{
  class Q0 { constructor(v) { this.base = v; } }
  class Q1 extends Q0 {
    constructor(m, i) {
      const j = i + 1, k = i + 2, l = i + 3;
      if (m === 1) { try { this.a = 1; } catch (e) { errs += e.constructor.name[0]; } }
      if (m === 3) { const f = () => super(i); f(); } else super(i);
      this.a = i; this.b = j;
      if (m === 2) { try { super(i); } catch (e) { errs += e.constructor.name[0]; } }
      this.c = k; this.d = l;
    }
  }
  // No handler of its own: what is thrown leaves compiled code.
  class Q2 extends Q0 { constructor(m, i) { const j = i + 1; if (m === 1) { this.early = 1; this.early2 = 2; } super(i); this.a = i; this.b = j; if (m === 2) super(j); this.c = j; this.d = i; } }
  class Q3 extends Q0 { constructor(m, i) { const j = i + 1; if (m !== 1) super(i); this.a = i; this.b = j; } }
  function Other() {}
  Other.prototype = { set b(v) { this.viaOther = v; } };
  let errs = '', s = 0; const shapes = new Set();
  for (let i = 0; i < N * 2; i++) {
    const m = i % 17 < 4 ? i % 17 : 0;
    const o = i % 19 === 9 ? Reflect.construct(Q1, [0, i], Other) : new Q1(m, i);
    s += o.base + o.a + (o.b | 0) + (o.viaOther | 0) + o.c + o.d;
    if (i < 120) shapes.add(m + (o instanceof Q1 ? 'q' : 'o') + ':' + keysOf(o));
    try { const p = i % 23 === 11 ? Reflect.construct(Q2, [0, i], Other) : new Q2(m, i); s += p.base + p.a + (p.b | 0) + (p.viaOther | 0) + p.c + p.d; } catch (e) { errs += e.constructor.name[0] + m; }
    try { const p = new Q3(m, i); s += p.base + p.a + p.b; } catch (e) { errs += e.constructor.name[0] + m; }
  }
  say('this', s + ' ' + errs.length + ' ' + errs.slice(0, 12) + ' ' + [...shapes].sort().join(' | '));
}

// 14. the class's chain changed under running code.
{
  class M0 {}
  class Alt { set b(v) { this.viaAlt = v; } }
  class M1 extends M0 { constructor(i) { super(); const j = i + 1, k = i + 2; this.a = i; this.b = j; this[SA] = k; } }
  let s = 0, o = null; const shapes = [];
  const run = () => { for (let i = 0; i < N; i++) { o = new M1(i); s += o.a + (typeof o.b === 'number' ? o.b : 0) + (o.viaAlt | 0) + (o[SA] | 0) + (o.viaSym | 0) + (o.fromNew | 0) + (o.viaOwn | 0); } shapes.push(keysOf(o)); };
  run();
  Object.setPrototypeOf(M1.prototype, Alt.prototype);
  run();
  Object.setPrototypeOf(M1.prototype, M0.prototype);
  run();
  M1.prototype.extra = function () { return 1; };
  run();
  Object.defineProperty(M1.prototype, SA, { set(v) { this.viaSym = v; }, configurable: true });
  run();
  delete M1.prototype[SA];
  run();
  Object.defineProperty(M1.prototype, 'b', { set(v) { this.viaOwn = v; }, configurable: true });
  run();
  delete M1.prototype.b;
  run();
  M0.prototype.b = 'data above';
  run();
  Object.setPrototypeOf(M1, class { constructor() { this.fromNew = 1; } });
  run();
  say('chain', s + ' ' + shapes.join(' | '));
}

// 15. a base class's own stores, a class with no constructor of its own, a function, a method on every receiver.
{
  class Bs { constructor(a, b) { this.a = a; this.b = b; this[SA] = a; this[SB] = b; } }
  class Bd extends Bs {}
  class Be extends Bd { z = 1; }
  function F(a) { this.a = a; this.b = 2; this[SA] = 3; }
  F.prototype = { set b(v) { this.fb = v; } };
  function G(a) { this.a = a; this.b = 2; this[SA] = 3; }
  class Mth { init(a, q) { this.p = a; this.q = q; this[SC] = a; return this; } }
  let s = 0, o = null, f = null, g = null, m = null;
  for (let i = 0; i < N * 2; i++) {
    o = i % 3 === 0 ? new Bs(i, 1) : i % 3 === 1 ? new Bd(i, 2) : new Be(i, 3);
    f = new F(i); g = new G(i);
    m = new Mth().init(i, i + 1); if (i % 5 === 0) m.init(i + 1, i + 2);
    s += o.a + o.b + o[SA] + o[SB] + (o.z | 0) + f.a + f.fb + f[SA] + g.a + g.b + g[SA] + m.p + m.q + m[SC];
  }
  let odd = '';
  const far = new Float64Array(new BigUint64Array([0x3FF00000FFFFFFFFn, 0x7FE12345FFFFFFF0n, 0x0000000180000000n]).buffer);
  const wide = [7, 'str', null, undefined, true, SA, 1.5, -2.5e300, 1e-300, NaN, 2 ** 53, far[0], far[1], far[2], -1, 2147483647, 10n, {}, [], Object.freeze({}), new Proxy({}, {}), Object.create(null), new Mth(), new Map(), Object.create({ set q(v) { this.viaQ = v; } }), function () {}, new Bs(1, 2), /re/, new Date(0)];
  for (const recv of wide) {
    for (let r = 0; r < 3; r++) { try { const got = Mth.prototype.init.call(recv, r, r + 1); odd += typeof got === 'object' || typeof got === 'function' ? keysOf(got).length : 'p'; } catch (e) { odd += e.constructor.name[0]; } }
  }
  // The realm's own objects: stored to as any object is, and put back as they were.
  for (const recv of [Object.prototype, globalThis, Mth.prototype, Bs.prototype, Bs, Function.prototype, Math]) {
    for (let r = 0; r < 3; r++) {
      const got = Mth.prototype.init.call(recv, r, r + 1);
      odd += (got === recv && Object.hasOwn(recv, 'p') && recv.p === r && recv.q === r + 1 && recv[SC] === r) ? 'y' : 'n';
      delete recv.p; delete recv.q; delete recv[SC];
    }
  }
  say('plain', s + ' ' + keysOf(o) + ' ' + keysOf(f) + ' ' + keysOf(g) + ' ' + keysOf(m) + ' ' + odd);
}

// 16. reads after the stores: every way of asking what the object has.
{
  class H0 {}
  class H1 extends H0 { constructor(i) { super(); const b = 'b' + i, d = i * 2, c = [i]; this.a = i; this.b = b; this[SA] = d; this.c = c; } }
  let s = 0, o = null;
  for (let i = 0; i < N; i++) {
    o = new H1(i);
    const { a, b, ...rest } = o;
    s += a + b.length + Object.keys(rest).length + Object.entries(o).length + ('c' in o ? 1 : 0) + (SA in o ? 1 : 0) + (o.hasOwnProperty('b') ? 1 : 0)
      + Object.getOwnPropertySymbols(o).length + Object.values(o).length + JSON.stringify(o).length + Object.assign({}, o).c[0];
    o.d = i; delete o.b; s += Object.keys(o).join('').length;
  }
  say('reads', s + ' ' + keysOf(o));
}

// 17. the instance was given another prototype before its stores.
{
  const withSetter = { set b(v) { this.viaProto = v; } };
  class U0 { constructor(m) { if (m === 1) Object.setPrototypeOf(this, withSetter); else if (m === 2) Object.setPrototypeOf(this, null); else if (m === 3) Object.setPrototypeOf(this, U1.prototype); else if (m === 4) Object.setPrototypeOf(this, U2.prototype); } }
  class U1 extends U0 { constructor(m, i) { super(m); const j = i + 1, k = i + 2; this.a = i; this.b = j; this[SA] = k; } }
  class U2 { set a(v) { this.viaU2 = v; } }
  let s = 0; const shapes = new Set();
  for (let i = 0; i < N * 2; i++) {
    const m = i % 23 < 5 ? i % 23 : 0;
    const o = new U1(m, i);
    s += (o.a | 0) + (o.viaU2 | 0) + (o.b | 0) + (o.viaProto | 0) + o[SA];
    if (i > N * 2 - 100) shapes.add(m + ':' + keysOf(o) + (o instanceof U1 ? 'u' : '-'));
  }
  say('reparented', s + ' ' + [...shapes].sort().join(' | '));
}

// 18. what the object has is asked before the stores and after, by code that remembers.
{
  const peek = o => { let n = Object.keys(o).length * 10 + JSON.stringify(o).length; for (const k in o) n += k.length; return n; };
  const readB = o => o.b;
  const hasC = o => 'c' in o;
  class K0 { constructor(i) { this.pre = i; this.seen = 0; this.seen = peek(this) + (readB(this) === undefined ? 1 : 0) + (hasC(this) ? 100 : 0); } }
  class K1 extends K0 { constructor(i) { super(i); const j = i + 1; this.a = i; this.b = j; this.c = 'c'; } }
  let s = 0, o = null;
  for (let i = 0; i < N * 2; i++) {
    o = i % 4 === 3 ? new K0(i) : new K1(i);
    s += o.seen + peek(o) + (readB(o) | 0) + (hasC(o) ? 7 : 0);
  }
  say('asked', s + ' ' + keysOf(o));
}

// 19. reads and other work between the stores.
{
  class I0 {}
  let side = 0;
  const bump = v => { side += v; return v; };
  class I1 extends I0 { constructor(i) { super(); this.a = i; const t = this.a; this.b = t + 1; this.c = this.b * 2; this.d = bump(this.c); this.e = side; this.f = Object.keys(this).length; this.g = 1; this.h = 2; } }
  let s = 0, o = null;
  for (let i = 0; i < N * 2; i++) { o = new I1(i); s += o.a + o.b + o.c + o.d + o.e % 7 + o.f + o.g + o.h; }
  say('between', s + ' ' + keysOf(o) + ' ' + side);
}

// 20. the stores in a branch, in a generator's and an async function's object, and through `Reflect.construct`.
{
  class J0 {}
  class J1 extends J0 {
    constructor(i, m) {
      super();
      if (m) { this.a = i; this.b = m; this[SA] = i; } else { this[SA] = i; this.b = m; this.a = i; }
      this.tail = m; this.end = i;
    }
  }
  class J2 { constructor(i) { this.a = i; this.b = i; } *walk() { const u = yield this.a; this.c = u; this.d = u; yield this.b; } async later(v) { const w = await v; this.e = w; this.f = w; return this; } }
  let s = 0, o = null, g = null; const shapes = new Set(); const waits = [];
  for (let i = 0; i < N * 2; i++) {
    o = i % 29 === 3 ? Reflect.construct(J1, [i, i & 1], J1) : new J1(i, i & 1);
    s += o.a + o.b + o[SA] + o.tail + o.end;
    if (i < 8) shapes.add(keysOf(o));
    g = new J2(i); const it = g.walk(); s += it.next().value + it.next(i + 1).value + g.c + g.d;
    if (i % 250 === 0) waits.push(g.later(i));
  }
  const done = await Promise.all(waits);
  for (const d of done) s += d.e + d.f;
  say('placed', s + ' ' + [...shapes].sort().join(' | ') + ' ' + keysOf(done[done.length - 1]));
}

// 21. the first change after a proof is one past the classes: `Object.prototype` gains a setter, then a read-only property.
{
  class C0 {}
  class C1 extends C0 { constructor(i) { super(); const b = i + 1, c = i + 2; this.a = i; this.b = b; this.c = c; this[SB] = b; } }
  let hits = 0, s = 0, o = null, errs = 0; const shapes = [];
  const run = () => { for (let i = 0; i < N; i++) { try { o = new C1(i); s += o.a + (o.b | 0) + (Object.hasOwn(o, 'c') ? o.c : -1) + (o[SB] | 0); } catch (e) { errs++; } } shapes.push(keysOf(o)); };
  run();
  Object.defineProperty(Object.prototype, 'c', { set(v) { hits += 1; }, configurable: true });
  run();
  delete Object.prototype.c;
  run();
  Object.defineProperty(Object.prototype, SB, { set(v) { hits += 2; }, configurable: true });
  run();
  delete Object.prototype[SB];
  run();
  Object.defineProperty(Object.prototype, 'b', { value: 1, writable: false, configurable: true });
  run();
  delete Object.prototype.b;
  run();
  say('past the classes', s + ' ' + hits + ' ' + errs + ' ' + shapes.join(' | '));
}

// 22. a prototype given between the stores, by `__proto__` and by `Object.setPrototypeOf`; names a function's own objects keep to themselves.
{
  const strict = { set b(v) { this.viaB = v; }, get c() { return 'got'; } };
  class PR0 {}
  class PR1 extends PR0 { constructor(i, p) { super(); const j = i + 1; this.a = i; this.z = j; this.__proto__ = p; this.b = i; this.c = j; this.d = i; } }
  class PR2 extends PR0 { constructor(i, p) { super(); const j = i + 1; this.a = i; this.z = j; if (p) Object.setPrototypeOf(this, p); this.b = i; this.c = j; this.d = i; } }
  class PR3 extends PR0 { constructor(i) { super(); const j = i + 1; this.caller = i; this.arguments = j; this.length = i; this.name = j; this.prototype = i; this.constructor = j; } }
  let s = 0, errs = 0, o = null, q = null; const shapes = new Set();
  for (let i = 0; i < N * 2; i++) {
    const p = i % 7 === 3 ? strict : i % 7 === 5 ? null : i % 7 === 6 ? PR0.prototype : PR1.prototype;
    try { o = new PR1(i, p); s += o.a + o.z + (o.b | 0) + (o.viaB | 0) + (typeof o.c === 'number' ? o.c : 5) + o.d; shapes.add('1:' + keysOf(o) + (o instanceof PR1 ? 'y' : 'n')); } catch (e) { errs++; }
    try { o = new PR2(i, i % 5 === 2 ? strict : i % 5 === 4 ? PR2.prototype : null); s += o.a + o.z + (o.b | 0) + (o.viaB | 0) + (typeof o.c === 'number' ? o.c : 5) + o.d; shapes.add('2:' + keysOf(o) + (o instanceof PR2 ? 'y' : 'n')); } catch (e) { errs++; }
    q = new PR3(i); s += q.caller + q.arguments + q.length + q.name + q.prototype + q.constructor;
  }
  say('given between', s + ' ' + errs + ' ' + [...shapes].sort().join(' | ') + ' ' + keysOf(q));
}

// 23. an ordinary object put under the classes while the constructor is hot, then given a setter.
{
  class R0 {}
  class R1 extends R0 { constructor(i) { super(); const j = i + 1; this.a = i; this.b = j; this.c = i; } }
  const mid = { marker: 1 };
  let s = 0, o = null, hits = 0, errs = 0; const shapes = [];
  const run = () => { for (let i = 0; i < N; i++) { try { o = new R1(i); s += (o.a | 0) + (o.b | 0) + (typeof o.c === 'number' ? o.c : 3); } catch (e) { errs++; } } shapes.push(keysOf(o)); };
  run();
  Object.setPrototypeOf(R0.prototype, mid);
  run();
  Object.defineProperty(mid, 'b', { set(v) { hits += v; }, configurable: true });
  run();
  delete mid.b;
  run();
  mid.c = 'plain data';
  run();
  Object.defineProperty(mid, 'a', { value: 0, writable: false, configurable: true });
  run();
  delete mid.a;
  run();
  say('under the classes', s + ' ' + hits + ' ' + errs + ' ' + shapes.join(' | '));
}

// 24. arithmetic between the stores that leaves compiled code once in a while: what was stored before it stays stored.
{
  class OV0 {}
  class OV1 extends OV0 { constructor(i) { super(); this.a = i; const j = i + 1; this.b = j; const k = j * 2; this.c = k; this.d = i; } }
  class OV2 extends OV0 { constructor(i, t) { super(); this.a = i; const n = t.length; this.b = n; const u = t.x; this.c = u; this.d = i; } }
  let s = 0, o = null, p = null; const shapes = new Set();
  for (let n = 0; n < N * 2; n++) {
    const v = n % 97 === 96 ? 2147483647 : n % 89 === 88 ? 0.5 : n;
    o = new OV1(v); s += o.a + o.b + o.c % 1000 + o.d; shapes.add(keysOf(o));
    p = new OV2(n, n % 83 === 82 ? 'text' : n % 79 === 78 ? { length: 2, x: 5, y: 1 } : [n]); s += p.a + p.b + (p.c | 0) + p.d; shapes.add(keysOf(p));
  }
  say('leaving', s + ' ' + [...shapes].sort().join(' | '));
}

// 25. what the object has is known, before its stores, to a reader that reaches it through another object.
{
  class K0 {}
  class K1 extends K0 { constructor(i) { super(); const j = i + 1; const kid = Object.create(this); const early = kid.b; const had = 'c' in kid; this.a = i; this.b = j; this.c = i; this.kid = kid; this.early = early; this.had = had; } }
  class K2 extends K0 { constructor(i, seen) { super(); const j = i + 1; seen.push(Object.keys(this).length, JSON.stringify(this), this.b); this.a = i; this.b = j; seen.push(Object.keys(this).length, JSON.stringify(this), this.b); } }
  let s = 0, o = null, wrong = 0, text = '';
  for (let i = 0; i < N * 2; i++) {
    o = new K1(i);
    const k = o.kid;
    if (k.b !== i + 1 || k.a !== i || !('c' in k) || o.early !== undefined || o.had || Object.keys(k).length !== 0) wrong++;
    s += k.b + k.a + k.c;
    const seen = []; const p = new K2(i, seen);
    if (seen[0] !== 0 || seen[1] !== '{}' || seen[2] !== undefined || seen[3] !== 2 || seen[5] !== i + 1) wrong++;
    if (i % 997 === 0) text += seen[4];
    s += p.a + p.b;
  }
  say('known before', s + ' ' + wrong + ' ' + keysOf(o) + ' ' + text);
}
"##;

fn run_ok() -> Vec<String> {
    let dir = std::env::temp_dir().join(format!("zipp fused ctor stores {}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create the module directory");
    std::fs::write(dir.join("dep.mjs"), DEP).expect("write dep.mjs");
    std::fs::write(dir.join("main.mjs"), MAIN).expect("write main.mjs");
    let path = dir.join("main.mjs");
    let out = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || zipp_vm::run_module_file(&path, None))
        .expect("spawn")
        .join()
        .expect("join")
        .expect("the module runs");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn fused_ctor_stores_answer_as_node() {
    let expected: &[&str] = &[
        r##"deep: 16828 3200 ownerDocument,localName,nodeType,parentNode,x,y,@sa,@sb,@sc,@sd,@se wecwecwec {"localName":"n7","nodeType":1,"parentNode":null,"x":1.5,"y":"n7"} 6 ownerDocument,localName,nodeType,parentNode,data,@sa,@sb,@se"##,
        r##"many: 171780 240 a,b,c,@sa | a,b,c,@sb,@sa | a,b,viaSA,c | a,b,viaSA,c,@sb | a,viaB,c,@sa | a,viaB,c,@sb,@sa | r,a,b,c,@sa | r,a,b,c,@sb,@sa | r,a,b,viaSA,c | r,a,b,viaSA,c,@sb | r,a,viaB,c,@sa | r,a,viaB,c,@sb,@sa"##,
        r##"crowd: 126540 720 a,b,c,@sa | a,b,c,@sb,@sa | a,b,viaSA,c | a,b,viaSA,c,@sb | a,viaB,c,@sa | a,viaB,c,@sb,@sa | r,a,b,c,@sa | r,a,b,c,@sb,@sa | r,a,b,viaSA,c | r,a,b,viaSA,c,@sb | r,a,viaB,c,@sa | r,a,viaB,c,@sb,@sa"##,
        r##"setters: 3969000 182100 a,_b,c a,b,c | a,c | a,b,c | b,c | a,b,c | a,b | a,b,c"##,
        r##"symbol setters: 2886600 182700 sb,@sa,@sc @sa,@sb,@sc | @sa,@sb | @sa,@sb,@sc | @sb,@sc | @sa,@sb,@sc"##,
        r##"refused: 1087086 TypeError TypeError 31 pre,z,@sa,@sb"##,
        r##"returned: 8837 436 a,@sa,b,c,a,@sa,b,c 0:a,b,c,@sa | 1:own,a,b,c,@sa | 2:a,b,c,@sa | 3:a,viaSetter,c,@sa | 4:0,1,length,a,b,c,@sa | 5:length,name,prototype,a,b,c,@sa | 6:a,b,c,@sa | 7:a,b,c,@sa"##,
        r##"present: 2001490 93 0:a,b,c,@sawecnone | 1:b,a,bb,c,@sawecnone | 2:a,b,c,@sawecnone | 4:0,a,b,c,@sawecnone | 5:pre,a,b,c,@sawecw-c | 6:pre,a,b,c,@sawecwec | 7:pre,a,b,c,@sawecwec | 8:pre,a,b,c,@sawec-ec | 9:4294967295,a,b,c,@sawecnone"##,
        r##"values: 11481440 x,y,t,me,u,o,arr,big,neg,nan,yes,sym,fn,f,@sa,@sb x,y,z,w,q,@sc numberboolean"##,
        r##"old: 229036 189 kid,list,tag,@sa 2"##,
        r##"long: 38499000 47 52 a,b,c,d,e,f,g,h,i,j,k,l,m,n,o,p,q,r 36 u,v,w,x,p,q"##,
        r##"twice: 2709300 a,b,@sa,@sb b,c,a,d a,b,c,d"##,
        r##"this: 8828049 549 RR1R1RR2RR1R 0o:base,a,viaOther,c,d | 0q:base,a,b,c,d | 1q:base,a,b,c,d | 2o:base,a,viaOther,c,d | 2q:base,a,b,c,d | 3q:base,a,b,c,d"##,
        r##"chain: 5409600 a,b,@sa | a,viaAlt,@sa | a,b,@sa | a,b,@sa | a,b,viaSym | a,b,@sa | a,viaOwn,@sa | a,b,@sa | a,b,@sa | fromNew,a,b,@sa"##,
        r##"plain: 5054920 a,b,z,@sa,@sb a,fb,@sa a,b,@sa p,q,@sc TTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTTT777141414TTT777777777777101010292929191919171717777yyyyyyyyyyyyyyyyyyyyy"##,
        r##"reads: 387760 a,c,d,@sa"##,
        r##"reparented: 2161800 0:a,b,@sau | 1:a,viaProto,@sa- | 2:a,b,@sa- | 3:a,b,@sau | 4:viaU2,b,@sa-"##,
        r##"asked: 713115 pre,seen"##,
        r##"between: 4335604 a,b,c,d,e,f,g,h 1441200"##,
        r##"placed: 5044400 a,b,tail,end,@sa | b,a,tail,end,@sa a,b,c,d,e,f"##,
        r##"past the classes: 3965400 1800 600 a,b,c,@sb | a,b,@sb | a,b,c,@sb | a,b,c | a,b,c,@sb | a,b,c,@sb | a,b,c,@sb"##,
        r##"given between: 10287288 411 1:a,z,b,c,dn | 1:a,z,b,c,dy | 2:a,z,b,c,dy caller,arguments,length,name,prototype,constructor"##,
        r##"under the classes: 3057900 180300 600 a,b,c | a,b,c | a,c | a,b,c | a,b,c | a,b,c | a,b,c"##,
        r##"leaving: 77313494384.5 a,b,c,d"##,
        r##"known before: 3599400 0 a,b,c,kid,early,had {"a":0,"b":1}{"a":997,"b":998}"##,
    ];
    let got = run_ok();
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with the JIT compiling at once, with no native code, with
/// Tier O leaving its code at every third guard, with a collection at every
/// safe point, and with each switch below.
#[test]
fn fused_ctor_stores_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("no fusing", "ZIPP_NO_ADD_RUN", "1"),
        ("every this check", "ZIPP_NO_THIS_CHECK_ELIDE", "1"),
        ("no opt", "ZIPP_NO_OPT", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("fused_ctor_stores_answer")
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
