//! Step 23 optimizations:
//! - 23A: Zero-allocation `[...str.matchAll(re)].length` fusion via
//!   `RegExpExecMode::CountOnly` (`jit_str_matchall_count_reg`) + single-spread
//!   `NewArray` emission after the spread operand so deopts resume cleanly at
//!   `matchAll` (`ZIPP_NO_OPT_MATCHALL_COUNT_FUSE`)
//! - 23C: Fast-way-only `GetPropPoly`/`GetPropShape` + `StrictEqBits` branch
//!   edge threading with out-of-line `ColdTask::StrictEqBitsBranch` slow-path
//!   routing (`ZIPP_NO_OPT_POLY_FALSE_THREAD`)
//! - 23D: Exact 1-byte monotonic `Vm::regexp_custom_state` latch on the
//!   `regexp_proto` cache line skipping `proto_of` and `arr_props` lookups on
//!   regex fast-ok guards while no `RegExp` has a custom prototype or own
//!   side-table property (`ZIPP_NO_REGEXP_PRISTINE_LATCH`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and every individual Step 23 off-switch.

const PROGRAM: &str = r##"
const log = (...a) => console.log(a.map(String).join(" "));
const errName = (fn) => {
  try {
    fn();
    return "OK";
  } catch (e) {
    return e && e.name ? e.name : String(e);
  }
};

