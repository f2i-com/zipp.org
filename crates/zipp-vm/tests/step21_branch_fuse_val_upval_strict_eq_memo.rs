//! Step 21 optimizations:
//! - 21A: Merge empty single-predecessor jump trampolines and sink fusible
//!   branch conditions / D3 tail calls past trailing `Const*` before register
//!   allocation (`ZIPP_NO_OPT_BRANCH_FUSE_CONST`)
//! - 21B: Top-level destructured `const` in `copy_box_names` and unique
//!   strictly-initialized-before-return lexical `let`/`const` bindings in
//!   `late_box_names` (`ZIPP_NO_PRE_CAPTURE_VAL_UPVAL`)
//! - 21C: Loop-hoisted `Op::IsIdentityVal` + `Op::StrictEqId` for `StrictEqH`
//!   with out-of-line full `emit_strict_eq_h` cold path
//!   (`ZIPP_NO_OPT_STRICT_EQ_NONSTR`)
//! - 21D: Compact L1D-friendly `shape_prop_memo` (64 KB, 2048 × 2 ways) and
//!   `dict_prop_memo` (32 KB, 1024 slots) + overlapped `shl rax, 4` mirror index
//!   (`ZIPP_NO_MEGA_MEMO_COMPACT`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, arrow-lexical-unbox-off, and every individual off-switch.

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

// --- 21A: Branch fusion past trailing Const* & empty jump trampolines ---
{
  function looksLikeElem(v) {
    return (
      v !== null &&
      typeof v === "object" &&
      "type" in v &&
      "tagName" in v
    );
  }
  function checkElem(fn) {
    return function check(value, index, parent) {
      return Boolean(
        looksLikeElem(value) &&
          fn.call(
            this,
            value,
            typeof index === "number" ? index : undefined,
            parent || undefined
          )
      );
    };
  }
  const pred = checkElem((el, idx, par) => el.type === "element" && el.tagName === "div" && (idx === undefined || idx >= 0) && par !== "bad");
  function getName(el, lower) {
    return lower ? el.tag.toLowerCase() : el.tag;
  }
  function makeTag(name, next, lower) {
    return function tag(el) {
      return getName(el, lower) === name && next(el);
    };
  }
  const tagFn = makeTag("span", (el) => el.ok === true, true);
  let c1 = 0, c2 = 0;
  const inputs = [
    null,
    undefined,
    42,
    "str",
    {},
    { type: "element" },
    { tagName: "div" },
    { type: "text", tagName: "div" },
    { type: "element", tagName: "p" },
    { type: "element", tagName: "div" },
  ];
  const tags = [
    { tag: "SPAN", ok: true },
    { tag: "span", ok: false },
    { tag: "DIV", ok: true },
    { tag: "SpAn", ok: true },
  ];
  for (let i = 0; i < 600; i++) {
    const v = inputs[i % inputs.length];
    if (pred(v, i % 3 === 0 ? i : "x", i % 5 === 0 ? "bad" : null)) c1++;
    if (tagFn(tags[i % tags.length])) c2++;
  }
  // Also test truthy short-circuit returning boolean constant & D3 tail call.
  function tailInner(x) { return x + 7; }
  function tailBranch(flag, x) {
    if (!flag) return false;
    return tailInner(x);
  }
  let c3 = 0;
  for (let i = 0; i < 600; i++) {
    const r = tailBranch(i % 2 === 0, i);
    if (r !== false) c3 += r;
  }
  log("21A:", c1, c2, c3);
}

