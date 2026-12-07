//! Step 36 (`36A` `ZIPP_NO_OPT_D3_PARTIAL_PRUNE_MUT`, `36B` `ZIPP_NO_OPT_D3_SUBSTRING`,
//! `36C` `ZIPP_NO_OPT_UPVAL_NO_RESHAPE`):
//! - 36A: Iterative pruning of cold non-entry pre-deopt mutating blocks inside
//!   `d3_partial_commit_tail_blocks`, plus recognizing captured native D3 builtins
//!   (including `d3_is_captured_push`) without `d3_probe: true`.
//! - 36B: Zero-GC D3 admission of `MethodIntr::Substring` (`String.prototype.slice`
//!   and `String.prototype.substring`, 1 or 2 args) via `jit_d3_str_slice` /
//!   `jit_d3_str_substring`, declining cleanly on GC demand, `Cons` ropes,
//!   non-ASCII strings, fractional/NaN/Infinity args, or overridden prototypes.
//! - 36C: Exclude `Op::UpvalSet` from `Op::may_reshape()` (matching `Op::CellSet`)
//!   while retaining `Op::UpvalSet` in `hoist::optimize_regexp_exec` span liveness.
//!
//! Expected output matches Node 24.19.0 across 14 execution modes.

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// ── 36A: d3_partial_commit_tail_blocks cold pre-deopt mut pruning + captured push ─
function makeParser() {
  const subselects = [];
  let tokens = [];
  function finalizeSubselector() {
    if (tokens.length > 0 && tokens[tokens.length - 1].type === "desc") {
      tokens.pop();
    }
    if (tokens.length === 0) {
      throw new Error("empty-sub");
    }
    subselects.push(tokens);
  }
  return {
    pushTok(t) { tokens.push(t); },
    reset() { tokens = []; },
    fin() { finalizeSubselector(); },
    count() { return subselects.length; },
    lastLen() { return subselects[subselects.length - 1].length; },
  };
}
const p = makeParser();
let aFast = 0, aPop = 0, aThrow = 0;
for (let i = 0; i < 450; i++) {
  p.reset();
  p.pushTok({ type: "tag", name: "div" });
  if (i % 15 === 0) {
    // Cold branch: trailing descendant popped before length check + push.
    p.pushTok({ type: "desc" });
    p.fin();
    if (p.lastLen() === 1) aPop++;
  } else {
    // Hot branch: pure prefix + commit-tail captured `subselects.push(tokens)`.
    p.pushTok({ type: "attr", name: "id" });
    p.fin();
    if (p.lastLen() === 2) aFast++;
  }
}
// Cold throw after pop empties tokens.
for (let i = 0; i < 5; i++) {
  p.reset();
  p.pushTok({ type: "desc" });
  try {
    p.fin();
  } catch (e) {
    if (e.message === "empty-sub") aThrow++;
  }
}
// Cold SetProp in non-entry branch before a deopting guard + commit-tail StoreSlot.
function coldMutBranch(o, flag, arr) {
  if (flag) {
    o.cold = o.cold + 1;
  }
  const n = arr.length;
  o.hot = n;
  return o.hot;
}
const cmObj = { hot: 0, cold: 0 };
let cmSum = 0;
for (let i = 0; i < 400; i++) {
  cmSum += coldMutBranch(cmObj, i % 40 === 0, i % 2 === 0 ? [1, 2, 3] : [4, 5]);
}
// Overridden Array.prototype.push must still be observed from D3 caller.
const origPush = Array.prototype.push;
let customPushes = 0;
const p2 = makeParser();
for (let i = 0; i < 320; i++) { p2.reset(); p2.pushTok({ type: "tag" }); p2.fin(); }
Array.prototype.push = function (v) { customPushes++; return origPush.call(this, v); };
p2.reset();
p2.pushTok({ type: "tag" });
p2.fin();
Array.prototype.push = origPush;
log("36A_D3_PRUNE:", aFast, aPop, aThrow, p.count(), cmSum, cmObj.cold, customPushes);

