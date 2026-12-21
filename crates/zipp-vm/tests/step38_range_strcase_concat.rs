//! Step 38 (`38A` `ZIPP_NO_OPT_RANGE_FOLD`, `38C` `ZIPP_NO_OPT_STRCASE_PACKED_SWAR`,
//! `38D` `ZIPP_NO_CONCAT_INLINE_HOT`):
//! - 38A: Tier O signed inclusive integer range-check folding (`Op::InRangeI`)
//!   using a single unsigned wrapping compare `(x - lo) as u32 <= (hi - lo) as u32`
//!   plus multi-range OR-chain bounding-box guards (`hoist::fold_int_ranges`).
//! - 38C: Inline 2..=8-byte flat ASCII SWAR case-flip + `packed_ascii_slots`
//!   lookup in `Op::StrCase`, length-verified via `this_mirror` so embedded NUL
//!   bytes cannot collide with shorter strings.
//! - 38D: Hot recycled-slot inline path for `alloc_concat_inline_settled` inside
//!   `try_concat_flat_wellformed` with cold out-of-line slow path.
//!
//! Expected output matches Node 24.19.0 across 14 execution modes.

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// 1. 38A: Op::InRangeI signed i32 boundary ranges + bounding-box guard
function inZero(x) { x = x | 0; return x >= 0 && x <= 100 ? 1 : 0; }
function inNeg(x) { x = x | 0; return x >= -500 && x <= -100 ? 1 : 0; }
function inCross(x) { x = x | 0; return x >= -10 && x <= 10 ? 1 : 0; }
function inWide(x) { x = x | 0; return x >= -2000000000 && x <= 2000000000 ? 1 : 0; }
function inFull(x) { x = x | 0; return x >= -2147483648 && x <= 2147483647 ? 1 : 0; }
function inEq(x) { x = x | 0; return x >= 42 && x <= 42 ? 1 : 0; }
function inRev(x) { x = x | 0; return x <= 90 && x >= 65 ? 1 : 0; }
function inStrict(x) { x = x | 0; return x > -5 && x < 5 ? 1 : 0; }
function inHiEdge(x) { x = x | 0; return x > 2147483646 && x <= 2147483647 ? 1 : 0; }
function inLoEdge(x) { x = x | 0; return x >= -2147483648 && x < -2147483647 ? 1 : 0; }
function inEmpty(x) { x = x | 0; return x >= 10 && x <= 5 ? 1 : 0; }
function inBoolVal(x) { x = x | 0; const b = x >= 65 && x <= 90; return b; }
function inUntyped(x) { return x >= -10 && x <= 10 ? 1 : 0; }
function isCjk(c) {
  c = c | 0;
  return (
    (c >= 0x3040 && c <= 0x309f) ||
    (c >= 0x30a0 && c <= 0x30ff) ||
    (c >= 0x3400 && c <= 0x4dbf) ||
    (c >= 0x4e00 && c <= 0x9fff) ||
    (c >= 0xac00 && c <= 0xd7af) ||
    (c >= 0xf900 && c <= 0xfaff)
  );
}
function countCjk(s) {
  let n = 0;
  for (let i = 0; i < s.length; i++) {
    if (isCjk(s.charCodeAt(i))) n++;
  }
  return n;
}

const i32Samples = [
  -2147483648, -2147483647, -2000000001, -2000000000, -501, -500, -100, -99,
  -11, -10, -5, -4, -1, 0, 1, 4, 5, 10, 11, 41, 42, 43, 64, 65, 90, 91,
  100, 101, 2000000000, 2000000001, 2147483646, 2147483647,
];
let rSum = 0;
let rMask = "";
for (let iter = 0; iter < 400; iter++) {
  let m = 0;
  for (let i = 0; i < i32Samples.length; i++) {
    const v = i32Samples[i];
    const hit =
      inZero(v) +
      inNeg(v) * 2 +
      inCross(v) * 4 +
      inWide(v) * 8 +
      inFull(v) * 16 +
      inEq(v) * 32 +
      inRev(v) * 64 +
      inStrict(v) * 128 +
      inHiEdge(v) * 256 +
      inLoEdge(v) * 512 +
      inEmpty(v) * 1024 +
      (inBoolVal(v) ? 2048 : 0);
    m = (m + hit * (i + 1)) | 0;
  }
  if (iter === 399) rMask = String(m);
  rSum = (rSum + m) | 0;
}
// Untyped numbers (warm with i32 then feed floats/NaN/Infinity/out-of-i32)
let uOk = 0;
for (let i = 0; i < 350; i++) uOk += inUntyped((i % 25) - 12);
const uEdge = [NaN, Infinity, -Infinity, -2147483649, 2147483648, -10.5, -10.0, 5.5, 10.0, 10.5]
  .map(inUntyped)
  .join("");

