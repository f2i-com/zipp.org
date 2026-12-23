// `Math` functions, `**`, `%` and `Math.random` in compiled code, against the
// interpreter's own answers and what the specification says of each.
'use strict';
const out = [];
// Rounds that make a site hot. The run that collects at every turn compiles
// at the first one, and is given fewer (`SHORT`).
const HOT = typeof SHORT === 'undefined' ? 3000 : 40, STEP = HOT === 3000 ? 1 : 7;
const show = x => Object.is(x, -0) ? '-0' : String(x);
const check = (name, got, want) => { if (!Object.is(got, want) && out.length < 40) out.push(`${name}: ${show(got)} for ${show(want)}`); };

const N = [0, -0, 1, -1, 0.5, -0.5, 0.49999999999999994, -0.49999999999999994, 1.5, -1.5, 2.5, -2.5, 0.1, -0.1, 3.7, 1e-310, -1e-310, 5e-324, 2, 3, 7, -7, 255,
  2147483647, 2147483648, -2147483648, -2147483649, 4294967295, 4294967296, 4503599627370495.5, 4503599627370496, 4503599627370497, 9007199254740991, 9007199254740992,
  -9007199254740993, 1e21, -1e300, 1.7976931348623157e308, 3.4028235677973366e38, 1.401298464324817e-45, Infinity, -Infinity, NaN];
// What each function is, from others not under test here.
const floor = x => { if (!(Math.abs(x) < 4503599627370496) || x === 0) return x; const r = x - (x % 1); return r === x ? x : x < 0 ? (r - 1) : r; };
const sgn = x => x < 0 || Object.is(x, -0);
const zero = (x, like) => x === 0 ? (sgn(like) ? -0 : 0) : x;
const REF = {
  abs: x => sgn(x) ? 0 - x : x,
  floor: x => zero(floor(x), x),
  ceil: x => { const r = 0 - floor(0 - x); return zero(r, x); },
  trunc: x => zero(x < 0 ? 0 - floor(0 - x) : floor(x), x),
  round: x => { if (!(Math.abs(x) < 4503599627370496) || x === 0) return x; const f = floor(x); return zero(x - f >= 0.5 ? f + 1 : f, x); },
  sign: x => x > 0 ? 1 : x < 0 ? -1 : x,
  fround: x => new Float32Array([x])[0],
  clz32: x => { let n = 32, u = x >>> 0; while (u) { u >>>= 1; n--; } return n; },
  sqrt: x => { if (!(x > 0) || x === Infinity) return x === 0 || x === Infinity ? x : NaN; return null; },
};
const max = (a, b) => a !== a || b !== b ? NaN : a > b || (a === b && !sgn(a)) ? a : b;
const min = (a, b) => a !== a || b !== b ? NaN : a < b || (a === b && sgn(a)) ? a : b;

// One argument: a parameter, a double from a Float64Array, an i32.
for (const k in REF) {
  const f = Function('x', `return Math.${k}(x);`);
  const loop = Function('A', 'R', 'n', `for (let i = 0; i < n; i++) { const x = A[i]; R[i] = Math.${k}(x); }`);
  const int = Function('n', 'k', `let s = 0; for (let i = -n; i < n; i++) s = Math.${k}(i | 0) + k; return s;`);
  const A = new Float64Array(N), R = new Float64Array(N.length);
  for (let r = 0; r < HOT; r++) f(N[r % 30]);
  for (let r = 0; r < HOT / 10; r++) loop(A, R, N.length);
  int(HOT, 0);
  for (let i = 0; i < N.length; i++) {
    let want = REF[k](N[i]);
    if (want === null) want = N[i] ** 0.5;
    check(`${k}(${show(N[i])})`, f(N[i]), want);
    check(`${k}(${show(N[i])}) of an array`, R[i], want);
  }
  let want = REF[k](HOT - 1);
  if (want === null) want = (HOT - 1) ** 0.5;
  check(`${k} of an i32`, int(HOT, 0), want);
  // What is not a Number is converted, once and in order.
  const log = [], o = { valueOf() { log.push(k); return 2.5; } };
  check(`${k} of an object`, f(o), f(2.5));
  check(`${k} of an object's conversions`, log.join(), k);
  check(`${k} of a string`, f('2.5'), f(2.5));
  check(`${k} of undefined`, f(undefined), f(NaN));
  check(`${k} of null`, f(null), f(0));
  check(`${k} of true`, f(true), f(1));
  let thrown = 0;
  try { f(1n); } catch (e) { thrown = e instanceof TypeError; }
  check(`${k} of a BigInt throws`, thrown, true);
}

