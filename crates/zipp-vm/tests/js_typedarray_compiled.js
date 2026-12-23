// Typed array elements in compiled code, for a site that has met one element
// kind and then meets something else, against arithmetic that uses none.
'use strict';
const out = [];
// Rounds that make a site hot. The run that collects at every turn compiles
// at the first one, and is given fewer (`SHORT`).
const HOT = typeof SHORT === 'undefined' ? 2000 : 30;
const show = x => typeof x === 'bigint' ? x + 'n' : Object.is(x, -0) ? '-0' : String(x);
const check = (name, got, want) => { if (!Object.is(got, want) && out.length < 40) out.push(`${name}: ${show(got)} for ${show(want)}`); };
const same = (name, got, want) => { check(`${name}, how many`, got.length, want.length); for (let i = 0; i < want.length; i++) check(`${name} [${i}]`, got[i], want[i]); };
const throws = (name, f, C) => { let e; try { f(); } catch (x) { e = x; } check(name, e instanceof C, true); };

const N = [0, -0, 1, -1, 0.5, -0.5, 1.5, 2.5, 3.5, -1.5, 0.49999999999999994, 127, 128, 200, 254.5, 255, 255.5, 256, 257, -128, -129, 32767, 32768, 65535, 65536, -32769,
  2147483647, 2147483648, -2147483648, -2147483649, 4294967295, 4294967296, 4294967297.5, 9007199254740991, -9007199254740993, 1e21, -1e300, 3.4e38, 3.5e38, 1e-46, 5e-324, 0.1, Infinity, -Infinity, NaN];
const wrap = (bits, signed) => x => {
  if (!Number.isFinite(x)) return 0;
  const m = 2 ** bits;
  let r = (x < 0 ? -Math.floor(-x) : Math.floor(x)) % m;
  if (r < 0) r += m;
  if (signed && r >= m / 2) r -= m;
  return r + 0;
};
const clamp = x => { if (!(x > 0)) return 0; if (x >= 255) return 255; const f = Math.floor(x), d = x - f; return d > 0.5 || (d === 0.5 && f % 2) ? f + 1 : f; };
const KINDS = [[Int8Array, wrap(8, true)], [Uint8Array, wrap(8)], [Uint8ClampedArray, clamp], [Int16Array, wrap(16, true)], [Uint16Array, wrap(16)],
  [Int32Array, wrap(32, true)], [Uint32Array, wrap(32)], [Float32Array, Math.fround], [Float64Array, x => x]];

// A function of its own for each use, so that each has its own sites.
const make = {
  read: () => Function('A', 'n', 'R', 'for (let i = 0; i < n; i++) R[i] = A[i];'),
  sum: () => Function('A', 'n', 'let s = 0; for (let i = 0; i < n; i++) s += A[i]; return s;'),
  int: () => Function('A', 'n', 'let s = 0; for (let i = 0; i < n; i++) s = (s + A[i]) | 0; return s;'),
  xor: () => Function('A', 'n', 'let s = 0; for (let i = 0; i < n; i++) s = (s ^ A[i]) >>> 0; return s;'),
  big: () => Function('A', 'n', 'let c = 0; for (let i = 0; i < n; i++) if (A[i] > 100) c++; else if (A[i] === 0) c += 1000; return c;'),
  write: () => Function('A', 'n', 'V', 'for (let i = 0; i < n; i++) A[i] = V[i];'),
  fill: () => Function('A', 'n', 'v', 'for (let i = 0; i < n; i++) A[i] = v;'),
  count: () => Function('A', 'n', 'k', 'for (let i = 0; i < n; i++) A[i] = i * 3 - k;'),
  bump: () => Function('A', 'n', 'for (let i = 0; i < n; i++) A[i]++; for (let i = 0; i < n; i++) A[i] += 1.5;'),
  get: () => Function('A', 'i', 'return A[i];'),
  set: () => Function('A', 'i', 'v', 'A[i] = v; return v;'),
  inl: () => Function('A', 'n', 'const at = (B, k) => B[k]; let s = 0; for (let i = 0; i < n; i++) s += at(A, i) + at(A, n - 1 - i); return s;'),
};
const sumOf = (W, f) => W.reduce(f, 0);

