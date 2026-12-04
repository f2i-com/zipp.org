//! Step 11 optimizations:
//! - 11A: Wide inline cell upvalues (`INLINE_UPVALS_CAP = 10` inside existing
//!   48B `Upvals` enum, `UPVAL_MIRROR_INLINE_IDX_BIT` tag, zero-FFI
//!   `PlainClosurePlan` & `ready_closures` for `4..=10`-cell closures)
//!   (`ZIPP_NO_INLINE_UPVALS_WIDE`)
//! - 11B: `VERSION_FN_PROPS` guard in `<stub:mega_set>` `check_fn_dict` +
//!   hot-mirror-first `jit_set_prop_miss` & `set_fn_prop_plain_fast_fid`
//!   (`ZIPP_NO_MEGA_SET_FN_GUARD`)
//! - 11C: Zero-allocation `callable_intrinsic_value` ("name") + borrowed-key
//!   `has_property` across TypedArray / Class / exotic receivers
//!   (`ZIPP_NO_ZERO_ALLOC_INTRINSIC_HAS`)
//! - 11D: Pooled `Heap::take_arr_buf` dense array spread in
//!   `spread_array_elements` (`ZIPP_NO_SPREAD_ARR_POOL`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-3, nursery-verify, GC-stress, and
//! every individual off-switch.

const PROGRAM: &str = r##"
"use strict";

