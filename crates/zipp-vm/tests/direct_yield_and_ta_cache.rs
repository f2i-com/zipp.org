//! Tier C direct native `yield_entry` dispatch into pure register-homed regions
//! (`ZIPP_NO_DIRECT_YIELD_ENTRY`) and per-pin epoch-guarded `TaPinCache` in
//! register-homed region prologues (`ZIPP_NO_TA_SNAP_CACHE`), plus
//! `ArrayBuffer.prototype.resize` epoch invalidation.
//!
//! Expected outputs in `direct_yield_and_ta_cache_answers_as_node` are Node 24's
//! exact lines, verified across default, eager JIT, no-JIT, no-Tier-O,
//! deopt-every-3, GC-stress, and both off-switches.

const PROGRAM: &str = r##"
function log(s) { console.log(s); }

// 1. addBag-style Float32Array saxpy in Tier C yield_entry + TaPinCache + switching arrays
function addBag(tokens, weights, out, scale, D) {
  for (const tok of tokens) {
    const off = tok * D;
    for (let i = 0; i < D; i++) {
      out[i] += weights[off + i] * scale;
    }
  }
}
const D = 16;
const w1 = new Float32Array(64 * D);
const w2 = new Float32Array(64 * D);
for (let i = 0; i < w1.length; i++) { w1[i] = ((i * 7) % 19 - 9) * 0.125; w2[i] = ((i * 11) % 13 - 6) * 0.25; }
const out1 = new Float32Array(D);
const out2 = new Float32Array(D);
const toks = [0, 3, 7, 15, 31, 63, 2, 5];
for (let r = 0; r < 400; r++) {
  out1.fill(0);
  addBag(toks, w1, out1, 0.5, D);
}
addBag(toks, w2, out2, 1.5, D);
// Zero-trip inner loop
addBag(toks, w1, out2, 1.0, 0);
log("addBag1 " + Array.from(out1).map(x => x.toFixed(4)).join(","));
log("addBag2 " + Array.from(out2).map(x => x.toFixed(4)).join(","));

// 2. INT / INT-GPR region with global + Int32Array pin inside Tier C yield_entry
var gBias = 3;
function sumInt(arr, n, reps) {
  let total = 0;
  for (let r = 0; r < reps; r++) {
    let s = 0;
    for (let i = 0; i < n; i++) {
      s = (s + arr[i] + gBias) | 0;
    }
    total = (total + s) | 0;
  }
  return total;
}
const i32 = new Int32Array(32);
for (let i = 0; i < 32; i++) i32[i] = i * 3 - 20;
let iRes = 0;
for (let k = 0; k < 400; k++) iRes = sumInt(i32, 32, 4);
gBias = 7;
const iRes2 = sumInt(i32, 32, 4);
log("sumInt " + iRes + " " + iRes2);

// 3. ArrayBuffer.prototype.transfer() detach invalidates hot TaPinCache
function readWriteF32(arr, n) {
  let s = 0;
  for (const tag of [1, 2]) {
    for (let i = 0; i < n; i++) {
      arr[i] = arr[i] + tag;
      s += arr[i];
    }
  }
  return s;
}
const abDet = new ArrayBuffer(64);
const fDet = new Float32Array(abDet);
for (let i = 0; i < 16; i++) fDet[i] = i;
for (let k = 0; k < 400; k++) { fDet.fill(1); readWriteF32(fDet, 16); }
fDet.fill(1);
const beforeDet = readWriteF32(fDet, 16);
const abMoved = abDet.transfer();
const afterDet = readWriteF32(fDet, 4);
const movedView = new Float32Array(abMoved);
log("detach " + beforeDet + " " + afterDet + " moved0=" + movedView[0] + " detLen=" + fDet.length);

