// Every use of `arguments` that a plain list of them can stand in for, warm in
// every tier, and then whatever would tell the list from the object.
const out = [];
const show = v => typeof v === 'function' ? 'fn' : typeof v === 'symbol' ? 'sym' : v === undefined ? 'undef'
  : Object.is(v, -0) ? '-0' : typeof v === 'object' && v !== null ? Object.prototype.toString.call(v) + JSON.stringify(v) : String(v);
const line = (n, f) => { let r; try { r = f(); } catch (e) { r = e.name + (/^boom/.test(e.message) ? e.message : ''); } out.push(n + ' = ' + show(r)); };
const warm = (f, ...a) => { let r; for (let i = 0; i < 3000; i++) r = f(...a); return r; };

function sum() { let t = 0; for (let i = 0; i < arguments.length; i++) t += arguments[i]; return t; }
function sumDown() { var t = 0, i = arguments.length; while (i--) t = t * 3 + arguments[i]; return t; }
function sumStrict() { 'use strict'; let t = 0; for (var i = 0, n = arguments.length; i < n; i++) t += arguments[i]; return t; }
function copy() { var a = new Array(arguments.length); for (var i = 0; i < a.length; i++) a[i] = arguments[i]; return a; }
function rest1() { var a = [], n = arguments.length; for (var i = 1; i < n; i++) a.push(arguments[i]); return a; }
function first() { return arguments[0]; }
function third() { return arguments[2]; }
function dflt() { var a = arguments.length > 0 && arguments[0] !== undefined ? arguments[0] : 'a'; var b = arguments.length > 1 && arguments[1] !== undefined ? arguments[1] : 'b'; return a + b; }
function at(k) { return function () { return arguments[k]; }; }
function join() { let s = ''; for (const x of arguments) s += x + ';'; return s; }
function spread() { return [...arguments]; }
function spreadMid() { return [0, ...arguments, 9]; }
function callSpread() { return sum(...arguments); }
function callSpread2() { return sum(1, ...arguments, 2); }
function newSpread() { return new Holder(...arguments).a; }
function fwd() { return sum.apply(this, arguments); }
function fwdNull() { return copy.apply(null, arguments); }
function fwdThis() { return who.apply(this, arguments); }
function who() { return typeof this + ':' + (this && this.tag) + ':' + arguments.length; }
function slice0() { return Array.prototype.slice.call(arguments); }
function slice1() { return [].slice.call(arguments, 1); }
const slice = Array.prototype.slice;
function slice2() { return slice.call(arguments, 1, 3); }
function sliceNeg() { return slice.call(arguments, -2); }
function twice() { const a = sum.apply(this, arguments); return a + arguments.length + sum.apply(this, arguments); }
function branchy() { if (arguments.length > 2) return arguments[2]; if (arguments.length > 1) return sum.apply(null, arguments); return arguments[0]; }
function nested() { const inner = function () { return arguments.length + ':' + arguments[0]; }; return inner(arguments[1], arguments[0]) + '|' + arguments.length; }
function caught() { try { return thrower.apply(this, arguments); } catch (e) { return e.message + arguments[0] + arguments.length; } finally { sink += arguments.length; } }
function thrower() { throw new Error('boom' + arguments.length); }
function deep() { return arguments[0] > 0 ? deep(arguments[0] - 1, arguments[1] + 1) : arguments[1]; }
function recur() { return arguments[0] ? recur.apply(null, [arguments[0] - 1, arguments[1] + arguments[0]]) : arguments[1]; }
let sink = 0;
class Holder { constructor() { this.a = [...arguments]; this.n = arguments.length; } }
class Base { constructor(a, b) { this.a = a; this.b = b; } m() { return arguments.length + (arguments[0] | 0); } static s() { return arguments[1]; } get g() { return arguments.length; } }
class Derived extends Base { constructor() { super(...arguments); this.c = arguments.length; } m() { return super.m.apply(this, arguments) + 100; } n() { return super.m(...arguments); } }
function OldBase(a) { this.a = a; } function Old() { var _this = OldBase !== null && OldBase.apply(this, arguments) || this; _this.n = arguments.length; return _this; }
const obj = { tag: 'T', fwdThis, m() { return this.tag + arguments[0]; } };

