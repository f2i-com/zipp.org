//! Step 33 (`33A` `ZIPP_NO_SIDE_TABLE_PLANNED_ARR`, `33B` `ZIPP_NO_DEFINE_FN_NAME_FAST`,
//! `33C` `ZIPP_NO_ARR_POOL_DEMAND_BORROW`, `33E` `ZIPP_NO_FLAT_KEY_SYM_BORROW`,
//! `33F` `ZIPP_NO_OPT_D3_COMPACT_FRAME`):
//! - 33A: Share slab-backed planned 1-key side-table maps (`alloc_single_side_table_map`)
//!   for brand-new non-element `arr_props` entries in `jit_set_index` (`Set`/`Map`
//!   subclasses) and `set_prop` (Array/TypedArray/exotic own props).
//! - 33B: Direct fast path for `Object.defineProperty(fn, "name" | "length", desc)` on
//!   fresh `Func`/`Closure` callables (1-key `{ value }`, 2-key `{ value, configurable }`,
//!   and plain data descriptors), fix `target == 2` intrinsic-value skip, and fix
//!   `version == 0` cache hits in `obj_proto_desc_clean`.
//! - 33C: Out-of-line `take_arr_buf_miss` tracking unmet demand in `arr_pool_pops[cls]`
//!   and borrowing from `cls + 1` before calling the allocator.
//! - 33E: Borrow `HeapObj::Symbol { prop_key, .. }` in `Vm::flat_key_str`.
//! - 33F: Size Tier-O D3 `d3_vol_area` tightly (`0`/`8`/`16`/`32`/`48`) and drop
//!   `d3_out_area` when kept blocks only issue register D3 calls without stack staging.
//!
//! Expected output matches Node 24.19.0 across 15 execution modes.

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// ── 33A: Planned slab-backed single-key arr_props side tables ───────────────
const OWNER = Symbol("owner");
const EXTRA = Symbol("extra");
const S2 = Symbol("s2");
const S3 = Symbol("s3");
const S4 = Symbol("s4");
const S5 = Symbol("s5");
class TokenSet extends Set {
  constructor(el) { super(); this[OWNER] = el; }
}
class TagMap extends Map {
  constructor(tag) { super(); this[OWNER] = tag; }
}
let setOk = 0, mapOk = 0;
const keepSets = [];
for (let i = 0; i < 600; i++) {
  const s = new TokenSet({ id: i });
  s.add("c" + (i & 7));
  if (s[OWNER].id === i && s.has("c" + (i & 7))) setOk++;
  if (i % 100 === 0) {
    // Spill ValStore::Slab (cap 4) -> Vec
    s[EXTRA] = i + 1; s[S2] = i + 2; s[S3] = i + 3; s[S4] = i + 4; s[S5] = i + 5;
    s[OWNER] = { id: i * 10 };
    keepSets.push(s);
  }
  const m = new TagMap("t" + i);
  m.set("k", i);
  if (m[OWNER] === "t" + i && m.get("k") === i) mapOk++;
}
const spillOk = keepSets.every((s, j) => {
  const i = j * 100;
  return s[OWNER].id === i * 10 && s[EXTRA] === i + 1 && s[S5] === i + 5 &&
    Object.getOwnPropertySymbols(s).length === 6;
});
const dOwner = Object.getOwnPropertyDescriptor(keepSets[0], OWNER);
const delSet = new TokenSet("gone");
const delRes = delete delSet[OWNER];
const delGone = !(OWNER in delSet);
const noExt = new Set();
Object.preventExtensions(noExt);
let noExtThrew = false;
try { noExt[OWNER] = 1; } catch (e) { noExtThrew = e instanceof TypeError; }
// Inherited getter-only symbol on subclass prototype must reject write in strict mode
const RO_SYM = Symbol("ro");
class RoSet extends Set {}
Object.defineProperty(RoSet.prototype, RO_SYM, { get() { return 42; }, configurable: true });
const ros = new RoSet();
let roThrew = false;
try { ros[RO_SYM] = 99; } catch (e) { roThrew = e instanceof TypeError; }
// Array, TypedArray, RegExp (incl. exec result materialization), Date, WeakMap named own props
const arrNamed = [10, 20];
arrNamed.customTag = "arrX";
arrNamed["00"] = "nonCanon";
arrNamed["4294967295"] = "maxU32";
const taNamed = new Uint8Array(4);
taNamed.customTag = "taX";
const reNamed = /abc/;
reNamed.customTag = "reX";
const execRes = /(a)(b)/.exec("zzabzz");
execRes.customBeforeMat = "keepMe";
const execMat = execRes.index + ":" + execRes.input + ":" + execRes.customBeforeMat;
const dtNamed = new Date(0);
dtNamed.customTag = "dtX";
const wmNamed = new WeakMap();
wmNamed.customTag = "wmX";
log("33A:", setOk, mapOk, spillOk,
  dOwner.writable, dOwner.enumerable, dOwner.configurable,
  delRes, delGone, noExtThrew, roThrew, ros[RO_SYM],
  arrNamed.customTag, arrNamed["00"], arrNamed["4294967295"], arrNamed.length,
  taNamed.customTag, reNamed.customTag, execMat, dtNamed.customTag, wmNamed.customTag);

