//! Step 14 optimizations:
//! - 14A: Singleton-array phi peeling + `Op::TryArrSearch` for
//!   `(typeof x === 'string' ? [x] : x).includes(v)` / `.indexOf(v)` and
//!   `(Array.isArray(x) ? x : [x]).includes(v)` / `.indexOf(v)`
//!   (`ZIPP_NO_OPT_SINGLETON_ARR_PEEL`)
//! - 14B: Strictly-additive D3 reverse-order non-heap `StoreSlot` /
//!   `SetPropShape` / `StoreSlotOrSlow` undo-on-deopt for acyclic
//!   `CommitTailMut` bodies with no `d3_probe: false` or mid-body JS calls
//!   (`ZIPP_NO_OPT_D3_UNDO_STORE`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and every individual off-switch.

const PROGRAM: &str = r##"
"use strict";

// 14A: Singleton-array phi peeling + Op::TryArrSearch (.includes / .indexOf)
function testSingletonArrPeel() {
  function inScopeIncludes(names, needle) {
    const list = typeof names === "string" ? [names] : names;
    return list.includes(needle);
  }
  function inScopeIndexOf(names, needle) {
    const list = typeof names === "string" ? [names] : names;
    return list.indexOf(needle);
  }
  function arrOrWrapIncludes(x, needle) {
    const list = Array.isArray(x) ? x : [x];
    return list.includes(needle);
  }
  function arrOrWrapIndexOf(x, needle) {
    const list = Array.isArray(x) ? x : [x];
    return list.indexOf(needle);
  }

  let incHits = 0;
  let idxSum = 0;
  let wrapHits = 0;
  let wrapIdx = 0;
  const arr = ["table", "blockquote", "list"];
  for (let i = 0; i < 700; i++) {
    const s = (i & 1) === 0 ? "heading" : "paragraph";
    const n = (i % 3 === 0) ? "heading" : (i % 3 === 1 ? "blockquote" : "missing");
    if (inScopeIncludes(s, n)) incHits++;
    if (inScopeIncludes(arr, n)) incHits++;
    idxSum += inScopeIndexOf(s, n) + inScopeIndexOf(arr, n);

    const w = (i & 1) === 0 ? (i & 7) : [1, 3, 5];
    if (arrOrWrapIncludes(w, i & 7)) wrapHits++;
    wrapIdx += arrOrWrapIndexOf(w, i & 7);
  }

  // Edge values: NaN (SameValueZero vs StrictEq), -0/+0, empty, sparse/holey
  const nanRes = [
    arrOrWrapIncludes(NaN, NaN),
    arrOrWrapIndexOf(NaN, NaN),
    arrOrWrapIncludes([NaN], NaN),
    arrOrWrapIndexOf([NaN], NaN),
    arrOrWrapIncludes(-0, +0),
    arrOrWrapIndexOf(-0, +0),
    arrOrWrapIncludes([+0], -0),
    arrOrWrapIndexOf([+0], -0),
  ].join(",");

  const holey = new Array(2);
  holey[1] = "b";
  const holeyRes = [
    inScopeIncludes([], "a"),
    inScopeIndexOf([], "a"),
    inScopeIncludes(holey, undefined),
    inScopeIndexOf(holey, undefined),
    inScopeIncludes(holey, "b"),
    inScopeIndexOf(holey, "b"),
  ].join(",");

  // Custom object with own includes/indexOf & Proxy receiver
  const customObj = {
    includes(v) { return "C:" + v; },
    indexOf(v) { return v === "ok" ? 77 : -9; },
  };
  const customRes = inScopeIncludes(customObj, "hi") + "|" + inScopeIndexOf(customObj, "ok");

  let proxyGets = 0;
  const prox = new Proxy(["x", "y"], {
    get(target, prop, recv) {
      proxyGets++;
      return Reflect.get(target, prop, recv);
    },
  });
  const proxRes = inScopeIncludes(prox, "y") + ":" + inScopeIndexOf(prox, "y") + ":" + (proxyGets > 0);

  // Patch Array.prototype.includes / indexOf, test invalidation, then restore
  const origInc = Array.prototype.includes;
  const origIdx = Array.prototype.indexOf;
  let patchIncHits = 0;
  let patchIdxHits = 0;
  Array.prototype.includes = function (v) { patchIncHits++; return origInc.call(this, v); };
  Array.prototype.indexOf = function (v) { patchIdxHits++; return origIdx.call(this, v) + 100; };
  const patchedRes =
    inScopeIncludes("heading", "heading") + ":" +
    inScopeIncludes(arr, "list") + ":" +
    inScopeIndexOf("heading", "heading") + ":" +
    inScopeIndexOf(arr, "list") + ":" +
    patchIncHits + ":" + patchIdxHits;
  Array.prototype.includes = origInc;
  Array.prototype.indexOf = origIdx;
  const restoredRes =
    inScopeIncludes("heading", "heading") + ":" +
    inScopeIndexOf("heading", "heading") + ":" +
    inScopeIndexOf(arr, "list");

  console.log("14a", incHits, idxSum, wrapHits, wrapIdx, nanRes, holeyRes, customRes, proxRes, patchedRes, restoredRes);
}

