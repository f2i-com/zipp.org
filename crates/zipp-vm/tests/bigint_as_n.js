// BigInt.asUintN / asIntN against their definition, for values of every size
// and sign around the word boundaries.
const log = [];
function uint(b, x) { if (b === 0) return 0n; const m = 1n << BigInt(b); const r = x % m; return r < 0n ? r + m : r; }
function int(b, x) { if (b === 0) return 0n; const u = uint(b, x), h = 1n << BigInt(b - 1); return u >= h ? u - (h << 1n) : u; }
const values = [0n, 1n, -1n, 5n, -5n];
for (const p of [15n, 31n, 32n, 46n, 47n, 48n, 62n, 63n, 64n, 65n, 95n, 126n, 127n, 128n, 129n, 191n, 192n, 200n, 256n, 500n])
  for (const d of [-1n, 0n, 1n]) values.push((1n << p) + d, -(1n << p) + d);
let x = 0x1234567890abcdefn;
for (let i = 0; i < 40; i++) { x = (x * 6364136223846793005n + 1442695040888963407n) & ((1n << BigInt(20 + i * 9)) - 1n); values.push(x, -x); }
const widths = [0, 1, 2, 7, 8, 16, 31, 32, 33, 47, 48, 62, 63, 64, 65, 100, 125, 126, 127, 128, 129, 200, 300];
let wrong = 0, seen = 0;
function check(b, v) {
  if (BigInt.asUintN(b, v) !== uint(b, v)) wrong++;
  if (BigInt.asIntN(b, v) !== int(b, v)) wrong++;
  seen++;
}
for (let k = 0; k < 6; k++) for (const b of widths) for (const v of values) check(b, v);
log.push(`checked ${seen} wrong ${wrong}`);
// the usual 64-bit hashes
function fnv64(s) { let h = 0xcbf29ce484222325n; for (let i = 0; i < s.length; i++) h = BigInt.asUintN(64, (h ^ BigInt(s.charCodeAt(i))) * 0x100000001b3n); return h; }
function mix64(z) { z = BigInt.asUintN(64, z + 0x9e3779b97f4a7c15n); z = BigInt.asUintN(64, (z ^ (z >> 30n)) * 0xbf58476d1ce4e5b9n); z = BigInt.asUintN(64, (z ^ (z >> 27n)) * 0x94d049bb133111ebn); return z ^ (z >> 31n); }
let m = 0n; for (let i = 0; i < 3000; i++) m = mix64(m ^ BigInt(i));
let t = 0n; for (let i = 0; i < 300; i++) t = BigInt.asIntN(64, t * 31n + fnv64('key' + i));
log.push(`${fnv64('hello world').toString(16)} ${m.toString(16)} ${t}`);
// conversions and what throws
const errs = [];
for (const f of [() => BigInt.asUintN(64, 1), () => BigInt.asIntN(-1, 1n), () => BigInt.asUintN(2 ** 53, 1n), () => BigInt.asUintN(64, undefined), () => BigInt.asUintN(64, Symbol()), () => BigInt.asIntN(64), () => BigInt.asUintN(1n, 1n)])
  for (let k = 0; k < 3; k++) try { f(); errs.push('none'); } catch (e) { if (k === 0) errs.push(e.constructor.name); }
log.push(errs.join());
const order = [];
log.push(String(BigInt.asUintN({ valueOf() { order.push('bits'); return 8; } }, { valueOf() { order.push('value'); return 511n; } })), String(BigInt.asIntN('8', '255')), String(BigInt.asUintN(8.9, true)), String(BigInt.asUintN(undefined, 7n)), String(BigInt.asIntN(64, Object(-(1n << 100n) - 3n))), order.join());
// a DataView takes the low 64 bits
const dv = new DataView(new ArrayBuffer(16)); let sum = 0n;
for (let k = 0; k < 40; k++) for (const v of values) { dv.setBigUint64(0, v); dv.setBigInt64(8, v, true); sum = BigInt.asUintN(200, sum * 3n + dv.getBigUint64(0) + dv.getBigInt64(8, true)); }
log.push(sum.toString(16));
console.log(log.join('\n'));
