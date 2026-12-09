//! Step 51 optimizations:
//! - 51A: Pure-loop preheader TypedArray record validation/pinning & TA-first
//!   inline loads (`ZIPP_NO_OPT_TA_HOIST`).
//! - 51B: `F64ToI32(UshrF)` -> `Op::Bit(BitwiseOp::Ushr)`, fixed-point
//!   `wrap: false -> true` relaxation on bitwise-only `AddI`/`SubI`/`AddIK`,
//!   and identity `Rep::I32` bitwise folds (`ZIPP_NO_OPT_USHR_I32`).
//! - 51C: `Instr::LoadNewTarget` admission in Tier C and Tier O with frame-free
//!   cross-entry exclusion (`ZIPP_NO_JIT_NEW_TARGET`).
//! - 51D: Generator fast pipeline — 16-entry `gen_next_memo`, in-place
//!   `copy_from_slice` park, `RegisterFile::extend_from_slice` fast path, and
//!   `iter_result_shape` unwrap (`ZIPP_NO_GEN_FAST_PIPELINE`).
//! - 51E: Deeper native GC trace/remset prefetching (`ZIPP_NO_GC_TRACE_PREFETCH2`).
//! - 51F: `DataView` `dataview_proto_clean_ver` + `dv_cache` fast path in
//!   `dataview_interp_{get,set}_slot` (`ZIPP_NO_DV_CLEAN_VER`).
//!
//! Expected lines are Node 24's exact outputs across default, eager JIT, eager
//! Tier O, no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3,
//! nursery-verify, GC-stress, and every individual Step 51 off-switch.

const PROGRAM: &str = r##"
const log = (...a) => console.log(a.map(String).join(" "));

// --- 51A: TA hoist (Uint8/Clamped/Int32/Uint32/Float32/Float64/Int16/Uint16,
//     empty, 0-trip, OOB, plain Array fallback, subarray, sibling Proxy detaching TA) ---
{
  const tbl = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
    tbl[n] = c >>> 0;
  }
  function crc(bytes, t, start, end) {
    let c = 0xffffffff;
    for (let i = start; i < end; i++) c = t[(c ^ bytes[i]) & 0xff] ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
  }
  const u8 = new Uint8Array(64);
  for (let i = 0; i < 64; i++) u8[i] = (i * 53 + 7) & 0xff;
  const sub = u8.subarray(8, 56);
  const clamped = new Uint8ClampedArray(u8);
  const plain = Array.from(u8);
  const plainTbl = Array.from(tbl);
  let acc = 1;
  for (let r = 0; r < 401; r++) {
    acc = (Math.imul(acc, 16777619) ^ crc(u8, tbl, r & 7, 40 + (r & 15))) >>> 0;
    acc = (Math.imul(acc, 16777619) ^ crc(sub, tbl, 0, sub.length - (r & 7))) >>> 0;
    acc = (Math.imul(acc, 16777619) ^ crc(clamped, tbl, 4, 40)) >>> 0;
  }
  const empty = new Uint8Array(0);
  const z0 = crc(empty, tbl, 0, 0);
  const z1 = crc(u8, tbl, 10, 5);
  const zp = crc(plain, plainTbl, 0, 32);
  let oobSum = 0;
  function sumI32(a, n) {
    let s = 0;
    for (let i = 0; i < n; i++) s = (s + (a[i] | 0)) | 0;
    return s;
  }
  const i32 = new Int32Array([10, -20, 0x7fffffff, -0x80000000, 42]);
  for (let r = 0; r < 400; r++) oobSum = (oobSum + sumI32(i32, 5)) | 0;
  const oobRes = sumI32(i32, 7);
  const ab = new ArrayBuffer(16);
  const liveU8 = new Uint8Array(ab);
  liveU8.set([1, 2, 3, 4, 5, 6, 7, 8]);
  let detached = false;
  const evil = new Proxy([10, 20, 30, 40], {
    get(target, prop) {
      if (prop === "1" && !detached) {
        detached = true;
        if (typeof ab.transfer === "function") ab.transfer();
      }
      return target[prop];
    }
  });
  function pairXor(a, b, n) {
    let s = 0;
    for (let i = 0; i < n; i++) s = (s ^ ((a[i] | 0) + (b[i] | 0))) | 0;
    return s;
  }
  const refA = new Uint8Array([1, 2, 3, 4]);
  const refB = new Uint8Array([10, 20, 30, 40]);
  for (let r = 0; r < 400; r++) pairXor(refA, refB, 4);
  const pxRes = pairXor(liveU8, evil, 4);
  function dot(a, b, n) {
    let s = 0.0;
    for (let i = 0; i < n; i++) s += a[i] * b[i];
    return s;
  }
  const f64a = new Float64Array([1.5, -2.25, 3.75, 4.5]);
  const f32b = new Float32Array([2.0, 4.0, -0.5, 1.25]);
  const i16a = new Int16Array([-300, 120, 45, -12]);
  const u16b = new Uint16Array([2, 3, 4, 5]);
  let dsum = 0;
  for (let r = 0; r < 400; r++) dsum += dot(f64a, f32b, 4) + dot(i16a, u16b, 4);
  log("51A", acc, z0, z1, zp, oobSum, oobRes, pxRes, detached, dsum);
}