for (const [T, conv] of KINDS) {
  const t = T.name, want = N.map(conv), n = N.length, f = {};
  for (const k in make) f[k] = make[k]();
  const small = [1, 2, 3, 100, 50, 7], S = new T(small), A = new T(n);
  // Hot on ordinary numbers first, then on every edge.
  for (let r = 0; r < HOT / 5; r++) {
    f.sum(S, 6); f.int(S, 6); f.xor(S, 6); f.big(S, 6); f.inl(S, 6); f.read(S, 6, []); f.write(new T(6), 6, small); f.fill(S, 0, 1); f.count(new T(6), 6, 0); f.bump(new T(6), 6);
  }
  for (let r = 0; r < HOT * 2; r++) { f.get(S, r % 6); f.set(A, r % n, r % 100); }
  f.write(A, n, N);
  same(`${t} written`, A, want);
  const R = [];
  f.read(A, n, R);
  same(`${t} read`, R, want);
  for (let i = 0; i < n; i++) { check(`${t} get ${i}`, f.get(A, i), want[i]); f.set(A, i, 0); f.set(A, i, N[i]); check(`${t} set ${show(N[i])}`, A[i], want[i]); }
  const fin = want.filter(x => Math.abs(x) < 1e15), F = new T(fin), m = fin.length;
  check(`${t} sum`, f.sum(F, m), sumOf(fin, (a, b) => a + b));
  check(`${t} int`, f.int(F, m), sumOf(fin, (a, b) => wrap(32, true)(a + b)));
  check(`${t} xor`, f.xor(F, m), sumOf(fin, (a, b) => (a ^ b) >>> 0));
  check(`${t} compared`, f.big(F, m), sumOf(fin, (a, b) => a + (b > 100 ? 1 : b === 0 ? 1000 : 0)));
  { let w = 0; for (let i = 0; i < m; i++) w += fin[i] + fin[m - 1 - i]; check(`${t} inlined`, f.inl(F, m), w); }
  // A long loop: the body is entered in its middle.
  const L = new T(HOT * 20), l = L.length;
  f.count(L, l, 50);
  for (const i of [0, 1, 17, 50, 99, l >> 1, l - 1]) check(`${t} long ${i}`, L[i], conv(i * 3 - 50));
  { let w = 0; for (let i = 0; i < l; i++) w += conv(i * 3 - 50); check(`${t} long sum`, f.sum(L, l), w); }
  f.fill(L, l, 7.5);
  check(`${t} filled`, L[l - 1], conv(7.5)); check(`${t} filled`, L[0], conv(7.5));
  const Z = new T([5, 6, 250]);
  f.bump(Z, 3);
  same(`${t} bumped`, Z, [5, 6, 250].map(x => conv(conv(conv(x) + 1) + 1.5)));

  // Indexes that name no element, or name one another way.
  const X = new T([10, 20, 30]);
  X.extra = 'own';
  for (const [i, w] of [[3, undefined], [-1, undefined], [1.5, undefined], [NaN, undefined], [Infinity, undefined], [4294967296, undefined], [4294967297, undefined], [2 ** 40, undefined], [-0, 10], ['1', 20],
    ['-0', undefined], ['1.5', undefined], ['01', undefined], ['extra', 'own'], [true, undefined], [{ toString: () => '2' }, 30], ['length', 3]]) check(`${t}[${show(i)}]`, f.get(X, i), w);
  for (const i of [3, -1, 1.5, NaN, 4294967296, 2 ** 40, '-0', '7']) { f.set(X, i, 77); }
  same(`${t} after stores that name no element`, X, [10, 20, 30]);
  check(`${t} has no new key`, Object.keys(X).join(), '0,1,2,extra');
  f.set(X, -0, 1); f.set(X, '1', 2); f.set(X, 2, '3');
  same(`${t} stores by other names`, X, [1, 2, 3]);
  // Past the end: a hole in no sense, so the prototype is not asked.
  Object.prototype[5] = 'proto';
  { const P = []; f.read(X, 7, P); check(`${t} past the end`, Object.hasOwn(P, 5) && P[5], undefined); check(`${t} get past the end`, f.get(X, 5), undefined); }
  delete Object.prototype[5];
  check(`${t} sum past the end`, f.sum(X, 5), NaN);
  f.fill(X, 5, 9); same(`${t} filled past the end`, X, [9, 9, 9]);

  // Values that need converting, once, before the store.
  let calls = 0;
  const o = { valueOf() { calls++; return 41.5; } };
  for (const [v, w] of [[o, 41.5], ['12', 12], ['x', NaN], [null, 0], [undefined, NaN], [true, 1], [[6], 6]]) { X[0] = 0; f.set(X, 0, v); check(`${t} = ${typeof v}`, X[0], conv(w)); }
  check(`${t} converted once`, calls, 1);
  f.set(X, 50, o); check(`${t} converted for no element`, calls, 2);
  throws(`${t} = BigInt`, () => f.set(X, 0, 1n), TypeError);
  throws(`${t} = Symbol`, () => f.set(X, 0, Symbol()), TypeError);

  // Other receivers at a site compiled for one kind.
  check(`${t} an array`, f.get([1, 'two', 3], 1), 'two');
  check(`${t} a hole`, f.get([1, , 3], 1), undefined);
  check(`${t} a string`, f.get('abc', 1), 'b');
  check(`${t} an object`, f.get({ 1: 'one' }, 1), 'one');
  check(`${t} a number`, f.get(5, 1), undefined);
  throws(`${t} null`, () => f.get(null, 1), TypeError);
  throws(`${t} undefined`, () => f.sum(undefined, 1), TypeError);
  check(`${t} null, not read`, f.sum(null, 0), 0);
  check(`${t} an array's sum`, f.sum([1, 2, 3.5], 3), 6.5);
  check(`${t} strings`, f.sum(['a', 'b'], 2), '0ab');
  { const P = [1, 2, 3]; f.fill(P, 4, 8); same(`${t} an array filled`, P, [8, 8, 8, 8]); }
  for (const [U, c] of KINDS) { const B = new U([1, 2, 300]); check(`${t} then ${U.name}`, f.sum(B, 3), 3 + c(300)); f.write(B, 3, [4, 5, 700]); same(`${t} then ${U.name} written`, B, [4, 5, c(700)]); }
  check(`${t} then BigInt64Array`, f.get(new BigInt64Array([7n, -8n]), 1), -8n);
  { const B = new BigUint64Array(2); f.set(B, 1, -1n); check(`${t} then BigUint64Array`, B[1], 18446744073709551615n); }

  // Buffers that move, shrink, or are shared.
  const g = {};
  for (const k in make) g[k] = make[k]();
  for (let r = 0; r < HOT * 2; r++) { g.get(S, r % 6); g.set(S, r % 6, 1); }
  const size = T.BYTES_PER_ELEMENT, rab = new ArrayBuffer(4 * size, { maxByteLength: 8 * size }), rv = new T(rab), rf = new T(rab, 0, 4);
  for (let i = 0; i < 4; i++) g.set(rv, i, i + 1);
  check(`${t} resizable`, g.sum(rv, 4), 10);
  for (let r = 0; r < HOT / 10; r++) g.sum(rv, 4);
  rab.resize(2 * size);
  check(`${t} shrunk`, g.get(rv, 2), undefined); check(`${t} shrunk, fixed`, g.get(rf, 0), undefined); check(`${t} shrunk, kept`, g.get(rv, 1), 2);
  rab.resize(8 * size);
  check(`${t} grown`, g.get(rv, 7), 0); check(`${t} grown, cleared`, g.get(rv, 2), 0); g.set(rv, 7, 9); check(`${t} grown, written`, rv[7], 9);
  check(`${t} grown, fixed`, g.get(rf, 1), 2);
  const sh = new T(new SharedArrayBuffer(4 * size));
  g.fill(sh, 4, 3); check(`${t} shared`, g.sum(sh, 4), 12);
  const off = new T(new ArrayBuffer(8 * size), 2 * size, 3);
  g.count(off, 5, 0); check(`${t} offset`, g.sum(off, 3), 9); check(`${t} offset, its buffer`, new T(off.buffer).join(), '0,0,0,3,6,0,0,0');
  const gone = new T([1, 2, 3]);
  check(`${t} before a transfer`, g.sum(gone, 3), 6);
  gone.buffer.transfer();
  check(`${t} detached`, g.get(gone, 0), undefined); g.set(gone, 0, 5); check(`${t} detached, sum`, g.sum(gone, 1), NaN);
  if (ArrayBuffer.prototype.transferToImmutable) {
    const im = new T(new T([4, 5, 6]).buffer.transferToImmutable());
    check(`${t} immutable`, g.sum(im, 3), 15);
    g.set(im, 0, 1);
    check(`${t} immutable, kept`, im[0], 4);
  }
}