// 4. Resizable ArrayBuffer: shrink (OOB) and grow back (both fixed and length-tracking)
function sumF32Track(arr) {
  let s = 0;
  for (const m of [1, 2]) {
    const n = arr.length;
    for (let i = 0; i < n; i++) s += arr[i] * m;
  }
  return s;
}
const rab = new ArrayBuffer(32, { maxByteLength: 128 });
const fixedView = new Float32Array(rab, 0, 8);
const trackView = new Float32Array(rab);
for (let i = 0; i < 8; i++) fixedView[i] = i + 1;
for (let k = 0; k < 400; k++) { sumF32Track(fixedView); sumF32Track(trackView); }
const rabBefore = sumF32Track(fixedView) + "|" + sumF32Track(trackView);
rab.resize(16); // shrink to 4 floats: fixedView is now OOB (len=0), trackView len=4
const rabShrunk = sumF32Track(fixedView) + "|" + sumF32Track(trackView) + "|" + fixedView.length + "|" + trackView.length;
rab.resize(64); // grow to 16 floats: fixedView back in bounds (len=8), trackView len=16
for (let i = 4; i < 16; i++) trackView[i] = 10;
const rabGrown = sumF32Track(fixedView) + "|" + sumF32Track(trackView);
log("rab " + rabBefore + " -> " + rabShrunk + " -> " + rabGrown);

// 5. SharedArrayBuffer (fixed + growable GSAB): must not stale-cache across grow
const gsab = new SharedArrayBuffer(16, { maxByteLength: 64 });
const sView = new Float32Array(gsab);
for (let i = 0; i < 4; i++) sView[i] = i + 1;
for (let k = 0; k < 400; k++) sumF32Track(sView);
const sabBefore = sumF32Track(sView);
gsab.grow(32);
for (let i = 4; i < 8; i++) sView[i] = 2;
const sabAfter = sumF32Track(sView);
log("gsab " + sabBefore + " -> " + sabAfter);

// 6. GC churn between calls to hot TaPinCache function (ABA protection)
const gcOut = new Float32Array(D);
for (let k = 0; k < 250; k++) {
  let junk = [];
  for (let j = 0; j < 40; j++) junk.push({ a: j, b: "s" + k + "_" + j });
  gcOut.fill(0);
  addBag([1, 2], w1, gcOut, 1.0, D);
}
log("gcChurn " + gcOut[0].toFixed(4) + "," + gcOut[15].toFixed(4));

// 7. Region deopt -> decay -> chronic deopt eviction -> fallback (INT -> DOUBLE -> Tier C)
function mixedAccum(arr, n, inc) {
  let acc = 0;
  for (const pass of [0, 1]) {
    let s = 0;
    for (let i = 0; i < n; i++) s += arr[i] + inc;
    acc += s;
  }
  return acc;
}
const mArr = new Int32Array([1, 2, 3, 4, 5, 6, 7, 8]);
for (let k = 0; k < 400; k++) mixedAccum(mArr, 8, 1);
const m1 = mixedAccum(mArr, 8, 1);
const m2 = mixedAccum(mArr, 8, 0.5);
for (let k = 0; k < 100; k++) mixedAccum(mArr, 8, 1);
const m3 = mixedAccum(mArr, 8, 0.25);
const m4 = mixedAccum(mArr, 8, 0.25);
const m5 = mixedAccum(mArr, 8, 0.25);
const m6 = mixedAccum(mArr, 8, 0.25);
const m7 = mixedAccum([1, 2, 3, 4, 5, 6, 7, 8], 8, 1);
log("deopt " + [m1, m2, m3, m4, m5, m6, m7].join(","));

// 8. Multi-exit break inside direct yield_entry loop
function findFirstAbove(arr, n, thresh) {
  let found = -1;
  for (const bias of [0, 1]) {
    for (let i = 0; i < n; i++) {
      if (arr[i] + bias > thresh) { found = i; break; }
    }
  }
  return found;
}
const fArr = new Float32Array([1, 2, 3, 4, 10, 20, 30, 40]);
let ff = 0;
for (let k = 0; k < 400; k++) ff = findFirstAbove(fArr, 8, 9);
log("break " + ff + " " + findFirstAbove(fArr, 8, 100) + " " + findFirstAbove(fArr, 8, 1));

