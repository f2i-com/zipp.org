//! `forEach`, `map`, `filter`, `some`, `every`, `reduce`, `reduceRight`,
//! `slice`, `concat`, `flat` and `flatMap` pass over the runs of indices a
//! sparse array does not hold (`vm/index_walk.rs`). What they visit, in which
//! order, and what they answer must be what asking HasProperty of every index
//! gives. The first program holds each of them to a plain walk written in
//! JavaScript, over arrays with holes, elements past the dense store, getters
//! and frozen elements, while the callback adds, deletes, redefines and
//! truncates ahead of the walk and behind it. The second has the receivers
//! that must be asked index by index: an index on a prototype (also one that a
//! callback puts there), an array with a prototype of its own, a Proxy, an
//! array-like, an `arguments` object, species.

const WALKS: &str = r##"
let seed = 1;
const rnd = (n) => { seed = (Math.imul(seed, 1103515245) + 12345) & 0x7fffffff; return (seed >> 8) % n; };
const AT = [0, 1, 2, 5, 17, 100, 1000, 70000, 70001, 131072, 200000, 262143, 300000, 1048575, 1048576, 1048577, 1200000];
// Every index a program below can ever put an element at, in order.
const CAND = (() => {
  const s = new Set();
  for (let i = 0; i < 120; i++) s.add(i);
  for (const c of [...AT, 250000, 280000, 1100000]) for (let i = -6; i < 8; i++) if (c + i >= 0) s.add(c + i);
  for (let i = 0; i < 60; i++) for (let j = -6; j < 6; j++) s.add(150000 + i * 7 + j);
  return [...s].sort((a, b) => a - b);
})();
const LEN = Symbol();
let log;
function mk(kind) {
  const a = [];
  for (let i = 1 + rnd(7); i > 0; i--) a[AT[rnd(AT.length)]] = i;
  if (rnd(3) === 0) a.length = Math.max(a.length, AT[rnd(AT.length)] + rnd(5));
  if (kind & 1) Object.defineProperty(a, AT[rnd(AT.length)], { get() { log.push("get"); return 77; }, configurable: true, enumerable: true });
  if (kind & 2) a[AT[rnd(AT.length)]] = undefined;
  if (kind & 4) for (let i = 0; i < 60; i++) a[150000 + i * 7] = i;
  if (kind & 8) Object.freeze(a);
  return a;
}
function mutate(a, m, k) {
  switch (m) {
    case 1: if (k < 100) a[k + 3] = "add" + k; break;
    case 2: a[250000] = "far"; break;
    case 3: delete a[AT[rnd(AT.length)]]; break;
    case 4: a.length = Math.min(a.length, 150000); break;
    case 5: a[a.length] = "end"; break;
    case 6: Object.defineProperty(a, 280000, { get() { log.push("late get"); return "acc"; }, configurable: true, enumerable: true }); break;
    case 7: if (k % 5) a[k - 1] = "behind"; break;
    case 8: a[1100000] = "overlay"; delete a[1048576]; break;
    case 9: if (k % 5) { a[k + 1] = "next"; delete a[k]; } break;
  }
}
// The specification's steps, asking only the indices that can be there.
const R = {
  *walk(a, down) {
    const n = a.length, c = CAND.filter((k) => k < n);
    if (down) c.reverse();
    for (const k of c) if (k in a) yield k;
  },
  forEach(a, f) { for (const k of R.walk(a)) f(a[k], k); },
  map(a, f) { const r = new Array(a.length); for (const k of R.walk(a)) r[k] = f(a[k], k); return r; },
  filter(a, f) { const r = []; for (const k of R.walk(a)) { const v = a[k]; if (f(v, k)) r[r.length] = v; } return r; },
  some(a, f) { for (const k of R.walk(a)) if (f(a[k], k)) return true; return false; },
  every(a, f) { for (const k of R.walk(a)) if (!f(a[k], k)) return false; return true; },
  reduce(a, f, s) { for (const k of R.walk(a)) s = f(s, a[k], k); return s; },
  reduceRight(a, f, s) { for (const k of R.walk(a, true)) s = f(s, a[k], k); return s; },
  flatInto(r, a, depth, f) {
    for (const k of R.walk(a)) {
      const v = f ? f(a[k], k) : a[k];
      if (depth > 0 && Array.isArray(v)) R.flatInto(r, v, depth - 1); else r[r.length] = v;
    }
    return r;
  },
  flat(a, depth) { return R.flatInto([], a, depth); },
  flatMap(a, f) { return R.flatInto([], a, 1, f); },
  slice(a, from, to) { const r = []; let n = 0; r.length = Math.max(to - from, 0); for (const k of R.walk(a)) if (k >= from && k < to) r[k - from] = a[k]; return r; },
  concat(a, ...more) {
    const r = []; let n = 0;
    for (const x of [a, ...more]) {
      if (Array.isArray(x)) { const len = x.length; for (const k of R.walk(x)) r[n + k] = x[k]; n += len; } else r[n++] = x;
    }
    r.length = n;
    return r;
  },
};
function show(v) {
  if (!Array.isArray(v)) return typeof v + ":" + String(v);
  return "len" + v.length + "{" + Object.keys(v).map((k) => k + ":" + show(v[k])).join() + "}";
}
let bad = 0, visited = 0;
function check(label, run) {
  const s = seed;
  const go = (pick) => {
    seed = s;
    log = [];
    let r;
    try { r = show(run(pick)); } catch (e) { r = "threw " + e.constructor.name; }
    visited += log.length;
    return r + " | " + log.join(" ");
  };
  const got = go((nm) => (a, ...args) => a[nm](...args)), want = go((nm) => R[nm]);
  if (got !== want && bad++ < 5) console.log(label + "\n  got  " + got.slice(0, 600) + "\n  want " + want.slice(0, 600));
}
const NAMES = ["forEach", "map", "filter", "some", "every", "reduce", "reduceRight", "flatMap"];
for (let kind = 0; kind < 16; kind++) {
  for (let m = 0; m <= 9; m++) {
    for (const nm of NAMES) {
      if ((kind + m) % 4 && nm !== NAMES[(kind + m) % 8]) continue;
      check(nm + " kind " + kind + " mutation " + m, (pick) => {
        const a = mk(kind);
        const cb = (v, k) => {
          log.push(k + "=" + String(v));
          if (!(kind & 8)) mutate(a, m, k);
          return nm === "every" ? true : nm === "some" ? false : nm === "filter" ? k & 1 : v;
        };
        if (nm.startsWith("reduce")) return pick(nm)(a, (acc, v, k) => (cb(v, k), acc + "," + String(v)), "");
        return pick(nm)(a, cb);
      });
    }
  }
  for (let i = 0; i < 2; i++) {
    check("slice kind " + kind, (pick) => {
      const a = mk(kind), from = Math.min(AT[rnd(AT.length)], a.length);
      return pick("slice")(a, from, Math.min(from + AT[rnd(AT.length)], a.length));
    });
    check("concat kind " + kind, (pick) => pick("concat")([9, , 8], mk(kind), 5, [, 1, ,], i ? mk(4) : 6));
    check("flat kind " + kind, (pick) => {
      const a = mk(kind & 7);
      a[3] = [1, , 2, mk(4)];
      a[1000] = [];
      return pick("flat")(a, 1 + rnd(2));
    });
  }
}
console.log(bad === 0 && visited > 10000 ? "ok" : "failed " + bad + ", visited " + visited);
"##;

