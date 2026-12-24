// Numbers to strings and back, in compiled code: kept strings, digits read where they lie.
const S = (n) => String(n), P = (n) => n + '', Q = (n) => '' + n, T = (n) => `${n}`, U = (n) => n.toString();
const forms = [S, P, Q, T, U];
for (let i = 0; i < 5000; i++) for (const f of forms) f(i & 2047);
const ns = [0, -0, 7, 42, 99, 100, 101, 1023, 1024, 1123, 1124, 2147483647, -1, -99, -100, -1024, -2147483648, 4294967296, 1.5, -1e-7, 1e21, NaN, Infinity];
for (const n of ns) console.log(forms.map((f) => f(n)).join(' '));
let bad = 0; const seen = [];
for (let i = -30000; i < 30000; i += 7) { const s = S(i); if (+s !== i || s !== P(i) || s.length !== T(i).length || U(i) !== s) bad++; if (i % 5 === 0) seen.push([i, s]); }
let junk = []; for (let i = 0; i < 2e5; i++) { junk.push('j' + i); if (junk.length > 500) junk = []; }
for (const [i, s] of seen) if (s !== i.toString() || s !== S(i)) bad++;
console.log(bad, seen.length);
// A kept string is everyone's: appending to one, keying by one and slicing one leave it as it was.
let a = S(5000), b = S(5000); a += 'x'; a += 'y'; console.log(a, b, S(5000)); let c = P(6000); for (let i = 0; i < 40; i++) c += i & 7; console.log(c, P(6000));
const map = new Map(), obj = {}; for (let i = 0; i < 3000; i++) { map.set(S(i), i); obj[P(i)] = i; } console.log(map.size, map.get('2999'), obj[2999], Object.keys(obj).length, S(1234).slice(1, 3), S(1234)[2], S(1234).split('').join('-'));

const N = (s) => Number(s), I = (s, r) => parseInt(s, r), J = (s) => parseInt(s), F = (s) => parseFloat(s), G = (s) => +s, M = (s) => s * 1, K = (s) => s - 0;
for (let i = 0; i < 5000; i++) { const s = String(i); N(s); I(s, 10); J(s); F(s); G(s); M(s); K(s); }
for (const s of ['', '0', '00', '007', '12', '999999999', '1000000000', '4294967296', '12345678901234567890', '-5', '+5', '-0', ' 12 ', '1 2', '12px', '0x1f', '0b11', '0o17', '1e3', '1.5', '.5', '5.', '-.5e-2', 'Infinity', '-Infinity', 'x', '１２', '\u00a012', '\ufeff12', '12\u0085', '1_000', '١', 'é1', '1\ud800', '\ud8001'])
  console.log(JSON.stringify(s), N(s), J(s), I(s, 10), I(s, 0), I(s, 16), I(s, 2), I(s, 37), I(s, undefined), I(s, null), I(s, '10'), F(s), G(s), M(s), K(s), Object.is(J(s), -0), Object.is(F(s), -0), Object.is(N(s), -0));
for (const v of [12, -12, 0, -0, 1.9, -1.9, 1e21, 1e-7, 2147483648, NaN, Infinity, null, undefined, true, 12n, [12], ['7', 8], {}, { toString: () => '33' }, { valueOf: () => 44, toString: () => '55' }])
  console.log(N(v), J(v), I(v, 10), I(v, 8), F(v), Object.is(J(v), -0), Object.is(F(v), -0));
const order = []; const tell = (n, v) => ({ toString() { order.push(n); return v; }, valueOf() { order.push(n + 'v'); return v; } });
console.log(I(tell('s', '77'), tell('r', 8)), order.join()); for (const f of [N, J, F, G]) try { console.log(f(Symbol())); } catch (e) { console.log(e.name); }
try { I('5', Symbol()); } catch (e) { console.log(e.name); } try { I(Symbol(), tell('late', 1)); } catch (e) { console.log(e.name, order.length); }
const rope = (() => { let s = ''; for (let i = 0; i < 300; i++) s += i % 10; return s; })(); console.log(N(rope), J(rope), F(rope), I(rope, 7), J(rope.slice(3, 9)), N(rope.slice(3, 9)));
const real = globalThis.parseInt; globalThis.parseInt = () => 'mine'; console.log(J('5')); globalThis.parseInt = real; console.log(J('5'));
