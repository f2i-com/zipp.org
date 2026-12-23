// Elements of plain Arrays in compiled loops: what the elements are, indexes
// that name none, arrays that change while a loop runs, and other receivers.
const N = typeof SHORT === 'undefined' ? 200 : 8;
const bad = [];
function check(what, got, want) { if (!Object.is(got, want) && String(got) !== String(want)) bad.push(what + ': ' + got + ' for ' + want); }
const fn = (...a) => Function(...a);
const ints = n => Array.from({ length: n }, (_, i) => i * 3 - 7), nums = n => Array.from({ length: n }, (_, i) => i / 2 - 1.25);
const plain = (a, f, s) => { for (const x of a) s = f(s, x); return s; };

// One site, warmed with one sort of element, then given others.
const sorts = {
  ints: ints(64), nums: nums(64), mixed: ints(64).map((x, i) => i % 3 ? x : x + 0.5), strs: ints(64).map(x => 's' + x),
  objs: ints(64).map(x => ({ valueOf() { return x; } })), big: ints(64).map(x => x * 2 ** 40), zero: ints(64).map(() => -0),
  odd: [1, NaN, undefined, null, true, 'x', 2 ** 31, -(2 ** 31), 1e300, Infinity, -0, 0],
};
for (const warm of ['ints', 'nums', 'strs', 'objs']) {
  const read = fn('A', 'n', 'let s = 0; for (let i = 0; i < n; i++) s = s + A[i]; return s;');
  const last = fn('A', 'n', 'let s; for (let i = 0; i < n; i++) s = A[i]; return s;');
  const or = fn('A', 'n', 'let s = 0; for (let i = 0; i < n; i++) s = (s ^ A[i]) + 1 | 0; return s;');
  const same = fn('A', 'v', 'n', 'let c = 0; for (let i = 0; i < n; i++) if (A[i] === v) c++; return c;');
  const copy = fn('A', 'B', 'n', 'for (let i = 0; i < n; i++) B[i] = A[i];');
  for (let r = 0; r < N; r++) { const A = sorts[warm]; read(A, 64); last(A, 64); or(A, 64); same(A, A[3], 64); copy(A, new Array(64).fill(0), 64); }
  for (let round = 0; round < 3; round++) for (const k in sorts) {
    const A = sorts[k], n = A.length, B = new Array(n).fill(0);
    check(`${warm} then ${k}: sum`, read(A, n), plain(A, (s, x) => s + x, 0));
    check(`${warm} then ${k}: last`, last(A, n), A[n - 1]);
    check(`${warm} then ${k}: past the end`, last(A, n + 1), undefined);
    check(`${warm} then ${k}: bits`, or(A, n), plain(A, (s, x) => (s ^ x) + 1 | 0, 0));
    check(`${warm} then ${k}: same`, same(A, A[3], n), A.filter(x => x === A[3]).length);
    copy(A, B, n);
    check(`${warm} then ${k}: copy`, B.every((x, i) => Object.is(x, A[i])), true);
  }
}

// Receivers that are no plain Array, in a loop warmed with one.
{
  const sum = fn('A', 'n', 'let s = 0; for (let i = 0; i < n; i++) s += A[i]; return s;');
  const set = fn('A', 'n', '"use strict"; for (let i = 0; i < n; i++) A[i] = i * 2; return A;');
  const A = ints(32);
  for (let r = 0; r < N; r++) { sum(A, 32); set(ints(32), 32); }
  class Sub extends Array {}
  const args = (function () { return arguments; })(1, 2, 3), mapped = fn('a', 'b', 'a = 5; return arguments;')(1, 2);
  for (let round = 0; round < 20; round++) {
    check('typed', sum(new Float64Array([1.5, 2]), 2), 3.5);
    check('subclass', sum(Sub.from([1, 2, 3]), 3), 6);
    check('arguments', sum(args, 3), 6);
    check('mapped arguments', sum(mapped, 2), 7);
    check('string', sum('123', 3), '0123');
    check('object', sum({ 0: 4, 1: 5 }, 2), 9);
    check('proxy', sum(new Proxy([1, 2], { get: (t, k) => k === '1' ? 40 : t[k] }), 2), 41);
    let e = ''; try { sum(null, 1); } catch (x) { e = x.constructor.name; } check('null', e, 'TypeError');
    e = ''; try { set(Object.freeze([1, 2, 3]), 3); } catch (x) { e = x.constructor.name; } check('frozen', e, 'TypeError');
    check('appended', set([1, 2], 6).join(), '0,2,4,6,8,10');
    const own = [1, 2, 3]; let hits = 0;
    Object.defineProperty(own, 1, { get() { hits++; return 20; }, set() { hits += 10; }, configurable: true });
    check('own accessor', sum(own, 3) + ':' + hits, '24:1');
    set(own, 3); check('own setter', hits, 11);
  }
}

