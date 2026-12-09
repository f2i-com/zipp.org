//! Step 47 optimizations:
//! - 47A: Early `slot_ahead=20` young-sweep prefetch, `GEN_STR_PINNED` mirror
//!   prefetch, hoisted bounds checks, and reserved `ready*.buf` pushes in
//!   `Heap::sweep_young_classes` (`ZIPP_NO_SWEEP_EARLY_PF_UNCHECKED`)
//! - 47B: Skip major-GC `arr_pool` address `driftsort` (`ZIPP_NO_SKIP_ARR_POOL_SORT`)
//! - 47C: Direct `call => d3_self_entry` with slim 0/1-arg marshaling on non-tail
//!   recursive dynamic D3 calls (`ZIPP_NO_D3_SELF_CALL_DIRECT`)
//! - 47D: `HotMirror::fid`-first checks in `<stub:strict_eq>`, `emit_strict_eq_h`
//!   branch fallthrough elision, and `Op::StrCase` `this_mirror_raw` reuse
//!   (`ZIPP_NO_OPT_STRICT_EQ_FID_FIRST`)
//! - 47E: Loop-hoisted `this_mirror_raw`, identity `bit_loop_from1`, and
//!   `fid`-first checks in `<stub:arr_search>`, plus single `(coll_idx<<2)|op`
//!   tag in `<stub:coll_lookup>` (`ZIPP_NO_STUB_MICRO_TRIM`)
//! - 47F: Compact `disp0`/`disp8` encodings for Tier-O `LoadSlot`/`StoreSlot`
//!   offsets `0..=120` (`ZIPP_NO_OPT_DISP8_LOADS`)
//! - 47G: Branchless overlapping-load `Heap::pack_ascii_le8` and single-probe
//!   `packed_ascii_probe` / `alloc_str_settled_packed_ascii_known`.
//!
//! Expected lines are Node 24's exact outputs across default, eager JIT, eager
//! Tier O, no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and every individual off-switch.

const PROGRAM: &str = r##"
const log = (...a) => console.log(a.map(String).join(" "));

// --- 47A + 47B: Young sweep early prefetch / unchecked ready recycle + arr_pool across majors ---
{
  let retained = [];
  let sum = 0;
  for (let round = 0; round < 6; round++) {
    let keep = [];
    for (let i = 0; i < 4000; i++) {
      const s = ("tag_" + (i & 63)).slice(0, 2 + (i % 7));
      const o = { a: i, b: s, c: i & 7 };
      const arr = [i, s, o.c];
      const fn = (x) => x + i;
      if ((i & 31) === 0) keep.push([o, arr, fn(1)]);
      sum += s.length + arr.length;
    }
    retained = keep;
  }
  log("47AB", sum, retained.length, retained[retained.length - 1][2]);
}

// --- 47C: Non-tail direct recursive dynamic D3 self-calls (left-leaning OR chain, 0/1/2-arg, taint, throw) ---
{
  function makeOr(a, b) {
    return (el) => a(el) || b(el);
  }
  const leaf = (t) => (el) => el.name === t;
  let left = leaf("k0");
  for (let i = 1; i <= 24; i++) left = makeOr(left, leaf("k" + i));
  let hits = 0;
  for (let r = 0; r < 60; r++) {
    for (let k = 0; k < 30; k += 3) {
      if (left({ name: "k" + k })) hits++;
    }
  }
  let c0 = 0;
  const r0 = () => (++c0 < 12 ? r0() + 1 : 0);
  let s0 = 0;
  for (let i = 0; i < 50; i++) { c0 = 0; s0 += r0(); }
  const opt1 = (x) => (x === undefined ? 7 : opt1() + x);
  let s1 = 0;
  for (let i = 0; i < 80; i++) s1 += opt1(i & 3);
  const addRec = (a, b) => (a <= 0 ? b : addRec(a - 1, b + 2));
  let s2 = 0;
  for (let i = 0; i < 60; i++) s2 += addRec(5, i);
  const boomLeaf = (el) => { if (el.boom) throw new Error("s47"); return false; };
  const withBoom = makeOr(makeOr(boomLeaf, leaf("ok")), leaf("end"));
  let caught = 0;
  for (let i = 0; i < 40; i++) withBoom({ name: "end", boom: false });
  try { withBoom({ name: "ok", boom: true }); } catch (e) { if (e.message === "s47") caught++; }
  log("47C", hits, s0, s1, s2, withBoom({ name: "ok", boom: false }), caught);
}

