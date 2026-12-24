// Class setters and getters called from compiled code, `size`, and instances
// of classes that extend a built-in: what a remembered answer must not outlive.
'use strict';
const N = 300;
const log = (...a) => console.log(...a);
const V = Symbol('v'), W = Symbol('w');
const rep = (f, n = N) => { let r; for (let i = 0; i < n; i++) r = f(i); return r; };
const tried = f => { try { return f(); } catch (e) { return e.name; } };

// ── setters ────────────────────────────────────────────────────────────────
{
  const seen = [];
  class A {
    constructor() { this.n = 0; this.last = null; }
    set v(x) { const { n } = this; this.n = n + 1; this.last = `${x}`; if (n === 50) seen.push(this.constructor.name); }
    get v() { return `A${this.last}`; }
    set obj(x) { const o = { x, made: [x, x] }; this.last = o; }
    set boom(x) { if (x > 200) throw new RangeError(`too big ${x}`); this.n += x; }
    get only() { return this.n; }
    set rest(x) { this.n += arguments.length; this.last = [...arguments].join(); }
    set dflt([a, b = 7] = []) { this.last = a + b; }
  }
  class B extends A { } class C extends A { } class D extends B { set v(x) { super.v = x * 2; } get v() { return `D${super.v}`; } }
  class E extends A { set v(x) { this.n -= 1; this.last = -x; } }
  const all = [new A, new B, new C, new D, new E];
  const put = (o, x) => { o.v = x; };
  rep(i => put(all[i % 5], i));
  log(all.map(o => `${o.n}/${o.last}/${o.v}`).join(' '), seen.join());
  const value = rep(i => { const o = all[i % 5]; let r = (o.v = i + 0.5); return r; });
  log(value, all[4].last, all[3].last);
  const putObj = (o, x) => { o.obj = x; };
  rep(i => putObj(all[i % 5], { i, s: 'k' + i }));
  log(JSON.stringify(all[2].last), all[2].last.made[0] === all[2].last.x);
  const putBoom = (o, x) => { o.boom = x; return o.n; };
  let threw = 0, msg = '';
  rep(i => { try { putBoom(all[i % 5], i); } catch (e) { threw++; msg = e.message; } });
  log(threw, msg);
  const putOnly = (o, x) => { o.only = x; };
  log(tried(() => rep(i => putOnly(all[i % 5], i))));
  const putRest = (o, x) => { o.rest = x; };
  rep(i => putRest(all[i % 5], i));
  const putD = (o, x) => { o.dflt = x; };
  rep(i => putD(all[i % 5], [i]));
  log(all.map(o => o.last).join());
  rep(i => putD(all[i % 5], undefined));
  log(all.map(o => String(o.last)).join());
  // Where the setter is on the stack.
  class S { set at(x) { if (x === N - 1) this.stack = new Error('s').stack; } }
  const s = new S(), putAt = (o, x) => { o.at = x; };
  rep(i => putAt(s, i));
  log(s.stack.split('\n').slice(1, 2).map(l => (/at (?:set |S\.)?(?:set )?(\w+)/.exec(l) || [])[1] + ':' + /:(\d+):\d+\)?$/.exec(l)[1]).join(' '));
}
// The setter changes while the store is hot.
{
  const out = [];
  class A { constructor() { this.a = 0; } set v(x) { this.a = x + this.a % 3; } }
  class B extends A { }
  const o = [new A, new B], put = (o, x) => { o.v = x; };
  rep(i => put(o[i & 1], i)); out.push(o[0].a, o[1].a);
  Object.defineProperty(A.prototype, 'v', { set(x) { this.a = 'two' + x; }, configurable: true });
  rep(i => put(o[i & 1], i)); out.push(o[0].a, o[1].a);
  Object.defineProperty(B.prototype, 'v', { set(x) { this.a = 'three' + x; }, configurable: true });
  rep(i => put(o[i & 1], i)); out.push(o[0].a, o[1].a);
  delete B.prototype.v;
  rep(i => put(o[i & 1], i)); out.push(o[1].a);
  const lexical = { a: 0 };
  Object.defineProperty(A.prototype, 'v', { set: (x => { lexical.a = x; }), configurable: true });
  rep(i => put(o[i & 1], i)); out.push(o[1].a, lexical.a);
  Object.defineProperty(A.prototype, 'v', { set: Array.prototype.push.bind(out), configurable: true });
  put(o[0], 'native');
  Object.defineProperty(A.prototype, 'v', { get() { return 1; }, set: undefined, configurable: true });
  out.push(tried(() => put(o[0], 1)));
  delete A.prototype.v;
  rep(i => put(o[i & 1], i)); out.push(o[0].v, o[1].v, Object.keys(o[0]).join());
  log(out.join(' | '));
}
// An own property of the name, another prototype, frozen, a proxy.
{
  class A { constructor() { this.a = 0; } set v(x) { this.a += x % 5; } }
  class Z { set v(x) { this.a = 'z' + x; } }
  const put = (o, x) => { o.v = x; };
  const own = new A(); Object.defineProperty(own, 'v', { value: 1, writable: true, enumerable: true, configurable: true });
  const re = new A(), ice = Object.freeze(new A()), nul = new A(); Object.setPrototypeOf(nul, null);
  const px = new Proxy(new A(), { set(t, k, v, r) { t.a = `${String(k)}=${v}`; return true; } });
  const many = [new A, own, px, nul];
  rep(i => put(many[i % 4], i));
  log(many[0].a, own.v, own.a, px.a, nul.v);
  rep(i => put(re, i)); const before = re.a; Object.setPrototypeOf(re, Z.prototype); rep(i => put(re, i));
  log(before, re.a, tried(() => put(ice, 3)));
  const later = new A(); rep(i => put(later, i)); Object.setPrototypeOf(A.prototype, Z.prototype); rep(i => put(later, i));
  delete A.prototype.v; rep(i => put(later, i)); log(later.a);
  // A setter that takes the receiver apart.
  class P { constructor() { this.k = 0; } set v(x) { delete this.v2; this['p' + (x % 7)] = x; if (x % 100 === 99) Object.defineProperty(this, 'v', { value: x, writable: true, configurable: true }); } }
  const p = new P(); rep(i => put(p, i)); log(JSON.stringify(p), p.v);
  // Recursion through a setter.
  class R { constructor() { this.d = 0; } set deep(x) { this.d++; if (x > 0) this.deep = x - 1; } set ever(x) { this.d++; this.ever = x; } }
  const r = new R(); rep(() => { r.deep = 20; }); log(r.d);
  log(tried(() => { r.ever = 1; }), r.d > 1000);
}
// The same class made twice, its setter closed over what differs.
{
  const mk = k => class { constructor() { this.a = 0; } set v(x) { this.a = k + x; } get v() { return k * 2 + this.a; } };
  const K = [1, 1000, 1e6].map(mk), o = K.map(C => new C()), put = (o, x) => { o.v = x; return o.v; };
  let t = 0; rep(i => { t += put(o[i % 3], i); }); log(t, o.map(x => x.a).join());
}

