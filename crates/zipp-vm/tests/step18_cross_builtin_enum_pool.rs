//! Step 18 optimizations:
//! - 18A: Zero-FFI `String`/`Number`/`Boolean` identity fast path in
//!   `<stub:cross3_dyn>` and read-only `IC_MISS_LIMIT` exit in
//!   `ic_note_uncached_callee` (`ZIPP_NO_CROSS_BUILTIN_FAST`)
//! - 18B: Empty-shape shortcut and pooled `Heap::take_arr_from_slice` backing
//!   buffer in `object_enum_own` for cached `Object.keys` (`ZIPP_NO_ENUM_KEYS_POOL`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and every individual off-switch.

const PROGRAM: &str = r##"
"use strict";

function testCrossBuiltins() {
  // Activate JIT_SLOW_TRUTHY_HEAP.
  const emptyDyn = ("xyz").slice(3);
  const zeroBig = 0n;
  const falsyCheck = (!emptyDyn ? 1 : 0) + (!zeroBig ? 2 : 0);

  const $S = String;
  const $N = Number;
  const $B = Boolean;

  function call1(fn, x) { return fn(x); }
  function call0(fn) { return fn(); }
  function call2(fn, x, y) { return fn(x, y); }
  function callStr(x) { return $S(x); }
  function callNum(x) { return $N(x); }
  function callBool(x) { return $B(x); }

  let sLen = 0, nSum = 0, bTrue = 0;
  let extraCount = 0;
  const bump = () => { extraCount++; return 99; };

  // Warm up into Tier O + cross3_dyn past IC_MISS_LIMIT.
  const rope = ("hello_" + "world_").repeat(3) + "end";
  const slice = rope.slice(6, 17);
  const utf8 = "héllo_🚀";
  for (let i = 0; i < 600; i++) {
    sLen += callStr("abc").length;
    sLen += callStr("").length;
    sLen += callStr(emptyDyn).length;
    sLen += callStr(utf8).length;
    sLen += callStr(slice).length;
    sLen += call0($S).length;
    sLen += call1($S, i & 1 ? "xy" : "z").length;

    nSum += callNum(i);
    nSum += callNum(1.5);
    nSum += callNum(-0.5);
    nSum += call0($N);
    nSum += call1($N, -2);

    if (callBool((i & 1) === 0)) bTrue++;
    if (call0($B)) bTrue += 1000;
    if (call1($B, (i % 3) === 0)) bTrue++;
  }

  // Edge values for String().
  let side = 0;
  const sExtra = call2($S, "keep", bump());
  const sInt = callStr(42);
  const sNeg0 = callStr(-0);
  const sNull = callStr(null);
  const sUndef = callStr(undefined);
  const sBool = callStr(true);
  const sSym = callStr(Symbol("tag"));
  const sBox = callStr(new String("boxed"));
  const sObj = callStr({ toString() { side += 1; return "via_toString"; } });
  let sThrow = "";
  try { callStr({ toString() { throw new RangeError("sboom"); } }); } catch (e) { sThrow = e.name; }

  // Edge values for Number().
  const nNeg0 = Object.is(callNum(-0), -0);
  const nMinI32 = callNum(-2147483648);
  const nInf = callNum(Infinity) === Infinity && callNum(-Infinity) === -Infinity;
  const nNaN = Number.isNaN(callNum(NaN));
  const nStr = callNum("123.25");
  const nEmpty = callNum("");
  const nTrue = callNum(true);
  const nFalse = callNum(false);
  const nNull = callNum(null);
  const nUndefNaN = Number.isNaN(callNum(undefined));
  const nBigSmall = callNum(7n);
  const nBigHeap = callNum(100000000000000000000n) === 1e20;
  const nBox = callNum(new Number(9));
  const nObj = callNum({ valueOf() { side += 10; return 77; } });
  const nExtra = call2($N, 55, bump());
  let nSymErr = "";
  try { callNum(Symbol("n")); } catch (e) { nSymErr = e.name; }

  // Edge values for Boolean().
  const bVals = [
    callBool(true), callBool(false), callBool(0), callBool(-0), callBool(1),
    callBool(NaN), callBool(""), callBool(emptyDyn), callBool("x"),
    callBool(0n), callBool(1n), callBool(null), callBool(undefined),
    callBool({}), callBool(Symbol("b")), call2($B, false, bump()),
  ].map(v => v ? "1" : "0").join("");

  // new String/Number/Boolean must stay wrapper objects, and .call/.apply work.
  const wrapOk = typeof new $S("a") === "object" && typeof new $N(1) === "object" && typeof new $B(false) === "object";
  const caOk = $S.call({}, "ok") === "ok" && $S.apply({}, ["ap"]) === "ap" && $N.call(null, 8) === 8 && $B.call(null, true) === true;

  // Dynamic callee switching from builtin/native past IC_MISS_LIMIT to JS closure.
  let dynFn = $S;
  function runDyn(x) { return dynFn(x); }
  let dynOut = 0;
  for (let i = 0; i < 400; i++) dynOut += runDyn("ab").length;
  dynFn = (x) => "custom:" + x;
  const swStr = runDyn("z");

  let natFn = Array.isArray;
  function runNat(x) { return natFn(x); }
  let natCnt = 0;
  for (let i = 0; i < 400; i++) if (runNat([])) natCnt++;
  natFn = (x) => x.length === 3;
  const swNat = runNat([1, 2, 3]);

  // Shadowing globalThis.String.
  const origString = globalThis.String;
  function callGlobal(x) { return String(x); }
  for (let i = 0; i < 300; i++) callGlobal("hi");
  globalThis.String = (x) => "sh:" + x;
  const shRes = callGlobal("yo");
  globalThis.String = origString;

  console.log(
    "18a", falsyCheck, sLen, nSum, bTrue, extraCount, side,
    [sExtra, sInt, sNeg0, sNull, sUndef, sBool, sSym, sBox, sObj, sThrow].join(":"),
    [nNeg0, nMinI32, nInf, nNaN, nStr, nEmpty, nTrue, nFalse, nNull, nUndefNaN, nBigSmall, nBigHeap, nBox, nObj, nExtra, nSymErr].join(":"),
    bVals, wrapOk, caOk, dynOut, swStr, natCnt, swNat, shRes
  );
}

