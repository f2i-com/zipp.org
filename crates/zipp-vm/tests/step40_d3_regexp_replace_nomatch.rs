//! Step 40 (`40B` `ZIPP_NO_OPT_D3_REGEXP_REPLACE_NOMATCH`):
//! Pure zero-GC, zero-mutation Tier O D3 admission of `Op::RegExpMethod`
//! (`Replace`, `argc == 2`, including elided literals) via `jit_d3_str_replace_nomatch`,
//! routing `SELF_CALL_DEOPT` to `d3_deopt_transient` so actual matches never
//! permanently taint callers (`unescapeCSS`-style helpers).
//!
//! Covers callable & string/`Cons` replacers, interleaved matches & no-matches,
//! Unicode case-folding (`\u017f`, `\u212a`) and surrogate pairs / lone surrogates,
//! `global` `lastIndex` reset (including `-0` -> `+0`), `sticky` `/y` & `/gy`,
//! non-global `lastIndex.valueOf()` coercion, non-writable `lastIndex` `TypeError`,
//! non-string replacer `toString()` side effects and `Symbol` `TypeError`,
//! Annex-B `RegExp.$1` preservation across 0-match calls, non-string receivers,
//! and own/prototype overrides (`exec`, `Symbol.replace`, `String.prototype.replace`).
//!
//! Expected output matches Node 24.19.0 across 12 execution modes.

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// 1. D3 callable replacer (unescapeCSS-style global prefilter + interleaved match/no-match)
const reEsc = /\\([\da-f]{1,6}\s?|(\s)|.)/gi;
let escCalls = 0;
function funesc(m, g1) {
  escCalls++;
  return g1 ? g1.trim() : m;
}
function unescapeCss(s) {
  return s.replace(reEsc, funesc);
}
// Warm >256 entries with no-match ASCII to promote unescapeCss to Tier O D3.
let okCnt = 0;
for (let i = 0; i < 300; i++) {
  const s = (i & 1) === 0 ? "article-heading" : "nav_item";
  if (unescapeCss(s) === s) okCnt++;
}
// Interleave real matches (transient deopt) with no-matches (must NOT taint permanently).
const m1 = unescapeCss("foo\\.bar\\:baz");
const nm1 = unescapeCss("plainSelector");
const m2 = unescapeCss("a\\20 b");
const nm2 = unescapeCss("");
for (let i = 0; i < 60; i++) {
  if (unescapeCss("section") === "section") okCnt++;
}
log("40B_CALL:", okCnt, escCalls, m1, nm1, m2, nm2.length);

// Elided regular expression and callback literals. The miss path may use a
// cached pattern, but overrides must see a fresh literal and callback.
function normalize(s) {
  return s.replace(/[-:]([a-z])/g, (_, c) => c.toUpperCase());
}
function forward(s) { return normalize(s); }
let inlineOK = 0;
for (let i = 0; i < 2000; ++i) {
  if (forward("plain_key") === "plain_key") ++inlineOK;
  if ((i % 10) === 0 && forward("data-id:a") === "dataIdA") ++inlineOK;
}
const protoReplace = RegExp.prototype[Symbol.replace];
let previous, previousFn;
RegExp.prototype[Symbol.replace] = function (s, fn) {
  const fresh = previous !== this && previousFn !== fn && this.lastIndex === 0;
  previous = this;
  previousFn = fn;
  this.lastIndex = 4;
  return fresh;
};
const once = forward("plain_key"), twice = forward("plain_key");
RegExp.prototype[Symbol.replace] = protoReplace;
log("40B_INLINE:", inlineOK, once, twice, forward("a-b:cd"), forward("π:x"));

// 2. D3 primitive string replacer (global literal, non-global AsciiPlan, Cons subject & replacer)
const reLit = /__XYZ__/g;
const reNg = /[-:]([a-z])/;
function repLit(s, r) {
  return s.replace(reLit, r);
}
function repNg(s, r) {
  return s.replace(reNg, r);
}
let strOk = 0;
for (let i = 0; i < 300; i++) {
  const s = (i & 1) === 0 ? "hello_world_012345" : "abcdef";
  if (repLit(s, "Q") === s) strOk++;
  if (repNg(s, "Z") === s) strOk++;
}
const consSubj = "prefix_part_one_" + "suffix_part_two_" + okCnt;
const consHit = "prefix_" + "__XYZ__" + "_end";
const consRepl = "[" + "REPL" + "]";
log(
  "40B_STR:",
  strOk,
  repLit(consSubj, consRepl) === consSubj,
  repLit(consHit, consRepl),
  repNg("foo-bar-baz", "[$1]"),
  repNg("foo_bar", "$&")
);

// 3. Non-ASCII, Unicode case folding (\u017f long s, \u212a Kelvin K), surrogates
const reS = /s/giu;
const reK = /k/giu;
function repS(s) { return s.replace(reS, "!"); }
function repK(s) { return s.replace(reK, "!"); }
for (let i = 0; i < 280; i++) {
  repS("abcd");
  repK("abcd");
}
const u1 = repS("a\u017fb");
const u2 = repK("a\u212ab");
const u3 = repS("caf\u00e9\u{1F600}");
const lone = "x\uD800y";
const u4 = repLit(lone, "Z");
log("40B_UNI:", u1, u2, u3.length, u4.charCodeAt(1).toString(16));