// 11A: Wide inline cell upvalues (0..=12 captures), nested parent->child captures,
// arrows with lexical this + 6 cells, Array HOF callbacks, eval, and GC churn.
function testWideUpvals() {
  function makeN(n, seed) {
    let v0 = seed + 0, v1 = seed + 1, v2 = seed + 2, v3 = seed + 3;
    let v4 = seed + 4, v5 = seed + 5, v6 = seed + 6, v7 = seed + 7;
    let v8 = seed + 8, v9 = seed + 9, v10 = seed + 10, v11 = seed + 11;
    // Mutate after capture so every binding is cell-backed (not Upvals::Vals).
    let fn;
    if (n === 0) {
      fn = function () { return 7; };
    } else if (n === 1) {
      fn = function (d) { v0 += d; return v0; };
    } else if (n === 2) {
      fn = function (d) { v0 += d; v1 += d; return v0 + v1; };
    } else if (n === 3) {
      fn = function (d) { v0 += d; v1 += d; v2 += d; return v0 + v1 + v2; };
    } else if (n === 4) {
      fn = function (d) { v0 += d; v1 += d; v2 += d; v3 += d; return v0 + v1 + v2 + v3; };
    } else if (n === 5) {
      fn = function (d) { v0 += d; v1 += d; v2 += d; v3 += d; v4 += d; return v0 + v1 + v2 + v3 + v4; };
    } else if (n === 6) {
      fn = function (d) {
        v0 += d; v1 += d; v2 += d; v3 += d; v4 += d; v5 += d;
        return v0 + v1 + v2 + v3 + v4 + v5;
      };
    } else if (n === 8) {
      fn = function (d) {
        v0 += d; v1 += d; v2 += d; v3 += d; v4 += d; v5 += d; v6 += d; v7 += d;
        return v0 + v1 + v2 + v3 + v4 + v5 + v6 + v7;
      };
    } else if (n === 10) {
      fn = function (d) {
        v0 += d; v1 += d; v2 += d; v3 += d; v4 += d;
        v5 += d; v6 += d; v7 += d; v8 += d; v9 += d;
        return v0 + v1 + v2 + v3 + v4 + v5 + v6 + v7 + v8 + v9;
      };
    } else if (n === 11) {
      fn = function (d) {
        v0 += d; v1 += d; v2 += d; v3 += d; v4 += d;
        v5 += d; v6 += d; v7 += d; v8 += d; v9 += d; v10 += d;
        return v0 + v1 + v2 + v3 + v4 + v5 + v6 + v7 + v8 + v9 + v10;
      };
    } else {
      fn = function (d) {
        v0 += d; v1 += d; v2 += d; v3 += d; v4 += d; v5 += d;
        v6 += d; v7 += d; v8 += d; v9 += d; v10 += d; v11 += d;
        return v0 + v1 + v2 + v3 + v4 + v5 + v6 + v7 + v8 + v9 + v10 + v11;
      };
    }
    v0 += 1; v1 += 1; v2 += 1; v3 += 1; v4 += 1; v5 += 1;
    v6 += 1; v7 += 1; v8 += 1; v9 += 1; v10 += 1; v11 += 1;
    return fn;
  }

  const counts = [0, 1, 2, 3, 4, 5, 6, 8, 10, 11, 12];
  let total = 0;
  for (let round = 0; round < 320; round++) {
    for (let ci = 0; ci < counts.length; ci++) {
      const f = makeN(counts[ci], round & 7);
      total += f(1) + f(2);
    }
  }

  // Nested ParentUpval capture chain (6-cell parent -> 4-cell, 8-cell, 11-cell children) + arrow lexical `this`.
  function makeNested(base) {
    let a0 = base, a1 = base + 1, a2 = base + 2, a3 = base + 3, a4 = base + 4, a5 = base + 5;
    const obj = {
      tag: base * 10,
      build() {
        let b0 = 1, b1 = 2;
        const arr6 = (x) => {
          a0 += x; a1 += x; a2 += x; a3 += x; a4 += x; a5 += x;
          return this.tag + a0 + a1 + a2 + a3 + a4 + a5;
        };
        const child8 = function (x) {
          a0 += x; a1 += x; a2 += x; a3 += x; a4 += x; a5 += x; b0 += x; b1 += x;
          return a0 + a1 + a2 + a3 + a4 + a5 + b0 + b1;
        };
        b0 += 10; b1 += 20;
        return [arr6, child8];
      }
    };
    a0++; a1++; a2++; a3++; a4++; a5++;
    return obj.build();
  }
  let nestedSum = 0;
  for (let i = 0; i < 300; i++) {
    const [arr6, child8] = makeNested(i & 15);
    nestedSum += arr6(1) + child8(2) + arr6(0);
  }

  // Array HOF callback with 6 and 10 mutable cells (exercises native upvals_mirror path).
  const nums = [1, 2, 3, 4, 5, 6, 7, 8];
  let hofSum = 0;
  for (let r = 0; r < 120; r++) {
    let c0 = r, c1 = 1, c2 = 2, c3 = 3, c4 = 4, c5 = 5, c6 = 6, c7 = 7, c8 = 8, c9 = 9;
    const mapped = nums.map((x) => {
      c0 += x; c1++; c2++; c3++; c4++; c5++; c6++; c7++; c8++; c9++;
      return c0 + c1 + c2 + c3 + c4 + c5 + c6 + c7 + c8 + c9;
    });
    c0 += 1; c9 += 1;
    hofSum += mapped[mapped.length - 1];
  }

  // Eval reading/writing a 6-cell closure (exercises jit_tierc_cell with UPVAL_MIRROR_INLINE_IDX_BIT).
  function makeEval6(k) {
    let e0 = k, e1 = k + 1, e2 = k + 2, e3 = k + 3, e4 = k + 4, e5 = k + 5;
    const f = function (flag) {
      e0 += 1; e1 += 2; e2 += 3; e3 += 4; e4 += 5; e5 += 6;
      if (flag) return eval("e0 + e1 + e2 + e3 + e4 + e5");
      return e0 + e5;
    };
    e0 += 10; e5 += 20;
    return f;
  }
  let evalSum = 0;
  const ef = makeEval6(3);
  for (let i = 0; i < 400; i++) {
    evalSum += ef(i === 399);
  }

  console.log("11a", total, nestedSum, hofSum, evalSum);
}

