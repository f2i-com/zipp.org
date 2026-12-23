// BigInt operators in compiled code: immediates (47 bits), values past them,
// and what the compiled operators leave to the interpreter.
'use strict';
const out = [];
// Rounds that make a site hot. The run that collects at every turn compiles
// at the first one, and is given fewer (`SHORT`).
const HOT = typeof SHORT === 'undefined' ? 3000 : 40, STEP = HOT === 3000 ? 1 : 5;
const check = (name, got, want) => { if (!Object.is(got, want)) out.push(`${name}: ${String(got)} for ${String(want)}`); };

// A reference on decimal digit strings, so that no operator under test
// checks itself: school arithmetic on arrays of base 10**7 limbs.
const B = 10000000;
const parse = s => { const neg = s[0] === '-', d = neg ? s.slice(1) : s, l = []; for (let i = d.length; i > 0; i -= 7) l.push(+d.slice(Math.max(0, i - 7), i)); return { neg, l }; };
const trim = l => { while (l.length > 1 && l[l.length - 1] === 0) l.pop(); return l; };
const cmpL = (a, b) => { if (a.length !== b.length) return a.length - b.length; for (let i = a.length - 1; i >= 0; i--) if (a[i] !== b[i]) return a[i] - b[i]; return 0; };
const addL = (a, b) => { const r = []; let c = 0; for (let i = 0; i < Math.max(a.length, b.length) || c; i++) { const t = (a[i] || 0) + (b[i] || 0) + c; r.push(t % B); c = Math.floor(t / B); } return trim(r.length ? r : [0]); };
const subL = (a, b) => { const r = []; let c = 0; for (let i = 0; i < a.length; i++) { let t = a[i] - (b[i] || 0) - c; c = t < 0 ? 1 : 0; r.push(t + c * B); } return trim(r); };
const mulL = (a, b) => { const r = new Array(a.length + b.length).fill(0); for (let i = 0; i < a.length; i++) { let c = 0; for (let j = 0; j < b.length || c; j++) { const t = r[i + j] + a[i] * (b[j] || 0) + c; r[i + j] = t % B; c = Math.floor(t / B); } } return trim(r); };
const divL = (a, b) => { let r = [0]; const q = []; for (let i = a.length - 1; i >= 0; i--) { r = trim([a[i], ...r]); let lo = 0, hi = B - 1; while (lo < hi) { const m = Math.ceil((lo + hi) / 2); if (cmpL(mulL(b, [m]), r) <= 0) lo = m; else hi = m - 1; } q.unshift(lo); r = subL(r, mulL(b, [lo])); } return [trim(q), r]; };
const show = (neg, l) => { const s = l.map((x, i) => i === l.length - 1 ? String(x) : String(x).padStart(7, '0')).reverse().join(''); return neg && s !== '0' ? '-' + s : s; };
const addS = (x, y) => x.neg === y.neg ? show(x.neg, addL(x.l, y.l)) : cmpL(x.l, y.l) >= 0 ? show(x.neg, subL(x.l, y.l)) : show(y.neg, subL(y.l, x.l));
const REF = {
  add: (x, y) => addS(x, y),
  sub: (x, y) => addS(x, { neg: !y.neg, l: y.l }),
  mul: (x, y) => show(x.neg !== y.neg, mulL(x.l, y.l)),
  div: (x, y) => show(x.neg !== y.neg, divL(x.l, y.l)[0]),
  mod: (x, y) => show(x.neg, divL(x.l, y.l)[1]),
};
const T = ['0', '1', '-1', '2', '-2', '3', '7', '-7', '10', '255', '65536', '1000003', '2147483647', '2147483648', '-2147483648', '4294967295', '4294967296',
  '35184372088831', '35184372088832', '70368744177663', '-70368744177663', '-70368744177664', '70368744177664', '-70368744177665', '140737488355327', '140737488355328',
  '9223372036854775807', '-9223372036854775808', '9223372036854775808', '18446744073709551615', '18446744073709551616', '-18446744073709551616',
  '170141183460469231731687303715884105727', '-170141183460469231731687303715884105728', '170141183460469231731687303715884105728', '123456789012345678901234567890123456789012345678901234567890'];
