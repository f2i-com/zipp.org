// Loops over arrays, Maps, Sets and their iterators, while things change.
const out = [];
const say = (...a) => out.push(a.join(" "));
function rep(name, f) {
  let r;
  for (let i = 0; i < 300; i++) r = f(i);
  say(name, typeof r === "string" ? r : JSON.stringify(r));
}
const arr = ["a", "b", "c", "d"];
const map = new Map([["x", 1], ["y", 2], ["z", 3]]);
const set = new Set([1, "two", 3.5, null]);

rep("entries", () => { let s = ""; for (const [i, v] of arr.entries()) s += i + v; return s; });
rep("keys", () => { let s = ""; for (const i of arr.keys()) s += i; return s; });
rep("values", () => { let s = ""; for (const v of arr.values()) s += v; return s; });
rep("map", () => { let s = ""; for (const [k, v] of map) s += k + v; return s; });
rep("map entries", () => { let s = ""; for (const [k, v] of map.entries()) s += k + v; return s; });
rep("map keys", () => { let s = ""; for (const k of map.keys()) s += k; return s; });
rep("map values", () => { let s = 0; for (const v of map.values()) s += v; return s; });
rep("set", () => { let s = ""; for (const v of set) s += String(v) + ","; return s; });
rep("set entries", () => { let s = ""; for (const [a, b] of set.entries()) s += String(a === b) + String(a); return s; });

// Every pair kept is its own array.
rep("kept pairs", () => { const k = []; for (const e of map) k.push(e); k[0][1] = "changed"; return [k, k[0] !== k[1]]; });
rep("kept array pairs", () => { const k = []; for (const e of arr.entries()) k.push(e); k[1].push("more"); return k; });
rep("one of three names", () => { let s = ""; for (const [a, b, c] of map) s += a + b + c; return s; });
rep("rest", () => { let s = ""; for (const [a, ...r] of map) { r.push(a); s += r.join(); } return s; });
rep("defaults", () => { let s = ""; for (const [a, b = s] of new Map([["p", undefined], ["q", 1]])) s += a + b; return s; });
rep("skipped name", () => { let s = ""; for (const [, b] of map) s += b; for (const [a] of map) s += a; for (const [] of map) s += "."; return s; });
rep("let names", () => { let s = ""; for (let [k, v] of map) { v += 1; k += v; s += k; } return s; });
rep("closures", () => { const f = []; for (const [k, v] of map) f.push(() => k + v); return f.map(g => g()); });
rep("nested", () => { let s = ""; for (const [a, b] of map) for (const [c, d] of map) s += a + d + c + b; return s; });
rep("nested in value", () => {
  let s = "";
  for (const [i, row] of [[1, 2], [3, 4]].entries()) for (const [j, x] of row.entries()) s += `${i}${j}${x};`;
  return s;
});
rep("swap", () => { let s = ""; for (let [a, b] of map) { [a, b] = [b, a]; s += a + b; } return s; });

// Changes during the loop.
rep("push during", () => { const a = [1, 2]; let s = ""; for (const [i, v] of a.entries()) { s += i + ":" + v + " "; if (a.length < 6) a.push(v * 10); } return s; });
rep("shrink during", () => { const a = [1, 2, 3, 4, 5]; let s = ""; for (const v of a.values()) { s += v; a.pop(); } return s; });
rep("map add during", () => { const m = new Map([[0, 0]]); let s = 0; for (const [k] of m) { s += k; if (k < 40) m.set(k + 1, k); } return s; });
rep("map delete during", () => {
  const m = new Map(); for (let i = 0; i < 60; i++) m.set(i, i);
  let s = ""; for (const [k, v] of m) { s += v + ","; m.delete(k); m.delete(k + 1); if (k % 7 === 0) m.set("n" + k, k); }
  return s + m.size;
});
rep("map delete others", () => {
  const m = new Map(); for (let i = 0; i < 100; i++) m.set(i, i);
  let n = 0; for (const [k] of m.entries()) { n += k; for (let j = 0; j < k; j++) m.delete(j); if (k === 50) for (let j = 60; j < 90; j++) m.delete(j); }
  return n;
});
rep("map clear during", () => { const m = new Map([[1, 1], [2, 2]]); let s = ""; for (const [k] of m) { s += k; if (k === 1) { m.clear(); m.set(5, 5); m.set(6, 6); } } return s; });
rep("set move to end", () => { const q = new Set([1, 2, 3]); let n = 0, s = ""; for (const v of q) { s += v; if (n++ < 5) { q.delete(v); q.add(v); } } return s; });
rep("holes", () => { const a = [1, , 3]; let s = ""; for (const [i, v] of a.entries()) s += i + String(v); for (const v of a) s += v; for (const i of a.keys()) s += i; return s; });
rep("inherited hole", () => {
  const a = [1, , 3]; Object.setPrototypeOf(a, Object.create(Array.prototype, { 1: { get() { return "got"; } } }));
  let s = ""; for (const [i, v] of a.entries()) s += i + String(v); return s;
});
rep("length property", () => { const a = [1, 2]; a.length = 4; let s = ""; for (const v of a.values()) s += v; return s; });
rep("arguments", () => (function () { let s = ""; for (const [i, v] of Array.prototype.entries.call(arguments)) s += i + v; return s; })("p", "q"));
rep("typed", () => { let s = ""; for (const [i, v] of new Uint8Array([7, 8]).entries()) s += i + ":" + v; return s; });
rep("array-like", () => { let s = ""; for (const [i, v] of Array.prototype.entries.call({ length: 2, 0: "p", 1: "q" })) s += i + v; return s; });

