// Constructors with a rest parameter that is kept, counted, changed or passed
// on: compiled code calls them natively and makes the Array for them.
const log = (...a) => console.log(a.map(x => typeof x === 'string' ? x : JSON.stringify(x)).join(' '));
class Keep { constructor(...args) { this.args = args; } }
class KeepTail { constructor(a, b, ...rest) { this.a = a; this.b = b; this.rest = rest; } }
class Count { constructor(...args) { this.n = args.length; this.first = args[0]; this.last = args[args.length - 1]; } }
class Sum { constructor(...args) { let s = 0; for (const x of args) s += x; this.s = s; } }
class Push { constructor(...args) { args.push('more'); this.args = args; } }
class Return { constructor(...args) { return args; } }
class Fields { list = []; constructor(...args) { this.list.push(...args); } }
class Priv { #a; constructor(...args) { this.#a = args; } get n() { return this.#a.length; } toJSON() { return this.#a; } }
class Def { constructor(a = 7, ...rest) { this.a = a; this.r = rest; } }
class Pat { constructor({ x }, ...[p, q]) { this.x = x; this.p = p; this.q = q; } }
function Old(...args) { this.args = args; }
function OldTail(k, ...rest) { this.k = k; this.n = rest.length; }
function init(a, b, c) { this.n = arguments.length; this.sum = (a | 0) + (b | 0) + (c | 0); }
class Apply { constructor(...args) { init.apply(this, args); } }
class SubKeep extends Keep { constructor(...args) { super(...args); this.sub = args.length; } }
class SubKeep2 extends Keep { constructor(a, ...args) { super(a, 'mid', ...args); this.sub = a; } }
class SubImplicit extends KeepTail { }
class SubPlain extends KeepTail { constructor(a, b, c) { super(a, b, c, c); this.c = c; } }
class SubApply extends Apply { constructor(...args) { super(...args); this.z = 1; } }
class SubTwice extends SubKeep { constructor(...args) { super(args, ...args); this.t = args; } }
class SubMap extends Map { constructor(...args) { super(...args); this.m = args.length; } }
class SubArr extends Array { constructor(...args) { super(...args); this.m = args.length; } }
class SubErr extends Error { constructor(msg, ...rest) { super(msg); this.rest = rest; } }
class Pick extends Keep { constructor(...args) { if (args.length > 2) super(args.length); else super(...args); this.p = 1; } }
class Late extends Keep { constructor(...args) { const n = args.length; super(...args); this.n = n; } }
const shown = v => v instanceof Map ? [[...v], v.m] : v instanceof Array && v.m !== undefined ? [[...v], v.m] : v instanceof Error ? [v.message, v.rest] : v;
const each = [Keep, KeepTail, Count, Sum, Push, Return, Fields, Priv, Def, Old, OldTail, Apply, SubKeep, SubKeep2,
  SubImplicit, SubPlain, SubApply, SubTwice, SubArr, SubErr, Pick, Late];
const src = String(function make(C, n) {
  let last, h = 0;
  const seen = [];
  for (let i = 0; i < n; i++) {
    const os = [new C(), new C(i), new C(i, 2), new C(i, 2, 3), new C(i, 2, 3, 4), new C(i, 2, 3, 4, 5), new C(i, 2, 3, 4, 5, 6, 7, 8, 9, 10)];
    h = (h * 31 + (os[3].n | 0) + (os[4].s | 0) + (os[5].args ? os[5].args.length : 0) + (os[6].rest ? os[6].rest.length : 0)) | 0;
    if (i % 40 === 0) seen.push(os[2], os[4]);
    last = os;
  }
  return [h, last, seen];
});
for (const C of each) {
  const make = new Function('return ' + src)();
  const [h, last, seen] = make(C, 3000);
  log(C.name, h, last.map(shown));
  log(C.name, 'seen', seen.length, shown(seen[1]), shown(seen[seen.length - 1]), last.every(o => o instanceof C || C === Return));
  if (last[3].args) log(last[3].args !== last[4].args, Array.isArray(last[0].args), Object.getOwnPropertyNames(last[3]));
}
{
  const make = new Function('return ' + src)();
  log('Pat', (() => { let r; for (let i = 0; i < 2000; i++) r = [new Pat({ x: i }), new Pat({ x: i }, 1), new Pat({ x: 1 }, i, 2, 3)]; return r; })());
  log('Map', (() => { let r; for (let i = 0; i < 2000; i++) r = [new SubMap(), new SubMap([[i, 2]]), new SubMap([[1, i]], 5)]; return r.map(shown); })());
  let bad = 0; try { make(Pat, 1); } catch (e) { bad = e.constructor.name; } log(bad);
}
// One site that is given all of them, so its lane never fits.
{
  const site = (C, i) => new C(i, 2, 3);
  let h = 0; const out = {};
  for (let i = 0; i < 6000; i++) { const C = each[i % each.length]; const o = site(C, i); h = (h + (o.n | 0) + (o.args ? o.args.length : 0)) | 0; if (i > 5970) out[C.name] = shown(o); }
  log(h, out);
}
// Bodies that throw, stop halfway and see their own list change.
class Thrower { constructor(...args) { this.args = args; if (args[0] === 1500) throw new Error('at ' + args.length); } }
class SubThrower extends Thrower { constructor(...args) { super(...args); this.ok = 1; } }
class NoSuper extends Keep { constructor(...args) { if (args[0] !== 1500) super(...args); } }
class Twice extends Keep { constructor(...args) { super(...args); if (args[0] === 1500) super(...args); } }
class Deopt { constructor(...args) { this.v = args[0] + 1; this.w = args[1].k; this.args = args; } }
for (const C of [Thrower, SubThrower, NoSuper, Twice]) {
  let n = 0, msgs = [];
  for (let i = 0; i < 3000; i++) { try { n += new C(i, 2, 3).args.length; } catch (e) { msgs.push(e.constructor.name, e.message.length > 0); } }
  log(C.name, n, msgs);
}
{
  let r = [];
  for (let i = 0; i < 4000; i++) {
    const o = i === 3000 ? new Deopt('s', { z: 1, k: 'k' }, 3) : i === 3500 ? new Deopt(1.5, { y: 1, z: 1, k: null }) : new Deopt(i, { k: i }, i);
    if (i === 2999 || i === 3000 || i === 3001 || i === 3500) r.push(o);
  }
  log(r);
}
// `new.target`, `apply`, `Reflect.construct`, `bind` and spread calls of them.
class Target { constructor(...args) { this.t = new.target.name; this.args = args; } }
class SubTarget extends Target { constructor(...args) { super(...args); this.u = new.target.name; } }
{
  let r;
  const B = Keep.bind(null, 'b');
  for (let i = 0; i < 3000; i++) {
    const l = [i, 2, 3];
    r = [new Target(i, 2), new SubTarget(...l), Reflect.construct(Keep, l), Reflect.construct(SubKeep, l, Target), new B(i), new Keep(...l, ...l), new SubKeep(...[]), new Keep(...'abc')];
  }
  log(r.map(o => [o.constructor.name, o]));
}
// Callbacks with a rest parameter, called by built-in functions.
{
  let h = 0, got;
  const cb = (...a) => a.length;
  const tail = (x, ...a) => { got = a; return x + a[0]; };
  const obj = { get g() { return 1; }, toString(...a) { return 'o' + a.length; }, valueOf(...a) { return a.length; } };
  for (let i = 0; i < 3000; i++) {
    h += [1, 2, 3].map(cb).reduce((...a) => a[0] + a.length, 0);
    h += [i, 2].map(tail)[1];
    h += 'a-b'.replace(/-/g, (...a) => String(a.length)).length + (`${obj}`).length + (+obj);
    new Map([[1, 2]]).forEach((...a) => { h += a.length; });
  }
  log(h, got);
}