// 11B: Megamorphic SetProp on fresh & repeat Func/Closure + non-plain receivers.
function testMegaSetFnGuard() {
  function setTag(o, v) { o.tag = v; }
  function setFlag(o, v) { o.flag = v; }
  function readTag(o) { return o.tag; }

  class Box { constructor(x) { this.x = x; } }
  const dict = { a: 1, tag: 0 };
  delete dict.a;

  let fnReadSum = 0;
  let objReadSum = 0;
  let strictErrors = 0;

  for (let i = 0; i < 350; i++) {
    let k = i;
    const clo = function (x) { return x + k; };
    k++;
    const plain = (i & 1) === 0 ? { x: i } : { y: i, z: i + 1 };
    const box = new Box(i);

    // First-time set on fresh closure (VERSION_FN_PROPS unset -> fast miss -> slab alloc)
    setTag(clo, i * 2);
    setFlag(clo, (i & 1) === 0);
    // Repeat overwrite on same closure (VERSION_FN_PROPS set -> dict_prop_memo hit)
    setTag(clo, i * 2 + 1);
    fnReadSum += readTag(clo) + (clo.flag ? 1 : 0);

    // Interleave shaped, DICT, and class objects at same megamorphic sites
    setTag(plain, i + 3);
    setTag(box, i + 5);
    setTag(dict, i + 7);
    objReadSum += readTag(plain) + readTag(box) + readTag(dict);
  }

  // Non-writable own property on closure & frozen closure must throw in strict mode.
  const nwFn = function () {};
  Object.defineProperty(nwFn, "tag", { value: 99, writable: false, configurable: true });
  try { setTag(nwFn, 100); } catch (e) { if (e instanceof TypeError) strictErrors++; }
  if (nwFn.tag === 99) strictErrors += 10;

  const frzFn = function () {};
  Object.freeze(frzFn);
  try { setTag(frzFn, 100); } catch (e) { if (e instanceof TypeError) strictErrors++; }

  // RegExp lastIndex & Map/Set own props interleaved at megamorphic site
  const re = /a/g;
  const mp = new Map();
  const st = new Set();
  for (let i = 0; i < 100; i++) {
    re.lastIndex = i & 3;
    setTag(mp, i);
    setTag(st, i + 1);
  }
  console.log("11b", fnReadSum, objReadSum, strictErrors, re.lastIndex, mp.tag, st.tag);
}

// 11C: Zero-alloc callable_intrinsic_value("name") & borrowed-key has_property.
function testIntrinsicAndHas() {
  function alpha(a, b) { return a + b; }
  const anon = (function () { return function () {}; })();
  let cap = 1;
  function beta(x) { return x + cap; }
  cap++;
  const evalFn = eval("(function gamma(a,b,c){ return a+b+c; })");
  class ShortCls {
    static sVal = 42;
    static get sGet() { return 7; }
    static set sSet(v) {}
  }
  class SubCls extends ShortCls {}
  class A_very_long_class_name_that_exceeds_sixty_four_bytes_for_stack_buffer_fallback_test {}
  const bound = alpha.bind(null, 1);
  const custom = function orig() {};
  Object.defineProperty(custom, "name", { value: "overridden", configurable: true });
  const deleted = function gone() {};
  delete deleted.name;
  let resolver;
  new Promise((res) => { resolver = res; });

  const callables = [
    alpha, anon, beta, evalFn, ShortCls, SubCls,
    A_very_long_class_name_that_exceeds_sixty_four_bytes_for_stack_buffer_fallback_test,
    Array.prototype.map, Math.max, Object.keys, bound, custom, deleted, resolver
  ];

  let nameHash = 0;
  for (let r = 0; r < 120; r++) {
    for (let i = 0; i < callables.length; i++) {
      const n = callables[i].name;
      nameHash += n.length + (n.length > 0 ? n.charCodeAt(0) : 0);
    }
  }
  const namesSnapshot = callables.map((c) => c.name).join("|");

  // has_property (`in`) across TypedArray, Class, Func, Closure, RegExp, Map, Boxed String
  const ta = new Int32Array([10, 20, 30]);
  ta.customTa = 1;
  const re = /xyz/g;
  re.customRe = 2;
  const fnProp = function named() {};
  fnProp.ownK = 3;
  const arrow = () => 1;
  const mp = new Map();
  mp.ownM = 4;
  const boxedStr = new String("abcd");

  // Dynamic cons string keys to exercise both flat_k and owned_k paths
  const mkKey = (a, b) => a + b;
  let hasBits = 0;
  for (let r = 0; r < 120; r++) {
    const kSub = mkKey("sub", "array");
    const kProto = mkKey("proto", "type");
    const kLast = mkKey("last", "Index");
    let b = 0;
    if (0 in ta) b |= 1;
    if ("2" in ta) b |= 2;
    if (5 in ta) b |= 4;
    if ("-0" in ta) b |= 8;
    if ("customTa" in ta) b |= 16;
    if (kSub in ta) b |= 32;
    if (kProto in SubCls) b |= 64;
    if ("sVal" in SubCls) b |= 128;
    if ("sGet" in SubCls) b |= 256;
    if ("sSet" in SubCls) b |= 512;
    if ("missingStatic" in SubCls) b |= 1024;
    if ("ownK" in fnProp) b |= 2048;
    if (kProto in fnProp) b |= 4096;
    if (kProto in arrow) b |= 8192;
    if ("call" in fnProp) b |= 16384;
    if (kLast in re) b |= 32768;
    if ("customRe" in re) b |= 65536;
    if ("exec" in re) b |= 131072;
    if ("ownM" in mp) b |= 262144;
    if ("get" in mp) b |= 524288;
    if ("2" in boxedStr) b |= 1048576;
    if ("9" in boxedStr) b |= 2097152;
    if ("length" in boxedStr) b |= 4194304;
    hasBits = b;
  }
  console.log("11c", nameHash, hasBits, namesSnapshot);
}

