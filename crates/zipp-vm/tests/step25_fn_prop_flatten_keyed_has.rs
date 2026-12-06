//! Step 25 optimizations:
//! - 25A (`ZIPP_NO_FN_PROP_SIDE_GUARD`): 1-byte monotonic `Vm::fn_custom_proto`
//!   latch (sharing padding next to `regexp_custom_state`), `arr_props.has_bloom`,
//!   and `Heap::has_side_props` (`VERSION_FN_PROPS`) short-circuit in
//!   `Vm::set_fn_prop_plain_fast_fid`, plus only logging `PropsTable::touched`
//!   in `PropsTable::get_mut` when the entry actually exists.
//! - 25C (`ZIPP_NO_FLATTEN_BYTE_POOL`): `Heap::take_byte_buf(len)` pooling in
//!   `Heap::flatten_cold` and an inline 64-slot right-child stack with
//!   left-child tail iteration in `Heap::write_wtf8` (spilling LIFO to `Vec`
//!   only past depth 64).
//! - 25D (`ZIPP_NO_KEYED_HAS_SKIP_NON_OBJ`): skip probing the 128 KB
//!   `keyed_slot_memo` in `Vm::keyed_memo_has` for `mir.vals == 0` non-`Object`
//!   receivers (e.g. unsettled `Array` subclasses like `NamedNodeMap`).
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and every individual Step 25 off-switch.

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

// --- 25A: fn_custom_proto latch, arr_props.has_bloom, VERSION_FN_PROPS guard, PropsTable::get_mut ---
{
  function stamp(fn, flag) {
    fn.shouldTestNextSiblings = flag;
    return fn.shouldTestNextSiblings;
  }
  function stampTwo(fn, a, b) {
    fn.first = a;
    fn.second = b;
    fn.first = a + 1;
    return fn.first + fn.second;
  }
  function makeMatcher(k) {
    return (x) => x === k;
  }

  // Warm up BEFORE any Func/Closure gets a custom [[Prototype]].
  let sum = 0;
  const fns = [];
  for (let i = 0; i < 600; i++) {
    const f = makeMatcher(i);
    if (stamp(f, (i & 1) === 0)) sum++;
    if (i % 10 === 0) {
      sum += stampTwo(f, i & 7, 2);
      fns.push(f);
    }
    if (i % 15 === 0) {
      stamp(f, true);
      if (f.shouldTestNextSiblings) sum++;
    }
  }
  // Exercise GC tracing of fn_props + touched log correctness across minor/major GC.
  const keepObj = { secret: 42 };
  const holder = makeMatcher(99);
  holder.shouldTestNextSiblings = keepObj;
  let gcSink = 0;
  for (let i = 0; i < 10000; i++) {
    const tmp = makeMatcher(i);
    if (i % 5 === 0) tmp.shouldTestNextSiblings = { v: i };
    gcSink += i & 1;
  }
  // Mutate an existing old fn_props slot to point to a brand-new young object.
  holder.shouldTestNextSiblings = { secret: 777 };
  for (let i = 0; i < 6000; i++) {
    const t = { a: i, b: i + 1 };
    gcSink += t.a & 1;
  }

  // Non-writable / accessor properties on function.
  const fRo = makeMatcher(1);
  Object.defineProperty(fRo, "shouldTestNextSiblings", {
    value: "locked",
    writable: false,
    configurable: true,
  });
  const roErr = errName(() => {
    "use strict";
    fRo.shouldTestNextSiblings = "changed";
  });
  const fAcc = makeMatcher(2);
  let accLog = 0;
  Object.defineProperty(fAcc, "shouldTestNextSiblings", {
    get() { return accLog; },
    set(v) { accLog = v * 3; },
  });
  stamp(fAcc, 7);

  // Async/generator functions bypass set_fn_prop_plain_fast_fid cleanly.
  async function af() { return 1; }
  function* gf() { yield 1; }
  stamp(af, "asyncOk");
  stamp(gf, "genOk");

  // Flip fn_custom_proto via Object.setPrototypeOf on a closure.
  const protoHits = [];
  const fRe = makeMatcher(3);
  Object.setPrototypeOf(fRe, {
    set shouldTestNextSiblings(v) { protoHits.push("re:" + v); },
  });
  stamp(fRe, 55);

  const fReRo = makeMatcher(4);
  Object.setPrototypeOf(
    fReRo,
    Object.defineProperty({}, "shouldTestNextSiblings", { value: 9, writable: false })
  );
  const reRoErr = errName(() => {
    "use strict";
    fReRo.shouldTestNextSiblings = 10;
  });

  // class SubFn extends Function (exercises construct.rs).
  class SubFn extends Function {
    set shouldTestNextSiblings(v) { protoHits.push("sub:" + v); }
  }
  const sf = new SubFn("x", "return x + 1");
  stamp(sf, 88);

  const fAfter = makeMatcher(5);
  stamp(fAfter, "ok");

  const fCall = makeMatcher(6);
  fCall.call = () => "customCall";

  log(
    "25A:",
    sum,
    gcSink,
    holder.shouldTestNextSiblings.secret,
    roErr,
    fRo.shouldTestNextSiblings,
    accLog,
    af.shouldTestNextSiblings,
    gf.shouldTestNextSiblings,
    protoHits.join(","),
    reRoErr,
    fReRo.shouldTestNextSiblings,
    sf(41),
    fAfter.shouldTestNextSiblings,
    fCall.call()
  );
}