// Iterators used by hand and by a loop.
rep("resumed", () => {
  const it = map.entries(); let s = JSON.stringify(it.next());
  for (const [k, v] of it) { s += k + v; break; }
  for (const [k, v] of it) s += "|" + k + v;
  map.set("late", 9); const more = [...it].length; map.delete("late");
  return s + JSON.stringify(it.next()) + more;
});
rep("array resumed", () => {
  const a = [1, 2, 3], it = a.values(); let s = "";
  for (const v of it) { s += v; if (v === 2) break; }
  s += "|"; for (const v of it) s += v; a.push(4, 5); for (const v of it) s += "never" + v;
  return s + JSON.stringify(it.next());
});
rep("stepped inside", () => { const it = [1, 2, 3, 4, 5].entries(); let s = ""; for (const [i, v] of it) { it.next(); s += i + "" + v + " "; } return s; });
rep("own next", () => {
  const it = arr.values(); let n = 0; it.next = () => ({ done: n === 3, value: n++ });
  let s = ""; for (const v of it) s += v; return s;
});
rep("generator pairs", () => { function* g() { yield [1, 2]; yield new Map([[3, 3], [4, 4]]); yield "ab"; } let s = ""; for (const [a, b] of g()) s += a + "" + b + ";"; return s; });
rep("return value", () => { const f = () => { for (const [k, v] of map) if (v === 2) return k; }; return f(); });
rep("thrown out", () => { try { for (const [k, v] of map) if (v === 2) throw new Error(k); } catch (e) { return e.message; } });
rep("mixed sources", (i) => { const s = [arr.entries(), map, set.entries(), [[7, 8]]][i & 3]; let r = ""; for (const [a, b] of s) r += String(a) + b; return i < 296 ? 0 : r; });

// A `var` that is a global with a setter sees each value.
let seen = "";
Object.defineProperty(globalThis, "gk", { configurable: true, get() { return "g"; }, set(v) { seen += v; for (const [q] of map) if (q === "y") seen += q; } });
const loop = new Function("m", "let s = ''; for (var [gk, gv] of m) s += gk + gv; return s;");
const glob = (0, eval)("(m => { let s = ''; for ([gk, gv] of m) s += gk + gv; return s; })");
globalThis.gv = 0;
rep("setter", () => { seen = ""; return loop(map) + glob(map) + seen; });
delete globalThis.gk; delete globalThis.gv;

// A long loop, with allocation in it.
rep("long", (i) => {
  if (i % 100) return;
  const m = new Map(); for (let j = 0; j < 3000; j++) m.set("k" + j, { j });
  let t = 0; for (const [k, v] of m) { const w = [k, v]; t += w[1].j + w[0].length; } return t;
});
rep("long", () => 1);
const big = new Map(); for (let j = 0; j < 20000; j++) big.set("k" + j, [j]);
let total = 0; const kept = [];
for (let r = 0; r < 5; r++) for (const [k, v] of big) { total += v[0] + k.length; if (v[0] % 5000 === r) kept.push([k, v]); }
say("big", total, JSON.stringify(kept));

// Replaced built-ins get what they should.
function patched(name, f) { let r; for (let i = 0; i < 60; i++) r = f(); say(name, JSON.stringify(r)); }
{
  const taken = [], AI = Object.getPrototypeOf([].values()), next = AI.next;
  AI.next = function () { const r = next.call(this); taken.push(r.done); return r; };
  let s = "";
  for (const [k, v] of map) s += k + v;
  for (const [i, v] of arr.entries()) s += i + v;
  AI.next = next;
  say("patched next", s, taken.length);
}
{
  const orig = Array.prototype[Symbol.iterator], pairs = [];
  Array.prototype[Symbol.iterator] = function () { if (Array.isArray(this) && this.length === 2) pairs.push(this); return orig.call(this); };
  const f = () => { let s = ""; for (const [k, v] of map) s += k + v; return s; };
  patched("patched iterator", f);
  pairs[0][0] = "own";
  say("pairs kept", pairs.length, new Set(pairs).size, JSON.stringify(pairs.slice(0, 4)));
  Array.prototype[Symbol.iterator] = orig;
  patched("restored iterator", f);
}
{
  const MI = Object.getPrototypeOf(new Map().entries()), next = MI.next;
  let n = 0; MI.next = function () { n++; return next.call(this); };
  let s = ""; for (const [k, v] of map) s += k + v; for (const k of map.keys()) s += k;
  MI.next = next; say("patched map next", s, n);
}
console.log(out.join("\n"));
