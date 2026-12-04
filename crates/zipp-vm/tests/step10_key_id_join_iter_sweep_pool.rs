//! Step 10 optimizations:
//! - 10A: Pass `key_id` directly from `<stub:mega_prop>` / `<stub:mega_set>`
//!   into `jit_get_prop_miss` / `jit_set_prop_miss` and deduplicate
//!   `Vm::prop_key_id` across `jit_set_prop_miss` & `jit_add_way_hit`
//!   (`ZIPP_NO_MEGA_PASS_KEY_ID`)
//! - 10B: Single-pass `array_join_dense_fast` with 128B stack buffer and
//!   single-spill pooled `Vec<u8>` (`ZIPP_NO_ARRAY_JOIN_FAST`)
//! - 10C: `arr_mirror_live` + `proto_of.raw_bits` + direct-mapped
//!   `array_subproto_iter_memo` in `Vm::builtin_iter_fast`
//!   (`ZIPP_NO_BUILTIN_ITER_ARR_FAST`)
//! - 10D: Tuned `sweep_young_classes` prefetch (`SLOT_AHEAD=12, MAP_AHEAD=6`)
//!   + `OBJ_FLAG_INLINE_ADD` fast-path in `ObjMap::ready_reset`
//!   (`ZIPP_NO_SWEEP_PREFETCH_TUNE`)
//! - 10E: Inline non-default data `PropAttrs::AllData { len, flags }` +
//!   slab-backed `defineProperty(fn, "name"|"length")`, pooled/metadata-
//!   preserving `chain_reseat`/`chain_trim`/`push_known`, extended 7-class
//!   demand-gated `byte_pool` (`32..=2048`), and `arr_pool` miss demand
//!   (`ZIPP_NO_POOL_AND_CHAIN_FAST`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-3, nursery-verify, GC-stress, and
//! every individual off-switch.

const PROGRAM: &str = r##"
"use strict";

// 10A: Megamorphic GetProp/SetProp key_id passthrough across shaped, DICT,
// class instances, ES5 proto chains, function props, AddWay transitions & bailouts.
function testMegaKeyId() {
  class Base {
    constructor(v) { this.v = v; }
    get computed() { return this.v * 2; }
    set computed(x) { this.v = x + 1; }
    tag() { return "base:" + this.v; }
  }
  class Sub extends Base {
    constructor(v, w) { super(v); this.w = w; }
    tag() { return "sub:" + this.v + ":" + this.w; }
  }
  const protoA = { kind: "protoA", read() { return this.x || 0; } };
  const protoB = Object.create(protoA);
  protoB.kind = "protoB";

  const objs = [];
  for (let i = 0; i < 12; i++) {
    const o = {};
    for (let k = 0; k < i; k++) o["p" + k] = k;
    o.x = i + 1;
    objs.push(o);
  }
  // Dictionary object (deleted prop)
  const dict = { a: 1, b: 2, x: 99 };
  delete dict.a;
  objs.push(dict);
  // Class instances
  objs.push(new Base(10));
  objs.push(new Sub(20, 30));
  // ES5 proto chain objects
  const es5a = Object.create(protoA);
  es5a.x = 7;
  const es5b = Object.create(protoB);
  objs.push(es5a, es5b);
  // Function with own props
  const fn = function f() { return 1; };
  fn.x = 50;
  objs.push(fn);

  function readX(o) { return o.x; }
  function readMissing(o) { return o.nope; }
  function readKind(o) { return o.kind; }
  function writeX(o, v) { o.x = v; }
  function addField(o, v) { o.added = v; }

  let sum = 0;
  let undefs = 0;
  let kinds = 0;
  for (let r = 0; r < 120; r++) {
    for (let i = 0; i < objs.length; i++) {
      const o = objs[i];
      const v = readX(o);
      if (v !== undefined) sum += v;
      if (readMissing(o) === undefined) undefs++;
      const k = readKind(o);
      if (k !== undefined) kinds += k.length;
      if (o !== es5b) {
        writeX(o, (v || 0) + 1);
      }
    }
  }
  // AddWay transitions & bailouts (slab growth past 4/8 slots, non-extensible)
  let addedSum = 0;
  for (let r = 0; r < 200; r++) {
    const fresh = (r & 1) === 0 ? { a: r } : { b: r, c: r + 1, d: r + 2, e: r + 3 };
    addField(fresh, r);
    addedSum += fresh.added;
  }
  const sealed = Object.preventExtensions({ a: 1 });
  let sealedThrew = 0;
  try { addField(sealed, 5); } catch (e) { if (e instanceof TypeError) sealedThrew++; }
  // Class setter through megamorphic write
  const setterTargets = [new Base(1), new Sub(2, 3), { computed: 0 }];
  function setComp(o, v) { o.computed = v; }
  for (let r = 0; r < 100; r++) {
    for (let i = 0; i < setterTargets.length; i++) setComp(setterTargets[i], r);
  }
  console.log("10a", sum, undefs, kinds, addedSum, sealedThrew, setterTargets[0].v, setterTargets[1].v, setterTargets[2].computed, dict.x, fn.x);
}