// The array goes while a loop reads and writes it.
for (const how of ['transfer', 'resize', 'swap', 'valueOf']) {
  const f = Function('A', 'n', 'at', 'act', 'let s = 0, c = 0; for (let i = 0; i < n; i++) { if (i === at) A = act(A); const x = A[i & 7]; if (x === undefined) c++; else s += x; A[i & 7] = 2; } return s + "/" + c;');
  const act = { transfer: A => (A.buffer.transfer(), A), resize: A => (A.buffer.resize(16), A), swap: A => new Float64Array([9, 9, 9]), valueOf: A => { A[1] = { valueOf() { A.buffer.transfer(); return 5; } }; return A; } }[how];
  const fresh = () => { const A = new Float64Array(how === 'resize' ? new ArrayBuffer(64, { maxByteLength: 64 }) : 8); for (let i = 0; i < 8; i++) A[i] = 2; return A; };
  for (let r = 0; r < HOT / 10; r++) f(fresh(), 16, -1, act);
  const n = HOT * 8, at = n >> 1;
  let s = 0, c = 0, len = 8, W = Array(8).fill(2);
  for (let i = 0; i < n; i++) {
    if (i === at) { if (how === 'resize') len = 2; else if (how === 'swap') { len = 3; W = [9, 9, 9]; } else len = 0; }
    if ((i & 7) < len) { s += W[i & 7]; W[i & 7] = 2; } else c++;
  }
  check(`${how} in a loop`, f(fresh(), n, at, act), s + '/' + c);
}

