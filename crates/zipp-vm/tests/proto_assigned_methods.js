// Functions assigned to a class's prototype object, called and read until the
// caches and the compiled code hold them, then changed in every way there is.
const out = [];
const hot = (f, n = 3000) => { let r; for (let i = 0; i < n; i++) r = f(i); return r; };
const say = (name, ...v) => out.push(name + ': ' + v.map(String).join(' '));

{ // assigned, assigned anew, deleted, put back
  class C { constructor() { this.x = 2; } declared() { return 'd' + this.x; } }
  C.prototype.m = function (a) { return this.x + a; };
  const o = new C(), call = i => o.m(i), read = () => o.m;
  say('assigned', hot(call), hot(read) === C.prototype.m);
  C.prototype.m = function (a) { return this.x * a; };
  say('assigned anew', call(10), hot(call), read() === C.prototype.m);
  const old = C.prototype.m;
  delete C.prototype.m;
  let e; try { call(1); } catch (x) { e = x.constructor.name; }
  say('deleted', e, read());
  Object.prototype.m = function () { return 'from Object.prototype'; };
  say('past the class', call(1), hot(call));
  delete Object.prototype.m;
  C.prototype.m = old;
  say('put back', call(10), hot(call));
}
{ // a declared method assigned anew
  class C { m() { return 'declared'; } n() { return 'n'; } }
  const o = new C(), call = () => o.m() + o.n();
  say('declared', hot(call));
  C.prototype.m = function () { return 'patched'; };
  say('patched', call(), hot(call));
  C.prototype.m = function () { return 'patched twice'; };
  say('patched twice', call(), hot(call));
  delete C.prototype.n;
  let e; try { call(); } catch (x) { e = x.constructor.name; }
  say('deleted', e);
}
{ // a nearer level gains the key: made late, or already there
  class A {} class B extends A {} class D extends B {}
  A.prototype.m = function () { return 'A'; };
  const d = new D(), b = new B(), call = () => d.m() + b.m();
  say('from A', hot(call));
  B.prototype.m = function () { return 'B'; };
  say('from B', call(), hot(call));
  D.prototype.m = function () { return 'D'; };
  say('from D', call(), hot(call));
  delete B.prototype.m;
  say('B deleted', call(), hot(call));
  delete D.prototype.m;
  say('D deleted', call(), hot(call));
}
{ // the other kinds of property under the key
  class C {} const o = new C(), call = () => o.m(), read = () => typeof o.m;
  C.prototype.m = function () { return 'function'; };
  say('function', hot(call), hot(read));
  Object.defineProperty(C.prototype, 'm', { get() { return () => 'getter'; }, configurable: true });
  say('getter', call(), hot(call), hot(read));
  Object.defineProperty(C.prototype, 'm', { value: () => 'arrow ' + typeof this, writable: true, configurable: true });
  say('arrow', call(), hot(call));
  C.prototype.m = 7;
  let e; try { call(); } catch (x) { e = x.constructor.name; }
  say('number', e, read(), hot(read));
  C.prototype.m = async function () { return 1; };
  say('async', call() instanceof Promise, hot(() => call() instanceof Promise, 500));
  C.prototype.m = function* () { yield 5; };
  say('generator', [...call()], hot(() => [...call()][0], 500));
  C.prototype.m = class { constructor() { this.k = 1; } };
  try { e = 'none'; call(); } catch (x) { e = x.constructor.name; }
  say('class', e);
  C.prototype.m = Math.max;
  say('native', call(), hot(call));
}
{ // an own property over the inherited one, and gone again
  class C { constructor(own) { if (own) this.m = () => 'own'; } }
  C.prototype.m = function () { return 'proto'; };
  const p = new C(false), q = new C(true), call = o => o.m();
  say('two layouts', hot(i => call(i & 1 ? p : q)), hot(i => call(i & 1 ? q : p)));
  p.m = () => 'own now';
  say('shadowed', call(p), hot(() => call(p)));
  delete p.m;
  say('uncovered', call(p), hot(() => call(p)));
  const made = hot(i => { const o = new C(false); o.m = i; return o.m; });
  say('appended', made, Object.keys(Object.assign(new C(false), { m: 1 })));
}
{ // what the write goes by: read-only, frozen, a setter
  'use strict';
  class C {} C.prototype.m = function () { return 'kept'; };
  const o = new C(), call = () => o.m(), put = v => { const t = new C(); try { Reflect.set(t, 'm', v); } catch {} return Object.hasOwn(t, 'm'); };
  say('writable', hot(call), hot(put));
  Object.freeze(C.prototype);
  say('frozen', call(), put(1), hot(put), hot(call));
  try { C.prototype.m = 1; } catch {}
  say('still', call());
}
{ // links changed
  class A {} class C extends A {} const o = new C(), call = () => o.m();
  A.prototype.m = function () { return 'A'; };
  say('linked', hot(call));
  Object.setPrototypeOf(C.prototype, { m() { return 'other'; } });
  say('relinked', call(), hot(call));
  const p = new C();
  Object.setPrototypeOf(p, { m() { return 'own link'; } });
  say('an instance', p.m(), hot(() => p.m()), call());
}
{ // a class that extends a function, and one that extends null
  function F() {} F.prototype.m = function () { return 'F'; };
  class C extends F {} const o = new C(), call = () => o.m();
  say('function parent', hot(call));
  C.prototype.m = function () { return 'C'; };
  say('its own', call(), hot(call));
  F.prototype.k = function () { return 'k'; };
  say('late', hot(() => o.k()));
  class N extends null { static make() { return Object.create(N.prototype); } }
  N.prototype.m = function () { return 'N'; };
  const n = N.make();
  say('null parent', n.m(), hot(() => n.m()));
}
{ // `this`, arguments, a rest parameter, super and new.target through such a method
  class A { name() { return 'A.name'; } }
  class C extends A { constructor() { super(); this.v = [1, 2, 3]; } }
  C.prototype.sum = function (...xs) { return xs.length + this.v.length + arguments.length; };
  C.prototype.pass = function () { return this.sum.apply(this, arguments); };
  C.prototype.self = function () { return this; };
  C.prototype.nt = function () { return new.target === undefined; };
  C.prototype.up = { __proto__: { up() { return 'home super'; } }, up() { return super.up() + this.v.length; } }.up;
  const o = new C();
  say('arguments', hot(i => o.sum(i, i)), hot(i => o.pass(i, 1, 2)), hot(() => o.self() === o), hot(() => o.nt()), hot(() => o.up()));
  say('constructor', hot(() => o.constructor === C), hot(() => o.constructor.name));
}
{ // changed often under the caches, and state kept on a prototype
  class C { get() { return C.prototype.count; } } C.prototype.count = 0;
  const o = new C(); let s = 0;
  for (let k = 0; k < 40; k++) {
    C.prototype.m = function () { return k; };
    for (let i = 0; i < 200; i++) { s += o.m(); C.prototype.count++; }
  }
  say('often', s, o.get(), o.count);
}
{ // changed by the method itself, while it runs
  class C {} let n = 0;
  C.prototype.m = function () { if (++n === 2500) C.prototype.m = function () { return 'second'; }; return 'first'; };
  const o = new C(); let first = 0, second = 0;
  for (let i = 0; i < 5000; i++) o.m() === 'first' ? first++ : second++;
  say('by itself', first, second);
}
{ // sloppy methods called on objects without a shared layout
  const table = { x: 5, a() { return 1; }, b: function () { return this.x; }, c: () => 2, rest: function (...r) { return this === table ? r.length : -1; } };
  const cut = { gone: 1, x: 6, rest: function (...r) { return this === cut ? r.length : -1; } }; delete cut.gone;
  const list = [1, 2]; list.rest = function (...r) { return this === list ? r.length : -1; };
  const date = new Date(0); date.rest = function (...r) { return this === date ? r.length : -1; };
  const bytes = new Uint8Array(4); bytes.rest = function (...r) { return this === bytes ? r.length : -1; };
  for (const [k, o] of Object.entries({ table, cut, list, date, bytes })) say(k, hot(i => o.rest(i, 1, 2)), hot(i => o.rest.call(o, i)), hot(i => o.rest.apply(o, [i, 1])));
  const kind = function (...r) { return typeof this + (this instanceof String || this instanceof Symbol || this instanceof BigInt) + r.length; };
  String.prototype.kind = Symbol.prototype.kind = BigInt.prototype.kind = kind;
  const rope = 'left half of a rope ' + String(Math.sqrt(16)) + ' and its right half';
  for (const v of [rope, '', 'flat', Symbol('s'), 10n, 1n << 200n]) say('primitive', hot(() => v.kind(1)), hot(() => kind.call(v, 1, 2)));
  delete String.prototype.kind; delete Symbol.prototype.kind; delete BigInt.prototype.kind;
}
console.log(out.join('\n'));
