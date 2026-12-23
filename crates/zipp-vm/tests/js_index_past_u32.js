// A computed index of 2**32 or more names no element, whatever its low half.
'use strict';
const out = [];
const check = (name, ok) => { if (!ok) out.push(name); };
const base = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
const make = [() => base.slice(), () => new Uint8Array(base), () => new Int32Array(base), () => new Float64Array(base), () => new Float32Array(base)];
function read(o, k) { let t = 0; for (let i = 0; i < 10; i++) { const x = o[k * 1.0 + i * 0.5 * 2]; if (x !== undefined) t += +x; } return t; }
function write(o, k) { for (let i = 0; i < 10; i++) o[k * 1.0 + i * 0.5 * 2] = 77; }
for (const mk of make) {
  const o = mk(), name = o.constructor.name;
  for (let n = 0; n < 4000; n++) read(o, 0);
  check(name + ' read', read(o, 0) === 45);
  for (const k of [2 ** 32, 3 * 2 ** 32, -(2 ** 32), 2 ** 40]) check(`${name} read ${k}`, read(o, k) === 0);
  for (let n = 0; n < 4000; n++) write(o, 0);
  for (const k of [2 ** 32, -(2 ** 32), 2 ** 40]) { const c = mk(); write(c, k); check(`${name} write ${k}`, base.every((x, i) => c[i] === x)); }
}
function code(s, k) { let t = 0; for (let i = 0; i < 4; i++) t += s.charCodeAt(k + i * 0.5 * 2) || 0; return t; }
function at(s, k) { let t = ''; for (let i = 0; i < 4; i++) t += s[k + i * 0.5 * 2] ?? '.'; return t; }
const s = 'abcdefghij'.repeat(3);
for (let n = 0; n < 4000; n++) { code(s, 0); at(s, 0); }
check('charCodeAt', code(s, 0) === 97 + 98 + 99 + 100 && code(s, 2 ** 32) === 0);
check('string index', at(s, 0) === 'abcd' && at(s, 2 ** 32) === '....');
console.log(out.length === 0 ? 'ok' : 'FAILED: ' + out.join(', '));
