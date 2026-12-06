//! Step 30 (`ZIPP_NO_OPT_IMPLIED_STRUCT_BRANCH` + `ZIPP_NO_JIT_NEW_REGEXP_CTOR`):
//! - 30C: Structural implication, mutual exclusion, empty-diamond collapse, and
//!   post-`dom_gvn` re-folding in `hoist::fold_implied_branches`, plus `dce_pure`
//!   coverage for `IsClassPoly`, `StrictEqH`, and `IsNullish`.
//! - 30F: Direct `new RegExp(pat, flags)` fast path (`argc <= 2`, default realm)
//!   in `jit_region_new_impl` bypassing generic `Vm::construct`.
//!
//! Expected outputs are Node 24.19.0's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, `ZIPP_NO_OPT_IMPLIED_STRUCT_BRANCH=1`, and
//! `ZIPP_NO_JIT_NEW_REGEXP_CTOR=1` (11 modes total).

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// 1. 30C: structural branch implication, mutual exclusion, empty-diamond collapse,
//    post-GVN folding, and DCE of IsClassPoly / StrictEqH / IsNullish.
function atomDispatch(k) {
  let out = 0;
  if (k === "div") {
    if (k === "div") out += 1;
    if (k !== "div") out += 100;
    if (k === "span") out += 200;
    if (k !== "span") out += 2;
    if (k === null) out += 400;
    if (k === undefined) out += 800;
    if (k === 0) out += 1600;
  } else {
    if (k === "div") out += 3200;
    if (k === "span") out += 4;
  }
  return out;
}

function bitsAndNullish(x) {
  let r = 0;
  if (x === null) {
    if (x == null) r += 1;
    if (x === undefined) r += 10;
    if (x === false) r += 20;
    if (x === 0) r += 40;
    if (x === "a") r += 80;
  } else if (x != null) {
    if (x === null) r += 100;
    if (x === undefined) r += 200;
    if (x === 1) {
      if (x === 2) r += 400;
      if (x !== 2) r += 2;
      if (x === true) r += 800;
    } else if (x === 0) {
      r += Object.is(x, -0) ? 4 : 8;
    } else if (x !== x) {
      // NaN must NOT be mis-folded!
      r += 16;
    }
  } else {
    r += 32; // undefined
  }
  return r;
}

function typeofAndCmp(v, a, b) {
  let s = 0;
  if (typeof v === "string") {
    if (typeof v === "string") s += 1;
    if (typeof v !== "string") s += 10;
    if (typeof v === "object") s += 20;
    if (typeof v !== "function") s += 2;
  } else if (typeof v === "object") {
    if (typeof v === "string") s += 40;
    s += v === null ? 4 : 8;
  }
  if (a < b) {
    if (a >= b) s += 100;
    if (a < b) s += 16;
  } else {
    if (a < b) s += 200;
    if (a >= b) s += 32;
  }
  return s;
}

// Empty diamond + class-poly-style check (like css-select attribute matcher fn4238).
class A { constructor(t) { this.t = t; } }
class B { constructor(t) { this.t = t; } }
class C { constructor(t) { this.t = t; } }
class D { constructor(t) { this.t = t; } }
function diamond(node, name) {
  const isOk = node instanceof A || node instanceof B || node instanceof C || node instanceof D;
  const tag = node.t;
  if (tag === "href" && isOk) {
    return tag === "href" ? 1 : 99;
  }
  if (tag === "href" || tag === name) {
    return (node instanceof A || node instanceof B || node instanceof C || node instanceof D) ? 2 : 3;
  }
  return 0;
}

// StrictEqH / StrictEqId symmetry (x === y implies y === x).
function symEq(x, y) {
  if (x === y) {
    if (y !== x) return -1;
    if (y === x) return 1;
  }
  return y === x ? -2 : 0;
}

const atoms = ["div", "span", "p", "div" + "", null, undefined, 0, false];
let aSum = 0, bSum = 0, tSum = 0, dSum = 0, sSum = 0;
const objs = [new A("href"), new B("src"), new C("id"), new D("href"), { t: "href" }];
const vals = [null, undefined, false, true, 0, -0, 1, 2, 1.5, NaN, "a", {}, () => 0];
for (let i = 0; i < 400; i++) {
  aSum += atomDispatch(atoms[i % atoms.length]);
  bSum += bitsAndNullish(vals[i % vals.length]);
  tSum += typeofAndCmp(vals[i % vals.length], (i % 5) - 2, ((i * 3) % 5) - 2);
  dSum += diamond(objs[i % objs.length], "src");
  const ox = objs[i % objs.length], oy = objs[(i * 2) % objs.length];
  sSum += symEq(ox, oy);
}
const edgeFloats = [bitsAndNullish(0), bitsAndNullish(-0), bitsAndNullish(NaN), bitsAndNullish(0.0), bitsAndNullish(-0.0)];
log("30C:", aSum, bSum, tSum, dSum, sSum, edgeFloats.join(","));