// ── size ───────────────────────────────────────────────────────────────────
{
  const m = new Map(), s = new Set(), size = o => o.size;
  let t = 0;
  rep(i => { m.set(i % 50, i); s.add(i % 70); if (i % 9 === 0) m.delete(i % 50); if (i === 150) s.clear(); t += size(m) * 1000 + size(s); });
  let u = 0; for (let i = 0; i < N; i++) { u += s.size; if (i % 100 === 0) s.add('x' + i); }
  log(t, u, m.size, s.size);
  const own = new Set([1, 2]); Object.defineProperty(own, 'size', { value: 'own' });
  const mixed = [m, s, { size: 5 }, { size: 6, a: 1 }, own, [1], 'str', new Map([[1, 2]])];
  log(mixed.map(o => rep(() => size(o))).join());
  let k = 0; for (let i = 0; i < N; i++) k += mixed[i % 4].size; log(k);
  log(tried(() => rep(i => size(i < 250 ? s : null))));
  const d = Object.getOwnPropertyDescriptor(Set.prototype, 'size');
  Object.defineProperty(Set.prototype, 'size', { get() { return -1; }, configurable: true });
  log(rep(() => size(s)), rep(() => size(m)));
  delete Set.prototype.size; log(rep(() => size(s)));
  Object.defineProperty(Set.prototype, 'size', d); log(rep(() => size(s)));
  log(tried(() => size(Object.create(Set.prototype))));
}

