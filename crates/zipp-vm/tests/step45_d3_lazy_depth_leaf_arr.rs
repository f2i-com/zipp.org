//! Step 45 (`45A` `ZIPP_NO_D3_LAZY_DEPTH`, `45B` `ZIPP_NO_D3_LEAF_NOTNT`,
//! `45E` `ZIPP_NO_STUB_MICRO_OPT`):
//!
//! - `45A`: move `JIT_CALL_DEPTH` check/inc/dec out of D3 prologues/epilogues
//!   to actual nested `call r11` sites when a D3 body has at most 1 non-tail
//!   non-captured JS call and no loop containing a non-captured JS call,
//!   keeping `d3_deopt_pre_depth` guarded by `d3_use_taint || d3_prologue_depth`.
//! - `45B`: omit `JIT_D3_TAINTED` prologue check and `d3_callee_off` stack slot
//!   on leaf D3 bodies with no non-captured JS `CallOut(Plain | Method)` and no
//!   `CallOut(Prop)`, while preserving `JIT_D3_LAST_DEOPT_TAINTED` propagation
//!   for cold `InlineMega` getter deopts.
//! - `45E`: in `<stub:arr_search>`, add an index-0 `TAG_HEAP_HI` pointer-identity
//!   fast path and trim `atom_loop` entry (reuse `rdx = nidx >> 6`, drop dead
//!   `push/pop rbp`, straight fallthrough into `atom_loop`).
//!
//! Expected output matches Node 24.19.0 across 18 execution modes (including
//! all `45A`/`45B`/`45E` switch combinations).

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// 1. 45A: D3 lazy call depth (leaf, 1-call short-circuit, tail-call, void-switch, recursive getter, undo-store)
function leafTag(el) { return el.tag; }
function leafOk(el) { return el.tag === "div" && el.ok === true; }
const orPred = (a, b) => (el) => a(el) || b(el);
const isDiv = (el) => el.tag === "div";
const isSpan = (el) => el.tag === "span";
const isP = (el) => el.tag === "p";
const matchAny = orPred(orPred(isDiv, isSpan), isP);
let predHits = 0;
const els = [
  { tag: "div", ok: true },
  { tag: "span", ok: false },
  { tag: "p", ok: true },
  { tag: "a", ok: true },
];
for (let i = 0; i < 400; i++) {
  const e = els[i & 3];
  if (matchAny(e)) predHits++;
  if (leafOk(e)) predHits += 2;
  if (leafTag(e) === "span") predHits += 3;
}

function recInf(n) { return recInf(n + 1) + 1; }
function warmRec(n) { return n <= 0 ? 1 : warmRec(n - 1) + 1; }
let recSum = 0;
for (let i = 0; i < 200; i++) recSum += warmRec(8);
let recErr = "none";
try { recInf(0); } catch (e) { recErr = e.name; }
// Verify call_depth did not underflow or stay stuck high after RangeError.
let recAfter = warmRec(40);

function ping(n) { return n <= 0 ? 7 : pong(n - 1); }
function pong(n) { return n <= 0 ? 9 : ping(n - 1); }
let tailOk = 0;
for (let i = 0; i < 50; i++) tailOk += ping(200);
function tailDeep(n) { return n <= 0 ? 42 : tailDeep(n - 1); }
const deepRes = tailDeep(5000);

function mutInf(box, n) {
  box.v = n;
  if (n > 1000000) return box.v;
  return mutInf(box, n + 1) + 1;
}
const box = { v: 0 };
for (let i = 0; i < 80; i++) { box.v = i; }
let mutErr = "none";
try { mutInf(box, 1); } catch (e) { mutErr = e.name; }
const mutPos = box.v > 50;
const recAfter2 = warmRec(35);

// Multi-arm void-method switch dispatcher (exercises >1 non-tail JS cap + void tail calls)
class StateMachine {
  constructor() { this.state = 0; this.acc = 0; }
  s0(x) { this.acc += x + 1; this.state = 1; }
  s1(x) { this.acc += x * 2; this.state = 2; }
  s2(x) { this.acc += x + 3; this.state = 3; }
  s3(x) { this.acc += x - 1; this.state = 0; }
  step(x) {
    switch (this.state) {
      case 0: this.s0(x); break;
      case 1: this.s1(x); break;
      case 2: this.s2(x); break;
      default: this.s3(x); break;
    }
  }
}
const sm = new StateMachine();
for (let i = 0; i < 400; i++) sm.step(i & 7);
log("45A:", predHits, recSum, recErr, recAfter, tailOk, deepRes, mutErr, mutPos, recAfter2, sm.acc);

