//! Step 26 optimizations:
//! - 26B (`ZIPP_NO_TIERC_YIELD_ROUTE_EPOCH`): omit the `global_route_epoch == 0`
//!   guard on Tier C direct `yield_entry` transitions when the target region's
//!   bytecode slice `[start..=end]` contains no `LoadGlobal*`/`StoreGlobal*`
//!   instructions, keeping `global_route_epoch == 0` for regions that read or
//!   write globals.
//! - 26D (`ZIPP_NO_OPT_MATCH_COUNT_FUSE`): fuse `(str.match(re) ?? []).length`
//!   and `(str.match(re) || []).length` (both 2-block `StrictEqBits` null/undef
//!   chains and 1-block `IsNullish`/`TaggedTruthy` diamonds) into
//!   `RegExpMethod { op: Match, exec_mode: CountOnly }` (`jit_str_match_count_reg`
//!   -> `Vm::regexp_match_count_direct`), resetting `re.lastIndex = 0` and
//!   recording legacy `RegExp` statics on match (untouched on 0 matches), and
//!   declining with zero observable effects for non-global, sticky, indices,
//!   non-ASCII, >8-capture, non-writable `lastIndex`, or overridden
//!   `@@match`/`exec`/`String.prototype.match`.
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and both Step 26 off-switches (11 modes total).

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));
const errName = (fn) => {
  try {
    fn();
    return "OK";
  } catch (e) {
    return e && e.name ? e.name : String(e);
  }
};

// --- 26B: Tier-C direct yield_entry with global_route_epoch > 0 ---
{
  globalThis.__s26_ep = 1;
  delete globalThis.__s26_ep;

  // Global-free DOUBLE loop region (SAXPY pattern)
  const addBag = (table, tokens, dst, off) => {
    const w = table.cols;
    const inv = 1 / tokens.length;
    for (const tok of tokens) {
      const base = tok * w;
      for (let k = 0; k < w; k++) {
        dst[off + k] += table.values[base + k] * inv;
      }
    }
  };
  const vals = new Float32Array(128);
  for (let i = 0; i < vals.length; i++) vals[i] = (i % 7) * 0.25;
  const table = { cols: 16, values: vals };
  const dst = new Float32Array(32);
  const toks = [0, 2, 5, 7, 1, 3];
  for (let r = 0; r < 300; r++) {
    dst.fill(0);
    addBag(table, toks, dst, 4);
  }

  // Global-free INT loop region after second epoch bump
  globalThis.__s26_ep2 = 2;
  delete globalThis.__s26_ep2;
  const sumI32 = (arr) => {
    let s = 0;
    for (let i = 0; i < arr.length; i++) s += arr[i];
    return s;
  };
  const ia = new Int32Array([3, -1, 7, 11, -5, 4, 2, 9]);
  let isum = 0;
  for (let r = 0; r < 300; r++) isum = sumI32(ia);

  // Region that DOES read a global must still revalidate after delete + accessor redefine
  globalThis.__s26_g = 3;
  const sumWithGlobal = (arr) => {
    let s = 0;
    for (let i = 0; i < arr.length; i++) {
      s += arr[i] + __s26_g;
    }
    return s;
  };
  const fa = new Float64Array([1, 2, 3, 4, 5, 6, 7, 8]);
  let gs1 = 0;
  for (let r = 0; r < 300; r++) gs1 = sumWithGlobal(fa);
  delete globalThis.__s26_g;
  Object.defineProperty(globalThis, "__s26_g", {
    get() { return 10; },
    configurable: true,
  });
  const gs2 = sumWithGlobal(fa);
  delete globalThis.__s26_g;

  log("26B:", dst[4].toFixed(4), dst[19].toFixed(4), isum, gs1, gs2);
}

