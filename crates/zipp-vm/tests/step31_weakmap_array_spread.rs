//! Step 31 (`ZIPP_NO_WEAKMAP_GET_MEMO` + `ZIPP_NO_ARRAY_ARM_PLAIN_FAST` +
//! `ZIPP_NO_SPREAD_ARRAY_FAST`):
//! - 31A: `op = 3` `WeakMap.prototype.get` routing through the 2-way inline
//!   `coll_lookup_memo` stub, with `version_step` on every `WeakMap` mutation
//!   (`set`, `getOrInsert`, `getOrInsertComputed`, `weak_set_proven_fast`,
//!   `weak_coll_delete`) and on minor-GC dead-ephemeron sweeping in
//!   `process_weak_references_minor`.
//! - 31B: `array_arm_method` plain-prototype fast check + `array_cb_run_plain`,
//!   `arr_mirror_live` `array_cb_lane` fast check, and 1-element D3
//!   `Array.prototype.map` fast lane into `alloc_array_single_thin`.
//! - 31C: Direct dense-Array spread in `array_append_op`, non-closing
//!   `array_iter_witness` recording in `builtin_iter_fast`, and `array_ctor`
//!   identity fast check in `Array.from`.
//!
//! Expected lines for `PROGRAM` are Node 24.19.0's exact output across 12
//! modes (default, eager JIT, no-JIT, no-Tier-O, no-D3, deopt-every-1,
//! deopt-every-3, nursery-verify, GC-stress, and each Step 31 off-switch).

const PROGRAM: &str = r##"
const log = (...a) => console.log(a.map(String).join(" "));

// === 31A: WeakMap.prototype.get memoization & invalidation ===
{
  const wmSmall = new WeakMap();
  const wmBig = new WeakMap();
  const keys = [];
  for (let i = 0; i < 90; i++) {
    const k = { id: i };
    keys.push(k);
    wmBig.set(k, i * 10 + 1);
  }
  const k0 = keys[0], k1 = keys[1], kMiss = { id: 999 };
  wmSmall.set(k0, "zero");
  wmSmall.set(k1, "one");

  function probe(m, k) { return m.get(k); }
  function probeCaptured(k) { return wmBig.get(k); }

  let sum = 0;
  let misses = 0;
  for (let i = 0; i < 300; i++) {
    const k = keys[i % keys.length];
    sum += probe(wmBig, k);
    sum += probeCaptured(k);
    if (probe(wmBig, kMiss) === undefined) misses++;
    if (probe(wmSmall, kMiss) === undefined) misses++;
  }
  const beforeOver = probe(wmSmall, k0) + ":" + probe(wmBig, k0);
  // Overwrite both unindexed & indexed
  wmSmall.set(k0, "ZERO2");
  wmBig.set(k0, 7777);
  const afterOver = probe(wmSmall, k0) + ":" + probe(wmBig, k0) + ":" + probeCaptured(k0);
  // Insert after cached miss
  wmSmall.set(kMiss, "found-s");
  wmBig.set(kMiss, 8888);
  const afterIns = probe(wmSmall, kMiss) + ":" + probe(wmBig, kMiss);
  // Delete both unindexed & indexed
  const d1 = wmSmall.delete(k0);
  const d2 = wmBig.delete(k0);
  const afterDel = String(probe(wmSmall, k0)) + ":" + String(probe(wmBig, k0)) + ":" + d1 + ":" + d2;

  // Primitive keys + non-registered symbol key + registered symbol key
  const symWeak = Symbol("weak-key");
  const symReg = Symbol.for("reg-key-step31");
  wmBig.set(symWeak, 4242);
  let primUndef = 0;
  for (let i = 0; i < 100; i++) {
    for (const pk of [null, undefined, 0, 1, -1, 1.5, "abc", "", true, false, symReg]) {
      if (probe(wmBig, pk) === undefined) primUndef++;
    }
  }
  const symHit = probe(wmBig, symWeak);
  wmBig.delete(symWeak);
  const symAfterDel = probe(wmBig, symWeak);

  // Young-key churn forcing minor GC + slot recycling
  const wmChurn = new WeakMap();
  const wmChurnBig = new WeakMap();
  for (let i = 0; i < 80; i++) wmChurnBig.set({ keep: i }, i);
  let churnBad = 0;
  for (let round = 0; round < 60; round++) {
    for (let j = 0; j < 64; j++) {
      const tmp = { r: round, j };
      wmChurn.set(tmp, { tag: round * 100 + j });
      wmChurnBig.set(tmp, { tag: round * 100 + j });
      if (probe(wmChurn, tmp).tag !== round * 100 + j) churnBad++;
      if (probe(wmChurnBig, tmp).tag !== round * 100 + j) churnBad++;
    }
    // Allocate fresh objects likely to recycle freed young slots.
    for (let j = 0; j < 128; j++) {
      const fresh = { f: round, j };
      if (probe(wmChurn, fresh) !== undefined) churnBad++;
      if (probe(wmChurnBig, fresh) !== undefined) churnBad++;
    }
  }

  // Incompatible receivers must throw TypeError
  const wmGet = WeakMap.prototype.get;
  let badRecvErrs = 0;
  for (const r of [new Map(), new Set(), {}, null, undefined, 42, "x"]) {
    try { wmGet.call(r, k1); } catch (e) { if (e instanceof TypeError) badRecvErrs++; }
  }

  // Subclass + patched WeakMap.prototype.get
  class MyWM extends WeakMap {}
  const sub = new MyWM();
  sub.set(k1, 55);
  const subVal = probe(sub, k1);
  const origGet = WeakMap.prototype.get;
  let patchedRes = 0;
  try {
    WeakMap.prototype.get = function(k) { return k === k1 ? 999 : origGet.call(this, k); };
    patchedRes = probe(wmSmall, k1);
  } finally {
    WeakMap.prototype.get = origGet;
  }
  const restoredRes = probe(wmSmall, k1);

  log("31A:", sum, misses, beforeOver, afterOver, afterIns, afterDel,
      primUndef, symHit, symAfterDel, churnBad, badRecvErrs, subVal, patchedRes, restoredRes);
}

