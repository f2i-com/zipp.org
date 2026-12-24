// Objects and arrays that never leave the function that makes them are kept
// as values, and made only where compiled code gives up while one is live.
const out = [];
const log = (name, v) => out.push(name + ": " + (typeof v === "string" ? v : JSON.stringify(v)));
class V {
  constructor(x, y) { this.x = x; this.y = y; }
  add(o) { return new V(this.x + o.x, this.y + o.y); }
  scale(k) { return new V(this.x * k, this.y * k); }
  len2() { return this.x * this.x + this.y * this.y; }
  get sum() { return this.x + this.y; }
}
class W extends V {
  constructor(x, y, z) { super(x, y); this.z = z; }
  all() { return this.x + this.y + this.z; }
}
function P(a, b) { this.a = a; this.b = b; }
P.prototype.tot = function () { return this.a + this.b; };
const pair = (a, b) => [a, b];
const rec = (a, b) => ({ a, b });
// What a cold path sees of an object made for it. The class keeps the path
// out of compiled code.
function look(...all) {
  return all.map(o => {
    const p = Object.getPrototypeOf(o);
    const kind = Array.isArray(o) ? "array" : p === Object.prototype ? "plain" : p.constructor.name;
    return kind + JSON.stringify(o) + Object.keys(o).join() + Object.isExtensible(o);
  }).join(" ");
}
const RARE = 9000;
function run(name, f, n = RARE + 5) {
  let last;
  for (let i = 0; i < n; i++) {
    const r = f(i);
    if (i === RARE || i === RARE + 1 || i === n - 1) log(name + i, r);
    last = r;
  }
  return last;
}

