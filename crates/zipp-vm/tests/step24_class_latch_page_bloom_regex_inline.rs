//! Step 24 optimizations:
//! - 24A: Exact monotonic `JIT_SLOW_CLASS_REPROTO` latch (bit 7 of
//!   `HeapHot::jit_slow_flags`) skipping `proto_of` probes on proven class
//!   instances across `jit_add_way_hit`, `jit_get_prop_miss`, `class_member_lookup`,
//!   `class_instance_live_proto`, `keyed_memo_has`, `plain_string_key_has_detail`,
//!   `emit_keyed_memo_has_stub`, and Tier-O `HasPropWay::Class` while no class
//!   instance has received an explicit `[[Prototype]]` (`ZIPP_NO_CLASS_REPROTO_LATCH`)
//! - 24B: Outlining `jit_set_prop_miss` cold fallback tail (`jit_set_prop_miss_cold`)
//!   to shrink the hot prologue frame (`0x358 -> 0x278`, −224 B) and hot text
//!   footprint (`14,368 -> 9,280` B)
//! - 24C: Thin `Box<[u32; PAGE_LEN]>` page pointers (removing runtime bounds
//!   checks) plus inline 64-bit 16-slot-bucket `SlotTable::Page::bloom` headers
//!   (keeping `size_of::<Option<Page>>() == 24`), probed via `has_bloom` /
//!   `has_page_bloom` in `captured_own_call`, `builtin_iter_fast`, and
//!   `trace_edges`, plus single `proto_of.raw_bits` read in `captured_own_call`
//!   (`ZIPP_NO_SLOT_PAGE_BLOOM`)
//! - 24D: `#[inline(always)]` hot/cold split of `Vm::regexp_replace_fast_ok_checked`
//!   and `regexp_proto_fast_slots_get` into `jit_str_replace_direct_reg`
//!   (`ZIPP_NO_REGEXP_REPLACE_OK_INLINE`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and every individual Step 24 off-switch.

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

// --- 24A + 24B: JIT_SLOW_CLASS_REPROTO latch & jit_set_prop_miss_cold ---
{
  class L0 {
    m0() { return 1; }
    get g0() { return 10; }
  }
  class L1 extends L0 {}
  class L2 extends L1 {}
  class L3 extends L2 {}
  class L4 extends L3 {}
  class L5 extends L4 {}
  class L6 extends L5 {
    constructor(v) {
      super();
      this.v = v;
    }
    m6() { return this.v + 6; }
  }
  class Sib {
    constructor(v) { this.v = v; }
    m0() { return 99; }
  }

  function addExtra(o, x) {
    o.extra = x;
    return o.extra;
  }
  function hasM0(o) {
    return "m0" in o;
  }
  function hasMissing(o) {
    return "nope" in o;
  }
  function hasDyn(o, k) {
    return k in o;
  }
  function readDeep(o) {
    return o.m0() + o.g0 + (o.nope === undefined ? 1 : 0);
  }

  // Warm up BEFORE any class instance receives a custom [[Prototype]].
  let warmSum = 0;
  let warmHas = 0;
  for (let i = 0; i < 400; i++) {
    const a = new L6(i & 7);
    const b = new Sib(i & 3);
    warmSum += addExtra(a, i) + addExtra(b, i + 1) + readDeep(a);
    warmHas += (hasM0(a) ? 1 : 0) + (hasMissing(a) ? 10 : 0) + (hasDyn(a, "m0") ? 1 : 0) + (hasDyn(a, "nope") ? 10 : 0);
    warmHas += (hasM0(b) ? 1 : 0) + (hasDyn(b, "m0") ? 1 : 0);
  }

  // Exercise jit_set_prop_miss_cold paths: strict non-writable proto, setter proto,
  // own accessor, DICT overwrite, polymorphic plain object adds.
  const setterHits = [];
  const protoWithSetter = {
    set extra(v) { setterHits.push(v); },
  };
  const protoReadonly = Object.defineProperty({}, "extra", {
    value: 777,
    writable: false,
    configurable: true,
  });
  const strictSet = (o, v) => {
    "use strict";
    o.extra = v;
  };
  const plainRo = Object.create(protoReadonly);
  const plainRoErr = errName(() => strictSet(plainRo, 5));
  const plainSet = Object.create(protoWithSetter);
  addExtra(plainSet, 123);
  const dictObj = { a: 1, b: 2, extra: 3 };
  delete dictObj.a;
  for (let i = 0; i < 50; i++) addExtra(dictObj, i * 2);
  let ownAccVal = 0;
  const ownAcc = {};
  Object.defineProperty(ownAcc, "extra", {
    get() { return ownAccVal; },
    set(v) { ownAccVal = v + 100; },
  });
  for (let i = 0; i < 40; i++) addExtra(ownAcc, i);

  // Flip JIT_SLOW_CLASS_REPROTO via Object.setPrototypeOf on a class instance.
  const re1 = new L6(5);
  Object.setPrototypeOf(re1, {
    m0() { return 500; },
    get g0() { return 50; },
    nope: 1,
    set extra(v) { setterHits.push("cls:" + v); },
  });
  const re2 = new L6(6);
  Object.setPrototypeOf(re2, null);
  const re3 = new L6(7);
  Object.setPrototypeOf(re3, protoReadonly);
  const re3Err = errName(() => strictSet(re3, 9));

  // Foreign new.target via Reflect.construct.
  function ForeignNT() {}
  ForeignNT.prototype = {
    m0() { return 700; },
    get g0() { return 70; },
    nope: 2,
    tag: "foreign",
  };
  const re4 = Reflect.construct(L6, [8], ForeignNT);
  const sibClean = new L6(9);

  // Re-run already-compiled hot functions on both reproto'd and clean siblings.
  let postClean = 0;
  for (let i = 0; i < 100; i++) {
    const c = new L6(i & 3);
    addExtra(c, i);
    postClean += (hasM0(c) ? 1 : 0) + (hasMissing(c) ? 10 : 0) + readDeep(c);
  }
  addExtra(re1, 42);
  addExtra(re2, 88);

  log(
    "24AB:",
    warmSum,
    warmHas,
    plainRoErr,
    dictObj.extra,
    ownAccVal,
    re1.m0(),
    readDeep(re1),
    hasM0(re1),
    hasMissing(re1),
    hasDyn(re1, "nope"),
    hasM0(re2),
    hasDyn(re2, "m0"),
    re2.extra,
    re3Err,
    re3.extra,
    re4.tag,
    readDeep(re4),
    hasMissing(re4),
    readDeep(sibClean),
    hasM0(sibClean),
    hasMissing(sibClean),
    setterHits.join(","),
    postClean
  );
}

