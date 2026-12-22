// Model test of Map/Set deletion, compaction and live iteration against a
// simple list model kept in the program itself, plus fixed order scenarios.
var seed = 7;
const STEPS = 2500;
function rnd(n) { seed ^= seed << 13; seed >>>= 0; seed ^= seed >>> 17; seed ^= seed << 5; seed >>>= 0; return seed % n; }
class Model { // entries with ids; deleted ones flagged, never moved
  constructor() { this.e = []; }
  find(k) { return this.e.find(x => !x.dead && Object.is(x.k, k)); }
  set(k, v) { const f = this.find(k); if (f) f.v = v; else this.e.push({ k, v, dead: false }); }
  del(k) { const f = this.find(k); if (f) { f.dead = true; return true; } return false; }
  clear() { for (const x of this.e) x.dead = true; }
  size() { return this.e.reduce((n, x) => n + !x.dead, 0); }
  next(c) { while (c.i < this.e.length) { const x = this.e[c.i++]; if (!x.dead) return x; } return null; }
}
let bad = 0, checks = 0;
function eq(a, b, w) { checks++; if (!Object.is(a, b)) { if (bad++ < 10) console.log('BAD', w, String(a), String(b)); } }
function run(isMap, steps, keys, mode) {
  const C = isMap ? new Map() : new Set(); const M = new Model();
  const its = [];
  const mk = i => mode === 0 ? i : mode === 1 ? 'k' + i : mode === 2 ? objs[i] : i / 4;
  const objs = []; for (let i = 0; i < keys; i++) objs.push({ i });
  let next = 0;
  for (let s = 0; s < steps; s++) {
    const op = rnd(100);
    if (op < 45) { const k = mk(mode === 3 ? next++ % keys : rnd(keys)); if (isMap) { C.set(k, s); M.set(k, s); } else { C.add(k); M.set(k, k); } }
    else if (op < 90 - (s % 500 < 250 ? 20 : 0)) { const k = mk(rnd(keys)); eq(C.delete(k), M.del(k), 'del'); }
    else if (op < 91 && rnd(6) === 0) { C.clear(); M.clear(); }
    else if (op < 93) { if (its.length < 6) { const kind = rnd(4); its.push([kind === 0 ? C.keys() : kind === 1 ? C.values() : kind === 2 ? C.entries() : gen(C), { i: 0 }, kind]); } }
    else { for (let q = 0; q < its.length; q++) { const [it, c, kind] = its[q]; const r = it.next(); const x = c.done ? null : M.next(c); if (!x) c.done = true; eq(r.done, !x, 'done'); if (x && !r.done) { if (kind === 0) eq(r.value, x.k, 'key'); else if (kind === 1) eq(r.value, isMap ? x.v : x.k, 'val'); else if (kind === 2 || isMap) { eq(r.value[0], x.k, 'ek'); eq(r.value[1], isMap ? x.v : x.k, 'ev'); } else eq(r.value, x.k, 'gk'); } if (!x) { its.splice(q, 1); q--; } } }
    if (s % 97 === 0) { eq(C.size, M.size(), 'size'); const l = isMap ? [...C.keys()] : [...C]; const m = M.e.filter(x => !x.dead); eq(l.length, m.length, 'len'); for (let i = 0; i < l.length; i++) eq(l[i], m[i].k, 'order'); if (m.length) { const p = m[rnd(m.length)]; eq(C.has(p.k), true, 'has'); if (isMap) eq(C.get(p.k), p.v, 'get'); } }
    if (M.e.length > 4000 && its.length === 0) M.e = M.e.filter(x => !x.dead);
  }
  return C;
}
function* gen(C) { for (const x of C) yield x; }
for (let r = 0; r < 3; r++) for (const m of [0, 1, 2, 3]) { run(true, STEPS, 40 + r * 60, m); run(false, STEPS, 40 + r * 60, m); run(true, STEPS, 600, m); }
// walks whose body deletes, re-adds and clears
function walk(n, f, form) {
  const s = new Set(), m = new Map(); for (let i = 0; i < n; i++) { s.add(i); m.set(i, i * 2); }
  const out = []; let steps = 0; const lim = 3000;
  if (form === 0) for (const x of s) { out.push(x); if (++steps > lim) break; f(x, s, m, steps); }
  else if (form === 1) { try { s.forEach(x => { out.push(x); if (++steps > lim) throw 1; f(x, s, m, steps); }); } catch (e) { } }
  else if (form === 2) for (const [k, v] of m) { out.push(k); if (++steps > lim) break; f(k, m, s, steps); }
  else if (form === 3) { try { m.forEach((v, k) => { out.push(k); if (++steps > lim) throw 1; f(k, m, s, steps); }); } catch (e) { } }
  else if (form === 4) for (const k of m.keys()) { out.push(k); if (++steps > lim) break; f(k, m, s, steps); }
  else if (form === 5) { const it = s.values(); let r; while (!(r = it.next()).done) { out.push(r.value); if (++steps > lim) break; f(r.value, s, m, steps); } }
  let h = 0; for (const x of out) h = (h * 31 + x) | 0; return out.length + ':' + h + ':' + s.size + ':' + m.size;
}
const put = (c, k) => c.add ? c.add(k) : c.set(k, k);
const F = {
  delself: (x, c) => { c.delete(x); }, delreadd: (x, c, d, n) => { c.delete(x); if (n < 900) put(c, x); }, delprev: (x, c) => { c.delete(x - 1); }, delnext: (x, c) => { c.delete(x + 1); }, delnext5: (x, c) => { for (let i = 1; i < 6; i++) c.delete(x + i); },
  worklist: (x, c, d, n) => { c.delete(x); if (n < 2000) { put(c, 1000 + n * 2); if (n % 3) put(c, 1001 + n * 2); } }, clear: (x, c, d, n) => { if (n === 50) { c.clear(); put(c, 7); put(c, 8); } if (n === 51) for (let i = 0; i < 300; i++) put(c, 100 + i); if (n === 150) c.clear(); },
  lru: (x, c, d, n) => { put(c, 5000 + n); const k = c.keys().next().value; c.delete(k); }, delall: (x, c, d, n) => { if (n % 100 === 0) for (let i = 0; i < 200; i++) c.delete(i + n); }, addmany: (x, c, d, n) => { if (n < 5) for (let i = 0; i < 100; i++) { put(c, n * 1000 + i); c.delete(n * 1000 + i - 1); } },
  churn: (x, c, d, n) => { for (let i = 0; i < 5; i++) { put(c, 100000 + i); c.delete(100000 + i); } },
};
for (const k of Object.keys(F)) for (const n of [5, 8, 9, 64, 65, 100, 200, 1000]) for (let form = 0; form < 6; form++) console.log(k, n, form, walk(n, F[k], form));
console.log('bad', bad, 'checks', checks > STEPS * 10);