// === 31B: Array plain proto dispatch, array_cb_lane mirror, 1-elem D3 map ===
{
  const bump = 3;
  function addOne(x) { return x + 1; }
  function addBump(x) { return x + bump; }
  function getTag(o) { return o.tag; }
  function withCtx(x, i, a) { return this.base + x + i * 10 + a.length * 100; }

  // Warm callbacks to D3 Tier-O
  let mapIntSum = 0;
  let mapUpvalSum = 0;
  let mapObjStr = "";
  let mapCtxSum = 0;
  const ctx = { base: 7 };
  for (let i = 0; i < 300; i++) {
    const r1 = [i].map(addOne);
    const r2 = [i].map(addBump);
    mapIntSum += r1[0];
    mapUpvalSum += r2[0];
    const r3 = [{ tag: i % 2 === 0 ? "a" : "b" }].map(getTag);
    if (i < 6) mapObjStr += r3[0];
    const r4 = [i].map(withCtx, ctx);
    mapCtxSum += r4[0];
  }

  // Deopting & throwing 1-element map callbacks (ensure no double side effects!)
  let sideCalls = 0;
  function maybeDeopt(x) {
    sideCalls++;
    if (x === 150) return { boxed: x };
    if (x === 151) throw new RangeError("boom");
    return x * 2;
  }
  let deoptBox = 0;
  let thrown = 0;
  for (let i = 0; i < 200; i++) {
    try {
      const out = [i].map(maybeDeopt);
      if (i === 150 && out[0].boxed === 150) deoptBox = 1;
    } catch (e) {
      if (e instanceof RangeError && e.message === "boom") thrown++;
    }
  }

  // Own constructor, Symbol.species subclass, custom proto, null proto, own side prop, hole
  class SpArr extends Array {
    static get [Symbol.species]() { return CustomOut; }
  }
  class CustomOut {
    constructor(n) { this.n = n; }
  }
  const sp = new SpArr(1);
  sp[0] = 41;
  const spOut = sp.map(addOne);

  const ownCtorArr = [41];
  ownCtorArr.constructor = { [Symbol.species]: CustomOut };
  const ownCtorOut = ownCtorArr.map(addOne);

  const sideArr = [41];
  sideArr.extra = "hi";
  const sideOut = sideArr.map(addOne);

  const holeArr = new Array(1);
  let holeCalls = 0;
  const holeOut = holeArr.map((x) => { holeCalls++; return x; });
  const holeStillEmpty = !(0 in holeOut) && holeOut.length === 1;

  const customProto = Object.create(Array.prototype);
  customProto.map = function() { return ["shadowed"]; };
  const cpArr = [1];
  Object.setPrototypeOf(cpArr, customProto);
  const cpOut = cpArr.map(addOne);

  const nullProtoArr = [1];
  Object.setPrototypeOf(nullProtoArr, null);
  let nullProtoErr = 0;
  try { nullProtoArr.map(addOne); } catch (e) { if (e instanceof TypeError) nullProtoErr++; }

  // Patched Array.prototype.map
  const origMap = Array.prototype.map;
  let patchedMap = "";
  try {
    Array.prototype.map = function() { return ["patched"]; };
    patchedMap = [5].map(addOne)[0];
  } finally {
    Array.prototype.map = origMap;
  }

  // Other callback methods via plain lane
  let otherSum = 0;
  for (let i = 0; i < 150; i++) {
    const a = [1, 2, 3, 4];
    otherSum += a.filter((x) => x % 2 === 0).length;
    otherSum += a.some((x) => x === 3) ? 1 : 0;
    otherSum += a.every((x) => x > 0) ? 1 : 0;
    otherSum += a.find((x) => x > 2);
    otherSum += a.findIndex((x) => x > 2);
    a.forEach((x) => { otherSum += x; });
  }

  log("31B:", mapIntSum, mapUpvalSum, mapObjStr, mapCtxSum,
      sideCalls, deoptBox, thrown,
      spOut instanceof CustomOut && spOut[0] === 42,
      ownCtorOut instanceof CustomOut && ownCtorOut[0] === 42,
      sideOut[0], holeCalls, holeStillEmpty, cpOut[0], nullProtoErr, patchedMap, otherSum);
}