// --- 51B: F64ToI32(UshrF) -> Bit(Ushr), AddI/SubI wrap relaxation, identity bit folds ---
{
  function rot(x, s) { return ((x << s) | (x >>> (32 - s))) | 0; }
  function mix(a, b, s) {
    const p = ((a + b) + (a - b)) | 0;
    const q = (p ^ 0) & -1;
    const r = ((q << 0) >> 0) | 0;
    const u = ((r >>> s) | 0) ^ ((a >>> 0) | 0);
    const v = ((a + 0x7fffffff) | 0) ^ ((b - 0x7fffffff) | 0);
    return (u + v) | 0;
  }
  function addNoWrap(a, b) { return a + b; }
  const vals = [0, 1, -1, 0x7fffffff, -0x80000000, 0x12345678, -0x55aa3311];
  const shifts = [0, 1, 7, 15, 31, 32, 33, -1];
  let rAcc = 7, mAcc = 13;
  for (let iter = 0; iter < 81; iter++) {
    for (let i = 0; i < vals.length; i++) {
      for (let j = 0; j < shifts.length; j++) {
        rAcc = (Math.imul(rAcc, 31) ^ rot(vals[i] ^ iter, shifts[j])) >>> 0;
        mAcc = (Math.imul(mAcc, 31) ^ mix(vals[i] + iter, vals[(i + 3) % vals.length], shifts[j])) >>> 0;
      }
    }
  }
  let ovf = 0;
  for (let iter = 0; iter < 300; iter++) ovf = addNoWrap(0x7fffffff, iter === 299 ? 10 : 0);
  const subOvf = (() => {
    function s(a, b) { return a - b; }
    let x = 0;
    for (let i = 0; i < 300; i++) x = s(-0x80000000, i === 299 ? 5 : 0);
    return x;
  })();
  log("51B", rAcc, mAcc, ovf, subOvf, rot(-1, 0), rot(-1, 1), rot(-0x80000000, 31));
}

// --- 51C: LoadNewTarget in Tier C & Tier O ---
{
  function helper() { return new.target ? new.target.name : "undef"; }
  function PlainFn(x) {
    this && (this.x = x);
    return new.target ? new.target.name : "plain";
  }
  class Base {
    constructor(v) {
      if (new.target === Base && v < 0) throw new TypeError("abstract");
      this.nt = new.target ? new.target.name : "none";
      this.h = helper();
      this.v = v;
      const arr = () => new.target ? new.target.name : "none";
      this.ant = arr();
    }
  }
  class Derived extends Base {
    constructor(v) {
      super(v * 2);
      this.dnt = new.target.name;
    }
  }
  class GrandChild extends Derived {
    constructor(v) {
      super(v + 1);
      this.gnt = new.target.name;
    }
  }
  class FakeTarget {}
  let sum = 0, ok = 0;
  for (let i = 0; i < 300; i++) {
    const b = new Base(i);
    const d = new Derived(i);
    const g = new GrandChild(i);
    const rc = Reflect.construct(Derived, [i], FakeTarget);
    const p1 = PlainFn(i);
    const p2 = new PlainFn(i);
    if (b.nt === "Base" && b.h === "undef" && b.ant === "Base"
      && d.nt === "Derived" && d.dnt === "Derived" && d.h === "undef" && d.ant === "Derived"
      && g.nt === "GrandChild" && g.dnt === "GrandChild" && g.gnt === "GrandChild"
      && rc.nt === "FakeTarget" && rc.dnt === "FakeTarget"
      && p1 === "plain" && p2.x === i) ok++;
    sum += b.v + d.v + g.v;
  }
  let threw = "";
  try { new Base(-1); } catch (e) { threw = e.name + ":" + e.message; }
  log("51C", ok, sum, threw);
}

