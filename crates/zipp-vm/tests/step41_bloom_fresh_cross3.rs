//! Step 41 (`41A` `ZIPP_NO_PROTO_BLOOM_GUARD`, `41B` `ZIPP_NO_SLOT_TABLE_FRESH_STORE`,
//! `41C` `ZIPP_NO_CROSS3_DYN_FAST_FILL`):
//!
//! - `41A`: Coarse L1D `ProtoTable::bloom` pre-check before touching `proto_of.vals`
//!   in `<stub:mega_prop>`, `<stub:keyed_get>`, `keyed_memo_get`,
//!   `set_fn_prop_plain_fast_fid`, and `get_fn_prop_plain_fast` (plus
//!   `arr_props.has_bloom`). Exercises clean bloom buckets (`bit == 0`), same-16-slot
//!   false-positive siblings (`bit == 1` mixing `setPrototypeOf`, `Object.create(null)`,
//!   ES5 constructor instances, and default-proto plain objects), function custom-proto
//!   latch (`fn_custom_proto = 1` via derived class), late `Object.prototype` mutation,
//!   and `ZIPP_NO_GC_TRACE_SIDE_BLOOM=1` fallback.
//! - `41B`: Store-only `SlotTable::set_pos_fresh` in `insert_fresh` and fused
//!   `Heap::mark_side_props_and_step`. Exercises >1024 closures crossing page
//!   boundaries, stale absent-read invalidation, delete + re-insert, plus `arr_props`
//!   and `regexp_result_props`.
//! - `41C`: `<stub:cross3_dyn>` direct D3 `ecx` forwarding, Tier-O zero-mask shift
//!   bypass, and out-of-line sparse/SIMD `CROSS_DYN_WIDE_ZERO` window filling on
//!   shared `<stub:cross3_dyn>`, `<stub:super_ctor>`, and `<stub:new_class>`. Exercises
//!   megamorphic 0..4-arg calls across D3 leaves, Tier-O exact/omitted/extra/rest
//!   callees, wide (>64 and >130 local reg) functions with GC allocation inside, and
//!   wide derived class constructors.
//!
//! Expected output matches Node 24.19.0 across 15 execution modes.

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

class ProtoBase { static baseTag = "B"; }
class ProtoSub extends ProtoBase { static subTag = "S"; }

// 1. 41A: PROTO_BLOOM_GUARD
function Es5Ctor(v) { this.v = v; }
Es5Ctor.prototype.es5 = 99;
const customProto = { inherited: 77, shared: "yes" };

function readMega(o) { return o.inherited; }
function readEs5(o) { return o.es5; }
function readKey(o, k) { return o[k]; }
function readFnMissing(f) { return f.missing; }

const seeds = [{ a: 1 }, { b: 2 }, { c: 3 }, { d: 4 }, { e: 5 }, { f: 6 }];
let cleanMiss = 0;
for (let i = 0; i < 320; i++) {
  const s = seeds[i % seeds.length];
  if (readMega(s) === undefined) cleanMiss++;
  if (readEs5(s) === undefined) cleanMiss++;
  if (readKey(s, "inherited") === undefined) cleanMiss++;
}

const plainRun = [];
for (let i = 0; i < 48; i++) plainRun.push({ x: i });
let runMiss = 0;
for (let i = 0; i < plainRun.length; i++) {
  if (readMega(plainRun[i]) === undefined && readKey(plainRun[i], "es5") === undefined) runMiss++;
}

const bucket = [];
for (let i = 0; i < 32; i++) {
  if (i % 16 === 2) bucket.push(Object.create(null));
  else if (i % 16 === 3) bucket.push(new Es5Ctor(i));
  else bucket.push({ a: i, b: i + 1 });
}
Object.setPrototypeOf(bucket[0], customProto);
Object.setPrototypeOf(bucket[16], customProto);
let inhSum = 0, es5Sum = 0, nullOk = 0, defMiss = 0;
for (let r = 0; r < 6; r++) {
  for (let i = 0; i < 32; i++) {
    const o = bucket[i];
    const m = readMega(o);
    const km = readKey(o, "inherited");
    const e = readEs5(o);
    const ke = readKey(o, "es5");
    if (m !== km || e !== ke) throw new Error("mismatch at " + i);
    if (i % 16 === 0) inhSum += m;
    else if (i % 16 === 2) { if (m === undefined && readKey(o, "toString") === undefined) nullOk++; }
    else if (i % 16 === 3) es5Sum += e;
    else if (m === undefined && e === undefined) defMiss++;
  }
}

