// Loops over arrays whose kinds change while the program runs: products and
// sums of every pairing of typed arrays, Arrays and array-likes, in the shapes
// compiled as vectors and in plain ones, forwards and back through the kinds.
'use strict';
const small = typeof SHORT !== 'undefined';
let checks = 0;
const same = (got, want, what) => {
  checks++;
  if (!Object.is(got, want)) throw new Error(`${what}: ${got} instead of ${want}`);
};

const N = small ? 12 : 40;
const seed = i => ((i * 37 + 11) % 101) - 50 + (i % 3) / 4;
const makers = {
  f32: n => Float32Array.from({ length: n }, (_, i) => seed(i)),
  f64: n => Float64Array.from({ length: n }, (_, i) => seed(i)),
  i32: n => Int32Array.from({ length: n }, (_, i) => seed(i)),
  u8: n => Uint8Array.from({ length: n }, (_, i) => seed(i)),
  clamped: n => Uint8ClampedArray.from({ length: n }, (_, i) => seed(i)),
  ints: n => Array.from({ length: n }, (_, i) => seed(i) | 0),
  nums: n => Array.from({ length: n }, (_, i) => seed(i)),
  mixed: n => Array.from({ length: n }, (_, i) => (i % 5 === 2 ? String(i) : i % 7 === 3 ? null : seed(i))),
  holes: n => { const a = []; for (let i = 0; i < n; i += 2) a[i] = seed(i); a.length = n; return a; },
  like: n => { const o = { length: n }; for (let i = 0; i < n; i++) o[i] = seed(i); return o; },
};
const kinds = Object.keys(makers);

// What an element is, read and written without any compiled element access.
const at = (a, i) => Reflect.get(a, String(i));

const dot = (a, b, n) => { let s = 0; for (let i = 0; i < n; i++) s += a[i] * b[i]; return s; };
const dotAt = (a, b, from, n) => { let s = 0; for (let i = 0; i < n; i++) s += a[from + i] * b[i]; return s; };
const axpy = (y, x, k, n) => { for (let i = 0; i < n; i++) y[i] = y[i] + x[i] * k; return y; };
const affine = (w, bias, input, from, out) => {
  const rows = out.length, cols = w.cols, values = w.data;
  let base = 0;
  for (let row = 0; row < rows; row++) {
    let sum = bias === undefined ? 0 : bias[row];
    for (let col = 0; col < cols; col++) sum += values[base + col] * input[from + col];
    out[row] = sum;
    base += cols;
  }
  return out;
};
const count = (a, n) => { let s = 0; for (let i = 0; i < n; i++) { if (a[i] > 0) s++; else s -= 2; } return s; };
const fill = (to, from, n) => { for (let i = 0; i < n; i++) to[i] = from[n - 1 - i]; return to; };

const want = {
  dot(a, b, n, from) { let s = 0; for (let i = 0; i < n; i++) s += at(a, from + i) * at(b, i); return s; },
  count(a, n) { let s = 0; for (let i = 0; i < n; i++) { if (at(a, i) > 0) s++; else s -= 2; } return s; },
};
const store = kind => { const a = makers[kind](1); return v => { Reflect.set(a, '0', v); return Reflect.get(a, '0'); }; };

const round = (a, b, reps) => {
  const x = makers[a](2 * N), y = makers[b](2 * N), what = `${a} by ${b}`;
  const d0 = want.dot(x, y, N, 0), d5 = want.dot(x, y, N, 5), c = want.count(x, N);
  for (let r = 0; r < reps; r++) {
    same(dot(x, y, N), d0, `${what}: dot`);
    same(dotAt(x, y, 5, N), d5, `${what}: dot at 5`);
    same(count(x, N), c, `${what}: count`);
  }
  const put = store(b), k = 0.5;
  const out = axpy(makers[b](N), x, k, N), old = makers[b](N);
  for (let i = 0; i < N; i++) same(out[i], put(at(old, i) + at(x, i) * k), `${what}: y[${i}] + x[${i}] * k`);
  const back = fill(makers[b](N), x, N);
  for (let i = 0; i < N; i++) same(back[i], put(at(x, N - 1 - i)), `${what}: element ${i} of a copy`);

  const cols = 9, rows = 6, w = { cols, data: makers[a](cols * rows) };
  for (const bias of [undefined, makers[b](rows)]) {
    const res = affine(w, bias, y, 3, makers[b](rows));
    for (let row = 0; row < rows; row++) {
      let sum = bias === undefined ? 0 : at(bias, row);
      for (let col = 0; col < cols; col++) sum += at(w.data, row * cols + col) * at(y, 3 + col);
      same(res[row], put(sum), `${what}: row ${row}`);
    }
  }
};

const reps = small ? 2 : 12;
// Long with one kind first, as a program that settles, and then the others.
for (let i = 0; i < (small ? 2 : 40); i++) round('f32', 'f32', reps);
for (const a of kinds) for (const b of kinds) round(a, b, reps);
for (const a of kinds.slice().reverse()) round(a, a, reps);
for (let i = 0; i < (small ? 1 : 20); i++) round(kinds[i % kinds.length], kinds[(i * 3) % kinds.length], 2);

// A loop that meets the other kind half way through itself.
const turn = (list, n) => {
  let s = 0;
  for (let i = 0; i < n; i++) { const a = list[i >> 4 & 3]; s += a[i & 15] * 2; }
  return s;
};
const list = [makers.f64(16), makers.i32(16), makers.nums(16), makers.f32(16)];
let expect = 0;
for (let i = 0; i < 640; i++) expect += at(list[i >> 4 & 3], i & 15) * 2;
for (let i = 0; i < (small ? 5 : 200); i++) same(turn(list, 640), expect, 'kinds in turn');

if (checks < 500) throw new Error('too few checks');
console.log('ok');
