//! Step 19 optimizations:
//! - 19A: Top-level required ASCII prefilter scanning (`MustContainAnywhere`,
//!   `MustContainAnywhereCi`, `MustContainLiteral`) with rarity preference and
//!   stateful `lastIndex === 0` miss write-skip (`ZIPP_NO_REGEX_PREFILTER_SCAN`)
//! - 19B: Single-dispatch `regex_replace_ascii`, pre-scan zero-match bypass, and
//!   pure-D3 callable replacer fast path (`ZIPP_NO_REGEX_REPLACE_FAST`)
//! - 19C: Widened call-free acyclic `d3_partial_pure_blocks` budget
//!   (`ZIPP_NO_OPT_D3_PARTIAL_WIDE`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and every individual off-switch.

const PROGRAM: &str = r##"
const log = (...a) => console.log(a.map(String).join(" "));

// --- 19A: Prefilter scan correctness ---
{
  // Prefixed groups (mdast-like)
  const rHash = /([\r\n][\t ]*)#/g;
  log("19A.hash.miss", JSON.stringify("hello\n  world\r\tfoo".match(rHash)));
  log("19A.hash.hit", JSON.stringify("a\n  #b\r\t#c".match(rHash)));

  const rParen = /((?:\]))\(/g;
  log("19A.paren.miss", rParen.test("foo]bar[baz"));
  rParen.lastIndex = 0;
  log("19A.paren.hit", JSON.stringify("a](b]c](d".match(rParen)));

  const rDot = /((?:\d+))\./g;
  log("19A.dot.miss", rDot.test("12345 67890"));
  rDot.lastIndex = 0;
  log("19A.dot.hit", JSON.stringify("x12.y3.z".match(rDot)));

  const rTab = /((?:[\r\n]))\t/g;
  log("19A.tab.miss", rTab.test("a\nb\rc    d"));
  rTab.lastIndex = 0;
  log("19A.tab.hit", JSON.stringify("a\n\tb\r\tc".match(rTab)));

  // Multi-byte literal & CI (css-select-like)
  const rWord = /(?:^|\s)note-link(?:$|\s)/;
  log("19A.word.miss1", rWord.test("foo bar note-lin baz"));
  log("19A.word.miss2", rWord.test("foo note-linker bar"));
  log("19A.word.hit1", rWord.test("note-link"));
  log("19A.word.hit2", rWord.test("a note-link b"));

  const rWordCi = /(?:^|\s)banner(?:$|\s)/i;
  log("19A.wordci.miss", rWordCi.test("foo bannel bar"));
  log("19A.wordci.hit1", rWordCi.test("foo BaNnEr bar"));
  log("19A.wordci.hit2", rWordCi.test("BANNER"));

  // /iu Kelvin sign U+212A ('k'/'K') and Latin small letter long s U+017F ('s'/'S')
  const rKelvin = /(?:foo)?k/iu;
  log("19A.iu.k.hit", rKelvin.test("abc\u212Adef"));
  const rKelvinWord = /(?:^|\s)key(?:$|\s)/iu;
  log("19A.iu.key.hit", rKelvinWord.test(" \u212Aey "));
  const rLongS = /(?:foo)?s/iu;
  log("19A.iu.s.hit", rLongS.test("abc\u017Fdef"));
  const rLongSWord = /(?:^|\s)site(?:$|\s)/iu;
  log("19A.iu.site.hit", rLongSWord.test(" \u017Fite "));
  // Non-k/s ASCII under /iu with non-ASCII prefix
  const rNonAscii = /(?:^|\s)note(?:$|\s)/iu;
  log("19A.iu.note.hit", rNonAscii.test("caf\u00e9 NOTE "));
  log("19A.iu.note.miss", rNonAscii.test("caf\u00e9 NOT "));

  // min == 0 quantifiers (must NOT require optional chars)
  log("19A.q.opt", /(?:a)x?/.test("a"), /(?:a)x*/.test("a"), /(?:a)x{0,3}/.test("a"));
  log("19A.q.lazy0", /(?:a)x??/.test("a"), /(?:a)x*?/.test("a"), /(?:a)x{0,3}?/.test("a"));
  log("19A.q.req1", /(?:a)x+/.test("a"), /(?:a)x+/.test("ax"), /(?:a)x{2,4}?/.test("ax"), /(?:a)x{2,4}?/.test("axx"));

  // Quantified literal run must NOT treat /xa+b/ as requiring contiguous "xab"
  const rQuantRun = /xa+b/;
  log("19A.qrun.1", rQuantRun.test("xab"), rQuantRun.test("xaab"), rQuantRun.test("xaaab"), rQuantRun.test("xb"));
  const rQuantRun2 = /foo{2,3}bar/;
  log("19A.qrun.2", rQuantRun2.test("foobar"), rQuantRun2.test("foooobar"), rQuantRun2.test("fooobar"));

  // Lookbehind, lookahead, class meta chars, backref, top-level alternation, anchors, sticky, Annex-B
  const rLb = /(?<=foo)bar/y;
  rLb.lastIndex = 3;
  log("19A.lb.hit", JSON.stringify(rLb.exec("foobar")));
  rLb.lastIndex = 0;
  log("19A.lb.miss", rLb.exec("bazbar"), rLb.lastIndex);

  const rLa = /foo(?=bar)b/;
  log("19A.la", rLa.test("foobar"), rLa.test("foobaz"));

  const rCls = /[|()]#/;
  log("19A.cls", rCls.test("|#"), rCls.test("(#"), rCls.test(")#"), rCls.test("x#"), rCls.test("|"));

  const rBackref = /(a)\1b/;
  log("19A.backref", rBackref.test("aab"), rBackref.test("ab"));

  const rAlt = /(a)#|(b)/;
  log("19A.alt", rAlt.test("b"), rAlt.test("a#"), rAlt.test("a"));

  const rAnch = /^[\s\S]*#/;
  log("19A.anch", rAnch.test("abc\ndef#g"), rAnch.test("abc\ndefg"));

  const rSticky = /(?:a|b)#/y;
  log("19A.sticky.0", rSticky.test("xxa#"), rSticky.lastIndex);
  rSticky.lastIndex = 2;
  log("19A.sticky.2", rSticky.test("xxa#"), rSticky.lastIndex);

  const rAnnexB = /a{foo}b/;
  log("19A.annexb", rAnnexB.test("a{foo}b"), rAnnexB.test("ab"));

  // Stateful lastIndex resets (5 -> 0, -0 -> +0, non-writable lastIndex: 0 throws TypeError)
  const rG = /needle/g;
  rG.lastIndex = 5;
  log("19A.li.5", rG.exec("haystack"), rG.lastIndex);
  rG.lastIndex = -0;
  log("19A.li.neg0", rG.exec("haystack"), Object.is(rG.lastIndex, 0));

  const rFrozen0 = /needle/g;
  Object.defineProperty(rFrozen0, "lastIndex", { value: 0, writable: false });
  let err0 = "none";
  try {
    rFrozen0.exec("haystack");
  } catch (e) {
    err0 = e.name;
  }
  log("19A.li.ro0", err0);

  const rFrozen5 = /needle/g;
  Object.defineProperty(rFrozen5, "lastIndex", { value: 5, writable: false });
  let err5 = "none";
  try {
    rFrozen5.exec("haystack");
  } catch (e) {
    err5 = e.name;
  }
  log("19A.li.ro5", err5);
}

