//! Step 7 optimizations:
//! - Zero-FFI 2-way `<stub:coll_lookup>` memo for proved `Map.get`/`Map.has`/`Set.has`
//!   over packed 1..=8B ASCII strings, `i32` keys, and identity `HeapObj::Object` keys,
//!   guarded by `Heap::version_of(coll_idx)` (`ZIPP_NO_COLL_LOOKUP_MEMO`)
//! - Statically non-heap store barrier elision in Tier O (`ZIPP_NO_OPT_PRIM_NO_BARRIER`)
//! - String-first & tightened `Op::Length` fast path in Tier O (`ZIPP_NO_OPT_STR_LEN_FAST`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-3, nursery-verify, GC-stress, and
//! every individual off-switch.

const PROGRAM: &str = r##"
// 1. <stub:coll_lookup> memo: packed 1..=8B ASCII strings (including trailing NULs, single-char, slices),
//    >8B strings, empty "", non-ASCII, i32, -0/+0/NaN/f64, object keys, closures (cannot spoof packed str!),
//    mutations (set/overwrite/delete/clear/add/loop-tier delete), GC churn, prototype patching & own shadow.
function testCollMemo() {
  const m = new Map();
  const s = new Set();
  const o1 = { id: 1 }, o2 = { id: 2 }, o3 = { id: 3 };
  const clo = (() => { let x = 97; return () => x; })();
  m.set("a", 10);
  m.set("a\0", 20);
  m.set("a\0\0", 30);
  m.set("div", o1);
  m.set("blockquote", 40);
  m.set("", 50);
  m.set("é", 60);
  m.set(0, 70);
  m.set(42, 80);
  m.set(NaN, 90);
  m.set(o1, "obj1");
  m.set(o2, "obj2");
  m.set(clo, "clo1");

  s.add("a"); s.add("a\0"); s.add("span"); s.add("figcaption"); s.add(""); s.add(0); s.add(7); s.add(o1); s.add(clo);

  function probeMap(map, k) { return map.get(k); }
  function hasMap(map, k) { return map.has(k); }
  function hasSet(set, k) { return set.has(k); }

  let acc = 0;
  const raw = "xxdivyy";
  for (let i = 0; i < 350; i++) {
    const sl = raw.slice(2, 5);
    acc += probeMap(m, "a") + probeMap(m, "a\0") + probeMap(m, "a\0\0");
    acc += probeMap(m, sl).id;
    acc += probeMap(m, "blockquote") + probeMap(m, "") + probeMap(m, "é");
    acc += probeMap(m, -0) + probeMap(m, 0) + probeMap(m, 42) + probeMap(m, NaN);
    acc += probeMap(m, o1) === "obj1" ? 1 : 0;
    acc += probeMap(m, o2) === "obj2" ? 2 : 0;
    acc += probeMap(m, o3) === undefined ? 3 : 0;
    acc += probeMap(m, clo) === "clo1" ? 4 : 0;
    acc += probeMap(m, "missing") === undefined ? 5 : 0;
    acc += hasMap(m, "a\0") ? 1 : 0;
    acc += hasMap(m, "a\0\0\0") ? 100 : 0;
    acc += hasMap(m, o1) ? 1 : 0;
    acc += hasMap(m, o3) ? 100 : 0;
    acc += hasSet(s, "span") ? 1 : 0;
    acc += hasSet(s, "a\0") ? 1 : 0;
    acc += hasSet(s, "a\0\0") ? 100 : 0;
    acc += hasSet(s, "figcaption") ? 1 : 0;
    acc += hasSet(s, -0) ? 1 : 0;
    acc += hasSet(s, 7) ? 1 : 0;
    acc += hasSet(s, o1) ? 1 : 0;
    acc += hasSet(s, o3) ? 100 : 0;
    acc += hasSet(s, clo) ? 1 : 0;
  }

  m.set("a", 111);
  const afterOverwrite = probeMap(m, "a");
  m.delete("a");
  const afterDel = [probeMap(m, "a"), hasMap(m, "a")];
  s.delete("span");
  s.delete(o1);
  const afterSetDel = [hasSet(s, "span"), hasSet(s, o1)];
  s.add("span");
  const afterSetReAdd = hasSet(s, "span");
  m.clear();
  s.clear();
  const afterClear = [probeMap(m, "div"), hasMap(m, 42), hasSet(s, "span"), hasSet(s, 7)];

  const m2 = new Map();
  const s2 = new Set();
  for (let i = 0; i < 60; i++) { m2.set("k" + i, i); s2.add("k" + i); }
  let pre = 0, post = 0;
  for (let i = 0; i < 60; i++) { pre += probeMap(m2, "k" + i) + (hasSet(s2, "k" + i) ? 1 : 0); }
  for (let i = 0; i < 60; i += 2) { m2.delete("k" + i); s2.delete("k" + i); }
  for (let i = 0; i < 60; i++) { post += (probeMap(m2, "k" + i) ?? -1) + (hasSet(s2, "k" + i) ? 1 : 0); }

  const keepVal = { tag: 777 };
  const keepMap = new Map([["stay", keepVal]]);
  const keepKey = { k: 1 };
  keepMap.set(keepKey, 888);
  let churnOk = 0;
  for (let r = 0; r < 120; r++) {
    const tmp = { z: r };
    if (probeMap(keepMap, tmp) === undefined) churnOk++;
    if (probeMap(keepMap, "stay").tag === 777) churnOk++;
    if (probeMap(keepMap, keepKey) === 888) churnOk++;
    const dead = new Map([["stay", { tag: r }]]);
    if (probeMap(dead, "stay").tag === r) churnOk++;
  }

  const shadowed = new Map([["a", 1]]);
  shadowed.get = () => 999;
  const shadRes = probeMap(shadowed, "a");

  console.log("coll " + acc + " " + afterOverwrite + " " + afterDel.join(",") + " " + afterSetDel.join(",") + " " + afterSetReAdd + " " + afterClear.join(",") + " " + pre + "/" + post + " " + churnOk + " " + shadRes);
}
testCollMemo();