// min and max of two to nine, doubles, i32s and both; every order of zeroes and NaN.
for (const k of ['max', 'min']) {
  const g = k === 'max' ? max : min;
  const f2 = Function('a', 'b', `return Math.${k}(a, b);`), f3 = Function('a', 'b', 'c', `return Math.${k}(a, b, c);`);
  const f9 = Function('a', 'b', `return Math.${k}(a, 1, 2, b, 3, 4, a, b, 5);`), f0 = Function(`return Math.${k}();`);
  const loop = Function('A', 'B', 'n', `let s = 0; for (let i = 0; i < n; i++) s += Math.${k}(A[i % 30], B[(i * 7) % 30], i); return s;`);
  const ints = Function('n', `let s = 0; for (let i = 0; i < n; i++) s += Math.${k}(i | 0, 100) - Math.${k}(-i | 0, -7, i & 3); return s;`);
  const mixed = Function('x', 'n', `let s; for (let i = 0; i < n; i++) s = Math.${k}(x, i | 0); return s;`);
  for (let r = 0; r < HOT; r++) { f2(N[r % 30], N[r % 29]); f3(N[r % 30], N[r % 29], N[r % 28]); f9(r, r + 0.5); f0(); }
  const A = new Float64Array(N);
  let s = 0, t = 0;
  for (let i = 0; i < HOT * 3; i++) s += g(g(N[i % 30], N[(i * 7) % 30]), i);
  check(`${k} in a loop`, loop(A, A, HOT * 3), s);
  for (let i = 0; i < HOT * 3; i++) t += g(i, 100) - g(g(-i, -7), i & 3);
  check(`${k} of i32s`, ints(HOT * 3), t);
  check(`${k} of nothing`, f0(), k === 'max' ? -Infinity : Infinity);
  for (let i = 0; i < N.length; i++) for (let j = i % STEP; j < N.length; j += STEP) {
    const a = N[i], b = N[j], n = `${k}(${show(a)}, ${show(b)})`;
    check(n, f2(a, b), g(a, b));
    check(n + ', -0', f3(a, b, -0), g(g(a, b), -0));
    check(n + ' of nine', f9(a, b), [1, 2, b, 3, 4, a, b, 5].reduce(g, a));
  }
  for (const x of N) check(`${k}(${show(x)}, i)`, mixed(x, HOT), g(x, HOT - 1));
  const log = [], o = n => ({ valueOf() { log.push(n); return n; } });
  check(`${k} of objects`, f3(o(3), o(1), o(2)), k === 'max' ? 3 : 1);
  check(`${k} of objects' order`, log.join(), '3,1,2');
  log.length = 0;
  check(`${k} of NaN and an object`, f2(NaN, o(1)), NaN);
  check(`${k} of NaN and an object's conversion`, log.join(), '1');
}

