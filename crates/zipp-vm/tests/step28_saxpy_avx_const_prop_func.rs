//! Step 28A (`ZIPP_NO_SAXPY_AVX`) & Step 28C (`ZIPP_NO_OPT_CONST_PROP_FUNC`):
//! - 28A: 4/8-wide AVX typed-array SAXPY (`vbroadcastsd` single 8B->8B load,
//!   eliminating the legacy 2x8B-store -> 16B-load STLF stall) plus single-16B
//!   SSE2 splat fallback, preserving exact IEEE-754 `f64` intermediate math.
//! - 28C: `GuardConstObj` devirtualization of homogeneous watched function
//!   tables / adapters (`fn_slots >= 3`, `4 <= slen <= 256`) across `CallMethod`,
//!   `GetProp -> CallWithThis` (with exact post-call `live_before` deadness),
//!   1-hop `GetProp` hints (`options.adapter`, `this.treeAdapter`), sticky
//!   entry/parameter hints, and nested inline sites.
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, `ZIPP_NO_SAXPY_AVX=1`, and `ZIPP_NO_OPT_CONST_PROP_FUNC=1`
//! (11 modes total).

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// === 28A: AVX 4/8-wide typed-array SAXPY (exact IEEE-754 f64 intermediate) ===
function saxpyF32(out, src, row, width, scale) {
  let keepA = scale * 3.25;
  let keepB = width + 0.5;
  for (let k = 0; k < width; k++) out[k] += src[row + k] * scale;
  return keepA + keepB;
}

function saxpyF32Off(out, ob, src, sb, width, scale) {
  for (let k = 0; k < width; k++) out[ob + k] += src[sb + k] * scale;
}

function saxpyF64(out, src, row, width, scale) {
  for (let k = 0; k < width; k++) out[k] += src[row + k] * scale;
}

function f32BitsSum(ta) {
  const u = new Uint32Array(ta.buffer, ta.byteOffset, ta.length);
  let h = 2166136261 >>> 0;
  for (let i = 0; i < u.length; i++) {
    h = Math.imul(h ^ u[i], 16777619) >>> 0;
  }
  return h;
}

function f64BitsSum(ta) {
  const u = new Uint32Array(ta.buffer, ta.byteOffset, ta.length * 2);
  let h = 2166136261 >>> 0;
  for (let i = 0; i < u.length; i++) {
    h = Math.imul(h ^ u[i], 16777619) >>> 0;
  }
  return h;
}

// Cover empty, <4 tail, exact 4, rem4+tail, loop8, loop8+rem4+tail.
const widths = [0, 1, 2, 3, 4, 5, 7, 8, 9, 11, 12, 13, 15, 16, 17, 23, 24, 29, 32, 33, 64];
const src32 = new Float32Array(128);
for (let i = 0; i < src32.length; i++) src32[i] = ((i * 37) % 101 - 50) * 0.125;
let f32Hash = 0;
let liveCheck = 0;
for (let rep = 0; rep < 30; rep++) {
  for (const w of widths) {
    const out = new Float32Array(w + 2);
    out.fill(1.25);
    liveCheck += saxpyF32(out, src32, 5, w, -0.375);
    f32Hash = Math.imul((f32Hash ^ f32BitsSum(out)) >>> 0, 16777619) >>> 0;
  }
}
// Exact f32->f64->mul->add->f32 rounding check + special values (-0, NaN, Inf).
const rOut = new Float32Array([16777216, -0, 0, 1.5, Infinity, -Infinity, 1, 2, 16777216, -0, 0, 1e-38, 3]);
const rSrc = new Float32Array([0.75, -0, -0, NaN, 1, 1, Infinity, -Infinity, 1.5, 0, -1, 1e-38, 0.25]);
for (let rep = 0; rep < 200; rep++) {
  const o = new Float32Array(rOut);
  saxpyF32(o, rSrc, 0, o.length, rep === 199 ? 1.0 : 0.0);
  if (rep === 199) {
    log("28A-spec:", o[0], Object.is(o[1], -0), Object.is(o[2], 0), Number.isNaN(o[3]), o[4], o[5], o[8], f32BitsSum(o));
  }
}
// Overlapping same-buffer views (forward, backward, exact alias).
const shared = new Float32Array(24);
for (let i = 0; i < shared.length; i++) shared[i] = i + 1;
for (let rep = 0; rep < 200; rep++) {
  const s = new Float32Array(shared);
  saxpyF32Off(s, 2, s, 0, 12, 0.5);
  saxpyF32Off(s, 0, s, 2, 12, 0.25);
  saxpyF32Off(s, 4, s, 4, 10, 1.0);
  if (rep === 199) log("28A-ovl:", f32BitsSum(s), s[2].toFixed(4), s[6].toFixed(4), s[13].toFixed(4));
}
// Float64Array widths.
const src64 = new Float64Array(64);
for (let i = 0; i < src64.length; i++) src64[i] = (i - 20) * 0.3;
let f64Hash = 0;
for (let rep = 0; rep < 40; rep++) {
  for (const w of [0, 1, 3, 4, 5, 7, 8, 9, 12, 13, 32]) {
    const out = new Float64Array(w + 1);
    out.fill(2.5);
    saxpyF64(out, src64, 3, w, 1.75);
    f64Hash = Math.imul((f64Hash ^ f64BitsSum(out)) >>> 0, 16777619) >>> 0;
  }
}
// Signed zero preservation when scale = -0.0.
const zOut = new Float32Array([-0, -0, -0, -0, -0, -0, -0, -0, -0]);
const zSrc = new Float32Array([0, 0, 0, 0, 0, 0, 0, 0, 0]);
for (let rep = 0; rep < 150; rep++) {
  const o = new Float32Array(zOut);
  saxpyF32(o, zSrc, 0, 9, -0.0);
  if (rep === 149) log("28A-neg0:", Object.is(o[0], -0), Object.is(o[4], -0), Object.is(o[8], -0));
}
log("28A-hash:", f32Hash, f64Hash, liveCheck.toFixed(2));