// 9. Global route epoch change (defineProperty getter over global read by region)
gScale = 2;
function scaleSum(arr, n) {
  let acc = 0;
  for (const pass of [1, 2]) {
    let s = 0;
    for (let i = 0; i < n; i++) s += arr[i] * gScale;
    acc += s;
  }
  return acc;
}
const sArr = new Float32Array([1, 2, 3, 4]);
for (let k = 0; k < 400; k++) scaleSum(sArr, 4);
const beforeRoute = scaleSum(sArr, 4);
let getterHits = 0;
Object.defineProperty(globalThis, "gScale", {
  get() { getterHits++; return 5; },
  configurable: true,
});
const afterRoute = scaleSum(sArr, 4);
log("globalRoute " + beforeRoute + " " + afterRoute + " hits=" + getterHits);

// 10. Recursive caller invoking a Tier C yield_entry function
function recCaller(depth, arr) {
  if (depth <= 0) return sumInt(arr, 32, 2);
  return recCaller(depth - 1, arr) + 1;
}
let recOut = 0;
for (let k = 0; k < 400; k++) recOut = recCaller(4, i32);
log("recurse " + recOut);
"##;

const IMMUTABLE_PROGRAM: &str = r##"
function readWriteF32(arr, n) {
  let s = 0;
  for (const tag of [1, 2]) {
    for (let i = 0; i < n; i++) {
      arr[i] = arr[i] + tag;
      s += arr[i];
    }
  }
  return s;
}
const ab = new ArrayBuffer(32);
const v = new Float32Array(ab);
for (let i = 0; i < 8; i++) v[i] = i + 1;
for (let k = 0; k < 400; k++) { v.fill(2); readWriteF32(v, 8); }
v.fill(2);
const before = readWriteF32(v, 8);
const imm = ab.transferToImmutable();
const iv = new Float32Array(imm);
let errName = "none";
let immSum = -1;
try {
  immSum = readWriteF32(iv, 4);
} catch (e) {
  errName = e && e.constructor ? e.constructor.name : typeof e;
}
const oldSum = readWriteF32(v, 4);
console.log("imm " + before + " err=" + errName + " immSum=" + immSum + " iv0=" + iv[0] + " oldSum=" + oldSum + " vLen=" + v.length);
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
fn direct_yield_and_ta_cache_answers_as_node() {
    let expected: &[&str] = &[
        "addBag1 -0.0625,-0.1250,-1.3750,0.9375,0.8750,-0.3750,0.7500,-0.5000,0.6250,-0.6250,-0.6875,0.4375,0.3750,-0.8750,1.4375,0.1875",
        "addBag2 0.7500,9.3750,3.3750,-2.6250,-8.6250,0.0000,-1.1250,2.6250,6.3750,0.3750,-5.6250,-6.7500,1.8750,0.7500,9.3750,3.3750",
        "sumInt 3776 4288",
        "detach 96 NaN moved0=4 detLen=0",
        "rab 108|108 -> 0|30|0|4 -> 150|390",
        "gsab 30 -> 54",
        "gcChurn 1.7500,-0.5000",
        "deopt 88,80,76,76,76,76,88",
        "break 4 -1 0",
        "globalRoute 40 100 hits=8",
        "recurse 2148",
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());

    // ES2026 immutable ArrayBuffer: writes through a previously-hot mutable
    // region must not mutate the immutable buffer or read the detached source.
    let imm_got = run_ok(IMMUTABLE_PROGRAM);
    assert_eq!(
        imm_got,
        vec!["imm 64 err=none immSum=40 iv0=5 oldSum=NaN vLen=0"],
        "immutable ArrayBuffer semantics"
    );
}

#[test]
fn direct_yield_and_ta_cache_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("no_direct_yield", "ZIPP_NO_DIRECT_YIELD_ENTRY", "1"),
        ("no_ta_cache", "ZIPP_NO_TA_SNAP_CACHE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("direct_yield_and_ta_cache_answers_as_node")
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
