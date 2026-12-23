// Run by array_length_in_loops.rs. An array whose `length` is written in the
// loop that fills it: what the loop holds of the array must be read again.
const out = [];
const show = (a) => a.length + '[' + (a.length > 12 ? a.slice(0, 5).join() + '..' + a.slice(-5).join() : a.join()) + ']';
const N = [3, 100, 101, 205, 1001, 5003, 30007];
const put = (name, f) => { const r = []; for (const n of N) { let v; try { v = f(n); } catch (e) { v = 'throws ' + e.name; } r.push(v); } out.push(name + ': ' + r.join(' ')); };
put('chain', (n) => { const a = []; let len = 0; for (let i = 0; i < n; i++) { a[len++] = i; if (len === 100) a.length = len = 0; } return show(a) + len; });
put('zero', (n) => { const a = []; let len = 0; for (let i = 0; i < n; i++) { a[len] = i; len++; if (len === 100) { a.length = 0; len = 0; } } return show(a) + len; });
put('push', (n) => { const a = []; for (let i = 0; i < n; i++) { a.push(i); if (a.length === 100) a.length = 0; } return show(a); });
put('half', (n) => { const a = []; let len = 0; for (let i = 0; i < n; i++) { a[len] = i; len++; if (len === 100) { len = 0; a.length = 50; } } return show(a) + len; });
put('to end', (n) => { const a = []; let len = 0; for (let i = 0; i < n; i++) { a[len++] = i; if (len === 100) { len = 60; a.length = len; } } return show(a) + len; });
put('alias', (n) => { const a = [], b = a; let len = 0; for (let i = 0; i < n; i++) { a[len++] = i; if (len === 64) b.length = len = 0; } return show(a) + len; });
put('two', (n) => { const a = [], b = []; let len = 0; for (let i = 0; i < n; i++) { a[len] = i; b[len] = -i; len++; if (len === 32) { a.length = 0; len = 0; } } return show(a) + show(b) + len; });
put('swap', (n) => { let a = [], b = []; let len = 0; for (let i = 0; i < n; i++) { a[len++] = i; if (len === 32) { const t = a; a = b; b = t; a.length = len = 0; } } return show(a) + show(b) + len; });
put('sum', (n) => { const a = []; let len = 0, s = 0, m = 0; for (let i = 0; i < n; i++) { a[len++] = i; if (len === 50) { for (let k = 0; k < a.length; k++) s += a[k]; m += a.length; a.length = len = 0; } } return s + ':' + m + show(a); });
put('read', (n) => { const a = [1, 2, 3]; let s = 0, u = 0; for (let i = 0; i < n; i++) { const x = a[i % 3]; if (x === undefined) u++; else s += x; if (i === 90) a.length = 1; if (i === 200) a[2] = 7; } return s + ':' + u + show(a); });
put('grow', (n) => { const a = []; for (let i = 0; i < n; i++) { a[i & 7] = i; if ((i & 63) === 40) a.length = 12; if ((i & 63) === 50) a.length = 3; } return show(a) + Object.keys(a).join(); });
put('member', (n) => { const o = { a: [], n: 0 }; for (let i = 0; i < n; i++) { o.a[o.n++] = i; if (o.n === 40) o.a.length = o.n = 0; } return show(o.a) + o.n; });
class Buf { constructor() { this.b = []; this.n = 0; } add(x) { this.b[this.n++] = x; if (this.n === 40) this.clear(); } clear() { this.b.length = 0; this.n = 0; } }
put('class', (n) => { const o = new Buf(); for (let i = 0; i < n; i++) o.add(i); return show(o.b) + o.n; });
const clear = (a) => { a.length = 0; };
put('call', (n) => { const a = []; let len = 0; for (let i = 0; i < n; i++) { a[len++] = i; if (len === 100) { clear(a); len = 0; } } return show(a) + len; });
put('computed', (n) => { const a = []; const k = 'length'; let len = 0; for (let i = 0; i < n; i++) { a[len++] = i; if (len === 100) { a[k] = 0; len = 0; } } return show(a) + len; });
put('doubles', (n) => { const a = []; let len = 0; for (let i = 0; i < n; i++) { a[len++] = i + 0.5; if (len === 100) a.length = len = 0; } return show(a) + len; });
put('strings', (n) => { const a = []; let len = 0, t = 0; for (let i = 0; i < n; i++) { a[len++] = 's' + (i & 7); if (len === 100) { t += a.join('').length; a.length = len = 0; } } return show(a) + t; });
put('objects', (n) => { const a = []; let len = 0, t = 0; for (let i = 0; i < n; i++) { a[len++] = { i }; if (len === 100) { for (const x of a) t += x.i & 3; a.length = len = 0; } } return a.length + ':' + t; });
put('no op', (n) => { const a = []; let len = 0; for (let i = 0; i < n; i++) { a[len++] = i; a.length = len; if (len === 100) a.length = len = 0; } return show(a) + len; });
put('odd', (n) => { const a = []; let len = 0; for (let i = 0; i < n; i++) { a[len++] = i; if (len === 100) { a.length = i & 1 ? '0' : 0.0; len = 0; } } return show(a) + len; });
put('bad', (n) => { const a = []; let len = 0; for (let i = 0; i < n; i++) { a[len++] = i; if (len === 100) { if (i > 900) a.length = -1; a.length = len = 0; } } return show(a) + len; });
put('frozen', (n) => { const a = []; let len = 0; for (let i = 0; i < n; i++) { a[len++] = i; if (len === 100) { if (i > 900) Object.freeze(a); a.length = len = 0; } } return show(a) + len; });
put('subclass', (n) => { class A extends Array {} const a = new A(); let len = 0; for (let i = 0; i < n; i++) { a[len++] = i; if (len === 100) a.length = len = 0; } return show(a) + len; });
put('args', function (n) { const a = arguments; let s = 0; for (let i = 0; i < n; i++) { a[i & 3] = i; if ((i & 31) === 31) a.length = 0; s += a.length; } return s; });
put('chunks', (n) => { let codes = [], r = ''; for (let len = 0, c = 32; c <= 32 + n; c++) { codes[len++] = c & 127; if (len === 1000) { r += String.fromCharCode.apply(null, codes); codes.length = len = 0; } } r += String.fromCharCode.apply(null, codes); let h = 0; for (let i = 0; i < r.length; i++) h = (h * 31 + r.charCodeAt(i)) | 0; return r.length + ':' + h; });
// script-level loops
var ga = [], gl = 0; for (var gi = 0; gi < 30007; gi++) { ga[gl++] = gi; if (gl === 100) ga.length = gl = 0; } out.push('script: ' + show(ga) + gl);
console.log(out.join('\n'));
