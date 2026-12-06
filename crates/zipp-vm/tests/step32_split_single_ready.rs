//! Step 32 (`ZIPP_NO_SPLIT_SINGLE_READY`):
//! - 32E: Reuse `Heap::alloc_array_single_thin(input)` (`ready_arrays_take()`)
//!   for 1-element no-match results in `regexp_split_scan` (both the
//!   `RegExpAsciiPlan` and `for_each_ascii_caps` ASCII fast paths), preserving
//!   Annex-B `RegExp` statics on zero-width start matches (`/^/`) and mutability
//!   / nursery invariants across recycled slots.
//!
//! Expected output is Node 24.19.0's exact line across 10 execution modes.

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// 1. RegExpAsciiPlan no-match single-element splits (/\r?\n|\r/g, /\s+/, /[ \t]+/g)
let planOk = 0;
for (let i = 0; i < 400; i++) {
  const s = "line_" + i + "_plain";
  const a = s.split(/\r?\n|\r/g);
  const b = s.split(/\s+/);
  const c = s.split(/[ \t\r\n]+/g);
  if (Array.isArray(a) && a.length === 1 && a[0] === s &&
      Array.isArray(b) && b.length === 1 && b[0] === s &&
      Array.isArray(c) && c.length === 1 && c[0] === s) {
    planOk++;
  }
}

// 2. Non-plan 0-capture regex no-match splits (for_each_ascii_caps path) + zero-width match
let capsOk = 0;
const reZero = /(?=\d)/;
const reAlt = /\s*[,;]\s*/;
for (let i = 0; i < 400; i++) {
  const s = "abcdef" + (i % 7 === 0 ? "x" : "y");
  const a = s.split(reAlt);
  const b = s.split(reZero);
  if (Array.isArray(a) && a.length === 1 && a[0] === s &&
      Array.isArray(b) && b.length === 1 && b[0] === s) {
    capsOk++;
  }
}

// 3. Zero-width match at start only (e.g. /^/ on non-empty string -> [s], updates RegExp.$&)
/seed/.test("seed_value");
const zwStart = "hello".split(/^/);
const staticsAfterZw = RegExp.lastMatch + "|" + RegExp.input;

// 4. Empty string edge cases + limit=0 + limit=1 + matching splits
const e1 = "".split(/\r?\n|\r/g);
const e2 = "".split(/a*/);
const e3 = "plain".split(/\s+/, 0);
const e4 = "plain".split(/\s+/, 1);
const e5 = "a\nb\r\nc\rd".split(/\r?\n|\r/g);
const e6 = "a, b; c".split(reAlt);
const e7 = "a, b; c".split(reAlt, 2);

// 5. Mutability & independence of returned ready_arrays slots (push/pop/write barrier across GC)
const kept = [];
for (let i = 0; i < 300; i++) {
  const r = ("item" + i).split(/\s+/);
  r.push({ idx: i });
  if (i % 10 === 0) kept.push(r);
}
let mutOk = 0;
for (let k = 0; k < kept.length; k++) {
  const r = kept[k];
  if (r.length === 2 && r[0] === "item" + (k * 10) && r[1].idx === k * 10) mutOk++;
}

// 6. Subclass / custom Symbol.species / non-ASCII / RegExp statics untouched on miss
/anchor/.test("has anchor here");
const noMatchStatics = "no_newlines_here".split(/\r?\n|\r/g);
const staticsPreserved = RegExp.lastMatch === "anchor";

class SpRe extends RegExp {
  static get [Symbol.species]() {
    return function(src, flags) { return new RegExp("x", flags); };
  }
}
const spRes = "axb".split(new SpRe("\\s+"));
const nonAscii = "héllo_wörld".split(/\r?\n|\r/g);

// 7. Prototype & own element 0 invariants
const protoCheck = "solo".split(/\s+/);
const isOwn0 = Object.prototype.hasOwnProperty.call(protoCheck, 0);
const protoEq = Object.getPrototypeOf(protoCheck) === Array.prototype;

log("32E:", planOk, capsOk, zwStart.join(","), staticsAfterZw,
    e1.length + ":" + JSON.stringify(e1[0]), e2.length, e3.length, e4.join(","),
    e5.join("|"), e6.join("|"), e7.join("|"),
    mutOk, noMatchStatics[0], staticsPreserved, spRes.join("|"), nonAscii[0], isOwn0, protoEq);
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step32_answers_as_node() {
    let expected: &[&str] = &[
        "32E: 400 400 hello |hello 1:\"\" 0 0 plain a|b|c|d a|b|c a|b 30 no_newlines_here true a|b héllo_wörld true true",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step32_all_modes_answer_identically() {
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
        ("no_32e_split_single_ready", "ZIPP_NO_SPLIT_SINGLE_READY", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step32_answers_as_node")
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