// --- 21B: Destructured const copy_box & unique pre-init lexical late_box ---
{
  // Top-level destructured const (object, nested array, default, rest)
  function compileDestr(next, options, arr) {
    const { adapter, equals, mode = "html", ...extra } = options;
    const [first, second = 99] = arr;
    return function matcher(el) {
      const childOk = el.kids.some((k) => adapter.isTag(k) && equals(k.m, mode) && next(k));
      return childOk && first + second + (extra.bonus || 0);
    };
  }
  const m1 = compileDestr(
    (k) => k.id > 0,
    { adapter: { isTag: (k) => k.t === 1 }, equals: (a, b) => a === b, bonus: 5 },
    [10]
  );
  let sumB1 = 0;
  for (let i = 0; i < 400; i++) {
    const r = m1({ kids: [{ t: 1, m: "html", id: i % 2 }] });
    if (r) sumB1 += r;
  }

  // Computed key in top-level destructured const
  function compKey(k, obj) {
    const { [k]: val } = obj;
    return () => val;
  }

  // css-select style switch braced-case pre-capture mutated let
  function compileGeneral(next, selector, options) {
    const { adapter } = options;
    switch (selector.type) {
      case "tag": {
        let { name } = selector;
        if (options.lowerCaseTags) {
          name = name.toLowerCase();
        }
        return function tag(el) {
          return adapter.getName(el) === name && next(el);
        };
      }
      case "attr": {
        let { value } = selector;
        const { key } = selector;
        if (options.ic) {
          value = value.toLowerCase();
          return (el) => el[key].toLowerCase() === value && next(el);
        }
        return (el) => el[key] === value && next(el);
      }
      case "bare": {
        let x;
        if (selector.set) x = selector.val;
        return () => x;
      }
      case "mut": {
        let count = selector.start;
        if (selector.bump) count += 10;
        return () => ++count;
      }
      case "mixed": {
        let v = 1;
        if (selector.mutable) {
          return () => ++v;
        }
        v = 42;
        return () => v;
      }
      default:
        return next;
    }
  }
  const ad = { getName: (e) => e.n };
  const fTag = compileGeneral((e) => e.ok, { type: "tag", name: "DIV" }, { adapter: ad, lowerCaseTags: true });
  const fAttrIc = compileGeneral(() => true, { type: "attr", key: "k", value: "AbC" }, { adapter: ad, ic: true });
  const fAttrCs = compileGeneral(() => true, { type: "attr", key: "k", value: "AbC" }, { adapter: ad, ic: false });
  const fBare0 = compileGeneral(() => true, { type: "bare", set: false }, { adapter: ad });
  const fBare1 = compileGeneral(() => true, { type: "bare", set: true, val: 77 }, { adapter: ad });
  const fMut = compileGeneral(() => true, { type: "mut", start: 5, bump: true }, { adapter: ad });
  const fMixM = compileGeneral(() => true, { type: "mixed", mutable: true }, { adapter: ad });
  const fMixV = compileGeneral(() => true, { type: "mixed", mutable: false }, { adapter: ad });
  let tagHits = 0;
  for (let i = 0; i < 400; i++) {
    if (fTag({ n: i % 2 === 0 ? "div" : "p", ok: i % 4 === 0 })) tagHits++;
  }

  // Immutability of destructured const in returned & non-returned closures
  function constAssign1(o) {
    const { x } = o;
    const f = () => { x = 2; };
    return f;
  }
  function constAssign2(o) {
    const { x } = o;
    return () => { x = 2; };
  }

  // TDZ edge cases MUST still throw ReferenceError!
  function tdzSiblingDefault(o) {
    const { a = b, b = 1 } = o;
    return () => a + b;
  }
  function tdzDefaultClosure(o) {
    const { a = () => b, b = 1 } = o;
    return a();
  }
  function tdzHoistedFnDecl(o) {
    const r = readA();
    const { a } = o;
    function readA() { return a; }
    return r;
  }
  function tdzReturnBeforeLet() {
    return () => lx;
    let lx = 123;
  }
  function tdzTypeofBeforeLet() {
    const t = typeof ly;
    let ly = 1;
    return () => t + ly;
  }
  function tdzSelfInit() {
    let lz = lz + 1;
    return () => lz;
  }
  function tdzSwitchBareCase(v) {
    switch (v) {
      case 1:
        let sw = 10;
        return () => sw;
      case 2:
        return () => sw;
    }
  }
  // Out-of-scope block lexical must NOT shadow global in later return closure
  globalThis.__s21_glob = 314;
  function blockNoLeak() {
    {
      let __s21_glob = 999;
      void __s21_glob;
    }
    return () => __s21_glob;
  }
  // Sibling shadowed block lexicals
  function siblingBlocks(pick) {
    {
      let sb = "first";
      if (pick) return () => sb;
    }
    {
      let sb = "second";
      return () => sb;
    }
  }
  // Loop per-iteration early return
  function loopReturn(target) {
    for (let i = 0; i < 6; i++) {
      let val = i * 11;
      if (i === target) return () => val;
    }
    return () => -1;
  }
  // Block-bodied arrow with destructured const + pre-capture let
  const arrowFactory = (sel) => {
    const { prefix } = sel;
    let { body } = sel;
    body = body.toUpperCase();
    return (s) => prefix + ":" + body + ":" + s;
  };
  const af = arrowFactory({ prefix: "p", body: "hi" });

  log(
    "21B:",
    sumB1,
    compKey("z", { z: 88 })(),
    tagHits,
    fAttrIc({ k: "abc" }),
    fAttrCs({ k: "abc" }),
    fAttrCs({ k: "AbC" }),
    fBare0(),
    fBare1(),
    fMut(),
    fMut(),
    fMixM(),
    fMixM(),
    fMixV(),
    errName(() => constAssign1({ x: 1 })()),
    errName(() => constAssign2({ x: 1 })()),
    errName(() => tdzSiblingDefault({})),
    errName(() => tdzDefaultClosure({})),
    errName(() => tdzHoistedFnDecl({ a: 1 })),
    errName(() => tdzReturnBeforeLet()()),
    errName(() => tdzTypeofBeforeLet()),
    errName(() => tdzSelfInit()),
    errName(() => tdzSwitchBareCase(2)()),
    blockNoLeak()(),
    siblingBlocks(true)(),
    siblingBlocks(false)(),
    loopReturn(4)(),
    af("ok")
  );
  delete globalThis.__s21_glob;
}

