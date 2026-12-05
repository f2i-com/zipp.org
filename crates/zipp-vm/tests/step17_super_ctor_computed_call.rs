//! Step 17 optimizations:
//! - 17A: Mask `JIT_SLOW_FLAGS_OFFSET` with `JIT_SLOW_CALL_MASK` in `<stub:super_ctor>`
//!   and `<stub:new_class>` (`ZIPP_NO_CTOR_SLOW_MASK`)
//! - 17B: Skip static `heap.chain_epoch` guard (`chain_epoch = 0`) on single-hop
//!   `SuperCtorPlan`s and mask off `VERSION_GUARD` when validating `parent_ver`
//!   in `<stub:super_ctor>` (`ZIPP_NO_SUPER_CTOR_SINGLE_HOP`)
//! - 17C: Tier O zero-FFI `<stub:keyed_get_pure>` + `<stub:cross3_dyn>` fast path
//!   for `Instr::CallMethodComputed` (`obj[key](args...)`) with `keyed_slot_memo`
//!   seeding (`ZIPP_NO_OPT_CALL_COMPUTED_STUB`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and every individual off-switch.

const PROGRAM: &str = r##"
"use strict";

// 17A + 17B: <stub:super_ctor> & <stub:new_class> under JIT_SLOW_TRUTHY_HEAP,
// VERSION_GUARD flips, gc_minor chain_epoch steps, and Object.setPrototypeOf mutations.
function testSuperCtor() {
  // Set JIT_SLOW_TRUTHY_HEAP via non-interned empty string and BigInt(0).
  const emptyDyn = ("xyz").slice(3);
  const zeroBig = 0n;
  let falsyCheck = (!emptyDyn ? 1 : 0) + (!zeroBig ? 2 : 0);

  class EmptyRoot {}
  class EmptyChild extends EmptyRoot {
    constructor(x) {
      super();
      this.x = x;
    }
  }

  class Root {
    constructor(a) {
      this.a = a;
    }
    rootTag() { return this.a * 10; }
  }
  class Node extends Root {
    constructor(a, b) {
      super(a);
      this.b = b;
    }
    nodeSum() { return this.a + this.b; }
  }
  class Elem extends Node {
    constructor(a, b, tag) {
      super(a, b);
      this.tag = tag;
    }
  }
  class HtmlElem extends Elem {
    constructor(a, b, tag) {
      super(a, b, tag);
      this.isHtml = true;
    }
  }
  class DivElem extends HtmlElem {}

  class MidEmpty extends Node {}
  class LeafViaEmpty extends MidEmpty {
    constructor(a, b) {
      super(a, b);
      this.leaf = 1;
    }
  }

  class OverrideBase {
    constructor(flag) {
      if (flag) return { overridden: 77 };
      this.ok = 1;
    }
  }
  class OverrideChild extends OverrideBase {
    constructor(flag) {
      super(flag);
      this.after = 2;
    }
  }

  class ThrowBase {
    constructor(boom) {
      if (boom) throw new RangeError("boom");
      this.fine = 3;
    }
  }
  class ThrowChild extends ThrowBase {
    constructor(boom) {
      super(boom);
    }
  }

  class DoubleSuper extends Root {
    constructor(twice) {
      super(1);
      if (twice) super(2);
    }
  }

  class TdzChild extends Root {
    constructor(bad) {
      if (bad) return this.a;
      super(5);
    }
  }

  let acc = 0;
  function warmBatch(n) {
    for (let i = 0; i < n; i++) {
      const d = new DivElem(i & 7, (i + 1) & 7, "div");
      const e = new EmptyChild(i & 3);
      const l = new LeafViaEmpty(i & 3, 2);
      acc += d.a + d.b + e.x + l.a + l.b + l.leaf + (d.isHtml ? 1 : 0);
    }
  }

  // Warm constructors into Tier O.
  warmBatch(400);

  // Flip VERSION_GUARD on ancestors via inherited calls + instanceof,
  // and allocate/discard young guarded prototype objects to trigger minor GCs + chain_epoch bumps.
  const sample = new DivElem(1, 2, "p");
  let protoCheck = (sample instanceof Root ? 1 : 0) + (sample instanceof Node ? 2 : 0) + sample.rootTag() + sample.nodeSum();
  let tmpSum = 0;
  for (let i = 0; i < 4000; i++) {
    const tp = { v: i & 15, extra: i };
    const ch = Object.create(tp);
    tmpSum += ch.v;
  }

  // Re-run warm batch post-GC & post-chain_epoch bump.
  warmBatch(400);

  // Return-override, throwing super, double super, TDZ, Reflect.construct custom newTarget.
  let ovSum = 0;
  for (let i = 0; i < 320; i++) {
    const o = new OverrideChild(i === 319);
    ovSum += o.overridden ? o.overridden + o.after : o.ok + o.after;
  }
  let throwCnt = 0;
  for (let i = 0; i < 320; i++) {
    try {
      const t = new ThrowChild(i === 319);
      throwCnt += t.fine;
    } catch (err) {
      if (err instanceof RangeError && err.message === "boom") throwCnt += 1000;
    }
  }
  let dsErr = "";
  for (let i = 0; i < 320; i++) {
    try { new DoubleSuper(i === 319); } catch (e) { dsErr = e.name; }
  }
  let tdzErr = "";
  for (let i = 0; i < 320; i++) {
    try { new TdzChild(i === 319); } catch (e) { tdzErr = e.name; }
  }
  function CustomNT() {}
  CustomNT.prototype = { customMark: 42 };
  const rc = Reflect.construct(HtmlElem, [3, 4, "span"], CustomNT);
  const rcRes = `${rc.a}:${rc.b}:${rc.tag}:${rc.customMark}:${Object.getPrototypeOf(rc) === CustomNT.prototype}`;

  // Static prop mutation (version_step on parent class).
  Node.staticTag = 99;
  const afterStatic = new DivElem(5, 6, "b");

  // Dynamic Object.setPrototypeOf mutations on single-hop and multi-hop classes.
  class AltElem {
    constructor(a, b, tag) {
      this.a = a + 100;
      this.b = b + 200;
      this.tag = "alt:" + tag;
    }
  }
  class AltNode {
    constructor(a, b) {
      this.a = a + 500;
      this.b = b + 600;
    }
  }
  Object.setPrototypeOf(Elem, AltNode);
  const m1 = new Elem(1, 2, "x");
  const m2 = new HtmlElem(1, 2, "y");
  Object.setPrototypeOf(HtmlElem, AltElem);
  const m3 = new HtmlElem(1, 2, "z");
  Object.setPrototypeOf(MidEmpty, AltNode);
  const m4 = new LeafViaEmpty(3, 4);

  class BadChild extends Root {
    constructor() { super(1); }
  }
  for (let i = 0; i < 320; i++) new BadChild();
  Object.setPrototypeOf(BadChild, {});
  let badErr = "";
  try { new BadChild(); } catch (e) { badErr = e.name; }

  console.log(
    "17ab", falsyCheck, acc, protoCheck, tmpSum, ovSum, throwCnt,
    dsErr, tdzErr, rcRes,
    `${afterStatic.a}:${afterStatic.b}:${Node.staticTag}`,
    `${m1.a}:${m1.b}:${m2.a}:${m2.b}:${m3.a}:${m3.b}:${m3.tag}:${m4.a}:${m4.b}`,
    badErr
  );
}

