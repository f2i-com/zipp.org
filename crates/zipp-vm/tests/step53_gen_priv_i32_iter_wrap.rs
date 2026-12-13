//! Step 53 optimizations:
//! - 53A: Native inline `Instr::Yield` in `dispatch_body`, single-match
//!   `IterNext` array/generator dispatch, hoisted `interp_fuse_ok`, and
//!   single-lookup `gen_enter_inline` (`ZIPP_NO_GEN_DISPATCH_INLINE`).
//! - 53B: `Op::TaggedToI32` cold-path folding for `bool`, `undefined`, and
//!   exact `Value::NULL` while preserving small-BigInt `TypeError` deopts
//!   (`ZIPP_NO_OPT_TAGGED_TO_I32_PRIM`).
//! - 53C: Dominance-based GVN & store-to-load forwarding for `priv_lanes`
//!   private data fields (`ZIPP_NO_OPT_PRIV_GVN`) and non-deopting
//!   `GetIterator`/`IterPrime` fallback on `f.generic(ip)`
//!   (`ZIPP_NO_OPT_ITER_GENERIC`).
//! - 53D: Compact `class_prop_memo` (`ZIPP_NO_CLASS_MEMO_COMPACT`) and slimmed
//!   `hot_mirror` prefetches in `sweep_young_classes` (`ZIPP_NO_SWEEP_SLIM_PF`).
//! - 53E: Dominating `CmpI(Lt/Gt)` overflow-freedom proof relaxing
//!   `Op::AddIK(iv, ±1, false)` to `wrap = true` (`ZIPP_NO_OPT_COUNTED_ADD_WRAP`).
//!
//! Expected lines are Node 24's exact outputs across default, eager JIT, eager
//! Tier O, no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3,
//! nursery-verify, GC-stress, and every individual Step 53 off-switch.

const PROGRAM: &str = r##"
const log = (...a) => console.log(a.map(String).join(" "));

// --- 53A: Generator inline dispatch (`Instr::Yield` in dispatch_body, single-match IterNext, single-lookup gen_enter_inline) ---
{
  function* range(n) {
    let s = 0;
    for (let i = 0; i < n; i++) {
      const sent = yield (i * 3 + 1);
      if (sent !== undefined) s += sent;
    }
    return s + n;
  }
  function* delegate(n) {
    yield -1;
    const r = yield* range(n);
    yield r * 10;
  }
  function* withFinally(logArr) {
    try {
      yield 10;
      yield 20;
    } finally {
      logArr.push("fin");
    }
  }
  let sum = 0;
  for (let rep = 0; rep < 30; rep++) {
    for (const v of range(12)) sum += v;
    for (const v of delegate(6)) sum += v;
  }
  const g1 = range(4);
  let manual = 0;
  let step = g1.next();
  while (!step.done) {
    manual += step.value;
    step = g1.next(step.value + 1);
  }
  manual += step.value;
  function consume(it) {
    let s = 0;
    for (const v of it) s += (v === undefined ? 1000 : v);
    return s;
  }
  const holey = [1, , 3];
  let mixed = 0;
  for (let r = 0; r < 10; r++) {
    mixed += consume([2, 4, 6]);
    mixed += consume(range(4));
    mixed += consume(holey);
  }
  const finLog = [];
  for (const v of withFinally(finLog)) {
    if (v === 10) break;
  }
  const g2 = withFinally(finLog);
  const s1 = g2.next().value;
  const s2 = g2.return(99).value;
  const g3 = range(3);
  let patchCalls = 0;
  const origNext = Object.getPrototypeOf(g3).next;
  g3.next = function () { patchCalls++; return origNext.call(this); };
  let patchedSum = 0;
  for (const v of g3) patchedSum += v;
  log("53A", sum, manual, mixed, finLog.join(","), s1, s2, patchCalls, patchedSum);
}

// --- 53B: `Op::TaggedToI32` on bool / null / undefined AND BigInt TypeError ---
{
  function bitCheck(x) {
    return ((x | 0) + ((x & 7) << 4) + ((x ^ 3) << 8) + ((x >> 1) << 12)) | 0;
  }
  function isEvenInt(x) {
    return (x | 0) === x && (x & 1) === 0;
  }
  let acc = 0;
  for (let i = 0; i < 400; i++) {
    acc = (acc + bitCheck(i)) | 0;
    if (isEvenInt(i)) acc = (acc + 1) | 0;
  }
  const vals = [
    undefined, null, true, false, 0, -0, 1, -1, 2, -2,
    2147483647, -2147483648, 2147483648, -2147483649,
    1.9, -1.9, NaN, Infinity, -Infinity, "42", { valueOf() { return 7; } }
  ];
  const res = vals.map(v => bitCheck(v));
  const ev = [undefined, null, true, false, 0, 2, 3, -4, 1.5, NaN].map(v => isEvenInt(v) ? 1 : 0).join("");
  let biErrs = 0;
  for (const b of [0n, 1n, -1n, 42n, (1n << 80n), -(1n << 80n)]) {
    try {
      bitCheck(b);
    } catch (e) {
      if (e instanceof TypeError) biErrs++;
    }
    try {
      isEvenInt(b);
    } catch (e) {
      if (e instanceof TypeError) biErrs++;
    }
  }
  log("53B", acc, res.join(","), ev, biErrs);
}

