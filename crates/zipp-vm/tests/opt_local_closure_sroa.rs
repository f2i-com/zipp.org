//! Tier O static local-closure call discovery, local-closure upvalue lowering,
//! non-escaping `MakeCell`/`MakeClosure`/`MakeFunc` scalar replacement with cold
//! bail materialization (`ZIPP_NO_OPT_LOCAL_CLOSURE_SROA`), and inlined `UshrI`.
//!
//! Expected outputs are Node 24's exact lines, verified across default, eager
//! JIT, no-JIT, no-Tier-O, deopt-every-3, GC-stress, and the off-switch.

const PROGRAM: &str = r##"
function log(s) { console.log(s); }
function attempt(f) { try { return JSON.stringify(f()); } catch (e) { return "throws " + (e && e.constructor ? e.constructor.name : typeof e); } }

// 1. Exact crcUpdate pattern (ASCII + 2/3/4-byte UTF-8 + surrogate pairs + lone surrogates + rope/non-string bail)
const CRC_TABLE = new Uint32Array(256);
for (let n = 0; n < 256; n++) {
  let c = n;
  for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
  CRC_TABLE[n] = c >>> 0;
}
function crcUpdate(crc, str) {
  let state = crc;
  const push = (byte) => {
    state = (CRC_TABLE[(state ^ byte) & 0xff] ^ (state >>> 8)) | 0;
  };
  for (let i = 0; i < str.length; i++) {
    let cp = str.charCodeAt(i);
    if (cp >= 0xd800 && cp <= 0xdbff && i + 1 < str.length) {
      const next = str.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        cp = 0x10000 + ((cp - 0xd800) << 10) + (next - 0xdc00);
        i++;
      }
    }
    if (cp < 0x80) {
      push(cp);
    } else if (cp < 0x800) {
      push(0xc0 | (cp >> 6));
      push(0x80 | (cp & 0x3f));
    } else if (cp < 0x10000) {
      push(0xe0 | (cp >> 12));
      push(0x80 | ((cp >> 6) & 0x3f));
      push(0x80 | (cp & 0x3f));
    } else {
      push(0xf0 | (cp >> 18));
      push(0x80 | ((cp >> 12) & 0x3f));
      push(0x80 | ((cp >> 6) & 0x3f));
      push(0x80 | (cp & 0x3f));
    }
  }
  return state;
}
// Warm ONLY on pure ASCII so UTF-8 branches have empty Call ICs!
let cAscii = -1;
for (let i = 0; i < 600; i++) cAscii = crcUpdate(cAscii, "hello-world-12345");
// Now hit ALL UTF-8 branches (2-byte, 3-byte, 4-byte emoji, lone surrogate, rope, empty)
const c2 = crcUpdate(-1, "caf\u00e9 \u00ff");
const c3 = crcUpdate(-1, "\u20ac\u4e2d\u6587");
const c4 = crcUpdate(-1, "\u{1F600}\u{1F680}");
const cLone = crcUpdate(-1, "\ud800x\udc00");
const rope = ("abc" + "def") + ("ghi" + "jkl") + ("\u00e9" + "\u{1F600}");
const cRope = crcUpdate(-1, rope);
const cEmpty = crcUpdate(12345, "");
log("crc " + [cAscii >>> 0, c2 >>> 0, c3 >>> 0, c4 >>> 0, cLone >>> 0, cRope >>> 0, cEmpty >>> 0].join(","));

// 2. Two local closures sharing one scalarized cell + mid-loop bail
function dualClosures(arr) {
  let acc = 10;
  const inc = (x) => { acc = (acc + x) | 0; };
  const mul = (x) => { acc = (acc * x) | 0; };
  for (let i = 0; i < arr.length; i++) {
    const v = arr[i];
    if (v > 0) inc(v);
    else mul(2);
  }
  return acc;
}
let dRes = 0;
for (let k = 0; k < 600; k++) dRes = dualClosures([1, 2, -1, 3, 4]);
const dBail = dualClosures([1, 2, { valueOf() { return 5; } }, -1, 3]);
log("dual " + dRes + " " + dBail);

// 3. Escaping closure + local closure sharing same cell (must NOT scalarize cell!)
function escapingShare(n) {
  let x = 1;
  const addLocal = (v) => { x += v; };
  const escaped = () => { x *= 3; return x; };
  for (let i = 0; i < n; i++) {
    addLocal(i);
    if (i === 3) escaped();
  }
  return [x, escaped];
}
let eLast = 0;
for (let k = 0; k < 600; k++) {
  const [val, fn] = escapingShare(6);
  eLast = val + fn();
}
log("escape " + eLast);

// 4. ParentLocalVal capture + arrow lexical `this` + mid-loop bail
const ctxObj = {
  bias: 7,
  run(arr, factor) {
    let total = 0;
    const step = (v) => { total = total + v * factor + this.bias; };
    for (let i = 0; i < arr.length; i++) step(arr[i]);
    return total;
  }
};
let tRes = 0;
for (let k = 0; k < 600; k++) tRes = ctxObj.run([1, 2, 3, 4], 3);
const tBail = ctxObj.run([1, 2, { valueOf() { return 10; } }, 4], 3);
log("arrowThis " + tRes + " " + tBail);

// 5. TDZ cell (must throw ReferenceError) and const cell (must throw TypeError)
function tdzRead() {
  const f = () => x;
  const r = f();
  let x = 1;
  return r + x;
}
function constWrite() {
  const x = 1;
  const f = () => { x = 2; };
  f();
  return x;
}
log("tdzConst " + attempt(tdzRead) + "|" + attempt(constWrite));

