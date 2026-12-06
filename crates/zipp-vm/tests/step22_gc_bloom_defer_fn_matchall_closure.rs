//! Step 22 optimizations:
//! - 22A: Coarse 1-bit-per-16-slot presence bitmaps on flat `SlotTable`s
//!   (`private_fields`, `regexp_result_props`) and `ProtoTable` (`proto_of`,
//!   maintained inline in JIT `emit_new_instance`), kind-filtering of
//!   side-table probes in `Vm::trace_edges`, and redundant `arr_props.has`
//!   elimination in `jit_str_replace_direct_reg`
//!   (`ZIPP_NO_GC_TRACE_SIDE_BLOOM`)
//! - 22B: Defer unreferenced top-level `Stmt::FnDecl` past earlier `const`
//!   declarations to right before their earliest referencing top-level
//!   statement so captured `const` bindings stay value-boxed (`Upvals::Vals`)
//!   instead of allocating heap `Cell`s (`ZIPP_NO_DEFER_FN_DECL_VAL`)
//! - 22C: Chunked ASCII direct drain for `RegExpStringIterator` with memoized
//!   protocol check + `HeapObj::Iterator` pre-guard on array spreads
//!   (`ZIPP_NO_MATCHALL_DRAIN_FAST`)
//! - 22D: Direct register-to-closure-slot writes for `Upvals::Vals` in Tier-O
//!   `Op::MakeClosure` (`ZIPP_NO_OPT_D3_MAKE_CLOSURE_REG`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and every individual Step 22 off-switch.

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

function makeGarbage(n) {
  let acc = 0;
  for (let i = 0; i < n; i++) {
    const o = { a: i, b: "s" + i + "_extra_padding_string" };
    acc += o.a & 1;
  }
  return acc;
}