// --- 23A: Zero-allocation [...str.matchAll(re)].length fusion & single-spread eval order ---
{
  // Single-spread aliasing & throw order.
  let alias = [10, 20, 30];
  alias = [...alias];
  const throwOrder = [];
  const spreadThrowErr = errName(() => {
    const x = [...(() => { throwOrder.push("eval"); throw new RangeError("boom"); })()];
    return x;
  });
  const evalLog = [];
  const recvObj = {
    get matchAll() {
      evalLog.push("get");
      return function (r) {
        evalLog.push("call:" + r);
        return [1, 2, 3, 4];
      };
    },
  };
  const customRecvLen = [...(evalLog.push("recv"), recvObj).matchAll((evalLog.push("arg"), 7))].length;

  function countMatches(s, re) {
    return [...s.matchAll(re)].length;
  }
  function countPlusMul(acc, s, re, score) {
    return acc + [...s.matchAll(re)].length * score;
  }

  // Warm up Tier O on countMatches & countPlusMul (before any RegExp latch flips!).
  const reNum = /k(\d+)/g;
  let warmSum = 0;
  let warmMul = 0;
  for (let i = 0; i < 600; i++) {
    warmSum += countMatches(i % 3 === 0 ? "no hits here" : "k1 x k22 y k333", reNum);
    warmMul = countPlusMul(warmMul, "a k9 b k10", reNum, 5);
  }

  // Annex-B statics untouched on 0-match drain.
  /(seedA)(seedB)/.exec("seedAseedB");
  const c0 = countMatches("no digits at all", /(\d+)/g);
  const st0 = RegExp.$1 + "|" + RegExp.$2 + "|" + RegExp.lastMatch;

  // 1, 16, 64, 150 matches (>2 chunks of 64) + Annex-B statics from last match.
  const mk = (n) => Array.from({ length: n }, (_, i) => "k" + i).join(" ");
  const c1 = countMatches("k7", reNum);
  const c16 = countMatches(mk(16), reNum);
  const c64 = countMatches(mk(64), reNum);
  const c150 = countMatches(mk(150), reNum);
  const st150 = RegExp.$1 + "|" + RegExp.lastMatch + "|" + RegExp.lastParen + "|" + RegExp.rightContext;

  // Cons string subject & non-ASCII subject (deopt fallback).
  const cons = "k1 k2 k3 k4 ".repeat(4) + "k5 k6 k7 k8 ".repeat(4);
  const cCons = countMatches(cons, reNum);
  const cUni = countMatches("α1 β2 😀3 γ44", /(\d+)/gu);

  // Empty-width matches.
  const cEw1 = countMatches("abcd", /(?:)/g);
  const cEw2 = countMatches("aba", /a*/g);
  const cEw3 = countMatches("x\ny\n", /^/gm);
  const cEw4 = countMatches("foo bar", /\b/g);

  // Named capture groups (numbered statics still updated!).
  const cNamed = countMatches("a=1 b=22 c=333", /(?<k>[a-z]+)=(?<v>\d+)/g);
  const stNamed = RegExp.$1 + ":" + RegExp.$2 + ":" + RegExp.lastParen;

  // >8 capture groups (deopt fallback -> exact count & $9 / $+).
  const c10 = countMatches("abcdefghij abcdefghij", /(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)/g);
  const st10 = RegExp.$1 + RegExp.$9 + ":" + RegExp.lastParen;

  // Optional unmatched capture.
  const cOpt = countMatches("a az a", /(a)(z)?/g);
  const stOpt = RegExp.$1 + ":" + RegExp.$2;

  // Non-zero / special lastIndex (original re.lastIndex untouched!).
  const reLi = /\d+/g;
  const liRes = [];
  for (const li of [4, 999, -5, NaN, 2.9]) {
    reLi.lastIndex = li;
    const cnt = countMatches("11 22 33 44", reLi);
    liRes.push(cnt + "@" + String(reLi.lastIndex));
  }

  // Sticky /y, indices /d, and non-global TypeError.
  const cSticky = countMatches("aabb", /a/gy);
  const cIndices = countMatches("a1 b2 c3", /([a-z])\d/gd);
  const eNonGlobal = errName(() => countMatches("abc", /a/));

  // Escaping [...s.matchAll(r)] still allocates full array.
  function escaping(s, r) {
    const a = [...s.matchAll(r)];
    return a.length + ":" + a[0].index + ":" + a[1][1];
  }
  let escOut = "";
  for (let i = 0; i < 400; i++) escOut = escaping("zz k4 k88", reNum);

  // Separate warm helper for protocol-patching tests so main warm loop stays clean.
  function countPatched(s, r) {
    return [...s.matchAll(r)].length;
  }
  for (let i = 0; i < 400; i++) countPatched("a a", /a/g);

  const rsiProto = Object.getPrototypeOf("".matchAll(/a/g));
  const origNext = rsiProto.next;
  let pNext;
  try {
    let k = 0;
    rsiProto.next = () => (k++ < 5 ? { value: k, done: false } : { value: undefined, done: true });
    pNext = countPatched("a", /a/g);
  } finally {
    rsiProto.next = origNext;
  }

  const iterProto = Object.getPrototypeOf(rsiProto);
  const origIter = iterProto[Symbol.iterator];
  let pIter;
  try {
    iterProto[Symbol.iterator] = () => {
      let k = 0;
      return { next: () => (k++ < 7 ? { value: k, done: false } : { value: undefined, done: true }) };
    };
    pIter = countPatched("a", /a/g);
  } finally {
    iterProto[Symbol.iterator] = origIter;
  }

  const origSymMA = RegExp.prototype[Symbol.matchAll];
  let pSymMA;
  try {
    RegExp.prototype[Symbol.matchAll] = function* () { yield 1; yield 2; yield 3; };
    pSymMA = countPatched("z", /a/g);
  } finally {
    RegExp.prototype[Symbol.matchAll] = origSymMA;
  }

  const origSpeciesDesc = Object.getOwnPropertyDescriptor(RegExp, Symbol.species);
  let speciesHits = 0;
  try {
    Object.defineProperty(RegExp, Symbol.species, {
      configurable: true,
      get() {
        speciesHits++;
        return RegExp;
      },
    });
    countPatched("aa", /a/g);
  } finally {
    Object.defineProperty(RegExp, Symbol.species, origSpeciesDesc);
  }

  const origStrMA = String.prototype.matchAll;
  let pStrMA;
  try {
    String.prototype.matchAll = () => [10, 20, 30, 40, 50, 60];
    pStrMA = countPatched("z", /a/g);
  } finally {
    String.prototype.matchAll = origStrMA;
  }

  const afterRestore = countPatched("a1 a2 a3", /a\d/g);

  log(
    "23A:",
    alias.join(","),
    throwOrder.join(","),
    spreadThrowErr,
    customRecvLen,
    evalLog.join(","),
    warmSum,
    warmMul,
    c0,
    st0,
    c1,
    c16,
    c64,
    c150,
    st150,
    cCons,
    cUni,
    cEw1,
    cEw2,
    cEw3,
    cEw4,
    cNamed,
    stNamed,
    c10,
    st10,
    cOpt,
    stOpt,
    liRes.join(";"),
    cSticky,
    cIndices,
    eNonGlobal,
    escOut,
    pNext,
    pIter,
    pSymMA,
    speciesHits,
    pStrMA,
    afterRestore
  );
}

