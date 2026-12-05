//! Step 16 optimizations:
//! - 16A: Tier O inline shape/class IC + `Term::Branch` fusion for constant-string
//!   `Op::HasProp` (`'k' in obj`, `ZIPP_NO_OPT_HAS_PROP_INLINE`)
//! - 16B: Zero-FFI `<stub:coll_lookup>` fast path on split `CallLane::Plain`
//!   `Map.get`/`Map.has`/`Set.has` in both D3 and windowed Tier O
//!   (`ZIPP_NO_OPT_CAPTURED_COLL_STUB`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and every individual off-switch.

const PROGRAM: &str = r##"
"use strict";

// 16A: Op::HasProp inline shape/class IC + branch fusion
function testHasPropInline() {
  class BaseNode {
    constructor(kind) { this._k = kind; }
    get type() { return this._k; }
  }
  class ElemNode extends BaseNode {
    constructor(tag) { super("tag"); this._t = tag; }
    get tagName() { return this._t; }
  }
  class TextNode extends BaseNode {
    constructor(data) { super("text"); this.data = data; }
  }

  // Inlined predicate (exercises branch-fused HasProp inside inlined callee + D3)
  function isElem(n) {
    return n !== null && typeof n === "object" && "type" in n && "tagName" in n;
  }
  function checkD3(n) {
    return isElem(n) ? 1 : 0;
  }
  // Materialized boolean HasProp (non-fused dst path)
  function hasTagBool(n) {
    const a = "type" in n;
    const b = "tagName" in n;
    return (a ? 2 : 0) + (b ? 1 : 0);
  }
  // Windowed (non-D3) caller via try/catch + HasProp branch fusion
  function checkWindowed(n) {
    try {
      if ("tagName" in n) return 10;
      return 0;
    } catch (e) {
      return -1;
    }
  }

  const elem = new ElemNode("div");
  const text = new TextNode("hello");
  const plainOwn = { type: "tag", tagName: "p" };
  const plainUndef = { type: "tag", tagName: undefined };
  const plainAbsent = { type: "text", data: "x" };
  const plainEmpty = {};
  const nullProto = Object.create(null);
  nullProto.type = "tag";
  const customProto = Object.create({ tagName: "inherited" });
  customProto.type = "tag";
  let getterRan = 0;
  const ownGetter = { type: "tag", get tagName() { getterRan++; return "g"; } };
  const deletedObj = { type: "tag", tagName: "span" };
  delete deletedObj.tagName;

  const pool = [elem, text, plainOwn, plainUndef, plainAbsent, plainEmpty, nullProto, customProto, ownGetter, deletedObj];
  let sumD3 = 0, sumBool = 0, sumWin = 0;
  for (let i = 0; i < 1200; i++) {
    const o = pool[i % pool.length];
    sumD3 += checkD3(o);
    sumBool += hasTagBool(o);
    sumWin += checkWindowed(o);
  }

  // Mutate Object.prototype -> invalidates PlainAbsentDefault
  Object.prototype.tagName = "fromObjProto";
  const afterObjProto = [
    checkD3(plainAbsent),
    hasTagBool(plainEmpty),
    checkWindowed(plainAbsent),
    checkD3(nullProto),
  ].join(":");
  delete Object.prototype.tagName;
  const afterObjProtoDel = [
    checkD3(plainAbsent),
    hasTagBool(plainEmpty),
    checkWindowed(plainAbsent),
  ].join(":");

  // Mutate TextNode.prototype -> invalidates Class absent way
  TextNode.prototype.tagName = "fromTextProto";
  const afterClassProto = checkD3(text) + ":" + hasTagBool(text) + ":" + checkWindowed(text);
  delete TextNode.prototype.tagName;
  const afterClassProtoDel = checkD3(text) + ":" + hasTagBool(text) + ":" + checkWindowed(text);

  // Per-instance setPrototypeOf -> invalidates !proto_of.has(oidx)
  const plainMut = { type: "text", data: "m" };
  const textMut = new TextNode("m");
  const beforeSetProto = checkD3(plainMut) + ":" + checkD3(textMut);
  Object.setPrototypeOf(plainMut, { tagName: "dyn" });
  Object.setPrototypeOf(textMut, { type: "tag", tagName: "dyn" });
  const afterSetProto = checkD3(plainMut) + ":" + checkD3(textMut) + ":" + checkWindowed(plainMut) + ":" + checkWindowed(textMut);

  // Proxy has trap + globalThis / Array.prototype + non-object TypeError
  let proxyCalls = 0;
  const px = new Proxy({}, {
    has(_, k) {
      proxyCalls++;
      return k === "type" || k === "tagName";
    },
  });
  const proxyRes = checkD3(px) + ":" + hasTagBool(px) + ":" + checkWindowed(px) + ":" + proxyCalls;
  const arrProtoRes = checkWindowed(Array.prototype) + ":" + checkWindowed(globalThis);
  const nonObjRes = checkWindowed(42) + ":" + checkWindowed(null) + ":" + checkWindowed("tagName");

  console.log("16a", sumD3, sumBool, sumWin, getterRan, afterObjProto, afterObjProtoDel, afterClassProto, afterClassProtoDel, beforeSetProto, afterSetProto, proxyRes, arrProtoRes, nonObjRes);
}

