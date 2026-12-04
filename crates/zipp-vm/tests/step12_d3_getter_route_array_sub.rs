//! Step 12 optimizations:
//! - 12A: Direct `Array` subclass `super()` fast path in `super_parent_direct`,
//!   pooled `take_arr_buf` in `brand_builtin_subclass`, and out-of-line
//!   `ObjMap` recycling in `Heap::replace` (`ZIPP_NO_ARRAY_SUBCLASS_SUPER_FAST`)
//! - 12D: Live `global_route_epoch` check from `cross_table[fid].dyn_flags`
//!   in D3 prologues instead of a stale compile-time `f.route_epoch` immediate
//!   (`ZIPP_NO_D3_LIVE_ROUTE_EPOCH`)
//! - 12E: Off-frame getter Tier O + D3 tier-up accounting (`tick_getter_tier_up`)
//!   in `jit_prop_slow_impl` and non-tainting pure-D3 `ClassGetter` cache fills
//!   in `jit_inline_mega_get_prop` / `ColdTask::InlineMegaGetPropSlow`
//!   (`ZIPP_NO_D3_GETTER_WARM`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-3, nursery-verify, GC-stress, and
//! every individual off-switch.

const PROGRAM: &str = r##"
"use strict";

// 12A: Array subclass super() fast path + ObjMap recycling in Heap::replace
function testArraySubclassSuper() {
  class NodeList extends Array {
    constructor(...args) {
      super(...args);
      this.kind = "list";
    }
  }
  class FixedSub extends Array {
    constructor(n) {
      super(n);
      this.tag = "fixed";
    }
  }
  class EmptySub extends Array {
    constructor() {
      super();
      this.tag = "empty";
    }
  }
  class PairSub extends Array {
    constructor(a, b) {
      super(a, b);
      this.sum = a + b;
    }
  }
  class DeepSub extends PairSub {
    constructor(a, b, c) {
      super(a, b);
      this.push(c);
      this.extra = c;
    }
  }

  let totalLen = 0;
  let totalSum = 0;
  let isArrCount = 0;
  for (let i = 0; i < 600; i++) {
    const e = new EmptySub();
    e.push(i & 7);
    const f = new FixedSub(i & 3);
    const p = new PairSub(i, i + 1);
    const d = new DeepSub(1, 2, i & 15);
    const n = new NodeList("only");
    totalLen += e.length + f.length + p.length + d.length + n.length;
    totalSum += e[0] + p[0] + p[1] + p.sum + d[2] + d.extra + n[0].length;
    if (Array.isArray(e) && (e instanceof EmptySub) && (e instanceof Array)) isArrCount++;
    if (Array.isArray(d) && (d instanceof DeepSub) && (d instanceof PairSub) && (d instanceof Array)) isArrCount++;
  }

  // Edge cases: single non-number arg, 0, float/negative/overflow RangeError, Reflect.construct
  const strOne = new FixedSub("abc");
  const zeroLen = new FixedSub(0);
  let rangeErrs = 0;
  for (const bad of [-1, 1.5, NaN, Infinity, 4294967296]) {
    try {
      new FixedSub(bad);
    } catch (e) {
      if (e instanceof RangeError) rangeErrs++;
    }
  }

  class CustomTarget {}
  const rc = Reflect.construct(PairSub, [10, 20], CustomTarget);
  const rcProtoOk = Object.getPrototypeOf(rc) === CustomTarget.prototype && Array.isArray(rc) && rc.length === 2 && rc[0] === 10 && rc[1] === 20;

  // Mutate prototype chain after warming: class extends a swapped constructor
  class SwapSub extends Array {
    constructor(x) { super(x); }
  }
  const s1 = new SwapSub(2);
  let customSuperCalls = 0;
  function FakeBase(x) {
    customSuperCalls++;
    return { fake: x * 3 };
  }
  Object.setPrototypeOf(SwapSub, FakeBase);
  const s2 = new SwapSub(7);

  console.log("12a", totalLen, totalSum, isArrCount, strOne.length, strOne[0], zeroLen.length, rangeErrs, rcProtoOk, s1.length, s2.fake, customSuperCalls);
}

// 12D: D3 live global_route_epoch check + safe deopt when global binding becomes accessor
function testD3LiveRouteEpoch() {
  globalThis.__s12_val = 10;
  globalThis.__s12_inlined = 5;

  function innerRead(k) {
    return __s12_inlined + k;
  }
  function outerRead(x) {
    return __s12_val + innerRead(x);
  }
  function driver(n) {
    let s = 0;
    for (let i = 0; i < n; i++) {
      s += outerRead(i & 7);
    }
    return s;
  }

  // Warm to Tier O + D3 at initial global_route_epoch
  const sum1 = driver(500);

  // Bump global_route_epoch with an UNRELATED global accessor
  let unrelatedCalls = 0;
  Object.defineProperty(globalThis, "__s12_unrelated_acc", {
    get() { unrelatedCalls++; return 999; },
    configurable: true,
  });
  const sum2 = driver(500);

  // Mutate data value of __s12_val while still directly routable
  globalThis.__s12_val = 20;
  const sum3 = driver(200);

  // Now shadow __s12_val with a getter — MUST stop using direct global slot!
  let valGetCount = 0;
  Object.defineProperty(globalThis, "__s12_val", {
    get() { valGetCount++; return 100; },
    configurable: true,
  });
  const sum4 = driver(50);

  // Now also shadow __s12_inlined (used inside the inlined callee!) with a getter
  let inlinedGetCount = 0;
  Object.defineProperty(globalThis, "__s12_inlined", {
    get() { inlinedGetCount++; return 1000; },
    configurable: true,
  });
  const sum5 = driver(20);

  // Restore data properties
  delete globalThis.__s12_unrelated_acc;
  Object.defineProperty(globalThis, "__s12_val", { value: 1, writable: true, configurable: true, enumerable: true });
  Object.defineProperty(globalThis, "__s12_inlined", { value: 2, writable: true, configurable: true, enumerable: true });
  const sum6 = driver(100);
  delete globalThis.__s12_val;
  delete globalThis.__s12_inlined;

  console.log("12d", sum1, sum2, sum3, sum4, valGetCount, sum5, inlinedGetCount, sum6, unrelatedCalls);
}