// --- 23C: Fast-way-only GetPropPoly / GetPropShape + StrictEqBits branch edge threading ---
{
  // 4 distinct shapes mirroring linkedom Element/Text/Comment/EndNode (nodeType at slots 2,2,2,3).
  function mkElem(id, localName, next) {
    return { doc: null, localName, nodeType: 1, id, next };
  }
  function mkText(data, next) {
    return { doc: null, data, nodeType: 3, next };
  }
  function mkComment(text, next) {
    return { doc: null, text, nodeType: 8, flag: false, next };
  }
  function mkEnd(next) {
    return { next, a: 0, b: 0, nodeType: 0 };
  }

  function walkDom(head, matcher) {
    let matched = 0;
    let templates = 0;
    let cur = head;
    while (cur !== null) {
      if (cur.nodeType === 1) {
        if (matcher(cur)) matched++;
      }
      if (cur.nodeType === 1) {
        if (cur.localName === "template") templates++;
      }
      cur = cur.next;
    }
    return matched * 1000 + templates;
  }

  // Build linked chain mixing all 4 shapes.
  let head = null;
  for (let i = 0; i < 40; i++) {
    const kind = i % 4;
    if (kind === 0) head = mkElem(i, i % 8 === 0 ? "template" : "div", head);
    else if (kind === 1) head = mkText("t" + i, head);
    else if (kind === 2) head = mkComment("c" + i, head);
    else head = mkEnd(head);
  }
  let polySum = 0;
  for (let r = 0; r < 500; r++) {
    polySum += walkDom(head, (el) => (el.id & 4) === 0);
  }

  // Matcher mutating nodeType from 1 -> 9 on true branch MUST be seen by second check!
  const mutEl = mkElem(1, "template", null);
  const mutRes = walkDom(mutEl, (el) => {
    el.nodeType = 9;
    return true;
  });

  // Side-effecting getter returning 3 (false edge) MUST fire TWICE via slow_done!
  let getCountFalse = 0;
  const getterFalse = {
    next: null,
    localName: "template",
    get nodeType() {
      getCountFalse++;
      return 3;
    },
  };
  const gfRes = walkDom(getterFalse, () => true);

  // Side-effecting getter flipping 3 -> 1 between first and second read MUST enter template branch!
  let getCountFlip = 0;
  const getterFlip = {
    next: null,
    localName: "template",
    get nodeType() {
      getCountFlip++;
      return getCountFlip === 1 ? 3 : 1;
    },
  };
  const gflipRes = walkDom(getterFlip, () => true);

  // Dictionary-mode object & special primitive values on nodeType.
  const dictNode = { doc: null, localName: "template", nodeType: 3, extra: 1, next: null };
  delete dictNode.extra;
  const dictRes = walkDom(dictNode, () => true);

  const weirdVals = [-0, +0, NaN, null, undefined, true, false, "1", 1.0];
  let weirdSum = 0;
  for (const v of weirdVals) {
    const n = { doc: null, localName: "template", nodeType: v, next: null };
    weirdSum += walkDom(n, () => true);
  }

  // Monomorphic GetPropShape consecutive check + distinct int constant threading.
  function monoCheck(o) {
    let r = 0;
    if (o.kind === 1) {
      r += 10;
    }
    if (o.kind === 1) {
      r += 20;
    }
    if (o.kind === 1) {
      if (o.kind === 2) r += 100;
      else r += 3;
    }
    return r;
  }
  let monoSum = 0;
  for (let i = 0; i < 600; i++) {
    monoSum += monoCheck({ kind: i % 3 });
  }
  let monoGetCount = 0;
  const monoGetter = {
    get kind() {
      monoGetCount++;
      return 0;
    },
  };
  const monoGetRes = monoCheck(monoGetter);

  log(
    "23C:",
    polySum,
    mutRes,
    gfRes,
    getCountFalse,
    gflipRes,
    getCountFlip,
    dictRes,
    weirdSum,
    monoSum,
    monoGetRes,
    monoGetCount
  );
}

