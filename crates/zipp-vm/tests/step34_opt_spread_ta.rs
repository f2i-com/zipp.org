//! Step 34 (`34A` `ZIPP_NO_OPT_CALL_SPREAD_COLD`, `34B` `ZIPP_NO_OPT_CONST_KEY_NO_TA`,
//! plus `hoist::rebuild_rpo` dead-instruction block-index bounds fix):
//! - 34A: Lower `CallSpread` (`jit_call_spread_ic`), `Pow` (`jit_cold_op_ic` arm 19),
//!   and `DeleteProp` (`jit_cold_op_ic` arm 20) to `Op::CallOut` in Tier O instead of
//!   `Op::BailOnly`.
//! - 34B: Clear dead `ta` stack-record hints on constant-key shaped `GetIndex` /
//!   `SetIndex` ops in `compact_const_key_ta_records` and densely remap remaining
//!   live `ta` indices so prologues omit unused 32-byte `TA_RECORD` stack slots.
//! - Bugfix: Bounds-check `old_to_new.get(inst.block as usize)` in `rebuild_rpo` so
//!   orphaned dead instructions from earlier larger block tables cannot panic under
//!   `ZIPP_OPT_TIER_UP=1`.
//!
//! Expected output matches Node 24.19.0 across 13 execution modes.