// 10B: Single-pass array_join_dense_fast edge cases
function testArrayJoinFast() {
  function joinArr(a, sep) {
    return arguments.length === 1 ? a.join() : a.join(sep);
  }
  const results = [];
  for (let r = 0; r < 120; r++) {
    const last = r === 119;
    const j0 = joinArr([]);
    const j1 = joinArr([undefined]);
    const j2 = joinArr([null]);
    const j3 = joinArr([,]);
    const j4 = joinArr(["only"]);
    const j5 = joinArr([42]);
    const j6 = joinArr([true]);
    const j7 = joinArr([false]);
    const j8 = joinArr([-0]);
    const j9 = joinArr([1, true, false, null, undefined, , "hi", -7]);
    const j10 = joinArr(["a", "b", "c"], "");
    const j11 = joinArr(["x", "y"], "—");
    const j12 = joinArr(["a", "b"], "🔥");
    // 24..128B stack-to-pool
    const j13 = joinArr(["alpha", "beta", "gamma", "delta", "epsilon", "zeta"], "/");
    // >128B spill-to-pool
    const big = [];
    for (let i = 0; i < 40; i++) big.push("item-" + i);
    const j14 = joinArr(big, "|");
    // >2048B large join
    const huge = [];
    for (let i = 0; i < 160; i++) huge.push("0123456789abcdef");
    const j15 = joinArr(huge, ",");
    // Unpaired surrogates pairing across join boundary
    const j16 = joinArr(["\uD83D", "\uDE00"], "");
    // Cons string element + Cons separator
    const consElem = "hello-world-long-prefix-" + "suffix-part-1234567890";
    const consSep = "::separator-long-left::" + "::separator-long-right::";
    const j17 = joinArr([consElem, consElem], consSep);
    // Float element
    const j18 = joinArr([1.5, -0, NaN, Infinity], ",");
    if (last) {
      results.push(
        j0, j1, j2, j3, j4, j5, j6, j7, j8,
        j9, j10, j11, j12, j13,
        j14.length + ":" + j14.slice(0, 20) + ":" + j14.slice(-15),
        j15.length,
        j16.codePointAt(0).toString(16),
        j17.length,
        j18
      );
    }
  }
  // Empty array with side-effecting separator MUST still invoke ToString(sep)
  const log = [];
  const emptySep = joinArr([], { toString() { log.push("sep-called"); return ","; } });
  // Object element mutating array during join
  const mutArr = [{ toString() { mutArr[1] = "mutated"; return "first"; } }, "orig"];
  const mutRes = joinArr(mutArr, "-");
  // Symbol element must throw TypeError
  let symThrew = false;
  try { joinArr(["a", Symbol("s")], ","); } catch (e) { symThrew = e instanceof TypeError; }
  // Prototype index fallback on hole
  Array.prototype[1] = "fromProto";
  const holeProto = joinArr(["a", , "c"], "-");
  delete Array.prototype[1];
  // Replaced Array.prototype.join
  const origJoin = Array.prototype.join;
  Array.prototype.join = function () { return "CUSTOM"; };
  const customJoin = joinArr(["a", "b"], ",");
  Array.prototype.join = origJoin;
  console.log("10b", results.join(" | "), emptySep, log.join(","), mutRes, symThrew, holeProto, customJoin);
}