// 11D: Pooled dense array spread (`[...arr]`, `fn(...arr)`, `Array.from(arr)`).
function testSpreadArrPool() {
  const empty = [];
  const small = [1, 2, 3, 4, 5];
  const med64 = Array.from({ length: 64 }, (_, i) => i);
  const edge128 = Array.from({ length: 128 }, (_, i) => i);
  const big200 = Array.from({ length: 200 }, (_, i) => i);

  let sum = 0;
  function sumArgs() {
    let s = 0;
    for (let i = 0; i < arguments.length; i++) s += arguments[i];
    return s;
  }

  for (let r = 0; r < 250; r++) {
    const a0 = [...empty];
    const a1 = [...small];
    const a2 = [9, ...small, 10];
    const a3 = [...med64];
    const a4 = [...edge128];
    const a5 = [...big200];
    sum += a0.length + a1[4] + a2.length + a3[63] + a4[127] + a5[199];
    sum += sumArgs(...small);
    if ((r & 15) === 0) {
      const f1 = Array.from(med64);
      sum += f1[32];
    }
  }

  // Sparse array with holes (must resolve through prototype, never skip holes)
  const sparse = [1, , 3];
  Array.prototype[1] = 77;
  let sparseCopy;
  try {
    sparseCopy = [...sparse];
  } finally {
    delete Array.prototype[1];
  }

  // Array with defineProperty getter overlay at index 1
  const overlay = [10, 20, 30];
  let getterHits = 0;
  Object.defineProperty(overlay, "1", {
    get() { getterHits++; return 200; },
    enumerable: true,
    configurable: true,
  });
  const overlayCopy = [...overlay];

  // Array with custom Symbol.iterator
  const customIter = [1, 2, 3];
  customIter[Symbol.iterator] = function* () { yield 99; yield 100; };
  const customCopy = [...customIter];

  console.log("11d", sum, sparseCopy.join(","), overlayCopy.join(","), getterHits, customCopy.join(","));
}

testWideUpvals();
testMegaSetFnGuard();
testIntrinsicAndHas();
testSpreadArrPool();
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step11_answers_as_node() {
    let expected: &[&str] = &[
        "11a 408960 127188 25500 583422",
        "11b 122675 188475 12 3 99 100",
        "11c 144600 6282227 alpha||beta|gamma|ShortCls|SubCls|A_very_long_class_name_that_exceeds_sixty_four_bytes_for_stack_buffer_fallback_test|map|max|keys|bound alpha|overridden||",
        "11d 104512 1,77,3 10,200,30 1 99,100",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step11_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("no_d3", "ZIPP_NO_OPT_D3", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("nursery_verify", "ZIPP_NURSERY_VERIFY", "1"),
        ("gc_stress", "ZIPP_GC_STRESS", "1"),
        ("no_11a_wide_upvals", "ZIPP_NO_INLINE_UPVALS_WIDE", "1"),
        ("no_11b_megaset_fn", "ZIPP_NO_MEGA_SET_FN_GUARD", "1"),
        ("no_11c_intrinsic_has", "ZIPP_NO_ZERO_ALLOC_INTRINSIC_HAS", "1"),
        ("no_11d_spread_pool", "ZIPP_NO_SPREAD_ARR_POOL", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step11_answers_as_node")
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