const customFnProto = Object.create(Function.prototype);
customFnProto.missing = "fnProtoHit";
let fnMiss = 0;
const fns = [];
for (let i = 0; i < 32; i++) fns.push(function () { return i; });
for (let r = 0; r < 12; r++) {
  for (let i = 0; i < 32; i++) {
    if (readFnMissing(fns[i]) === undefined) fnMiss++;
  }
}
Object.setPrototypeOf(fns[5], customFnProto);
fns[6].missing = "fnOwnHit";
const fnAfter5 = readFnMissing(fns[5]);
const fnAfter6 = readFnMissing(fns[6]);
const fnAfter7 = readFnMissing(fns[7]);

Object.prototype.inherited = "lateObj";
const latePlain = readMega(plainRun[0]);
const lateNull = readKey(bucket[2], "inherited");
const lateCustom = readMega(bucket[0]);
delete Object.prototype.inherited;
const afterDel = readMega(plainRun[0]);

const arrA = [1, 2], arrB = [3, 4];
arrA.extra = 55;
log("41A:", ProtoSub.baseTag + ProtoSub.subTag, cleanMiss, runMiss, inhSum, es5Sum, nullOk, defMiss,
    fnMiss, fnAfter5, fnAfter6, fnAfter7, latePlain, lateNull, lateCustom, afterDel, arrA.extra, arrB.extra);

// 2. 41B: SLOT_TABLE_FRESH_STORE
function readTag(x) { return x.tag; }
let tagBeforeMiss = 0, tagAfterSum = 0;
let lastFn = null;
for (let i = 0; i < 1250; i++) {
  const f = () => i;
  if (readTag(f) === undefined) tagBeforeMiss++;
  f.tag = i + 1;
  tagAfterSum += readTag(f);
  if (i === 1249) lastFn = f;
}
delete lastFn.tag;
const afterDelTag = readTag(lastFn);
lastFn.tag = 9001;
const reAddTag = readTag(lastFn);

let arrTagSum = 0, rxTagSum = 0;
const re = /(\d+)/;
for (let i = 0; i < 40; i++) {
  const a = [i];
  const bMiss = readTag(a) === undefined;
  a.tag = bMiss ? i : -999;
  arrTagSum += readTag(a);
  const m = re.exec("v" + i);
  const mMiss = readTag(m) === undefined;
  m.tag = mMiss ? Number(m[1]) : -999;
  rxTagSum += readTag(m);
}
log("41B:", tagBeforeMiss, tagAfterSum, afterDelTag, reAddTag, arrTagSum, rxTagSum);

// 3. 41C: CROSS3_DYN_FAST_FILL
function d3_0() { return 11; }
function d3_1(a) { return (a === undefined ? 100 : a) + 1; }
function d3_2(a, b) { return (a | 0) + (b === undefined ? 200 : b); }
function d3_3(a, b, c) { return (a | 0) + (b | 0) + (c === undefined ? 300 : c); }
function to_exact(a, b) {
  const tmp = { v: (a | 0) + (b === undefined ? 500 : b) };
  return tmp.v;
}
function to_rest(a, ...r) { return (a | 0) + r.length * 10 + (r[0] || 0); }

function makeWideSrc(nRegs) {
  const lines = ["let acc = (a === undefined ? 7 : a) + (b === undefined ? 13 : b);"];
  for (let i = 0; i < nRegs; i++) lines.push(`let v${i};`);
  lines.push("if (flag) {");
  for (let i = 0; i < nRegs; i += 7) lines.push(`  v${i} = ${i + 1};`);
  lines.push("  const tmp = { k: acc }; acc += tmp.k & 3;");
  lines.push("}");
  lines.push("let ucnt = 0;");
  for (let i = 0; i < nRegs; i++) lines.push(`if (v${i} === undefined) ucnt++; else acc += v${i};`);
  lines.push("return acc + ucnt * 1000;");
  return lines.join("\n");
}
const wide75 = new Function("flag", "a", "b", makeWideSrc(75));
const wide140 = new Function("flag", "a", "b", makeWideSrc(140));

for (let i = 0; i < 280; i++) {
  d3_0(); d3_1(i); d3_2(i, 2); d3_3(i, 2, 3);
  to_exact(i, 4); to_rest(i, 5, 6);
  if (i < 40) { wide75(i & 1, i, 2); wide140(i & 1, i, 3); }
}