// --- 47D: <stub:strict_eq> fid-first, emit_strict_eq_h fallthrough, Op::StrCase mirror reuse ---
{
  function eq(a, b) { return a === b; }
  function ne(a, b) { return a !== b; }
  function branchEq(a, b) { if (a === b) return 1; return 0; }
  function branchNe(a, b) { if (a !== b) return 1; return 0; }
  function lowEq(s, t) { return s.toLowerCase() === t; }
  function upEq(s, t) { return s.toUpperCase() === t; }
  class Box { constructor(v) { this.v = v; } }
  const b1 = new Box(1), b2 = new Box(2);
  const p1 = { x: 1 }, p2 = { x: 1 };
  const f1 = () => 1, f2 = () => 2;
  const m1 = new Map(), s1 = new Set();
  const rope1 = "abcdefgh" + "ijklm" + "nop";
  const rope2 = "abcde" + "fghijk" + "lmnop";
  const nul1 = "ab\0", nul2 = "ab";
  const cases = [
    ["div", ("XDIVY").slice(1, 4).toLowerCase()],
    ["SPAN", ("span").toUpperCase()],
    ["blockquote", ("XBLOCKQUOTEY").slice(1, 11).toLowerCase()],
    ["blockquote", "blockquotx"],
    [rope1, rope2],
    [nul1, nul2],
    ["", ("a").slice(1)],
    [b1, b1], [b1, b2], [p1, p2], [f1, f2], [m1, s1], [b1, "div"],
    [123456789012345678901n, 123456789012345678901n],
    [123456789012345678901n, 123456789012345678902n],
    [0, -0], [NaN, NaN], [Symbol.for("a"), Symbol.for("a")], [Symbol("a"), Symbol("a")],
  ];
  let mask = 0;
  for (let r = 0; r < 120; r++) {
    let m = 0;
    for (let i = 0; i < cases.length; i++) {
      const [a, b] = cases[i];
      const e = eq(a, b), n = ne(a, b), be = branchEq(a, b), bn = branchNe(a, b);
      if (e !== !n || (e ? 1 : 0) !== be || (n ? 1 : 0) !== bn) throw new Error("mismatch " + i);
      if (e) m |= (1 << i);
    }
    mask = m;
  }
  let lc = 0;
  const tags = ["A", "P", "DIV", "SPAN", "TABLE", "SECTION", "ARTICLE", "HEADER", "FOOTER", "BLOCKQUOTE", "", "a\0B"];
  for (let r = 0; r < 120; r++) {
    for (const t of tags) {
      if (lowEq(t, t.toLowerCase())) lc++;
      if (upEq(t, t.toUpperCase())) lc++;
      if (lowEq(t, "nope")) lc += 100;
    }
  }
  log("47D", mask.toString(16), lc);
}

// --- 47E: <stub:arr_search> (this_mirror hoist, bit_loop_from1, fid-first) & <stub:coll_lookup> ---
{
  class Node { constructor(id) { this.id = id; } }
  const n0 = new Node(0), n1 = new Node(1), n2 = new Node(2), n3 = new Node(3);
  const objs = [n0, n1, n2];
  const single = [n0];
  const packed = ["alpha", "beta", "gamma", "delta", "ab\0", n1, 42];
  const longStrs = ["aaaaaaaaaaaa", "bbbbbbbbbbbb", "cccccccccccc", "short", n0, "dddddddddd1234"];
  const atoms = ["script", "style", "iframe", "noscript", n2, ("X" + "template").slice(1)];
  const holey = [1, , 3];
  const mk = (s) => ("_" + s + "_").slice(1, 1 + s.length);
  function runSearch() {
    let acc = 0;
    acc += objs.indexOf(n0) + objs.indexOf(n1) * 10 + objs.indexOf(n3) * 100;
    acc += (single.includes(n0) ? 1 : 0) + (single.includes(n1) ? 2 : 0);
    acc += packed.indexOf(mk("gamma")) + (packed.includes(mk("ab")) ? 50 : 0) + (packed.includes(mk("ab\0")) ? 5 : 0);
    acc += longStrs.indexOf(mk("cccccccccccc")) + longStrs.indexOf(mk("dddddddddd1234")) + longStrs.indexOf(mk("zzzzzzzzzzzz"));
    acc += (longStrs.includes(mk("bbbbbbbbbbbb")) ? 7 : 0) + (longStrs.includes(mk("cccccccccccx")) ? 99 : 0);
    acc += atoms.indexOf("iframe") + (atoms.includes("template") ? 11 : 0) + (atoms.includes("div") ? 88 : 0);
    acc += (holey.includes(undefined) ? 13 : 0) + (holey.indexOf(undefined) === -1 ? 17 : 0);
    return acc;
  }
  const map = new Map([["a", 1], ["bcdefghi", 2], ["long_key_12345", 3], [n1, 4], [7, 5]]);
  const set = new Set(["div", "span", "blockquote_tag", n2, 9]);
  const wm = new WeakMap([[n0, 10], [n2, 20]]);
  function runColl() {
    let s = 0;
    s += (map.get(mk("a")) ?? 0) + (map.get(mk("bcdefghi")) ?? 0) + (map.get(mk("long_key_12345")) ?? 0);
    s += (map.get(mk("missing")) ?? 100) + (map.get(n1) ?? 0) + (map.get(7) ?? 0);
    s += (map.has(mk("a")) ? 1 : 0) + (map.has(mk("z")) ? 2 : 0);
    s += (set.has(mk("div")) ? 1 : 0) + (set.has(mk("blockquote_tag")) ? 2 : 0) + (set.has(mk("none")) ? 4 : 0) + (set.has(n2) ? 8 : 0) + (set.has(9) ? 16 : 0);
    s += (wm.get(n0) ?? 0) + (wm.get(n1) ?? 0) + (wm.get(n2) ?? 0);
    return s;
  }
  let sa = 0, sc = 0;
  for (let i = 0; i < 150; i++) { sa = runSearch(); sc = runColl(); }
  log("47E", sa, sc);
}