// 17C: Tier O zero-FFI CallMethodComputed (<stub:keyed_get_pure> + <stub:cross3_dyn>)
function testCallMethodComputed() {
  const lexThis = { mark: 1000 };
  const makeArrow = function () {
    return (a, b, c) => this.mark + a + b + (c || 0);
  };
  const sloppyFn = new Function("a", "b", "return this.base + a * 2 + (b || 0);");
  const sym = Symbol("op");

  const rules = {
    base: 10,
    add(a, b, c) { return this.base + a + b + c; },
    sub(a, b) { return this.base + a - b; },
    zero() { return this.base; },
    four(a, b, c, d) { return this.base + a + b + c + d; },
    arr: makeArrow.call(lexThis),
    slop: sloppyFn,
    boom(x) { if (x < 0) throw new TypeError("neg"); return x + 1; },
    [sym](x) { return this.base + x * 3; },
  };

  function dispatch3(tbl, k, a, b, c) {
    return tbl[k](a, b, c);
  }
  function dispatch0(tbl, k) {
    return tbl[k]();
  }
  function dispatch4(tbl, k, a, b, c, d) {
    return tbl[k](a, b, c, d);
  }

  // Warm shaped dispatch table across keys & arities.
  const keys = ["add", "sub", "arr", "slop"];
  let sum = 0;
  for (let i = 0; i < 600; i++) {
    const k = keys[i & 3];
    sum += dispatch3(rules, k, i & 7, 2, 1);
    sum += dispatch0(rules, "zero");
    sum += dispatch4(rules, "four", 1, 2, 3, i & 3);
  }

  // Dictionary-mode object (`delete` transitions to DICT).
  const dictTbl = { base: 20, tmp: 1, f(a, b, c) { return this.base + a + b + c; }, g(a, b, c) { return this.base + a * b + c; } };
  delete dictTbl.tmp;
  let dictSum = 0;
  for (let i = 0; i < 400; i++) {
    dictSum += dispatch3(dictTbl, (i & 1) ? "f" : "g", 2, 3, 4);
  }

  // Live slot replacement (no stale callee caching).
  rules.add = function (a, b, c) { return this.base + a * 10 + b + c; };
  const replaced = dispatch3(rules, "add", 3, 2, 1);

  // Throw propagation through stub into caller try/catch.
  let caught = 0;
  for (let i = 0; i < 320; i++) {
    try {
      caught += dispatch3(rules, "boom", i === 319 ? -1 : 1, 0, 0);
    } catch (e) {
      if (e instanceof TypeError && e.message === "neg") caught += 500;
    }
  }

  // Absent / non-callable entry throws TypeError.
  let missErr = "";
  try { dispatch3(rules, "missing", 1, 2, 3); } catch (e) { missErr = e.name; }
  rules.undef = undefined;
  let undefErr = "";
  try { dispatch3(rules, "undef", 1, 2, 3); } catch (e) { undefErr = e.name; }

  // Delete + inherited prototype fallback.
  const proto = { sub(a, b) { return 900 + a - b; } };
  const inherited = Object.create(proto);
  inherited.sub = function (a, b) { return 50 + a - b; };
  let inhSum = 0;
  for (let i = 0; i < 350; i++) {
    if (i === 340) delete inherited.sub;
    inhSum += dispatch3(inherited, "sub", 5, 2, 0);
  }

  // Redefine slot as getter: must run EXACTLY ONCE per call (no double evaluation on fallback).
  let getterCalls = 0;
  Object.defineProperty(rules, "add", {
    get() {
      getterCalls++;
      return function (a, b, c) { return 700 + a + b + c; };
    },
    configurable: true,
  });
  const getterRes = dispatch3(rules, "add", 1, 2, 3) + dispatch3(rules, "add", 4, 5, 6);

  // Proxy receiver trap fires once.
  let proxyGets = 0;
  const px = new Proxy({ k(a) { return a + 88; } }, {
    get(t, p, r) { proxyGets++; return Reflect.get(t, p, r); },
  });
  const pxRes = dispatch3(px, "k", 2, 0, 0);

  // Object key toString() side effect fires once.
  let keyCoerce = 0;
  const objKey = { toString() { keyCoerce++; return "sub"; } };
  const objKeyRes = dispatch3(rules, objKey, 9, 4, 0);

  // Symbol key & Array[Symbol.iterator]().
  let symSum = 0;
  for (let i = 0; i < 320; i++) symSum += dispatch3(rules, sym, 2, 0, 0);
  const it = dispatch0([7, 8], Symbol.iterator);
  const itFirst = it.next().value;

  // Dense Array dispatch table + sparse hole TypeError.
  const handlers = [
    function (x) { return this.length + x; },
    function (x) { return this.length + x * 2; },
  ];
  let arrSum = 0;
  for (let i = 0; i < 400; i++) arrSum += dispatch3(handlers, i & 1, 3, 0, 0);
  const sparse = [function () { return 1; }, , function () { return 2; }];
  let holeErr = "";
  try { dispatch0(sparse, 1); } catch (e) { holeErr = e.name; }

  // globalThis[key]() check.
  globalThis.__step17_fn = function (x) { return x + 333; };
  const gRes = dispatch3(globalThis, "__step17_fn", 7, 0, 0);
  delete globalThis.__step17_fn;

  console.log(
    "17c", sum, dictSum, replaced, caught, missErr, undefErr,
    inhSum, `${getterCalls}:${getterRes}`, `${proxyGets}:${pxRes}`,
    `${keyCoerce}:${objKeyRes}`, `${symSum}:${itFirst}`, `${arrSum}:${holeErr}`, gRes
  );
}

testSuperCtor();
testCallMethodComputed();
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step17_answers_as_node() {
    let expected: &[&str] = &[
        "17ab 3 11200 16 30000 1036 1957 ReferenceError ReferenceError 3:4:span:42:true 5:6:99 501:602:501:602:101:202:alt:z:503:604 TypeError",
        "17c 174750 11800 43 1138 TypeError TypeError 27050 2:1421 1:90 1:15 5120:7 2600:TypeError 340",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step17_all_modes_answer_identically() {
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
        ("no_17a_ctor_slow_mask", "ZIPP_NO_CTOR_SLOW_MASK", "1"),
        ("no_17b_super_ctor_single_hop", "ZIPP_NO_SUPER_CTOR_SINGLE_HOP", "1"),
        ("no_17c_call_computed_stub", "ZIPP_NO_OPT_CALL_COMPUTED_STUB", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step17_answers_as_node")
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