// Two views of one buffer: a store through one is seen through the other.
{
  const f = Function('B', 'D', 'n', 'let s = 0; for (let i = 0; i < n; i++) { D[0] = i; const a = B[7]; D[0] = -i - 1; s += B[7] - a; B[0] = i; } return s;');
  const buf = new ArrayBuffer(16), B = new Uint8Array(buf), D = new Float64Array(buf);
  for (let r = 0; r < HOT / 10; r++) f(B, D, 10);
  // The sign bit, and what the exponent's top differs by at 0 and at 1.
  let w = 0;
  for (let i = 0; i < HOT; i++) { const d = new DataView(new ArrayBuffer(8)); d.setFloat64(0, i, true); const a = d.getUint8(7); d.setFloat64(0, -i - 1, true); w += d.getUint8(7) - a; }
  check('two views', f(B, D, HOT), w);
}

// An array of another length at each turn, and rows of a matrix.
{
  const f = Function('M', 'n', 'let s = 0; for (let r = 0; r < n; r++) { const row = M[r % M.length]; for (let i = 0; i < 6; i++) { const x = row[i]; if (x !== undefined) s += x; } } return s;');
  const M = [new Int32Array([1, 2, 3]), new Int32Array([4]), new Int32Array(0), new Int32Array([1, 1, 1, 1, 1, 1, 1, 1])];
  for (let r = 0; r < HOT / 20; r++) f(M, 8);
  check('rows', f(M, HOT * 4), HOT * 16);
  M[1] = [10]; M[2] = new Float64Array([0.5]);
  check('rows of several kinds', f(M, HOT * 4), HOT * (6 + 10 + 0.5 + 6));
  const mul = Function('A', 'B', 'C', 'n', 'for (let i = 0; i < n; i++) for (let j = 0; j < n; j++) { let s = 0; for (let k = 0; k < n; k++) s += A[i * n + k] * B[k * n + j]; C[i * n + j] = s; }');
  const n = 8, A = new Float64Array(64), I = new Float64Array(64), C = new Float64Array(64);
  for (let i = 0; i < 64; i++) A[i] = i / 4;
  for (let i = 0; i < 8; i++) I[i * 9] = 2;
  for (let r = 0; r < HOT / 40; r++) mul(A, I, C, n);
  same('matrices', C, A.map(x => x * 2));
}

// The array is held by the loop alone while the heap is collected.
{
  const f = Function('n', 'let s = 0, keep = null; const A = new Float64Array(64).fill(1.25), B = new Uint8Array(64); for (let i = 0; i < n; i++) { keep = { i, keep: [i] }; s += A[i & 63]; B[i & 63] = i; s += B[i & 63] & 1; } return s + keep.i;');
  for (let r = 0; r < 20; r++) f(20);
  const n = HOT * 50;
  check('held by the loop', f(n), n * 1.25 + n / 2 + n - 1);
}

// Uint32 elements are numbers above 2 ** 31 too, however they are used.
{
  const U = new Uint32Array([4294967295, 2147483648, 7, 0]), V = new Uint32Array(4), D = new Float64Array(4), I = new Int32Array(4);
  const f = Function('U', 'V', 'D', 'I', 'n', 'let a = 0, b = 0, c = 0, t = 0; for (let i = 0; i < n; i++) { const x = U[i & 3]; a += x; b = (b + x) | 0; c = (c ^ x) >>> 0; if (x > 2147483647) t++; V[i & 3] = x; D[i & 3] = x; I[i & 3] = x; } return [a, b, c, t].join();');
  for (let r = 0; r < HOT / 10; r++) f(U, V, D, I, 8);
  const n = HOT * 4;
  check('Uint32 elements', f(U, V, D, I, n), [HOT * 6442450950, (HOT * 6442450950) | 0, HOT % 2 ? (4294967295 ^ 2147483648 ^ 7) >>> 0 : 0, HOT * 2].join());
  same('Uint32 to Uint32', V, [...U]); same('Uint32 to Float64', D, [...U]); same('Uint32 to Int32', I, [-1, -2147483648, 7, 0]);
}

console.log(out.length ? out.join('\n') : 'ok');
