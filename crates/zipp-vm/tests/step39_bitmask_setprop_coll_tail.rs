//! Step 39 (`39A` `ZIPP_NO_OPT_BITMASK_FOLD`, `39B` `ZIPP_NO_OPT_PARTIAL_INLINE_SETPROP`,
//! `39C` `ZIPP_NO_COLL_MEMO_STR_LONG`, `39D` `ZIPP_NO_OPT_D3_MUT_TAIL_JMP`):
//! - 39A: Tier O 64-bit integer equality bitmask folding (`Op::InBitmaskI`) over dense
//!   `<= 63` signed spans for both `Rep::I32` and `Rep::Tagged` (exact IEEE-754 `f64`
//!   parity including `-0.0`, `NaN`, `±Infinity`, `i32::MIN` overflow rejection).
//! - 39B: Partial-inline admission of terminal single-shape writable `Instr::SetProp`
//!   (at caller tail sites or non-D3 callers so pure acyclic D3 callers are not demoted)
//!   plus side-effect-free `Op::AddStrPure` (`jit_d3_str_concat`) for string `+`.
//! - 39C: Frozen `>8B` / non-ASCII flat `HeapObj::Str` keys in `Vm::coll_lookup_memo`
//!   (`s.freeze_shared()` prevents stale hits after `StrAppendInPlace`; version-tagged
//!   `key_b = version | (1 << 32)` disjoint from packed ASCII and object/int keys).
//! - 39D: Zero-frame tail-call jumps for unmutated `CommitTailMut` D3 bodies (both value
//!   and proven-`undefined` `class_read` void callees) plus `CROSS_DYN_D3_SWITCH` so cold
//!   switch-arm tail-callee deopts do not collateral-taint switch dispatchers.
//!
//! Expected output matches Node 24.19.0 across 15 execution modes.

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// 1. 39A: Op::InBitmaskI (I32 + Tagged, direct branch + Phi + != AND-chain + span 63/64 + IEEE-754)
function isWsI32(c) {
  c = c | 0;
  if (c === 32 || c === 9 || c === 10 || c === 12 || c === 13) return 1;
  return 0;
}
function isWsPhiI32(c) {
  c = c | 0;
  return c === 32 || c === 10 || c === 9 || c === 12;
}
function notWsI32(c) {
  c = c | 0;
  return c !== 9 && c !== 10 && c !== 12 && c !== 32 ? 1 : 0;
}
function span63I32(c) {
  c = c | 0;
  return c === -5 || c === -1 || c === 0 || c === 2 || c === 58 ? 1 : 0;
}
function span64I32(c) {
  c = c | 0;
  return c === 0 || c === 1 || c === 64 ? 1 : 0;
}
function minEdgeI32(c) {
  c = c | 0;
  return c === -2147483648 || c === -2147483647 || c === -2147483585 ? 1 : 0;
}
function maxEdgeI32(c) {
  c = c | 0;
  return c === 2147483584 || c === 2147483646 || c === 2147483647 ? 1 : 0;
}
function isWsTag(c) {
  if (c === 32 || c === 10 || c === 9 || c === 12) return 1;
  return 0;
}
function isWsTagPhi(c) {
  return c === 32 || c === 9 || c === 10 || c === 12 || c === 13;
}
function crossZeroTag(c) {
  return c === -5 || c === -1 || c === 0 || c === 2 || c === 58 ? 1 : 0;
}
function minEdgeTag(c) {
  return c === -2147483648 || c === -2147483647 || c === -2147483600 ? 1 : 0;
}
function notWsTag(c) {
  return c !== 9 && c !== 10 && c !== 12 && c !== 32 ? 1 : 0;
}

const i32Vals = [
  -2147483648, -2147483647, -2147483646, -2147483600, -2147483586, -2147483585, -2147483584,
  -6, -5, -4, -2, -1, 0, 1, 2, 3, 8, 9, 10, 11, 12, 13, 14, 31, 32, 33, 57, 58, 59, 63, 64, 65,
  2147483583, 2147483584, 2147483645, 2147483646, 2147483647,
];
let mHash = 0;
for (let it = 0; it < 400; it++) {
  let h = 0;
  for (let i = 0; i < i32Vals.length; i++) {
    const v = i32Vals[i];
    const b =
      isWsI32(v) +
      (isWsPhiI32(v) ? 2 : 0) +
      notWsI32(v) * 4 +
      span63I32(v) * 8 +
      span64I32(v) * 16 +
      minEdgeI32(v) * 32 +
      maxEdgeI32(v) * 64;
    h = (h + b * (i + 1)) | 0;
  }
  mHash = (mHash + h) | 0;
}
// Warm tagged helpers with ints first, then probe floats, -0, NaN, Inf, overflow, non-numbers.
let tWarm = 0;
for (let it = 0; it < 400; it++) {
  const v = i32Vals[it % i32Vals.length];
  tWarm += isWsTag(v) + (isWsTagPhi(v) ? 1 : 0) + crossZeroTag(v) + minEdgeTag(v) + notWsTag(v);
}
const tagEdges = [
  32, 32.0, 32.5, 9, 9.0, 10, 12, 13, 0, -0.0, 0.0, -5, -5.0, -5.1, 58, 58.0, 59,
  -2147483648, -2147483648.0, -2147483649.0, 2147483648.0, 4294967305.0,
  NaN, Infinity, -Infinity, true, false, null, undefined, "32", "9", "0", 32n, {}, [9],
];
const tagSig = [
  tagEdges.map(isWsTag).join(""),
  tagEdges.map((v) => (isWsTagPhi(v) ? "1" : "0")).join(""),
  tagEdges.map(crossZeroTag).join(""),
  tagEdges.map(minEdgeTag).join(""),
  tagEdges.map(notWsTag).join(""),
].join("|");
log("39A_MASK:", mHash, tWarm, tagSig);