const V = T.map(s => BigInt(s)), P = T.map(parse);
const F = {
  add: (a, b) => a + b, sub: (a, b) => a - b, mul: (a, b) => a * b, div: (a, b) => a / b, mod: (a, b) => a % b,
};
for (const op in F) {
  const f = Function('a', 'b', `return a ${{ add: '+', sub: '-', mul: '*', div: '/', mod: '%' }[op]} b;`);
  const loop = Function('a', 'b', 'n', `let r; for (let i = 0; i < n; i++) r = a ${{ add: '+', sub: '-', mul: '*', div: '/', mod: '%' }[op]} b; return r;`);
  for (let r = 0; r < HOT; r++) f(V[r % 17], V[r % 16 + 1]);
  loop(V[5], V[6], HOT * 10);
  for (let i = 0; i < V.length; i++) for (let j = i % STEP; j < V.length; j += STEP) {
    if (j === 0 && (op === 'div' || op === 'mod')) continue;
    const want = REF[op](P[i], P[j]);
    check(`${T[i]} ${op} ${T[j]}`, String(f(V[i], V[j])), want);
    check(`${T[i]} ${op} ${T[j]} in a loop`, String(loop(V[i], V[j], 3)), want);
    check(`${T[i]} ${op} ${T[j]} interpreted`, String(F[op](V[i], V[j])), want);
  }
}

// Bits, against two's complement strings; shifts, against powers of two.
const W = 220, two = '1' + '0'.repeat(W);
const bits = v => { const m = (BigInt('0b' + two) + v).toString(2).padStart(W + 1, '0'); return m.slice(-W); };
const bitf = { and: (a, b) => a & b, or: (a, b) => a | b, xor: (a, b) => a ^ b };
for (const op in bitf) {
  const g = Function('a', 'b', `return a ${{ and: '&', or: '|', xor: '^' }[op]} b;`);
  for (let r = 0; r < HOT; r++) g(V[r % 17], V[(r * 7) % 17]);
  for (let i = 0; i < V.length; i++) for (let j = i % STEP; j < V.length; j += STEP) {
    const x = bits(V[i]), y = bits(V[j]); let w = '';
    for (let k = 0; k < W; k++) w += op === 'and' ? +(x[k] === '1' && y[k] === '1') : op === 'or' ? +(x[k] === '1' || y[k] === '1') : +(x[k] !== y[k]);
    check(`${T[i]} ${op} ${T[j]}`, bits(g(V[i], V[j])), w);
  }
}
const shl = (a, k) => a << k, shr = (a, k) => a >> k;
const pow2 = k => { let l = [1]; for (let i = 0; i < k; i++) l = addL(l, l); return l; };
for (let r = 0; r < HOT; r++) { shl(3n, BigInt(r % 40)); shr(12345678n, BigInt(r % 40)); }
for (let i = 0; i < V.length; i++) for (const k of [0, 1, 5, 16, 17, 30, 31, 32, 45, 46, 47, 48, 63, 64, 65, 100, 128]) {
  const w = show(P[i].neg, mulL(P[i].l, pow2(k)));
  check(`${T[i]} << ${k}`, String(shl(V[i], BigInt(k))), w);
  check(`${T[i]} >> -${k}`, String(shr(V[i], BigInt(-k))), w);
  let [q, m] = divL(P[i].l, pow2(k));
  if (P[i].neg && show(false, m) !== '0') q = addL(q, [1]);
  check(`${T[i]} >> ${k}`, String(shr(V[i], BigInt(k))), show(P[i].neg, q));
  check(`${T[i]} << -${k}`, String(shl(V[i], BigInt(-k))), show(P[i].neg, q));
}