// ── 36B: zero-GC D3 String.prototype.slice & substring (1 and 2 args) ────────
function d3Slice1(s, a) { return s.slice(a); }
function d3Slice2(s, a, b) { return s.slice(a, b); }
function d3SliceSwap(s, a, b) { return s.slice(b, a); }
function d3Sub1(s, a) { return s.substring(a); }
function d3Sub2(s, a, b) { return s.substring(a, b); }

const ascii = "0123456789abcdefghijklmnopqrstuvwxyz";
let bOk = 0;
for (let i = 0; i < 400; i++) {
  const s1 = d3Slice1(ascii, 10);
  const s1neg = d3Slice1(ascii, -6);
  const s2 = d3Slice2(ascii, 2, 8);
  const s2neg = d3Slice2(ascii, -10, -2);
  const s2emp = d3Slice2(ascii, 9, 4);
  const s2und = d3Slice2(ascii, undefined, 4);
  const s2und2 = d3Slice2(ascii, 30, undefined);
  const s2sw = d3SliceSwap(ascii, 15, 10);
  const s2f64 = d3Slice2(ascii, (i & 3) * 2.0, (i & 3) * 2.0 + 4.0);
  const s2neg0 = d3Slice2(ascii, -0.0, 3);
  const u1 = d3Sub1(ascii, 30);
  const u1neg = d3Sub1(ascii, -5);
  const u2 = d3Sub2(ascii, 15, 10); // swapped by substring
  const u2cl = d3Sub2(ascii, -3, 100);
  if (
    s1 === "abcdefghijklmnopqrstuvwxyz" &&
    s1neg === "uvwxyz" &&
    s2 === "234567" &&
    s2neg === "qrstuvwx" &&
    s2emp === "" &&
    s2und === "0123" &&
    s2und2 === "uvwxyz" &&
    s2sw === "abcde" &&
    s2f64.length === 4 &&
    s2neg0 === "012" &&
    u1 === "uvwxyz" &&
    u1neg === ascii &&
    u2 === "abcde" &&
    u2cl === ascii
  ) {
    bOk++;
  }
}
// Decline edge cases: fractional, NaN, Infinity, non-ASCII, Cons rope, custom receiver,
// and overridden String.prototype.slice / substring.
const rope = ("abcdefghijklmno" + "pqrstuvwxyz0123") + ("456789ABCDEFGHI" + "JKLMNOPQRSTUVWX");
const bDecl = [
  d3Slice2(ascii, 1.9, 5.1),
  d3Slice2(ascii, NaN, 3),
  d3Slice2(ascii, -Infinity, 2),
  d3Slice2(ascii, 33, Infinity),
  d3Sub2("caf\u00e9\u{1F600}!", 3, 6),
  d3Slice2(rope, 10, 20),
  d3Slice2({ slice(a, b) { return "obj:" + a + ":" + b; } }, 7, 9),
  d3Sub2({ substring(a, b) { return "sub:" + a + ":" + b; } }, 4, 2),
].join("|");
const origSlice = String.prototype.slice;
String.prototype.slice = function (a, b) { return "ov:" + origSlice.call(this, a, b); };
const ovSlice = d3Slice2("hello", 1, 4);
String.prototype.slice = origSlice;
const origSub = String.prototype.substring;
String.prototype.substring = function (a, b) { return "os:" + origSub.call(this, a, b); };
const ovSub = d3Sub2("hello", 4, 1);
String.prototype.substring = origSub;
// Trigger GC pressure through tight D3 slice loop (gc_requested transient decline).
let gcLen = 0;
for (let i = 0; i < 4000; i++) {
  gcLen += d3Slice2(ascii, i % 10, (i % 10) + 14).length;
}
log("36B_D3_SUB:", bOk, bDecl, ovSlice, ovSub, gcLen);

