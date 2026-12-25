'use strict';
// Loops that read captured variables, with everything that may change one in the
// middle of the loop: the loop itself, a closure it calls, a getter, a setter, a
// valueOf, a callback, a generator, a proxy; and with nothing that does.
const out = [];
const say = (name, v) => out.push(name + ' ' + (typeof v === 'object' ? JSON.stringify(v) : String(v)));
const T = {};

T.still = (() => { let k = 3; const set = v => { k = v; };
  return n => { set(n % 5); const a = [1, 2, 3, 4]; let s = 0; for (let i = 0; i < a.length; i++) s += a[i] * k; return s; }; })();
T.itself = (() => { let k = 1; return n => { k = n % 3; let s = 0; for (let i = 0; i < 5; i++) { s += k; if (i === 2) k = 7; } return s; }; })();
T.closure = (() => { let k = 1; const bump = () => { k++; }; return n => { k = n % 3; let s = 0; for (let i = 0; i < 5; i++) { s += k; bump(); } return s; }; })();
T.getter = (() => { let k = 1; const o = { get v() { k += 2; return 1; } }; return n => { k = n % 4; let s = 0; for (let i = 0; i < 4; i++) { s += k; s += o.v; } return s; }; })();
T.setter = (() => { let k = 1; const o = { set v(x) { k = x; } }; return n => { k = n % 4; let s = 0; for (let i = 0; i < 4; i++) { s += k; o.v = s; } return s; }; })();
T.valueOf = (() => { let k = 1; const o = { valueOf() { k *= 2; return 1; } }; return n => { k = 1 + n % 4; let s = 0; for (let i = 0; i < 4; i++) { s += k; s += o * 1; } return s; }; })();
T.loose = (() => { let k = 1; const o = { valueOf() { k++; return 3; } }; return n => { k = n % 4; let s = 0; for (let i = 0; i < 4; i++) { s += k; if (o == 3) s += 10; } return s; }; })();
T.toStr = (() => { let k = 1; const o = { toString() { k++; return 'z'; } }; return n => { k = n % 4; let s = ''; for (let i = 0; i < 4; i++) s += k + `${o}`; return s; }; })();
T.compare = (() => { let k = 0; const o = { valueOf() { k += 3; return 2; } }; return n => { k = n % 2; let s = 0; for (let i = 0; i < 4; i++) { s += k; if (o < i) s += 100; } return s; }; })();
T.callback = (() => { let k = 0; return n => { k = n % 2; let s = 0; for (let i = 0; i < 4; i++) { s += k; [1, 2].forEach(x => { k += x; }); } return s; }; })();
T.reading = (() => { let k = 0; return n => { k = n % 7; let s = 0; for (let i = 0; i < 4; i++) { s += k; s += [1, 2].map(x => x * k).length; } return s; }; })();
T.gen = (() => { let k = 0; function* g() { for (let i = 0; i < 4; i++) { k += i; yield k; } } return n => { k = n % 3; let s = 0; for (const v of g()) s += v * k; return s; }; })();
T.proxy = (() => { let k = 0; const p = new Proxy({}, { get(t, key) { k += 5; return 1; } }); return n => { k = n % 3; let s = 0; for (let i = 0; i < 3; i++) { s += k; s += p.x; } return s; }; })();
T.local = n => { let k = n % 6; const get = () => k, inc = () => { k++; }; let s = 0; for (let i = 0; i < 5; i++) { s += k; if (i & 1) inc(); s += get(); } return s; };
T.localStill = n => { let k = n % 6; const get = () => k; let s = 0; for (let i = 0; i < 5; i++) { s += k * i; } return s + get(); };
T.never = (() => { let k = 5; const set = v => { k = v; }; return n => { set(n); let s = 0; for (let i = 0; i < 0; i++) s += k; return s; }; })();
T.types = (() => { const vals = [1, 2.5, 'a', null, undefined, true, 2 ** 31]; let k; const set = v => { k = v; };
  return n => { set(vals[n % 7]); let s = ''; for (let i = 0; i < 3; i++) s += k; return s; }; })();
T.dead = n => { try { for (let i = 0; i < 3; i++) { if (i === n % 4) return later; } return 'no'; } catch (e) { return e.name; } finally { if (n < 0) say('x', 1); } let later = 1; };
T.store = (() => { let k = 1; const set = v => { k = v; }; const a = [0, 0, 0]; return n => { set(n % 9); for (let i = 0; i < 3; i++) a[i] = k + i; return a[0] + a[1] * 10 + a[2] * 100; }; })();
T.push = (() => { let k = 1; const set = v => { k = v; }; return n => { set(n % 9); const a = []; for (let i = 0; i < 3; i++) a.push(k + i); return a.join(); }; })();
T.fields = (() => { let k = 1; const set = v => { k = v; }; const o = { x: 0, y: 0 }; return n => { set(n % 9); o.x = 0; for (let i = 0; i < 3; i++) { o.x += k; o.y = i; } return o.x; }; })();
T.nested = (() => { let k = 1, m = 2; const set = v => { k = v; }; return n => { set(n % 5); m = n % 3; let s = 0; for (let i = 0; i < 3; i++) { for (let j = 0; j < 3; j++) s += k * m; if (i === 1) m = 9; } return s; }; })();
T.while = (() => { let stop = false; const go = v => { stop = v > 3; }; return n => { stop = false; let i = 0; while (!stop) { i++; go(i); } return i; }; })();
T.break = (() => { let lim = 3; const set = v => { lim = v; }; return n => { set(n % 6); let i = 0; for (;;) { if (i >= lim) break; i++; } return i; }; })();
class C { constructor() { this.v = 2; } arrow() { return n => { let s = 0; for (let i = 0; i < 3; i++) s += this.v * n; return s; }; } change() { return n => { let s = 0; this.v = n % 3; for (let i = 0; i < 3; i++) { s += this.v; this.v++; } return s; }; } }
T.thisArrow = new C().arrow(); T.thisChange = new C().change();
T.toArg = (() => { let k = 0; const g = x => { k = x; return x; }; return n => { let s = 0; for (let i = 0; i < 4; i++) { s += k; s += g(i + n % 2); } return s; }; })();
T.gc = (() => { let k = { v: 1 }; const set = v => { k = { v }; }; return n => { set(n % 8); let s = 0; for (let i = 0; i < 4; i++) { const o = [i, { i }]; s += k.v + o[1].i; } return s; }; })();
T.throws = (() => { let k = 1; const bad = i => { if (i === 2) { k = 50; throw new Error('e'); } }; return n => { k = n % 4; let s = 0; for (let i = 0; i < 4; i++) { try { s += k; bad(i); } catch { s += k; } } return s; }; })();

for (const name in T) {
  const f = T[name]; let sum = 0, text = '';
  for (let n = 0; n < 6000; n++) { const r = f(n); if (typeof r === 'number') sum += r; else if (n % 997 === 0) text += r + ';'; }
  say(name, sum + ' ' + text);
  say(name, [0, 1, 2, 3, 4, 5, 6].map(n => String(f(n))));
}
console.log(out.join('\n'));