// Holes, and a prototype with an element.
{
  const last = fn('A', 'n', 'let s = 0, h = 0; for (let i = 0; i < n; i++) { const x = A[i]; if (x === undefined) h++; else s = s + x; } return s + ":" + h;');
  const put = fn('A', 'n', 'for (let i = 0; i < n; i++) A[i] = i; return A.length;');
  const H = ints(16); delete H[3]; delete H[15];
  const want = plain(H.filter(() => true), (s, x) => s + x, 0);
  for (let r = 0; r < N; r++) last(ints(16), 16);
  for (let r = 0; r < N; r++) check('holes', last(H, 16), want + ':2');
  const G = [, 1, , 3]; put(G, 4); check('holes written', G.join() + (0 in G), '0,1,2,3true');
  Array.prototype[3] = 1000;
  try { check('prototype', last(H, 16), (want + 1000) + ':1'); check('prototype, past the end', last([1], 4), '1001:2'); } finally { delete Array.prototype[3]; }
  let set = 0;
  Object.defineProperty(Array.prototype, 2, { set() { set++; }, get() { return 7; }, configurable: true });
  try { const K = [1, 1, , 1]; put(K, 4); check('prototype setter', set + ':' + K.hasOwnProperty(2), '1:false'); } finally { delete Array.prototype[2]; }
  check('after', last(H, 16), want + ':2');
}

// Arrays that change in the loop: by a call, a getter, an append, a length.
{
  const grow = fn('A', 'f', 'n', 'let s = 0; for (let i = 0; i < n; i++) { s = (s + A[i & 3]) | 0; if (i === 50) f(A); } return s;');
  const id = () => {}, sumTo = (a, n, at, b) => { let s = 0; for (let i = 0; i < n; i++) s = (s + (i <= at ? a : b)[i & 3]) | 0; return s; };
  for (let r = 0; r < N; r++) grow([1, 2, 3, 4], id, 100);
  for (const [name, f] of [
    ['pushed', a => { for (let i = 0; i < 1000; i++) a.push(i); }], ['emptied', a => { a.length = 0; }],
    ['reversed', a => { a.reverse(); }], ['shifted', a => { a.shift(); }], ['sorted', a => { a.sort((x, y) => y - x); }],
    ['spliced', a => { a.splice(1, 2, 9, 8, 7, 6, 5); }], ['deleted', a => { delete a[2]; }], ['doubles', a => { a[1] = 0.5; a[2] = 2 ** 33; }],
  ]) for (let r = 0; r < 20; r++) {
    const b = [1, 2, 3, 4]; f(b);
    check(name, grow([1, 2, 3, 4], f, 100), sumTo([1, 2, 3, 4], 100, 50, b));
  }
  const obj = fn('A', 'O', 'n', 'let s = 0; for (let i = 0; i < n; i++) { s = (s + O[i & 3].v + A[i & 7]) | 0; } return s;');
  const O = () => [{ v: 1 }, { v: 2 }, { v: 3 }, { v: 4 }];
  for (let r = 0; r < N; r++) obj(ints(8), O(), 100);
  for (let r = 0; r < 40; r++) {
    const A = ints(8), B = ints(8), Q = O(); let calls = 0;
    Q[2] = { get v() { calls++; A[calls & 7] = 100; if (calls === 5) A.length = 4; return 3; } };
    let s = 0, c = 0;
    for (let i = 0; i < 40; i++) { let v = (i & 3) + 1; if ((i & 3) === 2) { c++; B[c & 7] = 100; if (c === 5) B.length = 4; v = 3; } s = (s + v + B[i & 7]) | 0; }
    check('getter', obj(A, Q, 40), s);
    const P = O(); P[1] = { w: 1, v: 20 }; P[3] = Object.create({ v: 40 });
    check('other shapes', obj(ints(8), P, 8), 1 + 20 + 3 + 40 + 1 + 20 + 3 + 40 + plain(ints(8), (x, y) => x + y, 0));
  }
}

