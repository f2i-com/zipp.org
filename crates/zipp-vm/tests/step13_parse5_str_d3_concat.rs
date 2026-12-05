//! Step 13 optimizations:
//! - 13A: Inline Tier O / D3 `Op::StringFromChar` ASCII 0..=127 fast path and
//!   `String` constructor const-prop folding for `String.fromCodePoint` /
//!   `String.fromCharCode` (`ZIPP_NO_OPT_STR_FROM_CHAR`)
//! - 13B: D3 `Op::AddT` string+string (`jit_d3_str_concat`), partial
//!   `D3Kind::CommitTailMut` admission (`d3_partial_commit_tail_blocks`),
//!   commit-tail `CommitTailMut -> CommitTailMut` D3 call chaining, and
//!   non-tainting switch-arm D3 method misses (`ZIPP_NO_D3_MUT_TAIL`)
//! - 13C: Zero-malloc `Cons` concat past `STR_INLINE_CAP` (23) for 1-2 unit
//!   accumulators (`rlen <= 2`) and existing `Cons` operands plus zero-alloc
//!   empty-side concat (`ZIPP_NO_SMALL_CONS_CONCAT`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-3, nursery-verify, GC-stress, and
//! every individual off-switch.

const PROGRAM: &str = r##"
"use strict";