// --- 24C: SlotTable::Page::bloom + captured_own_call single proto_of read ---
{
  const arrJoin = Array.prototype.join;
  const arrMap = Array.prototype.map;
  const arrFilter = Array.prototype.filter;
  const arrPush = Array.prototype.push;

  class SubArr extends Array {
    tag() { return "sub:" + this.length; }
  }

  // Span >3 1024-slot pages with sparse arr_props and fn_props entries.
  const keepArrs = [];
  const keepFns = [];
  const specialIdx = new Set([0, 1, 15, 16, 17, 1023, 1024, 1025, 2047, 2048, 2500]);
  for (let i = 0; i < 2600; i++) {
    const a = [i & 7, (i + 1) & 7];
    const fn = ((k) => () => k)(i);
    if (specialIdx.has(i)) {
      a.marker = "m" + i;
      if (i === 16 || i === 1024) {
        a[Symbol.iterator] = function* () { yield 900 + i; };
      }
      fn.note = "f" + i;
      keepArrs.push(a);
      keepFns.push(fn);
    } else if (i % 13 === 0) {
      keepArrs.push(a);
      keepFns.push(fn);
    }
    // Allocate dead garbage with transient arr_props to exercise GC bloom rebuild.
    if (i % 97 === 0) {
      const dead = [1, 2, 3];
      dead.tempProp = { nested: i };
    }
  }

  // Force multiple GC cycles (minor + major pressure).
  let sink = 0;
  for (let g = 0; g < 12000; g++) {
    const t = { a: g, b: g + 1 };
    sink += t.a & 1;
  }

  let iterSum = 0;
  let capturedSum = 0;
  let markerCount = 0;
  for (const a of keepArrs) {
    for (const x of a) iterSum += x;
    const j = arrJoin.call(a, "-");
    capturedSum += j.length;
    if (a.marker) markerCount++;
  }
  const fnNoteSum = keepFns.reduce((acc, f) => acc + (f.note ? 1 : 0) + (f() & 1), 0);

  // Subclass array (custom proto) + captured array methods + iterator fast path.
  const sub = new SubArr(3, 4, 5);
  arrPush.call(sub, 6);
  const subMapped = arrMap.call(sub, (x) => x * 2);
  const subFiltered = arrFilter.call(sub, (x) => x >= 4);
  const subSpread = [...sub];

  // Re-prototyped array with custom Symbol.iterator on new proto.
  const customProtoArr = [1, 2];
  Object.setPrototypeOf(customProtoArr, {
    [Symbol.iterator]: function* () { yield 42; yield 43; },
  });
  const customSpread = [...customProtoArr];

  // Own non-element prop on Array with captured_own_call + element overlay.
  const overlaid = [10, 20, 30];
  Object.defineProperty(overlaid, "1", { get() { return 999; }, enumerable: true, configurable: true });
  const overlaidJoined = arrJoin.call(overlaid, ",");
  const overlaidSpread = [...overlaid].join(",");

  // Arguments object (Array storage with arr_props + obj_proto).
  function argsCheck() {
    return arrJoin.call(arguments, ":") + "|" + [...arguments].join("+");
  }

  log(
    "24C:",
    sink,
    keepArrs.length,
    markerCount,
    iterSum,
    capturedSum,
    fnNoteSum,
    sub.tag(),
    subMapped instanceof SubArr,
    subMapped.join(","),
    subFiltered.join(","),
    subSpread.join(","),
    customSpread.join(","),
    overlaidJoined,
    overlaidSpread,
    argsCheck("a", "b", "c")
  );
}