// 10C: builtin_iter_fast with Array, Array subclasses (1-hop and 2-hop), overrides & overlays
function testBuiltinIterFast() {
  class NodeList extends Array {}
  class DeepList extends NodeList {}

  function sumIter(xs) {
    let s = 0;
    for (const x of xs) s += x;
    return s;
  }
  function spreadSum(xs) {
    const copy = [...xs];
    return copy.length;
  }

  let total = 0;
  let spreadTotal = 0;
  for (let r = 0; r < 150; r++) {
    const a = [1, 2, 3, 4];
    const nl = new NodeList(5, 6, 7);
    const dl = new DeepList(8, 9);
    total += sumIter(a) + sumIter(nl) + sumIter(dl);
    spreadTotal += spreadSum(a) + spreadSum(nl) + spreadSum(dl);
  }
  // Own @@iterator override on dense array
  const customArr = [1, 2, 3];
  customArr[Symbol.iterator] = function* () { yield 100; yield 200; };
  const customSum = sumIter(customArr);
  // Element getter overlay on dense array
  const overlaid = [10, 20, 30];
  let getterHits = 0;
  Object.defineProperty(overlaid, 1, {
    get() { getterHits++; return 200; },
    enumerable: true,
    configurable: true,
  });
  const overlaySum = sumIter(overlaid);
  // Subclass prototype @@iterator override mid-run
  const nl2 = new NodeList(1, 2, 3);
  const beforeOverride = sumIter(nl2);
  NodeList.prototype[Symbol.iterator] = function* () { yield 999; };
  const afterOverride = sumIter(nl2);
  delete NodeList.prototype[Symbol.iterator];
  // Set & String iterables still work
  let setSum = 0;
  for (const v of new Set([10, 20, 30])) setSum += v;
  let strLen = 0;
  for (const ch of "a🔥b") strLen += ch.length;
  console.log("10c", total, spreadTotal, customSum, overlaySum, getterHits, beforeOverride, afterOverride, setSum, strLen);
}