const cjkPts = [
  -1, 0, 0x41, 0x7f, 0xff, 0x303f, 0x3040, 0x309f, 0x30a0, 0x30ff, 0x3100,
  0x33ff, 0x3400, 0x4dbf, 0x4dc0, 0x4dff, 0x4e00, 0x9fff, 0xa000, 0xabff,
  0xac00, 0xd7af, 0xd7b0, 0xf8ff, 0xf900, 0xfaff, 0xfb00, 0xffff, 0x10ffff,
];
let cjkBits = "";
let cjkTextSum = 0;
const sampleText = "Hello \u4e16\u754c \u30ab\u30bf\u30ab\u30ca \u3072\u3089\u304c\u306a \ud55c\uae00 \uf900 test \u303f\ufb00";
for (let iter = 0; iter < 400; iter++) {
  if (iter === 399) {
    cjkBits = cjkPts.map((c) => (isCjk(c) ? "1" : "0")).join("");
  } else {
    for (let i = 0; i < cjkPts.length; i++) isCjk(cjkPts[i]);
  }
  cjkTextSum += countCjk(sampleText);
}
log("38A_RANGE:", rMask, rSum, uOk, uEdge, cjkBits, cjkTextSum);

// 2. 38C: Op::StrCase 2..=8B SWAR + packed_ascii_slots
function toLo(s) { return s.toLowerCase(); }
function toHi(s) { return s.toUpperCase(); }
const tagLo = (el) => el.t.toLowerCase();
const tagHi = (el) => el.t.toUpperCase();
function hexCodes(s) {
  let out = s.length + ":";
  for (let i = 0; i < s.length; i++) {
    if (i > 0) out += ",";
    out += s.charCodeAt(i).toString(16);
  }
  return out;
}

const caseInputs = [
  "", "A", "Z", "a", "z", "@", "[", "`", "{",
  "H1", "TD", "TR", "UL", "LI", "DIV", "IMG", "SPAN",
  "TABLE", "HEADER", "SECTION", "ARTICLE8",
  "h1", "div", "span", "section", "article8",
  "@AZ[`az{", "\x01@A[Z`a{", "z{\x7f09_AZ",
  "DIV\0", "DIV\0\0", "\0DIV", "A\0B\0C\0D\0",
  "BLOCKQUOTE", "blockquote", "123456789",
  "CAF\u00c9", "caf\u00e9", "\u00df", "\u0130", "\u03a9mega", "a\u0080b",
];
const elems = caseInputs.map((t) => ({ t }));
let loHash = 0, hiHash = 0;
for (let iter = 0; iter < 450; iter++) {
  for (let i = 0; i < caseInputs.length; i++) {
    const s = caseInputs[i];
    const l = toLo(s);
    const u = toHi(s);
    const dl = tagLo(elems[i]);
    const du = tagHi(elems[i]);
    if (l !== dl || u !== du) throw new Error("d3 mismatch at " + i);
    if (iter === 449) {
      for (let k = 0; k < l.length; k++) loHash = (Math.imul(loHash, 31) + l.charCodeAt(k)) | 0;
      for (let k = 0; k < u.length; k++) hiHash = (Math.imul(hiHash, 31) + u.charCodeAt(k)) | 0;
    }
  }
  // Exercise Cons/rope inputs
  const r1 = "DI" + "V";
  const r2 = "SE" + "CT" + "ION";
  if (toLo(r1) !== "div" || toLo(r2) !== "section") throw new Error("rope mismatch");
  // Mild GC churn mid-run to stress packed_ascii_slots rooting/eviction
  if (iter === 200 || iter === 350) {
    const junk = [];
    for (let j = 0; j < 2000; j++) junk.push({ a: j, s: "K" + j });
    if (junk.length !== 2000) throw new Error("junk");
  }
}
const nulCheck = [
  hexCodes(toLo("DIV")),
  hexCodes(toLo("DIV\0")),
  hexCodes(toLo("DIV\0\0")),
  hexCodes(toLo("\0DIV")),
  hexCodes(toHi("div\0")),
  hexCodes(toLo("@AZ[`az{")),
  hexCodes(toHi("@AZ[`az{")),
  hexCodes(toLo("a\u0080b")),
  hexCodes(toHi("a\u0080b")),
  toHi("\u00df"),
  toLo("\u0130").length,
].join("|");
// Prototype override + restore
const origLo = String.prototype.toLowerCase;
const origHi = String.prototype.toUpperCase;
String.prototype.toLowerCase = function () { return "LO:" + this.length; };
String.prototype.toUpperCase = function () { return "HI:" + this.length; };
const ovCase = toLo("DIV") + "/" + toHi("div") + "/" + tagLo({ t: "SPAN" });
String.prototype.toLowerCase = origLo;
String.prototype.toUpperCase = origHi;
const restCase = toLo("DIV") + "/" + toHi("div") + "/" + tagLo({ t: "SPAN" });
log("38C_CASE:", loHash, hiHash, nulCheck, ovCase, restCase);