// --- 25C: Heap::flatten_cold take_byte_buf + Heap::write_wtf8 64-slot inline stack ---
{
  const chunk = "abcdefghij0123456789";
  let leftDeep = "";
  for (let i = 0; i < 160; i++) {
    leftDeep = leftDeep + (chunk + "[" + i + "]");
  }
  const leftHead = leftDeep.substring(0, 26);
  const leftTail = leftDeep.substring(leftDeep.length - 12);

  let rightDeep = "END";
  for (let i = 99; i >= 0; i--) {
    rightDeep = (chunk + i + ":") + rightDeep;
  }
  const rightHead = rightDeep.substring(0, 26);
  const rightTail = rightDeep.substring(rightDeep.length - 12);

  function makeTree(lo, hi) {
    if (lo + 1 === hi) return "L" + lo + "_0123456789abcdef_";
    const mid = (lo + hi) >> 1;
    return makeTree(lo, mid) + makeTree(mid, hi);
  }
  const bal = makeTree(0, 150);
  const balFlat = bal.substring(0, 30) + "|" + bal.substring(bal.length - 25);

  // Nested left-leaning right children forcing repeated spill push/pop across depth 64.
  let zig = "Z0_0123456789abcdefghijklm";
  for (let i = 1; i <= 90; i++) {
    let sub = "R" + i + "_0123456789abcdefgh";
    for (let j = 1; j <= 3; j++) {
      sub = sub + ("." + j + "_0123456789abcdefgh");
    }
    zig = zig + sub;
  }
  const expectedParts = ["Z0_0123456789abcdefghijklm"];
  for (let i = 1; i <= 90; i++) {
    expectedParts.push("R" + i + "_0123456789abcdefgh");
    for (let j = 1; j <= 3; j++) {
      expectedParts.push("." + j + "_0123456789abcdefgh");
    }
  }
  const zigEq = zig.slice(0) === expectedParts.join("");

  // Surrogate-pair seam canonicalization & lone surrogate preservation.
  const hiPad = "A".repeat(40) + "\uD83D";
  const loPad = "\uDE00" + "B".repeat(40);
  const seam = hiPad + loPad;
  const seamCp = seam.codePointAt(40).toString(16);
  const seamSub = seam.substring(39, 43);

  const lone = ("X".repeat(40) + "\uD800") + ("Y".repeat(40));
  const loneCode = lone.charCodeAt(40).toString(16);

  let poolLen = 0;
  for (let i = 0; i < 400; i++) {
    const a = "prefix_" + "x".repeat(60) + "_" + i;
    const b = "_suffix_" + "y".repeat(60) + "_" + (i * 3);
    const c = a + b;
    poolLen += c.substring(5, c.length - 5).length;
  }

  log(
    "25C:",
    leftDeep.length,
    leftHead,
    leftTail,
    rightDeep.length,
    rightHead,
    rightTail,
    bal.length,
    balFlat,
    zigEq,
    seam.length,
    seamCp,
    seamSub.length,
    loneCode,
    poolLen
  );
}

