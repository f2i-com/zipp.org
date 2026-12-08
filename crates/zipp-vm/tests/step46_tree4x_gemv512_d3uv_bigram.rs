//! Step 46 optimizations:
//! - 46A: Direct `rbx = callee_idx << 6` `Upvals::Vals` D3 addressing (`ZIPP_NO_D3_VAL_UV_DIRECT`)
//! - 46B: Direct block-0 same-param D3 self-tail loop (`ZIPP_NO_D3_SELF_TAIL_TRIM`)
//! - 46F: 4-way lockstep complete-tree GBDT kernel (`ZIPP_NO_TREE_KERNEL_4X`)
//! - 46G: Runtime-detected AVX-512F 8-wide `f64` GEMV (`ZIPP_NO_GEMV_AVX512`)
//! - 46J: Outlined `GetIndex` TypedArray cache lanes (`ZIPP_NO_OPT_TA_OUTLINE`)
//! - 46K: 4096-slot `packed_ascii_slots` + zero-FFI 1+1 ASCII bigram probe in
//!   `ColdTask::AddTSlow` (`ZIPP_NO_OPT_BIGRAM_FAST`)
//! - 46L: Power-of-two `drain_mark_stack` ring (`DEPTH = 16`), `m_idx!` leaf skip,
//!   and hoisted bounds checks in `trace_edges`.
//!
//! Expected lines are Node 24's exact outputs across default, eager JIT, eager
//! Tier O, no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and every individual off-switch.

const PROGRAM: &str = r##"
const log = (...a) => console.log(a.map(String).join(" "));

// --- 46A + 46B: Direct value-upvalue D3 addressing & same-param inline self-tail loop ---
{
  function makeOr(a, b) {
    return (x) => a(x) || b(x);
  }
  const makeLeaf = (target) => (x) => x.tag === target;
  let chain = makeLeaf("t63");
  for (let i = 62; i >= 0; i--) chain = makeOr(makeLeaf("t" + i), chain);
  let hits = 0;
  for (let r = 0; r < 60; r++) {
    for (let k = 0; k < 70; k += 7) {
      if (chain({ tag: "t" + k })) hits++;
    }
  }
  let deep = makeLeaf("hit");
  for (let i = 0; i < 2100; i++) deep = makeOr(makeLeaf("nope"), deep);
  const bad = makeOr((x) => { if (x.boom) throw new Error("boom"); return false; }, makeLeaf("ok"));
  let caught = 0;
  try { bad({ tag: "ok", boom: true }); } catch (e) { if (e.message === "boom") caught++; }
  function make5(a, b, c, d, e) {
    return (n) => (n <= 0 ? a + b + c + d + e : a + b - c + d + e + n);
  }
  const f5 = make5(1, 2, 3, 4, 5);
  let s5 = 0;
  for (let i = 0; i < 400; i++) s5 += f5(i & 3);
  log("46AB", hits, deep({ tag: "hit" }), deep({ tag: "miss" }), bad({ tag: "ok", boom: false }), caught, s5);
}

