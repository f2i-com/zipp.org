//! Step 37 (`37A` `ZIPP_NO_OPT_RX_LIT_ELIDE`, `37B` `ZIPP_NO_OPT_SPLIT_DIRECT`):
//! - 37A: Tier O single-use non-escaping inline `NewRegExp` literal elision
//!   for `str.replace`, `str.match` (`Normal`, `BoolOnly`, `CountOnly`, `Spans`,
//!   and `slice_from`), `str.matchAll` (`CountOnly`), and `str.split`, backed by
//!   a 256-slot GC-rooted hidden main-realm `HeapObj::RegExp` vehicle cache
//!   (`Vm::regexp_lit_cache`). On any decline, either a fresh distinct `RegExp`
//!   is lazily materialized (`jit_materialize_regexp_lit`) so the hidden vehicle
//!   never leaks, or `CountOnly`/`Spans` bails to `NewRegExp`'s `ip`.
//! - 37B: Zero-`write_state` register-arg direct fast lane for
//!   `String.prototype.split(sep[, limit])` (`jit_str_split_direct_reg` and
//!   `jit_str_split_lit_reg`) across both captured `CallWithThis` and fused
//!   `CallMethod` call sites for pristine `RegExp` and primitive string
//!   separators.
//!
//! Expected output matches Node 24.19.0 across 13 execution modes.

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// 1. Chained inline replace (alternating cache slots), global/non-global, $1, Cons, Unicode, statics
function cleanText(s) {
  return s.replace(/^\s+/, "").replace(/\s+$/, "").replace(/\s+/g, " ").replace(/([a-z]+)=(\d+)/g, "$1:$2");
}
let repHits = 0;
let lastStat = "";
for (let i = 0; i < 400; i++) {
  const raw = (i % 4 === 0) ? "  alpha=12   beta=34  "
    : (i % 4 === 1) ? ("plain-" + "rope-" + i)
    : (i % 4 === 2) ? "  caf\u00e9=7   \u{1F600}=9  "
    : "nochange";
  const out = cleanText(raw);
  if (i % 4 === 0 && out === "alpha:12 beta:34") repHits++;
  if (i % 4 === 2 && out === "caf\u00e9=7 \u{1F600}=9") repHits++;
  if (i === 396) lastStat = RegExp.$1 + "/" + RegExp.$2;
}
// Callable replacer: 0-match fast path + matching fallback (materializes fresh RegExp)
function repFn(s, fn) {
  return s.replace(/[A-Z]+/g, fn);
}
let cbCalls = 0, cbOut = "";
for (let i = 0; i < 350; i++) {
  const s = (i % 10 === 0) ? "aBCdEF" : "abcdef";
  const r = repFn(s, (m) => { cbCalls++; return m.toLowerCase(); });
  if (i === 340) cbOut = r;
}
// Lone-surrogate inline regex literal (uncacheable exact-source slow path)
function repSur(s) {
  return s.replace(/\uD800/, "X");
}
let surHit = 0;
for (let i = 0; i < 350; i++) {
  if (repSur("a\uD800b") === "aXb" && repSur("abc") === "abc") surHit++;
}
log("37A_REPL:", repHits, lastStat, cbCalls, cbOut, surHit);

// 2. Match modes: Normal, BoolOnly, CountOnly, Spans, slice_from, matchAll CountOnly
function matchAllModes(s, pos) {
  const norm = s.match(/\d+/);
  const hasWord = s.match(/[a-z]+/) ? 1 : 0;
  const cnt = (s.match(/[a-z]+/g) ?? []).length;
  const sp = s.match(/([a-z]+)(\d+)/);
  const spStr = sp ? sp[1] + ":" + sp[2] : "-";
  const sl = s.slice(pos).match(/^([a-z]+)/);
  const slStr = sl ? sl[1] : "-";
  const maCnt = [...s.matchAll(/\d+/g)].length;
  return (norm ? norm[0] : "-") + "|" + hasWord + "|" + cnt + "|" + spStr + "|" + slStr + "|" + maCnt;
}
let mOk = 0, mSample = "";
for (let i = 0; i < 400; i++) {
  const s = (i % 2 === 0) ? "  foo42 bar99" : "123 456";
  const r = matchAllModes(s, 2);
  if (i % 2 === 0 && r === "42|1|2|foo:42|foo|2") mOk++;
  if (i % 2 === 1 && r === "123|0|0|-|-|2") mOk++;
  if (i === 398) mSample = r;
}
log("37A_MATCH:", mOk, mSample, matchAllModes("123 456", 2));