// ── classes that extend a built-in ─────────────────────────────────────────
{
  class T extends Set {
    constructor(o) { super(); this[W] = o; this.name = 'n' + o; }
    get length() { return this.size; }
    get value() { return [...this].join(' '); }
    get owner() { return this[W]; }
    add(...l) { for (const x of l) if (x) super.add(x); return this; }
    twice() { return this[W] * 2 + this.size; }
  }
  const read = o => `${o.length}|${o.value}|${o.owner}|${o.name}|${o.size}|${o.twice()}|${o.none}`;
  let last; rep(i => { const t = new T(i); t.add('a', '', 'b' + (i % 3)); last = read(t); });
  log(last);
  const t = new T(1); t.add('q');
  const own = o => o.name, len = o => o.length, none = o => o.none, value = o => o.value;
  log(rep(() => own(t)), rep(() => len(t)), rep(() => none(t)), rep(() => value(t)));
  t.name = 'changed'; log(rep(() => own(t))); delete t.name; log(rep(() => own(t)));
  T.prototype.name = 'proto'; T.prototype.none = 'now'; log(rep(() => own(t)), rep(() => none(t)));
  Object.defineProperty(t, 'length', { get() { return 'own ' + this.size; }, configurable: true }); log(rep(() => len(t)));
  delete t.length; log(rep(() => len(t)));
  Object.defineProperty(T.prototype, 'length', { get: () => 'arrow', configurable: true }); log(rep(() => len(t)));
  delete T.prototype.length; log(rep(() => len(t)));
  Object.setPrototypeOf(t, { get length() { return 'other'; }, none: 0 }); log(rep(() => len(t)), rep(() => none(t)));
  Object.setPrototypeOf(t, null); log(rep(() => len(t)));
  const f = Object.freeze(new T(3)); log(tried(() => { f.name = 1; }), own(f), tried(() => { f.fresh = 1; }));
}
{
  class L extends Array { constructor(o) { super(); this.o = o; } get first() { return this[0]; } get count() { return this.length; } item(i) { return i < this.length ? this[i] : null; } }
  const g = l => `${l.first}|${l.count}|${l.length}|${l.o}|${l.item(1)}|${l.item(9)}|${l.zip}`;
  let r; rep(i => { const l = new L(i); l.push(i, i + 1); r = g(l); }); log(r);
  const l = new L('o'); l.push(4, 5, 6); const len = o => o.length; log(rep(() => len(l)), rep(i => { l.length = 3 - (i % 2); return l.length; }));
  log(l.map(x => x * 2) instanceof L, JSON.stringify(l), Object.keys(l).join());
  class M extends Map { get(k) { return super.get(k) ?? 'none'; } get size2() { return this.size * 2; } }
  const m = new M([[1, 'a']]); log(rep(() => m.get(1)), rep(() => m.get(2)), rep(() => m.size2), rep(() => m.size), m instanceof M);
  class WM extends WeakMap { get tag() { return 'wm' + this.x; } } const wm = new WM(); wm.x = 1; log(rep(() => wm.tag));
  class DT extends Date { get y() { return this.getUTCFullYear(); } } const dt = new DT(0); dt.z = 2; log(rep(() => dt.y + dt.z));
  class PR extends Promise { get kind() { return 'pr' + (this.q ?? ''); } } const pr = PR.resolve(1); pr.q = 5; log(rep(() => pr.kind));
  class ER extends Error { get code() { return 'E' + this.n; } } const er = new ER('m'); er.n = 3; log(rep(() => er.code + er.message));
}
// Constructing them.
{
  const adds = [];
  class A extends Set { constructor(x) { super(x); this.k = 1; } add(v) { adds.push(v); return super.add(v); } }
  class B extends Map { constructor(x) { super(x); this.k = 2; } }
  class C extends A { } class D extends Set { f = this.size; }
  const mk = [() => new A(), () => new A(null), () => new A(undefined), () => new A([1, 2]), () => new A('ab'), () => new B(), () => new B([[1, 2]]), () => new C(), () => new C([5]), () => new D(), () => new D([1, 1, 2])];
  let sz = 0; rep(i => { const o = mk[i % mk.length](); if (o.k !== 1 && o.k !== 2 && o.f !== o.size) log('bad', i); sz += o.size; });
  log(sz, adds.length, adds.slice(0, 6).join());
  log(tried(() => new A(5)), tried(() => new B([1])));
  log(mk.map(f => f()).map(o => `${o.constructor.name}${o.size}${Object.keys(o)}`).join(' '));
  const viaR = Reflect.construct(A, [], B); log(viaR instanceof B, viaR instanceof A, tried(() => Set.prototype.has.call(viaR, 1)), tried(() => viaR.size));
  const re = class extends Set { constructor() { super(); this.z = 1; } }; const mkRe = () => new re();
  rep(mkRe); Object.setPrototypeOf(re, Map); const after = rep(mkRe); log(tried(() => Map.prototype.set.call(after, 1, 2).size !== undefined), after instanceof Set);
  Object.setPrototypeOf(re, class { constructor() { this.plain = true; } }); log(Object.keys(rep(mkRe)).join());
  const add = Set.prototype.add; Set.prototype.add = function (v) { return add.call(this, v * 2); };
  log([...rep(() => new Set([1, 2]))].join(), [...rep(() => new D([1, 2]))].join(), [...rep(() => new D())].length); Set.prototype.add = add;
}