const all = () => {
  line('sum', () => warm(sum, 1, 2, 3)); line('sum doubles', () => warm(sum, 1.5, 2.25)); line('sum strings', () => warm(sum, 'a', 1)); line('sum none', () => warm(sum));
  line('sumDown', () => warm(sumDown, 4, 5, 6)); line('sumStrict', () => warm(sumStrict, 4, 5, 6)); line('copy', () => warm(copy, 1, 'x', null)); line('rest1', () => warm(rest1, 1, 2, 3));
  line('first', () => warm(first, 7)); line('first none', () => warm(first)); line('third', () => warm(third, 1, 2)); line('third 3', () => warm(third, 1, 2, 3));
  line('dflt', () => warm(dflt) + warm(dflt, 'x') + warm(dflt, undefined, 'y') + warm(dflt, 1, 2, 3));
  line('join', () => warm(join, 1, 'b', null)); line('spread', () => warm(spread, 1, undefined, 3) ); line('spreadMid', () => warm(spreadMid, 1, 2));
  line('callSpread', () => warm(callSpread, 1, 2, 3)); line('callSpread2', () => warm(callSpread2, 10, 20)); line('newSpread', () => warm(newSpread, 1, 2));
  line('fwd', () => warm(fwd, 1, 2, 3)); line('fwdNull', () => warm(fwdNull, 1, 2, 3)); line('fwdThis', () => warm(fwdThis, 1)); line('fwdThis obj', () => { let r; for (let i = 0; i < 3000; i++) r = obj.fwdThis(1, 2); return r; });
  line('slice0', () => warm(slice0, 1, 2, 3)); line('slice1', () => warm(slice1, 1, 2, 3)); line('slice2', () => warm(slice2, 1, 2, 3, 4)); line('sliceNeg', () => warm(sliceNeg, 1, 2, 3, 4));
  line('slice0 is an Array', () => Array.isArray(slice0(1)) && Object.getPrototypeOf(slice0(1)) === Array.prototype);
  line('twice', () => warm(twice, 1, 2)); line('branchy', () => warm(branchy, 1) + warm(branchy, 1, 2) + warm(branchy, 1, 2, 9)); line('nested', () => warm(nested, 1, 2)); line('caught', () => warm(caught, 5, 6));
  line('deep', () => warm(deep, 6, 0)); line('recur', () => warm(recur, 5, 0));
  line('Holder', () => { let r; for (let i = 0; i < 3000; i++) r = new Holder(i, 'q'); return r; }); line('Derived', () => { let r; for (let i = 0; i < 3000; i++) r = new Derived(i, 'q', 3); return r; });
  line('Derived.m', () => { const d = new Derived(1, 2); let r = 0; for (let i = 0; i < 3000; i++) r += d.m(i, 1) + d.n(1, 2, 3); return r; }); line('Base.s', () => { let r; for (let i = 0; i < 3000; i++) r = Base.s(1, i); return r; }); line('getter', () => new Base().g);
  line('Old', () => { let r; for (let i = 0; i < 3000; i++) r = new Old(i, 2); return r; }); line('obj.m', () => { let r; for (let i = 0; i < 3000; i++) r = obj.m(i); return r; });
  for (const k of [0, 1, 2, 5, -1, -0, 1.5, '0', '1', '01', 'length', 'callee', 'x', undefined, null, true, NaN, Infinity, 4294967295, 1e10, Symbol.iterator, 'toString', 'map', 'push', { toString() { return '1'; } }, [0]]) {
    const f = at(k); line('at ' + (typeof k === 'object' && k ? 'object' : show(k)), () => { let r; for (let i = 0; i < 60; i++) r = f('p', 'q'); return typeof r === 'function' && typeof k !== 'string' ? r === Array.prototype.values : r; });
  }
  const mixed = function () { return arguments[arguments[0]]; };
  line('mixed keys', () => { let s = ''; for (let i = 0; i < 4000; i++) { const r = mixed(i % 700 === 699 ? 'length' : i % 3, 'b', 'c'); if (i % 233 === 0) s += show(r) + ','; } return s; });
};
out.push('-- as it is'); all();