// 2. 39B: OPT_PARTIAL_INLINE_SETPROP + AddStrPure
class MiniTok {
  constructor() {
    this.tok = null;
    this.created = 0;
    this.emitted = 0;
  }
  _create(kind, ch) {
    this.created++;
    this.tok = { kind, chars: ch };
  }
  _flush() {
    this.emitted++;
    this.tok = null;
  }
  _appendChar(kind, ch) {
    if (this.tok !== null && this.tok.kind === kind) {
      this.tok.chars = this.tok.chars + ch;
      return;
    }
    if (this.tok !== null) {
      this._flush();
    }
    this._create(kind, ch);
  }
  emitCp(cp) {
    const kind = cp === 32 || cp === 10 || cp === 9 || cp === 12 ? 1 : 2;
    this._appendChar(kind, String.fromCodePoint(cp));
  }
  emitRaw(kind, val) {
    this._appendChar(kind, val);
  }
}
const mt = new MiniTok();
const sample = "hi a\tb\nc\f\u00e9\u2615";
let tokLens = 0;
for (let it = 0; it < 35; it++) {
  mt.tok = null;
  for (let i = 0; i < sample.length; i++) {
    mt.emitCp(sample.charCodeAt(i));
  }
  tokLens += mt.tok.chars.length;
}
// Surrogate pair concat via AddStrPure
mt.tok = { kind: 2, chars: "\uD800" };
mt.emitRaw(2, "\uDC00");
const surHex = mt.tok.chars.length + ":" + mt.tok.chars.charCodeAt(0).toString(16) + "," + mt.tok.chars.charCodeAt(1).toString(16);

// Shape mismatch
mt.tok = { extra: 99, kind: 2, chars: "ab" };
mt.emitCp(99);
const shapeRes = mt.tok.chars + ":" + mt.tok.extra;

// Frozen object -> strict TypeError, unchanged
const frozenTok = Object.freeze({ kind: 2, chars: "orig" });
mt.tok = frozenTok;
let freezeErr = "none";
try {
  mt.emitCp(120);
} catch (e) {
  freezeErr = e.name;
}

// Non-writable own property -> strict TypeError, unchanged
const nwTok = { kind: 2, chars: "keep" };
Object.defineProperty(nwTok, "chars", { value: "keep", writable: false });
mt.tok = nwTok;
let nwErr = "none";
try {
  mt.emitCp(121);
} catch (e) {
  nwErr = e.name;
}

// Sloppy non-writable own property -> silent no-op, unchanged
const sloppySet = new Function("o", "ch", `
  function inner(t, c) {
    if (t.kind === 2) { t.chars = t.chars + c; return; }
    t.other();
  }
  function outer(t, c) { inner(t, c); }
  const good = { kind: 2, chars: "" };
  for (let i = 0; i < 400; i++) {
    good.chars = "a";
    outer(good, "b");
  }
  outer(o, ch);
  return good.chars + "|" + o.chars;
`);
const sloppyTarget = { kind: 2, chars: "stay" };
Object.defineProperty(sloppyTarget, "chars", { value: "stay", writable: false });
const sloppyRes = sloppySet(sloppyTarget, "z");

// Prototype setter override (no own `chars`)
const setterLog = [];
const setterProto = {
  get chars() { return "P:"; },
  set chars(v) { setterLog.push(v); },
};
const setterTok = Object.create(setterProto);
setterTok.kind = 2;
mt.tok = setterTok;
mt.emitCp(65);

// AddStrPure non-string operand: valueOf/toString MUST fire exactly once!
let hookCalls = 0;
const hooked = {
  toString() { hookCalls++; return "_HOOK"; },
  valueOf() { hookCalls++; return "_VAL"; },
};
mt.tok = { kind: 2, chars: "pre" };
mt.emitRaw(2, hooked);
const hookRes = mt.tok.chars + ":" + hookCalls;