// ── 36C: Op::UpvalSet excluded from may_reshape() ───────────────────────────
function makeTracker() {
  let line = 1;
  let col = 1;
  const shift = 0;
  function step(chunks, meta) {
    const t = meta.tag;
    const n1 = chunks.length;
    const tail = chunks[n1 - 1];
    line += chunks.length - 1;
    // `chunks.length` and `meta.tag` survive `UpvalSet(line)` without re-guarding!
    col = chunks.length === 1 ? col + tail.length : 1 + tail.length + shift;
    const afterLine = line; // must NOT read stale `line`!
    return afterLine + ":" + col + ":" + (t === meta.tag);
  }
  return { step, state: () => line + "/" + col };
}
const tr = makeTracker();
const meta = { tag: "md" };
let lastTr = "";
for (let i = 0; i < 400; i++) {
  lastTr = tr.step(i % 10 === 0 ? ["ab", "cde"] : ["xy"], meta);
}
// RegExp exec_spans liveness across UpvalSet.
function makeMatcher() {
  let hits = 0;
  const re = /([a-z]+)=([0-9]+)/;
  return function (s) {
    const m = re.exec(s);
    if (!m) return "";
    hits += 1;
    return hits + ":" + m[1] + ":" + m[2];
  };
}
const mm = makeMatcher();
let lastMm = "";
for (let i = 0; i < 350; i++) lastMm = mm(["aa","bb","cc","dd"][i & 3] + "=" + i);
// const upvalue assignment still throws TypeError; TDZ upvalue assignment throws ReferenceError.
const cVal = 9;
const badConst = () => { eval("cVal = 10"); };
function makeConstAssign() {
  const k = 1;
  return () => {
    try { k = 2; return "no"; } catch (e) { return e.name; }
  };
}
let tdzName = "";
{
  const writeTdz = () => { late = 5; };
  try { writeTdz(); } catch (e) { tdzName = e.name; }
  let late = 1;
  void late;
}
void badConst;
const constErr = makeConstAssign()();
log("36C_UPVAL:", tr.state(), lastTr, lastMm, constErr, tdzName);
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step36_answers_as_node() {
    let expected: &[&str] = &[
        "36A_D3_PRUNE: 420 30 5 450 1000 10 2",
        "36B_D3_SUB: 400 1234|012|01|xyz|\u{00e9}\u{1F600}|klmnopqrst|obj:7:9|sub:4:2 ov:ell os:ell 56000",
        "36C_UPVAL: 41/22 41:22:true 350:bb:349 TypeError ReferenceError",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn step36_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    let modes: &[(&str, &[(&str, &str)])] = &[
        ("eager", &[("ZIPP_JIT_THRESHOLD", "1")]),
        ("opt_tier_up1", &[("ZIPP_OPT_TIER_UP", "1")]),
        ("nojit", &[("ZIPP_NOJIT", "1")]),
        ("no_opt", &[("ZIPP_NO_OPT", "1")]),
        ("no_d3", &[("ZIPP_NO_OPT_D3", "1")]),
        ("deopt1", &[("ZIPP_OPT_DEOPT_EVERY", "1")]),
        ("deopt3", &[("ZIPP_OPT_DEOPT_EVERY", "3")]),
        (
            "nursery_shape_verify",
            &[("ZIPP_NURSERY_VERIFY", "1"), ("ZIPP_SHAPE_VERIFY", "1")],
        ),
        ("gc_stress", &[("ZIPP_GC_STRESS", "1")]),
        ("no_36a", &[("ZIPP_NO_OPT_D3_PARTIAL_PRUNE_MUT", "1")]),
        ("no_36b", &[("ZIPP_NO_OPT_D3_SUBSTRING", "1")]),
        ("no_36c", &[("ZIPP_NO_OPT_UPVAL_NO_RESHAPE", "1")]),
        (
            "all_off",
            &[
                ("ZIPP_NO_OPT_D3_PARTIAL_PRUNE_MUT", "1"),
                ("ZIPP_NO_OPT_D3_SUBSTRING", "1"),
                ("ZIPP_NO_OPT_UPVAL_NO_RESHAPE", "1"),
            ],
        ),
    ];
    for &(name, envs) in modes {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("step36_answers_as_node").arg("--nocapture");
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