// === 28C: GuardConstObj devirtualization for function tables / adapters ===
let closureBias = 10;
const makeAdapter = (tagPrefix) => {
  const closedTag = (el) => tagPrefix + el.name;
  const selfRef = function namedFn() { return namedFn; };
  const adapter = {
    kind: "dom-adapter",
    version: 1,
    isTag(el) { return el.type === 1; },
    getName(el) { return el.name.toLowerCase(); },
    getAttr(el, k) { return el.attrs[k] ?? null; },
    nested(el) { return adapter.isTag(el) ? adapter.getName(el) : ""; },
    closedTag,
    selfRef,
    isArr: Array.isArray,
    lateUpval(el, cb) {
      cb();
      return tagPrefix + el.name + ":" + closureBias;
    },
  };
  return adapter;
};

const globalAdapter = makeAdapter("G:");

function makeDirectMatcher(adapter, wanted) {
  return function tagMatch(el) {
    return adapter.isTag(el) && adapter.getName(el) === wanted;
  };
}

function makeOptionsMatcher(options, wanted) {
  return function optMatch(el) {
    return options.adapter.isTag(el) && options.adapter.getName(el) === wanted;
  };
}

function makeAttrMatcher(adapter, key, wanted) {
  return function attrMatch(el) {
    // 2-arg call exercising GetProp -> CallWithThis (cdst != dst).
    const v = adapter.getAttr(el, key);
    return v !== null && v.length >= wanted.length && v === wanted;
  };
}

function makeLiveCalleeUser(adapter) {
  return function liveUse(el, key) {
    const fn = adapter.getAttr;
    const v = fn.call(adapter, el, key);
    return (v ?? "none") + "#" + fn.length;
  };
}

class TreeUser {
  constructor(treeAdapter) {
    this.treeAdapter = treeAdapter;
  }
  run(nodes) {
    let hits = 0;
    for (let i = 0; i < nodes.length; i++) {
      const n = nodes[i];
      if (this.treeAdapter.isTag(n)) {
        if (this.treeAdapter.getName(n) === "div") hits++;
      }
    }
    return hits;
  }
}

function paramBranched(el, flag, adapter) {
  if (!adapter.isTag(el)) return "no";
  if (flag) return adapter.getName(el);
  return adapter.closedTag(el);
}

function useGlobal(el) {
  return globalAdapter.nested(el);
}