// By literals, at the immediates' edges.
function lits(a, n) {
  let r;
  for (let i = 0; i < n; i++) {
    r = [a + 1n, a - 1n, 1n - a, a * 3n, a * -1n, a / -1n, a / 10n, a % 10n, a & 0xffffn, a | 1n, a ^ -1n, a << 1n, a << 46n, a >> 1n, a >> 46n, a >> 47n, -a, ~a,
      a + 70368744177663n, a & 0xffffffffffffffffn, a ^ 0x1234567890abcdef1234567890abcdef1234567890n];
  }
  return r.join();
}
for (let r = 0; r < 1500; r++) lits(V[r % 17], 1);
lits(5n, HOT * 7);
const litw = i => {
  const x = P[i], n = s => parse(s), neg = y => ({ neg: !y.neg, l: y.l });
  return [REF.add(x, n('1')), REF.sub(x, n('1')), REF.sub(n('1'), x), REF.mul(x, n('3')), REF.mul(x, n('-1')), REF.div(x, n('-1')), REF.div(x, n('10')), REF.mod(x, n('10'))];
};
for (let i = 0; i < V.length; i++) {
  const got = lits(V[i], 2).split(','), w = litw(i);
  w.forEach((s, k) => check(`literal ${k} of ${T[i]}`, got[k], s));
  check(`negated ${T[i]}`, got[16], REF.mul(P[i], parse('-1')));
  check(`not ${T[i]}`, got[17], REF.sub(parse('-1'), P[i]));
  check(`plus the greatest immediate ${T[i]}`, got[18], REF.add(P[i], parse('70368744177663')));
}

// Compares, against the reference's order; with Numbers too.
const order = (x, y) => { const s = addS(x, { neg: !y.neg, l: y.l }); return s === '0' ? 0 : s[0] === '-' ? -1 : 1; };
const lt = (a, b) => a < b, le = (a, b) => a <= b, gt = (a, b) => a > b, ge = (a, b) => a >= b;
const branch = (a, b) => { if (a < b) return 1; if (a <= b) return 0; return -1; };
for (let r = 0; r < HOT; r++) { const a = V[r % 17], b = V[(r * 5) % 17]; lt(a, b); le(a, b); gt(a, b); ge(a, b); branch(a, b); }
for (let i = 0; i < V.length; i++) for (let j = i % STEP; j < V.length; j += STEP) {
  const o = order(P[i], P[j]), a = V[i], b = V[j], t = `${T[i]} ? ${T[j]}`;
  check(t + ' <', lt(a, b), o < 0); check(t + ' <=', le(a, b), o <= 0); check(t + ' >', gt(a, b), o > 0); check(t + ' >=', ge(a, b), o >= 0);
  check(t + ' branch', branch(a, b), o < 0 ? 1 : o === 0 ? 0 : -1);
  check(t + ' ===', a === b, i === j);
}
check('number', [lt(5n, 5.5), lt(5.5, 5n), ge(5n, NaN), le(NaN, 5n), gt(2n ** 70n, Infinity), lt(-(2n ** 70n), -1e300), gt(1n, '0'), lt('x', 1n)].join(), 'true,false,false,false,false,false,true,false');

// The same sites with Numbers, strings, objects and a mix.
const site = (a, b) => [a * b, a - b, a & b];
for (let r = 0; r < HOT; r++) site(6n, 3n);
check('big', site(6n, 3n).join(), '18,3,2');
check('numbers', site(6.5, 3).join(), '19.5,3.5,2');
check('strings', site('6', '3').join(), '18,3,2');
let calls = '';
const obj = (n, v) => ({ valueOf() { calls += n; return v; } });
check('objects', site(obj('a', 6n), obj('b', 3n)).join() + calls, '18,3,2ababab');
const throws = (f, E) => { try { f(); } catch (e) { return e instanceof E; } return false; };
for (let r = 0; r < 300; r++) {
  check('mix', throws(() => site(6n, 3), TypeError), true);
  check('mix 2', throws(() => F.add(6, 3n), TypeError), true);
  check('zero', throws(() => F.div(6n, 0n), RangeError) && throws(() => F.mod(6n, 0n), RangeError), true);
  check('ushr', throws(() => 6n >>> 1n, TypeError), true);
  check('unary plus', throws(() => +V[1], TypeError), true);
}
const text = (s, n) => { let r = ''; for (let i = 0; i < n; i++) r = s + BigInt(i) + 1n; return r; };
check('concatenation', text('x', HOT), `x${HOT - 1}1`);
const tail = (b, s) => b + 1n + s;
for (let r = 0; r < HOT; r++) tail(5n, 2n);
check('number then string', tail(5n, 'x'), '6x');