// === 31C: Direct dense-Array spread, non-closing iter witness, Array.from ===
{
  function spreadTwo(a, b) { return [0, ...a, ...b, 9]; }
  let spSum = 0;
  for (let i = 0; i < 300; i++) {
    // Non-closing `for..of` primes array_iter_witness too
    const src = [i & 7, (i + 1) & 7];
    for (const v of src) { spSum += v; }
    const out = spreadTwo(src, []);
    spSum += out.length + out[1] + out[2];
  }

  // Self-spread via push
  const selfArr = [1, 2, 3];
  selfArr.push(...selfArr);

  // Sparse array with hole inheriting from Array.prototype[1]
  const sparse = [10, , 30];
  let sparseInherited = "";
  const sparsePlain = [...sparse].map(String).join(",");
  Array.prototype[1] = 77;
  try {
    sparseInherited = [...sparse].join(",");
  } finally {
    delete Array.prototype[1];
  }

  // Sloppy-mode mapped arguments spread
  function mappedArgs(a, b) {
    a = 99;
    return [...arguments].join(",");
  }
  const mArgsRes = mappedArgs(1, 2);

  // Own Symbol.iterator on array (side prop) + subclass overriding Symbol.iterator
  const ownIterArr = [1, 2];
  ownIterArr[Symbol.iterator] = function* () { yield 8; yield 9; };
  class IterSub extends Array {
    *[Symbol.iterator]() { yield 5; yield 6; }
  }
  const iterSub = new IterSub(1, 2);

  // Set & String with surrogate pair
  const setSp = [...new Set([3, 1, 3, 2])].join(",");
  const strSp = [..."a\u{1F600}b"].length;

  // Patched Array.prototype[Symbol.iterator]
  const origArrIter = Array.prototype[Symbol.iterator];
  let patchedArrIter = "";
  try {
    Array.prototype[Symbol.iterator] = function* () { yield 42; };
    patchedArrIter = [...[1, 2, 3]].join(",");
  } finally {
    Array.prototype[Symbol.iterator] = origArrIter;
  }

  // Patched %ArrayIteratorPrototype%.next (must invalidate witness!)
  const arrIterProto = Object.getPrototypeOf([][Symbol.iterator]());
  const origNext = arrIterProto.next;
  let patchedNext = "";
  try {
    let n = 0;
    arrIterProto.next = function() {
      return n++ < 2 ? { value: 100 + n, done: false } : { value: undefined, done: true };
    };
    patchedNext = [...[1, 2, 3]].join(",");
  } finally {
    arrIterProto.next = origNext;
  }
  const afterRestore = [...[4, 5]].join(",");

  // Array.from variations
  class SubArr extends Array {}
  function CustomFrom(len) { this.len = len; }
  const af1 = Array.from([1, 2, 3]);
  const af2 = Array.from([1, 2, 3], function(x, i) { return x * this.m + i; }, { m: 10 });
  const af3 = SubArr.from([7, 8]);
  const af4 = Array.from.call(CustomFrom, [1, 2]);
  const af5 = Array.from.call(null, [9, 10]);
  const af6 = Array.from(new Proxy([3, 4], {}));
  let afLoop = 0;
  for (let i = 0; i < 200; i++) {
    afLoop += Array.from([i, i + 1])[1];
  }

  log("31C:", spSum, selfArr.join(","), sparsePlain, sparseInherited, mArgsRes,
      [...ownIterArr].join(","), [...iterSub].join(","), setSp, strSp,
      patchedArrIter, patchedNext, afterRestore,
      Array.isArray(af1) && af1.join(","), af2.join(","),
      af3 instanceof SubArr && af3.join(","),
      af4 instanceof CustomFrom && af4[0] === 1 && af4[1] === 2 && af4.length === 2,
      Array.isArray(af5) && af5.join(","), af6.join(","), afLoop);
}
"##;