// --- 23D: Exact monotonic regexp_custom_state latch (proto_of bit 0 & arr_props bit 1) ---
{
  // Exercise hot unlatched regex operations BEFORE any custom proto or own prop exists.
  const reM = /([a-z]+)(\d+)/g;
  const reR = /foo(\d)/g;
  const reS = /[,;]+/;
  const reE = /x(\d)/g;
  const reT = /^ok\d+$/;
  let preSum = 0;
  for (let i = 0; i < 500; i++) {
    preSum += "a1 b22 c333".match(reM).length;
    if ("foo1 bar foo2".replace(reR, "X$1") === "X1 bar X2") preSum++;
    preSum += "a,b;c".split(reS).length;
    reE.lastIndex = 0;
    const em = reE.exec("z x7 y");
    if (em && em[1] === "7") preSum++;
    if (reT.test("ok42")) preSum++;
  }

  // Latch bit 1 (own property via arr_props): own exec, own @@match getter, frozen lastIndex, preventExtensions.
  const reOwnExec = /abc/g;
  let ownExecCalls = 0;
  reOwnExec.exec = function (s) {
    ownExecCalls++;
    return ownExecCalls === 1 ? Object.assign(["abc"], { index: 0, input: s }) : null;
  };
  const rOwnM = "abc".match(reOwnExec).join(",");
  ownExecCalls = 0;
  const rOwnR = "abc".replace(reOwnExec, "Z");
  ownExecCalls = 0;
  const rOwnT = reOwnExec.test("abc");

  const reOwnSymMatch = /a/g;
  let symMatchGets = 0;
  Object.defineProperty(reOwnSymMatch, Symbol.match, {
    get() {
      symMatchGets++;
      return true;
    },
  });
  const rOwnMA = [..."aaa".matchAll(reOwnSymMatch)].length;

  const reFrozen = /a/g;
  Object.freeze(reFrozen);
  const rFrozenRep = errName(() => "aba".replace(reFrozen, "x"));
  const rFrozenLastIdx = errName(() => {
    "use strict";
    reFrozen.lastIndex = 2;
  });

  const reNonExt = /a/g;
  Reflect.preventExtensions(reNonExt);
  const rNonExtOk = Object.isExtensible(reNonExt);

  // Latch bit 0 (custom prototype via proto_of): subclass, Reflect.construct, setPrototypeOf.
  class SubRe extends RegExp {
    [Symbol.replace](s, r) { return "subR:" + s + ":" + r; }
    [Symbol.match](s) { return ["subM:" + s]; }
    [Symbol.split](s) { return ["subS", s]; }
    [Symbol.matchAll]() { return [1, 2, 3][Symbol.iterator](); }
  }
  const sr = new SubRe("a", "g");
  const rSubR = "hi".replace(sr, "H");
  const rSubM = "hi".match(sr)[0];
  const rSubS = "hi".split(sr).join("|");
  const rSubMA = [..."hi".matchAll(sr)].length;

  function CustomTarget() {}
  CustomTarget.prototype = Object.assign(Object.create(RegExp.prototype), {
    exec() { return ["rc"]; },
  });
  const rcRe = Reflect.construct(RegExp, ["a"], CustomTarget);
  const rRc = "zzz".match(rcRe)[0];

  const reReproto = /a/g;
  Object.setPrototypeOf(reReproto, {
    [Symbol.match]() { return ["reprotoM"]; },
    [Symbol.replace]() { return "reprotoR"; },
    [Symbol.split]() { return ["reprotoS"]; },
  });
  const rRp = "a".match(reReproto)[0] + "|" + "a".replace(reReproto, "b") + "|" + "a".split(reReproto)[0];

  // Plain regexes continue working normally after both latch bits are set.
  let postSum = 0;
  for (let i = 0; i < 200; i++) {
    postSum += "a1 b2".match(reM).length + [..."a1 b2".matchAll(reM)].length;
  }

  log(
    "23D:",
    preSum,
    rOwnM,
    rOwnR,
    rOwnT,
    rOwnMA,
    symMatchGets,
    rFrozenRep,
    rFrozenLastIdx,
    rNonExtOk,
    rSubR,
    rSubM,
    rSubS,
    rSubMA,
    rRc,
    rRp,
    postSum
  );
}
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step23_answers_as_node() {
    let expected: &[&str] = &[
        "23A: 10,20,30 eval RangeError 4 recv,get,arg,call:7 1200 6000 0 seedA|seedB|seedAseedB 1 16 64 150 149|k149|149| 32 4 5 4 3 4 3 c:333:333 2 ai:j 3 a: 3@4;0@999;4@-5;4@NaN;3@2.9 2 3 TypeError 2:3:88 5 7 3 1 6 3",
        "23C: 2502500 1000 0 2 1 2 0 1001 6600 0 3",
        "23D: 4500 abc Z true 3 2 TypeError TypeError false subR:hi:H subM:hi subS|hi 3 rc reprotoM|reprotoR|reprotoS 800",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step23_all_modes_answer_identically() {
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
        ("no_23a_matchall_count_fuse", "ZIPP_NO_OPT_MATCHALL_COUNT_FUSE", "1"),
        ("no_23c_poly_false_thread", "ZIPP_NO_OPT_POLY_FALSE_THREAD", "1"),
        ("no_23d_regexp_pristine_latch", "ZIPP_NO_REGEXP_PRISTINE_LATCH", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step23_answers_as_node")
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