// 10D & 10E: Young sweep / ready_reset / PropAttrs::AllData { len, flags } /
// slab defineProperty(fn, "name"|"length") / pooled chain_reseat/trim/push_known.
function testSweepPoolAndChain() {
  // fn defineProperty("name" | "length") descriptors, strict reject, materialize, delete, GC churn
  let nameOk = 0;
  let lenOk = 0;
  let strictReject = 0;
  for (let i = 0; i < 600; i++) {
    const fn = function (a, b) { return a + b + i; };
    Object.defineProperty(fn, "name", { value: "fn_" + i });
    if (i % 3 === 0 || i === 599) {
      Object.defineProperty(fn, "length", { value: 5 });
    }
    if (i === 599) {
      const d = Object.getOwnPropertyDescriptor(fn, "name");
      if (d.value === "fn_599" && !d.writable && !d.enumerable && d.configurable) nameOk++;
      const dl = Object.getOwnPropertyDescriptor(fn, "length");
      if (dl.value === 5 && !dl.writable && !dl.enumerable && dl.configurable) lenOk++;
      try { fn.name = "bad"; } catch (e) { if (e instanceof TypeError) strictReject++; }
      // Materialize PropAttrs by adding a default-attr own prop
      fn.extra = 42;
      const d2 = Object.getOwnPropertyDescriptor(fn, "extra");
      if (d2.value === 42 && d2.writable && d2.enumerable && d2.configurable) nameOk++;
      // Redefine name to writable
      Object.defineProperty(fn, "name", { value: "mut", writable: true });
      fn.name = "mut2";
      if (fn.name === "mut2") nameOk++;
      delete fn.name;
      if (Object.getOwnPropertyDescriptor(fn, "name") === undefined) nameOk++;
    }
  }

  // String concat chains: short <=23B trim to SSO, medium 32..2048B byte_pool,
  // UTF-8 non-ASCII, astral emoji, surrogate seam merge, int leaves.
  function makeShort(a, b, c) { return a + ":" + b + ":" + c; }
  function makeMed(p, i, body, tail) { return "<div id=\"" + p + i + "\">" + body + "<!--" + tail + "--></div>"; }
  function makeSurrogate(hi, lo, tag) { return "[" + hi + lo + ":" + tag + "]"; }

  let shortLen = 0;
  let medHash = 0;
  let surCp = 0;
  let utf8Units = 0;
  const body500 = "abcdefghij".repeat(50);
  const body1200 = "0123456789".repeat(120);
  for (let i = 0; i < 400; i++) {
    const s = makeShort("k", i & 7, "v");
    shortLen += s.length;
    const m = makeMed("p", i, (i & 1) === 0 ? body500 : body1200, "end");
    medHash += m.length + m.charCodeAt(m.length - 1);
    const u = makeShort("héllo", "🚀", i);
    utf8Units += u.length;
    const su = makeSurrogate("\uD83D", "\uDE80", i & 3);
    if (i === 399) surCp = su.codePointAt(1);
    // Mixed young objects to stress sweep_young_classes & ready_reset
    const o1 = { a: i, b: i + 1 };
    const o2 = { a: i, b: i + 1, c: i + 2, d: i + 3, e: i + 4 };
    if ((i & 31) === 0) Object.freeze(o1);
    if ((i & 63) === 0) o2[0] = i;
    const arr = [i, i + 1];
    shortLen += o1.a + o2.b + arr.length - i - (i + 1) - 2;
  }
  console.log("10de", nameOk, lenOk, strictReject, shortLen, medHash, utf8Units, surCp.toString(16));
}

testMegaKeyId();
testArrayJoinFast();
testBuiltinIterFast();
testSweepPoolAndChain();
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step10_answers_as_node() {
    let expected: &[&str] = &[
        "10a 149460 2160 1440 19900 1 100 100 99 219 170",
        "10b  |  |  |  | only | 42 | true | false | 0 | 1,true,false,,,,hi,-7 | abc | x—y | a🔥b | alpha/beta/gamma/delta/epsilon/zeta | 309:item-0|item-1|item-2:item-38|item-39 | 2719 | 1f600 | 139 | 1.5,0,NaN,Infinity  sep-called first-mutated true a-fromProto-c CUSTOM",
        "10c 6750 1350 300 240 1 6 999 60 4",
        "10de 4 1 1 2000 377090 4690 1f680",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step10_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("no_d3", "ZIPP_NO_OPT_D3", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("nursery_verify", "ZIPP_NURSERY_VERIFY", "1"),
        ("gc_stress", "ZIPP_GC_STRESS", "1"),
        ("no_10a_keyid", "ZIPP_NO_MEGA_PASS_KEY_ID", "1"),
        ("no_10b_join", "ZIPP_NO_ARRAY_JOIN_FAST", "1"),
        ("no_10c_iter", "ZIPP_NO_BUILTIN_ITER_ARR_FAST", "1"),
        ("no_10d_sweep", "ZIPP_NO_SWEEP_PREFETCH_TUNE", "1"),
        ("no_10e_poolchain", "ZIPP_NO_POOL_AND_CHAIN_FAST", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step10_answers_as_node")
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