const callees = [d3_0, d3_1, d3_2, d3_3, to_exact, to_rest, wide75, wide140];
function polyCall0(f) { return f(); }
function polyCall1(f, x) { return f(x); }
function polyCall2(f, x, y) { return f(x, y); }
function polyCall3(f, x, y, z) { return f(x, y, z); }
function polyCall4(f, x, y, z, w) { return f(x, y, z, w); }

let pSum = 0;
for (let i = 0; i < 400; i++) {
  const f = callees[(i + (i >> 3)) % callees.length];
  const m = i % 5;
  if (m === 0) pSum += polyCall0(f);
  else if (m === 1) pSum += polyCall1(f, i & 1);
  else if (m === 2) pSum += polyCall2(f, i & 1, 2);
  else if (m === 3) pSum += polyCall3(f, i & 1, 2, 3);
  else pSum += polyCall4(f, i & 1, 2, 3, 4);
}
for (let i = 0; i < 280; i++) {
  const f = callees[i % callees.length];
  pSum += polyCall1(f, i & 1) + polyCall2(f, i & 1, 2) + polyCall3(f, i & 1, 2, 3);
}
const wCheck = [
  polyCall1(wide75, 0),
  polyCall1(wide75, 1),
  polyCall3(wide75, 1, 2, 3),
  polyCall1(wide140, 0),
  polyCall1(wide140, 1),
  polyCall2(wide140, 0, 5),
];

const makeWideCtorBody = (nRegs, isSub) => {
  const lines = [];
  if (isSub) lines.push("super(flag, a);");
  lines.push("let acc = (a === undefined ? 5 : a) + (b === undefined ? 9 : b);");
  for (let i = 0; i < nRegs; i++) lines.push(`let c${i};`);
  lines.push("if (flag) {");
  for (let i = 0; i < nRegs; i += 11) lines.push(`  c${i} = ${i + 2};`);
  lines.push("}");
  lines.push("let u = 0;");
  for (let i = 0; i < nRegs; i++) lines.push(`if (c${i} === undefined) u++; else acc += c${i};`);
  lines.push(isSub ? "this.sub = acc + u * 100;" : "this.base = acc + u * 100;");
  return lines.join("\n");
};
const [CBase, CSub, CNarrow] = new Function(`
  class CBase { constructor(flag, a, b) { ${makeWideCtorBody(72, false)} } }
  class CSub extends CBase { constructor(flag, a, b) { ${makeWideCtorBody(72, true)} } }
  class CNarrow { constructor(flag, a, b) { this.base = (flag ? 1 : 0) + (a || 0) + (b || 0); this.sub = 0; } }
  return [CBase, CSub, CNarrow];
`)();
const ctors = [CBase, CSub, CNarrow];
function makeInst(C, f, a, b) { return b === -1 ? new C(f, a) : new C(f, a, b); }
let cSum = 0;
for (let i = 0; i < 300; i++) {
  const C = ctors[i % ctors.length];
  const inst = makeInst(C, i & 1, i % 5, (i & 3) === 0 ? -1 : 3);
  cSum += inst.base + (inst.sub || 0);
}
log("41C:", pSum, wCheck.join(","), cSum);
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step41_answers_as_node() {
    let expected: &[&str] = &[
        "41A: BS 960 48 924 1188 12 156 384 fnProtoHit fnOwnHit undefined lateObj undefined 77 undefined 55 undefined",
        "41B: 1250 781875 undefined 9001 780 780",
        "41C: 30849430 75020,64416,64402,140020,121370,140018 2094625",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn step41_all_modes_answer_identically() {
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
        ("no_side_bloom", &[("ZIPP_NO_GC_TRACE_SIDE_BLOOM", "1")]),
        ("no_41a", &[("ZIPP_NO_PROTO_BLOOM_GUARD", "1")]),
        ("no_41b", &[("ZIPP_NO_SLOT_TABLE_FRESH_STORE", "1")]),
        ("no_41c", &[("ZIPP_NO_CROSS3_DYN_FAST_FILL", "1")]),
        (
            "all_off",
            &[
                ("ZIPP_NO_PROTO_BLOOM_GUARD", "1"),
                ("ZIPP_NO_SLOT_TABLE_FRESH_STORE", "1"),
                ("ZIPP_NO_CROSS3_DYN_FAST_FILL", "1"),
            ],
        ),
    ];
    for &(name, envs) in modes {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("step41_answers_as_node").arg("--nocapture");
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