let lhsHooks = 0;
const lhsObj = { valueOf() { lhsHooks++; return 40; } };
mt.tok = { kind: 2, chars: lhsObj };
mt.emitRaw(2, 2);
const lhsRes = mt.tok.chars + ":" + lhsHooks;

// Non-tail loop caller (like parseSelector -> addTraversal)
function runLoopCaller() {
  const coldHits = [];
  function coldFn() { coldHits.push(1); }
  function setLast(node, kind) {
    if (node.ok) {
      node.type = kind;
      return;
    }
    coldFn();
  }
  const nodes = [];
  for (let i = 0; i < 6; i++) nodes.push({ ok: true, type: "init" });
  for (let it = 0; it < 400; it++) {
    for (let i = 0; i < nodes.length; i++) {
      setLast(nodes[i], (i & 1) ? "child" : "desc");
    }
  }
  setLast({ ok: false, type: "x" }, "y");
  return nodes.map((n) => n.type).join(",") + "|" + coldHits.length;
}
log(
  "39B_SET:",
  tokLens, mt.created, mt.emitted, surHex, shapeRes,
  freezeErr + ":" + frozenTok.chars,
  nwErr + ":" + nwTok.chars,
  sloppyRes,
  setterLog.join(","),
  hookRes,
  lhsRes,
  runLoopCaller(),
);

// 3. 39C: COLL_MEMO_STR_LONG (>8B ASCII, non-ASCII, freeze_shared on StrAppendInPlace, mutation, GC)
const m = new Map([
  ["blockquote", 11],
  ["paragraph", 22],
  ["inlineCode", 33],
  ["heading_level_1", 44],
  ["caf\u00e9_r\u00e9sum\u00e9", 55],
  ["\u65e5\u672c\u8a9e\u30c6\u30b9\u30c8", 66],
  ["a\u{1F600}emoji_long", 77],
  ["caf\u00e9", 88],
  ["abcdefghi\0a", 99],
  ["abcdefghi\0b", 101],
  ["div", 7],
]);
const s = new Set([
  "blockquote", "paragraph", "caf\u00e9_r\u00e9sum\u00e9", "abcdefghi\0a", "span",
]);
function lookupSum(keys) {
  let acc = 0;
  for (let i = 0; i < keys.length; i++) {
    const k = keys[i];
    const v = m.get(k);
    if (v !== undefined) acc += v;
    if (m.has(k)) acc += 1;
    if (s.has(k)) acc += 2;
  }
  return acc;
}
const kList = [
  "blockquote", "paragraph", "inlineCode", "heading_level_1", "missing_long_key",
  "caf\u00e9_r\u00e9sum\u00e9", "\u65e5\u672c\u8a9e\u30c6\u30b9\u30c8", "a\u{1F600}emoji_long",
  "caf\u00e9", "abcdefghi\0a", "abcdefghi\0b", "div", "span", "missing_short",
];
let collAcc = 0;
for (let it = 0; it < 400; it++) collAcc += lookupSum(kList);

// Distinct heap slot with equal text
const freshBq = ["block", "quote"].join("");
const freshHit = m.get(freshBq) + ":" + m.has(freshBq) + ":" + s.has(freshBq);

// StrAppendInPlace AFTER memoizing a >8B string (proves freeze_shared blocks stale hit!)
let growOk = 0;
for (let it = 0; it < 80; it++) {
  let g = "block";
  g += "quote";
  const a = m.get(g);
  const b = s.has(g);
  g += "_mutated_suffix";
  const c = m.get(g);
  const d = s.has(g);
  if (a === 11 && b === true && c === undefined && d === false) growOk++;
}

// Collection mutation + GC slot recycling churn
m.set("blockquote", 111);
const afterSet = m.get("blockquote");
m.delete("paragraph");
s.delete("blockquote");
const afterDel = String(m.get("paragraph")) + ":" + m.has("paragraph") + ":" + s.has("blockquote");
let churnHit = 0;
for (let i = 0; i < 80; i++) {
  const tmp = "ephemeral_long_key_" + i;
  if (m.has(tmp)) churnHit++;
}
const afterChurn = m.get("blockquote") + ":" + m.get("caf\u00e9_r\u00e9sum\u00e9") + ":" + m.get("abcdefghi\0b");
m.clear();
const afterClear = String(m.get("blockquote")) + ":" + m.has("caf\u00e9_r\u00e9sum\u00e9");
log("39C_COLL:", collAcc, freshHit, growOk, afterSet, afterDel, churnHit, afterChurn, afterClear);