// 12E: Off-frame getter Tier O + D3 warming & non-tainting pure-D3 ClassGetter cache fills
function testD3GetterWarm() {
  const VAL = Symbol("val");
  class AttrA {
    constructor(v) { this[VAL] = v; }
    get value() { return this[VAL]; }
  }
  class AttrB extends AttrA {
    constructor(v, extra) { super(v); this.extra = extra; }
  }
  class AttrC {
    constructor(v) { this.x = 1; this._v = v; }
    get value() { return this._v + 1; }
  }
  class Counter {
    constructor() { this._n = 0; }
    get next() { this._n += 1; return this._n; }
  }
  class Boomer {
    constructor(flag) { this.flag = flag; }
    get value() {
      if (this.flag) throw new Error("boom");
      return 7;
    }
  }

  // Pure D3 reader invoking class getters across polymorphic shapes + class_prop_memo fills
  function readValue(obj) {
    return obj ? obj.value : -1;
  }
  function wrapRead(a, b) {
    return readValue(a) + readValue(b);
  }

  const poolA = [], poolB = [], poolC = [];
  for (let i = 0; i < 40; i++) {
    poolA.push(new AttrA(i));
    poolB.push(new AttrB(i * 2, i));
    poolC.push(new AttrC(i * 3));
  }

  // Warm readValue & wrapRead alongside AttrA/AttrB/AttrC getters (off-frame -> Tier O + D3)
  let sum1 = 0;
  for (let r = 0; r < 600; r++) {
    const i = r % 40;
    sum1 += wrapRead(poolA[i], poolB[i]) + readValue(poolC[i]);
  }

  // Mutating getter must execute its side effect every single time (never skipped or doubled)
  const ctr = new Counter();
  function readNext(o) { return o.next; }
  let ctrSum = 0;
  for (let i = 0; i < 400; i++) {
    ctrSum += readNext(ctr);
  }

  // Throwing getter called from warmed D3 reader
  const okBoom = new Boomer(false);
  const badBoom = new Boomer(true);
  let boomOkSum = 0;
  let boomErrs = 0;
  for (let i = 0; i < 350; i++) {
    try {
      boomOkSum += readValue(i === 349 ? badBoom : okBoom);
    } catch (e) {
      if (e.message === "boom") boomErrs++;
    }
  }

  // Own data property shadowing class getter on one instance
  const shadowed = new AttrA(10);
  Object.defineProperty(shadowed, "value", { value: 999, configurable: true });
  const shadowRes = readValue(shadowed) + readValue(poolA[5]);

  // Redefine AttrA.prototype.value after D3 warming -> must take effect immediately
  const origDesc = Object.getOwnPropertyDescriptor(AttrA.prototype, "value");
  Object.defineProperty(AttrA.prototype, "value", {
    get() { return this[VAL] * 10; },
    configurable: true,
  });
  let sumRedef = 0;
  for (let i = 0; i < 100; i++) {
    sumRedef += readValue(poolA[i % 10]) + readValue(poolB[i % 10]);
  }

  // Delete AttrA.prototype.value -> must return undefined
  delete AttrA.prototype.value;
  const afterDel = readValue(poolA[3]);

  // Restore
  Object.defineProperty(AttrA.prototype, "value", origDesc);
  const afterRestore = readValue(poolA[3]);

  console.log("12e", sum1, ctrSum, ctr._n, boomOkSum, boomErrs, shadowRes, sumRedef, String(afterDel), afterRestore);
}

testArraySubclassSuper();
testD3LiveRouteEpoch();
testD3GetterWarm();
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step12_answers_as_node() {
    let expected: &[&str] = &[
        "12a 5100 733436 1200 1 abc 0 5 true 2 21 1",
        "12d 9242 9242 5700 5419 70 22062 20 642 0",
        "12e 70800 80200 400 2443 1 1004 13500 undefined 3",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step12_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("no_d3", "ZIPP_NO_OPT_D3", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("nursery_verify", "ZIPP_NURSERY_VERIFY", "1"),
        ("gc_stress", "ZIPP_GC_STRESS", "1"),
        ("no_12a_array_sub", "ZIPP_NO_ARRAY_SUBCLASS_SUPER_FAST", "1"),
        ("no_12d_live_route", "ZIPP_NO_D3_LIVE_ROUTE_EPOCH", "1"),
        ("no_12e_getter_warm", "ZIPP_NO_D3_GETTER_WARM", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step12_answers_as_node")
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