// 2. 30F: direct `new RegExp(pat, flags)` fast path in `jit_region_new_impl`.
function makeRe(p, f) { return new RegExp(p, f); }
function makeRe1(p) { return new RegExp(p); }
function makeRe0() { return new RegExp(); }
function makeRe3(p, f, extra) { return new RegExp(p, f, extra); }

let rxHits = 0;
const baseRe = /foo\d+/gi;
baseRe.lastIndex = 7;
for (let i = 0; i < 400; i++) {
  const r0 = makeRe0();
  const r1 = makeRe1("ab+" + (i & 3));
  const r2 = makeRe("^item-(\\d+)$", i % 2 === 0 ? "i" : "g");
  const r3 = makeRe(baseRe);
  const r4 = makeRe(baseRe, "m");
  const r5 = makeRe3("xyz", "i", 999);
  if (r0.source === "(?:)" && r0.flags === "") rxHits++;
  if (r1.test("abbb" + (i & 3))) rxHits++;
  if (r2.test("ITEM-42") === (i % 2 === 0)) rxHits++;
  if (r3 !== baseRe && r3.lastIndex === 0 && r3.flags === "gi") rxHits++;
  if (r4 !== baseRe && r4.flags === "m" && r4.source === baseRe.source) rxHits++;
  if (r5.test("XYZ")) rxHits++;
}

// RegExp-like object with Symbol.match, source/flags getters, and constructor order.
const order = [];
const customLike = {
  get [Symbol.match]() { order.push("match"); return true; },
  get source() { order.push("source"); return "hi"; },
  get flags() { order.push("flags"); return "i"; },
};
let likeOk = 0;
for (let i = 0; i < 60; i++) {
  const r = makeRe(customLike);
  if (r instanceof RegExp && r.test("HI") && r.flags === "i") likeOk++;
}

// Non-match object (Symbol.match = false) uses toString instead of source/flags.
const nonLike = {
  [Symbol.match]: false,
  get source() { throw new Error("must not read source"); },
  toString() { return "tok\\d+"; },
};
let nonLikeOk = 0;
for (let i = 0; i < 60; i++) {
  const r = makeRe(nonLike, "g");
  if (r.test("tok99")) nonLikeOk++;
}

// Throwing pattern/flags/invalid syntax.
let errs = 0;
for (let i = 0; i < 60; i++) {
  try { makeRe("[unclosed", "i"); } catch (e) { if (e instanceof SyntaxError) errs++; }
  try { makeRe("a", "invalid"); } catch (e) { if (e instanceof SyntaxError) errs++; }
  try { makeRe({ toString() { throw new TypeError("boom"); } }); } catch (e) { if (e instanceof TypeError) errs++; }
  try { makeRe("a", { toString() { throw new RangeError("fboom"); } }); } catch (e) { if (e instanceof RangeError) errs++; }
}

// Subclassing / Reflect.construct still preserves newTarget prototype.
class MyRe extends RegExp {}
const sub = new MyRe("abc", "i");
const ref = Reflect.construct(RegExp, ["abc", "i"], MyRe);

// Re-entrant `new RegExp` inside `toString()` (saves/restores `jit_new_site` & `call_depth`).
let reDepth = 0;
const rec = {
  toString() {
    if (++reDepth < 8) {
      const inner = makeRe(rec, "i");
      return inner.source + reDepth;
    }
    return "base";
  },
};
const reOut = makeRe(rec, "i");
const reentrantOk = reOut instanceof RegExp && reOut.source === "base8888888" && reOut.test("BASE8888888");

// Patched/dynamic constructor argument must not be hijacked.
function makeWith(C, p, f) { return new C(p, f); }
class FakeRe { constructor(p, f) { this.p = p; this.f = f; } }
const mReal = makeWith(RegExp, "ok", "i");
const mFake = makeWith(FakeRe, "ok", "i");

log("30F:", rxHits, likeOk, order.slice(0, 6).join(","), nonLikeOk, errs,
    sub instanceof MyRe, ref instanceof MyRe, reentrantOk,
    mReal instanceof RegExp && mReal.test("OK"), mFake instanceof FakeRe && mFake.p === "ok");
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step30_answers_as_node() {
    let expected: &[&str] = &[
        "30C: 500 1953 10694 560 80 8,4,16,8,4",
        "30F: 2400 60 match,source,flags,match,source,flags 60 240 true true true true true",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step30_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("no_d3", "ZIPP_NO_OPT_D3", "1"),
        ("deopt1", "ZIPP_OPT_DEOPT_EVERY", "1"),
        ("deopt3", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("nursery_verify", "ZIPP_NURSERY_VERIFY", "1"),
        ("gc_stress", "ZIPP_GC_STRESS", "1"),
        ("no_30c_implied_struct", "ZIPP_NO_OPT_IMPLIED_STRUCT_BRANCH", "1"),
        ("no_30f_regexp_ctor", "ZIPP_NO_JIT_NEW_REGEXP_CTOR", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step30_answers_as_node")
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
