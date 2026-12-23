// Static members of classes: read, written and called in compiled code, and
// everything that may move, replace, hide or lock one while that code runs.
const N = 3000;
let bad = 0;
function check(name, got, want) {
  if (!Object.is(got, want)) { bad++; console.log('FAIL', name, String(got), String(want)); }
}
function throwsType(name, f) {
  let e = 'nothing';
  try { f(); } catch (x) { e = x.name; }
  check(name, e, 'TypeError');
}
const hot = (f, n = N) => { let r; for (let i = 0; i < n; i++) r = f(i); return r; };

// Plain use.
class A {
  static n = 0; static s = 'a'; static list = [];
  static inc() { A.n++; }
  static tinc() { return ++this.n; }
  static get() { return A.n; }
  static set(v) { A.n = v; }
  static add(a, b) { return a + b; }
  static fib(n) { return n < 2 ? n : A.fib(n - 1) + A.fib(n - 2); }
  static many(a) { let t = 0; for (let i = 0; i < a; i++) t += A.add(i, this.n & 1); return t; }
  bump() { A.n += 2; return A.get(); }
  static keep(o) { A.last = o; return A.last; }
  static last = null;
}
hot(() => A.inc()); check('inc', A.n, N);
hot(() => A.tinc()); check('this inc', A.n, 2 * N);
hot(i => A.set(i)); check('set', A.get(), N - 1);
hot(() => { A.n += 1; }); check('direct', A.n, 2 * N - 1);
const a = new A(); hot(() => a.bump()); check('from an instance', A.n, 4 * N - 1);
check('call', hot(i => A.add(i, 1)), N);
check('string call', A.add('x', 'y'), 'xy');
check('recursion', hot(() => A.fib(9), 300), 34);
A.set(1); check('loop inside', hot(() => A.many(10), 500), 55);
A.set(2 ** 31 - 2); hot(() => A.inc(), 5); check('past int32', A.n, 2 ** 31 + 3);
A.set('s'); hot(() => A.tinc(), 2); check('not a number', A.n, NaN);

// Young values in an old class.
{
  let sum = 0;
  for (let i = 0; i < 20 * N; i++) {
    const o = A.keep({ i, p: [i] });
    if (i % 1000 === 999) { let junk = []; for (let k = 0; k < 3000; k++) junk.push({ k }); sum += A.last.p[0] === i && A.last === o ? 1 : 0; }
  }
  check('young values', sum, 20 * N / 1000);
}

// A replaced method: plainly, by definition, by a compiled store.
class R { static m() { return 1; } static k() { return 10; } static cb = null; static put(f) { R.cb = f; } static g() { return 100; } }
const rm = () => R.m(), rk = () => R.k(), rg = () => R.g(), rc = () => R.cb();
check('method', hot(rm), 1);
R.m = () => 2; check('replaced', rm(), 2); check('replaced, hot', hot(rm), 2);
R.m = () => 3; check('replaced again', rm(), 3);
const setM = f => { R.m = f; };
hot(i => setM(() => i)); check('replaced each time', rm(), N - 1);
for (let i = 0; i < N; i++) { const j = i; setM(() => j); if (rm() !== i) { check('replaced and called', rm(), i); break; } }
check('second method', hot(rk), 10);
Object.defineProperty(R, 'k', { value: () => 11, writable: true, configurable: true }); check('defined', rk(), 11);
check('defined, hot', hot(rk), 11);
Object.defineProperty(R, 'k', { get() { return () => 12; }, configurable: true }); check('getter for a method', rk(), 12);
check('getter, hot', hot(rk), 12);
hot(() => R.put(null)); hot(() => R.put(() => 5));
check('callback', hot(rc), 5);
R.put(() => 6); check('callback replaced', rc(), 6);
hot(i => R.put(() => i)); check('callback replaced, hot', rc(), N - 1);
check('before delete', hot(rg), 100);
delete R.g; throwsType('deleted', rg);
R.g = 7; throwsType('not callable', rg);

// A data member becomes an accessor, goes, comes back, and moves.
class D { static a = 1; static b = 2; static c = 3; static rc() { return D.c; } static wc(v) { 'use strict'; D.c = v; } }
hot(i => D.wc(i)); check('member', hot(() => D.rc()), N - 1);
delete D.a; check('after a shift', D.rc(), N - 1);
D.wc(5); check('written after a shift', D.c, 5); check('its neighbour', D.b, 2);
hot(i => D.wc(i));
for (let i = 0; i < 50; i++) D['x' + i] = i;
check('after growing', D.rc(), N - 1); D.wc(8); check('written after growing', D.c, 8);
hot(() => D.rc()); hot(i => D.wc(i));
let seen = 0;
Object.defineProperty(D, 'c', { get() { return 'g'; }, set(v) { seen = v; }, configurable: true });
check('getter', D.rc(), 'g'); D.wc(9); check('setter', seen, 9);
hot(() => D.rc()); hot(i => D.wc(i)); check('setter, hot', seen, N - 1);
delete D.c; check('gone', D.rc(), undefined);
D.wc(4); check('back', D.rc(), 4);
hot(() => D.rc()); hot(i => D.wc(i));
Object.defineProperty(D, 'c', { writable: false }); throwsType('read-only', () => D.wc(1)); check('unchanged', D.rc(), N - 1);

class Z { static v = 0; static w(x) { Z.v = x; } static m() { return 1; } }
hot(i => Z.w(i)); hot(() => Z.m());
Object.freeze(Z); throwsType('frozen', () => Z.w(1)); check('frozen value', Z.v, N - 1);
throwsType('frozen method', () => { 'use strict'; Z.m = null; }); check('frozen call', Z.m(), 1);