// 3. Split direct lane (37B) + elided inline regex literal (37A+37B)
function moveLines(s) {
  const chunks = s.split(/\r?\n|\r/g);
  return chunks.length + ":" + chunks[chunks.length - 1].length;
}
function splitLim(s, lim) {
  return s.split(/\s*,\s*/, lim).join("|");
}
const RE_SEMI = /\s*;\s*/;
function splitHoist(s) { return s.split(RE_SEMI).length; }
function splitStr(s, sep, lim) {
  return lim === undefined ? s.split(sep).join("/") : s.split(sep, lim).join("/");
}
function splitCaps(s) { return s.split(/(,)/).join("|"); }
let spLines = 0, spH = 0, spCapsOk = 0;
for (let i = 0; i < 400; i++) {
  const r0 = moveLines("hello world");
  const r1 = moveLines("a\nb\r\ncde\rfg");
  if (r0 === "1:11" && r1 === "4:2") spLines++;
  if (splitHoist("x ; y ; z") === 3 && splitHoist("solo") === 1) spH++;
  if (splitCaps("a,b,c") === "a|,|b|,|c") spCapsOk++;
}
const limRes = [
  splitLim("a, b , c, d", 2),
  splitLim("a, b , c", 0),
  splitLim("a, b , c", undefined),
  splitStr("p,q,r", ",", undefined),
  splitStr("p,q,r", ",", 2),
  splitStr("a\u{1F600}b", "", undefined).length,
  splitStr("ab" + "cd", ",", undefined),
].join(";");
// Limit valueOf throw + custom object receiver (must materialize fresh RegExp!)
let limErr = "";
try {
  splitLim("a,b", { valueOf() { throw new RangeError("bad-lim"); } });
} catch (e) {
  limErr = e.name + ":" + e.message;
}
function callSplitGeneric(o) { return o.split(/abc/i); }
const seenObjRe = new Set();
for (let i = 0; i < 350; i++) {
  if (i < 340) {
    if (callSplitGeneric("xABCy").length !== 2) throw new Error("split fail");
  } else {
    callSplitGeneric({
      split(r) {
        if (!(r instanceof RegExp) || r.source !== "abc" || r.flags !== "i") throw new Error("bad re");
        seenObjRe.add(r);
        return [];
      },
    });
  }
}
log("37B_SPLIT:", spLines, spH, spCapsOk, limRes, limErr, seenObjRe.size);

// 4. Prototype overrides: hidden vehicle must NEVER leak; every call gets a distinct RegExp
function protoRepl(s) { return s.replace(/xy/g, "Z"); }
function protoMatch(s) { return s.match(/xy/); }
function protoMatchBool(s) { return s.match(/xy/) ? "Y" : "N"; }
function protoMatchCnt(s) { return (s.match(/xy/g) ?? []).length; }
function protoSplit(s) { return s.split(/xy/); }
for (let i = 0; i < 350; i++) {
  protoRepl("axya");
  protoMatch("axya");
  protoMatchBool("axya");
  protoMatchCnt("axyxy");
  protoSplit("axya");
}
const origSymRepl = RegExp.prototype[Symbol.replace];
const origSymMatch = RegExp.prototype[Symbol.match];
const origSymSplit = RegExp.prototype[Symbol.split];
const seenR = new Set(), seenM = new Set(), seenS = new Set();
RegExp.prototype[Symbol.replace] = function (s, r) { seenR.add(this); return "R:" + this.source + ":" + r; };
RegExp.prototype[Symbol.match] = function () { seenM.add(this); return ["M:" + this.lastIndex, "extra"]; };
RegExp.prototype[Symbol.split] = function () { seenS.add(this); return ["S:" + this.source]; };
let ovR = "", ovM = "", ovMB = "", ovMC = 0, ovS = "";
for (let i = 0; i < 5; i++) {
  ovR = protoRepl("axya");
  ovM = protoMatch("axya")[0];
  ovMB = protoMatchBool("none");
  ovMC = protoMatchCnt("none");
  ovS = protoSplit("axya")[0];
}
RegExp.prototype[Symbol.replace] = origSymRepl;
RegExp.prototype[Symbol.match] = origSymMatch;
RegExp.prototype[Symbol.split] = origSymSplit;
// Restore check: fast path works again cleanly
const afterRestore = protoRepl("axya") + "|" + protoMatch("axya")[0] + "|" + protoMatchCnt("axyxy") + "|" + protoSplit("axya").join("+");
// Symbol.species override on split
const origSpecies = Object.getOwnPropertyDescriptor(RegExp, Symbol.species);
let speciesHit = 0;
Object.defineProperty(RegExp, Symbol.species, {
  configurable: true,
  get() { speciesHit++; return RegExp; },
});
const spSpec = protoSplit("1xy2xy3").length;
Object.defineProperty(RegExp, Symbol.species, origSpecies);
// String.prototype.split override for fused CallMethod `splitHoist`
const origStrSplit = String.prototype.split;
String.prototype.split = function () { return [1, 2, 3, 4, 5]; };
const ovHoist = splitHoist("a;b");
String.prototype.split = origStrSplit;
const restHoist = splitHoist("a;b");
// Non-callable Symbol.split throws TypeError
let symErr = "";
try {
  splitStr("a-b", { [Symbol.split]: 42 }, undefined);
} catch (e) {
  symErr = e.name;
}
log("37_PROTO:", seenR.size, seenM.size, seenS.size, ovR, ovM, ovMB, ovMC, ovS, afterRestore, speciesHit, spSpec, ovHoist, restHoist, symErr);
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step37_answers_as_node() {
    let expected: &[&str] = &[
        "37A_REPL: 200 beta/34 70 abcdef 350",
        "37A_MATCH: 400 42|1|2|foo:42|foo|2 123|0|0|-|-|2",
        "37B_SPLIT: 400 400 400 a|b;;a|b|c;p/q/r;p/q;7;abcd RangeError:bad-lim 10",
        "37_PROTO: 5 15 5 R:xy:Z M:0 Y 2 S:xy aZa|xy|2|a+a 1 3 5 2 TypeError",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn step37_all_modes_answer_identically() {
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
        ("no_37a", &[("ZIPP_NO_OPT_RX_LIT_ELIDE", "1")]),
        ("no_37b", &[("ZIPP_NO_OPT_SPLIT_DIRECT", "1")]),
        (
            "all_off",
            &[
                ("ZIPP_NO_OPT_RX_LIT_ELIDE", "1"),
                ("ZIPP_NO_OPT_SPLIT_DIRECT", "1"),
            ],
        ),
    ];
    for &(name, envs) in modes {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("step37_answers_as_node").arg("--nocapture");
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
