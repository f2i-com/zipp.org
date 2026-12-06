//! Step 27B (`ZIPP_NO_OPT_STACK_LIT_SROA`): scalarize non-escaping local LIFO
//! stack arrays of homogeneous fixed-shape object literals (`1 <= count <= 4`)
//! into flat stride-`K` dense `HeapObj::Array`s (`[f0, f1, ...]`), with cold
//! in-place bail materialization (`jit_opt_materialize_obj_stack`) and pending
//! push-literal materialization (`jit_opt_materialize_literal`).
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and `ZIPP_NO_OPT_STACK_LIT_SROA=1` (10 modes total).

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// Build a deterministic tree whose DFS stack grows well past initial capacity.
function makeTree(depth, fanout, seed) {
  const node = { id: seed, children: [] };
  if (depth > 0) {
    for (let i = 0; i < fanout; i++) {
      node.children.push(makeTree(depth - 1, fanout, seed * 7 + i + 1));
    }
  }
  return node;
}

// 1. Standard 2-field DFS walk (mirrors hast-fast.js `walk`).
function walkTree(tree, visit) {
  const stack = [{ node: tree, parent: void 0 }];
  while (stack.length > 0) {
    const { node, parent } = stack.pop();
    if (visit(node, parent) === false) continue;
    if (node.children.length > 0) {
      for (let i = node.children.length - 1; i >= 0; i--) {
        stack.push({ node: node.children[i], parent: node });
      }
    }
  }
}

// 2. Empty initial stack + 3-field literals including F64, I32, Bool, Object.
function walkF64(tree) {
  const stack = [];
  stack.push({ n: tree, w: 1.5, flag: true });
  let sum = 0;
  let flips = 0;
  while (stack.length !== 0) {
    const { n, w, flag } = stack.pop();
    sum += n.id * w;
    if (flag) flips++;
    const ch = n.children;
    for (let i = ch.length - 1; i >= 0; i--) {
      stack.push({ n: ch[i], w: w * 0.5 + 0.25, flag: !flag });
    }
  }
  return `${sum.toFixed(4)}/${flips}`;
}

// 3. Multi-element initial literal + 4-field objects + re-entered in outer loop.
function multiInitSum(reps) {
  let tot = 0;
  for (let r = 0; r < reps; r++) {
    const stack = [
      { a: r, b: 1.25, c: "x", d: false },
      { a: r + 2, b: 2.5, c: "y", d: true },
    ];
    while (stack.length > 0) {
      const { a, b, c, d } = stack.pop();
      tot += a + b + c.length + (d ? 10 : 0);
      if (a > r && a < r + 4) {
        stack.push({ a: a + 2, b: b - 0.5, c: "z", d: !d });
      }
    }
  }
  return tot.toFixed(2);
}

// 4. Deep stack (depth > 80) forcing growth + GC pressure while live (GEN_OLD barrier).
function deepWalkWithGc(n) {
  const root = { id: 0, kids: [] };
  let cur = root;
  for (let i = 1; i <= n; i++) {
    const next = { id: i, kids: [] };
    cur.kids.push(next, { id: i * 1000, kids: [] });
    cur = next;
  }
  const stack = [{ cur: root, dep: 0 }];
  let acc = 0;
  let garbage = null;
  while (stack.length > 0) {
    const { cur: nd, dep } = stack.pop();
    acc += nd.id + dep;
    if ((dep & 7) === 0) {
      // Allocate short-lived objects while stack lives to trigger minor GC.
      for (let g = 0; g < 60; g++) garbage = { g, dep, tag: "tmp" + g };
    }
    for (let i = nd.kids.length - 1; i >= 0; i--) {
      stack.push({ cur: nd.kids[i], dep: dep + 1 });
    }
  }
  return `${acc}/${garbage ? garbage.g : -1}`;
}

// 5. Exception inside visit caught by local try/catch inspecting `stack` directly!
function walkCatch(tree, boomId) {
  const stack = [{ node: tree, parent: null }];
  let visited = 0;
  try {
    while (stack.length > 0) {
      const { node, parent } = stack.pop();
      visited++;
      if (node.id === boomId) throw new Error("boom");
      for (let i = node.children.length - 1; i >= 0; i--) {
        stack.push({ node: node.children[i], parent: node });
      }
    }
  } catch (e) {
    const keys = stack.length > 0 ? Object.keys(stack[0]).join(",") : "";
    const topId = stack.length > 0 ? stack[stack.length - 1].node.id : -1;
    const desc = stack.length > 0 ? Object.getOwnPropertyDescriptor(stack[0], "node") : null;
    return `${e.message}:${visited}:${stack.length}:${keys}:${topId}:${desc ? `${desc.writable}/${desc.enumerable}/${desc.configurable}` : "none"}`;
  }
  return `ok:${visited}`;
}

