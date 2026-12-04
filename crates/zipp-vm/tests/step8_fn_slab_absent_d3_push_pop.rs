//! Step 8 optimizations:
//! - 8A: Skip redundant mirror prefetches & clears in `ready_closures_refill`
//!   (`ZIPP_NO_READY_REFILL_SKIP_CLEAR`)
//! - 8B: Slab-backed single-property planned `fn_props` side tables with
//!   slab cleanup on `PropsTable` prune/overwrite (`ZIPP_NO_FN_PROP_SLAB`)
//! - 8C: Zero-FFI absent `Func`/`Closure` property lookup in `<stub:mega_prop>`
//!   via `VERSION_FN_PROPS` + `es5_proto_memo` (`ZIPP_NO_FN_ABSENT_MEMO`)
//! - 8D: Cached `StaticKeyPlanData::has_sym_key` for O(1) object-spread symbol
//!   checks (`ZIPP_NO_PLAN_SYM_CACHE`)
//! - 8E: `CommitTailMut` D3 admission of 1-arg `Array.prototype.push` and
//!   0-arg `Array.prototype.pop` (`ZIPP_NO_D3_PUSH_POP`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-3, nursery-verify, GC-stress, and
//! every individual off-switch.

const PROGRAM: &str = r##"
// 1. 8A + 8B: heavy closure creation, ready_closures_refill after mixed pinned-string/closure GC churn,
//    and slab-backed single-prop fn_props growth (1 -> 4 in-slab -> 5+ Vec spill -> delete -> GC prune).
function testReadyAndFnSlab() {
  let sum = 0;
  const keep = [];
  for (let i = 0; i < 4000; i++) {
    // Mix short 1..8B ASCII strings (pinned in upvals_mirror/this_mirror) with closures
    const s = ("k" + (i & 255)).slice(0);
    if (s.length === 99) sum++;
    const x = i;
    const fn = () => x + 1;
    if ((i & 3) === 0) {
      fn.shouldTestNextSiblings = (i & 7) === 0;
    }
    if ((i & 63) === 0) {
      // Grow 1 -> 2 -> 3 -> 4 (in-place slab) -> 5 -> 6 (spill to Vec)
      fn.p2 = i + 2;
      fn.p3 = i + 3;
      fn.p4 = i + 4;
      fn.p5 = i + 5;
      fn.p6 = { v: i };
      sum += fn.p2 + fn.p5 + fn.p6.v;
      delete fn.p3;
      if ("p3" in fn) sum += 100000;
    }
    if ((i & 127) === 0) keep.push(fn);
    sum += fn();
  }
  // Verify kept old-gen slab fn_props survived minor + major GC
  let keptSum = 0;
  for (const f of keep) {
    keptSum += (f.shouldTestNextSiblings ? 1 : 0) + (f.p4 || 0) + (f.p6 ? f.p6.v : 0);
  }
  // Also test class extends Function moving fn_props across Reflect.construct
  class SubFn extends Function {}
  const sf = new SubFn("a", "return a * 3;");
  sf.tag = 77;
  console.log("fnSlab", sum, keptSum, sf(4), sf.tag);
}