// --- 24D: regexp_replace_fast_ok_checked inline hot/cold split ---
{
  function repHot(s, re, r) {
    return s.replace(re, r);
  }
  const reG = /ab+/g;
  const reOne = /ab+/;
  let lenSum = 0;
  for (let i = 0; i < 400; i++) {
    lenSum += repHot("xxabb_ab_abbb_yy", reG, "Z").length;
    lenSum += repHot("xxabb_ab_yy", reOne, "W").length;
  }

  // -0 lastIndex distinction: global resets to +0, non-global preserves -0.
  const reNegG = /a/g;
  reNegG.lastIndex = -0;
  const negGRes = repHot("aba", reNegG, "x");
  const negGPlusZero = Object.is(reNegG.lastIndex, 0);

  const reNegOne = /a/;
  reNegOne.lastIndex = -0;
  const negOneRes = repHot("aba", reNegOne, "x");
  const negOneStillNeg = Object.is(reNegOne.lastIndex, -0);

  // Sticky & non-zero lastIndex.
  const reSticky = /a/y;
  reSticky.lastIndex = 2;
  const stickyRes = repHot("bba", reSticky, "Q") + "@" + reSticky.lastIndex;

  const reNz = /a/g;
  reNz.lastIndex = 5;
  const nzRes = repHot("aba", reNz, "P") + "@" + reNz.lastIndex;

  // Own property overrides (regexp_replace_own_ok_cold).
  const reOwnExec = /a/g;
  let ownExecCalls = 0;
  reOwnExec.exec = function (s) {
    ownExecCalls++;
    return ownExecCalls === 1 ? Object.assign(["a"], { index: 1, input: s }) : null;
  };
  const ownExecRes = repHot("xay", reOwnExec, "!");

  const reOwnFlag = /a/g;
  Object.defineProperty(reOwnFlag, "global", { get() { return false; } });
  const ownFlagRes = repHot("aba", reOwnFlag, "K");

  const reOwnSym = /a/g;
  reOwnSym[Symbol.replace] = () => "CUSTOM_SYM";
  const ownSymRes = repHot("aba", reOwnSym, "K");

  // Frozen global regex must throw TypeError on Set(rx, "lastIndex", 0, true).
  const reFrozenG = /a/g;
  Object.freeze(reFrozenG);
  const frozenGErr = errName(() => repHot("aba", reFrozenG, "Z"));

  // Frozen non-global regex succeeds.
  const reFrozenOne = /a/;
  Object.freeze(reFrozenOne);
  const frozenOneRes = repHot("aba", reFrozenOne, "Z");

  // Subclass RegExp.
  class SubRE extends RegExp {
    [Symbol.replace](s, r) { return "SUB:" + s + ":" + r; }
  }
  const subRes = repHot("hi", new SubRE("h"), "H");

  // Prototype override (regexp_replace_proto_slow) then restore.
  const origSymRep = RegExp.prototype[Symbol.replace];
  RegExp.prototype[Symbol.replace] = function (s) { return "PROTO:" + s; };
  const protoOverRes = repHot("abc", /a/g, "X");
  RegExp.prototype[Symbol.replace] = origSymRep;
  const restoredRes = repHot("aba", /a/g, "M");

  log(
    "24D:",
    lenSum,
    negGRes,
    negGPlusZero,
    negOneRes,
    negOneStillNeg,
    stickyRes,
    nzRes,
    ownExecRes,
    ownExecCalls,
    ownFlagRes,
    ownSymRes,
    frozenGErr,
    frozenOneRes,
    subRes,
    protoOverRes,
    restoredRes
  );
}
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step24_answers_as_node() {
    let expected: &[&str] = &[
        "24AB: 164800 1600 TypeError 98 139 500 550 true true true false false 88 TypeError 777 foreign 770 true 12 true false 123,cls:42 1300",
        "24C: 6000 210 11 4280 630 117 sub:4 true 6,8,10,12 4,5,6 3,4,5,6 42,43 10,999,30 10,999,30 a:b:c|a+b+c",
        "24D: 7600 xbx true xba true bbQ@3 PbP@0 x!y 2 Kba CUSTOM_SYM TypeError Zba SUB:hi:H PROTO:abc MbM",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step24_all_modes_answer_identically() {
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
        ("no_24a_class_reproto_latch", "ZIPP_NO_CLASS_REPROTO_LATCH", "1"),
        ("no_24c_slot_page_bloom", "ZIPP_NO_SLOT_PAGE_BLOOM", "1"),
        ("no_24d_regexp_replace_ok_inline", "ZIPP_NO_REGEXP_REPLACE_OK_INLINE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step24_answers_as_node")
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