// --- 53C: Private data-field GVN + store-to-load forwarding + d3-mut SetPriv + generic IterPure ---
{
  class Counter {
    #a = 1;
    #b = 2;
    #c = 3;
    #tag = null;
    #log = [];
    step(k) {
      const x = this.#a + this.#b;
      const y = this.#a + this.#b + this.#c;
      this.#a = (this.#a + k) | 0;
      const z = this.#a + this.#c;
      this.#b = (this.#b + z) | 0;
      return (x + y + this.#a + this.#b) | 0;
    }
    setTag(v) {
      this.#tag = v;
      return 1;
    }
    getTag() { return this.#tag; }
    setA(v) { this.#a = v; }
    getA() { return this.#a; }
    static aliasWrite(p, q, v1, v2) {
      p.#a = v1;
      q.#a = v2;
      return p.#a;
    }
    get #g() {
      this.#log.push("g");
      return this.#a;
    }
    set #g(v) {
      this.#log.push("s");
      this.#a = v;
    }
    accessorTest() {
      const a = this.#g + this.#g;
      this.#g = 77;
      const b = this.#g;
      return a * 1000 + b * 10 + this.#log.length;
    }
  }
  const c1 = new Counter();
  const c2 = new Counter();
  let s = 0;
  for (let i = 0; i < 400; i++) {
    s = (s + c1.step(i & 7)) | 0;
    c1.setA(i);
    s = (s + c1.getA()) | 0;
    c1.setTag(i & 1 ? i : { v: i });
    const t = c1.getTag();
    s = (s + (typeof t === "number" ? t : t.v)) | 0;
  }
  let aliasSame = 0, aliasDiff = 0;
  for (let i = 0; i < 400; i++) {
    aliasSame = Counter.aliasWrite(c1, c1, i, i + 100);
    aliasDiff = Counter.aliasWrite(c1, c2, i, i + 100);
  }
  let accRes = 0;
  for (let i = 0; i < 300; i++) {
    const tmp = new Counter();
    accRes = tmp.accessorTest();
  }
  let brandMiss = 0;
  for (const bad of [{}, null, 42]) {
    try { Counter.aliasWrite(bad, c1, 1, 2); } catch (e) { if (e instanceof TypeError) brandMiss++; }
  }
  let repSum = 0;
  for (let k = 0; k < 3; k++) {
    class Local {
      #v = k + 1;
      add(x) {
        const a = this.#v;
        this.#v = a + x;
        return this.#v + this.#v;
      }
    }
    const inst = new Local();
    for (let i = 0; i < 350; i++) repSum = (repSum + inst.add(1)) | 0;
  }
  class Range {
    constructor(lo, hi) { this.lo = lo; this.hi = hi; }
    [Symbol.iterator]() {
      let cur = this.lo, hi = this.hi;
      return {
        next() {
          return cur < hi ? { value: cur++, done: false } : { value: undefined, done: true };
        }
      };
    }
  }
  function sumIter(src) {
    let total = 0;
    for (const v of src) total += v;
    return total;
  }
  let iterSum = 0;
  const arr = [1, 2, 3, 4, 5];
  for (let i = 0; i < 400; i++) {
    iterSum += sumIter(i < 280 ? arr : new Range(1, 6));
  }
  let iterThrow = 0;
  const badIter = { [Symbol.iterator]() { throw new RangeError("boom"); } };
  function safeSumIter(src) {
    try { return sumIter(src); } catch (e) { return e instanceof RangeError ? -7 : -99; }
  }
  for (let i = 0; i < 400; i++) {
    iterThrow += safeSumIter(i < 300 ? new Range(1, 4) : badIter);
  }
  let nextGets = 0;
  const obsIter = {
    [Symbol.iterator]() {
      let i = 0;
      return {
        get next() {
          nextGets++;
          return () => i < 3 ? { value: ++i, done: false } : { value: undefined, done: true };
        }
      };
    }
  };
  const obsSum = sumIter(obsIter);
  log("53C", s, aliasSame, aliasDiff, accRes, brandMiss, repSum, iterSum, iterThrow, nextGets, obsSum);
}

// --- 53D: Compact class_prop_memo + coll_lookup_memo + sweep_young_classes slim prefetch ---
{
  const bases = [];
  class Root {
    constructor(v) { this.v = v; }
    get doubled() { return this.v * 2; }
    score() { return this.v + 1; }
  }
  for (let i = 0; i < 24; i++) {
    class Sub extends Root {
      score() { return this.v + i; }
    }
    bases.push(Sub);
  }
  const objs = [];
  for (let i = 0; i < 240; i++) objs.push(new bases[i % 24](i));
  function megaWalk(list) {
    let t = 0;
    for (let i = 0; i < list.length; i++) {
      const o = list[i];
      t = (t + o.score() + o.doubled) | 0;
    }
    return t;
  }
  let mSum = 0;
  for (let r = 0; r < 60; r++) mSum = (mSum + megaWalk(objs)) | 0;
  bases[3].prototype.score = function () { return this.v + 1000; };
  const afterMut = megaWalk(objs);
  const set = new Set(["div", "span", "p", "section", "article", "table", "tr", "td"]);
  const map = new Map([["div", 1], ["span", 2], ["p", 3], ["a", 4]]);
  const keys = ["div", "span", "p", "a", "h1", "section", "ul", "li"];
  function lookupLoop(s, m, ks) {
    let acc = 0;
    for (let i = 0; i < ks.length; i++) {
      const k = ks[i];
      if (s.has(k)) acc += 10;
      const v = m.get(k);
      if (v !== undefined) acc += v;
    }
    return acc;
  }
  let cSum = 0;
  for (let r = 0; r < 500; r++) {
    cSum += lookupLoop(set, map, keys);
    if (r === 350) { set.add("h1"); map.set("h1", 50); }
    if (r === 420) { set.delete("div"); map.delete("span"); }
  }
  let churn = 0;
  for (let r = 0; r < 25000; r++) {
    const a = [r, r + 1];
    const fn = () => a[0] + r;
    const o = { x: r, y: r & 7 };
    churn = (churn + fn() + o.y) | 0;
  }
  log("53D", mSum, afterMut, cSum, churn);
}

// --- 53E: Counted-loop `AddIK(iv, ±1, false)` wrap relaxation with i32::MAX / i32::MIN boundary tests ---
{
  function sumUp(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s = (s + i) | 0;
    return s;
  }
  function sumDown(n) {
    let s = 0;
    for (let i = n; i > 0; i--) s = (s + i) | 0;
    return s;
  }
  function upNearMax(start, end) {
    let last = 0;
    for (let i = start; i < end; i++) last = i;
    return last;
  }
  function upLeMax(start, end) {
    let count = 0;
    for (let i = start; i <= end; i++) {
      count++;
      if (count > 5) break;
    }
    return count;
  }
  function downNearMin(start, end) {
    let last = 0;
    for (let i = start; i > end; i--) last = i;
    return last;
  }
  function downGeMin(start, end) {
    let count = 0;
    for (let i = start; i >= end; i--) {
      count++;
      if (count > 5) break;
    }
    return count;
  }
  let a = 0, b = 0;
  for (let r = 0; r < 400; r++) {
    a = (a + sumUp(50)) | 0;
    b = (b + sumDown(50)) | 0;
    upNearMax(0, 10);
    upLeMax(0, 3);
    downNearMin(10, 0);
    downGeMin(3, 0);
  }
  const m1 = upNearMax(2147483644, 2147483647);
  const m2 = upLeMax(2147483645, 2147483647);
  const m3 = downNearMin(-2147483645, -2147483648);
  const m4 = downGeMin(-2147483646, -2147483648);
  log("53E", a, b, m1, m2, m3, m4);
}
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step53_answers_as_node() {
    let expected: &[&str] = &[
        "53A 9600 52 10380 fin,fin 10 99 4 12",
        "53B 183552000 768,768,529,768,768,768,529,-5009,4386,-4770,2147478639,-2147482880,-2147482880,2147478639,529,-5009,768,768,768,96586,13431 0000110100 12",
        "53C 33558002 499 399 2774 3 372750 6000 1100 1 6",
        "53D 5328000 98770 32992 625062500",
        "53E 490000 510000 2147483646 3 -2147483647 3",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn step53_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager_jit", "ZIPP_JIT_THRESHOLD", "1"),
        ("eager_opt", "ZIPP_OPT_TIER_UP", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("no_d3", "ZIPP_NO_OPT_D3", "1"),
        ("deopt1", "ZIPP_OPT_DEOPT_EVERY", "1"),
        ("deopt3", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("nursery_verify", "ZIPP_NURSERY_VERIFY", "1"),
        ("gc_stress", "ZIPP_GC_STRESS", "1"),
        ("no_53a_gen_disp", "ZIPP_NO_GEN_DISPATCH_INLINE", "1"),
        ("no_53b_t2i_prim", "ZIPP_NO_OPT_TAGGED_TO_I32_PRIM", "1"),
        ("no_53c_priv_gvn", "ZIPP_NO_OPT_PRIV_GVN", "1"),
        ("no_53c_iter_gen", "ZIPP_NO_OPT_ITER_GENERIC", "1"),
        ("no_53d_class_memo", "ZIPP_NO_CLASS_MEMO_COMPACT", "1"),
        ("no_53d_sweep_pf", "ZIPP_NO_SWEEP_SLIM_PF", "1"),
        ("no_53e_counted_wrap", "ZIPP_NO_OPT_COUNTED_ADD_WRAP", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step53_answers_as_node")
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