// 2. 8C: zero-FFI absent Func/Closure prop memo across plain, arrow, closure, async, generator,
//    async generator, own prop add/defineProperty/delete, Function.prototype & sub-prototype patching,
//    Object.setPrototypeOf, and virtual own properties (name/length/prototype/call/apply/bind).
function testFnAbsentMemo() {
  function readTag(f) { return f.missingTag; }
  function readTag2(f) { return f.missingTag2; }
  function readTag3(f) { return f.missingTag3; }
  function readTag4(f) { return f.missingTag4; }
  function readTag5(f) { return f.missingTag5; }
  function readTag6(f) { return f.missingTag6; }
  function readTag7(f) { return f.missingTag7; }

  const plainFns = [];
  for (let i = 0; i < 600; i++) {
    const v = i;
    plainFns.push(i % 2 === 0 ? (function named(a) { return a + v; }) : ((a) => a + v));
  }
  const asyncFn = async function af() { return 1; };
  const genFn = function* gf() { yield 1; };
  const asyncGenFn = async function* agf() { yield 1; };

  let undefCount = 0;
  for (let r = 0; r < 2; r++) {
    for (let i = 0; i < plainFns.length; i++) {
      if (readTag(plainFns[i]) === undefined) undefCount++;
      if (readTag2(plainFns[i]) === undefined) undefCount++;
      if (readTag3(plainFns[i]) === undefined) undefCount++;
      if (readTag4(plainFns[i]) === undefined) undefCount++;
      if (readTag5(plainFns[i]) === undefined) undefCount++;
      if (readTag6(plainFns[i]) === undefined) undefCount++;
      if (readTag7(plainFns[i]) === undefined) undefCount++;
    }
    if (readTag(asyncFn) === undefined) undefCount++;
    if (readTag(genFn) === undefined) undefCount++;
    if (readTag(asyncGenFn) === undefined) undefCount++;
  }

  // Own prop added via plain assignment and via Object.defineProperty AFTER memo seeded
  plainFns[10].missingTag = 42;
  Object.defineProperty(plainFns[11], "missingTag", { value: 43, configurable: true });
  const ownHits = [readTag(plainFns[10]), readTag(plainFns[11]), readTag(plainFns[12])];
  delete plainFns[10].missingTag;
  const afterDel = readTag(plainFns[10]);

  // Virtual properties must stay intact
  const virt = [plainFns[0].name, plainFns[0].length, typeof plainFns[0].call, typeof plainFns[0].bind];

  // Object.setPrototypeOf on a single function
  Object.setPrototypeOf(plainFns[20], { missingTag7: 707 });
  const reproto = [readTag7(plainFns[20]), readTag7(plainFns[21])];

  // Patching Function.prototype, Object.prototype, and dynamic function sub-prototypes
  Function.prototype.missingTag2 = 202;
  const fpPatch = [readTag2(plainFns[0]), readTag2(asyncFn), readTag2(genFn)];
  delete Function.prototype.missingTag2;

  Object.prototype.missingTag3 = 303;
  const opPatch = [readTag3(plainFns[0]), readTag3(asyncGenFn)];
  delete Object.prototype.missingTag3;

  const AsyncFnProto = Object.getPrototypeOf(asyncFn);
  AsyncFnProto.missingTag4 = 404;
  const afPatch = [readTag4(asyncFn), readTag4(plainFns[0])];
  delete AsyncFnProto.missingTag4;

  const GenFnProto = Object.getPrototypeOf(genFn);
  GenFnProto.missingTag5 = 505;
  const gfPatch = [readTag5(genFn), readTag5(plainFns[0])];
  delete GenFnProto.missingTag5;

  const AsyncGenFnProto = Object.getPrototypeOf(asyncGenFn);
  AsyncGenFnProto.missingTag6 = 606;
  const agfPatch = [readTag6(asyncGenFn), readTag6(plainFns[0])];
  delete AsyncGenFnProto.missingTag6;

  console.log("fnAbsent", undefCount, ownHits.join(","), String(afterDel), virt.join(","),
    reproto.join(","), fpPatch.join(","), opPatch.join(","), afPatch.join(","),
    gfPatch.join(","), agfPatch.join(","));
}

// 3. 8D: StaticKeyPlanData::has_sym_key cached O(1) symbol check in object spread
function testSpreadSymCache() {
  const sym = Symbol("s");
  let sum = 0;
  for (let i = 0; i < 600; i++) {
    const plain = { a: i, b: i + 1, c: i + 2, d: i + 3 };
    const c1 = { ...plain };
    const c2 = { z: 10, ...plain };
    sum += c1.a + c1.d + c2.z + c2.b;
    if ((i & 15) === 0) {
      const withSym = { a: i, [sym]: i * 2 };
      const c3 = { ...withSym };
      const c4 = { q: 1, ...withSym };
      sum += c3.a + c3[sym] + c4[sym];
    }
    if ((i & 31) === 0) {
      const withElem = { 0: i, a: 5 };
      const c5 = { ...withElem };
      sum += c5[0] + c5.a;
    }
  }
  console.log("spreadSym", sum);
}