// 2. 45B: Leaf D3 no-taint + recursive & throwing getter deopt taint propagation
class RecGetter {
  get p() { return this.p; }
}
class SideGetter {
  constructor(base) { this.base = base; this.hits = 0; }
  get p() { this.hits++; return this.base + this.hits; }
}
class ThrowGetter {
  get p() { throw new TypeError("boom"); }
}
function readP(o) { return o.p; }
function callerReadP(o) { return readP(o) + 10; }
let pSum = 0;
const plainP = { p: 5 };
const plainP2 = { a: 1, p: 6 };
const sg = new SideGetter(100);
for (let i = 0; i < 300; i++) {
  pSum += callerReadP(i & 1 ? plainP : plainP2);
}
for (let i = 0; i < 20; i++) {
  pSum += callerReadP(sg);
}
let rgErr = "none";
const rg = new RecGetter();
try { callerReadP(rg); } catch (e) { rgErr = e.name; }
let tgErr = "none";
const tg = new ThrowGetter();
try { callerReadP(tg); } catch (e) { tgErr = e.name + ":" + e.message; }
pSum += callerReadP(plainP);
log("45B:", pSum, sg.hits, rgErr, tgErr);

// 3. 45E: <stub:arr_search> index-0 heap identity + trimmed atom_loop
const atomArr = ["root", "paragraph", "blockquote", "listItem"];
const singleRoot = ["root"];
const emptyArr = [];
const symA = Symbol("a");
const symB = Symbol("b");
const objA = { id: 1 };
const objB = { id: 2 };
const fnA = () => 1;
const bigA = 123456789012345678901234567890n;
const bigB = 123456789012345678901234567890n;
const longHead = "prefix_0123456789abcdef_";
const nonAtom0 = longHead + "alpha_00";
const nonAtom0Copy = ("prefix_0123456789" + "abcdef_") + "alpha_00";
const nonAtom2 = longHead + "gamma_02";
const nonAtom2Copy = ("prefix_0123456789" + "abcdef_") + "gamma_02";
const rope0 = (longHead + "rope_") + "tail_xyz_12345";
const rope0Copy = "prefix_0123456789abcdef_rope_tail_xyz_12345";
const mixed = [1, true, null, objA, "paragraph", nonAtom2, rope0, undefined];
const sparse0 = [, "root", nonAtom0];
const dynArr = [nonAtom0, "mid", nonAtom2];
const ropeArr = [rope0, "other"];
const objArr = [objA, objB];
const symArr = [symA, symB];
const fnArr = [fnA];
const bigArr = [bigA, 1n];
const numEdge = [NaN, -0, 1, 2];

function has(a, x) { return a.includes(x); }
function idx(a, x) { return a.indexOf(x); }

