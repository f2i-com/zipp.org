const out = [];
const log = (...a) => out.push(a.join(" "));
const show = (p, name) => p.then(v => log(name, "ok", typeof v === "object" && v ? JSON.stringify(v) : String(v)), e => log(name, "err", e && e.name ? e.name : String(e)));
const HOT = 1200;

// The first run ends at the first await, or never makes one.
async function none() {}
async function value(x) { return x + 1; }
async function throwsFirst(x) { if (x >= 0) throw new TypeError("no " + x); return x; }
async function late(x) { const a = x * 2; await null; return a + x; }
async function twice(x) { let s = await x; s += await late(x); return s; }
async function loops(n) { let s = 0; for (let i = 0; i < n; i++) s += i % 3 ? i : await i; return s; }

// `arguments` stays joined to the parameters before and after an await.
async function mapped(a, b) {
  arguments[0] = a + 10; b = 7;
  const r = [a, arguments[0], arguments[1], arguments.length];
  await null;
  a += 1; arguments[1] = 9;
  r.push(a, arguments[0], b, arguments[1]);
  await null;
  arguments[0] = "z";
  r.push(a, b);
  return r;
}
async function mappedNoAwait(a) { arguments[0]++; a *= 2; return [a, arguments[0], arguments.length]; }
async function mappedThrows(a) { arguments[0] = 5; if (a === 5) throw new RangeError("five"); }
async function strictArgs(a) { "use strict"; arguments[0] = 1; a += 2; await null; return [a, arguments[0]]; }
async function rest(a, ...more) { more.push(a); await null; return more; }
async function restNoAwait(...m) { return m.length; }
async function defaults(a, b = a + 1, { c = b * 2 } = {}) { return [a, b, c]; }
async function badDefault(a, b = null.x) { return a; }
let escaped;
async function escapes(a, b) { escaped = arguments; a = "changed"; await null; b = "later"; return escaped[0] + escaped[1]; }

// `this`.
async function sloppyThis() { return this === globalThis; }
async function strictThis() { "use strict"; return this === undefined; }
async function primThis() { return typeof this; }
const holder = { v: 5, async m(x) { return this.v + x; }, arrow() { return (async () => this.v)(); }, async nested() { const f = async () => { await null; return this.v; }; return f(); } };