// --- 19B: Regex replace fast paths ---
{
  const rMissG = /zzz/g;
  rMissG.lastIndex = 7;
  log("19B.str.missG", "hello world".replace(rMissG, "X$&Y"), rMissG.lastIndex);

  const rMissNg = /zzz/;
  rMissNg.lastIndex = 7;
  log("19B.str.missNg", "hello world".replace(rMissNg, "X$<name>Y"), rMissNg.lastIndex);

  const rNamed = /(?<word>[a-z]+)/g;
  log("19B.str.named.hit", "hi there".replace(rNamed, "[$<word>]"));
  log("19B.str.named.miss", "123 456".replace(rNamed, "[$<word>]"));

  const rStrRo = /zzz/g;
  Object.defineProperty(rStrRo, "lastIndex", { value: 0, writable: false });
  let errStrRo = "none";
  try {
    "hello".replace(rStrRo, "x");
  } catch (e) {
    errStrRo = e.name;
  }
  log("19B.str.ro0", errStrRo);

  // Pure-D3 callable replacer (warm up to ensure Opt D3 compilation)
  function toUpperCap(_, ch) {
    return ch.toUpperCase();
  }
  const rCamel = /-([a-z])/g;
  for (let i = 0; i < 400; i++) {
    "data-foo-bar".replace(rCamel, toUpperCap);
  }
  // Short inline <=23
  log("19B.cb.short", "data-foo-bar".replace(rCamel, toUpperCap));
  // Miss with global lastIndex reset
  rCamel.lastIndex = 9;
  log("19B.cb.missG", "plainattribute".replace(rCamel, toUpperCap), rCamel.lastIndex);
  // Medium stack 24..64
  const med = "data-alpha-beta-gamma-delta-epsilon-zeta";
  log("19B.cb.med", med.replace(rCamel, toUpperCap), med.length);
  // Long heap spill >64
  const lng = "aria-one-two-three-four-five-six-seven-eight-nine-ten-eleven-twelve-thirteen";
  log("19B.cb.long", lng.replace(rCamel, toUpperCap), lng.length);
  // Rope (Cons)
  const rope = ("data-first-" + "second-third-") + ("fourth-fifth-" + "sixth-seventh");
  log("19B.cb.rope", rope.replace(rCamel, toUpperCap));

  // Empty & 1-char & non-ASCII & non-string returns
  const cbEmpty = () => "";
  const cbOne = () => "Z";
  const cbUni = () => "\u00e9";
  const cbNum = (_, c) => c === "a" ? 42 : "ok";
  for (let i = 0; i < 400; i++) {
    "x-a".replace(rCamel, cbEmpty);
    "x-a".replace(rCamel, cbOne);
    "x-a".replace(rCamel, cbUni);
    "x-b".replace(rCamel, cbNum);
  }
  log("19B.cb.empty", "a-b-c".replace(rCamel, cbEmpty));
  log("19B.cb.one", "a-b-c".replace(rCamel, cbOne));
  log("19B.cb.uni", "a-b-c".replace(rCamel, cbUni));
  log("19B.cb.num", "x-b-a-b".replace(rCamel, cbNum));

  // 0, 1, 2, optional captures + non-global
  const cb0 = (m, off, s) => m + "@" + off + "/" + s.length;
  const cbOpt = (m, a, b) => (a || "_") + ":" + (b === undefined ? "U" : b);
  for (let i = 0; i < 400; i++) {
    "ab".replace(/a/g, cb0);
    "ab".replace(/(a)(x)?/g, cbOpt);
  }
  log("19B.cb.cap0", "xaxax".replace(/a/g, cb0));
  log("19B.cb.opt", "ax_a_ax".replace(/(a)(x)?/g, cbOpt));
  const rNg = /-([a-z])/;
  rNg.lastIndex = 5;
  log("19B.cb.ng", "a-b-c".replace(rNg, toUpperCap), rNg.lastIndex);

  // RegExp statics after pure D3 replace
  "foo-bar-baz".replace(rCamel, toUpperCap);
  log("19B.cb.statics", RegExp.lastMatch, RegExp.$1);

  // Mutating callback throwing on 2nd match: MUST NOT double-invoke match 0
  let mutCalls = 0;
  const seen = [];
  function cbMut(m, ch) {
    mutCalls++;
    seen.push(ch);
    if (mutCalls === 2) throw new Error("boom2");
    return ch.toUpperCase();
  }
  for (let i = 0; i < 400; i++) {
    mutCalls = 0;
    seen.length = 0;
    "x-a".replace(rCamel, cbMut);
  }
  mutCalls = 0;
  seen.length = 0;
  let caught = "none";
  try {
    "x-a-b-c".replace(rCamel, cbMut);
  } catch (e) {
    caught = e.message;
  }
  log("19B.cb.mut", caught, mutCalls, seen.join(","));

  // Non-writable lastIndex on callable replace miss
  const rCbRo = /-([a-z])/g;
  Object.defineProperty(rCbRo, "lastIndex", { value: 0, writable: false });
  let errCbRo = "none";
  try {
    "nomatch".replace(rCbRo, toUpperCap);
  } catch (e) {
    errCbRo = e.name;
  }
  log("19B.cb.ro0", errCbRo);
}

