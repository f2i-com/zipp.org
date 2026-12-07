//! Step 35 (`35A` `ZIPP_NO_CONCAT_INLINE_INPLACE`, `35B` `ZIPP_NO_SLICE_REPLACE_INPLACE`,
//! plus `#[inline]` + `#[cold] #[inline(never)]` miss split on
//! `Vm::alloc_single_side_table_map`):
//! - 35A: Fill `<= STR_INLINE_CAP` (23-byte) flat well-formed concatenations directly
//!   into recycled `self.objs[idx]` slots (`alloc_concat_inline_settled`), with a
//!   1-byte ASCII append fast branch when `right < 128`, handling `left == right`
//!   aliasing, multi-byte UTF-8, astral code points (`STR_MEMO_HAS_SURROGATE`),
//!   and lone-surrogate seam canonicalization fallback.
//! - 35B: Reuse `INTERN_PAD2_START` (`"00".."99"`), `packed_ascii_hit` (`2..=8` B),
//!   and `alloc_ascii_piece_settled` (`9..=23` B) in `slice_str_units` (and
//!   `packed_ascii_hit` in `known_ascii_slice_value`), plus direct `ascii_slice_value`
//!   for empty prefix/suffix deletion in `regex_replace_ascii_inner` with exact
//!   legacy `RegExp` static updates.
//! - Side-table single-key map cache split: hit & miss paths for array/function
//!   own properties, element keys, and symbol keys.
//!
//! Expected output matches Node 24.19.0 across 13 execution modes.

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// ── 35A: in-place inline string concat ──────────────────────────────────────
function pushChars(n) {
  let s = "";
  for (let i = 0; i < n; i++) s += String.fromCharCode(97 + (i % 26));
  return s;
}
function joinPair(a, b) {
  return a + b;
}
function selfDouble(s) {
  return s + s;
}

let pushOk = 0;
for (let r = 0; r < 40; r++) {
  let all = true;
  for (let n = 0; n <= 30; n++) {
    const s = pushChars(n);
    if (s.length !== n) all = false;
    if (n > 0 && s.charCodeAt(n - 1) !== 97 + ((n - 1) % 26)) all = false;
  }
  if (all) pushOk++;
}

// Self-concat aliasing (`left == right`) across inline boundary (1..=14 -> 2..=28 bytes).
let dblOk = 0;
for (let r = 0; r < 60; r++) {
  let all = true;
  for (let n = 0; n <= 14; n++) {
    const base = pushChars(n);
    const d = selfDouble(base);
    if (d.length !== n * 2 || d.slice(0, n) !== base || d.slice(n) !== base) all = false;
  }
  if (all) dblOk++;
}

// All `(al, bl)` length combinations around `STR_INLINE_CAP` = 23 bytes,
// exercising 1/2/4/8/16-byte overlapping word copies.
let gridOk = 0;
for (let al = 0; al <= 24; al++) {
  const a = "ABCDEFGHIJKLMNOPQRSTUVWX".slice(0, al);
  for (let bl = 0; bl <= 24 - al + 2; bl++) {
    const b = "0123456789abcdefghijklmnop".slice(0, bl);
    const c = joinPair(a, b);
    if (c.length === al + bl && c.startsWith(a) && c.endsWith(b)) gridOk++;
  }
}