// --- 21C: Loop-hoisted IsIdentityVal + StrictEqId ---
{
  function countEq(arr, target) {
    let n = 0;
    for (let i = 0; i < arr.length; i++) {
      if (arr[i] === target) n++;
    }
    return n;
  }
  function countNeComm(arr, target) {
    let n = 0;
    for (let i = 0; i < arr.length; i++) {
      if (target !== arr[i]) n++;
    }
    return n;
  }
  function materializeEq(arr, target) {
    let mask = 0;
    for (let i = 0; i < arr.length; i++) {
      const eq = arr[i] === target;
      if (eq) mask |= 1 << (i & 15);
    }
    return mask;
  }
  // Linked list walk (fn4264_querySelectorAll pattern) + mid-loop shaped->DICT transition
  function walkList(head, end, mutateAt) {
    let cur = head;
    let steps = 0;
    while (cur !== end) {
      if (steps === mutateAt) {
        delete end.extra;
      }
      steps++;
      cur = cur.next;
    }
    return steps;
  }

  const end = { id: 99, extra: 1, next: null };
  let head = end;
  for (let i = 0; i < 40; i++) head = { id: i, next: head };
  let walkSum = 0;
  for (let i = 0; i < 400; i++) walkSum += walkList(head, end, i === 350 ? 10 : -1);

  const shaped = { a: 1, b: 2 };
  const dictObj = { a: 1, b: 2, c: 3 };
  delete dictObj.b;
  class Box { constructor(v) { this.v = v; } }
  const inst = new Box(1);
  const fnObj = () => 1;
  const mapObj = new Map();
  const setObj = new Set();
  const reObj = /abc/;
  const arrObj = [1, 2];
  const proxyObj = new Proxy(shaped, {});
  const symA = Symbol("a");
  const symFor = Symbol.for("s21_sym");
  const bigSmall = 42n;
  const bigZero = 0n;
  const bigHuge1 = (1n << 80n) + 7n;
  const bigHuge2 = (1n << 80n) + 7n;
  const dynShort = ["a", "b", "c"].join("");
  const dynLong = ["abcdefgh", "ijklmnop"].join("");
  const dynUni = ["héllo", "🚀"].join("");
  const dblOne = 0.5 + 0.5;
  const negZero = -0.0;

  const pool = [
    shaped, dictObj, inst, fnObj, mapObj, setObj, reObj, arrObj, proxyObj,
    null, undefined, true, false,
    0, negZero, 1, dblOne, NaN, Infinity, -Infinity,
    0n, 42n, bigHuge2,
    "", "abc", "abcdefghijklmnop", "héllo🚀",
    symA, Symbol.for("s21_sym"),
  ];
  const targets = [
    shaped, dictObj, inst, fnObj, mapObj, setObj, reObj, arrObj, proxyObj,
    null, undefined, true, false,
    0, negZero, 1, dblOne, NaN, Infinity,
    bigZero, bigSmall, bigHuge1,
    "", dynShort, dynLong, dynUni,
    symA, symFor,
  ];
  // Warm up to Tier O with shaped objects first, then sweep ALL target types!
  for (let w = 0; w < 350; w++) {
    countEq(pool, shaped);
    countNeComm(pool, shaped);
    materializeEq(pool, shaped);
  }
  const eqRes = targets.map((t) => `${countEq(pool, t)}:${countNeComm(pool, t)}:${materializeEq(pool, t)}`);
  log("21C:", walkSum, eqRes.join(","));
}

