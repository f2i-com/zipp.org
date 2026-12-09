//! Step 49 optimizations:
//! - 49A: Region-eviction Tier-C rescue (`ZIPP_NO_REGION_EVICT_TIER_RESCUE`),
//!   specialized retryable region deopt-decay rate 8:1
//!   (`ZIPP_NO_REGION_DEOPT_DECAY_RATE`), Tier-O direct `DataView` prototype
//!   intrinsic lane (`ZIPP_NO_OPT_DV_INTR`), and `fuse_get_index_i32`
//!   live-`FrameState` relaxation (`ZIPP_NO_OPT_TA_I32_FS_FUSE`).
//! - 49B: Narrowing `F64` (`I32ToF64`/bitwise-only) and `Tagged` (`Box(I32)`)
//!   loop induction phis to `Rep::I32` (`ZIPP_NO_OPT_NARROW_I32_PHIS`).
//! - 49C: Periodic native major-GC `obj_pool` address-sort throttling after
//!   initial warmup (`ZIPP_NO_OBJ_POOL_SORT_THROTTLE`).
//!
//! Expected lines are Node 24's exact outputs across default, eager JIT, eager
//! Tier O, no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3,
//! nursery-verify, GC-stress, and every individual Step 49 off-switch.

const PROGRAM: &str = r##"
const log = (...a) => console.log(a.map(String).join(" "));

// --- 49A-1: Region eviction Tier-O rescue + deopt decay + TA i32 fs fuse + crc32 ---
{
  const tbl = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
    tbl[n] = c >>> 0;
  }
  function crc32(bytes, start, end) {
    let c = 0xffffffff;
    for (let i = start; i < end; i++) c = tbl[(c ^ bytes[i]) & 0xff] ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
  }
  const buf = new Uint8Array(96);
  for (let i = 0; i < buf.length; i++) buf[i] = (i * 37 + 13) & 0xff;
  let acc = 0;
  for (let r = 0; r < 400; r++) {
    acc = (acc ^ crc32(buf, r & 7, 48 + (r & 31))) >>> 0;
  }
  // Sibling valueOf deopt on Uint32Array high-bit values (>= 2^31)
  function xorWith(arr, i, x) {
    const v = arr[i];
    return (x ^ v) >>> 0;
  }
  let xsum = 0;
  for (let r = 0; r < 300; r++) xsum = (xsum + xorWith(tbl, r & 255, r === 299 ? { valueOf() { return 0x12345678; } } : r)) >>> 0;
  // Cold catch / unmodeled exit must still preserve exact unsigned Uint32Array value (> i32::MAX)
  function maybeThrow(arr, i, boom) {
    const v = arr[i];
    if (boom) throw v;
    return v ^ 1;
  }
  let caught = 0;
  for (let r = 0; r < 300; r++) {
    try { maybeThrow(tbl, 1, r === 299); } catch (e) { caught = e; }
  }
  log("49A1", acc, crc32(buf, 0, 96), crc32(buf, 5, 5), xsum, caught);
}

// --- 49A-2: Tier-O DataView intrinsic lane (LE/BE numeric + BigInt + OOB + coercion + prototype patch) ---
{
  const ab = new ArrayBuffer(64);
  const dv = new DataView(ab);
  function roundtrip(view, off, le, n) {
    view.setInt8(off, -((n & 127) | 1));
    view.setUint8(off + 1, (n * 7) & 0xff);
    view.setInt16(off + 2, -1000 - (n & 511), le);
    view.setUint16(off + 4, 40000 + (n & 1023), le);
    view.setInt32(off + 6, -1000000 - n * 17, le);
    view.setUint32(off + 10, 0x80000000 + n * 13, le);
    view.setFloat32(off + 14, n * 0.25 + 1.5, le);
    view.setFloat64(off + 18, n * 0.125 - 3.25, le);
    view.setBigInt64(off + 26, -BigInt(n) * 1000000007n, le);
    view.setBigUint64(off + 34, 0x100000000n + BigInt(n) * 97n, le);
    return (
      view.getInt8(off) +
      view.getUint8(off + 1) +
      view.getInt16(off + 2, le) +
      view.getUint16(off + 4, le) +
      view.getInt32(off + 6, le) +
      view.getUint32(off + 10, le) +
      Math.fround(view.getFloat32(off + 14, le)) +
      view.getFloat64(off + 18, le) +
      Number(view.getBigInt64(off + 26, le) & 0xffffn) +
      Number(view.getBigUint64(off + 34, le) & 0xffffn)
    );
  }
  let total = 0;
  for (let i = 0; i < 320; i++) total += roundtrip(dv, i & 7, (i & 1) === 0, i);
  // Coercion & OOB RangeError
  let coerced = 0;
  const offObj = { valueOf() { coerced++; return 10; } };
  const cval = dv.getUint32(offObj, true);
  let oobErr = "none";
  try { roundtrip(dv, 40, true, 1); } catch (e) { oobErr = e.name; }
  // Patched prototype must bypass intrinsic
  const orig = DataView.prototype.getUint8;
  function readU8(v, o) { return v.getUint8(o); }
  let before = 0;
  for (let i = 0; i < 300; i++) before += readU8(dv, 1);
  DataView.prototype.getUint8 = function () { return 999; };
  const after = readU8(dv, 1);
  DataView.prototype.getUint8 = orig;
  log("49A2", total, coerced, cval, oobErr, before, after);
}