// 6. Loop-local let cell: non-escaping vs escaping
function loopLocalNonEscaping(n) {
  let sum = 0;
  for (let i = 0; i < n; i++) {
    let local = i * 2;
    const bump = (d) => { local += d; };
    bump(1);
    bump(2);
    sum += local;
  }
  return sum;
}
function loopLocalEscaping(n) {
  const fns = [];
  for (let i = 0; i < n; i++) {
    let local = i;
    fns.push(() => ++local);
  }
  return fns.map(f => f()).join(",");
}
let ll1 = 0;
for (let k = 0; k < 600; k++) ll1 = loopLocalNonEscaping(10);
log("loopLocal " + ll1 + " " + loopLocalEscaping(5));

// 7. Chained updates with bail between 1st and 2nd update + heap object stored in scalarized cell
function objCellChain(items) {
  let last = { v: 0 };
  const set = (o) => { last = o; };
  for (let i = 0; i < items.length; i++) {
    const it = items[i];
    set({ v: last.v + it.a });
    set({ v: last.v + it.b });
  }
  return last.v;
}
let ocRes = 0;
const goodItems = [{ a: 1, b: 2 }, { a: 3, b: 4 }, { a: 5, b: 6 }];
for (let k = 0; k < 600; k++) ocRes = objCellChain(goodItems);
const bailItems = [{ a: 1, b: 2 }, { x: 9, a: 3, b: 4 }, { a: 5, b: 6 }];
log("objCell " + ocRes + " " + objCellChain(bailItems));

// 8. Local MakeFunc (0 captures) in hot & cold branches
function localFnTest(arr) {
  function sq(n) { return (n * n) | 0; }
  let s = 0;
  for (let i = 0; i < arr.length; i++) {
    const x = arr[i];
    if (x < 100) s += sq(x);
    else s += sq(x - 100) + 1;
  }
  return s;
}
let lfRes = 0;
for (let k = 0; k < 600; k++) lfRes = localFnTest([1, 2, 3, 4]);
log("localFn " + lfRes + " " + localFnTest([2, 105, 3, 110]));

// 9. Rep::I32 GetIndex fusion + D3 ta_records across TypedArray kinds, doubles, OOB, BigInt
function sumI32(arr, n) {
  let acc = 0;
  for (let i = 0; i < n; i++) acc = (acc ^ (arr[i] | 0)) | 0;
  return acc;
}
function d3Caller(arr, n) {
  let s = 0;
  for (let k = 0; k < 4; k++) s = (s + sumI32(arr, n)) | 0;
  return s;
}
const u32 = new Uint32Array([0, 1, 0x7fffffff, 0x80000000, 0xedb88320, 0xffffffff]);
const i32 = new Int32Array([-1, -2147483648, 2147483647, 42, -99, 0]);
const u8 = new Uint8Array([0, 1, 127, 128, 255, 42]);
const u8c = new Uint8ClampedArray([0, 255, 128, 64, 32, 16]);
const i16 = new Int16Array([-32768, -1, 0, 1, 32767, 123]);
const f64 = new Float64Array([3000000000.0, -3000000000.0, 4294967296.0, 3.9, -3.9, -0.0, NaN, Infinity, -Infinity, 1e20]);
const dense = [1, 2, 3000000000.5, -3.7, undefined, "17"];
const bi64 = new BigInt64Array([1n, 2n]);
let r1 = 0;
for (let i = 0; i < 600; i++) r1 = d3Caller(u32, u32.length);
const r2 = d3Caller(i32, i32.length);
const r3 = d3Caller(u8, u8.length);
const r4 = d3Caller(u8c, u8c.length);
const r5 = d3Caller(i16, i16.length);
const r6 = d3Caller(f64, f64.length);
const r7 = d3Caller(dense, dense.length + 2);
const r8 = d3Caller(u32, u32.length + 2);
let biErr = "none";
try { d3Caller(bi64, bi64.length); } catch (e) { biErr = e.constructor.name; }
log("taI32 " + [r1, r2, r3, r4, r5, r6, r7, r8, biErr].join(","));

// 10. Detached ArrayBuffer invalidation for D3/windowed Rep::I32 GetIndex ta_record
const ab = new ArrayBuffer(16);
const det = new Uint32Array(ab);
det[0] = 0xdeadbeef; det[1] = 0xcafebabe;
let rDetBefore = 0;
for (let i = 0; i < 600; i++) rDetBefore = sumI32(det, 2);
ab.transfer();
const rDetAfter = sumI32(det, 2);
log("taDetach " + rDetBefore + " " + rDetAfter);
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
fn opt_local_closure_sroa_answers_as_node() {
    let expected: &[&str] = &[
        "crc 3656090531,709329964,2011706645,718937711,2933039154,347128667,12345",
        "dual 33 39",
        "escape 120",
        "arrowThis 58 79",
        "tdzConst throws ReferenceError|throws TypeError",
        "loopLocal 120 1,2,3,4,5",
        "objCell 21 21",
        "localFn 30 140",
        "taI32 -1226699644,-292,172,60,488,-1941958664,884901820,-1226699644,TypeError",
        "taDetach 340984913 0",
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

#[test]
fn opt_local_closure_sroa_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("no_local_sroa", "ZIPP_NO_OPT_LOCAL_CLOSURE_SROA", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("opt_local_closure_sroa_answers_as_node")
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