// ── 33B: Fresh Func/Closure Object.defineProperty(fn, "name"|"length", desc) ─
const def = Object.defineProperty;
const descStr = (o, k) => {
  const d = Object.getOwnPropertyDescriptor(o, k);
  return d ? `${d.value}:${d.writable}:${d.enumerable}:${d.configurable}` : "none";
};
// Hot StaticFn::ObjectDefineProperty loop with 1-key { value } (esbuild pattern) & 2-key
let fn1Ok = 0, fn2Ok = 0;
const oldFns = [];
for (let i = 0; i < 400; i++) {
  const f1 = function orig(a, b) { return a + b + i; };
  Object.defineProperty(f1, "name", { value: "ren_" + i });
  if (f1.name === "ren_" + i) fn1Ok++;
  const f2 = (x) => x + i;
  Object.defineProperty(f2, "name", { value: "arr_" + i, configurable: false });
  if (f2.name === "arr_" + i) fn2Ok++;
  if (i === 0 || i === 399) oldFns.push(f1, f2);
}
const f1Desc = descStr(oldFns[0], "name");
const f2Desc = descStr(oldFns[1], "name");
// Length redefine (1-key and full attrs)
function fLen(a, b, c) {}
Object.defineProperty(fLen, "length", { value: 7 });
const fLenD1 = descStr(fLen, "length");
const fLen2 = () => {};
Object.defineProperty(fLen2, "length", { value: 3, writable: true, enumerable: true, configurable: true });
const fLenD2 = descStr(fLen2, "length");
// After delete fn.name: 1-key { value } MUST produce configurable:false; 2-key configurable:true -> true
function fDel1() {}
delete fDel1.name;
Object.defineProperty(fDel1, "name", { value: "rev1" });
function fDel2() {}
delete fDel2.name;
Object.defineProperty(fDel2, "name", { value: "rev2", configurable: true });
// Non-extensible / sealed / frozen callable
function fNoExtLive() {}
Object.preventExtensions(fNoExtLive);
Object.defineProperty(fNoExtLive, "name", { value: "okLive" });
function fNoExtDel() {}
delete fNoExtDel.name;
Object.preventExtensions(fNoExtDel);
let fNoExtDelThrew = false;
try { Object.defineProperty(fNoExtDel, "name", { value: "bad" }); } catch (e) { fNoExtDelThrew = e instanceof TypeError; }
function fSealed() {}
Object.seal(fSealed);
let fSealedThrew = false;
try { Object.defineProperty(fSealed, "name", { value: "bad" }); } catch (e) { fSealedThrew = e instanceof TypeError; }
// Same-value redefine on frozen callable succeeds
function fFrozen() {}
Object.freeze(fFrozen);
Object.defineProperty(fFrozen, "name", { value: "fFrozen" });
// Getter on descriptor, invalid mixed descriptor, accessor redefine
let getterRan = 0;
function fGetDesc() {}
Object.defineProperty(fGetDesc, "name", { get value() { getterRan++; return "fromGetter"; } });
function fMixed() {}
let mixedThrew = false;
try { Object.defineProperty(fMixed, "name", { value: "x", get() {} }); } catch (e) { mixedThrew = e instanceof TypeError; }
function fAcc() {}
Object.defineProperty(fAcc, "name", { get() { return "dynName"; }, configurable: true });
// Mutating Object.prototype.configurable MUST invalidate version==0 obj_proto_desc_clean cache!
function fProtoMut() {}
Object.prototype.configurable = false;
try {
  Object.defineProperty(fProtoMut, "name", { value: "protoCfgFalse" });
} finally {
  delete Object.prototype.configurable;
}
function fProtoRestored() {}
Object.defineProperty(fProtoRestored, "name", { value: "protoCfgTrue" });
// Old-gen closure receiving young string via DEFINE_PROP write barrier
const oldClosure = (() => { const cap = 7; return function() { return cap; }; })();
for (let i = 0; i < 300; i++) { const tmp = { a: i, b: "x" + i }; }
Object.defineProperty(oldClosure, "name", { value: "young_" + (100 + 23) });
for (let i = 0; i < 300; i++) { const tmp = { a: i, b: "y" + i }; }
// Monkey-patched Object.defineProperty check
let patchCalls = 0;
const callDef = (fn, nm) => Object.defineProperty(fn, "name", { value: nm });
for (let i = 0; i < 50; i++) callDef(() => {}, "w" + i);
Object.defineProperty = function(o, k, d) { patchCalls++; return def(o, k, d); };
const fp = () => {};
callDef(fp, "patched");
Object.defineProperty = def;
log("33B:", fn1Ok, fn2Ok, f1Desc, f2Desc, fLenD1, fLenD2,
  descStr(fDel1, "name"), descStr(fDel2, "name"),
  descStr(fNoExtLive, "name"), fNoExtDelThrew, fSealedThrew, fFrozen.name,
  fGetDesc.name, getterRan, mixedThrew, fAcc.name,
  descStr(fProtoMut, "name"), descStr(fProtoRestored, "name"),
  oldClosure.name, patchCalls, fp.name);

