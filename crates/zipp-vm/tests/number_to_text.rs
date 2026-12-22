//! A Number becomes text without a string made just to be copied: `${n}` hands
//! the Int itself to the join (`Vm::to_concat_piece`), and `n.toString()`,
//! `n.valueOf()` and the other Number methods are called directly from
//! compiled code while they are the intrinsics.
//!
//! The first program spells doubles of every kind in each way there is and
//! holds the ways to one another and to a hash of Node 24's text. The second
//! has what a program can see: replaced, deleted and accessor methods,
//! receivers that are Number objects, the order and the errors of the
//! conversions in one template, `-0`, a strict and a sloppy `this`. Its
//! expected lines are Node's.

const SPELL: &str = r##"
const dv = new DataView(new ArrayBuffer(8));
let s0 = 0x12345678, s1 = 0x9abcdef1;
const r32 = () => { let t = s0; const u = s1; s0 = u; t ^= t << 23; t ^= t >>> 17; t ^= u ^ (u >>> 26); s1 = t; return (t + u) >>> 0; };
const bits = (hi, lo) => { dv.setUint32(0, hi >>> 0); dv.setUint32(4, lo >>> 0); return dv.getFloat64(0); };
const next = (v, d) => { dv.setFloat64(0, v); const b = dv.getBigInt64(0) + BigInt(d); dv.setBigInt64(0, b); return dv.getFloat64(0); };
const cats = {
  random_bits: [5000, () => bits(r32(), r32())],
  int32: [3000, () => (r32() | 0)],
  small_int: [1000, (i) => i - 500],
  int_as_double: [2000, () => Math.fround(r32() | 0) * 4],
  big_int: [2000, () => (r32() * 2097152 + (r32() & 2097151)) * (r32() & 1 ? 1 : -1)],
  above_2_53: [1000, () => r32() * 2 ** (21 + (r32() % 60))],
  subnormal: [1600, () => bits(r32() & 0x800fffff, r32())],
  exponent_edge: [2000, (i) => next(2 ** (((i * 37) % 2098) - 1074), (r32() % 5) - 2)],
  power_of_ten: [2000, (i) => next(Number("1e" + (((i * 7) % 633) - 324)), (r32() % 5) - 2)],
  half_way: [2000, () => ((r32() >>> 8) + 0.5) / 2 ** (r32() % 30)],
  decimals2: [2400, () => ((r32() | 0) >> 4) / 100],
  decimals3: [1200, () => (r32() >>> 8) / 1000],
  float32: [1200, () => { dv.setUint32(0, r32()); return dv.getFloat32(0); }],
  special: [2000, (i) => [0, -0, NaN, Infinity, -Infinity, 1e21, 999999999999999900000, 1e-6, 1e-7, 1.5e-7, 5e-324, 1.7976931348623157e308, 2 ** 53, 2 ** 53 + 2, -(2 ** 31), 2 ** 31, 2 ** 32, 0.1, 0.30000000000000004, 123456789012345680000][i % 20]],
};
let total = 0;
for (const [name, [n, make]] of Object.entries(cats)) {
  let h = 0x811c9dc5, bad = 0, len = 0;
  for (let i = 0; i < n; i++) {
    const v = make(i), s = String(v);
    for (let j = 0; j < s.length; j++) h = Math.imul(h ^ s.charCodeAt(j), 0x01000193);
    h = Math.imul(h ^ 44, 0x01000193);
    len += s.length;
    const t = `${v}`, u = `<${v}|${i}>`, w = v.toString(), x = v.toString(10), y = "" + v, z = [v].join();
    if (t !== s || u !== "<" + s + "|" + String(i) + ">" || w !== s || x !== s || y !== s || z !== s || !Object.is(v.valueOf(), v)) bad++;
    if (!Object.is(Number(s), v === 0 ? 0 : v)) bad++;
  }
  total += n;
  console.log(name, n, (h >>> 0).toString(16), len, bad);
}
console.log(total);
"##;