// 6. Mid-traversal Array.prototype.push / pop monkey-patch & indexed setter on getter!
function walkPatch(tree, mode) {
  const stack = [{ node: tree, parent: null }];
  let pushedCustom = 0;
  let poppedCustom = 0;
  let setterHits = 0;
  let count = 0;
  const origPush = Array.prototype.push;
  const origPop = Array.prototype.pop;
  try {
    while (stack.length > 0) {
      const { node, parent } = stack.pop();
      count++;
      if (count === 3 && mode === "push") {
        Array.prototype.push = function (item) {
          pushedCustom += Object.keys(item).length;
          return origPush.call(this, item);
        };
      }
      if (count === 3 && mode === "pop") {
        Array.prototype.pop = function () {
          const it = origPop.call(this);
          if (it && typeof it.node === "object") poppedCustom++;
          return it;
        };
      }
      if (count === 3 && mode === "setter") {
        Object.defineProperty(Array.prototype, 2, {
          set(v) { setterHits += v && v.node ? 1 : 0; },
          get() { return void 0; },
          configurable: true,
        });
      }
      const ch = node.children;
      for (let i = ch.length - 1; i >= 0; i--) {
        stack.push({ node: ch[i], parent: node });
      }
    }
  } finally {
    Array.prototype.push = origPush;
    Array.prototype.pop = origPop;
    delete Array.prototype[2];
  }
  return `${count}/${pushedCustom}/${poppedCustom}/${setterHits}`;
}

// 7. Getter on node.children installing Array.prototype[k] setter AFTER `stack.push` capture.
function walkMidExprSetter(tree) {
  const stack = [{ node: tree, parent: null }];
  let hits = 0;
  let seen = 0;
  try {
    while (stack.length > 0) {
      const { node, parent } = stack.pop();
      seen++;
      const ch = node.children;
      for (let i = ch.length - 1; i >= 0; i--) {
        stack.push({ node: node.children[i], parent: node });
      }
    }
  } finally {
    delete Array.prototype[0];
    delete Array.prototype[1];
    delete Array.prototype[2];
  }
  return `${seen}/${hits}`;
}

// 8. Empty pop fallback & non-eligible control cases (push return value, numeric length, escaping).
function emptyPopAndControls(flag) {
  const stack = [{ a: 1, b: 2 }];
  let out = 0;
  for (let i = 0; i < (flag ? 2 : 1); i++) {
    const item = stack.pop();
    if (!item) { out += 100; break; }
    out += item.a + item.b;
    if (i === 0 && !flag) stack.push({ a: 3, b: 4 });
  }
  const s2 = [{ a: 10, b: 20 }];
  const retLen = s2.push({ a: 30, b: 40 });
  const numLen = s2.length + 5;
  return `${out}/${retLen}/${numLen}/${s2.pop().b}`;
}

const t = makeTree(3, 3, 1);

// Warm up Tier O thoroughly before edge-case tests.
let wSum = 0;
let wSkip = 0;
for (let r = 0; r < 200; r++) {
  walkTree(t, (nd, par) => {
    wSum += nd.id + (par ? par.id : 0);
    if (nd.id === 9) { wSkip++; return false; }
  });
}

let f64Res = "";
for (let r = 0; r < 200; r++) f64Res = walkF64(t);

const mRes = multiInitSum(250);

let deepRes = "";
for (let r = 0; r < 80; r++) deepRes = deepWalkWithGc(45);

let catchOk = "";
for (let r = 0; r < 200; r++) catchOk = walkCatch(t, -1);
const catchHit = walkCatch(t, 8);

for (let r = 0; r < 200; r++) walkPatch(t, "none");
const pPush = walkPatch(t, "push");
const pPop = walkPatch(t, "pop");

// Warm up setter helper, then trigger setter inside getter right after `stack.push` capture.
for (let r = 0; r < 200; r++) walkMidExprSetter(t);
let midSetterFired = 0;
const trapNode = { id: 99 };
let trapCalls = 0;
Object.defineProperty(trapNode, "children", {
  get() {
    trapCalls++;
    if (trapCalls === 2) {
      Object.defineProperty(Array.prototype, 0, {
        set(v) { midSetterFired += v && v.node ? v.node.id : -1; },
        get() { return void 0; },
        configurable: true,
      });
    }
    return [{ id: 77, children: [] }];
  },
  configurable: true,
});
let midRes = "";
try {
  midRes = walkMidExprSetter(trapNode);
} catch (e) {
  midRes = e.name;
}

let ctrlRes = "";
for (let r = 0; r < 200; r++) ctrlRes = emptyPopAndControls(false);
const emptyRes = emptyPopAndControls(true);

log("27B-1:", wSum, wSkip, f64Res, mRes, deepRes);
log("27B-2:", catchOk, catchHit, pPush, pPop, midRes, midSetterFired, ctrlRes, emptyRes);
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step27_answers_as_node() {
    let expected: &[&str] = &[
        "27B-1: 1974200 200 8179.1250/10 99562.50 1038105/59",
        "27B-2: ok:40 boom:2:2:node,parent:9:true/true/true 40/66/0/0 40/0/37/0 TypeError 77 3/2/7/40 103/2/7/40",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step27_all_modes_answer_identically() {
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
        ("no_27b_stack_lit_sroa", "ZIPP_NO_OPT_STACK_LIT_SROA", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step27_answers_as_node")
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