// 4. 39D: OPT_D3_MUT_TAIL_JMP + CROSS_DYN_D3_SWITCH
class StateMach {
  constructor() {
    this.state = 0;
    this.acc = 0;
    this.cold = 0;
  }
  emit(x) {
    this.acc = (this.acc + x) | 0;
  }
  stateHot(x) {
    if (x === 999) {
      this.state = 2;
      return;
    }
    this.emit(x);
  }
  stateVal(x) {
    this.acc = (this.acc + x * 2) | 0;
    return this.acc;
  }
  stateCold(x) {
    // Non-D3 cold op inside switch arm to verify CROSS_DYN_D3_SWITCH keeps dispatch sound.
    this.cold += ({ v: x }).v;
    this.state = 0;
  }
  dispatchVoid(x) {
    switch (this.state) {
      case 0:
        this.stateHot(x);
        return;
      case 1:
        this.emit(x + 1);
        return;
      default:
        this.stateCold(x);
        return;
    }
  }
  dispatchVal(x) {
    if (x < 0) return this.stateVal(-x);
    return this.stateVal(x);
  }
  mutBeforeCall(x) {
    this.acc = (this.acc + 10) | 0;
    this.stateCold(x);
  }
  rec(n) {
    if (n <= 0) return this.stateVal(1);
    return this.rec(n - 1);
  }
  inf(n) {
    this.acc = (this.acc + 0) | 0;
    return this.inf(n + 1);
  }
  infUnmut(n) {
    if (n < 0) {
      this.acc = 1;
      return 0;
    }
    return this.infUnmut(n + 1);
  }
}
const sm = new StateMach();
let voidUndef = 0;
for (let i = 0; i < 600; i++) {
  const rv = sm.dispatchVoid(i === 350 ? 999 : (i & 7));
  if (rv === undefined) voidUndef++;
}
let valLast = 0;
for (let i = 0; i < 400; i++) {
  valLast = sm.dispatchVal((i & 1) ? -3 : 5);
}
// Subclass override returning 42 on void callee -> caller MUST still return undefined!
class SubMach extends StateMach {
  emit(x) {
    this.acc = (this.acc + x * 10) | 0;
    return 42;
  }
}
const sub = new SubMach();
const subRv = sub.dispatchVoid(3);
// Own-property override returning 77 on void callee -> caller MUST still return undefined!
const own = new StateMach();
own.stateHot = function (x) { this.acc += x * 100; return 77; };
const ownRv = own.dispatchVoid(2);
// Mutated-before-call deopt must apply `this.acc += 10` exactly once
const mb = new StateMach();
for (let i = 0; i < 270; i++) mb.mutBeforeCall(1);
// Deep unmutated d3-mut tail recursion must throw RangeError (via d3_tail_budget)
let stackErr = "none";
try {
  sm.infUnmut(1);
} catch (e) {
  stackErr = e.name;
}
log(
  "39D_TAIL:",
  voidUndef, sm.acc, sm.cold, valLast,
  String(subRv) + ":" + sub.acc,
  String(ownRv) + ":" + own.acc,
  mb.acc + ":" + mb.cold,
  stackErr,
);
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step39_answers_as_node() {
    let expected: &[&str] = &[
        "39A_MASK: 4572400 543 11011110000000000000000000000000000|11011111000000000000000000000000000|00000000111110110000000000000000000|00000000000000000110000000000000000|00100001111111111111111111111111111",
        "39B_SET: 70 315 280 2:d800,dc00 abc:99 TypeError:orig TypeError:keep ab|stay P:A pre_VAL:1 42:1 desc,child,desc,child,desc,child|1",
        "39C_COLL: 249600 11:true:true 80 111 undefined:false:false 0 111:55:101 undefined:false",
        "39D_TAIL: 600 5287 7 5287 undefined:30 undefined:200 2700:270 RangeError",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn step39_all_modes_answer_identically() {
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
        ("no_39a", &[("ZIPP_NO_OPT_BITMASK_FOLD", "1")]),
        ("no_39b", &[("ZIPP_NO_OPT_PARTIAL_INLINE_SETPROP", "1")]),
        ("no_39c", &[("ZIPP_NO_COLL_MEMO_STR_LONG", "1")]),
        ("no_39d", &[("ZIPP_NO_OPT_D3_MUT_TAIL_JMP", "1")]),
        (
            "all_off",
            &[
                ("ZIPP_NO_OPT_BITMASK_FOLD", "1"),
                ("ZIPP_NO_OPT_PARTIAL_INLINE_SETPROP", "1"),
                ("ZIPP_NO_COLL_MEMO_STR_LONG", "1"),
                ("ZIPP_NO_OPT_D3_MUT_TAIL_JMP", "1"),
            ],
        ),
    ];
    for &(name, envs) in modes {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("step39_answers_as_node").arg("--nocapture");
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