// 4. lastIndex semantics: global reset to +0 (from 5, from -0), sticky, object valueOf on non-global
const reG = /zzz/g;
function repG(s) { return s.replace(reG, "!"); }
for (let i = 0; i < 280; i++) repG("hello");
reG.lastIndex = 5;
const gOut = repG("hello");
const gLiAfter5 = reG.lastIndex;
reG.lastIndex = -0;
repG("hello");
const gLiPosZero = Object.is(reG.lastIndex, 0);

const reY = /foo/y;
const reGY = /foo/gy;
function repY(s) { return s.replace(reY, "X"); }
function repGY(s) { return s.replace(reGY, "X"); }
for (let i = 0; i < 280; i++) {
  reY.lastIndex = 0;
  repY("bar");
  reGY.lastIndex = 0;
  repGY("bar");
}
reY.lastIndex = 3;
const yHit = repY("xxxfooyyy");
const yLiHit = reY.lastIndex;
reY.lastIndex = 1;
const yMiss = repY("xxxfooyyy");
const yLiMiss = reY.lastIndex;
reGY.lastIndex = 4;
const gyOut = repGY("foofoobar");
const gyLi = reGY.lastIndex;

// Non-global lastIndex with valueOf hook (ES2024 RegExpBuiltinExec step 5: ToLength runs)
const reNgLi = /zzz/;
function repNgLi(s) { return s.replace(reNgLi, "!"); }
for (let i = 0; i < 280; i++) repNgLi("abc");
let liVoCalls = 0;
reNgLi.lastIndex = { valueOf() { liVoCalls++; return 0; } };
const ngLiOut = repNgLi("abc");
reNgLi.lastIndex = 0;

// Non-writable lastIndex on global regex must throw TypeError even when lastIndex === 0 and 0 matches
const reRo = /zzz/g;
function repRo(s) { return s.replace(reRo, "!"); }
for (let i = 0; i < 280; i++) repRo("abc");
Object.defineProperty(reRo, "lastIndex", { value: 0, writable: false });
let roErr = "none";
try { repRo("abc"); } catch (e) { roErr = e.name; }

log(
  "40B_LI:",
  gOut, gLiAfter5, gLiPosZero,
  yHit, yLiHit, yMiss, yLiMiss,
  gyOut, gyLi,
  ngLiOut, liVoCalls,
  roErr
);

// 5. Non-string non-callable replacer ToString side effects & Symbol throw (even on 0 matches)
let tsHits = 0;
const replObj = { toString() { tsHits++; return "OBJ"; } };
const objOut = repLit("nomatch", replObj);
const numOut = repLit("nomatch", 42);
const numHit = repLit("a__XYZ__b", 42);
let symErr = "none";
try { repLit("nomatch", Symbol("s")); } catch (e) { symErr = e.name; }
log("40B_REPL:", objOut, tsHits, numOut, numHit, symErr);

// 6. Annex-B statics preserved on 0-match D3 calls, updated on match
/(seed)/.exec("seed");
const stBefore = RegExp.$1;
repLit("no_hit_here", "X");
unescapeCss("plain");
const stAfterNoMatch = RegExp.$1;
repNg("ab-cd", "$1");
const stAfterMatch = RegExp.$1;
log("40B_STAT:", stBefore, stAfterNoMatch, stAfterMatch);

// 7. Non-string receiver & monkey-patch / own-property overrides
const customRecv = { replace(r, f) { return "custom:" + typeof f; } };
const boxStr = new String("plain");
const rCustom = unescapeCss(customRecv);
const rBox = unescapeCss(boxStr);

const reOwnExec = /zzz/g;
function repOwnExec(s) { return s.replace(reOwnExec, "X"); }
for (let i = 0; i < 280; i++) repOwnExec("abc");
let ownExecHits = 0;
reOwnExec.exec = function () { ownExecHits++; return null; };
repOwnExec("abc");

const reOwnSym = /zzz/g;
function repOwnSym(s) { return s.replace(reOwnSym, "X"); }
for (let i = 0; i < 280; i++) repOwnSym("abc");
reOwnSym[Symbol.replace] = () => "sym_override";
const ownSymOut = repOwnSym("abc");

const origReplace = String.prototype.replace;
String.prototype.replace = function () { return "proto_override"; };
const protoOut = repLit("abc", "X");
String.prototype.replace = origReplace;
const restoredOut = repLit("abc", "X");
log("40B_OV:", rCustom, rBox, ownExecHits, ownSymOut, protoOut, restoredOut);
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step40_answers_as_node() {
    let expected: &[&str] = &[
        "40B_CALL: 360 3 foo.bar:baz plainSelector a20b 0",
        "40B_INLINE: 2200 true true aBCd πX",
        "40B_STR: 600 true prefix_[REPL]_end foo[b]ar-baz foo_bar",
        "40B_UNI: a!b a!b 6 d800",
        "40B_LI: hello 0 true xxxXyyy 6 xxxfooyyy 0 XXbar 0 abc 1 TypeError",
        "40B_REPL: nomatch 1 nomatch a42b TypeError",
        "40B_STAT: seed seed c",
        "40B_OV: custom:function plain 1 sym_override proto_override abc",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn step40_all_modes_answer_identically() {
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
        ("no_40b", &[("ZIPP_NO_OPT_D3_REGEXP_REPLACE_NOMATCH", "1")]),
        ("no_rx_direct", &[("ZIPP_NO_STRING_REGEXP_CALL_DIRECT", "1")]),
    ];
    for &(name, envs) in modes {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("step40_answers_as_node").arg("--nocapture");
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