// `**` and Math.pow: a square and a root are exact in every tier.
{
  const P = [2, 0.5, 3, -1, 0, 1, 10, 31, 1023, 1024, -1022, -1023, -1074, NaN, Infinity, -Infinity, 1 / 3];
  const sq = Function('x', 'return x ** 2;'), rt = Function('x', 'return x ** 0.5;'), tw = Function('x', 'return 2 ** x;');
  const sm = Function('x', 'return Math.pow(x, 2);'), rm = Function('x', 'return Math.pow(x, 0.5);'), any = Function('x', 'y', 'return x ** y;');
  const loop = Function('A', 'n', 'let s = 0; for (let i = 0; i < n; i++) { const x = A[i % 30]; s += x ** 2 + Math.pow(x, 2) - (x * x) * 2; } return s;');
  const pows = Function('n', 'let s = 0; for (let i = 0; i < n; i++) s += 2 ** (i & 63); return s;');
  for (let r = 0; r < HOT; r++) { const x = N[r % 30]; sq(x); rt(x); tw(r & 31); sm(x); rm(x); any(x, 2.5); }
  check('squares in a loop', loop(new Float64Array(N), HOT * 3), 0);
  let s = 0, d = [1];
  for (let i = 1; i < 64; i++) d.push(d[i - 1] * 2);
  for (let i = 0; i < HOT * 3; i++) s += d[i & 63];
  check('powers of two in a loop', pows(HOT * 3), s);
  for (const x of N) {
    const root = x === -Infinity ? Infinity : x === 0 ? 0 : Math.sqrt(x);
    for (const [n, f, w] of [['** 2', sq, x * x], ['pow 2', sm, x * x], ['** 0.5', rt, root], ['pow 0.5', rm, root], ['** any 2', y => any(y, 2), x * x], ['** any 0.5', y => any(y, 0.5), root]]) check(`${show(x)} ${n}`, f(x), w);
  }
  let two = 1;
  for (let i = 0; i <= 1024; i++) { check(`2 ** ${i}`, tw(i), two); check(`2 ** any ${i}`, any(2, i), two); two *= 2; }
  two = 1;
  for (let i = 0; i <= 1076; i++) { check(`2 ** -${i}`, tw(-i), two); two /= 2; }
  for (const y of [NaN, Infinity, -Infinity]) { check(`1 ** ${y}`, any(1, y), NaN); check(`-1 ** ${y}`, any(-1, y), NaN); }
  for (const y of P) { check(`NaN ** ${y}`, any(NaN, y), y === 0 ? 1 : NaN); check(`0 ** ${y}`, any(0, y), y !== y ? NaN : y === 0 ? 1 : y > 0 ? 0 : Infinity); }
  check('BigInt ** BigInt', any(3n, 40n), 12157665459056928801n);
  check('string ** 2', sq('3'), 9);
  check('object ** 2', sq({ valueOf() { return 4; } }), 16);
  let thrown = 0;
  try { sq(2n); } catch (e) { thrown = e instanceof TypeError; }
  check('BigInt ** 2 throws', thrown, true);
}

// `%` of doubles: against long division on BigInts of the operands' bits.
{
  const D = new DataView(new ArrayBuffer(8));
  // |x| as m * 2**(e - 1100), exactly.
  const big = x => { D.setFloat64(0, x); const b = D.getBigUint64(0) & 0x7fffffffffffffffn, e = b >> 52n, m = b & 0xfffffffffffffn; return e === 0n ? m << 26n : (m | 0x10000000000000n) << (e + 25n); };
  const U = Number(1n) * 2 ** -550;
  const back = b => { let n = 0n; const top = b.toString(2).length; if (top > 53) { n = BigInt(top - 53); } let r = Number(b >> n), k = Number(n) - 1100; while (k > 900) { r *= 2 ** 900; k -= 900; } while (k < -900) { r *= U; k += 550; } return r * 2 ** k; };
  const rem = (x, y) => { if (x !== x || y !== y || y === 0 || x === Infinity || x === -Infinity) return NaN; if (y === Infinity || y === -Infinity) return x; const r = big(x) % big(y); return zero(sgn(x) ? 0 - back(r) : back(r), x); };
  const f = Function('x', 'y', 'return x % y;'), c = Function('x', 'return x % 3.7;');
  const loop = Function('A', 'n', 'let s = 0; for (let i = 0; i < n; i++) s = A[i % 30] % 0.7 + s * 0.5; return s;');
  for (let r = 0; r < HOT; r++) { f(N[r % 30], 0.3); c(N[r % 30]); }
  let s = 0;
  for (let i = 0; i < 300; i++) s = rem(N[i % 30], 0.7) + s * 0.5;
  loop(new Float64Array(N), HOT * 3);
  check('% in a loop', loop(new Float64Array(N), 300), s);
  for (let i = 0; i < N.length; i++) for (let j = i % STEP; j < N.length; j += STEP) check(`${show(N[i])} % ${show(N[j])}`, f(N[i], N[j]), rem(N[i], N[j]));
  // Quotients next to an integer, where the rounded one is one too many.
  let seed = 7;
  const rnd = () => (seed = (Math.imul(seed, 1103515245) + 12345) >>> 0) / 4294967296;
  for (let i = 0; i < (HOT === 3000 ? 4000 : 200); i++) {
    const y = (rnd() + 1) * 2 ** ((i % 40) - 20), q = Math.floor(rnd() * 2 ** (i % 53)), x = y * q * (1 - (i % 3) * 1.1102230246251565e-16);
    check(`${x} % ${y}`, f(x, y), rem(x, y));
    check(`${-x} % ${y}`, f(-x, y), rem(-x, y));
    check(`${x} % 3.7`, c(x), rem(x, 3.7));
  }
}