// --- 51D: Generator pipeline >16 generator functions + return/finally + yield* + patched next ---
{
  const fns = [];
  for (let k = 0; k < 20; k++) {
    fns.push(function* (src) {
      for (const x of src) yield (x + k) | 0;
    });
  }
  function* seed(n) { for (let i = 0; i < n; i++) yield i; }
  let g = seed(50);
  for (const fn of fns) g = fn(g);
  let gsum = 0;
  for (const v of g) gsum += v;
  let finCount = 0;
  function* withFinally() {
    try { yield 1; yield 2; yield 3; } finally { finCount++; }
  }
  function* delegator() {
    yield* withFinally();
    yield 99;
  }
  let dSum = 0;
  for (const v of delegator()) {
    dSum += v;
    if (v === 2) break;
  }
  function* custom() { yield 10; yield 20; }
  const origNext = Object.getPrototypeOf(custom.prototype).next;
  let calls = 0;
  custom.prototype.next = function (...a) { calls++; return origNext.apply(this, a); };
  let cSum = 0;
  for (const v of custom()) cSum += v;
  delete custom.prototype.next;
  let getterHits = 0;
  const customIter = {
    [Symbol.iterator]() {
      let i = 0;
      return {
        next() {
          if (i++ < 2) {
            return { get value() { getterHits++; return i * 10; }, done: false };
          }
          return { value: undefined, done: true };
        }
      };
    }
  };
  function* wrapCustom() { yield* customIter; }
  let wSum = 0;
  for (const v of wrapCustom()) wSum += v;
  log("51D", gsum, dSum, finCount, cSum, calls, wSum, getterHits);
}

// --- 51F: DataView clean_ver fast path + overwrite + redefine invalidation ---
{
  const ab = new ArrayBuffer(32);
  const dv = new DataView(ab);
  function rw(v, off, le, x) {
    v.setUint32(off, x >>> 0, le);
    return v.getUint32(off, le);
  }
  let s = 0;
  for (let i = 0; i < 300; i++) s = (s ^ rw(dv, (i & 3) * 4, (i & 1) === 0, 0x80000000 + i * 997)) >>> 0;
  const origGet = DataView.prototype.getUint32;
  const origSet = DataView.prototype.setUint32;
  let patchHits = 0;
  DataView.prototype.getUint32 = function (o, l) { patchHits++; return origGet.call(this, o, l) ^ 0xff; };
  const afterGetPatch = rw(dv, 0, true, 0x12345600);
  DataView.prototype.setUint32 = function (o, val, l) { patchHits += 10; return origSet.call(this, o, val ^ 0xf0, l); };
  const afterSetPatch = rw(dv, 0, true, 0x12345600);
  DataView.prototype.getUint32 = origGet;
  DataView.prototype.setUint32 = origSet;
  const dv2 = new DataView(ab);
  dv2.getUint32 = () => 777;
  const shadowed = rw(dv2, 0, true, 42);
  Object.defineProperty(DataView.prototype, "getUint16", { value: () => 555, configurable: true, writable: true });
  const redef = dv.getUint16(0, true);
  log("51F", s, afterGetPatch, afterSetPatch, patchHits, shadowed, redef);
}
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step51_answers_as_node() {
    let expected: &[&str] = &[
        "51A 2745494029 0 0 1662319714 12400 31 43 true -48900",
        "51B 3432729507 1440662219 2147483657 -2147483653 -1 -1 1073741824",
        "51C 300 224850 TypeError:abstract",
        "51D 10725 3 1 30 3 30 2",
        "51F 515952 305420031 305419791 12 777 555",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn step51_all_modes_answer_identically() {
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
        ("no_51a_ta_hoist", "ZIPP_NO_OPT_TA_HOIST", "1"),
        ("no_51b_ushr_i32", "ZIPP_NO_OPT_USHR_I32", "1"),
        ("no_51c_new_target", "ZIPP_NO_JIT_NEW_TARGET", "1"),
        ("no_51d_gen_fast", "ZIPP_NO_GEN_FAST_PIPELINE", "1"),
        ("no_51e_gc_pf2", "ZIPP_NO_GC_TRACE_PREFETCH2", "1"),
        ("no_51f_dv_clean", "ZIPP_NO_DV_CLEAN_VER", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step51_answers_as_node")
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
