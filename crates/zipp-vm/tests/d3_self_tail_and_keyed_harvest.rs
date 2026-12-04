//! Zero-frame D3 self-tail-call fast path (`ZIPP_NO_D3_SELF_TAIL`),
//! zero-reload 1/2-cell closure creation (`ZIPP_NO_READY_CLOSURE_NOP_RELOAD`),
//! and Tier O cold `<stub:keyed_get_pure>` shape harvesting (`ZIPP_NO_OPT_KEYED_HARVEST`).
//!
//! Expected outputs are Node 24's exact lines, verified across default, eager
//! JIT, no-JIT, no-Tier-O, deopt-every-3, nursery-verify, GC-stress, and every
//! individual off-switch.

const PROGRAM: &str = r##"
const S_NEXT = Symbol("next");
const S_END = Symbol("end");

// 1. Deep right-leaning or(a, b) closure chain (pure D3 + tainted non-D3 leaf)
function makeOr(a, b) {
  return function orFn(elem) {
    return a(elem) || b(elem);
  };
}
function makeTag(t) {
  return function tagFn(elem) {
    return elem.tag === t;
  };
}
function makeNonD3(t) {
  return function slowFn(elem) {
    try { return elem.tag === t; } catch (_) { return false; }
  };
}
let pureChain = makeTag("t64");
for (let i = 63; i >= 0; i--) pureChain = makeOr(makeTag("t" + i), pureChain);
let taintedChain = makeNonD3("t64");
for (let i = 63; i >= 0; i--) taintedChain = makeOr(makeTag("t" + i), taintedChain);
let hits1 = 0, hits2 = 0;
for (let i = 0; i < 600; i++) {
  const el = { tag: "t" + (i % 70) };
  if (pureChain(el)) hits1++;
  if (taintedChain(el)) hits2++;
}
console.log("orChains " + hits1 + " " + hits2);

// 2. Direct self-tail recursion
function sumTail(n, acc) {
  if (n <= 0) return acc;
  return sumTail(n - 1, acc + n);
}
let s2 = 0;
for (let i = 0; i < 400; i++) s2 += sumTail(80, 0);
console.log("selfTail " + s2);

// 3. Arrow lexical_this + sloppy `this` in D3 self-tail calls
const host = {
  bias: 7,
  makeStepper() {
    const step = (n, acc) => (n <= 0 ? acc + this.bias : step(n - 1, acc + n));
    return step;
  }
};
const stepper = host.makeStepper();
let s3a = 0;
for (let i = 0; i < 500; i++) s3a += stepper(10, 0);
function sloppyStep(n, acc) {
  if (n <= 0) return acc + (this && typeof this.bias === "number" ? this.bias : -1);
  return sloppyStep.call(this, n - 1, acc + n);
}
let s3b = 0;
for (let i = 0; i < 500; i++) {
  s3b += sloppyStep.call(i & 1 ? host : undefined, 5, 0);
}
console.log("thisTail " + s3a + " " + s3b);

// 4. 1-cell and 2-cell mutable closures (ParentLocal, ParentUpval, arrow this)
const box = {
  k: 3,
  run(seed) {
    let a = seed;
    let b = seed + 1;
    const c1 = () => { a += this.k; return a; };
    const c2 = () => { a += 1; b += 2; return a * 10 + b; };
    function inner() {
      const u1 = () => { a += 2; return a; };
      const u2 = () => { a += 1; b += 1; return a + b; };
      return u1() + u2();
    }
    return c1() + c2() + inner();
  }
};
let s4 = 0;
for (let i = 0; i < 800; i++) s4 += box.run(i & 15);
console.log("cells12 " + s4);

// 5. Polymorphic Symbol-keyed GetIndex harvesting (1-way -> 6-way + unseeded + absent + dict)
function walkKeyed(nodes, useEnd) {
  let sum = 0;
  for (let i = 0; i < nodes.length; i++) {
    const n = nodes[i];
    const v = n[S_NEXT];
    if (v !== undefined) sum += v;
    if (useEnd) {
      const e = n[S_END];
      if (e !== undefined) sum += e * 3;
    }
  }
  return sum;
}
const s1Nodes = [];
for (let i = 0; i < 30; i++) s1Nodes.push({ a: 1, [S_NEXT]: i + 1, [S_END]: i + 2 });
let s5 = 0;
for (let i = 0; i < 400; i++) s5 += walkKeyed(s1Nodes, false);
const polyNodes = [
  { a: 1, [S_NEXT]: 1, [S_END]: 2 },
  { b: 1, a: 2, [S_NEXT]: 3, [S_END]: 4 },
  { c: 1, b: 2, a: 3, [S_NEXT]: 5, [S_END]: 6 },
  { d: 1, [S_NEXT]: 7, [S_END]: 8 },
  { e: 1, f: 2, [S_NEXT]: 9, [S_END]: 10 },
  { g: 1, h: 2, i: 3, [S_NEXT]: 11 },
  { a: 1 },
];
const dictObj = { a: 1, b: 2, [S_NEXT]: 13, [S_END]: 14 };
delete dictObj.a;
polyNodes.push(dictObj);
for (let i = 0; i < 600; i++) s5 += walkKeyed(polyNodes, true);
console.log("keyedPoly " + s5);
"##;

const PROGRAM_OVERFLOW: &str = r##"
function infTail(n) {
  return infTail(n + 1);
}
let caught = "";
try { infTail(0); } catch (e) { caught = e.name; }
console.log("overflow " + caught);
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output
        .iter()
        .flat_map(|l| l.lines().map(str::to_string))
        .collect()
}

#[test]
fn d3_self_tail_and_keyed_harvest_answers_as_node() {
    let expected: &[&str] = &[
        "orChains 560 560",
        "selfTail 1296000",
        "thisTail 31000 9000",
        "cells12 140400",
        "keyedPoly 294600",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn d3_self_tail_overflow_throws_range_error() {
    let got = run_ok(PROGRAM_OVERFLOW);
    assert_eq!(got, &["overflow RangeError"]);
}

#[test]
fn d3_self_tail_and_keyed_harvest_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("nursery_verify", "ZIPP_NURSERY_VERIFY", "1"),
        ("gc_stress", "ZIPP_GC_STRESS", "1"),
        ("no_self_tail", "ZIPP_NO_D3_SELF_TAIL", "1"),
        ("no_nop_reload", "ZIPP_NO_READY_CLOSURE_NOP_RELOAD", "1"),
        ("no_keyed_harvest", "ZIPP_NO_OPT_KEYED_HARVEST", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("d3_self_tail_and_keyed_harvest_answers_as_node")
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
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("no_self_tail", "ZIPP_NO_D3_SELF_TAIL", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("d3_self_tail_overflow_throws_range_error")
            .arg("--nocapture")
            .env(key, value)
            .output()
            .expect("spawn overflow child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "overflow {name} mode failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !stdout.contains("running 0 tests"),
            "the overflow filter matched nothing in {name} mode"
        );
    }
}