// Updates, swaps, and arrays of arrays.
{
  const bump = fn('A', 'n', 'for (let i = 0; i < n; i++) { A[i & 7]++; A[i & 3] += 0.5; A[7 - (i & 7)]--; } return A.join();');
  const swap = fn('A', 'n', 'for (let i = 0; i < n; i++) { const a = i & 7, b = (i * 5) & 7, t = A[a]; A[a] = A[b]; A[b] = t; } return A.join();');
  const mul = fn('A', 'B', 'n', 'const C = []; for (let i = 0; i < n; i++) { const r = []; for (let j = 0; j < n; j++) { let x = 0; for (let k = 0; k < n; k++) x += A[i][k] * B[k][j]; r.push(x); } C.push(r); } return C.join("|");');
  const inner = fn('M', 'n', 'let s = 0; for (let i = 0; i < n; i++) for (let j = 0; j < 4; j++) { s += M[i][j]; if (j === 2) M[i] = M[0]; } return s;');
  const M = () => [[1, 2, 3, 4], [5, 6, 7.5, 8], [9, 10, 11, 12], [13, 14, 15, 16]];
  const b0 = bump(ints(8), 64), s0 = swap(ints(8), 61), m0 = mul(M(), M(), 4), i0 = inner(M(), 4);
  check('swap', s0.split(',').sort().join(), ints(8).map(String).sort().join());
  check('product', m0, M().map(r => r.map((_, j) => r.reduce((s, x, k) => s + x * M()[k][j], 0)).join()).join('|'));
  check('inner', i0, 1 + 2 + 3 + 4 + 5 + 6 + 7.5 + 4 + 9 + 10 + 11 + 4 + 13 + 14 + 15 + 4);
  for (let r = 0; r < N; r++) {
    check('bump', bump(ints(8), 64), b0); check('swap again', swap(ints(8), 61), s0);
    check('product again', mul(M(), M(), 4), m0); check('inner again', inner(M(), 4), i0);
  }
  let e = ''; const nul = fn('A', 'i', 'A[i]++;');
  for (let r = 0; r < N * 100; r++) nul([1, 2], 1);
  for (const x of [null, undefined]) { e = ''; try { nul(x, 1); } catch (y) { e = y.constructor.name; } check('update of ' + x, e, 'TypeError'); }
  const big = [5]; nul(big, 2 ** 32); check('far key', Object.keys(big).join() + big[2 ** 32] + big.length, '0,4294967296NaN1');
  const neg = [5]; nul(neg, -1); check('negative key', Object.keys(neg).join() + neg.length, '0,-11');
  const half = [5]; nul(half, 0.5); check('fractional key', Object.keys(half).join() + half.length, '0,0.51');
}

// Objects stored into an old array stay alive.
{
  const keep = new Array(256).fill(null), store = fn('K', 'n', 'mk', 'for (let i = 0; i < n; i++) K[i & 255] = mk(i);');
  const direct = fn('K', 'x', 'y', 'n', 'for (let i = 0; i < n; i++) K[i & 255] = i & 1 ? x : y;');
  for (let r = 0; r < N; r++) {
    store(keep, 256, i => ({ v: i + r, s: 'k' + i }));
    const junk = []; for (let i = 0; i < 2000; i++) junk.push({ i });
    let ok = true; for (let i = 0; i < 256; i++) ok = ok && keep[i].v === i + r && keep[i].s === 'k' + i;
    check('kept, round ' + r, ok, true);
    direct(keep, { v: r }, [r, 'z' + r], 256);
    for (let i = 0; i < 2000; i++) junk[i] = [i];
    check('kept one, round ' + r, keep[1].v + keep[2][1] + keep[255].v, r + 'z' + r + r);
  }
}

console.log(bad.length ? bad.slice(0, 40).join('\n') : 'ok');