// 16B: Zero-FFI <stub:coll_lookup> on split CallLane::Plain Map.get / Map.has / Set.has
function testCapturedCollStub() {
  const SKIP = new Set(["script", "style", "blockquote", "figcaption", "caf\u00e9", 7, -0]);
  const WEIGHTS = new Map([
    ["div", 1],
    ["p", 2],
    ["blockquote", 5],
    ["figcaption", 9],
    ["caf\u00e9", 11],
    [7, 13],
    [0, 17],
    [1.5, 19],
    [NaN, 23],
  ]);
  const objKey = { id: 1 };
  const objMiss = { id: 2 };
  SKIP.add(objKey);
  WEIGHTS.set(objKey, 29);

  const wm = new WeakMap([[objKey, 31]]);
  const ws = new WeakSet([objKey]);

  // D3 split calls: property read as argument splits GetProp(has/get) + CallWithThis
  function d3Probe(node) {
    let acc = 0;
    if (SKIP.has(node.tag)) acc += 100;
    if (WEIGHTS.has(node.tag)) acc += 10;
    const w = WEIGHTS.get(node.tag);
    if (w !== undefined) acc += w;
    return acc;
  }

  // Windowed (non-D3) split calls via try/catch + WeakMap/WeakSet split calls
  function winProbe(node) {
    try {
      let acc = 0;
      if (SKIP.has(node.tag)) acc += 100;
      if (WEIGHTS.has(node.tag)) acc += 10;
      const w = WEIGHTS.get(node.tag);
      if (w !== undefined) acc += w;
      if (ws.has(node.obj)) acc += 1000;
      const wv = wm.get(node.obj);
      if (wv !== undefined) acc += wv;
      return acc;
    } catch (e) {
      return -999;
    }
  }

  // Build non-atom dynamic strings (substring/concat) alongside atoms + primitives + objects
  const dynBlock = ("xx" + "blockquote").slice(2);
  const dynDiv = ("zz" + "div").slice(2);
  const dynMiss = ("qq" + "article").slice(2);
  const nodes = [
    { tag: "script", obj: objKey },
    { tag: dynDiv, obj: objMiss },
    { tag: dynBlock, obj: objKey },
    { tag: "figcaption", obj: objMiss },
    { tag: "caf\u00e9", obj: objKey },
    { tag: dynMiss, obj: objMiss },
    { tag: 7, obj: objMiss },
    { tag: -0, obj: objKey },
    { tag: 1.5, obj: objMiss },
    { tag: NaN, obj: objMiss },
    { tag: objKey, obj: objKey },
    { tag: objMiss, obj: objMiss },
  ];

  let sumD3 = 0, sumWin = 0;
  for (let i = 0; i < 1200; i++) {
    const nd = nodes[i % nodes.length];
    sumD3 += d3Probe(nd);
    sumWin += winProbe(nd);
  }

  // Side-effecting argument mutating Set/Map right before split call (version invalidation)
  const mutSet = new Set(["a"]);
  const mutMap = new Map([["a", 42]]);
  function mutProbe(s, m, holder) {
    return (s.has(holder.key) ? 1 : 0) + (m.get(holder.key) ?? 0);
  }
  const plainHolder = { key: "a" };
  let mutSum = 0;
  for (let i = 0; i < 600; i++) {
    mutSum += mutProbe(mutSet, mutMap, plainHolder);
  }
  let flips = 0;
  const sideHolder = {
    get key() {
      flips++;
      if (flips === 1) { mutSet.delete("a"); mutMap.set("a", 77); }
      return "a";
    },
  };
  const afterMut = mutProbe(mutSet, mutMap, sideHolder);

  // Overridden Set.prototype.has and own override -> must call user override
  const customSet = new Set(["x"]);
  customSet.has = function (k) { return k === "override"; };
  const ownOverride = mutProbe(customSet, mutMap, { key: "override" }) + ":" + mutProbe(customSet, mutMap, { key: "x" });

  const origSetHas = Set.prototype.has;
  Set.prototype.has = function () { return true; };
  const protoOverride = d3Probe({ tag: "never_in_set" }) + ":" + winProbe({ tag: "never_in_set", obj: objMiss });
  Set.prototype.has = origSetHas;
  const protoRestored = d3Probe({ tag: "never_in_set" }) + ":" + winProbe({ tag: "never_in_set", obj: objMiss });

  // Non-Set receiver borrowing Set.prototype.has -> must throw TypeError
  const fakeRecv = { has: Set.prototype.has };
  function callFake(r, h) {
    try {
      return r.has(h.key);
    } catch (e) {
      return e instanceof TypeError ? "TypeError" : String(e);
    }
  }
  for (let i = 0; i < 400; i++) callFake(mutSet, plainHolder);
  const fakeErr = callFake(fakeRecv, plainHolder);

  console.log("16b", sumD3, sumWin, mutSum, afterMut, ownOverride, protoOverride, protoRestored, fakeErr);
}

testHasPropInline();
testCapturedCollStub();
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step16_answers_as_node() {
    let expected: &[&str] = &[
        "16a 600 2760 6000 0 1:1:10:0 0:0:0 1:3:10 0:2:0 0:0 1:1:10:10 1:3:10:5 0:0 -1:-1:-1",
        "16b 91700 607200 25800 77 1:0 100:100 0:0 TypeError",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step16_all_modes_answer_identically() {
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
        ("no_16a_has_prop_inline", "ZIPP_NO_OPT_HAS_PROP_INLINE", "1"),
        ("no_16b_captured_coll_stub", "ZIPP_NO_OPT_CAPTURED_COLL_STUB", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step16_answers_as_node")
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
