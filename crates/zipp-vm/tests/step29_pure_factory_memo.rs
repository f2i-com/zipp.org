//! Step 29A (`ZIPP_NO_OPT_PURE_FACTORY_MEMO`): content-keyed 16-entry memoization
//! for non-escaping, call-only 1-arg calls to statically verified pure closure
//! factories over dense primitive/`Str` arrays (rooted on minor GC, cleared on
//! major GC), plus Step 29B fast early-out in `hoist::scalarize_stack_lits`.
//!
//! Expected outputs are Node 24.19.0's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and `ZIPP_NO_OPT_PURE_FACTORY_MEMO=1` (10 modes total).

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// 1. Classic pure recursive closure-combinator factory (mirrors hast-util-is-element).
function element(el) {
  return Boolean(
    el && typeof el === "object" && "type" in el && el.type === "element" &&
    "tagName" in el && typeof el.tagName === "string"
  );
}
function looksLikeAnElement(v) {
  return v !== null && typeof v === "object" && "type" in v && "tagName" in v;
}
function castFactory(tf) {
  return function check(value, index, parent) {
    return Boolean(
      looksLikeAnElement(value) &&
      tf.call(this, value, typeof index === "number" ? index : undefined, parent || undefined)
    );
  };
}
function tagNameFactory(c) {
  return castFactory(function tagName(el) {
    return el.tagName === c;
  });
}
function anyFactory(tests) {
  const checks = [];
  let i = -1;
  while (++i < tests.length) {
    checks[i] = convertElement(tests[i]);
  }
  return castFactory(function any(...parameters) {
    let i = -1;
    while (++i < checks.length) {
      if (checks[i].apply(this, parameters)) return true;
    }
    return false;
  });
}
const convertElement = function (test) {
  if (test === null || test === undefined) return element;
  if (typeof test === "string") return tagNameFactory(test);
  if (typeof test === "object") return anyFactory(test);
  if (typeof test === "function") return castFactory(test);
  throw new Error("Expected test");
};

// Call-only non-escaping wrapper (`check` identity never leaves `isElement`).
function isElement(el, test, index, parent, ctx) {
  const check = convertElement(test);
  return looksLikeAnElement(el) ? check.call(ctx, el, index, parent) : false;
}

// Escaping caller: MUST return fresh distinct closures every time!
function makeDistinct(test) {
  return convertElement(test);
}

const blocks = ["address", "article", "div", "p", "section", "ul", "li", "h1"];
const skippables = ["pre", "code", "script", "style"];
const nodes = [
  { type: "element", tagName: "div" },
  { type: "element", tagName: "span" },
  { type: "element", tagName: "code" },
  { type: "text", value: "hi" },
  null,
];

let bHits = 0, sHits = 0, litHits = 0, strHits = 0, fnHits = 0, nullHits = 0;
for (let r = 0; r < 600; r++) {
  const n = nodes[r % nodes.length];
  if (isElement(n, blocks)) bHits++;
  if (isElement(n, skippables)) sHits++;
  // Fresh inline array literal hitting content-keyed memo.
  if (isElement(n, ["span", "em"])) litHits++;
  if (isElement(n, "div")) strHits++;
  if (isElement(n, (x) => x.tagName === "code")) fnHits++;
  if (isElement(n, null)) nullHits++;
}
// Escaping identity must still be distinct!
let sameCount = 0;
for (let r = 0; r < 100; r++) {
  if (makeDistinct(blocks) === makeDistinct(blocks)) sameCount++;
}
log("29A-hot:", bHits, sHits, litHits, strHits, fnHits, nullHits, sameCount);

// 2. Array element mutation invalidates content match immediately.
blocks[2] = "span";
const afterMutElem = [
  isElement(nodes[0], blocks),
  isElement(nodes[1], blocks),
].join(",");
blocks.push("code");
const afterPush = isElement(nodes[2], blocks);
blocks.length = 2;
const afterTrunc = isElement(nodes[1], blocks);