const HEAD: &str = r##"
const out = [];
const show = (v) => (Array.isArray(v) ? "len" + v.length + "{" + Object.keys(v).map((k) => k + ":" + v[k]).join() + "}" : typeof v === "object" && v ? JSON.stringify(v) : String(v));
const T = (label, f) => { let r; try { r = show(f()); } catch (e) { r = "threw " + e.constructor.name; } out.push(label + " " + r); };
const sparse = () => { const a = []; a[2] = "x"; a[150] = "z"; a[2000] = "y"; return a; };
const far = () => { const a = []; a[1] = "a"; a[1048577] = "b"; return a; };
"##;

const RECEIVERS: &str = r##"
T("own proto", () => Object.setPrototypeOf(sparse(), Object.assign(Object.create(Array.prototype), { 60: "own proto" })).filter(() => true));
T("own proto slice", () => Object.setPrototypeOf(sparse(), Object.assign(Object.create(Array.prototype), { 60: "own proto" })).slice(59, 62));
T("own proto later", () => {
  const a = sparse(), s = [];
  a.forEach((v, k) => { s.push(k + v); if (k === 2) Object.setPrototypeOf(a, Object.assign(Object.create(Array.prototype), { 60: "own proto" })); });
  return s;
});
{
  const log = [];
  const src = [, 1, , , 2];
  const p = new Proxy(src, {
    has(t, k) { log.push("has " + String(k)); return Reflect.has(t, k); },
    get(t, k, r) { log.push("get " + String(k)); return Reflect.get(t, k, r); },
  });
  T("proxy forEach", () => p.forEach((v, k) => log.push(k + ":" + v)));
  T("proxy concat", () => [0].concat(p));
  T("proxy slice", () => p.slice(1));
  T("proxy flat", () => [p].flat());
  T("proxy reduceRight", () => p.reduceRight((s, v) => s + v));
  out.push(log.join("|"));
  const chained = sparse();
  Object.setPrototypeOf(chained, new Proxy(Array.prototype, { has(t, k) { if (k === "9") return true; return Reflect.has(t, k); }, get(t, k, r) { return k === "9" ? "nine" : Reflect.get(t, k, r); } }));
  T("proxy prototype", () => Array.prototype.filter.call(chained, () => true));
}
T("array-like", () => Array.prototype.map.call({ length: 6, 1: "q", 4: "r" }, (v, k) => v + k));
T("array-like inherits", () => Array.prototype.filter.call(Object.assign(Object.create({ 3: "up" }), { length: 6, 1: "q" }), () => true));
T("arguments mapped", () => (function (a, b, c) { delete arguments[0]; c = "changed"; return Array.prototype.map.call(arguments, (v, k) => k + ":" + v); })(1, 2, 3));
T("string", () => Array.prototype.filter.call("abc", (c) => c !== "b"));
{
  const log = [];
  class S extends Array {
    static get [Symbol.species]() {
      return function (n) { log.push("species " + n); const r = {}; return new Proxy(r, { defineProperty(t, k, d) { log.push("define " + String(k)); return Reflect.defineProperty(t, k, d); }, set(t, k, v, q) { log.push("set " + String(k)); return Reflect.set(t, k, v); } }); };
    }
  }
  const s = S.from([]);
  s[1] = "a"; s[300] = "b";
  T("species slice", () => s.slice(1));
  T("species map", () => s.map((v) => v + v));
  T("species filter", () => s.filter(() => true));
  T("species concat", () => s.concat([1, , 2]));
  T("species flat", () => s.flat());
  out.push(log.join("|"));
}
T("far keys", () => [far().slice(1), far().map((v) => v + v), far().filter(() => true), far().concat([7])].map((a) => a.length + ":" + Object.keys(a)));
T("far concat twice", () => { const c = far().concat(far()); return [c.length, Object.keys(c)]; });
T("far sums", () => [far().reduce((s, v, k) => s + v + k, ""), far().reduceRight((s, v, k) => s + v + k, ""), far().some((v, k) => k === 1048577), far().every((v, k) => k < 1048577)]);
T("no initial value", () => [far().reduce((s, v, k) => s + v + k), far().reduceRight((s, v, k) => s + v + k)]);
T("empty reduce", () => new Array(5000).reduce((s, v) => s + v));
T("empty reduceRight", () => new Array(5000000).reduceRight((s, v) => s + v));
T("longest", () => { const a = [0]; a[4294967294] = "last"; return [a.reduceRight((s, v, k) => s + v + k, ""), a.some((v) => v === "last"), show(a.slice(4294967290)), a.filter(() => true)]; });
T("throws", () => far().forEach((v, k) => { if (k > 1) throw new RangeError("stop"); }));
console.log(out.join("\n"));
"##;