// --- 22A: Coarse side-table presence blooms, trace_edges kind filter, replace arr_props dedup ---
{
  class SecretBox {
    #val;
    #tag;
    constructor(v, t) {
      this.#val = { inner: v, text: "sec_" + t };
      this.#tag = BigInt(v) * 100000000000000000000n;
    }
    read() {
      return this.#val.inner + ":" + this.#val.text + ":" + (this.#tag / 100000000000000000000n);
    }
  }
  // Sparse #private across >3000 heap slots, then clear all & repopulate.
  const keptBoxes = [];
  for (let i = 0; i < 60; i++) {
    makeGarbage(80);
    const b = new SecretBox(i, i * 3);
    if (i % 10 === 0) keptBoxes.push(b);
  }
  makeGarbage(8000);
  const privSum1 = keptBoxes.map((b) => b.read()).join(",");
  keptBoxes.length = 0;
  makeGarbage(8000); // empties private_fields bloom
  const afterEmpty = new SecretBox(777, 9);
  makeGarbage(6000);

  // Hot JIT `new F()` (`emit_new_instance` inline bloom bit update) across buckets & GC.
  function Point(x, y) {
    this.x = x;
    this.y = y;
  }
  Point.prototype.sum = function () {
    return this.x + this.y;
  };
  let keptPts = [];
  let ptSum = 0;
  for (let i = 0; i < 4000; i++) {
    const p = new Point(i, i + 1);
    if (i % 250 === 0) keptPts.push(p);
    ptSum += p.sum();
  }
  // Object.create & Object.setPrototypeOf with young prototype only held via proto_of.
  const makeCreated = (k) => Object.create({ tag: "cr_" + k, num: k * 7 });
  const created = [];
  const reproto = [];
  for (let i = 0; i < 40; i++) {
    created.push(makeCreated(i));
    const o = { own: i };
    makeGarbage(200); // promote o
    Object.setPrototypeOf(o, { dyn: "rp_" + (i * 2) });
    reproto.push(o);
  }
  makeGarbage(10000);
  const protoCheck =
    keptPts.reduce((a, p) => a + p.sum(), 0) +
    "|" +
    created[0].tag +
    ":" +
    created[39].num +
    "|" +
    reproto[0].dyn +
    ":" +
    reproto[39].dyn;

  // regexp_result_props with named groups surviving GC.
  const matches = [];
  for (let i = 0; i < 30; i++) {
    makeGarbage(120);
    const m = ("prefix_" + i + "_k=val" + i).match(/(?<key>k)=(?<val>val\d+)/);
    if (i % 5 === 0) matches.push(m);
  }
  makeGarbage(8000);
  const matchCheck = matches.map((m) => m.index + ":" + m.groups.key + "=" + m.groups.val).join(",");

  // closure_home (`super.baseVal` & `super.m()`) & closure_new_target surviving GC.
  function makeSuperMethod(n) {
    const base = { baseVal: "B" + n, m() { return "M" + n; } };
    const home = Object.setPrototypeOf(
      {
        run() {
          return super.baseVal + ":" + super.m();
        },
      },
      base
    );
    return home.run;
  }
  const superFns = [];
  for (let i = 0; i < 12; i++) superFns.push(makeSuperMethod(i));

  class BaseNT {
    constructor() {
      const nt = () => new.target;
      this.getNt = nt;
    }
  }
  function makeDerivedInst(n) {
    class SubNT extends BaseNT {}
    SubNT.id = "D" + n;
    return new SubNT();
  }
  const ntInsts = [];
  for (let i = 0; i < 8; i++) ntInsts.push(makeDerivedInst(i));
  makeGarbage(8000);
  const homeNtCheck =
    superFns[0]() + "," + superFns[11]() + "|" + ntInsts[0].getNt().id + "," + ntInsts[7].getNt().id;

  // String.prototype.replace fast-path guards (arr_props dedup + proto_of bloom).
  let repCount = 0;
  const plainRe = /foo(\d+)/g;
  for (let i = 0; i < 500; i++) {
    if ("x foo12 y foo34".replace(plainRe, "bar$1") === "x bar12 y bar34") repCount++;
  }
  const ownExecRe = /abc/g;
  let execCalls = 0;
  ownExecRe.exec = function (s) {
    execCalls++;
    return execCalls === 1 ? Object.assign(["abc"], { index: 0, input: s }) : null;
  };
  const rOwnExec = "abc".replace(ownExecRe, "Z");
  const frozenGlobal = /a/g;
  Object.defineProperty(frozenGlobal, "lastIndex", { value: 0, writable: false });
  const rFrozenG = errName(() => "aba".replace(frozenGlobal, "x"));
  const frozenNonG = /a/;
  Object.defineProperty(frozenNonG, "lastIndex", { value: 0, writable: false });
  const rFrozenNG = "aba".replace(frozenNonG, "x");
  const negZeroRe = /a/g;
  negZeroRe.lastIndex = -0;
  "aba".replace(negZeroRe, "x");
  const rNegZeroPos = Object.is(negZeroRe.lastIndex, 0);
  const stickyRe = /a/y;
  stickyRe.lastIndex = 2;
  const rSticky = "xxa".replace(stickyRe, "Q") + ":" + stickyRe.lastIndex;
  class SubRe extends RegExp {
    [Symbol.replace](s, r) {
      return "sub:" + s + ":" + r;
    }
  }
  const rSub = "hi".replace(new SubRe("h"), "H");
  const customProtoRe = /a/g;
  Object.setPrototypeOf(customProtoRe, {
    [Symbol.replace]() { return "cproto"; },
  });
  const rCustomProto = "aaa".replace(customProtoRe, "b");

  // Cons strings + bigints survive GC cleanly.
  const cons = "left_chunk_0123456789_".repeat(2) + "right_chunk_9876543210_".repeat(2);
  const big = 1n << 100n;
  makeGarbage(4000);

  log(
    "22A:",
    privSum1,
    afterEmpty.read(),
    ptSum,
    protoCheck,
    matchCheck,
    homeNtCheck,
    repCount,
    rOwnExec,
    execCalls,
    rFrozenG,
    rFrozenNG,
    rNegZeroPos,
    rSticky,
    rSub,
    rCustomProto,
    cons.length,
    big === 1267650600228229401496703205376n
  );
}