function testEnumKeysPool() {
  const { keys } = Object;
  const kEmpty1 = keys({});
  kEmpty1.push("mutated");
  const kEmpty2 = keys({});
  const emptyFresh = kEmpty1 !== kEmpty2 && kEmpty2.length === 0;

  const o1 = { alpha: 1 };
  const o3 = { first: 1, second: 2, third: 3 };
  const o8 = { k0:0, k1:1, k2:2, k3:3, k4:4, k5:5, k6:6, k7:7 };
  const o40 = {};
  for (let i = 0; i < 40; i++) o40["p" + i] = i;

  let total = 0;
  let distinctOk = true;
  let prev = null;
  for (let i = 0; i < 2000; i++) {
    const ke = keys({});
    total += ke.length;
    const k1 = keys(o1);
    if (k1.length !== 1 || k1[0] !== "alpha") distinctOk = false;
    k1.push("poison");
    const k3 = keys(o3);
    if (k3 === prev || k3.length !== 3 || k3[0] !== "first" || k3[2] !== "third") distinctOk = false;
    k3.reverse();
    k3.pop();
    prev = k3;
    const k8 = keys(o8);
    total += k8.length;
    if ((i & 31) === 0) total += keys(o40).length;
    // Generate minor GC churn so arr_pool recycles backing buffers.
    const tmp = { x: i, y: i + 1 };
    total += keys(tmp).length;
  }

  // Non-enumerable, symbol, integer-index ordering, dict mode, null proto, inherited proto.
  const special = { b: 1, 2: 2, 0: 3, a: 4, [Symbol("s")]: 5 };
  Object.defineProperty(special, "hidden", { value: 9, enumerable: false });
  const specKeys = keys(special).join(",");

  const dict = { a: 1, b: 2, c: 3 };
  delete dict.b;
  const dictKeys = keys(dict).join(",");

  const np = Object.create(null);
  np.u = 1; np.v = 2;
  const npKeys = keys(np).join(",");
  const npEmpty = keys(Object.create(null)).length;

  const proto = { inh: 1 };
  const child = Object.create(proto);
  child.own = 2;
  const childKeys = keys(child).join(",");
  const childEmpty = keys(Object.create(proto)).length;

  let pxTraps = 0;
  const px = new Proxy({ a: 1, b: 2 }, {
    ownKeys() { pxTraps++; return ["b", "a"]; },
  });
  const pxKeys = keys(px).join(",");

  const sparse = [10, , 30];
  const spKeys = keys(sparse).join(",");
  const strKeys = keys("abc").join(",");

  let nullErr = "", undefErr = "";
  try { keys(null); } catch (e) { nullErr = e.name; }
  try { keys(undefined); } catch (e) { undefErr = e.name; }

  console.log(
    "18b", emptyFresh, distinctOk, total,
    specKeys, dictKeys, npKeys, npEmpty, childKeys, childEmpty,
    pxTraps + ":" + pxKeys, spKeys, strKeys, nullErr, undefErr
  );
}

testCrossBuiltins();
testEnumKeysPool();
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step18_answers_as_node() {
    let expected: &[&str] = &[
        "18a 3 14100 179100 500 3 11 keep:42:0:null:undefined:true:Symbol(tag):boxed:via_toString:RangeError true:-2147483648:true:true:123.25:0:1:0:0:true:7:true:9:77:55:TypeError 1000100010100110 true true 800 custom:z 400 true sh:yo",
        "18b true true 22520 0,2,b,a a,c u,v 0 own 0 1:b,a 0,2 0,1,2 TypeError TypeError",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step18_all_modes_answer_identically() {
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
        ("no_18a_cross_builtin_fast", "ZIPP_NO_CROSS_BUILTIN_FAST", "1"),
        ("no_18b_enum_keys_pool", "ZIPP_NO_ENUM_KEYS_POOL", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step18_answers_as_node")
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