// Counters, updates and loops that carry BigInts of every size.
function counters(n) { let c = 0n, o = { v: 0n }, a = [0n]; for (let i = 0n; i < n; i++) { c++; ++c; c--; o.v++; a[0] += i; const old = c++; if (old + 1n !== c) return 'bad'; } return `${c},${o.v},${a[0]}`; }
if (HOT === 3000) check('counters', counters(20000n), '40000,20000,199990000');
check('few counters', counters(200n), '400,200,19900');
function grow(n) { let x = 1n, y = 0n; for (let i = 0; i < n; i++) { x = x * 3n; y = y + x; if (x > 1n << 90n) x = x >> 80n; } return x ^ y; }
check('grow', String(grow(777)), '54083562800753406634694427842');
function fnv(s, n) { let h = 0xcbf29ce484222325n; for (let k = 0; k < n; k++) { h = 0xcbf29ce484222325n; for (let i = 0; i < s.length; i++) { h ^= BigInt(s.charCodeAt(i)); h = (h * 0x100000001b3n) & 0xffffffffffffffffn; } } return h.toString(16); }
check('fnv', fnv('foobar', 3000), '85944171f73967e8');
check('asUintN', (() => { let h = 0xcbf29ce484222325n; for (let r = 0; r < HOT; r++) { h = 0xcbf29ce484222325n; for (const c of 'foobar') h = BigInt.asUintN(64, (h ^ BigInt(c.charCodeAt(0))) * 0x100000001b3n); } return h.toString(16); })(), '85944171f73967e8');
function modpow(b, e, m) { let r = 1n; b %= m; while (e) { if (e & 1n) r = r * b % m; b = b * b % m; e >>= 1n; } return r; }
for (let r = 0; r < 400; r++) check('fermat', modpow(BigInt(r + 2), 1000000006n, 1000000007n), 1n);
function gcd(a, b) { while (b) { const t = a % b; a = b; b = t; } return a; }
for (let r = 0; r < HOT; r++) check('gcd', gcd(1071n * BigInt(r + 1), 462n * BigInt(r + 1)), 21n * BigInt(r + 1));
function fib(n) { let a = 0n, b = 1n; for (let i = 0; i < n; i++) { const t = a + b; a = b; b = t; } return a; }
for (let r = 0; r < 300; r++) fib(60);
check('fib 70', fib(70), 190392490709135n); check('fib 300', String(fib(300)), '222232244629420445529739893461909967206666939096499764990979600');
function churn(n) { let k = 0n; const keep = []; for (let i = 0; i < n; i++) { const x = (BigInt(i) << 60n) + 1n; k ^= x; if (i % 5000 === 0) keep.push(x); } return `${k},${keep.map(x => x >> 60n).join('.')}`; }
if (HOT === 3000) check('churn', churn(100000), '0,0.5000.10000.15000.20000.25000.30000.35000.40000.45000.50000.55000.60000.65000.70000.75000.80000.85000.90000.95000');
// 64-bit words of a DataView: what they read as against their two halves,
// and `Number`, masks and shifts of them against strings of their bits.
const dv = new DataView(new ArrayBuffer(24));
const HALVES = [0, 1, 2, 0x3fff, 0x4000, 0x7fff, 0x8000, 0xffff, 0x10000, 0x1fffff, 0x200000, 0x7ffeffff, 0x7fffffff, 0x80000000, 0x80000001, 0xffff8000, 0xffffbfff, 0xffffc000, 0xfffffffe, 0xffffffff];
const read = (p, le) => [dv.getBigInt64(p, le), dv.getBigUint64(p, le)];
const number = (p, le) => [Number(dv.getBigInt64(p, le)), Number(dv.getBigUint64(p, le))];
const low = (p, le) => [dv.getBigInt64(p, le) & 0xffffn, 0x3fffffffffffn & dv.getBigUint64(p, le), dv.getBigInt64(p, le) & 0x400000000000n, dv.getBigInt64(p, le) & -2n];
const high = (p, le) => [dv.getBigInt64(p, le) >> 17n, dv.getBigInt64(p, le) >> 16n, dv.getBigInt64(p, le) >> 63n, dv.getBigInt64(p, le) >> 64n, dv.getBigUint64(p, le) >> 18n, dv.getBigUint64(p, le) >> 17n, dv.getBigUint64(p, le) >> 63n, dv.getBigUint64(p, le) >> 64n];
const write = (p, a, b, le) => { dv.setBigInt64(p, a, le); dv.setBigUint64(p + 8, b, le); };
const halves = (p, le) => le ? [dv.getUint32(p + 4, true), dv.getUint32(p, true)] : [dv.getUint32(p), dv.getUint32(p + 4)];
const bin = (h, l) => h.toString(2).padStart(32, '0') + l.toString(2).padStart(32, '0');
const unsigned = s => BigInt('0b' + s);
const signed = s => s[0] === '1' ? unsigned(s) - unsigned('1' + '0'.repeat(s.length)) : unsigned(s);
const word = (h, l, p, le) => { dv.setUint32(p + (le ? 4 : 0), h, le); dv.setUint32(p + (le ? 0 : 4), l, le); };
for (let r = 0; r < HOT; r++) { word(r & 0xff, r * 7, 0, true); read(0, true); number(0, true); low(0, true); high(0, true); write(0, V[r % 17], V[r % 13], r % 2 === 0); }
for (const h of HALVES) for (const l of HALVES) for (const le of [true, false]) {
  const at = `${h.toString(16)}:${l.toString(16)} ${le}`, s = bin(h, l);
  word(h, l, 3, le);
  check(at + ' read', read(3, le).join(), `${signed(s)},${unsigned(s)}`);
  // The nearest double, by the correctly rounded decimal conversion.
  check(at + ' number', number(3, le).join(), `${parseFloat(String(signed(s)))},${parseFloat(String(unsigned(s)))}`);
  check(at + ' low', low(3, le).join(), `${unsigned(s.slice(-16))},${unsigned(s.slice(-46))},${unsigned(s[17] + '0'.repeat(46))},${signed(s.slice(0, 63) + '0')}`);
  const sr = k => signed(s[0].repeat(k) + s.slice(0, 64 - k)), ur = k => unsigned('0' + s.slice(0, 64 - k));
  check(at + ' high', high(3, le).join(), `${sr(17)},${sr(16)},${sr(63)},${s[0] === '1' ? -1 : 0},${ur(18)},${ur(17)},${ur(63)},0`);
  write(8, signed(s), signed(s), le);
  check(at + ' written', [halves(8, le), halves(16, le)].join(), [h, l, h, l].join());
  write(8, unsigned('1011' + s), -unsigned('1' + bin(~h >>> 0, ~l >>> 0)) - 1n, le);
  check(at + ' wrapped', [halves(8, le), halves(16, le)].join(), [h, l, h, l].join());
}
for (let i = 0; i < V.length; i++) { check('Number ' + T[i], (x => Number(x))(V[i]), parseFloat(T[i])); check('Number of a sum ' + T[i], (x => Number(x + 1n))(V[i]), parseFloat(REF.add(P[i], parse('1')))); }
const num = x => Number(x);
for (let r = 0; r < HOT; r++) num(V[r % 17]);
for (let i = 0; i < V.length; i++) check('Number, hot ' + T[i], num(V[i]), parseFloat(T[i]));
check('Number of others', [num('12'), num(true), num(null), num(undefined), num(1.5), num(obj('c', 9n)), num([7])].join(), '12,1,0,NaN,1.5,9,7');
for (const bad of [1, 1.5, undefined, null, Symbol('s')]) check('set', throws(() => write(0, bad, 1n, true), TypeError), true);
write(0, '7', true, true); check('set converted', read(0, true)[0] + dv.getBigUint64(8, true), 8n);
check('set out of bounds', throws(() => write(17, 1n, 1n, true), RangeError) && throws(() => read(17, true), RangeError), true);
function words(n) { let h = 0, bad = 0; const o = { a: V[25] }; for (let i = 0; i < n; i++) { dv.setBigInt64(0, o.a, true); const b = dv.getBigInt64(0, true), u = dv.getBigUint64(0, true); if (b !== o.a || u !== b) bad++; h = (h + Number(b & 0xffffn) + Number(u >> 40n)) | 0; } return `${h},${bad}`; }
check('words', words(HOT * 10), `${HOT * 1280},0`);