// Non-ASCII BMP (2-byte / 3-byte UTF-8) + 1-byte ASCII append + astral surrogate pairs
// (`STR_MEMO_HAS_SURROGATE` preservation) + lone-surrogate seam canonicalization.
let uOk = 0;
for (let i = 0; i < 120; i++) {
  const bmp1 = joinPair("caf\u00e9", "!");        // 5+1 = 6 B, 5 units
  const bmp2 = joinPair("\u65e5\u672c\u8a9e", "x"); // 9+1 = 10 B, 4 units
  const bmp23 = joinPair("\u65e5\u672c\u8a9e\u65e5\u672c\u8a9e\u65e5", "ab"); // 21+2 = 23 B, 9 units
  const bmp24 = joinPair("\u65e5\u672c\u8a9e\u65e5\u672c\u8a9e\u65e5", "abc"); // 21+3 = 24 B, 10 units
  const ast1 = joinPair("\u{1F600}", "a");        // 4+1 = 5 B, 3 UTF-16 units
  const ast2 = joinPair("hi", "\u{1F680}");       // 2+4 = 6 B, 4 UTF-16 units
  const astDbl = selfDouble("\u{1F600}!");        // 5+5 = 10 B, 6 UTF-16 units
  const seam = joinPair("\uD83D", "\uDE00");      // lone surrogate pair joins -> U+1F600
  const loneTail = joinPair("abc", "\uD800");     // lone high surrogate stays lone
  if (
    bmp1 === "caf\u00e9!" && bmp1.length === 5 &&
    bmp2 === "\u65e5\u672c\u8a9ex" && bmp2.length === 4 &&
    bmp23.length === 9 && bmp23.charCodeAt(8) === 98 &&
    bmp24.length === 10 && bmp24.charCodeAt(9) === 99 &&
    ast1.length === 3 && ast1.codePointAt(0) === 0x1F600 && ast1.charCodeAt(2) === 97 &&
    ast2.length === 4 && ast2.codePointAt(2) === 0x1F680 &&
    astDbl.length === 6 && astDbl.codePointAt(3) === 0x1F600 &&
    seam === "\u{1F600}" && seam.length === 2 && seam.codePointAt(0) === 0x1F600 &&
    loneTail.length === 4 && loneTail.charCodeAt(3) === 0xD800
  ) {
    uOk++;
  }
}
log("35A_CONCAT:", pushOk, dblOk, gridOk, uOk);

// ── 35B-1: slice / substring interned digits, packed_ascii_hit, inline pieces ─
function hotSlice(s, a, b) {
  return s.slice(a, b);
}
function hotSubstr(s, a, b) {
  return s.substring(a, b);
}
const src = "00_07_42_99_alpha_beta_gamma_0123456789abcdefghijklmno_tail";
let sliceOk = 0;
for (let i = 0; i < 300; i++) {
  const d0 = hotSlice(src, 0, 2);
  const d1 = hotSlice(src, 3, 5);
  const d2 = hotSubstr(src, 6, 8);
  const d3 = hotSubstr(src, 9, 11);
  const p5 = hotSlice(src, 12, 17);   // "alpha" (5 B packed hit)
  const p4 = hotSubstr(src, 18, 22);  // "beta" (4 B packed hit)
  const p8 = hotSlice(src, 29, 37);   // "01234567" (8 B packed boundary)
  const i9 = hotSlice(src, 29, 38);   // "012345678" (9 B inline piece)
  const i16 = hotSlice(src, 29, 45);  // 16 B inline piece
  const i23 = hotSlice(src, 29, 52);  // 23 B inline piece boundary
  const h24 = hotSlice(src, 29, 53);  // 24 B pooled heap string
  const empty = hotSlice(src, 5, 5);
  const whole = hotSlice(src, 0, src.length);
  const single = hotSlice(src, 12, 13);
  if (
    d0 === "00" && d1 === "07" && d2 === "42" && d3 === "99" &&
    p5 === "alpha" && p4 === "beta" && p8 === "01234567" &&
    i9 === "012345678" && i16 === "0123456789abcdef" &&
    i23 === "0123456789abcdefghijklm" && h24 === "0123456789abcdefghijklmn" &&
    empty === "" && whole === src && single === "a"
  ) {
    sliceOk++;
  }
}

// Mixed UTF-8 + ASCII match/slice (`known_ascii_slice_value` packed hit path).
const mixed = "caf\u00e9 foo bar baz \u65e5\u672c alpha 42";
const wordRe = /[a-z0-9]+/g;
let mixedOk = 0;
for (let i = 0; i < 200; i++) {
  const m = mixed.match(wordRe);
  if (m && m.join(",") === "caf,foo,bar,baz,alpha,42") mixedOk++;
}
log("35B_SLICE:", sliceOk, mixedOk);

