//! Step 6 optimizations:
//! - Epoch-guarded `TaPinCache` for dense JS `Array` pins (`ZIPP_NO_TA_ARR_PIN_CACHE`)
//! - 2-way ILP unrolled decision-tree kernel (`ZIPP_NO_TREE_KERNEL_2X`)
//! - `fuse_get_index_f64` across `FrameState` uses + all integer TypedArray inline loads (`ZIPP_NO_OPT_F64_FS_FUSE`)
//! - Zero-FFI `<stub:arr_push>` fast path on `GetProp("push") + CallThis` (`ZIPP_NO_OPT_PROP_PUSH_FAST`)
//! - Dominator-tree implied branch folding + `TaggedTruthy` GVN (`ZIPP_NO_OPT_IMPLIED_BRANCH`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, deopt-every-3, GC-stress, and every individual off-switch.

const PROGRAM: &str = r##"
// 1. 2-way tree-walk kernel + dense Array TaPinCache (even/odd trees, int+float thr/leaves, feat<0, NaN, non-pow2, mid_fallback, array mutations)
function evalTrees(features, count, stride, splitFeatures, thresholds, leaves, internal, base) {
  const out = new Float32Array(count);
  const leafCount = internal + 1;
  const trees = splitFeatures.length / internal;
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
    out[index] = sum;
  }
  return out;
}
function runTreeCase(trees, internal, mutateMid) {
  const leafCount = internal + 1;
  const stride = 6;
  const count = 40;
  const features = new Float32Array(count * stride);
  for (let i = 0; i < features.length; i++) features[i] = ((i * 7) % 13) * 0.25 - 1.0;
  features[3] = NaN;
  const sf = [], thr = [], lv = [];
  for (let t = 0; t < trees; t++) {
    for (let n = 0; n < internal; n++) {
      sf.push((t + n) % 7 === 0 ? -1 : (t + n) % stride);
      thr.push((t + n) % 3 === 0 ? 0 : ((t + n) % 5) * 0.35 - 0.5);
    }
    for (let l = 0; l < leafCount; l++) {
      lv.push((t + l) % 4 === 0 ? ((t + l) & 3) : ((t * 3 + l) % 7) * 0.125 - 0.25);
    }
  }
  let acc = 0;
  for (let r = 0; r < 6; r++) {
    if (mutateMid && r === 4) {
      lv[0] = 1.5;
      sf.push(0); sf.pop();
    }
    const out = evalTrees(features, count, stride, sf, thr, lv, internal, 0.5);
    for (let i = 0; i < out.length; i++) acc += out[i];
  }
  if (mutateMid) {
    const sfBad = sf.slice();
    sfBad[internal + 1] = 999;
    const outBad = evalTrees(features, 4, stride, sfBad, thr, lv, internal, 0.5);
    acc += outBad[0] + outBad[1];
  }
  return Math.round(acc * 1000);
}
console.log("trees " + runTreeCase(16, 7, true) + " " + runTreeCase(17, 7, false) + " " + runTreeCase(10, 5, false));

// 2. fuse_get_index_f64 across FrameStates + all 9 TypedArray kinds + mid-expr exception
function combineAll(f32, f64, i32, u32, i16, u16, i8, u8, u8c, n) {
  let s = 0;
  for (let i = 0; i < n; i++) {
    s += (f32[i] + f64[i]) + (i32[i] - u32[i]) + (i16[i] + u16[i]) + (i8[i] + u8[i] + u8c[i]);
  }
  return s;
}
const N = 64;
const f32 = new Float32Array(N), f64 = new Float64Array(N), i32 = new Int32Array(N), u32 = new Uint32Array(N);
const i16 = new Int16Array(N), u16 = new Uint16Array(N), i8 = new Int8Array(N), u8 = new Uint8Array(N), u8c = new Uint8ClampedArray(N);
for (let i = 0; i < N; i++) {
  f32[i] = i * 0.5 - 10; f64[i] = i * 0.25;
  i32[i] = -1000 + i * 17; u32[i] = 0x80000000 + i * 3;
  i16[i] = -300 + i * 5; u16[i] = 40000 + i;
  i8[i] = -120 + i; u8[i] = 180 + (i & 63); u8c[i] = 250;
}
let taSum = 0;
for (let r = 0; r < 250; r++) taSum += combineAll(f32, f64, i32, u32, i16, u16, i8, u8, u8c, N);
function addPair(a, b, i) { return a[i] + b[i]; }
let pairSum = 0, pairErr = "";
for (let r = 0; r < 300; r++) pairSum += addPair(f32, f64, r & 63);
try { addPair(f32, null, 0); } catch (e) { pairErr = e.name; }
console.log("taFuse " + Math.round(taSum) + " " + Math.round(pairSum * 100) + " " + pairErr);

// 3. GetProp("push") + CallThis fast path + monkey-patch guard
function buildTokens(n, useCustom) {
  const tokens = useCustom ? { items: [], push(x) { this.items.push(x.v * 2); return this.items.length; } } : [];
  for (let i = 0; i < n; i++) {
    tokens.push({ kind: i & 3, v: i + 1 });
  }
  return useCustom ? tokens.items.length + tokens.items[n - 1] : tokens.length + tokens[n - 1].v;
}
let pSum = 0;
for (let r = 0; r < 300; r++) pSum += buildTokens(20, r === 299);
const origPush = Array.prototype.push;
let customHits = 0;
Array.prototype.push = function(x) { customHits++; return origPush.call(this, x); };
pSum += buildTokens(5, false);
Array.prototype.push = origPush;
console.log("propPush " + pSum + " " + customHits);

// 4. fold_implied_branches + TaggedTruthy GVN (including StrAppendInPlace non-folding!)
function checkFlag(cfg, x) {
  if (cfg.on) return x + 1;
  return x - 1;
}
function runBranch(cfg, s0, n) {
  let acc = 0;
  for (let i = 0; i < n; i++) {
    if (cfg.on) {
      acc += checkFlag(cfg, i);
      if (cfg.on) acc += 2;
    } else {
      acc += checkFlag(cfg, i);
    }
    let s = s0;
    if (!s) {
      s += "x";
      if (s) acc += 10;
    }
  }
  return acc;
}
let bSum = 0;
for (let r = 0; r < 250; r++) bSum += runBranch({ on: (r & 1) === 0 }, r & 2 ? "" : "a", 10);
console.log("impBr " + bSum);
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
fn step6_answers_as_node() {
    let expected: &[&str] = &[
        "trees 565375 572250 309750",
        "taFuse -34359102902000 375750 TypeError",
        "propPush 12030 5",
        "impBr 26150",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step6_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("nursery_verify", "ZIPP_NURSERY_VERIFY", "1"),
        ("gc_stress", "ZIPP_GC_STRESS", "1"),
        ("no_arr_pin", "ZIPP_NO_TA_ARR_PIN_CACHE", "1"),
        ("no_tree2x", "ZIPP_NO_TREE_KERNEL_2X", "1"),
        ("no_f64_fuse", "ZIPP_NO_OPT_F64_FS_FUSE", "1"),
        ("no_prop_push", "ZIPP_NO_OPT_PROP_PUSH_FAST", "1"),
        ("no_imp_br", "ZIPP_NO_OPT_IMPLIED_BRANCH", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step6_answers_as_node")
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