// `BigInt(x)`: of an i32, of a double, of anything; and of a `BigInt` that is not the built-in one.
const conv = x => BigInt(x), half = (a, b) => BigInt(a / b), whole = i => BigInt(i | 0);
for (let r = 0; r < HOT; r++) { conv(r); half(r * 6, 3); whole(r); }
for (const n of [0, -0, 1, -1, 2147483647, -2147483648, 4294967295, 2 ** 46 - 1, 2 ** 46, -(2 ** 46), -(2 ** 46) - 1, 2 ** 53, 2 ** 62, 2 ** 63, -(2 ** 63), 2 ** 64, 2 ** 100, 2 ** 130, 1e300]) {
  const want = n === 1e300 ? String(2n ** 943n * BigInt(1e300 / 2 ** 943)) : n === 2 ** 130 ? '1361129467683753853853498429727072845824' : n === 2 ** 100 ? '1267650600228229401496703205376' : n === 2 ** 64 ? '18446744073709551616' : Math.abs(n) === 2 ** 63 ? (n < 0 ? '-' : '') + '9223372036854775808' : n === 2 ** 62 ? '4611686018427387904' : String(n);
  check('BigInt ' + n, [conv(n), half(n * 2, 2)].join(), [want, want].join());
}
check('BigInt of an int', [whole(-1), whole(7), whole(-2147483648)].join(), '-1,7,-2147483648');
check('BigInt of others', [conv('12'), conv(' 0x10 '), conv(''), conv(true), conv(false), conv(9n), conv(2n ** 70n), conv(obj('d', 4)), conv([5])].join(), '12,16,0,1,0,9,1180591620717411303424,4,5');
for (let r = 0; r < 100; r++) for (const [bad, E] of [[1.5, RangeError], [NaN, RangeError], [Infinity, RangeError], ['x', SyntaxError], [undefined, TypeError], [null, TypeError], [Symbol('s'), TypeError]]) check('BigInt of ' + String(bad), throws(() => conv(bad), E), true);
check('BigInt of a fraction', throws(() => half(1, 2), RangeError) && throws(() => half(0, 0), RangeError), true);
check('BigInt alone', throws(() => BigInt(), TypeError) && BigInt(3, 4) === 3n, true);
const boot = BigInt;
globalThis.BigInt = x => 'mine ' + x;
check('another BigInt', conv(5), 'mine 5');
globalThis.BigInt = boot;
check('the first again', conv(5), 5n);
console.log(out.length === 0 ? 'ok' : `FAILED (${out.length}): ` + out.slice(0, 12).join(' | '));