// Math.hypot of three, and of more.
{
  const h = Function('a', 'b', 'c', 'return Math.hypot(a, b, c);'), h4 = Function('a', 'b', 'c', 'd', 'return Math.hypot(a, b, c, d);');
  const loop = Function('n', 'let s = 0; for (let i = 0; i < n; i++) s += Math.hypot(2 * (i & 1), 3 * (i & 1), 6 * (i & 1)); return s;');
  for (let r = 0; r < HOT; r++) { h(r, 2, 3); h4(r, 1, 2, 3); }
  check('hypot(2, 3, 6)', h(2, 3, 6), 7);
  check('hypot(1, 2, 4, 10)', h4(1, 2, 4, 10), 11);
  check('hypot in a loop', loop(HOT * 2), 7 * HOT);
  check('hypot(NaN, -Infinity, 1)', h(NaN, -Infinity, 1), Infinity);
  check('hypot(-0, -0, -0)', h(-0, -0, -0), 0);
  check('hypot(1e300, 1e300, 0)', h(3e300, 4e300, 0) > 4.99e300, true);
  check('hypot of objects', h({ valueOf() { return 2; } }, '3', 6), 7);
}

// Math.random: in range, never merged nor moved, and one step of the state each.
{
  const f = Function('n', 'let lo = 1, hi = 0, same = 0; for (let i = 0; i < n; i++) { const a = Math.random(), b = Math.random(); if (a === b) same++; if (a < lo) lo = a; if (b > hi) hi = b; } return [lo, hi, same];');
  f(10); f(HOT);
  const [lo, hi, same] = f(HOT * 20);
  check('random ranges', lo >= 0 && hi < 1 && lo < 0.05 && hi > 0.95, true);
  check('random repeats', same, 0);
  const one = Function('return Math.random();'), seen = new Set();
  for (let i = 0; i < HOT; i++) seen.add(one());
  check('random values', seen.size, HOT);
  const pick = Function('A', 'n', 'const c = A.map(() => 0); for (let i = 0; i < n; i++) c[Math.floor(Math.random() * A.length)]++; return c;');
  const c = pick([1, 2, 3, 4], HOT * 8);
  check('random picks', c.reduce((a, b) => a + b), HOT * 8);
  check('random picks all', c.every(x => x > HOT), true);
}

// A replaced function is the one that is called, from the next turn on.
{
  const keep = {};
  const F = ['max', 'min', 'round', 'clz32', 'random', 'hypot', 'abs', 'pow'];
  for (const k of F) {
    const f = Function('n', 'at', 'g', `let s = 0; for (let i = 0; i < n; i++) { if (i === at) g(); s += Math.${k}(4, 2, 1) >= 0 ? 0 : 1; } return s;`);
    keep[k] = Math[k];
    f(HOT * 2, -1);
    check(`${k} replaced`, f(HOT * 2, HOT, () => { Math[k] = () => -1; }), HOT);
    check(`${k} replaced before`, f(HOT, -1), HOT);
    Math[k] = keep[k];
    check(`${k} restored`, f(HOT, -1), 0);
  }
}
console.log(out.length ? out.join('\n') : 'ok');