// --- 25D: keyed_memo_has skips keyed_slot_memo on mir.vals == 0 non-Object ---
{
  class NamedList extends Array {}
  function getAttr(target, key) {
    return key in target ? target[key] : "MISS:" + key;
  }
  const emptySub = new NamedList();
  const nonEmptySub = new NamedList({ name: "id", value: "x" });
  const emptyArr = [];
  const taggedArr = [];
  taggedArr.href = "https://example.com";
  const dictNull = Object.create(null);
  dictNull.href = "null-dict";
  dictNull.tmp = 1;
  delete dictNull.tmp;
  const dictPlain = { a: 1, href: "plain-dict" };
  delete dictPlain.a;
  const fnObj = () => 1;
  fnObj.href = "fn-prop";
  const mapObj = new Map();
  mapObj.href = "map-prop";

  let hits = 0;
  const keys = ["href", "class", "id", "length", "0", "push", "toString"];
  for (let i = 0; i < 400; i++) {
    const k = keys[i % keys.length];
    if (getAttr(emptySub, k) !== "MISS:" + k) hits++;
    if (getAttr(nonEmptySub, k) !== "MISS:" + k) hits++;
    if (getAttr(emptyArr, k) !== "MISS:" + k) hits++;
    if (getAttr(taggedArr, k) !== "MISS:" + k) hits++;
    if (getAttr(dictNull, k) !== "MISS:" + k) hits++;
    if (getAttr(dictPlain, k) !== "MISS:" + k) hits++;
    if (getAttr(fnObj, k) !== "MISS:" + k) hits++;
    if (getAttr(mapObj, k) !== "MISS:" + k) hits++;
  }
  const beforeAdd = getAttr(dictNull, "added");
  dictNull.added = "YES";
  const afterAdd = getAttr(dictNull, "added");
  delete dictNull.added;
  const afterDel = getAttr(dictNull, "added");

  log("25D:", hits, beforeAdd, afterAdd, afterDel, getAttr(taggedArr, "href"), getAttr(emptySub, "0"), getAttr(nonEmptySub, "0").value);
}
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step25_answers_as_node() {
    let expected: &[&str] = &[
        "25A: 700 8000 777 TypeError locked 21 asyncOk genOk re:55,sub:88 TypeError 9 42 ok customCall",
        "25C: 3890 abcdefghij0123456789[0]abc 3456789[159] 2293 abcdefghij01234567890:abcd 45678999:END 3190 L0_0123456789abcdef_L1_0123456|ef_L149_0123456789abcdef_ true 82 1f600 4 d800 53118",
        "25D: 1259 MISS:added YES MISS:added https://example.com MISS:0 x",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step25_all_modes_answer_identically() {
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
        ("no_25a_fn_prop_side_guard", "ZIPP_NO_FN_PROP_SIDE_GUARD", "1"),
        ("no_25c_flatten_byte_pool", "ZIPP_NO_FLATTEN_BYTE_POOL", "1"),
        ("no_25d_keyed_has_skip_non_obj", "ZIPP_NO_KEYED_HAS_SKIP_NON_OBJ", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step25_answers_as_node")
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