// ── 33C: arr_pool demand tracking & cross-bucket borrowing ──────────────────
const collectRest = (...xs) => xs;
let poolSum = 0;
for (let round = 0; round < 20; round++) {
  // Produce dead larger buffers (cap 8, 16, 32, 64, 128) then request smaller ones
  for (let n of [9, 17, 33, 65, 130, 1, 2, 4, 5, 8, 12, 20, 40, 80]) {
    const a = [];
    for (let j = 0; j < n; j++) a.push(j + round);
    const b = a.slice(0);
    if (b.length === n && b[0] === round && b[n - 1] === n - 1 + round) poolSum++;
  }
  const r1 = collectRest(1, 2, 3);
  const r2 = collectRest(1, 2, 3, 4, 5, 6);
  const r3 = "a,b,c,d,e,f,g,h,i".split(",");
  if (r1.length === 3 && r2.length === 6 && r3.length === 9 && r3[8] === "i") poolSum++;
}
log("33C:", poolSum);

// ── 33E: flat_key_str Symbol borrow in has_property ─────────────────────────
const symA = Symbol("a");
const symB = Symbol("b");
const symGlobal = Symbol.for("step33.shared");
const baseObj = { [symA]: 1, "@@iterator": "strKey" };
const childObj = Object.create(baseObj);
childObj[symGlobal] = 2;
class SymCls {
  constructor() { this[symA] = 10; }
}
SymCls.prototype[symB] = 20;
const sc = new SymCls();
const symArr = [1, 2, 3];
symArr[symA] = 99;
let symInOk = 0;
for (let i = 0; i < 300; i++) {
  if ((symA in baseObj) && !(symB in baseObj) &&
      (symA in childObj) && (symGlobal in childObj) && !(symB in childObj) &&
      (symA in sc) && (symB in sc) && !(symGlobal in sc) &&
      (Symbol.iterator in symArr) && (symA in symArr) && !(symB in symArr) &&
      ("@@iterator" in baseObj) && !(Symbol.iterator in baseObj) &&
      Reflect.has(childObj, symA) && !Reflect.has(childObj, symB)) {
    symInOk++;
  }
}
delete baseObj[symA];
log("33E:", symInOk, symA in baseObj, symA in childObj, "@@iterator" in baseObj);