// --- 46F: 4-way lockstep complete-tree GBDT kernel ---
{
  function scoreBlocks(features, count, model, stride) {
    const out = new Float32Array(count);
    const internal = model.internal;
    const leafCount = internal + 1;
    const trees = model.features.length / internal;
    const { features: splitFeatures, thresholds, leaves, base } = model;
    for (let index = 0; index < count; index++) {
      const row = index * stride;
      let sum = base;
      for (let tree = 0; tree < trees; tree++) {
        const offset = tree * internal;
        let node = 0;
        while (node < internal) {
          const feature = splitFeatures[offset + node];
          node = feature < 0 || features[row + feature] <= thresholds[offset + node] ? 2 * node + 1 : 2 * node + 2;
        }
        sum += leaves[tree * leafCount + node - internal];
      }
      out[index] = 1 / (1 + Math.exp(-sum));
    }
    return out;
  }
  function ck(arr) {
    const u = new Uint32Array(arr.buffer, arr.byteOffset, arr.length);
    let h = 2166136261 >>> 0;
    for (let i = 0; i < u.length; i++) {
      const v = Number.isNaN(arr[i]) ? 0x7fc00000 : u[i];
      h = Math.imul(h ^ v, 16777619) >>> 0;
    }
    return h.toString(16);
  }
  function mkModel(internal, trees, stride, opts = {}) {
    const sf = new Array(trees * internal);
    const th = new Array(trees * internal);
    const lv = new Array(trees * (internal + 1));
    for (let i = 0; i < sf.length; i++) {
      if ((i * 7 + 1) % 5 === 0) {
        sf[i] = -1;
        th[i] = opts.negObj ? { valueOf() { throw new Error("must not read"); } } : 0;
      } else {
        sf[i] = (i * 11 + 3) % stride;
        th[i] = (i % 6 === 0) ? 0 : (i % 13 === 0 ? -0.0 : (i % 17 === 0 && opts.nanThr ? NaN : ((i * 29) % 100 - 50) * 0.02));
      }
    }
    for (let i = 0; i < lv.length; i++) {
      lv[i] = (i % 5 === 0) ? ((i % 3) - 1) : ((i * 19) % 200 - 100) * 0.005;
    }
    return { internal, base: -0.25, features: sf, thresholds: th, leaves: lv };
  }
  const stride = 12, count = 24;
  const f32 = new Float32Array(count * stride);
  const f64 = new Float64Array(count * stride);
  for (let i = 0; i < f32.length; i++) {
    const v = i === 17 ? NaN : i === 23 ? -0.0 : ((i * 43) % 100 - 50) * 0.025;
    f32[i] = v; f64[i] = v;
  }
  const mWarm = mkModel(15, 12, stride, { nanThr: true });
  for (let w = 0; w < 40; w++) { scoreBlocks(f32, count, mWarm, stride); scoreBlocks(f64, count, mWarm, stride); }
  const hs = [
    ck(scoreBlocks(f32, count, mkModel(1, 8, stride), stride)),
    ck(scoreBlocks(f32, count, mkModel(3, 5, stride), stride)),
    ck(scoreBlocks(f32, count, mkModel(7, 6, stride), stride)),
    ck(scoreBlocks(f32, count, mkModel(15, 11, stride, { negObj: true, nanThr: true }), stride)),
    ck(scoreBlocks(f32, count, mkModel(31, 9, stride), stride)),
    ck(scoreBlocks(f32, count, mkModel(6, 9, stride), stride)),
    ck(scoreBlocks(f64, count, mkModel(15, 8, stride, { negObj: true, nanThr: true }), stride)),
  ];
  const mBail = mkModel(7, 8, stride);
  mBail.leaves[5 * 8] = "0.5";
  const bOut = scoreBlocks(f32, 4, mBail, stride);
  log("46F", hs.join(","), ck(bOut));
}

// --- 46G: AVX-512F 8-wide f64 GEMV bit-exactness across row/col/bias shapes ---
{
  function affine(w, rows, cols, bias, input, inputOffset, out) {
    for (let row = 0, base = 0; row < rows; row++, base += cols) {
      let sum = bias === undefined ? 0 : bias[row];
      for (let col = 0; col < cols; col++) sum += w[base + col] * input[inputOffset + col];
      out[row] = sum;
    }
  }
  function ck(arr) {
    const u = new Uint32Array(arr.buffer, arr.byteOffset, arr.length);
    let h = 2166136261 >>> 0;
    for (let i = 0; i < u.length; i++) {
      const v = Number.isNaN(arr[i]) ? 0x7fc00000 : u[i];
      h = Math.imul(h ^ v, 16777619) >>> 0;
    }
    return h.toString(16);
  }
  const cases = [[8, 4], [15, 7], [16, 11], [32, 67], [48, 32], [64, 64], [96, 64], [100, 261]];
  const outH = [];
  for (const [r, c] of cases) {
    const w = new Float32Array(r * c);
    for (let i = 0; i < w.length; i++) w[i] = Math.fround(((i * 31 + 7) % 101 - 50) * 0.03125 + ((i & 7) - 3) * 1e-4);
    const x = new Float32Array(c + 3);
    for (let i = 0; i < x.length; i++) x[i] = Math.fround(((i * 47 + 5) % 83 - 41) * 0.0625 + ((i & 1) ? 1e-3 : -1e-3));
    const bf32 = new Float32Array(r), bf64 = new Float64Array(r), barr = new Array(r);
    for (let i = 0; i < r; i++) { bf32[i] = Math.fround(i * 0.1 - 2.0); bf64[i] = i * 0.125 - 1.5; barr[i] = i % 3 === 0 ? i : i * 0.25; }
    const o = new Float32Array(r);
    for (let k = 0; k < 25; k++) affine(w, r, c, bf32, x, 2, o);
    outH.push(ck(o));
    affine(w, r, c, undefined, x, 1, o); outH.push(ck(o));
    affine(w, r, c, bf64, x, 0, o); outH.push(ck(o));
    affine(w, r, c, barr, x, 1, o); outH.push(ck(o));
  }
  const wn = new Float32Array(16 * 8); wn[9 * 8 + 5] = NaN;
  const xn = new Float32Array(8).fill(1);
  const on = new Float32Array(16);
  affine(wn, 16, 8, undefined, xn, 0, on);
  log("46G", outH.slice(0, 8).join(","), outH.slice(8, 16).join(","), outH.slice(16, 24).join(","), outH.slice(24).join(","), Number.isNaN(on[9]), on[8]);
}