// --- 21D: Compact shape_prop_memo (64 KB) & dict_prop_memo (32 KB) wraparound ---
{
  function readA(o) { return o.a; }
  function readB(o) { return o.b; }
  function writeA(o, v) { o.a = v; }
  const shapedObjs = [];
  for (let i = 0; i < 60; i++) {
    const o = { a: i };
    o["k" + i] = i * 2;
    o["m" + (i % 17)] = i + 1;
    if (i % 3 === 0) o.b = i * 3;
    shapedObjs.push(o);
  }
  const dictObjs = [];
  for (let i = 0; i < 1200; i++) {
    const o = { a: i, tmp: 1, b: i + 10 };
    delete o.tmp;
    dictObjs.push(o);
  }
  const proto = { b: 500, get g() { return this.a + 1; } };
  const es5 = Object.create(proto);
  es5.a = 7;
  class C {
    constructor(a) { this.a = a; }
    get b() { return this.a * 10; }
  }
  const cInst = new C(9);

  let s = 0;
  for (let r = 0; r < 10; r++) {
    for (let i = 0; i < shapedObjs.length; i++) {
      const o = shapedObjs[i];
      writeA(o, readA(o) + 1);
      s += readA(o) + (readB(o) || 0);
    }
    for (let i = 0; i < dictObjs.length; i++) {
      const o = dictObjs[i];
      if (r === 5 && i % 100 === 0) {
        delete o.b;
        o.b = i + 1000;
      }
      writeA(o, readA(o) + 1);
      s += readA(o) + readB(o);
    }
    s += readA(es5) + readB(es5) + es5.g + readA(cInst) + readB(cInst);
  }
  log("21D:", s);
}
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step21_answers_as_node() {
    let expected: &[&str] = &[
        "21A: 60 300 91800",
        "21B: 22800 88 100 true false true undefined 77 16 17 2 3 42 TypeError TypeError ReferenceError OK ReferenceError ReferenceError ReferenceError ReferenceError ReferenceError 314 first second 44 p:HI:ok",
        "21C: 16000 1:28:1,1:28:2,1:28:4,1:28:8,1:28:16,1:28:32,1:28:64,1:28:128,1:28:256,1:28:512,1:28:1024,1:28:2048,1:28:4096,2:27:24576,2:27:24576,2:27:32769,2:27:32769,0:29:0,1:28:4,1:28:16,1:28:32,1:28:64,1:28:128,1:28:256,1:28:512,1:28:1024,1:28:2048,1:28:4096",
        "21D: 14677640",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step21_all_modes_answer_identically() {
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
        ("no_arrow_lex_unbox", "ZIPP_NO_ARROW_LEXICAL_UNBOX", "1"),
        ("no_21a_branch_fuse_const", "ZIPP_NO_OPT_BRANCH_FUSE_CONST", "1"),
        ("no_21b_pre_capture_val_upval", "ZIPP_NO_PRE_CAPTURE_VAL_UPVAL", "1"),
        ("no_21c_strict_eq_nonstr", "ZIPP_NO_OPT_STRICT_EQ_NONSTR", "1"),
        ("no_21d_mega_memo_compact", "ZIPP_NO_MEGA_MEMO_COMPACT", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step21_answers_as_node")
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