const UPSERT_PROGRAM: &str = r##"
"use strict";
// ES2025 WeakMap.prototype.getOrInsert / getOrInsertComputed invalidation check
const wm = new WeakMap();
const k1 = { a: 1 };
const k2 = { a: 2 };
const k3 = { a: 3 };
function g(m, k) { return m.get(k); }
for (let i = 0; i < 200; i++) {
  g(wm, k1);
  g(wm, k2);
  g(wm, k3);
}
const r1 = wm.getOrInsert(k1, 111);
const r1Again = wm.getOrInsert(k1, 222);
const r2 = wm.getOrInsertComputed(k2, () => 333);
const r3 = wm.getOrInsertComputed(k3, (k) => {
  // Re-entrant mutation inside callback must also invalidate cached miss.
  wm.set(k, 444);
  return 555;
});
console.log([r1, r1Again, g(wm, k1), r2, g(wm, k2), r3, g(wm, k3)].join(","));
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step31_answers_as_node() {
    let expected: &[&str] = &[
        "31A: 249600 600 zero:1 ZERO2:7777:7777 found-s:8888 undefined:undefined:true:true 1100 4242 undefined 0 7 55 999 one",
        "31B: 45150 45750 ababab 76950 200 1 1 true true 42 0 true shadowed 1 patched 2850",
        "31C: 5376 1,2,3,1,2,3 10,undefined,30 10,77,30 99,2 8,9 5,6 3,1,2 3 42 101,102 4,5 1,2,3 10,21,32 7,8 true 9,10 3,4 20100",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
    let upsert = run_ok(UPSERT_PROGRAM);
    assert_eq!(upsert, &["111,111,111,333,333,555,555"]);
}

#[test]
fn step31_all_modes_answer_identically() {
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
        ("no_31a_weakmap_memo", "ZIPP_NO_WEAKMAP_GET_MEMO", "1"),
        ("no_31b_array_arm_plain", "ZIPP_NO_ARRAY_ARM_PLAIN_FAST", "1"),
        ("no_31c_spread_array_fast", "ZIPP_NO_SPREAD_ARRAY_FAST", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step31_answers_as_node")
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
