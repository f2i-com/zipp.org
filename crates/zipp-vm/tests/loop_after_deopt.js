// Functions compiled for one kind of value whose loops then meet another, in
// the middle of a run: the loop goes on in the interpreter, gets a body of its
// own, and the function is made again. What it computes stays the same.
const out = [];
const show = (v) => (typeof v === "number" ? (Object.is(v, -0) ? "-0" : String(+v.toFixed(6))) : String(v));
function check(name, f, ...inputs) {
  const row = [];
  for (const input of inputs) {
    let r;
    for (let k = 0; k < 6; k++) {
      let now;
      try { now = show(f(input)); } catch (e) { now = e.constructor.name; }
      if (k && now !== r) row.push("CHANGED");
      r = now;
    }
    row.push(r);
  }
  out.push(name + ": " + row.join(" | "));
}
const N = 5000;
const fill = (n, f) => Array.from({ length: n }, (_, i) => f(i));
const ints = fill(N, (i) => (i * 7) % 101);
const at = (k, v) => fill(N, (i) => (i === k ? v : i > k && i % 3 === 0 ? v : (i * 7) % 101));

check("sum", (a) => { let s = 0; for (let i = 0; i < a.length; i++) s += a[i] * 2; return s; },
  ints, at(100, 0.5), at(10, null), at(4000, undefined), at(7, true), at(3, "8"), ints);
check("loose", (a) => { let s = 0; for (let i = 0; i < a.length; i++) { const r = a[i] == 2; if (r === false) s++; } return s; },
  ints, at(1, 2.5), at(1, null), at(1, "2"), at(1, true), ints);

// The value is met above the loop; the loop itself is plain.
check("above", (a) => { const k = a[1] - 1; let s = 0; for (let i = 0; i < a.length; i++) s = (s + i * k) % 65521; return s; },
  ints, at(1, 1.25), at(1, null), at(1, "4"));

// Two loops in a row, and nested ones, long outside or inside.
check("two", (a) => {
  let s = 0, t = 1;
  for (let i = 0; i < a.length; i++) s += a[i] - 1;
  for (let i = 0; i < a.length; i++) t = (t * 3 + a[i]) % 8191;
  return s * 10000 + t;
}, ints, at(50, 1.5), at(50, false), at(4900, null));
check("nested", (a) => {
  let s = 0;
  for (let i = 0; i < 500; i++) { for (let j = 0; j < 10; j++) { if (j === 7 && i % 5 === 0) continue; s += a[i * 10 + j] / 2; } s -= i; }
  return s;
}, ints, at(33, 0.25), at(33, null), at(2000, true));
check("inside", (a) => {
  let s = 0;
  for (let i = 0; i < 4; i++) { let u = i; for (const v of a) { u = (u + v * 3) % 10007; if (u === 9999) break; } s += u; }
  return s;
}, ints, at(9, 2.5), at(9, undefined), at(4500, null));

// Objects of other shapes, a getter, an inherited property, a proxy.
class P { constructor(v) { this.v = v; } get w() { return this.v + 1; } step(k) { return this.v * k; } }
class Q extends P { constructor(v) { super(v); this.z = 1; } step(k) { return this.v - k; } }
let reads = 0;
const kinds = [
  (v) => new P(v), (v) => new Q(v), (v) => ({ get v() { reads++; return v; }, w: 2, step: (k) => k }),
  (v) => Object.create({ v, w: 3, step() { return this.v; } }),
  (v) => new Proxy({ v, w: 4, step: () => 5 }, { get(t, k) { reads++; return t[k]; } }),
];
const objects = (k) => fill(N, (i) => kinds[i > 600 ? k : 0](i % 50));
check("objects", (a) => { let s = 0; for (let i = 0; i < a.length; i++) { const o = a[i]; s = (s + o.v * 3 + o.w - o.step(2)) % 99991; } return s; },
  ...kinds.map((_, k) => objects(k)), objects(0));
out.push("reads " + reads);

// Closures over the loop's variables, and a throw from inside.
check("closures", (a) => {
  const fs = [];
  let s = 0;
  for (let i = 0; i < a.length; i++) { const v = a[i] * 2; if (i % 1000 === 3) fs.push(() => v + i); s += v; }
  return s + fs.reduce((x, f) => x + f(), 0);
}, ints, at(700, 0.125), at(700, null));
check("throws", (a) => {
  let s = 0;
  try {
    for (let i = 0; i < a.length; i++) { if (i === 3003) throw new RangeError("at " + s); s += a[i] - 0; }
  } catch (e) { return e.message; } finally { s = -1; }
  return s;
}, ints, at(1200, 0.5), at(1200, true));
check("fails", (a) => { let s = 0; for (let i = 0; i < a.length; i++) s += a[i].x; return s; },
  fill(N, (i) => ({ x: i & 7 })), fill(N, (i) => (i === 3000 ? null : { x: i & 7 })), fill(N, (i) => (i > 1000 ? { y: 1, x: 0.5 } : { x: 2 })));

// A long run whose arithmetic leaves the integers on its own.
check("grows", (n) => { let s = 1, t = 0; for (let i = 0; i < n; i++) { s = s * 3 + 1; if (s > 1e15) s = i; t += s % 1000; } return t; }, 20000, 21000);
check("while", (a) => { let s = 0, i = 0; while (i < a.length) { s += a[i++] % 7; if (i === 4000) s -= 0.5; } do { s -= a[--i] % 5; } while (i > 0); return s; },
  ints, at(20, 3.5), at(20, null));
function* gen(a) { for (let i = 0; i < a.length; i++) yield a[i] - 1; }
check("generator", (a) => { let s = 0; for (const v of gen(a)) s += v; return s; }, ints, at(77, 1.5), at(77, null));
console.log(out.join("\n"));
