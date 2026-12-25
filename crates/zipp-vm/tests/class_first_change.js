// The FIRST change to a class prototype happens after compiled code has learned the answer.
const has = (o, k) => o.hasOwnProperty(k), tag = o => Object.prototype.toString.call(o), out = [];
const keys = o => { const r = []; for (const k in o) r.push(k); return r.join('|'); };
const run = (w, ...os) => { let r; for (let i = 0; i < 3000; i++) r = os.map(o => has(o, 'a') + tag(o) + keys(o)); out.push(w + ' ' + r.join()); };
const make = () => { class A { constructor() { this.a = 1; } m() {} } class B extends A { constructor() { super(); this.b = 1; } n() {} } return [A, B, new A(), new B()]; };
{ const [A, B, a, b] = make(); run('1', a, b); A.prototype.hasOwnProperty = () => 'first'; run('1 own', a, b); }
{ const [A, B, a, b] = make(); run('2', a, b); B.prototype.hasOwnProperty = () => 'first'; run('2 own', a, b); }
{ const [A, B, a, b] = make(); run('3', a, b); A.prototype[Symbol.toStringTag] = 'first'; run('3 tag', a, b); }
{ const [A, B, a, b] = make(); run('4', a, b); Object.defineProperty(B.prototype, Symbol.toStringTag, { value: 'first' }); run('4 tag', a, b); }
{ const [A, B, a, b] = make(); run('5', a, b); A.prototype.extra = 1; run('5 key', a, b); A.prototype.more = 1; run('5 key 2', a, b); delete A.prototype.extra; run('5 gone', a, b); }
{ const [A, B, a, b] = make(); run('6', a, b); Object.defineProperty(A.prototype, 'm', { enumerable: true }); run('6 shown', a, b); }
{ const [A, B, a, b] = make(); run('7', a, b); Object.setPrototypeOf(B.prototype, { p: 1 }); run('7 moved', a, b); }
{ const [A, B, a, b] = make(); run('8', a, b); Object.setPrototypeOf(A.prototype, { p: 1 }); run('8 moved', a, b); }
{ const [A, B, a, b] = make(); run('9', a, b); Object.setPrototypeOf(a, { p: 1 }); run('9 one', a, b); }
{ const [A, B, a, b] = make(); const P = A.prototype, Q = B.prototype; run('10', a, b); P.x = 1; run('10 P', a, b); Q.a = 1; run('10 Q', a, b); Q.y = 1; run('10 y', a, b); }
{ const [A, B, a, b] = make(); run('11', a, b); Object.assign(B.prototype, { mix: 1 }); run('11 mixin', a, b); }
{ const [A, B, a, b] = make(); run('12', a, b); Object.prototype.top = 1; run('12 top', a, b); delete Object.prototype.top; run('12 back', a, b); }
{ class S { static s = 1; } run('13', S); S.t = 2; run('13 t', S); }
{ function F() { this.a = 1; } F.prototype.g = 1; const f = new F(); run('14', f); F.prototype.h = 1; run('14 h', f); F.prototype = {}; run('14 new', f, new F()); }
{ const o = Object.create({ up: 1 }); o.a = 1; run('15', o); const n = Object.create(null); n.a = 1; out.push(keys(n)); }
console.log(out.join('\n'));