// --- 22B: Deferred unreferenced top-level function decls capturing const ---
{
  function wrap(f) {
    return function (...args) {
      return f.apply(this, args);
    };
  }
  function anyFactory(tags) {
    const checks = [];
    for (let i = 0; i < tags.length; i++) {
      const t = tags[i];
      checks[i] = (el) => el.tag === t;
    }
    return wrap(any);
    function any(...params) {
      for (let i = 0; i < checks.length; i++) {
        if (checks[i].apply(this, params)) return true;
      }
      return false;
    }
  }
  let anyHits = 0;
  for (let i = 0; i < 400; i++) {
    const fn = anyFactory(["div", "span", "p"]);
    if (fn({ tag: i % 2 === 0 ? "p" : "em" })) anyHits++;
  }

  // Early return before vs referencing deferred fn decl.
  function earlyNoRef(flag, v) {
    if (flag) return -1;
    const k = v * 3;
    return use();
    function use() { return k + 1; }
  }
  function earlyWithRef(flag, v) {
    if (flag) return useEarly();
    const k = v * 3;
    return useEarly();
    function useEarly() { return k + 1; }
  }

  // Self-recursion and mutual recursion capturing const.
  function makeRec(step) {
    const offset = step * 10;
    return [fact, isEven];
    function fact(n) { return n <= 1 ? 1 + offset : n * fact(n - 1); }
    function isEven(n) { return n === 0 ? true : isOdd(n - 1); }
    function isOdd(n) { return n === 0 ? false : isEven(n - 1); }
  }
  const [fRec, eRec] = makeRec(2);

  // Duplicate fn decl (last wins) + closure identity across calls.
  function dupDecl(x) {
    const c = x + 5;
    return g;
    function g() { return c + 1; }
    function g() { return c + 100; }
  }
  const d1 = dupDecl(1), d2 = dupDecl(2);

  // TDZ error when called before const init.
  function tdzBad() {
    const r = readK();
    const k = 9;
    return r;
    function readK() { return k; }
  }

  // Assigning to captured const throws TypeError (sloppy & strict).
  function assignConstSloppy() {
    const c = 1;
    return mutate();
    function mutate() { c = 2; return c; }
  }
  function assignConstStrict() {
    "use strict";
    const c = 1;
    return mutate();
    function mutate() { c = 2; return c; }
  }

  // Block-bodied arrow function.
  const arrowFactory = (x) => {
    const mul = x * 4;
    return (y) => inner(y);
    function inner(z) { return mul + z; }
  };

  // Class method with trailing function decl.
  class MethodHost {
    make(x) {
      const base = x + 50;
      return calc();
      function calc() { return base * 2; }
    }
  }

  // Reassigned function decl name.
  function reassignFn(x) {
    const c = x + 1;
    const before = h();
    h = () => 999;
    return before + ":" + h();
    function h() { return c * 5; }
  }

  log(
    "22B:",
    anyHits,
    earlyNoRef(true, 4),
    earlyNoRef(false, 4),
    errName(() => earlyWithRef(true, 4)),
    earlyWithRef(false, 4),
    fRec(4),
    eRec(6),
    eRec(7),
    d1 !== d2,
    d1(),
    d2(),
    errName(tdzBad),
    errName(assignConstSloppy),
    errName(assignConstStrict),
    arrowFactory(5)(3),
    new MethodHost().make(7),
    reassignFn(4)
  );
}