// A callback puts an index on a prototype while the walk is under way. Each of
// these is a program of its own: once a prototype has had an index, every hole
// is asked for the rest of the run.
const LATE_UP: &str = r##"
T("late proto", () => {
  const s = [];
  sparse().forEach((v, k) => { s.push(k + v); if (k === 2) Array.prototype[100] = "late"; });
  delete Array.prototype[100];
  return s;
});
console.log(out.join("\n"));
"##;

const LATE_DOWN: &str = r##"
T("late object proto down", () => {
  const s = [];
  sparse().reduceRight((_, v, k) => { s.push(k + v); if (k === 150) Object.prototype[7] = "late"; }, 0);
  delete Object.prototype[7];
  return s;
});
console.log(out.join("\n"));
"##;

const INHERITED: &str = r##"
// An index on a prototype is there at every hole.
Array.prototype[1999] = "P";
T("proto slice", () => sparse().slice(1990));
T("proto concat", () => { const c = sparse().concat(); return [c.length, c[1999], Object.hasOwn(c, 1999)]; });
T("proto forEach", () => { const s = []; sparse().forEach((v, k) => s.push(k)); return s; });
T("proto flat", () => sparse().flat());
delete Array.prototype[1999];
Object.prototype[1500] = "O";
T("object proto filter", () => sparse().filter(() => true));
T("object proto reduceRight", () => sparse().reduceRight((s, v, k) => s + v + k, ""));
delete Object.prototype[1500];
Object.defineProperty(Array.prototype, 100, { get() { return "getter of " + this.length; }, configurable: true });
T("proto getter", () => sparse().map((v) => v).slice(99, 102));
delete Array.prototype[100];
T("arguments", () => (function (a, b) {
  delete arguments[1];
  Object.prototype[1] = "op";
  const r = [Array.prototype.slice.call(arguments), Array.prototype.concat.call([], ...arguments)].map(show);
  delete Object.prototype[1];
  return r;
})(1, 2, 3));
console.log(out.join("\n"));
"##;

