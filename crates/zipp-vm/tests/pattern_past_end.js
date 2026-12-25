'use strict';
// A pattern with more elements than its source has: what is past the end is
// `undefined`, whatever a prototype has at that index. A hole is not past it.
const out = [];
const show = x => x === undefined ? 'undefined' : Array.isArray(x) ? '[' + Array.from(x, show).join() + ']' : String(x);
class List extends Array { constructor(...a) { super(); for (const x of a) this.push(x); } }
const T = {
  first: a => { const [x] = a; return [x]; },
  pair: a => { const [x, y] = a; return [x, y]; },
  firstRest: a => { const [x, ...r] = a; return [x, r.length, r]; },
  four: a => { const [x, y, z, w] = a; return [x, y, z, w]; },
  dflt: a => { const [x, y, z = 'dz', w = 'dw'] = a; return [x, y, z, w]; },
  assign: a => { let x, y, z; [x, y, z] = a; return [x, y, z]; },
  param: a => (([x, y, z]) => [x, y, z])(a),
  rest: a => { const [x, y, z, ...r] = a; return [x, y, z, r.length, r]; },
  skip: a => { const [, , z, w] = a; return [z, w]; },
  nested: a => { const [[x, y, z]] = [a]; return [x, y, z]; },
  loop: a => { const r = []; for (const [x, y, z] of [a, a]) r.push(x, y, z); return r; },
  literal: () => { const [x, y, z] = [1, 2]; return [x, y, z]; },
  args: (...a) => (function () { const [x, y, z] = arguments; return [x, y, z]; })(...a[0]),
  match: () => { const [a, b, c, d] = 'k=v'.match(/(\w)=(\w)/); return [a, b, c, d]; },
  exec: () => { const m = /(\w)=/.exec('k=v'); if (!m) return []; const [a, b, c] = m; return [a, b, c]; },
  split: () => { const [a, b, c] = 'k=v'.split('='); return [a, b, c]; },
};
const own = Object.setPrototypeOf([7], { __proto__: Array.prototype, 1: 'own1', 2: 'own2' });
const sparse = [1]; sparse.length = 4;
const sources = {
  none: () => [], one: () => [1], two: () => [1, 2], hole: () => [1, , 3], ends: () => [1, 2, , ,], more: () => [1, 2, 3, 4, 5],
  text: () => 'ab', set: () => new Set([1]), map: () => new Map([[1, 2]]), gen: () => (function* () { yield 1; })(), bytes: () => new Uint8Array(2),
  list: () => new List(1), long: () => new List(1, 2, 3, 4), own: () => own, sparse: () => sparse,
};
const round = name => {
  for (const f of Object.keys(T)) { let line = name + ' ' + f; for (const s of Object.keys(sources)) { let r; try { r = show(T[f](sources[s]())); } catch (e) { r = e.name; } line += ' ' + s + r; } out.push(line); }
};
const heat = () => { for (let i = 0; i < 1500; i++) for (const f of Object.keys(T)) { T[f](sources.two()); T[f](sources.one()); if (i % 50 === 0) T[f](sources.list()); } };
round('plain'); heat(); round('hot');
Array.prototype[2] = 'P2'; Object.prototype[3] = 'O3'; List.prototype[1] = 'L1';
round('set'); heat(); round('set hot');
delete Array.prototype[2]; delete Object.prototype[3]; delete List.prototype[1];
round('gone');
let reads = 0;
Object.defineProperty(Array.prototype, 1, { get() { reads++; return 'got'; }, configurable: true });
round('getter');
out.push('reads ' + reads); reads = 0;
for (const f of ['first', 'pair', 'firstRest', 'skip', 'four', 'rest']) { T[f](sources.hole()); out.push(f + ' reads ' + reads); }
Object.defineProperty(Array.prototype, 3, { get() { reads += 100; return 'far'; }, configurable: true });
for (const f of ['first', 'pair', 'firstRest', 'skip', 'four', 'rest']) { const r = T[f]([1, , 3, , 5]); out.push(f + ' gaps ' + reads + ' ' + show(r)); }
delete Array.prototype[3];
reads = 0;
delete Array.prototype[1];
out.push('reads ' + reads);
console.log(out.join('\n'));