// --- 49B: F64-I32ToF64 phi narrowing (exact, bitwise-only, -0.0, 1e20, NaN, Infinity, -4294967297.5) ---
{
  function bitLoop(init, n) {
    let c = init;
    for (let i = 0; i < n; i++) c = (c ^ (i * 2654435761)) | 0;
    return (c ^ 0x5a5a5a5a) >>> 0;
  }
  function negZeroPhi(cond) {
    let x = -0.0;
    if (cond) x = (cond | 0) ^ 3;
    return Object.is(x, -0) ? "neg0" : String(x);
  }
  function bigConstPhi(n) {
    let c = 1e20;
    for (let i = 0; i < n; i++) c = (c ^ (i + 7)) | 0;
    return c >>> 0;
  }
  function negBigConstPhi(n) {
    let c = -4294967297.5;
    for (let i = 0; i < n; i++) c = (c ^ (i + 3)) | 0;
    return c >>> 0;
  }
  function infNanPhi(n) {
    let a = Infinity, b = NaN, d = -0.0;
    for (let i = 0; i < n; i++) {
      a = (a ^ i) | 0;
      b = (b ^ (i + 1)) | 0;
      d = (d ^ (i + 2)) | 0;
    }
    return ((a ^ b ^ d) >>> 0);
  }
  function unmaskedConstPhi(n) {
    let c = 0xffffffff;
    for (let i = 0; i < n; i++) c = (c ^ i) | 0;
    return c; // must return 4294967295 when n === 0!
  }
  let s = 0;
  for (let r = 0; r < 300; r++) {
    s = (s ^ bitLoop(0xffffffff, r & 15) ^ bigConstPhi(r & 7) ^ negBigConstPhi(r & 7) ^ infNanPhi(r & 7)) >>> 0;
  }
  let nz = "";
  for (let r = 0; r < 300; r++) nz = negZeroPhi(r === 299 ? 0 : 1);
  let um = 0;
  for (let r = 0; r < 300; r++) um = unmaskedConstPhi(r === 299 ? 0 : 4);
  log("49B1", s, bigConstPhi(0), negBigConstPhi(0), infNanPhi(0), nz, um);
}

// --- 49B-2: Tagged-Box(I32) loop induction phi narrowing (float start, 0-trip, Infinity end, string start) ---
{
  function sumRange(arr, start, end) {
    let s = 0;
    for (let i = start; i < end; i++) s = (s + arr[i]) | 0;
    return s;
  }
  const a = new Int32Array(64);
  for (let i = 0; i < 64; i++) a[i] = i * 3 - 50;
  let tot = 0;
  for (let r = 0; r < 300; r++) tot = (tot + sumRange(a, r & 7, 32 + (r & 15))) | 0;
  const f0 = sumRange(a, 1.5, 0);
  const f1 = sumRange(a, 0, 5.5);
  const s0 = sumRange(a, "2", 6);
  function stopEarly(start, end) {
    let s = 0;
    for (let i = start; i < end; i++) {
      s += i;
      if (i >= 5) break;
    }
    return s;
  }
  let se = 0;
  for (let r = 0; r < 300; r++) se += stopEarly(0, r >= 270 ? Infinity : 10);
  log("49B2", tot, f0, f1, s0, se);
}

// --- 49C: obj_pool sort throttling across >8 major GCs ---
{
  let keep = [];
  let sum = 0;
  for (let round = 0; round < 10; round++) {
    let next = [];
    for (let i = 0; i < 3000; i++) {
      const o = { a: i, b: round, c: (i ^ round) & 255 };
      if ((i & 63) === 0) next.push(o);
      sum = (sum + o.c) | 0;
    }
    keep = next;
  }
  log("49C", sum, keep.length, keep[keep.length - 1].a, keep[keep.length - 1].b);
}
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step49_answers_as_node() {
    let expected: &[&str] = &[
        "49A1 432171827 2352786442 0 275542967 1996959894",
        "49A2 686902441076 1 4286553561 RangeError 59700 999",
        "49B1 779010788 1661992960 4294967295 0 neg0 4294967295",
        "49B2 145568 0 -255 -158 4500",
        "49C 3758888 47 2944 9",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn step49_all_modes_answer_identically() {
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
        ("no_49a_rescue", "ZIPP_NO_REGION_EVICT_TIER_RESCUE", "1"),
        ("no_49a_decay", "ZIPP_NO_REGION_DEOPT_DECAY_RATE", "1"),
        ("no_49a_dv_intr", "ZIPP_NO_OPT_DV_INTR", "1"),
        ("no_49a_ta_i32_fs", "ZIPP_NO_OPT_TA_I32_FS_FUSE", "1"),
        ("no_49b_narrow_phi", "ZIPP_NO_OPT_NARROW_I32_PHIS", "1"),
        ("no_49c_sort_throttle", "ZIPP_NO_OBJ_POOL_SORT_THROTTLE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step49_answers_as_node")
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