// --- 26D: fused (str.match(re) ?? []).length and (str.match(re) || []).length ---
{
  const COMMA_RE = /[,、，،]/g;
  const LIT_RE = /ab/g;
  const EMPTY_RE = /a*/g;
  const ZERO_RE = /(?:)/g;
  const CAP_RE = /([a-z]+)=(\d+)/g;
  const NON_G = /a(b)(c)/;
  const STICKY = /a/gy;
  const INDICES = /a/gd;
  const NINE_CAP = /(a)(b)(c)(d)(e)(f)(g)(h)(i)/g;

  const countNullish = (s, re) => (s.match(re) ?? []).length;
  const countOr = (s, re) => (s.match(re) || []).length;

  let acc = 0;
  for (let r = 0; r < 500; r++) {
    acc += countNullish("no commas here", COMMA_RE);
    acc += countNullish("one, two, three", COMMA_RE);
    acc += countNullish("ab_ab_ab", LIT_RE);
    acc += countOr("x,y", COMMA_RE);
    acc += countOr("none", LIT_RE);
  }
  const nonAscii = countNullish("a、b，c،d,e", COMMA_RE);
  const emptyStr = countNullish("", COMMA_RE);
  const zeroEmpty = countNullish("xyz", ZERO_RE);
  const empCnt = countNullish("aba", EMPTY_RE);
  let rope = "x";
  for (let k = 0; k < 10; k++) rope = rope + ",y" + k;
  const ropeCnt = countNullish(rope, COMMA_RE);

  // Dirty lastIndex must be reset to 0 on both 0 and >0 matches.
  LIT_RE.lastIndex = 99;
  const d0 = countNullish("zzz", LIT_RE);
  const li0 = LIT_RE.lastIndex;
  LIT_RE.lastIndex = 99;
  const d2 = countNullish("abab", LIT_RE);
  const li2 = LIT_RE.lastIndex;
  const orDirtyRe = /,/g;
  orDirtyRe.lastIndex = 50;
  const dOr = countOr("a,b,c", orDirtyRe);
  const liOr = orDirtyRe.lastIndex;

  // Legacy RegExp statics: updated to last match on >0, untouched on 0.
  const cCap = countNullish("foo=12 bar=34", CAP_RE);
  const statHit = [RegExp.lastMatch, RegExp.$1, RegExp.$2, RegExp.leftContext, RegExp.rightContext].join("|");
  const cZero = countNullish("no matches", CAP_RE);
  const statMiss = [RegExp.lastMatch, RegExp.$1, RegExp.$2].join("|");

  // Non-global, sticky, indices, >8 captures all fall back accurately.
  NON_G.lastIndex = 7;
  const ng = countNullish("xxabcxx", NON_G);
  const ngLi = NON_G.lastIndex;
  STICKY.lastIndex = 1;
  const st = countNullish("baab", STICKY);
  const stLi = STICKY.lastIndex;
  const indCnt = countNullish("banana", INDICES);
  const c9 = countNullish("abcdefghi_abcdefghi", NINE_CAP);

  // Non-writable lastIndex throws TypeError without mutating.
  const nw = /a/g;
  Object.defineProperty(nw, "lastIndex", { value: 5, writable: false });
  const nwErr = errName(() => countNullish("aaa", nw));
  const nwLi = nw.lastIndex;

  // Overridden Symbol.match and own exec on instance.
  const customRe = /a/g;
  customRe[Symbol.match] = () => [1, 2, 3, 4, 5, 6, 7];
  const custCnt = countNullish("z", customRe);
  const execRe = /a/g;
  let execCalls = 0;
  execRe.exec = () => (++execCalls <= 3 ? ["x"] : null);
  const execCnt = countNullish("zzz", execRe);

  // Overridden RegExp.prototype[Symbol.match], RegExp.prototype.exec, String.prototype.match.
  const origSymMatch = RegExp.prototype[Symbol.match];
  RegExp.prototype[Symbol.match] = () => [1, 2, 3, 4];
  const protoMatchCnt = countNullish("a", /a/g);
  RegExp.prototype[Symbol.match] = origSymMatch;

  const origExec = RegExp.prototype.exec;
  let peCalls = 0;
  RegExp.prototype.exec = () => (++peCalls <= 2 ? ["m"] : null);
  const protoExecCnt = countNullish("z", /a/g);
  RegExp.prototype.exec = origExec;

  const origStrMatch = String.prototype.match;
  String.prototype.match = () => [1, 2, 3, 4, 5];
  const strMatchCnt = countNullish("z", /a/g);
  String.prototype.match = origStrMatch;

  // Subclassed RegExp with custom prototype.
  class SubRe extends RegExp {
    [Symbol.match]() { return [1, 2, 3, 4, 5, 6]; }
  }
  const subCnt = countNullish("z", new SubRe("a", "g"));

  // Restored intrinsics still fuse cleanly.
  const afterRestore = countNullish("a,b,c,d", COMMA_RE);

  log(
    "26D:",
    acc, nonAscii, emptyStr, zeroEmpty, empCnt, ropeCnt,
    d0, li0, d2, li2, dOr, liOr,
    cCap, statHit, cZero, statMiss,
    ng, ngLi, st, stLi, indCnt, c9,
    nwErr, nwLi, custCnt, execCnt,
    protoMatchCnt, protoExecCnt, strMatchCnt, subCnt, afterRestore
  );
}
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step26_answers_as_node() {
    let expected: &[&str] = &[
        "26B: 0.6250 0.5833 30 60 116",
        "26D: 3000 4 0 4 4 10 0 0 2 0 2 0 2 bar=34|bar|34|foo=12 | 0 bar=34|bar|34 3 7 0 0 3 2 TypeError 5 7 3 4 2 5 6 3",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step26_all_modes_answer_identically() {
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
        ("no_26b_tierc_yield_route_epoch", "ZIPP_NO_TIERC_YIELD_ROUTE_EPOCH", "1"),
        ("no_26d_opt_match_count_fuse", "ZIPP_NO_OPT_MATCH_COUNT_FUSE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step26_answers_as_node")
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
