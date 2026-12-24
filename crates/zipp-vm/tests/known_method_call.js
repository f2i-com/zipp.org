// A method that is built into its caller only up to its first loop, call or
// store, on receivers of several classes: past that point the function the
// receivers share is called. It must be the function they have now.
const NEXT = Symbol("next");
let out = [];
class Attr { constructor(name, value, next) { this.type = 2; this.name = name; this.value = value; this[NEXT] = next; } }
const END = { type: -1 };
class El {
  constructor(tag, first) { this.tag = tag; this.type = 1; this[NEXT] = first; }
  find(name) { let n = this[NEXT]; while (n.type === 2) { if (n.name === name) return n; n = n[NEXT]; } return null; }
  get(name) { if (name === "class") return this.tag; const a = this.find(name); return a && a.value; }
  has(name) { return !!this.find(name); }
  mark(name) { if (name !== "id") return 0; this.seen = (this.seen | 0) + 1; return this.seen; }
  fail(name) { if (name !== "x") return 1; throw new Error("no " + name + " in " + this.tag); }
}
class A extends El {} class B extends El {} class C extends El {} class D extends El {}
class Other extends El { find(name) { return name === "id" ? new Attr("id", "other", END) : null; } }
const kinds = [A, B, C, D];
const list = [];
for (let i = 0; i < 64; i++) {
  let first = END;
  if (i % 3 === 0) first = new Attr("id", "v" + i, first);
  if (i % 4 === 1) first = new Attr("href", "h" + i, first);
  if (i % 5 === 2) first = new Attr("class", "c" + i, first);
  list.push(new kinds[i & 3]("t" + (i & 3), first));
}
function pass(els, name) {
  let s = 0, t = "";
  for (let i = 0; i < els.length; i++) {
    const e = els[i];
    const v = e.get(name);
    if (v) { s += v.length; t = v; }
    if (e.has(name)) s += 100;
    s += e.mark(name);
  }
  return s + ":" + t;
}
let last = "";
for (let k = 0; k < 400; k++) last = pass(list, "id") + "|" + pass(list, "href") + "|" + pass(list, "class");
out.push(last);
// A class of its own `find`, and one receiver with its own property.
list.push(new Other("o", END));
const own = new A("own", END); own.find = () => new Attr("id", "mine", END); list.push(own);
for (let k = 0; k < 300; k++) last = pass(list, "id") + "|" + pass(list, "class");
out.push(last);
// The shared method is replaced while everything above is compiled.
const was = El.prototype.find;
El.prototype.find = function (name) { return name === "href" ? new Attr("href", "replaced", END) : null; };
for (let k = 0; k < 50; k++) last = pass(list, "id") + "|" + pass(list, "href");
out.push(last);
El.prototype.find = was;
B.prototype.get = function () { return "B"; };
for (let k = 0; k < 300; k++) last = pass(list, "id") + "|" + pass(list, "href");
out.push(last);
delete B.prototype.get;
for (let k = 0; k < 300; k++) last = pass(list, "id") + "|" + pass(list, "href");
out.push(last);
// What it throws arrives where the call was.
function tries(els, name) {
  let n = 0, m = "";
  for (let i = 0; i < els.length; i++) { try { n += els[i].fail(name); } catch (e) { m = e.message; n += 1000; } }
  return n + " " + m;
}
for (let k = 0; k < 400; k++) last = tries(list, k % 50 === 49 ? "x" : "y");
out.push(last, tries(list, "y"), tries(list, "x"));
// Argument counts other than the parameters', and results of every kind.
class P { calc(a, b, c) { if (a < 0) return -1; let s = 0; for (let i = 0; i < a; i++) s += (b | 0) + (c === undefined ? 0.5 : c); return s; } }
class Q extends P {} class R extends P {}
const ps = [new P, new Q, new R];
function calls(n) {
  let s = 0;
  for (let i = 0; i < n; i++) { const p = ps[i % 3]; s += p.calc(i & 7, 2, 3) + p.calc(3, 1) + p.calc(2) + p.calc(-1, 0, 0) + p.calc(1, 2, 3, 4); }
  return s;
}
for (let k = 0; k < 60; k++) last = calls(300);
out.push(last);
console.log(out.join("\n"));