// --- 22C: Fast matchAll drain + Iterator pre-guard on spreads ---
{
  // Establish known Annex-B statics first.
  /(seed)(x)/.exec("seedx");
  const zero = [..."no digits here".matchAll(/(\d+)/g)];
  const staticsAfterZero = RegExp.$1 + "|" + RegExp.$2 + "|" + RegExp.lastMatch;

  const one = [..."a12b".matchAll(/(\d+)/g)];
  const makeStr = (n) => Array.from({ length: n }, (_, i) => "k" + i).join(" ");
  const m16 = [...makeStr(16).matchAll(/k(\d+)/g)];
  const m17 = [...makeStr(17).matchAll(/k(\d+)/g)];
  const m64 = [...makeStr(64).matchAll(/k(\d+)/g)];
  const m150 = [...makeStr(150).matchAll(/k(\d+)/g)];
  const staticsAfter150 = RegExp.$1 + "|" + RegExp.lastMatch + "|" + RegExp.rightContext;

  // Array.from without and with mapper.
  const af = Array.from("x1 y2 z3".matchAll(/([a-z])(\d)/g));
  const afMap = Array.from("x1 y2 z3".matchAll(/([a-z])(\d)/g), (m) => m[1] + ":" + m[2]);

  // Partially consumed iterator.
  const pit = "a1 b2 c3 d4".matchAll(/[a-z](\d)/g);
  const firstStep = pit.next().value[1];
  const restSteps = [...pit].map((m) => m[1]).join(",");

  // Empty-width matches (ASCII + astral surrogate pair).
  const ew1 = [..."ab".matchAll(/(?:)/g)].map((m) => m.index).join(",");
  const ew2 = [..."aba".matchAll(/a*/g)].map((m) => m.index + ":" + m[0]).join(",");
  const ew3 = [..."a\u{1F600}b".matchAll(/(?:)/gu)].map((m) => m.index).join(",");
  const ew4 = [..."x\ny\n".matchAll(/^/gm)].map((m) => m.index).join(",");

  // Named capture groups, >8 captures, optional unmatched captures.
  const named = [..."a=1 b=22".matchAll(/(?<k>[a-z])=(?<v>\d+)/g)]
    .map((m) => m.groups.k + ":" + m.groups.v)
    .join(",");
  const cap10 = [..."abcdefghij abcdefghij".matchAll(/(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)(z)?/g)]
    .map((m) => m.length + ":" + m[1] + m[10] + ":" + String(m[11]))
    .join(",");

  // Non-zero lastIndex respected and original regex lastIndex untouched.
  const origRe = /\d+/g;
  origRe.lastIndex = 4;
  const fromIdx = [..."11, 22, 33".matchAll(origRe)].map((m) => m[0]).join(",");
  const origAfter = origRe.lastIndex;

  // Non-global regex throws TypeError.
  const nonGlobalErr = errName(() => "abc".matchAll(/a/));

  // Non-iterator spreads right alongside live matchAll iterators.
  const liveIt = "p1 p2".matchAll(/p(\d)/g);
  const spArr = [...[10, 20, 30]];
  const spSet = [...new Set(["u", "v"])];
  const spStr = [..."hi"];
  function* gen() { yield 7; yield 8; }
  const spGen = [...gen()];
  const liveDrain = [...liveIt].map((m) => m[1]).join("");

  // Patched RegExpStringIterator.prototype.next & @@iterator (restored after).
  const proto = Object.getPrototypeOf("".matchAll(/a/g));
  const origNext = proto.next;
  let patchedNextRes;
  try {
    let n = 0;
    proto.next = function () {
      return n++ < 2 ? { value: "P" + n, done: false } : { value: undefined, done: true };
    };
    patchedNextRes = [..."aaa".matchAll(/a/g)].join(",");
  } finally {
    proto.next = origNext;
  }
  let patchedIterRes;
  const iterProto = Object.getPrototypeOf(proto);
  const origSymIter = iterProto[Symbol.iterator];
  try {
    iterProto[Symbol.iterator] = function () {
      let k = 0;
      return {
        next() {
          return k++ < 1 ? { value: "IT", done: false } : { value: undefined, done: true };
        },
      };
    };
    patchedIterRes = [..."aaa".matchAll(/a/g)].join(",");
  } finally {
    iterProto[Symbol.iterator] = origSymIter;
  }
  const afterRestore = [..."aaa".matchAll(/a/g)].length;

  // Warm loop for fast drain memoization.
  let drainSum = 0;
  for (let i = 0; i < 400; i++) {
    drainSum += [..."aa1 bb2 cc3 dd4".matchAll(/[a-z]+(\d)/g)].length;
  }

  log(
    "22C:",
    zero.length,
    staticsAfterZero,
    one.length,
    one[0][1],
    m16.length,
    m17.length,
    m64.length,
    m150.length,
    m150[149][1],
    staticsAfter150,
    af.length,
    afMap.join(","),
    firstStep,
    restSteps,
    ew1,
    ew2,
    ew3,
    ew4,
    named,
    cap10,
    fromIdx,
    origAfter,
    nonGlobalErr,
    spArr.join(","),
    spSet.join(","),
    spStr.join(","),
    spGen.join(","),
    liveDrain,
    patchedNextRes,
    patchedIterRes,
    afterRestore,
    drainSum
  );
}