// 4. 8E: CommitTailMut D3 MethodIntr::Push (1-arg) and MethodIntr::Pop (0-arg)
function testD3PushPop() {
  function tailPush(arr, v) { return arr.push(v); }
  function tailPop(arr) { return arr.pop(); }
  function tailPushCond(arr, v, flag) {
    if (!flag) return -1;
    return arr.push(v);
  }
  function tailPopCond(arr, flag) {
    if (!flag) return -2;
    return arr.pop();
  }

  const a = [];
  let pushSum = 0;
  let popSum = 0;
  // Warm up through capacity growths (0 -> 4 -> 8 -> 16 -> 32 -> 64) + ints + floats + objects (old->young!)
  for (let i = 0; i < 500; i++) {
    pushSum += tailPush(a, i);
    pushSum += tailPushCond(a, i + 0.5, (i & 1) === 0);
    if ((i & 7) === 0) {
      pushSum += tailPush(a, { n: i });
    }
    if (a.length > 40) {
      const x = tailPop(a);
      popSum += typeof x === "object" ? x.n : x;
      const y = tailPopCond(a, (i & 3) !== 0);
      popSum += typeof y === "object" ? y.n : y;
    }
  }
  // Drain to empty and pop past empty -> undefined
  while (a.length > 0) {
    const x = tailPop(a);
    popSum += typeof x === "object" ? x.n : x;
  }
  const emptyPop = tailPop(a);

  // Holey array pop -> must decline cleanly
  const holey = [1, , , ];
  const hp1 = tailPop(holey);
  const hp2 = tailPop(holey);
  const hp3 = tailPop(holey);

  // Non-array object with custom push/pop -> must decline cleanly
  const custom = { items: [], push(v) { this.items.push(v * 10); return this.items.length; }, pop() { return this.items.pop(); } };
  const cpLen = tailPush(custom, 7);
  const cpVal = tailPop(custom);

  // Array subclass
  class SubArr extends Array {}
  const sa = new SubArr();
  const saLen = tailPush(sa, 99);
  const saVal = tailPop(sa);

  // Patched Array.prototype.pop -> must invalidate proto guard & run patch
  const origPop = Array.prototype.pop;
  Array.prototype.pop = function() { return 12345; };
  const patchedPop = tailPop([1, 2]);
  Array.prototype.pop = origPop;
  const restoredPop = tailPop([1, 2]);

  console.log("d3PushPop", pushSum, popSum, String(emptyPop), String(hp1), String(hp2), hp3, cpLen, cpVal, saLen, saVal, patchedPop, restoredPop);
}

testReadyAndFnSlab();
testFnAbsentMemo();
testSpreadSymCache();
testD3PushPop();
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected error: {e}"))
        .output
}

#[test]
fn step8_answers_as_node() {
    let expected: &[&str] = &[
        "fnSlab 8377417 127136 12 77",
        "fnAbsent 8406 42,43, undefined named,1,function,function 707, 202,202,202 303,303 404, 505, 606,",
        "spreadSym 609307",
        "d3PushPop 32591 202511 undefined undefined undefined 1 1 70 1 99 12345 2",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step8_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("no_d3", "ZIPP_NO_OPT_D3", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("nursery_verify", "ZIPP_NURSERY_VERIFY", "1"),
        ("gc_stress", "ZIPP_GC_STRESS", "1"),
        ("no_8a_refill", "ZIPP_NO_READY_REFILL_SKIP_CLEAR", "1"),
        ("no_8b_fnslab", "ZIPP_NO_FN_PROP_SLAB", "1"),
        ("no_8c_fnabsent", "ZIPP_NO_FN_ABSENT_MEMO", "1"),
        ("no_8d_plansym", "ZIPP_NO_PLAN_SYM_CACHE", "1"),
        ("no_8e_d3pushpop", "ZIPP_NO_D3_PUSH_POP", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step8_answers_as_node")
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
