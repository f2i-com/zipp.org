//! A read of an absent key on a null-prototype object must not teach the
//! shape's memo that ordinary objects of that shape lack the key.
//!
//! The megamorphic memo is keyed by shape and key. Its "absent" entry is
//! read for objects whose prototype is %Object.prototype% as well as for
//! null-prototype ones, checked only against %Object.prototype%'s version.
//! The leaf read's helper wrote that entry for a null-prototype receiver
//! without asking whether %Object.prototype% has the key, so `valueOf` on
//! `{a, b}` read `undefined` once `Object.create(null)` objects with `a` and
//! `b` had been read (0.0.41, wherever the Node layer is not installed: this
//! crate's own `run`, and every embedder).
//!
//! The expected lines are Node 24's.

const INHERITED_AFTER_NULL_PROTO: &str = r#"
function getV(o) { return o.valueOf; }
function useIt(o) { return getV(o) === undefined ? 0 : 1; }
function mkWarm(i) { var n = Object.create(null); n.x = i; return n; }
function mkNull(i) { var n = Object.create(null); n.a = i; n.b = 2; return n; }
function mkNorm(i) { return { a: i, b: 2 }; }
var t0 = 0, t1 = 0, t2 = 0;
for (var i = 0; i < 50000; i++) t0 += useIt(mkWarm(i));
for (var i = 0; i < 50000; i++) t1 += useIt(mkNull(i));
for (var i = 0; i < 50000; i++) t2 += useIt(mkNorm(i));
console.log(t0 + " " + t1 + " " + t2 + " " + typeof mkNorm(1).valueOf);
function getH(o) { return o.hasOwnProperty; }
function getT(o) { return o.toString; }
function getQ(o) { return o.nothingHere; }
var h = 0, t = 0, q = 0;
for (var i = 0; i < 40000; i++) {
  var n = mkNull(i);
  h += getH(n) === undefined ? 0 : 1;
  t += getT(n) === undefined ? 0 : 1;
  q += getQ(n) === undefined ? 0 : 1;
}
for (var i = 0; i < 40000; i++) {
  var o = mkNorm(i);
  h += getH(o) === undefined ? 0 : 1;
  t += getT(o) === undefined ? 0 : 1;
  q += getQ(o) === undefined ? 0 : 1;
}
console.log(h + " " + t + " " + q);
"#;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output
}

const CLASS_HAS_THEN_KEYED_ACCESS: &str = r#"
class FakeIDB {
  constructor(id) {
    this.a = id;
    this.b = 2;
    this.c = 3;
    this.d = 4;
    this.e = 5;
    this.f = 6;
    this.g = 7;
  }
  transaction() { return this.a + 100; }
  get readyState() { return "done"; }
}
function wrap(target) {
  return new Proxy(target, {
    get(t, prop, recv) {
      if (prop in t) {
        const v = t[prop];
        return typeof v === "function" ? v.bind(t) : v;
      }
      return t[prop];
    },
    set(t, prop, val) {
      const had = prop in t;
      t[prop] = val;
      return had || true;
    },
  });
}
let txSum = 0;
let missCount = 0;
let stateHits = 0;
for (let i = 0; i < 400; i++) {
  const p = wrap(new FakeIDB(i));
  txSum += p.transaction();
  if (p.readyState === "done") stateHits++;
  if (p.nonExistent === undefined) missCount++;
  p.addedProp = i;
  if (p.addedProp !== i) throw new Error("write mismatch");
}
console.log(txSum + " " + stateHits + " " + missCount);
"#;

const CLASS_HAS_EMPTY_SHAPE_THEN_KEYED_WRITE: &str = r#"
class C { foo() {} }
const k = "foo";
k in new C();
const o = {};
o[k] = 1;
let s = o.foo;
for (let i = 0; i < 4000; i++) {
  if (!(k in new C())) throw new Error("missing");
  const obj = {};
  obj[k] = i;
  s += obj[k];
}
console.log(o.foo + " " + (k in o) + " " + s);
"#;

#[test]
fn absent_memo_keeps_explicit_prototypes_on_fresh_objects() {
    let src = r#"
const create = Object.create;
const proto = { set x(v) { this.saved = v; }, get x() { return this.saved; } };
function build(p, i) {
    const o = i & 2 ? create(p) : Object.create(p);
    if (Object.getPrototypeOf(o) !== p || Object.hasOwn(o, "x") || o.saved !== undefined) throw i;
    o.x = i;
    if (o.x !== i || Object.hasOwn(o, "x") !== (p === null)) throw i;
    return o;
}
let first;
for (let i = 0; i < 8192; ++i) {
    const o = build(i & 1 ? proto : null, i);
    if (i === 0) first = o;
    else if (o === first) throw i;
}
console.log(first.x, first.toString, Object.keys(first).join(","));

let reads = 0;
const bag = { get id() {
    ++reads;
    return { get value() { ++reads; return 17; }, enumerable: true };
} };
const a = Object.create(proto, bag);
const b = create(null, bag);
try { Object.create(0, bag); } catch (e) { console.log(e instanceof TypeError); }
try { create(undefined, bag); } catch (e) { console.log(e instanceof TypeError); }
console.log(reads, a.id, b.id, Object.keys(a).join(","), Object.getPrototypeOf(b) === null);
"#;
    assert_eq!(run_ok(src), ["0 undefined x", "true", "true", "4 17 17 id true"]);
}

#[test]
fn absent_memo_keeps_inherited_keys_of_ordinary_objects() {
    assert_eq!(
        run_ok(INHERITED_AFTER_NULL_PROTO),
        ["0 0 50000 function", "40000 40000 0"]
    );
}

#[test]
fn absent_memo_keeps_class_has_entries_out_of_keyed_slot_reads_and_writes() {
    assert_eq!(
        run_ok(CLASS_HAS_THEN_KEYED_ACCESS),
        ["119800 400 400"]
    );
    assert_eq!(
        run_ok(CLASS_HAS_EMPTY_SHAPE_THEN_KEYED_WRITE),
        ["1 true 7998001"]
    );
}

#[test]
fn absent_memo_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("absent_memo_keeps")
            .arg("--nocapture")
            .env(key, value)
            .output()
            .expect("spawn mode child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{name} mode failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !stdout.contains("running 0 tests"),
            "the filter matched nothing in {name} mode"
        );
    }
}