const RECEIVERS_WANT: &str = r##"own proto len4{0:x,1:own proto,2:z,3:y}
own proto slice len3{1:own proto}
own proto later len4{0:2x,1:60own proto,2:150z,3:2000y}
proxy forEach undefined
proxy concat len6{0:0,2:1,5:2}
proxy slice len4{0:1,3:2}
proxy flat len2{0:1,1:2}
proxy reduceRight 3
get forEach|get length|has 0|has 1|get 1|1:1|has 2|has 3|has 4|get 4|4:2|get Symbol(Symbol.isConcatSpreadable)|get length|has 0|has 1|get 1|has 2|has 3|has 4|get 4|get slice|get length|get constructor|has 1|get 1|has 2|has 3|has 4|get 4|get length|has 0|has 1|get 1|has 2|has 3|has 4|get 4|get reduceRight|get length|has 4|get 4|has 3|has 2|has 1|get 1|has 0
proxy prototype len4{0:x,1:nine,2:z,3:y}
array-like len6{1:q1,4:r4}
array-like inherits len2{0:q,1:up}
arguments mapped len3{1:1:2,2:2:changed}
string len2{0:a,1:c}
species slice {"0":"a","299":"b","length":300}
species map {"1":"aa","300":"bb"}
species filter {"0":"a","1":"b"}
species concat {"1":"a","300":"b","301":1,"303":2,"length":304}
species flat {"0":"a","1":"b"}
species 300|define 0|define 299|set length|species 301|define 1|define 300|species 0|define 0|define 1|species 0|define 1|define 300|define 301|define 303|set length|species 0|define 0|define 1
far keys len4{0:1048577:0,1048576,1:1048578:1,1048577,2:2:0,1,3:1048579:1,1048577,1048578}
far concat twice len2{0:2097156,1:1,1048577,1048579,2097155}
far sums len4{0:a1b1048577,1:b1048577a1,2:true,3:false}
no initial value len2{0:ab1048577,1:ba1}
empty reduce threw TypeError
empty reduceRight threw TypeError
longest len4{0:last429496729400,1:true,2:len5{4:last},3:0,last}
throws threw RangeError"##;
const LATE_UP_WANT: &str = r##"late proto len4{0:2x,1:100late,2:150z,3:2000y}"##;
const LATE_DOWN_WANT: &str = r##"late object proto down len4{0:2000y,1:150z,2:7late,3:2x}"##;
const INHERITED_WANT: &str = r##"proto slice len11{9:P,10:y}
proto concat len3{0:2001,1:P,2:true}
proto forEach len4{0:2,1:150,2:1999,3:2000}
proto flat len4{0:x,1:z,2:P,3:y}
object proto filter len4{0:x,1:z,2:O,3:y}
object proto reduceRight y2000O1500z150x2
proto getter len3{1:getter of 2001}
arguments len2{0:len3{0:1,1:op,2:3},1:len3{0:1,1:op,2:3}}"##;

fn lines(source: &str) -> String {
    let out = zipp_vm::run(source).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.join("\n")
}

/// The sandbox profile refuses a `map` result past 2^17 elements, and any walk
/// of the longest array there can be.
const SANDBOX: bool = cfg!(feature = "safe-sandbox");

#[test]
fn walks_match_the_per_index_walk() {
    let source = if SANDBOX {
        WALKS.replace(r#"["forEach", "map","#, r#"["forEach", "some","#)
    } else {
        WALKS.to_string()
    };
    assert_eq!(lines(&source), "ok");
}

#[test]
fn receivers_that_are_asked_every_index() {
    for (source, want) in [
        (RECEIVERS, RECEIVERS_WANT),
        (LATE_UP, LATE_UP_WANT),
        (LATE_DOWN, LATE_DOWN_WANT),
        (INHERITED, INHERITED_WANT),
    ] {
        let kept = |text: &str| -> Vec<String> {
            let refused = |l: &str| SANDBOX && (l.starts_with("far keys ") || l.starts_with("longest "));
            text.lines().filter(|l| !refused(l)).map(String::from).collect()
        };
        assert_eq!(kept(&lines(&format!("{HEAD}{source}"))), kept(want));
    }
}

/// The same in a child without the JIT (the switch is read once per process).
#[test]
fn the_same_without_the_jit() {
    if std::env::var_os("ZIPP_NOJIT").is_some() {
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .args(["walks_match_the_per_index_walk", "receivers_that_are_asked_every_index", "--exact"])
        .env("ZIPP_NOJIT", "1")
        .output()
        .expect("spawn the test executable");
    assert!(out.status.success(), "without the JIT:\n{}", String::from_utf8_lossy(&out.stdout));
}