// Read, written and tested; a cold path that looks at the object itself.
run("literal", i => {
  const o = { a: i, b: 2.5, c: "s" };
  if (i === RARE) { class Q {} return look(o) + typeof Q; }
  return o.a + o.b + o.c;
});
run("written", i => {
  const o = { a: i, b: 2, c: null };
  o.b += i; o.a = o.b + 1; o.c = "t" + (i & 3);
  if (i === RARE) { class Q {} o.a++; return look(o) + typeof Q; }
  o.b = o.a / 2;
  return o.a + "," + o.b + "," + o.c;
});
run("instance", i => {
  const p = new V(i, 1).add(new V(2, 3)).scale(2);
  if (i === RARE) { class Q {} return look(p) + (p instanceof V) + p.sum + typeof Q; }
  return p.len2() + p.sum;
});
run("derived", i => {
  const p = new W(i, 1, 2);
  if (i === RARE) { class Q {} return look(p) + (p instanceof W) + (p instanceof V) + p.all() + typeof Q; }
  return p.all() + p.len2();
});
run("function", i => {
  const p = new P(i, 1);
  if (i === RARE) { class Q {} return look(p) + (p instanceof P) + p.tot() + typeof Q; }
  return p.tot() + p.a;
});
run("array", i => {
  const a = [i, i + 0.5, "z"];
  a[1] = a[0] + a.length;
  if (i === RARE) { class Q {} a.push(1); return look(a) + a.length + typeof Q; }
  return a[0] + a[1] + a[2];
});
run("destructured", i => {
  const [x, y, ] = pair(i, i * 2);
  const { a, b } = rec(x, y);
  let [p, q] = [a, b];
  [p, q] = [q, p];
  if (i === RARE) { class Q {} return [x, y, a, b, p, q].join() + typeof Q; }
  return p - q + x + y + a + b;
});
run("nested", i => {
  const t = { at: { x: i, y: [i, { deep: i + 1 }] }, n: 1 };
  t.at.x += 1;
  if (i === RARE) {
    class Q {}
    const same = t.at === t.at && t.at.y === t.at.y;
    t.at.y[1].deep = "changed";
    return look(t, t.at, t.at.y) + same + JSON.stringify(t) + typeof Q;
  }
  return t.at.x + t.at.y[0] + t.at.y[1].deep + t.n;
});
// One object under two names stays one object.
run("aliases", i => {
  const o = { n: i }, holder = { o, p: o };
  if (i === RARE) {
    class Q {}
    holder.o.n = "one";
    return String(holder.p === o) + o.n + holder.p.n + typeof Q;
  }
  return holder.o.n + holder.p.n + o.n;
});
// One of several, by path and by turn.
run("either", i => {
  const o = i & 1 ? { a: i, b: 2 } : { a: 3, b: i };
  o.b++;
  if (i === RARE || i === RARE + 1) { class Q {} return look(o) + typeof Q; }
  return o.a * o.b;
});
run("mixed values", i => {
  const o = i % 3 ? { v: i } : { v: i % 2 ? "s" : undefined };
  if (i === RARE) { class Q {} return look(o) + typeof Q; }
  return typeof o.v + (o.v === undefined);
});
function turns(n, stop) {
  let acc = { n: 0, sum: 0.5, tag: "" }, prev = null, seen = 0;
  for (let i = 0; i < n; i++) {
    if (i === stop) { class Q {} return look(acc) + seen + typeof Q; }
    acc = { n: acc.n + 1, sum: acc.sum + i, tag: i & 1 ? "odd" : acc.tag };
    if (acc) seen++;
  }
  return acc.n + "," + acc.sum + acc.tag + seen + prev;
}
for (let k = 0; k < 400; k++) turns(60, -1);
log("turns", [turns(60, -1), turns(60, 41), turns(60, 0), turns(0, 0), turns(61, 60)]);
function counts(n, stop) {
  const c = { hits: 0, total: 0, last: undefined };
  for (let i = 0; i < n; i++) {
    if (i % 3 === 0) c.hits++; else c.last = i;
    c.total += i;
    if (i === stop) { class Q {} c.hits = -c.hits; return look(c) + typeof Q; }
  }
  return c.hits + "," + c.total + "," + c.last;
}
for (let k = 0; k < 400; k++) counts(60, -1);
log("counts", [counts(60, -1), counts(60, 30), counts(1, -1), counts(0, 0)]);
// Two live at once, and the older kept.
function kept(n) {
  let a = { v: 0 }, b = { v: 1 };
  for (let i = 0; i < n; i++) { const t = a; a = b; b = { v: t.v + a.v }; }
  return a.v + b.v;
}
for (let k = 0; k < 3000; k++) kept(20);
log("kept", [kept(20), kept(1), kept(0)]);
// A value that stops being what it was, with the object live.
function typed(x, k) {
  const o = { x, y: 1 };
  const s = x + k;
  o.y = s;
  return [o.x, o.y, s].join("/");
}
function typedSum(x, k) {
  const o = { x, y: 1 };
  o.y += o.x * 2;
  const w = o.y + k;
  return w + o.y;
}
for (let k = 0; k < RARE; k++) { typed(k, 1); typedSum(k, 1); }
log("typed", [typed("a", 1), typed(1.5, 1), typed(2147483647, 1), typed({}, 1), typed(1n, 2n), typedSum(0.5, 1), typedSum("3", 1), typedSum(2147483647, 5), typedSum(undefined, 1), typedSum(-0, "q")]);
// Thrown past, and still there where it is caught.
function guarded(i, bad) {
  const o = { i, step: 0 };
  try {
    o.step = 1;
    if (i === bad) null.x;
    o.step = 2;
  } catch (e) {
    return look(o) + e.constructor.name;
  }
  return o.step + o.i;
}
for (let k = 0; k < RARE; k++) guarded(k, -1);
log("guarded", [guarded(1, -1), guarded(5, 5)]);
// What the object's own names hide and what they do not.
run("inherited", i => {
  const o = { toString: 1, a: i };
  if (i === RARE) { class Q {} return Object.prototype.toString.call(o) + o.toString + typeof Q; }
  return o.toString + o.a + (o.missing === undefined ? 1 : 0);
});
run("tests", i => {
  const o = { i }, a = [i];
  return (o ? 1 : 0) + (!a ? 1 : 0) + (o == null ? 1 : 0) + (a != null ? 1 : 0) + (Array.isArray(a) ? 1 : 0) + (Array.isArray(o) ? 1 : 0) + a.length;
});
// Defaults and option objects through a call that is built in line.
const area = ({ w, h = 2, unit = "px" }) => w * h + unit;
run("options", i => area({ w: i, h: i & 1 ? 3 : undefined }) + area({ w: 1, h: 1, unit: "em" }));
// Those that do leave: stored, returned, captured, thrown, passed on.
const sink = [];
run("stored", i => { const o = { i }; if ((i & 1023) === 5) sink.push(o); return o.i; });
run("captured", i => { const o = { i }; const f = () => ++o.i; return f() + f() + o.i; });
run("thrown", i => { try { throw { i }; } catch (e) { return e.i; } });
log("sink", sink.map(o => o.i));
// A class changed under compiled code.
function changed(i) { const p = new V(i, 1).add(new V(1, 1)); return p.len2() + p.x; }
for (let k = 0; k < RARE; k++) changed(k);
log("before", changed(3));
V.prototype.len2 = function () { return "patched" + this.x; };
log("after", changed(3));
V.prototype.add = function (o) { return { x: o.x, len2() { return "other"; } }; };
log("again", changed(3));
// Array iteration changed under compiled code.
function split(i) { const [x, y] = pair(i, 1); return x + y; }
for (let k = 0; k < RARE; k++) split(k);
log("split", split(4));
const iter = Array.prototype[Symbol.iterator];
Array.prototype[Symbol.iterator] = function* () { yield "p"; yield "q"; };
const patched = split(4);
Array.prototype[Symbol.iterator] = iter;
log("patched", patched);
log("restored", split(4));
console.log(out.join("\n"));