// --- 19C: Wide acyclic partial-pure D3 ---
{
  function coldSum(...xs) {
    let s = 0;
    for (let i = 0; i < xs.length; i++) s += xs[i];
    return s;
  }

  // >25 blocks, >70 values, acyclic switch classifier (mirrors css-select getQuality)
  function classify(tok) {
    switch (tok.type) {
      case "universal": return 50;
      case "tag": return tok.name === "div" ? 1 : 2;
      case "attribute":
        if (tok.action === "exists") return 8;
        if (tok.action === "equals") return tok.name === "id" ? 10 : 7;
        if (tok.action === "not") return 6;
        if (tok.action === "start") return 4;
        if (tok.action === "end") return 4;
        if (tok.action === "any") return 3;
        if (tok.action === "element") return tok.name === "class" ? 9 : 5;
        if (tok.action === "hyphen") return 4;
        return 2;
      case "pseudo":
        if (tok.name === "first-child") return 11;
        if (tok.name === "last-child") return 12;
        if (tok.name === "only-child") return 13;
        if (tok.name === "empty") return 14;
        if (tok.name === "root") return 15;
        if (tok.name === "not") return coldSum(20, tok.extra, 1);
        if (tok.name === "is") return coldSum(30, tok.extra, 2);
        return 16;
      case "pseudo-element": return 17;
      case "descendant": return -1;
      case "child": return -2;
      case "sibling": return -3;
      case "adjacent": return -4;
      case "column-combinator": return -5;
      case "parent": return -6;
      default: return 0;
    }
  }

  const samples = [
    { type: "tag", name: "div" },
    { type: "tag", name: "span" },
    { type: "attribute", action: "exists", name: "href" },
    { type: "attribute", action: "equals", name: "id" },
    { type: "attribute", action: "equals", name: "role" },
    { type: "attribute", action: "element", name: "class" },
    { type: "attribute", action: "element", name: "rel" },
    { type: "attribute", action: "start", name: "href" },
    { type: "attribute", action: "end", name: "src" },
    { type: "attribute", action: "any", name: "title" },
    { type: "attribute", action: "not", name: "disabled" },
    { type: "attribute", action: "hyphen", name: "lang" },
    { type: "attribute", action: "other", name: "x" },
    { type: "pseudo", name: "first-child" },
    { type: "pseudo", name: "last-child" },
    { type: "pseudo", name: "only-child" },
    { type: "pseudo", name: "empty" },
    { type: "pseudo", name: "root" },
    { type: "pseudo", name: "hover" },
    { type: "pseudo-element", name: "before" },
    { type: "universal" },
    { type: "descendant" },
    { type: "child" },
    { type: "sibling" },
    { type: "adjacent" },
    { type: "column-combinator" },
    { type: "parent" },
    { type: "unknown" },
  ];

  // Warm up on pure arms first so D3 compiles & runs
  let acc = 0;
  for (let i = 0; i < 600; i++) {
    acc += classify(samples[i % samples.length]);
  }
  log("19C.direct.pure", acc);
  log("19C.map.pure", samples.map(classify).join(","));

  // Now hit cold spread CallNone arms
  const coldSamples = [
    { type: "tag", name: "p" },
    { type: "pseudo", name: "not", extra: 5 },
    { type: "pseudo", name: "is", extra: 7 },
    { type: "attribute", action: "equals", name: "id" },
  ];
  log("19C.map.cold", coldSamples.map(classify).join(","));

  // Acyclic tokenizer state handler with pure early-return, mutating transitions, and sustained miss streak
  const tok = { state: 1, sectionStart: 0, idx: 0, emitted: [] };
  function onTagName(c) {
    if (c === 0x20 || c === 0x0a || c === 0x0d || c === 0x09 || c === 0x0c) {
      tok.emitted.push("space:" + tok.idx);
      tok.state = 2;
      return;
    }
    if (c === 0x2f) {
      tok.emitted.push("slash:" + tok.idx);
      tok.state = 3;
      return;
    }
    if (c === 0x3e) {
      tok.emitted.push("gt:" + tok.idx);
      tok.state = 4;
      return;
    }
    if (c === 0x3c) {
      tok.emitted.push("lt:" + tok.idx);
      tok.state = 5;
      return;
    }
    if (c === 0x3d) {
      tok.emitted.push("eq:" + tok.idx);
      tok.state = 6;
      return;
    }
    if (c === 0x22 || c === 0x27) {
      tok.emitted.push("q:" + tok.idx);
      tok.state = 7;
      return;
    }
    if (c >= 0x41 && c <= 0x5a) return;
    if (c >= 0x61 && c <= 0x7a) return;
    if (c >= 0x30 && c <= 0x39) return;
    if (c === 0x2d || c === 0x5f || c === 0x3a) return;
    tok.emitted.push("other:" + c + "@" + tok.idx);
  }
  for (let i = 0; i < 600; i++) {
    tok.idx = i;
    onTagName(0x61 + (i % 26));
  }
  // Sustained miss streak to exercise d3_partial_streak backoff
  const specials = [0x20, 0x2f, 0x3e, 0x3c, 0x3d, 0x22, 0x27, 0x21, 0x0a, 0x09, 0x20, 0x3e];
  for (let i = 0; i < specials.length; i++) {
    tok.idx = 1000 + i;
    onTagName(specials[i]);
  }
  // And back to pure arm
  for (let i = 0; i < 20; i++) {
    tok.idx = 2000 + i;
    onTagName(0x41 + i);
  }
  log("19C.tok", tok.state, tok.emitted.length, tok.emitted.join("|"));
}
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step19_answers_as_node() {
    let expected: &[&str] = &[
        "19A.hash.miss null",
        r#"19A.hash.hit ["\n  #","\r\t#"]"#,
        "19A.paren.miss false",
        r#"19A.paren.hit ["](","]("]"#,
        "19A.dot.miss false",
        r#"19A.dot.hit ["12.","3."]"#,
        "19A.tab.miss false",
        r#"19A.tab.hit ["\n\t","\r\t"]"#,
        "19A.word.miss1 false",
        "19A.word.miss2 false",
        "19A.word.hit1 true",
        "19A.word.hit2 true",
        "19A.wordci.miss false",
        "19A.wordci.hit1 true",
        "19A.wordci.hit2 true",
        "19A.iu.k.hit true",
        "19A.iu.key.hit true",
        "19A.iu.s.hit true",
        "19A.iu.site.hit true",
        "19A.iu.note.hit true",
        "19A.iu.note.miss false",
        "19A.q.opt true true true",
        "19A.q.lazy0 true true true",
        "19A.q.req1 false true false true",
        "19A.qrun.1 true true true false",
        "19A.qrun.2 false true true",
        r#"19A.lb.hit ["bar"]"#,
        "19A.lb.miss null 0",
        "19A.la true false",
        "19A.cls true true true false false",
        "19A.backref true false",
        "19A.alt true true false",
        "19A.anch true false",
        "19A.sticky.0 false 0",
        "19A.sticky.2 true 4",
        "19A.annexb true false",
        "19A.li.5 null 0",
        "19A.li.neg0 null true",
        "19A.li.ro0 TypeError",
        "19A.li.ro5 TypeError",
        "19B.str.missG hello world 0",
        "19B.str.missNg hello world 7",
        "19B.str.named.hit [hi] [there]",
        "19B.str.named.miss 123 456",
        "19B.str.ro0 TypeError",
        "19B.cb.short dataFooBar",
        "19B.cb.missG plainattribute 0",
        "19B.cb.med dataAlphaBetaGammaDeltaEpsilonZeta 40",
        "19B.cb.long ariaOneTwoThreeFourFiveSixSevenEightNineTenElevenTwelveThirteen 76",
        "19B.cb.rope dataFirstSecondThirdFourthFifthSixthSeventh",
        "19B.cb.empty a",
        "19B.cb.one aZZ",
        "19B.cb.uni aéé",
        "19B.cb.num xok42ok",
        "19B.cb.cap0 xa@1/5xa@3/5x",
        "19B.cb.opt a:x_a:U_a:x",
        "19B.cb.ng aB-c 5",
        "19B.cb.statics -b b",
        "19B.cb.mut boom2 2 a,b",
        "19B.cb.ro0 TypeError",
        "19C.direct.pure 4095",
        "19C.map.pure 1,2,8,10,7,9,5,4,4,3,6,4,2,11,12,13,14,15,16,17,50,-1,-2,-3,-4,-5,-6,0",
        "19C.map.cold 2,26,39,10",
        "19C.tok 4 12 space:1000|slash:1001|gt:1002|lt:1003|eq:1004|q:1005|q:1006|other:33@1007|space:1008|space:1009|space:1010|gt:1011",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step19_all_modes_answer_identically() {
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
        ("no_19a_regex_prefilter_scan", "ZIPP_NO_REGEX_PREFILTER_SCAN", "1"),
        ("no_19b_regex_replace_fast", "ZIPP_NO_REGEX_REPLACE_FAST", "1"),
        ("no_19c_opt_d3_partial_wide", "ZIPP_NO_OPT_D3_PARTIAL_WIDE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step19_answers_as_node")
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