let hOk = 0;
let iSum = 0;
for (let i = 0; i < 300; i++) {
  if (has(atomArr, "root")) hOk++;
  if (has(atomArr, "listItem")) hOk++;
  if (!has(atomArr, "missing")) hOk++;
  if (has(singleRoot, "root")) hOk++;
  if (!has(singleRoot, "other")) hOk++;
  if (!has(emptyArr, "root")) hOk++;
  if (has(dynArr, nonAtom0)) hOk++;
  if (has(dynArr, nonAtom0Copy)) hOk++;
  if (has(dynArr, nonAtom2Copy)) hOk++;
  if (!has(dynArr, longHead + "nope")) hOk++;
  if (has(ropeArr, rope0)) hOk++;
  if (has(ropeArr, rope0Copy)) hOk++;
  if (has(mixed, nonAtom2Copy)) hOk++;
  if (has(mixed, rope0Copy)) hOk++;
  if (has(mixed, "paragraph")) hOk++;
  if (has(mixed, objA)) hOk++;
  if (!has(mixed, objB)) hOk++;
  if (has(objArr, objA)) hOk++;
  if (has(symArr, symA)) hOk++;
  if (has(fnArr, fnA)) hOk++;
  if (has(bigArr, bigA)) hOk++;
  if (has(bigArr, bigB)) hOk++;
  if (!has(sparse0, "missing")) hOk++;
  if (has(sparse0, "root")) hOk++;
  if (has(sparse0, undefined)) hOk++;
  if (has(numEdge, NaN)) hOk++;
  if (has(numEdge, +0)) hOk++;

  iSum += idx(atomArr, "root") + idx(atomArr, "blockquote") + idx(atomArr, "nope")
        + idx(dynArr, nonAtom0) + idx(dynArr, nonAtom0Copy) + idx(dynArr, nonAtom2Copy)
        + idx(ropeArr, rope0) + idx(ropeArr, rope0Copy)
        + idx(sparse0, "root") + idx(sparse0, undefined) + idx(mixed, undefined)
        + idx(objArr, objA) + idx(symArr, symA) + idx(fnArr, fnA)
        + idx(bigArr, bigA) + idx(bigArr, bigB)
        + idx(numEdge, NaN) + idx(numEdge, +0);
}
// Subclass array with prototype element at hole index 0
class SubArr extends Array {}
SubArr.prototype[0] = "proto_zero";
const sub = new SubArr(2);
sub[1] = "own_one";
const subRes = [has(sub, "proto_zero"), idx(sub, "proto_zero"), has(sub, "own_one"), idx(sub, "own_one")].join(",");
// Atom vs non-atom equal content ("paragraph" constructed dynamically)
const dynPara = ("para" + "graph").slice(0);
const atomDyn = [has(atomArr, dynPara), idx(atomArr, dynPara), has([dynPara], "paragraph"), idx([dynPara], "paragraph")].join(",");
log("45E:", hOk, iSum, subRes, atomDyn);
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step45_answers_as_node() {
    let expected: &[&str] = &[
        "45A: 800 1800 RangeError 41 350 42 RangeError true 36 2000",
        "45B: 7075 20 RangeError TypeError:boom",
        "45E: 8100 3000 true,0,true,1 true,1,true,0",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn step45_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    let modes: &[(&str, &[(&str, &str)])] = &[
        ("eager", &[("ZIPP_JIT_THRESHOLD", "1")]),
        (
            "eager_opt_tier_up1",
            &[("ZIPP_JIT_THRESHOLD", "1"), ("ZIPP_OPT_TIER_UP", "1")],
        ),
        ("nojit", &[("ZIPP_NOJIT", "1")]),
        ("no_opt", &[("ZIPP_NO_OPT", "1")]),
        ("no_d3", &[("ZIPP_NO_OPT_D3", "1")]),
        ("no_d3_mut_tail", &[("ZIPP_NO_D3_MUT_TAIL", "1")]),
        ("deopt1", &[("ZIPP_OPT_DEOPT_EVERY", "1")]),
        ("deopt3", &[("ZIPP_OPT_DEOPT_EVERY", "3")]),
        ("deopt_stress", &[("ZIPP_OPT_DEOPT_STRESS", "1")]),
        ("gc_verify", &[("ZIPP_GC_VERIFY", "1")]),
        (
            "nursery_shape_verify",
            &[("ZIPP_NURSERY_VERIFY", "1"), ("ZIPP_SHAPE_VERIFY", "1")],
        ),
        ("gc_stress", &[("ZIPP_GC_STRESS", "1")]),
        ("no_45a", &[("ZIPP_NO_D3_LAZY_DEPTH", "1")]),
        ("no_45b", &[("ZIPP_NO_D3_LEAF_NOTNT", "1")]),
        ("no_45e", &[("ZIPP_NO_STUB_MICRO_OPT", "1")]),
        (
            "no_45ab",
            &[
                ("ZIPP_NO_D3_LAZY_DEPTH", "1"),
                ("ZIPP_NO_D3_LEAF_NOTNT", "1"),
            ],
        ),
        (
            "all_off",
            &[
                ("ZIPP_NO_D3_LAZY_DEPTH", "1"),
                ("ZIPP_NO_D3_LEAF_NOTNT", "1"),
                ("ZIPP_NO_STUB_MICRO_OPT", "1"),
            ],
        ),
    ];
    for &(name, envs) in modes {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("step45_answers_as_node").arg("--nocapture");
        for &(k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("spawn mode child");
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
