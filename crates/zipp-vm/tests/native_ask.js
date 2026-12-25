const out = [], hop = Object.prototype.hasOwnProperty, ts = Object.prototype.toString, N = 400;
const say = (n, ...v) => out.push(n + ' ' + v.map(String).join(','));
const t = f => { try { return f(); } catch (e) { return e.name; } };
// Each question at its own site, asked often enough to be compiled.
const own = (o, k) => o.hasOwnProperty(k), ownA = o => o.hasOwnProperty('a'), ownC = (o, ks, i) => o.hasOwnProperty(ks[i]);
const call2 = (o, k) => hop.call(o, k), callC = (o, ks, i) => hop.call(o, ks[i]), any2 = (f, o, k) => f.call(o, k), any1 = (f, x) => f.call(x);
const tag = x => ts.call(x), tagA = (a, i) => ts.call(a[i]);
const cap = { hop, ts }, viaCap = (o, k) => cap.hop.call(o, k), tagCap = x => cap.ts.call(x);
class A { constructor() { this.a = 1; this.b = 2; } m() { return 1; } get g() { return 2; } }
class B extends A { constructor() { super(); this.c = 3; } }
class W { constructor() { this.a = 1; } hasOwnProperty(k) { return 'W' + k; } }
class L extends A { constructor() { super(); this.d = 1; } }
class Arr extends Array {} class Mp extends Map {} class Nul extends null { static make() { return Object.create(Nul.prototype); } }
class T1 { get [Symbol.toStringTag]() { return 'T1'; } } class T2 {} class Er extends Error {} class Er2 extends TypeError { get [Symbol.toStringTag]() { return 'E2'; } }
function Old() { this.a = 1; } Old.prototype.z = 1;
const sym = Symbol('s'), nul = Object.create(null), kid = Object.create({ a: 1 }), args = (function () { return arguments; })(1, 2);
nul.a = 1;
const shadow = { a: 1, hasOwnProperty: k => 'mine' + k }, getter = { get hasOwnProperty() { return k => 'got' + k; } };
const inherit = Object.create({ hasOwnProperty: k => 'up' + k }), prox = new Proxy({ a: 1 }, { getOwnPropertyDescriptor(o, k) { say('trap', String(k)); return Reflect.getOwnPropertyDescriptor(o, k); } });
const things = { plain: { a: 1 }, two: { b: 1, a: 2 }, undef: { a: undefined }, acc: { get a() { return 1; } }, idx: { 1: 'x', a: 1 }, a: new A(), b: new B(), w: new W(), old: new Old(), kid, nul, shadow, getter, inherit, arr: [1, , 3], arr2: Object.assign([1], { a: 1 }), sub: new Arr(1, 2), map: new Map(), mp: new Mp(), fn: Object.assign(function a(x) {}, { a: 1 }), str: 'abc', num: 5, bool: true, u: undefined, n: null, date: new Date(0), re: /a/g, err: new Error('x'), args, ta: new Uint8Array(2), box: new String('ab'), cls: A, frozen: Object.freeze({ a: 1 }), many: Object.fromEntries(Array.from({ length: 200 }, (_, i) => ['k' + i, i])), proto: Object.prototype, aproto: Array.prototype };
const keys = ['a', 'b', 'length', 'k7', '1', 1, 0, 1.5, -0, -1, 2 ** 32, 'hasOwnProperty', 'constructor', '__proto__', '', sym, null, undefined, true, 'k' + (things.str.length + 4), '@@toStringTag', Symbol.toStringTag, { toString() { return 'a'; } }];
things.sym = { [sym]: 1, [Symbol.toStringTag]: 'own' };
const all = [ownA, own, call2, viaCap, (o, k) => any2(hop, o, k)];
for (const name in things) {
  const o = things[name], row = [];
  for (const k of keys) for (const f of all.slice(1)) { let r; for (let i = 0; i < 3; i++) r = t(() => f(o, k)); row.push(typeof r === 'boolean' ? +r : r); }
  say(name, t(() => ownA(o)), row.join(''));
}
let n = 0; const objs = Object.values(things).filter(o => o && typeof o === 'object' && o !== prox), ks = ['a', 'b', 'c', 1, 'k9'];
for (let i = 0; i < N * 20; i++) { const o = objs[i % objs.length]; n += t(() => ownA(o)) === true ? 1 : 0; n += t(() => ownC(o, ks, i % 5)) === true ? 2 : 0; n += t(() => callC(o, ks, i % 5)) === true ? 3 : 0; }
say('mixed', n);
{ // A loop of its own, with nothing but the question.
  const o = new B(), p = { a: 1, 2: 1 }; let c = 0;
  for (let i = 0; i < 3000; i++) { if (o.hasOwnProperty(ks[i % 5])) c++; if (p.hasOwnProperty(i & 3)) c += 2; if (hop.call(p, i & 3)) c += 3; if (ts.call(i & 1 ? o : p) === '[object Object]') c += 5; }
  say('loop', c);
}
// What `call` stands for may change, and so may the function.
const fake = (o => { const f = function (k) { return 'user' + (this === o) + k; }; return f; })(things.plain);
for (let i = 0; i < N; i++) { any2(hop, things.plain, 'a'); any1(ts, things.plain); }
say('user fn', any2(fake, things.plain, 'a'), any1(fake, things.plain), any2(ts, things.plain, 'a'), any1(hop, things.plain), any2({ call: (o, k) => 'obj' + k }, 1, 'k'));
const values = { ...things, prox, revoked: 0, nan: NaN, sy: sym, big: 10n, set: new Set(), wm: new WeakMap(), ws: new WeakSet(), pr: Promise.resolve(), ab: new ArrayBuffer(1), dv: new DataView(new ArrayBuffer(1)), f64: new Float64Array(1), gen: (function* () {})(), genf: function* () {}, af: async () => {}, bound: any1.bind(null), nat: Math.max, ctor: Map, typeErr: new TypeError('t'), er: new Er('e'), er2: new Er2('e'), t1: new T1(), t2: new T2(), nulc: Nul.make(), math: Math, json: JSON, refl: Reflect, boxN: Object(1), boxB: Object(false), boxS: Object(sym), it: [][Symbol.iterator](), mit: new Map().entries(), px: new Proxy([], {}), pf: new Proxy(() => {}, {}), agg: new AggregateError([]), mproto: Map.prototype, eproto: Error.prototype, wr: new WeakRef({}), long: { __proto__: { [Symbol.toStringTag]: 'x'.repeat(100) } }, uni: { __proto__: { [Symbol.toStringTag]: 'é☃' } }, notStr: { __proto__: { [Symbol.toStringTag]: 5 } }, rope: { __proto__: { [Symbol.toStringTag]: 'ro' + things.str.repeat(9) } }, empty: { __proto__: { [Symbol.toStringTag]: '' } } };
{ const r = Proxy.revocable({}, {}); r.revoke(); values.revoked = r.proxy; }
const list = Object.values(values), names = Object.keys(values);
for (let i = 0; i < 3; i++) say('tags' + i, list.map((x, j) => names[j] + t(() => tag(x)).replace('object ', '') + t(() => tagCap(x)).length).join(' '));
let h = 0; for (let i = 0; i < N * 20; i++) { const s = t(() => tagA(list, i % list.length)); h = (Math.imul(h, 31) + s.length * 7 + s.charCodeAt(8)) | 0; } say('tag loop', h);
// Now change what the answers rest on, one thing at a time.
const probe = when => { let r = []; for (let i = 0; i < 40; i++) r = [things.plain, things.two, things.a, things.b, things.old, things.nul].map(o => t(() => ownA(o))).concat(t(() => ownC(things.a, ks, 1)), t(() => call2(things.b, 'c')), t(() => viaCap(things.b, 'q')), [things.plain, things.a, things.b, things.map, things.err, values.pr, things.arr, things.fn, things.date, 1, 'a', null].map(x => t(() => tag(x)))); say(when, r.join()); };
const real = Object.getOwnPropertyDescriptor(Object.prototype, 'hasOwnProperty'), realCall = Function.prototype.call, mapTag = Object.getOwnPropertyDescriptor(Map.prototype, Symbol.toStringTag);
probe('start');
A.prototype.hasOwnProperty = k => 'A' + k; probe('class method added'); delete A.prototype.hasOwnProperty; probe('and removed');
B.prototype.hasOwnProperty = k => 'B' + k; probe('subclass'); delete B.prototype.hasOwnProperty;
Object.setPrototypeOf(A.prototype, { hasOwnProperty: k => 'P' + k, [Symbol.toStringTag]: 'PT' }); probe('class proto moved'); Object.setPrototypeOf(A.prototype, Object.prototype); probe('and back');
things.a.hasOwnProperty = k => 'own' + k; probe('own on instance'); delete things.a.hasOwnProperty; probe('and deleted');
Object.setPrototypeOf(things.b, { hasOwnProperty: k => 'I' + k }); probe('instance proto'); Object.setPrototypeOf(things.b, B.prototype); probe('and back');
Object.prototype.hasOwnProperty = k => 'O' + k; probe('replaced'); Object.defineProperty(Object.prototype, 'hasOwnProperty', { get() { return () => 'G'; }, configurable: true }); probe('getter');
Object.defineProperty(Object.prototype, 'hasOwnProperty', real); probe('restored');
delete Object.prototype.hasOwnProperty; probe('gone'); Object.defineProperty(Object.prototype, 'hasOwnProperty', real); probe('restored again');
hop.call = (o, k) => 'hc' + k; ts.call = () => 'tc'; probe('own call'); delete hop.call; delete ts.call; probe('and deleted');
Function.prototype.call = function () { return 'FC'; }; probe('call replaced'); Function.prototype.call = realCall; probe('call restored');
Object.setPrototypeOf(ts, { call: () => 'pc' }); probe('proto of toString'); Object.setPrototypeOf(ts, Function.prototype); probe('and back');
Object.defineProperty(Map.prototype, Symbol.toStringTag, { value: 'Mine', configurable: true, writable: true }); probe('map tag'); Map.prototype[Symbol.toStringTag] = 'Next'; probe('map tag stored');
Map.prototype[Symbol.toStringTag] = 7; probe('map tag number'); delete Map.prototype[Symbol.toStringTag]; probe('map tag gone'); Object.defineProperty(Map.prototype, Symbol.toStringTag, mapTag); probe('map tag back');
Object.prototype[Symbol.toStringTag] = 'OP'; probe('object tag'); Object.prototype[Symbol.toStringTag] = 'OQ'; probe('object tag stored'); delete Object.prototype[Symbol.toStringTag]; probe('object tag gone');
Error.prototype[Symbol.toStringTag] = 'EP'; probe('error tag'); delete Error.prototype[Symbol.toStringTag];
things.err[Symbol.toStringTag] = 'own err'; probe('own error tag'); delete things.err[Symbol.toStringTag]; things.map[Symbol.toStringTag] = 'own map'; probe('own map tag'); delete things.map[Symbol.toStringTag];
Object.setPrototypeOf(things.map, null); probe('map without proto'); Object.setPrototypeOf(things.map, Set.prototype); probe('map as set');
say('constant key', (() => { let c = 0; const o = { x: 1 }; for (let i = 0; i < N; i++) { if (i === N - 5) delete o.x; if (o.hasOwnProperty('x')) c++; } return c; })());
console.log(out.join('\n'));