// --- 46J: Outlined TypedArray cache on GetIndex (Tagged + I32) ---
{
  function readTag(a, i) { return a[i]; }
  function readI32(a, i) { return (a[i] | 0) + 1; }
  const dense = ["aa", "bb", "cc"];
  const u8 = new Uint8Array([10, 200, 5]);
  const i32 = new Int32Array([-7, 42, 1000]);
  const f32 = new Float32Array([1.5, -2.5, 3.0]);
  let st = "", si = 0;
  for (let r = 0; r < 400; r++) {
    const idx = r & 3;
    const x = r % 5 === 0 ? u8 : r % 7 === 0 ? f32 : r % 11 === 0 ? "xyz" : dense;
    const v = readTag(x, idx);
    if (r >= 388) st += String(v) + ";";
    const y = r % 3 === 0 ? u8 : r % 4 === 0 ? i32 : [3, 6, 9];
    si = (si + readI32(y, r % 3)) | 0;
  }
  log("46J", st, si);
}

// --- 46K: Zero-FFI 1+1 ASCII bigram packed_ascii_slots (4096) in AddTSlow ---
{
  function cat(a, b) { return a + b; }
  const chars = Array.from("thequickbrownfox0123456789\0é");
  let acc = 0, last = "";
  for (let r = 0; r < 60; r++) {
    for (let i = 0; i < chars.length - 1; i++) {
      const s = cat(chars[i], chars[i + 1]);
      acc = (acc + s.length + s.charCodeAt(0) + s.charCodeAt(1) * 3) | 0;
      if (r === 59 && i < 4) last += s + "|";
    }
  }
  const nul = cat("\0", "a");
  const pad = cat("0", "7") + "," + cat("9", "9");
  log("46K", acc, last, nul.length, nul.charCodeAt(0), nul.charCodeAt(1), pad, cat("a", "\0").length);
}
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step46_answers_as_node() {
    let expected: &[&str] = &[
        "46AB 600 true false true 1 4800",
        "46F d0751644,a3289e53,70f801c6,519c9d4c,e18e0a99,a9e27a43,4c44d9a6 4604ec36",
        "46G 830604de,1e105f1c,f1b99ce6,1d386a8c,ab36a46d,82909c4e,121f9ca4,313f1fed d698bcfc,464c74d6,2199d9b,915e3efa,509da8e2,f3536ceb,6f0f4fbb,64b9d02c 20392e30,725b4483,a8bb5a38,3ad30b39,b23b0272,73067680,92c2470c,6d7017eb f95eaed8,3c22db44,2d64ff5f,a05c2859,21a9b483,42eab2a7,c1b81a40,ec39ff19 true 0",
        "46J aa;bb;5;undefined;1.5;bb;cc;undefined;x;bb;cc;undefined; 37626",
        "46K 569580 th|he|eq|qu| 2 0 97 07,99 2",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn step46_all_modes_answer_identically() {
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
        ("no_46a_val_uv_direct", "ZIPP_NO_D3_VAL_UV_DIRECT", "1"),
        ("no_46b_self_tail_trim", "ZIPP_NO_D3_SELF_TAIL_TRIM", "1"),
        ("no_46f_tree_4x", "ZIPP_NO_TREE_KERNEL_4X", "1"),
        ("no_46g_gemv_avx512", "ZIPP_NO_GEMV_AVX512", "1"),
        ("no_46j_ta_outline", "ZIPP_NO_OPT_TA_OUTLINE", "1"),
        ("no_46k_bigram_fast", "ZIPP_NO_OPT_BIGRAM_FAST", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step46_answers_as_node")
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