class Base { constructor(v) { this.v = v; } async get(x) { return this.v + x; } async slow(x) { await null; return this.v * x; } *items(n) { for (let i = 0; i < n; i++) yield i + this.v; } async *stream(n) { for (let i = 0; i < n; i++) yield i + this.v; } static async make(v) { return new this(v); } static *ids(n) { for (let i = 0; i < n; i++) yield i; } }
class Child extends Base { async slow(x) { return "c" + await super.slow(x); } }
class Priv { #n = 3; async #add(x) { return this.#n + x; } *#gen(n) { while (n--) yield n + this.#n; } async sum(n) { let s = 0; for (let i = 0; i < n; i++) s += await this.#add(i); return s; } list(n) { let s = 0; for (let i = 0; i < n; i++) for (const v of this.#gen(2)) s += v; return s; } static async #st(x) { return x; } static async run(n) { let s = 0; for (let i = 0; i < n; i++) s += await Priv.#st(i); return s; } wrong(o) { return o.#add(1); } }

async function hot(o, n) { let s = 0; for (let i = 0; i < n; i++) s += await o.get(i & 7); return s; }
function hotSync(o, n) { let q; for (let i = 0; i < n; i++) q = o.get(i & 7); return q; }
function hotGen(o, n) { let s = 0; for (let i = 0; i < n; i++) for (const v of o.items(3)) s += v; return s; }
async function hotStream(o, n) { let s = 0; for (let i = 0; i < n; i++) for await (const v of o.stream(2)) s += v; return s; }
async function hotStatic(c, n) { let s = 0; for (let i = 0; i < n; i++) s += (await c.make(i)).v; return s; }

const deep = async (n) => n === 0 ? 0 : 1 + await deep(n - 1);
async function deepPlain(n) { return n === 0 ? "bottom" : deepPlain(n - 1); }
async function forever(n) { return forever(n + 1); }

(async () => {
  show(none(), "none"); show(value(1), "value"); show(throwsFirst(1), "throwsFirst"); show(throwsFirst(-1), "throwsFirst2");
  show(late(4), "late"); show(twice(5), "twice"); show(loops(20), "loops");
  log("sync end");
  await null; log("tick 1"); await null; log("tick 2"); await null; log("tick 3"); await null; log("tick 4"); await null; log("tick 5"); await null; await null; await null; await null; await null; await null;
  for (let i = 0; i < 12; i++) await null;

  for (const [n, f] of Object.entries({ mapped: () => mapped(1, 2, 3), mappedShort: () => mapped(1), mappedNoAwait: () => mappedNoAwait(4), mappedThrows: () => mappedThrows(1), strictArgs: () => strictArgs(4), rest: () => rest(1, 2, 3), restNone: () => rest(), restNoAwait: () => restNoAwait(1, 2, 3, 4, 5, 6, 7, 8, 9, 10), defaults: () => defaults(1), badDefault: () => badDefault(1), okDefault: () => badDefault(1, 2), sloppyThis, strictThis, primThis: () => primThis.call(3), m: () => holder.m(2), arrow: () => holder.arrow(), nested: () => holder.nested() })) {
    for (let i = 0; i < 40; i++) f().catch(() => {});
    await show(f(), n);
  }
  await escapes("a", "b"); log("escaped", escaped[0], escaped[1], escaped.length);

  // A promise, a thenable or a throwing `then` as the result, with no await.
  const p = Promise.resolve(3);
  await show((async () => p)(), "adopts");
  await show((async () => ({ then(r) { r("t"); } }))(), "thenable");
  await show((async () => ({ get then() { throw new SyntaxError("then"); } }))(), "badThen");
  await show((async () => Promise.reject(9))(), "rejects");
  log("distinct", (async () => p)() !== p, value(1) !== value(1), none() instanceof Promise);

  // Methods called often enough to be compiled and remembered.
  const b = new Base(10), c = new Child(20), o = { get: async (x) => x * 3 }, plain = { get: (x) => x };
  log("class", await hot(b, HOT), await hot(c, HOT), await hot(o, HOT), await hot(plain, HOT), await hot(b, HOT));
  await hotSync(b, HOT); log("sync", await hotSync(b, HOT), await hotSync(o, HOT));
  b.get = async (x) => 1; log("own method", await hot(b, HOT)); delete b.get; log("deleted", await hot(b, HOT));
  Base.prototype.get = async function (x) { return this.v - x; }; log("replaced", await hot(b, HOT), await hot(c, HOT));
  Base.prototype.get = function (x) { return 2; }; log("now plain", await hot(b, HOT));
  o.get = async (x) => x * 5; log("own replaced", await hot(o, HOT));
  Object.defineProperty(o, "get", { get() { return async (x) => 4; }, configurable: true }); log("own getter", await hot(o, HOT));
  Child.prototype.get = async (x) => 6; log("child shadow", await hot(c, HOT));
  log("generators", hotGen(b, HOT), hotGen(c, HOT)); Base.prototype.items = function (n) { return [1, 2]; }; log("items replaced", hotGen(b, 10));
  log("streams", await hotStream(b, 300), await hotStream(c, 300));
  log("static", await hotStatic(Base, HOT), await hotStatic(Child, HOT), (await Child.make(1)) instanceof Child);
  Base.make = async (v) => ({ v: 1 }); log("static replaced", await hotStatic(Base, HOT), await hotStatic(Child, HOT));
  const pv = new Priv(); log("private", await pv.sum(HOT), pv.list(HOT), await Priv.run(HOT));
  try { pv.wrong({}); } catch (e) { log("brand", e.name); }

  // Thrown by the first run, caught by the caller's own try.
  let caught = 0;
  for (let i = 0; i < HOT; i++) { try { await throwsFirst(i); } catch (e) { caught += e.message.length; } }
  log("caught", caught);

  // Recursion: each level its own activation, or none.
  log("deep", await deep(1500), await deepPlain(300));
  try { await forever(0); } catch (e) { log("forever", e.name); }
  log("after", await value(41));

  // Order of an inner call's first run against its caller's.
  const seq = [];
  const inner = async (n) => { seq.push("i" + n); await null; seq.push("j" + n); return n; };
  const outer = async () => { seq.push("a"); const x = inner(1); seq.push("b"); const y = inner(2); seq.push("c"); await y; seq.push("d"); await x; seq.push("e"); };
  const z = outer(); seq.push("f"); await z; log(seq.join(""));

  // Many alive at once, kept over collections.
  const kept = []; for (let i = 0; i < 3000; i++) kept.push(late(i), rest(i, { i }), value(i));
  const got = await Promise.all(kept); let sum = 0; for (let i = 0; i < got.length; i += 3) sum += got[i] + got[i + 1][0].i + got[i + 1][1] + got[i + 2];
  log("kept", sum);
  console.log(out.join("\n"));
})();