// 14B: D3 Reverse-Order Non-Heap StoreSlot/SetPropShape Undo-on-Deopt
function testD3UndoStore() {
  // 1. Chained d3-mut -> d3-mut (parse5 Preprocessor.advance + Tokenizer._consume pattern)
  class MiniPreproc {
    constructor(html) {
      this.html = html;
      this.pos = -1;
      this.isEol = false;
      this.line = 1;
      this.lineStartPos = 0;
      this.skipNextNewLine = false;
      this.eofCount = 0;
      this.handler = { onParseError: null };
    }
    advance() {
      this.pos++;
      if (this.isEol) {
        this.isEol = false;
        this.line++;
        this.lineStartPos = this.pos;
      }
      if (this.pos >= this.html.length) {
        this.eofCount++;
        return -1;
      }
      const cp = this.html.charCodeAt(this.pos);
      if (cp === 13) {
        this.isEol = true;
        this.skipNextNewLine = true;
        return 10;
      }
      if (cp === 10) {
        this.isEol = true;
        if (this.skipNextNewLine) {
          this.skipNextNewLine = false;
          this.line--;
          return this.advance();
        }
      }
      this.skipNextNewLine = false;
      if (this.handler.onParseError === null) {
        return cp;
      }
      return cp + 1000;
    }
  }

  class MiniTok {
    constructor(html) {
      this.preprocessor = new MiniPreproc(html);
      this.consumedAfterSnapshot = 0;
    }
    _consume() {
      this.consumedAfterSnapshot++;
      return this.preprocessor.advance();
    }
  }

  const chunk = "hello world <div>text</div>\nline2\r\nline3\rline4 abcdefghijklmnop\n";
  let big = "";
  for (let i = 0; i < 25; i++) big += chunk;
  const tok = new MiniTok(big);
  let cpSum = 0;
  let cpCount = 0;
  let cp;
  while ((cp = tok._consume()) !== -1) {
    cpSum += cp;
    cpCount++;
  }
  const chainRes = [
    cpCount,
    cpSum,
    tok.consumedAfterSnapshot,
    tok.preprocessor.pos,
    tok.preprocessor.line,
    tok.preprocessor.lineStartPos,
    tok.preprocessor.skipNextNewLine,
    tok.preprocessor.eofCount,
  ].join(",");

  // 2. Same-slot double write + reverse-order rollback on deopt (must restore ORIGINAL, not intermediate!)
  class DoubleMut {
    constructor() {
      this.x = 10;
      this.y = false;
      this.extra = 0;
    }
    step(n, triggerShapeOrThrow) {
      this.x = this.x + 1;
      this.y = true;
      this.x = this.x + 2;
      if (triggerShapeOrThrow === 1) {
        return (n | 0) + this.x;
      }
      if (triggerShapeOrThrow === 2) {
        throw new Error("boom");
      }
      return this.x + n;
    }
  }

  const dm = new DoubleMut();
  let dmSum = 0;
  for (let i = 0; i < 600; i++) {
    dmSum += dm.step(i & 7, 0);
  }
  const beforeX = dm.x;
  const rObj = dm.step({ valueOf() { return 5; } }, 1);
  const afterObjX = dm.x;

  let threw = 0;
  try {
    dm.step(1, 2);
  } catch (e) {
    if (e.message === "boom") threw++;
  }
  const afterThrowX = dm.x;

  // 3. Heap old_val bail: slot previously held a heap string, then overwritten with non-heap i32
  class HeapSlotObj {
    constructor() {
      this.v = 0;
      this.tag = 1;
    }
    bump(k) {
      this.v = k;
      return this.tag + k;
    }
  }
  const ho = new HeapSlotObj();
  let hoSum = 0;
  for (let i = 0; i < 600; i++) {
    hoSum += ho.bump(i & 15);
  }
  ho.v = "heap-old-" + "string";
  let hoThrew = 0;
  try {
    ho.bump({ valueOf() { throw new Error("bail-heap"); } });
  } catch (e) {
    if (e.message === "bail-heap") hoThrew++;
  }
  const hoValIsObj = typeof ho.v === "object" && ho.v !== null;
  ho.v = "keep-me-" + "alive";
  const hoRes2 = ho.bump(99);
  const hoValAfter = ho.v;

  // 4. Shape mismatch deopt on second object after undoable store on first
  const dmOther = { x: 100, y: false, z: 1, extra: 0 };
  dmOther.step = dm.step;
  const otherRes = dmOther.step(4, 0);

  console.log(
    "14b",
    chainRes,
    dmSum,
    beforeX,
    rObj,
    afterObjX,
    threw,
    afterThrowX,
    hoSum,
    hoThrew,
    hoValIsObj,
    hoRes2,
    hoValAfter,
    otherRes,
    dmOther.x,
    dmOther.y
  );
}

testSingletonArrPeel();
testD3UndoStore();
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step14_answers_as_node() {
    let expected: &[&str] = &[
        "14a 350 -817 613 175 true,-1,true,-1,true,0,true,0 false,-1,true,-1,true,1 C:hi|77 true:1:true true:true:100:102:2:2 true:0:2",
        "14b 1575,142675,1576,1600,101,1600,false,1 549000 1810 1818 1813 1 1816 5068 1 true 100 99 107 103 true",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step14_all_modes_answer_identically() {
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
        ("no_14a_singleton_arr_peel", "ZIPP_NO_OPT_SINGLETON_ARR_PEEL", "1"),
        ("no_14b_d3_undo_store", "ZIPP_NO_OPT_D3_UNDO_STORE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step14_answers_as_node")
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