out.push('-- an apply that is not the built-in one');
{
  const seen = [];
  const look = function (t, a) { return [Object.prototype.toString.call(a), Array.isArray(a), a.length, a[0], Object.getPrototypeOf(a) === Object.prototype, typeof a.map, Object.keys(a).join()].join(); };
  const f1 = function () { return target.apply(this, arguments); };
  let target = function () { return arguments.length; };
  line('plain', () => warm(f1, 1, 2));
  target.apply = look; line('own apply', () => f1(1, 2)); line('own apply, warm', () => warm(f1, 1, 2));
  target = { apply: look }; line('object with apply', () => warm(f1, 3)); target = { apply(t, a) { a[0] = 'w'; a.length = 1; return a; } }; line('it may write', () => f1(1, 2, 3));
  target = new Proxy(function () { return 'P' + arguments.length; }, { get(t, k, r) { seen.push(String(k)); return Reflect.get(t, k, r); } }); line('proxy', () => f1(1, 2) + seen);
  target = class { static apply(t, a) { return look(t, a); } }; line('class', () => f1(1));
  target = Math.max; line('native', () => warm(f1, 1, 5, 2)); target = sum.bind(null, 100); line('bound', () => warm(f1, 1, 5, 2));
  target = null; line('null', () => f1(1)); target = undefined; line('undefined', () => f1(1)); target = {}; line('not callable', () => f1(1));
  let kept; const keep = function () { const n = arguments.length; const r = holder.apply(null, arguments); arguments[0]; return [n, r, arguments.length, kept === undefined ? 'none' : kept[0]].join(); };
  const holder = function () { return 'h'; }; line('keep before', () => warm(keep, 1, 2)); holder.apply = (t, a) => { kept = a; a[0] = 'changed'; return 'k'; }; line('keep after', () => keep(1, 2)); line('kept', () => kept); line('kept callee', () => kept.callee === keep);
  const strictKeep = function () { 'use strict'; return holder.apply(null, arguments); }; strictKeep(5); line('strict callee', () => kept.callee);
  const reread = function () { holder.apply(null, arguments); return arguments[0] + ':' + arguments.length + ':' + [...arguments]; }; line('read what it wrote', () => reread(1, 2));
  const apply = Function.prototype.apply; Function.prototype.apply = function (t, a) { return 'patched ' + Object.prototype.toString.call(a); }; let p1, p2; try { p1 = fwd(1, 2); p2 = warm(fwd, 1, 2); } finally { Function.prototype.apply = apply; }
  line('patched for all', () => p1 + p2); line('and back', () => warm(fwd, 1, 2));
}
out.push('-- a slice that is not the built-in one');
{
  let slice = Array.prototype.slice; const f = function () { return slice.call(arguments, 1); }; line('built in', () => warm(f, 1, 2, 3));
  slice = function (n) { return Object.prototype.toString.call(this) + Array.isArray(this) + this.length + n; }; line('a function', () => warm(f, 1, 2, 3)); slice = { call: (a, n) => Object.prototype.toString.call(a) + n }; line('an object', () => warm(f, 1, 2));
  slice = Array.prototype.slice; const own = Array.prototype.constructor; Array.prototype.constructor = { [Symbol.species]: function () { return { species: true }; } }; let r; try { r = f(1, 2); } finally { Array.prototype.constructor = own; } line('species of arrays', () => r);
}
out.push('-- arrays that iterate in their own way');
{
  const it = Array.prototype[Symbol.iterator]; Array.prototype[Symbol.iterator] = function* () { yield 'patched'; };
  let r; try { r = [spread, join, callSpread, spreadMid].map(f => { try { return String(f(1, 2)); } catch (e) { return e.message; } }); } finally { Array.prototype[Symbol.iterator] = it; } line('patched @@iterator', () => r.join('/'));
  const ip = Object.getPrototypeOf([][Symbol.iterator]()); const next = ip.next; let n = 0; ip.next = function () { n++; return next.call(this); }; try { r = [String(spread(1, 2)), join(1, 2), callSpread(1, 2)]; } finally { ip.next = next; } line('patched next', () => r.join('/') + (n > 0));
  line('back', () => warm(spread, 1, 2));
}
out.push('-- things at an index of the prototypes');
{
  Array.prototype[2] = 'array proto'; line('third', () => third(1, 2)); line('third 3', () => third(1, 2, 3)); line('sum', () => sum(1, 2)); Object.prototype[3] = 'object proto'; line('fourth', () => at(3)(1)); line('third again', () => third(1)); delete Array.prototype[2]; delete Object.prototype[3];
  Object.defineProperty(Object.prototype, 4, { get() { return Object.prototype.toString.call(this); }, configurable: true }); line('getter', () => at(4)(1)); delete Object.prototype[4]; line('after', () => warm(third, 1, 2));
  Array.prototype['-1'] = 'minus'; Array.prototype['1.5'] = 'half'; Array.prototype.undefined = 'und'; line('minus one', () => at(-1)(1)); line('half', () => at(1.5)(1)); line('undefined', () => at(undefined)(1)); delete Array.prototype['-1']; delete Array.prototype['1.5']; delete Array.prototype.undefined;
}
all();
out.push('-- uses that need the object');
{
  const f = [function () { return arguments; }, function () { return typeof arguments; }, function () { arguments[0] = 9; return arguments[0]; }, function () { arguments.length = 1; return arguments.length + ':' + arguments[1]; },
    function () { return arguments[0](1, 2); }, function () { const a = arguments; return a[1]; }, function () { return (() => arguments[1])(); }, function () { return eval('arguments[1]'); }, function () { return arguments.callee === f[8]; },
    function () { delete arguments[0]; return arguments[0]; }, function () { return Object.prototype.toString.call(arguments); }, function () { arguments = [7]; return arguments[0]; }, function () { return arguments[arguments = 1, 0]; },
    function () { var arguments = [3]; return arguments[0]; }, function () { return JSON.stringify(arguments); }, function () { return 1 in arguments; }, function () { arguments[1]++; return arguments[1]; }, function () { return arguments?.[1]; }, function () { return Array.from(arguments); },
    function () { const [a, b] = arguments; return b; }, function () { return Reflect.apply(sum, null, arguments); }, function* () { yield arguments[0]; yield* arguments; }, function () { return [].concat(arguments).length; }, function () { return arguments['0'] + arguments['length']; }, function () { return arguments instanceof Array; }];
  f.forEach((g, i) => { line('needs ' + i, () => { let r; for (let k = 0; k < 300; k++) r = i === 4 ? g(function () { return this.length + ':' + arguments.length; }, 2) : g(1, 2); return i === 21 ? [...r] : r; }); });
}
out.push('-- parameters beside it');
{
  const g = [function (a) { return arguments[0] + arguments.length; }, function (a, b) { a = 5; return arguments[0]; }, function (a, b) { 'use strict'; a = 5; return arguments[0]; }, function (a) { return sum.apply(this, arguments) + a; }, function (a, b = 2) { a = 8; return arguments[0] + arguments.length + b; },
    function (a, ...r) { return arguments[1] + r.length; }, function ({ x }, [y]) { return x + y + arguments.length + arguments[0].x; }, function (a) { return [...arguments].length + a; }, function (a) { return slice.call(arguments, 1).length + a; }, function (a, b) { b++; return sum(...arguments); }, function (a) { const f = () => { a = 'set'; }; f(); return arguments[0]; }];
  g.forEach((h, i) => line('beside ' + i, () => { let r; for (let k = 0; k < 3000; k++) r = i === 6 ? h({ x: 1 }, [2]) : h(1, 2, 3); return r; }));
  line('fewer', () => warm(g[3], 1)); line('none', () => String(warm(g[0])));
}
out.push('-- a parameter is an element of the object');
{
  // `take.apply` is the built-in one, or keeps what it is given.
  const kept = []; const take = function () { return arguments.length; };
  const own = (t, a) => { kept.push(a); return a.length; };
  const fs = {
    sloppy(a, b) { const n = take.apply(this, arguments); poke(); return [n, a, b, arguments[0], arguments.length].join(); },
    strict(a, b) { 'use strict'; const n = take.apply(this, arguments); poke(); return [n, a, b, arguments[0], arguments.length].join(); },
    written(a, b) { a = 'mine'; const n = take.apply(this, arguments); poke(); return [n, a, b, arguments[0], arguments.length].join(); },
    late(a, b) { const n = take.apply(this, arguments); poke(); const r = [n, a, b, arguments[0]].join(); b = 'late'; return r + arguments[1]; },
    dflt(a, b = 'B') { const n = take.apply(this, arguments); poke(); return [n, a, b, arguments[0], arguments.length].join(); },
    closed(a, b) { const f = () => a + ':' + b; const n = take.apply(this, arguments); poke(); return [n, f(), a, arguments[0]].join(); },
    looped(a, b) { let s = 0; take.apply(this, arguments); for (let i = 0; i < 5000; i++) { if (i === 4000) poke(); s += a; } return s + ':' + a + ':' + arguments[0]; },
    twice(a, a2) { const r = []; for (let i = 0; i < 3; i++) { take.apply(this, arguments); poke(); r.push(a, arguments[0]); } return r.join(); },
    recur(a, b) { if (b > 0) { const r = fs.recur(a + 1, b - 1); return r + a + arguments[0]; } take.apply(this, arguments); poke(); return '' + a + arguments[0]; },
    dup: new Function('take', 'poke', 'return function (a, a) { take.apply(this, arguments); poke(); return a + "," + arguments[0] + "," + arguments[1]; }')(take, () => poke()),
    unnamed({ x }, [y]) { const n = take.apply(this, arguments); poke(); return [n, x, y, typeof arguments[0], arguments.length].join(); },
  };
  let n = 0; const poke = () => { if (kept.length) { kept[kept.length - 1][0] = 100 + ++n; } };
  const each = tag => { for (const k in fs) { const f = fs[k], a = k === 'unnamed' ? [{ x: 1 }, [2]] : [1, 2]; line(tag + ' ' + k, () => { let r; for (let i = 0; i < (tag === 'before' && k !== 'looped' ? 2500 : 5); i++) { r = f(...a); if (typeof r === 'function') { poke(); r = 'closure ' + r(); } } return r; }); kept.length = 0; } };
  each('before'); take.apply = own; each('kept'); delete take.apply; each('after');
}
out.push('-- shapes with parameters');
{
  const g = {
    sum(a) { let t = 0; for (let i = 0; i < arguments.length; i++) t += arguments[i]; return t + ':' + a; }, tail(a, b) { const r = []; for (let i = 2; i < arguments.length; i++) r.push(arguments[i]); return r.length + ':' + r + b; },
    opt(a) { const b = arguments.length > 1 && arguments[1] !== undefined ? arguments[1] : 'dflt'; return a + b; }, fwd(a) { return a + ':' + sum.apply(this, arguments); }, slice(a) { return a + ':' + slice.call(arguments, 1); },
    spread(a, b) { return a + b + ':' + [...arguments]; }, call(a, b, c, d, e) { return a + ':' + join(...arguments) + e; }, of(a) { let s = a; for (const x of arguments) s += '|' + x; return s; },
    strict(a) { 'use strict'; const r = arguments[0]; a = 9; return r + ':' + arguments[0] + a + sum.apply(null, arguments); }, twice(a) { return sum.apply(this, arguments) + ':' + sum.apply(this, arguments) + a + arguments[1]; },
    recur(n) { return n > 0 ? g.recur.apply(this, slice.call(arguments, 0).map((x, i) => i ? x : x - 1)) : arguments.length + ':' + arguments[1]; }, cond(a) { return a ? first.apply(null, arguments) : arguments[1]; },
    outer(a) { return [1, 2].map(function (x) { return x + arguments.length + a; }) + ':' + arguments[0]; }, sw(k) { switch (arguments.length) { case 1: return 'one' + k; case 2: return 'two' + arguments[1]; default: return 'many' + arguments[k]; } },
  };
  for (const k in g) for (const a of [[], [1], [1, 2], [2, 3, 4], [1, 2, 3, 4, 5, 6, 7]]) line(k + ' ' + a.length, () => { let r; for (let i = 0; i < 1200; i++) r = g[k](...a); return r; });
  line('sum by hand', () => { let r; for (let i = 0; i < 4000; i++) r = g.sum(1, 2, 3); return r + g.opt(1) + g.opt(1, 2) + g.fwd(1, 2) + g.sw(1, 2, 3) + g.recur(3, 'x'); });
  class A { constructor(x, y) { this.x = x; this.y = y; this.n = arguments.length; } } class B extends A { constructor(x) { super(...arguments); this.z = x; } } class C extends A { constructor(x) { super(x, arguments[1]); this.f = sum.apply(null, arguments); } }
  line('B', () => { let r; for (let i = 0; i < 3000; i++) r = new B(i, 2, 3); return r; }); line('C', () => { let r; for (let i = 0; i < 3000; i++) r = new C(i, 2, 3); return r; });
}
console.log(out.join('\n'));
