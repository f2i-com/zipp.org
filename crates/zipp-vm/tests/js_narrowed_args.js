// Numbers compiled code narrows to int32 for one operation, which the
// interpreter then carries out with another meaning: the method or function
// was replaced, or the element store reaches an array of another kind.
const V = [1, 2, 3, 4, 5, 6, 7, 8], W = [1.5, 2.5, 300.7, 4.25, -7.5, 6.5, 7.75, 8.5];
const N = typeof SHORT === 'undefined' ? 300 : 12, CALLS = N * 130;
const bad = [];
const whole = W.join(), clamped = '2,2,255,4,0,6,8,8';
function check(what, got, want) { if (String(got) !== String(want)) bad.push(what + ': ' + got + ' for ' + want); }
const view = () => new DataView(new ArrayBuffer(64));

// DataView stores, the element read in the call and ahead of it.
for (const [name, body] of [
  ['in the call', 'v.setInt8(i & 7, V[i & 7]);'],
  ['ahead', 'const x = V[i & 7]; v.setInt8(i & 7, x);'],
]) {
  const f = Function('v', 'V', 'n', 'for (let i = 0; i < n; i++) { ' + body + ' }');
  for (let r = 0; r < N; r++) f(view(), V, 200);
  const other = { seen: [], setInt8(p, x) { this.seen.push(x); } };
  f(other, W, 8);
  check('another object, ' + name, other.seen, whole);
  const own = view(), seen = [];
  own.setInt8 = (p, x) => { seen.push(x); };
  f(own, W, 8);
  check('own method, ' + name, seen, whole);
  const late = [], setInt8 = DataView.prototype.setInt8;
  DataView.prototype.setInt8 = function (p, x) { late.push(x); };
  f(view(), W, 8);
  DataView.prototype.setInt8 = setInt8;
  check('replaced method, ' + name, late, whole);
}

// Element stores.
for (const [name, body] of [
  ['in the store', 'A[i & 7] = V[i & 7];'],
  ['ahead', 'const x = V[i & 7]; t += B[i & 7]; A[i & 7] = x;'],
]) {
  const f = Function('A', 'B', 'V', 'n', 'let t = 0; for (let i = 0; i < n; i++) { ' + body + ' } return t;');
  for (let r = 0; r < N; r++) f(new Uint8Array(8), V, V, 200);
  const c = new Uint8ClampedArray(8), d = new Float64Array(8), p = [];
  f(c, V, W, 8); check('clamped, ' + name, c, clamped);
  f(d, W, W, 8); check('doubles, ' + name, d, whole);
  f(p, ['a', 'b'], W, 8); check('plain, ' + name, p, whole);
}

// Math functions of int32, in a function without a loop and in one.
for (const [name, body, want] of [
  ['imul', 'const x = V[i]; return Math.imul(x, 3);', i => [W[i], 3]],
  ['imul of two', 'const x = V[i], y = V[7 - i]; return Math.imul(x, y);', i => [W[i], W[7 - i]]],
  ['imul of an object', 'const x = V[i]; return M.imul(x, 3);', i => [W[i], 3]],
  ['clz32', 'const x = V[i]; return Math.clz32(x);', i => [W[i], undefined]],
]) {
  const f = Function('M', 'V', 'i', body);
  const g = Function('f', 'M', 'V', 'n', 'let s = 0; for (let i = 0; i < n; i++) s += f(M, V, i & 7); return s;');
  for (let i = 0; i < CALLS; i++) f(Math, V, i & 7);
  for (let r = 0; r < N; r++) g(f, Math, V, 200);
  const { imul, clz32 } = Math, seen = [], expected = [];
  const fake = (a, b) => { seen.push(a, b); return a; };
  for (const i of [0, 1, 2, 0, 1, 2]) expected.push(...want(i));
  Math.imul = Math.clz32 = fake;
  for (let i = 0; i < 3; i++) f({ imul: fake }, W, i);
  g(f, { imul: fake }, W, 3);
  Math.imul = imul; Math.clz32 = clz32;
  check(name, seen, expected);
}

// A value that starts beyond int32, and meets the function on a later turn.
{
  const f = Function('V', 'n', 'let c = 4294967295; for (let i = 0; i < n; i++) { const t = V[i & 7]; c = (Math.imul(c, 3) + t) | 0; } return c;');
  const w = f(V, 5);
  for (let r = 0; r < N; r++) f(V, 200);
  check('imul of a phi', f(V, 5), w);
  const imul = Math.imul, seen = [];
  Math.imul = (a, b) => { seen.push(a); return imul(a, b); };
  f(V, 1);
  Math.imul = imul;
  check('replaced imul of a phi', seen, '4294967295');
}

console.log(bad.length ? bad.join('\n') : 'ok');
