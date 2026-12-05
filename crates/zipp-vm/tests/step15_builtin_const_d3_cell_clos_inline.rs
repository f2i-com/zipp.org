//! Step 15 optimizations:
//! - 15A: Builtin constructor constant property folding (`Array`, `Object`,
//!   `Number` own non-accessor primitive and immortal `< gc_floor` native
//!   methods via `GuardConstObj`, `ZIPP_NO_OPT_BUILTIN_CONST_PROP`)
//! - 15B: D3 `Op::MakeCell`, local `Op::CellSet`, and `Upvals::Inline` cell
//!   `Op::MakeClosure` (0..=10 cells, `ParentLocal` + `ParentUpval`, lexical
//!   arrow `this`, `ZIPP_NO_OPT_D3_MAKE_CELL`)
//! - 15C: Closure-factory inlining across nested `Upvals::Vals`
//!   `MakeClosure`/`MakeArrow` and `TailCall` guards (`ZIPP_NO_OPT_CLOSURE_INLINE`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and every individual off-switch.

const PROGRAM: &str = r##"
"use strict";

// 15A: Builtin constructor constant property folding (Array / Object / Number)
function testBuiltinConstProp() {
  function hasChildren(node) {
    return typeof node === "object" && node !== null && Array.isArray(node.children);
  }
  function checkIndex(idx) {
    return typeof idx === "number" && idx >= 0 && idx !== Number.POSITIVE_INFINITY && Number.isFinite(idx) && Number.isInteger(idx);
  }
  function keyCount(o) {
    return Object.keys(o).length;
  }

  let arrHits = 0;
  let idxHits = 0;
  let keySum = 0;
  const n1 = { type: "el", children: [1, 2] };
  const n2 = { type: "txt", value: "hi" };
  const objs = [{ a: 1 }, { a: 1, b: 2 }, { a: 1, b: 2, c: 3 }];
  for (let i = 0; i < 800; i++) {
    if (hasChildren((i & 1) === 0 ? n1 : n2)) arrHits++;
    const x = i % 5 === 0 ? Number.POSITIVE_INFINITY : (i % 7 === 0 ? 1.5 : i);
    if (checkIndex(x)) idxHits++;
    keySum += keyCount(objs[i % 3]);
  }

  // Overwrite Array.isArray, verify invalidation, restore
  const origIsArray = Array.isArray;
  let customArrCalls = 0;
  Array.isArray = function (v) { customArrCalls++; return v === "magic"; };
  const arrPatched = hasChildren({ children: "magic" }) + ":" + hasChildren(n1) + ":" + customArrCalls;
  Array.isArray = origIsArray;
  const arrRestored = hasChildren(n1) + ":" + hasChildren(n2);

  // Define getter accessor on Number.isFinite, verify side effect, restore
  const origIsFiniteDesc = Object.getOwnPropertyDescriptor(Number, "isFinite");
  let finGetterHits = 0;
  Object.defineProperty(Number, "isFinite", {
    configurable: true,
    get() {
      finGetterHits++;
      return function (v) { return v === 42; };
    },
  });
  const finPatched = checkIndex(42) + ":" + checkIndex(7) + ":" + finGetterHits;
  Object.defineProperty(Number, "isFinite", origIsFiniteDesc);
  const finRestored = checkIndex(7) + ":" + checkIndex(Number.POSITIVE_INFINITY) + ":" + checkIndex(NaN);

  // Overwrite Object.keys, verify invalidation, restore
  const origKeys = Object.keys;
  Object.keys = function () { return [1, 2, 3, 4, 5]; };
  const keysPatched = keyCount({ a: 1 });
  Object.keys = origKeys;
  const keysRestored = keyCount({ a: 1, b: 2 });

  // Global swap of Number & Array
  const savedNumber = globalThis.Number;
  globalThis.Number = { POSITIVE_INFINITY: 10, isFinite: () => true, isInteger: () => true };
  const swappedNum = checkIndex(10) + ":" + checkIndex(11);
  globalThis.Number = savedNumber;
  const restoredNum = checkIndex(10) + ":" + checkIndex(Number.POSITIVE_INFINITY);

  console.log("15a", arrHits, idxHits, keySum, arrPatched, arrRestored, finPatched, finRestored, keysPatched, keysRestored, swappedNum, restoredNum);
}