// 3. 38D: alloc_concat_inline_settled hot inline
function grow1(n) {
  let s = "";
  for (let i = 0; i < n; i++) s += String.fromCharCode(97 + (i % 26));
  return s;
}
function selfGrow(seed, steps) {
  let s = seed;
  for (let i = 0; i < steps; i++) s += s;
  return s;
}
function pairCat(a, b) { return a + b; }
let catOk = 0;
let g23 = "", g24 = "", g32 = "";
for (let iter = 0; iter < 400; iter++) {
  const s22 = grow1(22);
  const s23 = s22 + "w";
  const s24 = s23 + "x";
  const s32 = grow1(32);
  const sg = selfGrow("ab", 4); // 2 -> 4 -> 8 -> 16 -> 32
  const sgSmall = selfGrow("xy", 3); // 2 -> 4 -> 8 -> 16 (all <= 23)
  if (
    s23.length === 23 &&
    s24.length === 24 &&
    s32.length === 32 &&
    sg.length === 32 &&
    sgSmall === "xyxyxyxyxyxyxyxy" &&
    pairCat("", "abc") === "abc" &&
    pairCat("abc", "") === "abc" &&
    pairCat("hello_", "world_12345") === "hello_world_12345" &&
    pairCat("caf\u00e9", "\u2615") === "caf\u00e9\u2615" &&
    pairCat("a\u{1F600}", "b\u{1F680}") === "a\u{1F600}b\u{1F680}"
  ) {
    catOk++;
  }
  if (iter === 399) {
    g23 = s23;
    g24 = s24;
    g32 = s32;
  }
}
const surCat = [
  hexCodes(pairCat("\uD800", "\uDC00")),
  hexCodes(pairCat("a\uD800", "b")),
  hexCodes(pairCat("\uDC00", "\uD800")),
  hexCodes(selfGrow("\uD800", 2)),
].join("|");
log("38D_CAT:", catOk, g23, g24, g32.slice(20), surCat);
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step38_answers_as_node() {
    let expected: &[&str] = &[
        "38A_RANGE: 134521 53808400 294 0000001110 00000011110011001100110011000 5200",
        "38C_CASE: 121008215 -1624090038 3:64,69,76|4:64,69,76,0|5:64,69,76,0,0|4:0,64,69,76|4:44,49,56,0|8:40,61,7a,5b,60,61,7a,7b|8:40,41,5a,5b,60,41,5a,7b|3:61,80,62|3:41,80,42|SS|2 LO:3/HI:3/LO:4 div/DIV/span",
        "38D_CAT: 400 abcdefghijklmnopqrstuvw abcdefghijklmnopqrstuvwx uvwxyzabcdef 2:d800,dc00|3:61,d800,62|2:dc00,d800|4:d800,d800,d800,d800",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn inlined_boolean_ranges_keep_signed_bounds_and_short_circuit_effects() {
    let out = run_ok(
        r#"
        "use strict";
        function upper(cp) { return cp >= 65 && cp <= 90; }
        function lower(cp) { return upper(cp) ? cp + 32 : cp; }
        function inside(n) { return 2000000001 > n && -2000000001 < n; }
        function sign(n) { return inside(n) ? 1 : -1; }
        let sum = 0;
        for (let i = 0; i < 2000; i++) {
            sum += lower(64 + i % 28);
            sum += sign(i & 1 ? 2000000001 : -2000000000);
        }
        console.log(sum, lower(64), lower(65), lower(90), lower(91));
        console.log(sign(-2147483648), sign(-2000000001), sign(-2000000000),
                    sign(2000000000), sign(2000000001), sign(2147483647));
        console.log(lower(89.5), lower(90.5), lower("65"), lower(NaN));
        let reads = 0;
        const skip = { valueOf() { if (++reads > 1) throw "unexpected"; return 64; } };
        console.log(lower(skip) === skip, reads);
        const signal = {};
        const fail = { valueOf() { if (++reads === 3) throw signal; return 65; } };
        try { lower(fail); }
        catch (e) { console.log(e === signal, reads); }
        "#,
    );
    assert_eq!(
        out,
        [
            "214328 64 97 122 91",
            "-1 -1 1 1 -1 -1",
            "121.5 90.5 6532 NaN",
            "true 1",
            "true 3",
        ]
    );
}

#[test]
fn step38_all_modes_answer_identically() {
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
        ("no_38a", &[("ZIPP_NO_OPT_RANGE_FOLD", "1")]),
        ("no_38c", &[("ZIPP_NO_OPT_STRCASE_PACKED_SWAR", "1")]),
        ("no_38d", &[("ZIPP_NO_CONCAT_INLINE_HOT", "1")]),
        (
            "all_off",
            &[
                ("ZIPP_NO_OPT_RANGE_FOLD", "1"),
                ("ZIPP_NO_OPT_STRCASE_PACKED_SWAR", "1"),
                ("ZIPP_NO_CONCAT_INLINE_HOT", "1"),
            ],
        ),
    ];
    for &(name, envs) in modes {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("step38_answers_as_node").arg("--nocapture");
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
