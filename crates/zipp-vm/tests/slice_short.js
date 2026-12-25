// `slice` of short and long Arrays from compiled code, at sites that also see
// Strings, and once the Array, its class or its method is not the plain one.
const log = (...a) => console.log(a.map(x => typeof x === 'string' ? x : JSON.stringify(x)).join(' '));
const has = a => Array.from({ length: a.length }, (_, i) => i in a ? 1 : 0).join('');
const one = (o, a) => o.slice(a);
const two = (o, a, b) => o.slice(a, b);
const none = o => o.slice();
const at = [0, 1, 2, 3, 5, 9, -1, -2, -5, -9, 1.5, -1.5, NaN, Infinity, -Infinity, undefined, -0, 4294967297];
const lists = [[], [1], [1, 'b'], [1, 'b', { c: 3 }], [1, 2, 3, 4], [1, 2, 3, 4, 5], Array.from({ length: 40 }, (_, i) => i), 'abcdef', '', 'héllo wörld'];
let h = 0, text = '';
for (let round = 0; round < 60; round++) {
  for (const l of lists) for (const a of at) {
    const r = one(l, a);
    h = (h * 31 + r.length) | 0;
    if (round === 59) text += JSON.stringify(r) + ';';
    for (const b of at) { const q = two(l, a, b); h = (h * 31 + q.length) | 0; if (round === 59 && l.length < 6) text += q.length; }
  }
  for (const l of lists) { const r = none(l); h = (h * 31 + r.length) | 0; if (typeof l !== 'string' && r === l) log('not a copy'); }
}
log(h); log(text);
// Copies are their own Arrays.
{
  const src = [1, 2, 3];
  const keep = [];
  for (let i = 0; i < 3000; i++) { const c = src.slice(1); c.push(i); c[0] = 'x'; if (i % 500 === 0) keep.push(c, src.slice()); }
  log(src, keep);
}
// Holes stay holes, and read through a prototype that has an index.
{
  const holey = [1, , 3], longer = [1, , 3, 4, 5, , 7];
  let r;
  for (let i = 0; i < 3000; i++) r = [holey.slice(), holey.slice(1), holey.slice(0, 1), longer.slice(1), longer.slice(4)];
  log(r.map(has), r);
}
// Arguments that are converted, in order.
{
  const seen = [];
  const n = (k, v) => ({ valueOf() { seen.push(k); return v; } });
  let r;
  for (let i = 0; i < 300; i++) { r = [[1, 2, 3].slice(n('a', 1), n('b', 2)), [1, 2, 3].slice('1'), [1, 2, 3].slice(null, true)]; }
  log(r, seen.length, seen.slice(0, 4));
  let bad = 0;
  for (let i = 0; i < 300; i++) { try { [1, 2].slice(1n); } catch (e) { bad += e instanceof TypeError; } }
  log(bad);
}
// Other receivers at the same site.
class Sub extends Array { get kind() { return 'sub'; } }
class Own { slice(...a) { return a.length; } }
{
  const sub = Sub.from([1, 2, 3]), args = (function () { return arguments; })(1, 2, 3);
  const withProp = Object.assign([1, 2, 3], { extra: 1 }), withOwn = Object.assign([1, 2, 3], { slice() { return 'own'; } });
  const other = Object.setPrototypeOf([1, 2, 3], { slice() { return 'proto'; } });
  const long = [1, 2, 3]; long.length = 6;
  let r;
  for (let i = 0; i < 2000; i++) {
    r = [sub, withProp, withOwn, other, long, new Own(), new Uint8Array([1, 2, 3]), 'abc', [1, 2, 3]].map(o => one(o, 1));
  }
  log(r.map(x => [x?.constructor?.name, x?.kind, x?.length, x]));
  log(Array.prototype.slice.call(args, 1), Array.prototype.slice.call('abc', 1), Array.prototype.slice.call({ length: 2, 0: 'z' }), String.prototype.slice.call([1, 2], 1));
}
// The constructor and the species are asked for.
{
  const a = [1, 2, 3], made = [];
  const f = () => a.slice(1);
  for (let i = 0; i < 2000; i++) f();
  a.constructor = { [Symbol.species]: function (n) { made.push(n); return { length: 0, own: true }; } };
  log(f(), made);
  a.constructor = undefined;
  log(f(), made);
  const get = Object.getOwnPropertyDescriptor(Array, Symbol.species);
  const b = [1, 2, 3], g = () => b.slice(0, 2);
  for (let i = 0; i < 2000; i++) g();
  Object.defineProperty(Array, Symbol.species, { value: Sub, configurable: true });
  log(g().kind, g() instanceof Sub);
  Object.defineProperty(Array, Symbol.species, get);
  log(g().kind, g());
}
// The prototype gets an index, then a method of its own.
{
  const a = [1, , 3], s = 'abc', f = o => o.slice(1);
  for (let i = 0; i < 2000; i++) { f(a); f(s); }
  Array.prototype[1] = 'p';
  log(f(a), has(f(a)));
  delete Array.prototype[1];
  log(f(a), has(f(a)));
  const boot = Array.prototype.slice;
  Array.prototype.slice = function (...x) { return ['mine', x.length, this.length]; };
  log(f(a), f(s));
  Array.prototype.slice = boot;
  log(f(a).length, f(s));
}