// 15B: D3 MakeCell + local CellSet + Upvals::Inline cell MakeClosure (0..=6 cells, ParentUpval, arrow this)
function testD3MakeCellAndClosures() {
  // 1-cell closure with TDZ let + CellSet of heap object (exercises write barrier across calls/GC)
  function makeCell1(seed) {
    let box;
    const getter = () => box;
    box = { v: seed, tag: "c1" };
    return {
      get: getter,
      set(nv) { box = nv; },
    };
  }

  // 2-cell closure + arrow `this` capture
  const holder2 = {
    bias: 10,
    make(a, b) {
      let x = a;
      let y = b;
      const inc = (d) => { x += d; y -= d; return x * 100 + y + this.bias; };
      return inc;
    },
  };

  // 3-cell closure (PACKED3 path) + nested ParentUpval forwarding
  function makeCell3(a, b, c) {
    let x = a;
    let y = b;
    let z = c;
    function nested() {
      return function inner(d) {
        x += d;
        y += d * 2;
        z += d * 3;
        return x + y + z;
      };
    }
    return nested();
  }

  // 4-cell & 6-cell closures (INLINE_UPVALS wide path >= 4) + ParentUpval forwarding
  function makeCell4(a, b, c, d) {
    let v0 = a, v1 = b, v2 = c, v3 = d;
    function mid() {
      return () => {
        v0 += 1; v1 += 2; v2 += 3; v3 += 4;
        return v0 + v1 + v2 + v3;
      };
    }
    return mid();
  }

  function makeCell6(a, b, c) {
    let c0 = a, c1 = b, c2 = c, c3 = a + 1, c4 = b + 2, c5 = c + 3;
    const obj = {
      step(k) {
        const fn = () => {
          c0 += k; c1 += k; c2 += k; c3 += k; c4 += k; c5 += k;
          return c0 + c1 + c2 + c3 + c4 + c5 + this.extra;
        };
        return fn;
      },
      extra: 5,
    };
    return obj.step(1);
  }

  // TDZ read before initialization inside a cell closure
  function makeTdzTrap(initLater) {
    const read = () => secret;
    if (!initLater) {
      return read;
    }
    let secret = 99;
    return read;
  }

  // Warm up into Tier O + D3 and exhaust ready_cells / ready_closures (> 3500 allocs)
  let sum1 = 0, sum2 = 0, sum3 = 0, sum4 = 0, sum6 = 0;
  for (let i = 0; i < 3600; i++) {
    const c1 = makeCell1(i & 31);
    if ((i & 7) === 0) {
      c1.set({ v: (i & 31) + 1, tag: "u" });
    }
    sum1 += c1.get().v;

    if (i < 1200) {
      const f2 = holder2.make(i & 15, (i >> 2) & 15);
      sum2 += f2(1);

      const f3 = makeCell3(1, 2, i & 7);
      sum3 += f3(2);

      const f4 = makeCell4(1, 2, 3, i & 7);
      sum4 += f4();

      const f6 = makeCell6(i & 3, 2, 3);
      sum6 += f6();
    }
  }

  let tdzThrew = 0;
  for (let i = 0; i < 400; i++) {
    const r = makeTdzTrap(i % 2 === 0);
    try {
      sum1 += r();
    } catch (e) {
      if (e instanceof ReferenceError) tdzThrew++;
    }
  }

  console.log("15b", sum1, sum2, sum3, sum4, sum6, tdzThrew);
}

// 15C: Nested closure-factory inlining (hast-util-is-element TailCall chain + ParentUpvalVal + MakeArrow + slab exhaustion)
function testClosureFactoryInline() {
  function returnTrue() { return true; }
  function castFactory(check) {
    return function checkWrapped(node) {
      return Boolean(node && node.type === "element" && check(node));
    };
  }
  function tagNameFactory(name) {
    function checkTag(node) {
      return node.tagName === name;
    }
    return castFactory(checkTag);
  }
  function anyFactory(tests) {
    const checks = [];
    let i = -1;
    while (++i < tests.length) {
      checks[i] = convertElement(tests[i]);
    }
    return castFactory(function checkAny(node) {
      for (let j = 0; j < checks.length; j++) {
        if (checks[j](node)) return true;
      }
      return false;
    });
  }
  function convertElement(test) {
    if (test === null || test === undefined) return returnTrue;
    if (typeof test === "string") return tagNameFactory(test);
    if (typeof test === "function") return castFactory(test);
    if (Array.isArray(test)) return anyFactory(test);
    throw new Error("bad test");
  }
  function isElement(node, test) {
    const check = convertElement(test);
    return check(node);
  }

  // Factory capturing ParentUpvalVal + MakeArrow lexical `this`
  function outerPrefix(prefix) {
    const obj = {
      sep: ":",
      makeFormatter(suffix) {
        return (val) => prefix + this.sep + val + suffix;
      },
    };
    return obj;
  }
  const fmtHost = outerPrefix("PX");
  function callFmt(host, sfx, v) {
    const f = host.makeFormatter(sfx);
    return f(v);
  }

  const nodes = [
    { type: "element", tagName: "p" },
    { type: "element", tagName: "div" },
    { type: "element", tagName: "span" },
    { type: "text", value: "abc" },
  ];
  const isDiv = (n) => n.tagName === "div";

  let hitsStr = 0, hitsFn = 0, hitsNull = 0, hitsArr = 0, fmtLen = 0;
  // > 3200 iterations to exhaust ready_closures inside both windowed Tier O & D3 callers
  for (let i = 0; i < 3400; i++) {
    const nd = nodes[i & 3];
    if (isElement(nd, "p")) hitsStr++;
    if (isElement(nd, isDiv)) hitsFn++;
    if (i < 900) {
      if (isElement(nd, null)) hitsNull++;
      if (isElement(nd, ["p", "span"])) hitsArr++;
      fmtLen += callFmt(fmtHost, "!", i & 15).length;
    }
  }

  let badThrew = 0;
  try {
    isElement(nodes[0], 123);
  } catch (e) {
    if (e.message === "bad test") badThrew++;
  }
  const sampleFmt = callFmt(fmtHost, "?", "ok");

  console.log("15c", hitsStr, hitsFn, hitsNull, hitsArr, fmtLen, badThrew, sampleFmt);
}

testBuiltinConstProp();
testD3MakeCellAndClosures();
testClosureFactoryInline();
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step15_answers_as_node() {
    let expected: &[&str] = &[
        "15a 400 548 1599 true:false:2 true:false true:false:2 true:false:false 5 2 false:true true:false",
        "15b 75922 1039704 22200 23400 36000 200",
        "15c 850 850 900 450 4836 1 PX:ok?",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step15_all_modes_answer_identically() {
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
        ("no_15a_builtin_const_prop", "ZIPP_NO_OPT_BUILTIN_CONST_PROP", "1"),
        ("no_15b_d3_make_cell", "ZIPP_NO_OPT_D3_MAKE_CELL", "1"),
        ("no_15c_closure_inline", "ZIPP_NO_OPT_CLOSURE_INLINE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step15_answers_as_node")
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
