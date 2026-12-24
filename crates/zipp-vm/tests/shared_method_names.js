// `slice`, `indexOf`, `at`: methods that Strings and Arrays both have, called
// from one compiled site with each kind of receiver, and with receivers that
// answer them in some other way.
const show = v => typeof v === 'string' ? JSON.stringify(v)
  : Array.isArray(v) ? `${v.constructor.name}(${v.length})[${Array.from(v, (x, i) => i in v ? String(x) : '-').join()}]`
  : ArrayBuffer.isView(v) ? `${v.constructor.name}[${Array.from(v).join()}]` : String(v);

const slice2 = (x, a, b) => x.slice(a, b);
const slice1 = (x, a) => x.slice(a);
const index = (x, v) => x.indexOf(v);
const at = (x, i) => x.at(i);
function warm(xs) {
  let n = 0;
  for (let i = 0; i < 4000; i++) {
    const x = xs[i % xs.length];
    n += slice2(x, 1, 3).length + slice1(x, 1).length + index(x, x[2]) + (at(x, -1) === x[x.length - 1] ? 1 : 0);
  }
  return n;
}

class Sub extends Array {}
class Species extends Array { static get [Symbol.species]() { return Array; } }
class Own { constructor() { this.length = 4; } slice(a, b) { return `own ${a} ${b}`; } indexOf(v) { return `own ${v}`; } at(i) { return `own at ${i}`; } }
const log = [];
const proxy = new Proxy([1, 2, 3, 4], { get(t, k, r) { log.push(String(k)); return Reflect.get(t, k, r); } });
const holes = [1, , 3, , 5];
const frozen = Object.freeze([7, 8, 9, 10]);
const wide = 'añ漢😀z';
const rope = 'ab'.concat('cd') + String(12345678901234) + 'end of the rope';
const props = Object.assign([1, 2, 3, 4], { note: 'x' });
const list = (function () { return arguments; })(4, 5, 6, 7);

const subjects = {
  array: [1, 2, 3, 4], empty: [], one: [1], floats: [0.5, NaN, -0, 2], holes, frozen, props,
  string: 'hello', wide, rope, blank: '', sub: Sub.from([1, 2, 3, 4]), species: Species.from([1, 2, 3, 4]),
  typed: Uint8Array.of(9, 8, 7, 6), own: new Own(), proxy, box: new String('boxed'),
};
function table() {
  for (const name in subjects) {
    const x = subjects[name], out = [];
    for (const [a, b] of [[1, 3], [0, 99], [-2, undefined], [2, 1], [NaN, 2.9], [-Infinity, Infinity], ['1', '3'], [undefined, -1]]) out.push(show(slice2(x, a, b)));
    out.push(show(slice1(x, 1)), show(slice1(x, -1)), show(slice1(x, undefined)));
    out.push(show(index(x, 3)), show(index(x, 'l')), show(index(x, undefined)), show(index(x, NaN)));
    out.push(show(at(x, 0)), show(at(x, -1)), show(at(x, 99)), show(at(x, 1.7)));
    console.log(name + ': ' + out.join(' '));
  }
}

for (const xs of [[subjects.array, frozen], [subjects.array, 'hello', rope], [subjects.array, subjects.sub, subjects.typed, subjects.species, 'text']]) console.log(warm(xs));
table();
console.log(log.length, log.slice(0, 6).join());

// Results are fresh, and hold what the source held then.
{
  const src = [{ n: 1 }, { n: 2 }, { n: 3 }], whole = slice1(src, 0), part = slice2(src, 0, 2);
  src[0] = null; part.push(9);
  console.log(whole !== src, whole[0].n, whole.length, part.length, part[1] === src[1], src.length);
}
// A coercion that changes the array it is slicing.
{
  const src = [1, 2, 3, 4, 5];
  const cut = { valueOf() { src.length = 2; return 1; } };
  console.log(show(slice2(src, cut, 5)), src.length);
  const grow = { valueOf() { src.push(6, 7); return 0; } };
  console.log(show(slice1(src, grow)), src.length);
}
// Thrown by the coercion, and by receivers with no such method.
for (const f of [() => slice2([1], { valueOf() { throw new Error('start'); } }, 1), () => slice1(null, 1), () => index({}, 1), () => at(5, 0), () => slice1([1], 1n), () => at([1], Symbol())]) {
  try { console.log(show(f())); } catch (e) { console.log(e.name); }
}
// Own and replaced methods, seen by sites that are already compiled.
{
  const a = [1, 2, 3]; a.slice = () => 'mine'; a.indexOf = () => 'idx'; a.at = () => 'at';
  console.log(slice2(a, 0, 1), index(a, 1), at(a, 0));
  const { slice, indexOf, at: at0 } = Array.prototype;
  Array.prototype.slice = function (a, b) { return `replaced ${this.length} ${a} ${b}`; };
  Array.prototype.indexOf = function (v) { return `replaced ${v}`; };
  Array.prototype.at = function (i) { return `replaced at ${i}`; };
  console.log(slice2([1, 2], 0, 1), slice1([1], 0), index([1, 2], 2), at([1], 0), slice2('hello', 1, 3), index('hello', 'l'), at('hello', 1));
  Object.assign(Array.prototype, { slice, indexOf, at: at0 });
  for (const k of ['slice', 'indexOf', 'at']) Object.defineProperty(Array.prototype, k, { enumerable: false });
  console.log(show(slice2([1, 2], 0, 1)), index([1, 2], 2), at([1], 0));
}
// A replaced species, then an indexed property on the prototype.
{
  const ctor = Object.getOwnPropertyDescriptor(Array, Symbol.species);
  Object.defineProperty(Array, Symbol.species, { value: Sub, configurable: true });
  console.log(slice2([1, 2, 3], 0, 2) instanceof Sub);
  Object.defineProperty(Array, Symbol.species, ctor);
  console.log(slice2([1, 2, 3], 0, 2) instanceof Sub);
  Array.prototype[1] = 'up';
  console.log(show(slice2(holes, 0, 3)), index(holes, 'up'), at(holes, 1), show(slice1([1, , 3], 0)));
  delete Array.prototype[1];
  console.log(1 in slice2(holes, 0, 3), index(holes, 'up'), at(holes, 1));
}
table();
console.log(warm([subjects.array, 'hello', subjects.sub]));