// 13A: Op::StringFromChar + String const-prop folding & invalidation
function testStringFromChar() {
  function cpDirect(c) {
    return String.fromCodePoint(c);
  }
  function ccDirect(c) {
    return String.fromCharCode(c);
  }
  function cpViaInline(c) {
    return cpDirect(c);
  }
  function ccViaInline(c) {
    return ccDirect(c);
  }

  let asciiSum = 0;
  let ccSum = 0;
  for (let i = 0; i < 600; i++) {
    const c = i & 127;
    const s1 = cpDirect(c);
    const s2 = ccDirect(c);
    const s3 = cpViaInline(c);
    const s4 = ccViaInline(c);
    asciiSum += s1.charCodeAt(0) + s3.charCodeAt(0);
    ccSum += s2.charCodeAt(0) + s4.charCodeAt(0);
  }

  // Edge values: -0, exact float 65.0, non-ASCII BMP, astral, wraparound
  const edgeNegZero = cpDirect(-0).charCodeAt(0) + ccDirect(-0).charCodeAt(0);
  const f65 = (130.5 - 65.5); // float 65.0
  const edgeF65 = cpDirect(f65) + ccDirect(f65);
  const edgeBmp = cpDirect(0x00e9) + ccDirect(0x2603);
  const edgeAstral = cpDirect(0x1f600);
  const edgeWrap = ccDirect(0x10041) + ccDirect(-1).charCodeAt(0) + ":" + ccDirect(NaN).charCodeAt(0) + ":" + ccDirect(65.9);

  // RangeError on invalid code points
  let rangeErrs = 0;
  for (const bad of [-1, 0x110000, 65.5, NaN, Infinity, -Infinity]) {
    try {
      cpDirect(bad);
    } catch (e) {
      if (e instanceof RangeError) rangeErrs++;
    }
  }

  // Coercion with observable side effect
  let voHits = 0;
  const objArg = { valueOf() { voHits++; return 66; } };
  const voRes = cpDirect(objArg) + ccDirect(objArg);

  // Mutation invalidation: overwrite String.fromCodePoint, accessor on fromCharCode, delete, restore
  const origCP = String.fromCodePoint;
  const origCC = String.fromCharCode;
  String.fromCodePoint = (x) => "X" + x;
  const customCP = cpDirect(65) + "|" + cpViaInline(66);

  let getterHits = 0;
  Object.defineProperty(String, "fromCharCode", {
    configurable: true,
    get() {
      getterHits++;
      return (x) => "G" + x;
    },
  });
  const customCC = ccDirect(67) + "|" + ccViaInline(68);

  delete String.fromCodePoint;
  let delThrew = 0;
  try { cpDirect(65); } catch (e) { if (e instanceof TypeError) delThrew++; }

  Object.defineProperty(String, "fromCodePoint", {
    value: origCP, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperty(String, "fromCharCode", {
    value: origCC, writable: true, enumerable: false, configurable: true,
  });
  const restored = cpDirect(90) + ccDirect(90);

  // Global String shadowing + restore
  const origString = globalThis.String;
  globalThis.String = { fromCodePoint: (x) => "S" + x, fromCharCode: (x) => "C" + x };
  const shadowed = cpDirect(70) + "|" + ccDirect(71);
  globalThis.String = origString;
  const afterGlobalRestore = cpDirect(72) + ccDirect(73);

  console.log(
    "13a", asciiSum, ccSum, edgeNegZero, edgeF65,
    edgeBmp.charCodeAt(0), edgeBmp.charCodeAt(1),
    edgeAstral.length, edgeAstral.codePointAt(0),
    edgeWrap, rangeErrs, voHits, voRes,
    customCP, getterHits, customCC, delThrew,
    restored, shadowed, afterGlobalRestore
  );
}

// 13B: CommitTailMut D3 chains, partial CommitTailMut, switch-arm non-taint, D3 AddT str+str
function testD3CommitTailMut() {
  class MiniTokenizer {
    constructor() {
      this.state = 0;
      this.tok = null;
      this.emitted = [];
      this.coldCount = 0;
      this.nonD3Count = 0;
    }
    createTok(type, ch) {
      this.tok = { type, chars: ch };
      return "NON_UNDEF_RET";
    }
    emitTok() {
      if (this.tok) {
        this.emitted.push(this.tok.type + ":" + this.tok.chars);
        this.tok = null;
      }
      this.coldCount++;
    }
    appendChar(type, ch) {
      if (this.tok) {
        if (this.tok.type === type) {
          this.tok.chars += ch;
          return;
        } else {
          this.emitTok();
        }
      }
      this.createTok(type, ch);
    }
    emitCp(cp) {
      const type = (cp === 32 || cp === 10) ? 2 : 0;
      this.appendChar(type, String.fromCodePoint(cp));
    }
    stateData(cp) {
      switch (cp) {
        case 60:
          this.state = 1;
          break;
        case 38:
          this.nonD3Handler(cp);
          break;
        default:
          this.emitCp(cp);
      }
    }
    nonD3Handler(cp) {
      try {
        this.nonD3Count++;
        this.emitTok();
        this.tok = { type: 9, chars: "E" + cp };
      } finally {
        this.state = 0;
      }
    }
    stateTag(cp) {
      if (cp === 62) {
        this.state = 0;
      } else {
        this.nonD3Count++;
      }
    }
    callState(cp) {
      switch (this.state) {
        case 0:
          this.stateData(cp);
          break;
        case 1:
          this.stateTag(cp);
          break;
      }
    }
  }

  const t = new MiniTokenizer();
  const sample = "hello world & foo <tag>bar baz 123456789012345678901234567890! ".repeat(25);
  let nonUndefLeaks = 0;
  for (let i = 0; i < sample.length; i++) {
    if (t.callState(sample.charCodeAt(i)) !== undefined) nonUndefLeaks++;
  }
  t.emitTok();

  // Trigger 200+ consecutive cold transitions (disarms partial CommitTailMut cleanly)
  const t2 = new MiniTokenizer();
  const alt = "a b c d e f g h ".repeat(30);
  for (let i = 0; i < alt.length; i++) {
    t2.callState(alt.charCodeAt(i));
  }
  t2.emitTok();

  // D3 AddT deopt replay safety: valueOf side-effect must fire exactly once
  let sideCalls = 0;
  const tokObj = new MiniTokenizer();
  tokObj.createTok(0, "seed");
  for (let i = 0; i < 400; i++) {
    tokObj.appendChar(0, "x");
  }
  const sideObj = { valueOf() { sideCalls++; return "Y"; } };
  tokObj.appendChar(0, sideObj);
  tokObj.appendChar(0, 42);

  console.log(
    "13b", nonUndefLeaks, t.emitted.length, t.emitted[0], t.emitted[t.emitted.length - 1],
    t.coldCount, t.nonD3Count,
    t2.emitted.length, t2.coldCount,
    sideCalls, tokObj.tok.chars.length, tokObj.tok.chars.slice(-6)
  );
}

// 13C: rlen<=2 Cons concat past 23, zero-alloc empty side, Cons+Str/Str+Cons/Cons+Cons, surrogate seams
function testSmallConsConcat() {
  let s = "";
  let emptySame = 0;
  let lenChecks = 0;
  for (let i = 0; i < 320; i++) {
    if (("" + s) === s && (s + "") === s) emptySame++;
    const ch = String.fromCharCode(97 + (i % 26));
    s += ch;
    if (s.length === i + 1) lenChecks++;
  }
  const eqFlat = s === "abcdefghijklmnopqrstuvwxyz".repeat(12) + "abcdefgh";
  const idx = s.indexOf("xyzabc");
  const sl = s.slice(20, 30);

  let r1 = "";
  let r2 = "";
  for (let i = 0; i < 60; i++) {
    r1 += "ab";
    r2 += "cd";
  }
  const c1 = r1 + r2;
  const c2 = "HEAD:" + r1;
  const c3 = r2 + ":TAIL";
  const cEmpty = ("" + r1 === r1) && (r1 + "" === r1) && ("" + "" === "");

  let medOk = 0;
  for (let i = 0; i < 400; i++) {
    const a = "<div class=\"item-" + (i % 10) + "\">";
    const b = a + "content-piece-here</div>";
    if (b.length === a.length + 24 && b.startsWith("<div ") && b.endsWith("</div>")) medOk++;
  }

  // Surrogate pair split across Cons seam at lengths 2, 26, and 300
  const hi = "\uD83D";
  const lo = "\uDE00";
  const p2 = hi + lo;
  let p25 = "a".repeat(24) + hi;
  p25 = p25 + lo;
  let p300 = "";
  for (let i = 0; i < 299; i++) p300 += "z";
  p300 = (p300 + hi) + lo;

  console.log(
    "13c", emptySame, lenChecks, eqFlat, idx, sl,
    c1.length, c2.slice(0, 9), c3.slice(-9), cEmpty, medOk,
    p2.codePointAt(0), p25.length, p25.codePointAt(24), p300.length, p300.codePointAt(299)
  );
}

testStringFromChar();
testD3CommitTailMut();
testSmallConsConcat();
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step13_answers_as_node() {
    let expected: &[&str] = &[
        "13a 72680 72680 0 AA 233 9731 2 128512 A65535:0:A 6 2 BB X65|X66 2 G67|G68 1 ZZ S70|C71 HI",
        "13b 0 350 0:hello 2:  350 100 480 480 1 407 xxxY42",
        "13c 320 320 true 23 uvwxyzabcd 240 HEAD:abab cdcd:TAIL true 400 128512 26 128512 301 128512",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step13_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("no_d3", "ZIPP_NO_OPT_D3", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("nursery_verify", "ZIPP_NURSERY_VERIFY", "1"),
        ("gc_stress", "ZIPP_GC_STRESS", "1"),
        ("no_13a_str_from_char", "ZIPP_NO_OPT_STR_FROM_CHAR", "1"),
        ("no_13b_d3_mut_tail", "ZIPP_NO_D3_MUT_TAIL", "1"),
        ("no_13c_small_cons_concat", "ZIPP_NO_SMALL_CONS_CONCAT", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step13_answers_as_node")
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
