// Copies of objects whose properties are not all default data: the copy's
// properties are writable, enumerable and configurable whatever the source's.
const show = (o) => {
  const d = Object.getOwnPropertyDescriptors(o);
  return Reflect.ownKeys(d).map((k) => {
    const x = d[k];
    const f = (x.writable ? "w" : "-") + (x.enumerable ? "e" : "-") + (x.configurable ? "c" : "-");
    return String(k) + ":" + f + "=" + ("value" in x ? String(x.value) : "accessor");
  }).join(" ") + " " + Object.isExtensible(o);
};
const sym = Symbol("s");
class P { #hidden = 1; pub = 2; constructor() { this.late = 3; } get got() { return this.#hidden; } m() {} }
const hiddenOne = () => Object.defineProperty({ a: 1, b: 2, c: 3 }, "b", { enumerable: false });
const allHidden = () => Object.defineProperties({}, { a: { value: 1 }, b: { value: 2 } });
const readOnly = () => Object.defineProperty({ a: 1, b: 2 }, "a", { writable: false });
const many = () => { const o = {}; for (let i = 0; i < 40; i++) o["k" + i] = i; return o; };
const sources = {
  plain: () => ({ a: 1, b: "two", c: null }),
  empty: () => ({}),
  frozen: () => Object.freeze({ a: 1, b: "two", c: null }),
  frozenEmpty: () => Object.freeze({}),
  sealed: () => Object.seal({ a: 1, b: 2 }),
  shut: () => Object.preventExtensions({ a: 1, b: 2 }),
  readOnly, hiddenOne, allHidden,
  frozenHidden: () => Object.freeze(hiddenOne()),
  getter: () => ({ a: 1, get b() { return this.a + 1; }, c: 3 }),
  frozenGetter: () => Object.freeze({ a: 1, get b() { return this.a + 1; } }),
  setterOnly: () => ({ a: 1, set b(v) {}, c: 3 }),
  symbols: () => Object.freeze({ a: 1, [sym]: 2, b: 3 }),
  hiddenSymbol: () => Object.defineProperty({ a: 1 }, sym, { value: 2 }),
  indexKeys: () => Object.freeze({ b: 1, 2: "x", 1: "y", a: 2 }),
  ownProto: () => Object.freeze(JSON.parse('{"a":1,"__proto__":{"p":1},"b":2}')),
  plainOwnProto: () => JSON.parse('{"a":1,"__proto__":{"p":1},"b":2}'),
  instance: () => new P(),
  frozenInstance: () => Object.freeze(new P()),
  nullProto: () => Object.freeze(Object.assign(Object.create(null), { a: 1, b: 2 })),
  inherited: () => Object.freeze(Object.create({ up: 1 }, { a: { value: 1, enumerable: true } })),
  many, frozenMany: () => Object.freeze(many()),
  array: () => Object.freeze([1, 2]),
  text: () => "hé",
  fn: () => Object.freeze(Object.assign(function f() {}, { a: 1 })),
  proxy: () => new Proxy(Object.freeze({ a: 1, b: 2 }), {}),
  deleted: () => { const o = { a: 1, b: 2, c: 3 }; delete o.b; return Object.freeze(o); },
};
for (let round = 0; round < 3; round++) {
  for (const name in sources) {
    const lines = [];
    const s = sources[name]();
    lines.push(show({ ...s }));
    lines.push(show({ z: 0, ...s, b: 9 }));
    lines.push(show({ b: 0, y: 1, ...s }));
    lines.push(show({ ...s, ...s }));
    lines.push(show(Object.assign({}, s)));
    lines.push(show(Object.assign({ b: 0, y: 1 }, s)));
    lines.push(show(Object.assign(Object.create(null), s)));
    lines.push(show(Object.assign(Object.create({ a: 5 }), s)));
    const { a, ...rest } = s;
    lines.push(show(rest));
    const { ["b"]: b, q, ...more } = s;
    lines.push(show(more));
    if (round === 2) console.log(name + "\n  " + lines.join("\n  "));
  }
}

// The copy is an object of its own, and can change.
const base = Object.freeze({ a: 1, b: 2 });
let total = 0;
for (let i = 0; i < 3000; i++) {
  const c = { ...base };
  c.a = i; c.d = 1; delete c.b;
  total += c.a + c.d + (c.b === undefined) + Object.keys(c).length;
}
console.log(total, show(base));

// Assign onto a target that will not take a property: a TypeError, with the
// earlier ones written.
const tries = (f) => { try { return show(f()); } catch (e) { return e.constructor.name; } };
let t = Object.defineProperty({ a: 0, b: 0 }, "b", { writable: false });
console.log(tries(() => Object.assign(t, base)), show(t));
console.log(tries(() => Object.assign(Object.freeze({ a: 0 }), base)));
console.log(tries(() => Object.assign(Object.preventExtensions({ a: 0 }), base)));
const log = [];
t = { set a(v) { log.push("a" + v); }, b: 5 };
Object.assign(t, base);
console.log(log.join(), show(t));

// Inherited setters and read-only properties intercept an assign, never a spread.
const up = { set a(v) { log.push("up" + v); } };
t = Object.assign(Object.create(up), base);
console.log(log.join(), show(t));
console.log(tries(() => Object.assign(Object.create(Object.freeze({ b: 1 })), base)));

const assign = (s) => Object.assign({}, s), spread = (s) => ({ ...s });
for (let i = 0; i < 300; i++) { assign(base); spread(base); assign({ a: 1 }); }
Object.defineProperty(Object.prototype, "a", { set(v) { log.push("op" + v); }, configurable: true });
console.log(show(assign(base)), show(spread(base)), show(assign({ a: 7 })), show(assign({ b: 7 })), log.join());
delete Object.prototype.a;
console.log(show(assign(base)), log.length);
Object.defineProperty(Object.prototype, "b", { value: 1, writable: false, configurable: true });
console.log(tries(() => assign(base)), show(spread(base)));
delete Object.prototype.b;
console.log(show(assign(base)));

// A getter that changes the object while it is copied.
const live = () => ({ get a() { delete this.b; Object.defineProperty(this, "c", { enumerable: false }); this.e = 1; return 1; }, b: 2, c: 3, d: 4 });
console.log(show({ ...live() }), "|", show(Object.assign({}, live())), "|", (({ z, ...r }) => show(r))(live()));

// What a proxy sees.
const seen = [];
const spy = new Proxy(base, new Proxy({}, { get(_, k) { return (...a) => (seen.push(k + ":" + String(a[1] ?? "")), Reflect[k](...a)); } }));
({ ...spy }); Object.assign({}, spy); (({ a, ...r }) => r)(spy);
console.log(seen.join(" "));