// ── 35B-2: pure prefix/suffix empty regex deletion + legacy RegExp statics ──
function trimLead(s) { return s.replace(/^\s+/, ""); }
function trimTrail(s) { return s.replace(/\s+$/, ""); }
function trimTrailG(s) { return s.replace(/\s+$/g, ""); }
function stripPrefixLit(s) { return s.replace(/^pre_/, ""); }
function stripSuffixLit(s) { return s.replace(/_suf$/g, ""); }

let repOk = 0;
for (let i = 0; i < 300; i++) {
  const a = trimLead("   hello world");
  const b = trimTrail("hello world   ");
  const c = trimTrailG("short  ");
  const d = trimLead("   ");          // full match -> ""
  const e = trimTrailG("   ");        // global full match -> ""
  const f = trimLead("clean");        // no match -> identity
  const g = stripPrefixLit("pre_42"); // -> "42" (interned pad2)
  const h = stripSuffixLit("alpha_suf"); // -> "alpha" (packed hit)
  const z1 = "abc".replace(/^/g, ""); // zero-width start global
  const z2 = "abc".replace(/$/g, ""); // zero-width end global
  const mid = "a   b   c".replace(/\s+/g, ""); // global non-suffix must delete ALL
  const mid1 = "   a   b".replace(/\s+/g, ""); // global leading + middle must delete ALL
  if (
    a === "hello world" && b === "hello world" && c === "short" &&
    d === "" && e === "" && f === "clean" &&
    g === "42" && h === "alpha" &&
    z1 === "abc" && z2 === "abc" &&
    mid === "abc" && mid1 === "ab"
  ) {
    repOk++;
  }
}

// Verify legacy RegExp static properties after pure prefix/suffix empty replacement.
"   hello".replace(/^\s+/, "");
const stLead = [RegExp.input, RegExp.lastMatch, RegExp.leftContext, RegExp.rightContext].join("|");
"world\t\n".replace(/\s+$/g, "");
const stTrail = [RegExp.lastMatch.length, RegExp.leftContext, RegExp.rightContext].join("|");
"only".replace(/^only$/g, "");
const stFull = [RegExp.lastMatch, RegExp.leftContext, RegExp.rightContext].join("|");
log("35B_REPLACE:", repOk, JSON.stringify(stLead), JSON.stringify(stTrail), JSON.stringify(stFull));

// ── Side-table single-key map (`alloc_single_side_table_map` hit/miss split) ─
let sideOk = 0;
const sym = Symbol("k");
for (let i = 0; i < 250; i++) {
  const a = [1, 2];
  a.tag = "t" + (i & 3);
  const f = function () { return i; };
  f.meta = i * 2;
  const b = [];
  b["k" + (i & 15)] = i;
  const c = [];
  c[sym] = i + 1;
  if (a.tag === "t" + (i & 3) && f.meta === i * 2 && b["k" + (i & 15)] === i && c[sym] === i + 1) {
    sideOk++;
  }
}
log("35_SIDE:", sideOk);
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step35_answers_as_node() {
    let expected: &[&str] = &[
        "35A_CONCAT: 40 60 375 120",
        "35B_SLICE: 300 200",
        "35B_REPLACE: 300 \"   hello|   ||hello\" \"2|world|\" \"only||\"",
        "35_SIDE: 250",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn step35_all_modes_answer_identically() {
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
        ("no_small_cons", &[("ZIPP_NO_SMALL_CONS_CONCAT", "1")]),
        ("no_35a", &[("ZIPP_NO_CONCAT_INLINE_INPLACE", "1")]),
        ("no_35b", &[("ZIPP_NO_SLICE_REPLACE_INPLACE", "1")]),
        (
            "all_off",
            &[
                ("ZIPP_NO_CONCAT_INLINE_INPLACE", "1"),
                ("ZIPP_NO_SLICE_REPLACE_INPLACE", "1"),
            ],
        ),
    ];
    for &(name, envs) in modes {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("step35_answers_as_node").arg("--nocapture");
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