const STRICT_PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// ── 34A-1: CallSpread in hot Tier-O function ────────────────────────────────
function sumArgs(...xs) {
  let s = 0;
  for (let i = 0; i < xs.length; i++) s += xs[i] === undefined ? -100 : xs[i];
  return xs.length + ":" + s;
}
function fwdSpread(fn, arr) {
  return fn(...arr);
}
function multiSpread(fn, a, b) {
  return fn(...a) + "|" + fn(...b);
}
let spOk = 0;
for (let i = 0; i < 400; i++) {
  const r0 = fwdSpread(sumArgs, []);
  const r1 = fwdSpread(sumArgs, [i]);
  const r2 = fwdSpread(sumArgs, [1, 2]);
  const r8 = fwdSpread(sumArgs, [1, 2, 3, 4, 5, 6, 7, 8]);
  const r12 = fwdSpread(sumArgs, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
  const holey = new Array(3);
  holey[0] = 5;
  holey[2] = 7;
  const rh = fwdSpread(sumArgs, holey);
  if (
    r0 === "0:0" &&
    r1 === "1:" + i &&
    r2 === "2:3" &&
    r8 === "8:36" &&
    r12 === "12:78" &&
    rh === "3:-88"
  ) {
    spOk++;
  }
}
const iterOk = fwdSpread(sumArgs, new Set([10, 20, 30]));
let throwOk = false;
try {
  fwdSpread(() => { throw new RangeError("boom"); }, [1, 2]);
} catch (e) {
  throwOk = e instanceof RangeError && e.message === "boom";
}
let nonCallOk = false;
try { fwdSpread(123, [1]); } catch (e) { nonCallOk = e instanceof TypeError; }
let nonIterOk = false;
try { fwdSpread(sumArgs, null); } catch (e) { nonIterOk = e instanceof TypeError; }
const selfArr = [];
selfArr[0] = selfArr;
function recSpread(a) { return 1 + recSpread(...a); }
let soOk = false;
try { recSpread(selfArr); } catch (e) { soOk = e instanceof RangeError; }
const accArr = [1, 2];
Object.defineProperty(accArr, 1, { get() { throw new SyntaxError("get1"); } });
let accThrowOk = false;
try {
  fwdSpread(sumArgs, accArr);
} catch (e) {
  accThrowOk = e instanceof SyntaxError && e.message === "get1";
}
let ms = "";
for (let i = 0; i < 200; i++) ms = multiSpread(sumArgs, [1, 2, 3], [4, 5]);
log("34A_SPREAD:", spOk, iterOk, throwOk, nonCallOk, nonIterOk, soOk, accThrowOk, ms);

// ── 34A-2: Pow (**) in hot Tier-O function ──────────────────────────────────
function hotPow(a, b) {
  return a ** b;
}
let powOk = 0;
for (let i = 0; i < 400; i++) {
  const depth = (i & 7) + 1;
  const internal = hotPow(2, depth) - 1;
  if (internal === (1 << depth) - 1) powOk++;
}
const pEdge = [
  Object.is(hotPow(-1, Infinity), NaN),
  Object.is(hotPow(-1, -Infinity), NaN),
  Object.is(hotPow(1, Infinity), NaN),
  Object.is(hotPow(NaN, 0), 1),
  Object.is(hotPow(NaN, -0), 1),
  Object.is(hotPow(0, -1), Infinity),
  Object.is(hotPow(-0, -3), -Infinity),
  Object.is(hotPow(-0, -2), Infinity),
  hotPow(9, 0.5) === 3,
  hotPow(2n, 10n) === 1024n,
  hotPow(0n, 0n) === 1n,
  hotPow(-2n, 3n) === -8n,
].every(Boolean);
const order = [];
const lhs = { valueOf() { order.push("L"); return 3; } };
const rhs = { valueOf() { order.push("R"); return 4; } };
const ordVal = hotPow(lhs, rhs);
let biNegOk = false;
try { hotPow(2n, -1n); } catch (e) { biNegOk = e instanceof RangeError; }
let biMixOk = false;
try { hotPow(2n, 3); } catch (e) { biMixOk = e instanceof TypeError; }
log("34A_POW:", powOk, pEdge, order.join(""), ordVal, biNegOk, biMixOk);

// ── 34A-3: DeleteProp (strict) in hot Tier-O function ───────────────────────
const LONG_KEY = "k_" + "abcdefghij".repeat(8); // 82 bytes (> 64B stack buffer)
function delShort(o) { return delete o.x; }
const delLong = new Function("o", '"use strict"; return delete o.' + LONG_KEY + ";");
let delOk = 0;
for (let i = 0; i < 400; i++) {
  const o = { x: i, y: i + 1 };
  const r1 = delShort(o);
  const r2 = delShort(o);
  o[LONG_KEY] = i * 2;
  const r3 = delLong(o);
  if (r1 === true && r2 === true && r3 === true && !("x" in o) && !(LONG_KEY in o) && o.y === i + 1) {
    delOk++;
  }
}
const proto = { x: 99 };
const child = Object.create(proto);
const delProtoRes = delShort(child);
const protoStill = child.x === 99;
const nc = {};
Object.defineProperty(nc, "x", { value: 7, configurable: false });
let ncThrow = false;
try { delShort(nc); } catch (e) { ncThrow = e instanceof TypeError; }
const ncLong = {};
Object.defineProperty(ncLong, LONG_KEY, { value: 8, configurable: false });
let ncLongThrow = false;
try {
  delLong(ncLong);
} catch (e) {
  ncLongThrow = e instanceof TypeError && e.message.includes(LONG_KEY);
}
let delNull = false, delUndef = false;
try { delShort(null); } catch (e) { delNull = e instanceof TypeError; }
try { delShort(undefined); } catch (e) { delUndef = e instanceof TypeError; }
const pLog = [];
const pxTrue = new Proxy({ x: 1 }, {
  deleteProperty(t, k) { pLog.push("T:" + String(k)); return delete t[k]; },
});
const pxFalse = new Proxy({ x: 1 }, {
  deleteProperty(t, k) { pLog.push("F:" + String(k)); return false; },
});
const pxRes = delShort(pxTrue);
let pxThrow = false;
try { delShort(pxFalse); } catch (e) { pxThrow = e instanceof TypeError; }
const delPrim = delShort(42);
log(
  "34A_DEL_STRICT:",
  delOk, delProtoRes, protoStill, ncThrow, nc.x, ncLongThrow,
  delNull, delUndef, pxRes, pxThrow, pLog.join(","), delPrim
);

// ── 34B: Constant-key TA record compaction + live TA index remapping ────────
const SYM_TAG = Symbol("tag");
const SYM_NEXT = Symbol("next");
const SYM_WEIGHT = Symbol("weight");
function readTag(n) { return n[SYM_TAG]; }
function writeNext(n, v) { n[SYM_NEXT] = v; return n[SYM_NEXT]; }
function mixedSymAndTypedArray(node, f32, i32, u8, idx) {
  const t0 = node[SYM_TAG];
  const fv = f32[idx];
  const w0 = node[SYM_WEIGHT];
  const iv = i32[idx];
  node[SYM_NEXT] = iv;
  f32[idx] = fv + w0;
  const bv = u8[idx];
  i32[idx] = iv + bv;
  return t0 + iv + bv + Math.round(f32[idx]);
}
function walkTail(node, acc) {
  if (node === null) return acc;
  return walkTail(node[SYM_NEXT], acc + node[SYM_TAG]);
}
const f32 = new Float32Array([1.5, 2.5, 3.5, 4.5]);
const i32 = new Int32Array([10, 20, 30, 40]);
const u8 = new Uint8Array([1, 2, 3, 4]);
const nodes = [];
for (let i = 0; i < 8; i++) {
  nodes.push({ [SYM_TAG]: i + 1, [SYM_WEIGHT]: 0.5, [SYM_NEXT]: null });
}
let tagSum = 0, mixSum = 0;
for (let i = 0; i < 500; i++) {
  const n = nodes[i & 7];
  tagSum += readTag(n);
  writeNext(n, i);
  mixSum += mixedSymAndTypedArray(n, f32, i32, u8, i & 3);
}
let head = null;
for (let i = 1; i <= 25; i++) head = { [SYM_TAG]: i, [SYM_NEXT]: head };
let tailOk = 0;
for (let i = 0; i < 400; i++) {
  if (walkTail(head, 0) === 325) tailOk++;
}
const altProto = { [SYM_TAG]: 777 };
const altNode = Object.create(altProto);
const polyMiss = readTag(altNode) + ":" + readTag({ extra: 1, [SYM_TAG]: 888 });
const arrLike = [5, 6, 7, 8];
const i16 = new Int16Array([2, 4, 6, 8]);
const u16 = new Uint16Array([1, 1, 1, 1]);
const swapRes = mixedSymAndTypedArray(
  { [SYM_TAG]: 3, [SYM_WEIGHT]: 2, [SYM_NEXT]: 0 },
  arrLike, i16, u16, 2
);
log(
  "34B_TA:",
  tagSum, mixSum, Array.from(f32).join(","), Array.from(i32).join(","),
  tailOk, polyMiss, swapRes, arrLike[2], i16[2]
);

// ── rebuild_rpo dead-block bounds check ─────────────────────────────────────
function deadBranches(x, y) {
  let a = x;
  if (false) {
    a += 100;
    if (y > 0) a += 200; else a += 300;
  }
  for (let i = 0; i < 4; i++) {
    if (i === 10) { a += 999; break; }
    if (x < 0) { if (y < 0) a -= 1; else a += 1; } else { a += i; }
  }
  return a;
}
let rpoSum = 0;
for (let i = -50; i < 350; i++) rpoSum += deadBranches(i, i & 1 ? -1 : 1);
log("34_RPO:", rpoSum);
"##;

const SLOPPY_PROGRAM: &str = r##"
function delSloppy(o) { return delete o.x; }
const nc = {};
Object.defineProperty(nc, "x", { value: 42, configurable: false });
const pxFalse = new Proxy({ x: 1 }, { deleteProperty() { return false; } });
let sOk = 0;
for (let i = 0; i < 400; i++) {
  const o = { x: i };
  if (delSloppy(o) === true && delSloppy(nc) === false && delSloppy(pxFalse) === false && nc.x === 42) {
    sOk++;
  }
}
console.log("34A_DEL_SLOPPY:", sOk, nc.x);
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step34_answers_as_node() {
    let expected_strict: &[&str] = &[
        "34A_SPREAD: 400 3:60 true true true true true 3:6|2:9",
        "34A_POW: 400 true LR 81 true true",
        "34A_DEL_STRICT: 400 true true true 7 true true true true true T:x,F:x true",
        "34B_TA: 2242 110866 64,65,66,67 135,270,405,540 400 777:888 19 9 7",
        "34_RPO: 61900",
    ];
    let expected_sloppy: &[&str] = &["34A_DEL_SLOPPY: 400 42"];
    assert_eq!(run_ok(STRICT_PROGRAM), expected_strict);
    assert_eq!(run_ok(SLOPPY_PROGRAM), expected_sloppy);
}

#[test]
fn step34_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    let modes: &[(&str, &[(&str, &str)])] = &[
        ("eager", &[("ZIPP_JIT_THRESHOLD", "1")]),
        ("opt_tier_up1", &[("ZIPP_OPT_TIER_UP", "1")]),
        ("nojit", &[("ZIPP_NOJIT", "1")]),
        ("no_opt", &[("ZIPP_NO_OPT", "1")]),
        ("no_d3", &[("ZIPP_NO_OPT_D3", "1")]),
        ("deopt1", &[("ZIPP_OPT_DEOPT_EVERY", "1")]),
        ("deopt3", &[("ZIPP_OPT_DEOPT_EVERY", "3")]),
        (
            "nursery_shape_verify",
            &[("ZIPP_NURSERY_VERIFY", "1"), ("ZIPP_SHAPE_VERIFY", "1")],
        ),
        ("gc_stress", &[("ZIPP_GC_STRESS", "1")]),
        ("no_34a", &[("ZIPP_NO_OPT_CALL_SPREAD_COLD", "1")]),
        ("no_34b", &[("ZIPP_NO_OPT_CONST_KEY_NO_TA", "1")]),
        (
            "all_off",
            &[
                ("ZIPP_NO_OPT_CALL_SPREAD_COLD", "1"),
                ("ZIPP_NO_OPT_CONST_KEY_NO_TA", "1"),
            ],
        ),
    ];
    for &(name, envs) in modes {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("step34_answers_as_node").arg("--nocapture");
        for &(k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("spawn mode child");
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