// 2. Non-heap store barrier elision: old holders receiving primitive stores interleaved with young heap stores
function testPrimBarrier() {
  const holders = [];
  for (let i = 0; i < 64; i++) holders.push({ a: 0, b: null, c: false, d: 1.5 });
  const arr = new Array(64).fill(0);
  let cellVar = 0;
  function mutateHolder(h, idx, useObj) {
    h.a = idx + 1;
    h.b = useObj ? { v: idx * 3 } : null;
    h.c = (idx & 1) === 0;
    h.d = idx * 0.25 + 0.5;
    arr[idx & 63] = idx + 7;
    cellVar = idx + 2;
    const condPrim = (idx & 1) === 0 ? 10 : 20;
    h.a = h.a + condPrim;
  }
  for (let r = 0; r < 400; r++) {
    mutateHolder(holders[r & 63], r, (r % 5) === 0);
  }
  let sum = 0;
  for (let i = 0; i < 64; i++) {
    sum += holders[i].a + (holders[i].b ? holders[i].b.v : 0) + (holders[i].c ? 1 : 0) + Math.round(holders[i].d * 4) + arr[i];
  }
  console.log("primBar " + sum + " " + cellVar);
}
testPrimBarrier();

// 3. String-first & tightened Op::Length: flat ASCII, empty "", UTF-16 surrogate pairs, Cons rope,
//    plus dense Array and generic object/getter arriving at a string-hinted site!
function testStrLen() {
  class Scanner {
    constructor(buf) { this.buffer = buf; this.index = 0; }
    scan() {
      let total = 0;
      while (this.index < this.buffer.length) {
        total += this.buffer.charCodeAt(this.index);
        this.index++;
      }
      return total;
    }
  }
  function polyLen(x, isStr) {
    let c = isStr && x.length > 0 ? x.charCodeAt(0) : 0;
    return x.length * 1000 + c;
  }
  let s1 = 0;
  for (let i = 0; i < 300; i++) {
    const sc = new Scanner("hello world");
    s1 += sc.scan();
  }
  const scEmpty = new Scanner("");
  const scUtf16 = new Scanner("a😀b");
  let rope = "ab";
  for (let i = 0; i < 6; i++) rope = rope + rope;
  const scRope = new Scanner(rope);

  let pAcc = 0;
  for (let i = 0; i < 300; i++) {
    pAcc += polyLen("abc", true);
    pAcc += polyLen("", true);
    pAcc += polyLen("é😀", true);
    pAcc += polyLen([1, 2, 3, 4], false);
  }
  const objLen = polyLen({ length: 7 }, false);
  let getterHits = 0;
  const getLen = polyLen({ get length() { getterHits++; return 9; } }, false);
  console.log("strLen " + s1 + " " + scEmpty.scan() + " " + scUtf16.scan() + " " + scRope.scan() + " " + pAcc + " " + objLen + " " + getLen + " " + getterHits);
}
testStrLen();
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output
        .iter()
        .flat_map(|l| l.lines().map(str::to_string))
        .collect()
}

#[test]
fn step7_answers_as_node() {
    let expected: &[&str] = &[
        "coll 190750 111 ,false false,false true ,false,false,false 1830/900 480 999",
        "primBar 85422 401",
        "strLen 334800 0 112384 12480 3099000 7000 9000 1",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step7_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("no_d3", "ZIPP_NO_OPT_D3", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("nursery_verify", "ZIPP_NURSERY_VERIFY", "1"),
        ("gc_stress", "ZIPP_GC_STRESS", "1"),
        ("no_coll_memo", "ZIPP_NO_COLL_LOOKUP_MEMO", "1"),
        ("no_prim_bar", "ZIPP_NO_OPT_PRIM_NO_BARRIER", "1"),
        ("no_str_len", "ZIPP_NO_OPT_STR_LEN_FAST", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step7_answers_as_node")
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