const ad = makeAdapter("P:");
const adAlt = makeAdapter("A:");
adAlt.getName = (el) => "alt-" + el.name;
const mDirect = makeDirectMatcher(ad, "div");
const mOpt = makeOptionsMatcher({ adapter: ad }, "span");
const mAttr = makeAttrMatcher(ad, "role", "main");
const mLive = makeLiveCalleeUser(ad);
const tu = new TreeUser(ad);
const nodes = [
  { type: 1, name: "DIV", attrs: { role: "main" } },
  { type: 1, name: "SPAN", attrs: { role: "note" } },
  { type: 3, name: "#text", attrs: {} },
  { type: 1, name: "div", attrs: {} },
];

let c1 = 0, c2 = 0, c3 = 0, c4 = 0, c5 = 0;
let liveLast = "", brLast = "", gLast = "";
for (let i = 0; i < 400; i++) {
  const n = nodes[i & 3];
  if (mDirect(n)) c1++;
  if (mOpt(n)) c2++;
  if (mAttr(n)) c3++;
  c4 += tu.run(nodes);
  liveLast = mLive(n, "role");
  brLast = paramBranched(nodes[0], (i & 1) === 0, ad);
  gLast = useGlobal(nodes[0]);
  if (ad.isArr(nodes)) c5++;
}
log("28C-hot:", c1, c2, c3, c4, c5, liveLast, brLast, gLast);

// Swap receiver identity (`adAlt` has different oidx).
const brAlt = paramBranched(nodes[0], true, adAlt);
const tuAlt = new TreeUser(adAlt).run(nodes);

// Mid-run mutation invalidation: overwrite, nested overwrite, accessor, delete.
ad.getName = (el) => "span";
const afterMut = [mDirect(nodes[0]), mOpt(nodes[0]), tu.run(nodes), paramBranched(nodes[0], true, ad)].join(",");

globalAdapter.getName = (el) => "MUT-" + el.name;
const afterGlobalNested = useGlobal(nodes[0]);

Object.defineProperty(ad, "getAttr", {
  configurable: true,
  get() { return (_el, _k) => "main"; },
});
const afterAccessor = mAttr(nodes[3]);

delete ad.getName;
let afterDelete = "ok";
try { mDirect(nodes[0]); } catch (e) { afterDelete = e.name; }

// Closure lateUpval mutation + heavy allocation (forcing GC mid-call).
const adGc = makeAdapter("GC:");
function callLate(el, cb) { return adGc.lateUpval(el, cb); }
for (let i = 0; i < 300; i++) callLate(nodes[0], () => {});
const lateRes = callLate(nodes[0], () => {
  adGc.lateUpval = () => "replaced";
  closureBias = 99;
  const trash = [];
  for (let k = 0; k < 2000; k++) trash.push({ k, s: "x" + k });
  return trash.length;
});
const lateNext = callLate(nodes[0], () => {});

// Named function expression (LoadCallee) stays intact after slot removal + GC.
const origSelf = adGc.selfRef;
function callSelf() { return adGc.selfRef(); }
for (let i = 0; i < 300; i++) callSelf();
const selfOk = callSelf() === origSelf;
adGc.selfRef = () => null;
const selfAfter = callSelf() === null;

log("28C-mut:", brAlt, tuAlt, afterMut, afterGlobalNested, afterAccessor, afterDelete, lateRes, lateNext, selfOk, selfAfter);
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step28_answers_as_node() {
    let expected: &[&str] = &[
        "28A-spec: 16777216 true true true Infinity -Infinity 16777218 3358848528",
        "28A-ovl: 3639807141 5.1875 27.8438 48.0625",
        "28A-neg0: true true true",
        "28A-hash: 2643800250 1329741216 9387.19",
        "28C-hot: 200 100 100 800 400 none#2 P:DIV div",
        "28C-mut: alt-DIV 0 false,true,0,span MUT-DIV true TypeError GC:DIV:99 replaced true true",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step28_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("no_d3", "ZIPP_NO_OPT_D3", "1"),
        ("deopt1", "ZIPP_OPT_DEOPT_EVERY", "1"),
        ("deopt3", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("nursery_verify", "ZIPP_NURSERY_VERIFY", "1"),
        ("gc_stress", "ZIPP_GC_STRESS", "1"),
        ("no_28a_saxpy_avx", "ZIPP_NO_SAXPY_AVX", "1"),
        ("no_28c_const_prop_func", "ZIPP_NO_OPT_CONST_PROP_FUNC", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step28_answers_as_node")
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