// ── 33F: Compact Tier-O D3 stack frames (vol_area & out_area) ───────────────
const makeLeaf = (target) => (el) => el.tag === target;
const makeOr = (a, b) => (el) => a(el) || b(el);
let tree = makeLeaf("t0");
for (let i = 1; i <= 90; i++) {
  tree = makeOr(makeLeaf("t" + i), tree);
}
let d3TreeOk = 0;
for (let i = 0; i < 200; i++) {
  const hit0 = tree({ tag: "t0" });
  const hit50 = tree({ tag: "t50" });
  const hit90 = tree({ tag: "t90" });
  const miss = tree({ tag: "nope" });
  if (hit0 && hit50 && hit90 && !miss) d3TreeOk++;
}
// D3 with live r8/r9, f64 xmm4/xmm5, and (a0, a1) register swaps across pure calls
const addF = (x, y) => x * 1.5 + y * 0.25;
const callerF = (a, b, c) => {
  const p = a + 0.5;
  const q = b + 0.75;
  const r = addF(p, q);
  return r + p + q + c;
};
const swapTarget = (x, y) => (y ? x + 10 : x - 10);
const swapCaller = (flag, n) => swapTarget(n | 0, !!flag) + (n | 0);
const swapTagged = (a, b) => a + ":" + b;
const swapTaggedCaller = (x, y) => swapTagged(y, x);
let fSum = 0, swOk = 0;
for (let i = 0; i < 300; i++) {
  fSum += callerF(i, i + 1, 2.5);
  if (swapCaller(i & 1, i) === (i & 1 ? i + 10 + i : i - 10 + i) &&
      swapTaggedCaller("L", "R") === "R:L") swOk++;
}
// Unbounded recursion still raises RangeError
const inf = (n) => 1 + inf(n + 1);
let stackOverflowOk = false;
try { inf(0); } catch (e) { stackOverflowOk = e instanceof RangeError; }
log("33F:", d3TreeOk, Math.round(fSum * 100), swOk, stackOverflowOk);
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step33_answers_as_node() {
    let expected: &[&str] = &[
        "33A: 600 600 true true true true true true true true 42 arrX nonCanon maxU32 2 taX reX 2:zzabzz:keepMe dtX wmX",
        "33B: 400 400 ren_0:false:false:true arr_0:false:false:false 7:false:false:true 3:true:true:true rev1:false:false:false rev2:false:false:true okLive:false:false:true true true fFrozen fromGetter 1 true dynName protoCfgFalse:false:false:false protoCfgTrue:false:false:true young_123 1 patched",
        "33C: 300",
        "33E: 300 false false true",
        "33F: 200 16996875 300 true",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step33_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    let modes: &[(&str, &[(&str, &str)])] = &[
        ("eager", &[("ZIPP_JIT_THRESHOLD", "1")]),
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
        ("no_33a", &[("ZIPP_NO_SIDE_TABLE_PLANNED_ARR", "1")]),
        ("no_33b", &[("ZIPP_NO_DEFINE_FN_NAME_FAST", "1")]),
        ("no_33c", &[("ZIPP_NO_ARR_POOL_DEMAND_BORROW", "1")]),
        ("no_33e", &[("ZIPP_NO_FLAT_KEY_SYM_BORROW", "1")]),
        ("no_33f", &[("ZIPP_NO_OPT_D3_COMPACT_FRAME", "1")]),
        (
            "all_off",
            &[
                ("ZIPP_NO_SIDE_TABLE_PLANNED_ARR", "1"),
                ("ZIPP_NO_DEFINE_FN_NAME_FAST", "1"),
                ("ZIPP_NO_ARR_POOL_DEMAND_BORROW", "1"),
                ("ZIPP_NO_FLAT_KEY_SYM_BORROW", "1"),
                ("ZIPP_NO_OPT_D3_COMPACT_FRAME", "1"),
            ],
        ),
    ];
    for &(name, envs) in modes {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("step33_answers_as_node").arg("--nocapture");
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