// Inherited members.
class P { static n = 1; static m() { return 'P'; } static who() { return this.tag; } static tag = 'p'; static up() { return ++this.n; } }
class C extends P { static r() { return C.n; } static call() { return C.m(); } static w(v) { C.n = v; } }
class G extends C { static tag = 'g'; static r2() { return G.n; } static c2() { return G.m(); } }
check('inherited', hot(() => C.r()), 1); check('inherited twice', hot(() => G.r2()), 1);
check('inherited call', hot(() => C.call()), 'P'); check('inherited call twice', hot(() => G.c2()), 'P');
P.n = 5; check('parent written', C.r() + G.r2(), 10);
P.m = () => 'Q'; check('parent replaced', C.call() + G.c2(), 'QQ');
hot(() => C.call()); hot(() => G.c2());
C.m = () => 'C'; check('shadowed', C.call() + G.c2() + P.m(), 'CCQ');
C.w(9); check('own after a write', `${P.n} ${C.r()} ${G.r2()}`, '5 9 9');
hot(i => C.w(i)); check('own, hot', `${P.n} ${C.r()} ${G.r2()}`, `5 ${N - 1} ${N - 1}`);
check('this of each', hot(() => P.who() + C.who() + G.who()), 'ppg');
hot(() => P.up()); check('up', P.n, 5 + N); check('others', C.n, N - 1);
hot(() => G.up()); check('up makes an own one', `${P.n} ${C.n} ${G.n}`, `${5 + N} ${N - 1} ${N - 1 + N}`);
class Other { static n = 'other'; static m() { return 'O'; } }
class M1 extends P { static r() { return M1.n; } static c() { return M1.m(); } }
hot(() => M1.r()); hot(() => M1.c());
Object.setPrototypeOf(M1, Other); check('another parent', M1.r() + M1.c(), 'otherO');
hot(() => M1.r()); hot(() => M1.c()); check('another parent, hot', M1.r() + M1.c(), 'otherO');

// The class changes under a loop that names it.
class L { static n = 0; static m(x) { return x; } }
function loop(n, at, f) {
  let t = 0;
  for (let i = 0; i < n; i++) { L.n++; t += L.m(1); if (i === at) f(); t += L.n & 0; }
  return t;
}
hot(() => loop(20, -1), 200); const l0 = L.n;
check('loop', loop(1000, 500, () => { for (let i = 0; i < 40; i++) L['y' + i] = i; }), 1000); check('loop count', L.n, l0 + 1000);
check('loop replaced', loop(1000, 499, () => { L.m = x => x + 1; }), 1000 + 500);
check('loop member replaced', loop(10, 4, () => { L.n = 'z'; }), 20); check('NaN', L.n, NaN);

// One class expression, many classes; classes in functions; other holders.
const mk = k => class T { static k = k; static hits = 0; static get() { T.hits++; return T.k; } static me() { return this.k; } };
{
  const ts = [mk(1), mk(2), mk(3)];
  let t = 0;
  for (let i = 0; i < N; i++) t += ts[i % 3].get() + ts[(i + 1) % 3].me();
  check('mixins', t, 4 * N); check('mixin hits', ts.map(c => c.hits).join(), '1000,1000,1000');
}
(() => {
  class In { static n = 0; static m() { return In.n++; } static data = { q: 1 }; }
  const f = () => { In.m(); In.data.q++; return In.n; };
  hot(f); check('in a function', In.n, N); check('through an object', In.data.q, N + 1);
  In.data = { r: 1, q: 5 }; f(); check('object replaced', In.data.q, 6);
})();
class Reg { static Kind = class { static count = 0; static add() { return ++Reg.Kind.count; } }; }
hot(() => Reg.Kind.add()); check('class in a class', Reg.Kind.count, N);
Reg.Kind = class { static count = 100; static add() { return ++Reg.Kind.count; } };
hot(() => Reg.Kind.add(), 5); check('another class in it', Reg.Kind.count, 105);

// Constructors that count, and functions that write and then go on.
class Id { static next = 0; static made = null; constructor(x) { this.id = Id.next++; this.x = x; } }
{ let o; for (let i = 0; i < N; i++) o = new Id(i); check('ids', o.id, N - 1); check('next', Id.next, N); }
class W { static a = 0; static b = 0; static both(v) { W.a = v; W.b = v + 1; return W.a + W.b; } static far(v, o) { W.a = v; return o.x.y; } static undo(v) { W.a++; return v + 1; } }
check('two writes', hot(i => W.both(i)), 2 * N - 1);
hot(i => W.far(i, { x: { y: 1 } })); throwsType('write, then throw', () => W.far(-1, {})); check('written before', W.a, -1);
W.a = 0; hot(i => W.undo(i)); check('writes once', W.a, N); check('writes once, string', W.undo('q') + W.a, 'q1' + (N + 1));
check('writes once, float', W.undo(0.5) + W.a, 1.5 + N + 2);

// Names a class has of its own, and members no slot has.
class Nm { static q = 1; static f() { return Nm.name + Nm.length + typeof Nm.prototype + Nm.nope + Nm.call.name; } }
check('its own names', hot(() => Nm.f()), 'Nm0objectundefinedcall');
class Priv { static #n = 0; static #m() { return ++Priv.#n; } static go() { return Priv.#m() + Priv.#n; } }
hot(() => Priv.go()); check('private', Priv.go(), 2 * (N + 1));
if (!bad) console.log('ok');