// --- 47F: LoadSlot / StoreSlot disp0 / disp8 (slots 0..15) / disp32 (slots 16..19) ---
{
  function makeWide(k) {
    return {
      f0: k, f1: k+1, f2: k+2, f3: k+3, f4: k+4, f5: k+5, f6: k+6, f7: k+7,
      f8: k+8, f9: k+9, f10: k+10, f11: k+11, f12: k+12, f13: k+13, f14: k+14, f15: k+15,
      f16: k+16, f17: k+17, f18: k+18, f19: k+19,
    };
  }
  function touch(o) {
    o.f0 += 1; o.f1 += 2; o.f8 += 3; o.f15 += 4; o.f16 += 5; o.f19 += 6;
    return o.f0 + o.f1 + o.f2 + o.f7 + o.f8 + o.f14 + o.f15 + o.f16 + o.f17 + o.f19;
  }
  const obj = makeWide(10);
  let last = 0;
  for (let i = 0; i < 200; i++) last = touch(obj);
  log("47F", last, obj.f0, obj.f15, obj.f16, obj.f19);
}

// --- 47G: pack_ascii_le8 + packed_ascii_probe for lengths 1..=8 (including NULs) and >8 ---
{
  const src = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ\0!@#";
  const seen = [];
  for (let r = 0; r < 60; r++) {
    for (let len = 1; len <= 10; len++) {
      const a = src.slice(len * 3, len * 3 + len);
      const b = ("*" + src).slice(1 + len * 3, 1 + len * 3 + len);
      if (a !== b || a.length !== len) throw new Error("slice len " + len);
      if (r === 59) seen.push(a);
    }
    const zn = src.slice(60, 64);
    const z2 = src.slice(61, 63);
    const z1 = src.slice(61, 62);
    if (z2 === z1 || zn.length !== 4 || zn.charCodeAt(2) !== 0) throw new Error("nul slice");
  }
  log("47G", seen.join("|"));
}
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step47_answers_as_node() {
    let expected: &[&str] = &[
        "47AB 180066 125 3969",
        "47C 540 550 680 2370 true 1",
        "47D 2a0d7 2880",
        "47E -26 173",
        "47F 4399 210 825 1026 1229",
        "47G 3|67|9ab|cdef|fghij|ijklmn|lmnopqr|opqrstuv|rstuvwxyz|uvwxyzABCD",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn step47_all_modes_answer_identically() {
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
        ("no_47a_sweep_pf", "ZIPP_NO_SWEEP_EARLY_PF_UNCHECKED", "1"),
        ("no_47b_arr_sort", "ZIPP_NO_SKIP_ARR_POOL_SORT", "1"),
        ("no_47c_d3_self", "ZIPP_NO_D3_SELF_CALL_DIRECT", "1"),
        ("no_47d_eq_fid", "ZIPP_NO_OPT_STRICT_EQ_FID_FIRST", "1"),
        ("no_47e_stub_trim", "ZIPP_NO_STUB_MICRO_TRIM", "1"),
        ("no_47f_disp8", "ZIPP_NO_OPT_DISP8_LOADS", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step47_answers_as_node")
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