// 3. Sparse array (hole) & custom array element accessor / own prop bypass cache.
const sparse = ["div", , "span"];
const sparseHit = [isElement(nodes[0], sparse), isElement(nodes[1], sparse)].join(",");
const withGetter = ["div"];
let getterCalls = 0;
Object.defineProperty(withGetter, 1, {
  enumerable: true,
  configurable: true,
  get() { getterCalls++; return "span"; },
});
const g1 = isElement(nodes[1], withGetter);
const g2 = isElement(nodes[1], withGetter);

// 4. Invalid element inside array throws every single time (throws never cached).
let throwCount = 0;
const badArr = ["div", 123];
for (let i = 0; i < 5; i++) {
  try { isElement(nodes[0], badArr); } catch (e) { throwCount++; }
}

// 5. Reassignable helper global invalidation.
let suffix = "A";
function dynLeaf(s) {
  return function pred(el) { return el.tagName === s; };
}
let helperFn = dynLeaf;
function dynFactory(arr) {
  const fns = [];
  let i = -1;
  while (++i < arr.length) fns[i] = helperFn(arr[i]);
  return function run(el) {
    let i = -1;
    while (++i < fns.length) if (fns[i](el)) return true;
    return false;
  };
}
function checkDyn(el, arr) {
  const f = dynFactory(arr);
  return f(el);
}
const tags = ["div", "p"];
let dBefore = 0;
for (let i = 0; i < 400; i++) if (checkDyn(nodes[0], tags)) dBefore++;
helperFn = function (s) {
  return function pred(el) { return el.tagName === "span" && s === "div" && suffix === "A"; };
};
const dAfter = [checkDyn(nodes[0], tags), checkDyn(nodes[1], tags)].join(",");

// 6. Array with function element + custom `this` context.
let seenCtx = 0;
const mixed = ["article", function (el) { if (this && this.ok) seenCtx++; return el.tagName === "span"; }];
const m1 = isElement(nodes[1], mixed, 0, { type: "root", children: [] }, { ok: true });
const m2 = isElement(nodes[1], mixed, 0, { type: "root", children: [] }, { ok: false });

// 7. Heavy allocation forcing minor + major GC, followed by reuse of memoized factory.
const gcTags = ["div", "section", "header", "footer"];
for (let i = 0; i < 300; i++) isElement(nodes[0], gcTags);
for (let g = 0; g < 8; g++) {
  const junk = [];
  for (let k = 0; k < 4000; k++) junk.push({ k, s: "s" + k });
}
let afterGc = 0;
for (let i = 0; i < 200; i++) if (isElement(nodes[i % nodes.length], gcTags)) afterGc++;

// 8. Custom prototype on argument array bypasses cache.
const protoArr = ["x"];
Object.setPrototypeOf(protoArr, Object.create(Array.prototype, {
  1: { value: "div" },
}));
protoArr.length = 2;
const protoHit = isElement(nodes[0], protoArr);

// 9. Mutating Function.prototype.call observes closure identity and MUST bypass cache!
const origCall = Function.prototype.call;
const seenFns = new Set();
Function.prototype.call = function (thisArg, ...args) {
  seenFns.add(this);
  return origCall.apply(this, [thisArg, ...args]);
};
const idTags = ["div", "span"];
isElement(nodes[0], idTags);
isElement(nodes[0], idTags);
isElement(nodes[0], idTags);
Function.prototype.call = origCall;
const distinctUnderPatchedCall = seenFns.size >= 3;

log("29A-mut:", afterMutElem, afterPush, afterTrunc, sparseHit, g1, g2, getterCalls, throwCount);
log("29A-dyn:", dBefore, dAfter, m1, m2, seenCtx, afterGc, protoHit, distinctUnderPatchedCall);
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step29_answers_as_node() {
    let expected: &[&str] = &[
        "29A-hot: 120 120 120 120 120 360 0",
        "29A-mut: false,true true false true,true true true 2 5",
        "29A-dyn: 400 false,true true true 1 40 true true",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step29_all_modes_answer_identically() {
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
        ("no_29a_pure_factory_memo", "ZIPP_NO_OPT_PURE_FACTORY_MEMO", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step29_answers_as_node")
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
