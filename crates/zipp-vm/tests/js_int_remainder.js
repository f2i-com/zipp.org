// Run by js_int_remainder.rs.
// Remainders of small integers in hot code: constants, variables, signs, zeros, limits.
const KS = [1, -1, 2, -2, 3, -3, 5, 6, 7, 9, 10, -10, 11, 12, 13, 16, 25, 31, 64, 100, 125, 127, 128, 255, 625, 641, 1000, 1001, 4096, 10007, 65535, 65536, 65537, 99999, 1000003, 16777213, 1 << 30, (1 << 30) + 1, 1431655765, 2147483629, 2147483646, 2147483647, -2147483647, -2147483648, 0];
const XS = [0, 1, 2, 3, 5, 9, 10, 11, 99, 100, 127, 128, 641, 65535, 65536, 1000003, 1 << 30, 1431655764, 1431655765, 1431655766, 2147483629, 2147483645, 2147483646, 2147483647];
const all = []; for (const x of XS) all.push(x); for (const x of XS) if (x) all.push(-x); all.push(-2147483648);
let seed = 12345; const rnd = () => (seed = (Math.imul(seed, 1103515245) + 12345) | 0);
const pos = [], any = []; for (let i = 0; i < 4096; i++) { const r = rnd(); any.push(r >> (i & 31)); pos.push((r >>> 1) >> (i & 30)); }
const out = []; const s = (v) => Object.is(v, -0) ? '-0' : String(v);
for (const k of KS) {
  // nonnegative first, so that the integer form is compiled, then every sign
  const f = new Function('a', 'n', `let h = 0, z = 0; for (let i = 0; i < n; i++) { const r = a[i % a.length] % ${k}; h = (Math.imul(h, 31) + r) | 0; if (r === 0) { z++; if (1 / r < 0) z += 1000; } } return h + ':' + z;`);
  const g = new Function('a', 'k', 'n', `let h = 0, z = 0; for (let i = 0; i < n; i++) { const r = (a[i & 4095] | 0) % k; h = (Math.imul(h, 31) + r) | 0; if (r === 0) { z++; if (1 / r < 0) z += 1000; } } return h + ':' + z;`);
  const one = new Function('x', `return x % ${k};`);
  let r = [f(pos, 30000), g(pos, k, 30000)];
  for (let i = 0; i < 300; i++) one(pos[i]);
  r.push(f(any, 30000), g(any, k, 30000), f(pos, 30000));
  let w = ''; for (const x of all) w += s(one(x)) + ',';
  let h = 0; for (let i = 0; i < w.length; i++) h = (Math.imul(h, 33) + w.charCodeAt(i)) | 0;
  out.push(k + ' ' + r.join(' ') + ' ' + h + ' ' + w.slice(0, 60));
}
function mix(n) { let s = 0, t = '', q = 0; for (let i = -50; i < n; i++) { s += (i % 7) * 0.5; if (i % 3 === 0) q++; if (!(i % 5)) q += 2; if (i % 1000 === 999) t += i % 13; } return s + '|' + q + '|' + t.length; }
for (const n of [10, 5000, 60000]) out.push('mix ' + mix(n));
function dbl(n) { let a = 0; for (let i = 0; i < n; i++) { const x = i > 40000 ? i + 0.5 : i; a += x % 4; } return a; } out.push('dbl ' + dbl(1000) + ' ' + dbl(60000));
function odd(n) { let a = 0; for (let i = 0; i < n; i++) { const x = i === 50000 ? '17' : i === 50001 ? NaN : i === 50002 ? undefined : i; const r = x % 10; if (r === r) a += r; } return a; } out.push('odd ' + odd(1000) + ' ' + odd(60000));
function zero(n) { let c = 0; for (let i = 0; i < n; i++) { const d = i % 9000; const r = 7 % d; if (r !== r) c++; } return c; } out.push('zero ' + zero(60000));
function gcd(a, b) { while (b) { const t = a % b; a = b; b = t; } return a; } let gg = 0; for (let i = 1; i < 60000; i++) gg = (gg + gcd(i * 6, 360360)) | 0; out.push('gcd ' + gg + ' ' + gcd(-48, 36) + ' ' + s(gcd(-48, 12)));
console.log(out.join('\n'));