// --- 22D: Direct-write MakeClosure for Upvals::Vals + DirectPtr + this_reg ---
{
  function make1(a) { return () => a; }
  function make2(a, b) { return (x) => a + b + x; }
  function make3(a, b, c) { return () => [a, b, c]; }
  function make4(a, b, c, d) { return (x) => (b ? a + c + x : d); }
  function make5(a, b, c, d, e) {
    return () => `${a}:${b}:${c}:${d}:${e.k}`;
  }
  function deep3(a, b, c) {
    return function lvl1(d) {
      return function lvl2(e) {
        return a + b + c + d + e;
      };
    };
  }
  const host = {
    base: 100,
    make(a, b, c) {
      return (x) => this.base + a + b + c + x;
    },
  };

  let s1 = 0, s2 = 0, s3 = 0, s4 = 0, sDeep = 0, sThis = 0;
  let last5 = "";
  const kept = [];
  for (let i = 0; i < 2000; i++) {
    const f1 = make1(i);
    const f2 = make2(i, 0.5);
    const f3 = make3(i, null, undefined);
    const f4 = make4(i, i % 2 === 0, 10, -i);
    const f5 = make5(i, true, "t", null, { k: i % 7 });
    const fd = deep3(i, 1, 2)(3);
    const ft = host.make(i, 2, 3);
    s1 += f1();
    s2 += f2(1.5);
    const r3 = f3();
    s3 += r3[0] + (r3[1] === null ? 1 : 0) + (r3[2] === undefined ? 1 : 0);
    s4 += f4(5);
    sDeep += fd(4);
    sThis += ft(10);
    if (i === 1999) last5 = f5();
    if (i % 400 === 0) kept.push(f5);
  }
  makeGarbage(8000);
  log("22D:", s1, s2, s3, s4, sDeep, sThis, last5, kept.map((f) => f()).join("|"));
}
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step22_answers_as_node() {
    let expected: &[&str] = &[
        "22A: 0:sec_0:0,10:sec_30:10,20:sec_60:20,30:sec_90:30,40:sec_120:40,50:sec_150:50 777:sec_9:777 16000000 60016|cr_0:273|rp_0:rp_78 9:k=val0,9:k=val5,10:k=val10,10:k=val15,10:k=val20,10:k=val25 B0:M0,B11:M11|D0,D7 500 Z 2 TypeError xba true xxQ:3 sub:hi:H cproto 90 true",
        "22B: 200 -1 13 ReferenceError 13 504 true false true 106 107 ReferenceError TypeError TypeError 23 114 25:999",
        "22C: 0 seed|x|seedx 1 12 16 17 64 150 149 149|k149| 3 x:1,y:2,z:3 1 2,3,4 0,1,2 0:a,1:,2:a,3: 0,1,3,4 0,2,4 a:1,b:22 12:aj:undefined,12:aj:undefined 22,33 4 TypeError 10,20,30 u,v h,i 7,8 12 P1,P2 IT 3 1600",
        "22D: 1999000 2003000 2003000 14000 2019000 2229000 1999:true:t:null:4 0:true:t:null:0|400:true:t:null:1|800:true:t:null:2|1200:true:t:null:3|1600:true:t:null:4",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step22_all_modes_answer_identically() {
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
        ("no_22a_gc_trace_side_bloom", "ZIPP_NO_GC_TRACE_SIDE_BLOOM", "1"),
        ("no_22b_defer_fn_decl_val", "ZIPP_NO_DEFER_FN_DECL_VAL", "1"),
        ("no_22c_matchall_drain_fast", "ZIPP_NO_MATCHALL_DRAIN_FAST", "1"),
        ("no_22d_opt_d3_make_closure_reg", "ZIPP_NO_OPT_D3_MAKE_CLOSURE_REG", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step22_answers_as_node")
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