const SPELL_WANT: &str = r##"random_bits 5000 6843df2c 112021 0
int32 3000 78c1c581 29958 0
small_int 1000 8f0333d4 3282 0
int_as_double 2000 7ac4f0ea 20743 0
big_int 2000 a1e42983 32793 0
above_2_53 1000 130eca14 20493 0
subnormal 1600 f0d9d5eb 35604 0
exponent_edge 2000 2f53df04 43286 0
power_of_ten 2000 30f2193f 37307 0
half_way 2000 a9773b9b 32082 0
decimals2 2400 1720c8fd 22879 0
decimals3 1200 23a4dfb 9899 0
float32 1200 f2c86183 23908 0
special 2000 64c09ae5 20100 0
28400"##;

const VISIBLE: &str = r##"
var out = [];
function log(label) { out.push(label + ": " + Array.prototype.slice.call(arguments, 1).join(" ")); }
function heat(f) { var r; for (var i = 0; i < 300; i++) r = f(i); return r; }
function attempt(f) { try { return String(f()); } catch (e) { return "threw " + e.constructor.name; } }
const mixed = [0, -0, 7, 42, 100, -5, 1.5, 1e21, 1e-7, NaN, Infinity, 2147483647, -2147483648, 4294967296, "s", "", true, null, undefined, 12n, [1, 2], { toString() { return "obj"; }, valueOf() { return 9; } }];
const spell = (v) => `${v}`, wrap = (a, b) => `<${a}|${b}>`, three = (a, b, c) => `${a}${b}${c}`;
log("each", mixed.map((v) => heat(() => spell(v))).join(" "));
log("pairs", mixed.map((v, i) => heat(() => wrap(v, mixed[(i * 7 + 3) % mixed.length]))).join(" "));
log("alone", mixed.map((v) => typeof heat(() => spell(v))).filter((t) => t !== "string").length);
log("digits only", three(1, 2, 3), three(1.5, 2, "x"), typeof three(1, 2, 3), three(0, 0, 0).length, `${5}` === "5", `${5}` + 1, `${1}${2}` * 2);
log("symbol", attempt(() => spell(Symbol("s"))), attempt(() => wrap(1, Symbol("s"))));
{
  const order = [];
  const o = (n) => ({ toString() { order.push(n); return n; }, valueOf() { order.push("v"); return 1; } });
  heat((i) => { order.length = 0; return `${o("a")}${i}${o("b")}${(order.push("e"), 3)}`; });
  log("order", order.join(""));
  log("primitive", heat(() => `${{ [Symbol.toPrimitive](h) { return h === "string" ? 8 : "no"; } }}!`));
  log("throws", attempt(() => `${1}${{ toString() { throw new RangeError("x"); } }}`), attempt(() => `${{ toString() { return {}; }, valueOf() { return {}; } }}`));
}
{
  let s = "";
  for (let i = 0; i < 300; i++) s = `${s}${i % 10}`;
  log("grown", s.length, s.slice(0, 12), s.slice(-3));
  const o = {}; let hits = 0;
  for (let i = 0; i < 300; i++) { const k = `k${i % 7}`; if (k in o) hits++; o[k] = i; const j = `${i % 7}`; o[j] = i; }
  log("keys", hits, Object.keys(o).join());
  log("tag", ((s, ...v) => typeof v[0] + v[0])`a${5}b`);
}
{
  // A join the engine remembers must not grow under the chain that starts from it.
  let same = 0;
  const kept = [];
  for (let r = 0; r < 4; r++) {
    for (let i = 95; i < 400; i++) {
      const s = String(i), k = "k" + i, w = "" + i;
      const all = [k, `k${i}x${r}`, "k" + i + ":" + i, `${i}px`, w, `${i}${i}`, `k${i}\u00e9${r}`, `${i}\ud83d\ude00${i}`, `${i}\ud83d` + "\ude00", `k${i}` + `k${i}`, `${i}${"y".repeat(300)}${i}`, "k" + i, "" + i];
      const want = ["k" + s, ["k", s, "x", r].join(""), ["k", s, ":", s].join(""), s.concat("px"), s, s.concat(s), ["k", s, "\u00e9", r].join(""), [s, s].join("\ud83d\ude00"), s.concat("\ud83d\ude00"), ["", s, s].join("k"), [s, s].join("y".repeat(300)), ["k", s].join(""), s];
      if (all.every((v, j) => v === want[j] && v.length === want[j].length)) same++;
      if (i % 50 === 0) kept.push(k, w);
    }
  }
  log("joins", same, kept.slice(0, 12).join());
}
const nums = [5, -5, 0, -0, 255, 1.25, 1e21, NaN, -Infinity, 1234567];
log("toString", nums.map((n) => heat(() => n.toString())).join());
log("radix", nums.map((n) => heat(() => [n.toString(2), n.toString(16), n.toString(36), n.toString(10), n.toString(undefined)].join("/"))).join());
log("bad radix", attempt(() => (5).toString(1)), attempt(() => (5).toString(37)), attempt(() => (5).toString(null)), attempt(() => (5).toString(Symbol())), (5).toString("2"), (255).toString({ valueOf() { return 16; } }));
log("valueOf", nums.map((n) => heat(() => Object.is(n.valueOf(), n))).join(), typeof heat((i) => i.valueOf()));
log("toLocaleString", heat((i) => (i % 5).toLocaleString()));
log("toFixed", nums.map((n) => heat(() => n.toFixed(2))).join(), attempt(() => (5).toFixed(101)));
log("toPrecision", nums.map((n) => heat(() => n.toPrecision(3))).join(), nums.map((n) => heat(() => n.toExponential(2))).join());
log("missing", attempt(() => (5).nothing()), attempt(() => (5).nothing), attempt(() => (5).toJSON()));
log("object", heat((i) => Object(i).toString()), heat((i) => Object(i).valueOf()), heat((i) => new Number(i) + "!"), attempt(() => Number.prototype.toString.call("5")), attempt(() => Number.prototype.valueOf.call({})), Number.prototype.toString.call(Object(5)));
Number.prototype.twice = function () { return typeof this + this * 2; };
Number.prototype.strictTwice = function () { "use strict"; return typeof this + this * 2; };
log("added", heat(() => (4).twice()), heat(() => (4).strictTwice()));
Object.defineProperty(Number.prototype, "half", { get() { return () => this / 2; }, configurable: true });
log("getter", heat(() => (4).half()));
function site(n) { return n.toString() + "," + n.valueOf() + "," + n.toFixed(1) + "," + `${n}`; }
log("before", heat(() => site(3)));
const saved = { toString: Number.prototype.toString, valueOf: Number.prototype.valueOf, toFixed: Number.prototype.toFixed };
Number.prototype.toString = function () { return "patched " + typeof this; };
log("toString replaced", heat(() => site(3)), heat(() => `${3}` + 3 + String(3) + [3]), heat(() => `${Object(3)}`));
Number.prototype.valueOf = function () { "use strict"; return "value " + typeof this; };
log("valueOf replaced", heat(() => site(3)));
Number.prototype.toFixed = () => "fixed";
log("toFixed replaced", heat(() => site(3)));
delete Number.prototype.toString;
log("deleted", heat(() => site(3)));
Object.assign(Number.prototype, saved);
log("restored", heat(() => site(3)));
Object.defineProperty(Number.prototype, "toString", { get() { return () => "from getter"; }, configurable: true });
log("accessor", heat(() => site(3)));
Object.defineProperty(Number.prototype, "toString", { value: saved.toString, writable: true, configurable: true });
delete Number.prototype.valueOf;
log("inherited", heat(() => typeof (3).valueOf()), heat(() => (3).toString()));
Number.prototype.valueOf = saved.valueOf;
const proto = Object.getPrototypeOf(Number.prototype);
Object.setPrototypeOf(Number.prototype, { fromAbove() { return "above" + this; } });
log("own prototype", heat(() => (3).fromAbove()), attempt(() => (3).hasOwnProperty("x")));
Object.setPrototypeOf(Number.prototype, proto);
log("last", heat(() => site(-0)), heat((i) => site(i / 2)));
console.log(out.join("\n"));
"##;

const VISIBLE_WANT: &str = r##"each: 0 0 7 42 100 -5 1.5 1e+21 1e-7 NaN Infinity 2147483647 -2147483648 4294967296 s  true null undefined 12 1,2 obj
pairs: <0|42> <0|Infinity> <7|null> <42|7> <100|NaN> <-5|true> <1.5|0> <1e+21|1e-7> <1e-7|> <NaN|0> <Infinity|1e+21> <2147483647|s> <-2147483648|obj> <4294967296|1.5> <s|4294967296> <|1,2> <true|-5> <null|-2147483648> <undefined|12> <12|100> <1,2|2147483647> <obj|undefined>
alone: 0
digits only: 123 1.52x string 3 true 51 24
symbol: threw TypeError threw TypeError
order: abe
primitive: 8!
throws: threw RangeError threw TypeError
grown: 300 012345678901 789
keys: 293 0,1,2,3,4,5,6,k0,k1,k2,k3,k4,k5,k6
tag: number5
joins: 1220 k100,100,k150,150,k200,200,k250,250,k300,300,k350,350
toString: 5,-5,0,0,255,1.25,1e+21,NaN,-Infinity,1234567
radix: 101/5/5/5/5,-101/-5/-5/-5/-5,0/0/0/0/0,0/0/0/0/0,11111111/ff/73/255/255,1.01/1.4/1.9/1.25/1.25,1101100011010111001001101011011100010111011110101000000000000000000000/3635c9adc5dea00000/5v1j4f4ds7c000/1e+21/1e+21,NaN/NaN/NaN/NaN/NaN,-Infinity/-Infinity/-Infinity/-Infinity/-Infinity,100101101011010000111/12d687/qglj/1234567/1234567
bad radix: threw RangeError threw RangeError threw RangeError threw TypeError 101 ff
valueOf: true,true,true,true,true,true,true,true,true,true number
toLocaleString: 4
toFixed: 5.00,-5.00,0.00,0.00,255.00,1.25,1e+21,NaN,-Infinity,1234567.00 threw RangeError
toPrecision: 5.00,-5.00,0.00,0.00,255,1.25,1.00e+21,NaN,-Infinity,1.23e+6 5.00e+0,-5.00e+0,0.00e+0,0.00e+0,2.55e+2,1.25e+0,1.00e+21,NaN,-Infinity,1.23e+6
missing: threw TypeError undefined threw TypeError
object: 299 299 299! threw TypeError threw TypeError 5
added: object8 number8
getter: 2
before: 3,3,3.0,3
toString replaced: patched object,3,3.0,3 3333 patched object
valueOf replaced: patched object,value number,3.0,3
toFixed replaced: patched object,value number,fixed,3
deleted: [object Number],value number,fixed,3
restored: 3,3,3.0,3
accessor: from getter,3,3.0,3
inherited: object 3
own prototype: above3 false
last: 0,0,0.0,0 149.5,149.5,149.5,149.5"##;

fn lines(source: &str) -> String {
    let out = zipp_vm::run(source).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.join("\n")
}

#[test]
fn every_way_spells_the_same() {
    assert_eq!(lines(SPELL), SPELL_WANT);
}

#[test]
fn conversions_a_program_can_see() {
    assert_eq!(lines(VISIBLE), VISIBLE_WANT);
}

/// The same in a child without the JIT (the switch is read once per process).
#[test]
fn the_same_without_the_jit() {
    if std::env::var_os("ZIPP_NOJIT").is_some() {
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .args(["every_way_spells_the_same", "conversions_a_program_can_see", "--exact"])
        .env("ZIPP_NOJIT", "1")
        .output()
        .expect("spawn the test executable");
    assert!(out.status.success(), "without the JIT:\n{}", String::from_utf8_lossy(&out.stdout));
}
