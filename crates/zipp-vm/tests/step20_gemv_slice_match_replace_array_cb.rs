//! Step 20 optimizations:
//! - 20A: Wide 24/16-row pre-widened AVX GEMV (`ZIPP_NO_GEMV_WIDE_AVX`)
//! - 20B: Tier O single-use `str.slice(start).match(re)` span/bool fusion
//!   with deferred Annex-B `RegExp.input` (`ZIPP_NO_STR_SLICE_MATCH_FUSE`)
//! - 20C: Single-scan `jit_str_replace_direct_reg` -> `regex_replace_ascii_str_pre`
//!   and unused D3 callback arg allocation skip via `d3_arg_mask`
//!   (`ZIPP_NO_REPLACE_DOUBLE_SCAN`)
//! - 20D: Direct slot-pointer `ArraySpeciesWitness`, hot-mirror `is_callable`
//!   fast path, and D3 loop completion early return in `array_each`/`array_reduce`
//!   (`ZIPP_NO_ARRAY_CB_FAST_PATH`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-1, deopt-every-3, nursery-verify,
//! GC-stress, and every individual off-switch.

const PROGRAM: &str = r##"
const log = (...a) => console.log(a.map(String).join(" "));

// --- 20A: Wide AVX GEMV bit-exactness ---
{
  function affine(w, rows, cols, bias, input, inputOffset, out) {
    for (let row = 0, base = 0; row < rows; row++, base += cols) {
      let sum = bias === undefined ? 0 : bias[row];
      for (let col = 0; col < cols; col++) {
        sum += w[base + col] * input[inputOffset + col];
      }
      out[row] = sum;
    }
  }
  function checksumF32(arr) {
    const u = new Uint32Array(arr.buffer, arr.byteOffset, arr.length);
    let h = 2166136261 >>> 0;
    for (let i = 0; i < u.length; i++) {
      const v = Number.isNaN(arr[i]) ? 0x7fc00000 : u[i];
      h = Math.imul(h ^ v, 16777619) >>> 0;
    }
    return h.toString(16);
  }
  function mkW(rows, cols) {
    const w = new Float32Array(rows * cols);
    for (let i = 0; i < w.length; i++) {
      w[i] = Math.fround(((i * 37 + 13) % 97 - 48) * 0.03125 + ((i & 7) - 3) * 1e-4);
    }
    return w;
  }
  function mkX(cols, off) {
    const x = new Float32Array(cols + off);
    for (let i = 0; i < x.length; i++) {
      x[i] = Math.fround(((i * 53 + 7) % 89 - 44) * 0.0625 + 1.0000001 * ((i & 1) ? 1 : -1));
    }
    return x;
  }
  const warmW = mkW(64, 32);
  const warmX = mkX(32, 0);
  const warmB = new Float32Array(64);
  for (let i = 0; i < 64; i++) warmB[i] = Math.fround(i * 0.125 - 3.5);
  const warmO = new Float32Array(64);
  for (let i = 0; i < 60; i++) affine(warmW, 64, 32, warmB, warmX, 0, warmO);

  const shapes = [
    [1, 1], [4, 4], [7, 5], [15, 9], [16, 4], [17, 13],
    [31, 32], [32, 96], [35, 19], [48, 7], [51, 33], [64, 67], [96, 32],
    [33, 255], [32, 256], [35, 257], [49, 300],
  ];
  const hashes = [];
  for (const [r, c] of shapes) {
    const w = mkW(r, c);
    const x = mkX(c, 3);
    const o = new Float32Array(r);
    const bf32 = new Float32Array(r);
    const bf64 = new Float64Array(r);
    const barr = new Array(r);
    for (let i = 0; i < r; i++) {
      bf32[i] = Math.fround((i - r / 2) * 0.17);
      bf64[i] = (i - r / 2) * 0.171234567890123;
      barr[i] = (i - r / 2) * 0.1375;
    }
    affine(w, r, c, undefined, x, 3, o);
    const h0 = checksumF32(o);
    affine(w, r, c, bf32, x, 3, o);
    const h7 = checksumF32(o);
    affine(w, r, c, bf64, x, 3, o);
    const h8 = checksumF32(o);
    affine(w, r, c, barr, x, 3, o);
    const h1 = checksumF32(o);
    hashes.push(`${r}x${c}:${h0}/${h7}/${h8}/${h1}`);
  }
  log("20A.shapes.1", hashes.slice(0, 9).join(" "));
  log("20A.shapes.2", hashes.slice(9).join(" "));

  const sw = new Float32Array(32 * 4);
  const sx = new Float32Array(4);
  const sb = new Float32Array(32);
  const so = new Float32Array(32);
  for (let r = 0; r < 32; r++) {
    sw[r * 4 + 0] = Math.fround(1.0 + 1e-7 * (r + 1));
    sw[r * 4 + 1] = Math.fround(-1.0);
    sw[r * 4 + 2] = Math.fround(1e-38);
    sw[r * 4 + 3] = Math.fround(-0.0);
    sb[r] = Math.fround(-0.0);
  }
  sx[0] = Math.fround(1.0 + 3e-7);
  sx[1] = Math.fround(1.0 + 4e-7);
  sx[2] = Math.fround(1e-7);
  sx[3] = Math.fround(0.0);
  sw[30 * 4] = Infinity;
  sw[31 * 4] = NaN;
  for (let i = 0; i < 40; i++) affine(sw, 32, 4, sb, sx, 0, so);
  log("20A.special", checksumF32(so), so[30], Number.isNaN(so[31]), Object.is(so[0], -0));
}

// --- 20B: Fused str.slice(start).match(re) ---
{
  const reName = /^(?:\\.|[\w-])+$/;
  const reTok = /^(?:\\.|[\w-])+/;
  const reCap = /^([a-z]+)-(\d+)/;
  const reNamed = /^(?<k>[a-z]+)=(?<v>\d+)/;
  const reWord = /\bbar/;
  const reLb = /(?<=foo)bar/;

  function getTok(s, idx, off) {
    const m = s.slice(idx + off).match(reTok);
    if (!m) return null;
    const [name] = m;
    return name + ":" + m.index;
  }
  function getCap(s, start) {
    const m = s.slice(start).match(reCap);
    if (!m) return "none";
    return m[0] + "|" + m[1] + "(" + m[1].length + ")|" + (+m[2] + 1) + "@" + m.index;
  }
  function getNamed(s, start) {
    const m = s.slice(start).match(reNamed);
    if (!m) return "none";
    return m.groups.k.length + ":" + (+m.groups.v * 2);
  }
  function hasTok(s, start, re) {
    return s.slice(start).match(re) ? 1 : 0;
  }

  for (let i = 0; i < 500; i++) {
    getTok("div.note-link > span#id", 4, 0);
    getCap("xxxfoo-42yyy", 3);
    getNamed("..key=123;", 2);
    hasTok("foobar", 3, reWord);
  }
  log("20B.tok.basic", getTok("div.note-link > span#id", 0, 4), getTok("div.note-link", 3, 0));
  log("20B.tok.float", getTok("abcdef", 1.2, 1.7), getTok("abcdef", 0, -2.9), getTok("abcdef", 0, -99));
  log("20B.tok.edge", getTok("abcdef", 0, 0), getTok("abcdef", 0, 6), getTok("abcdef", 0, 100));
  log("20B.tok.naninf", getTok("abcdef", 0, NaN), getTok("abcdef", 0, -0), getTok("abcdef", 0, -Infinity), getTok("abcdef", 0, Infinity));
  log("20B.tok.undef", getCap("foo-7", undefined));

  let side = 0;
  const objStart = { valueOf() { side++; return 3; } };
  log("20B.tok.obj", getCap("xxxbar-9", objStart), side);

  log("20B.cap", getCap("xxxfoo-42yyy", 3), getCap("xxx123", 3));
  log("20B.named", getNamed("..alpha=21;", 2), getNamed("..123;", 2));
  log("20B.anchors", hasTok("foobar", 3, /^bar/), hasTok("foobar", 3, reWord), hasTok("foobar", 3, reLb));
  log("20B.exact", hasTok("xxabc", 2, reName), hasTok("xxabc!", 2, reName));

  const reSticky = /bar/y;
  function matchSticky(s, start) {
    const m = s.slice(start).match(reSticky);
    return m ? m[0] + "@" + m.index : "null";
  }
  for (let i = 0; i < 400; i++) {
    reSticky.lastIndex = 0;
    matchSticky("xxbar", 2);
  }
  reSticky.lastIndex = 1;
  log("20B.sticky.hit", matchSticky("xx_bar", 2), reSticky.lastIndex);
  reSticky.lastIndex = 0;
  log("20B.sticky.miss", matchSticky("xx_bar", 2), reSticky.lastIndex);
  reSticky.lastIndex = 99;
  log("20B.sticky.oob", matchSticky("xx_bar", 2), reSticky.lastIndex);

  const reStickyRo = /bar/y;
  Object.defineProperty(reStickyRo, "lastIndex", { value: 0, writable: false });
  function matchStickyRo(s, start) {
    return s.slice(start).match(reStickyRo) ? "hit" : "miss";
  }
  let roErr = "none";
  try {
    for (let i = 0; i < 400; i++) matchStickyRo("xxbar", 2);
  } catch (e) {
    roErr = e.name;
  }
  log("20B.sticky.ro", roErr);

  const reG = /a/g;
  function matchG(s, start) {
    return s.slice(start).match(reG) ? 1 : 0;
  }
  for (let i = 0; i < 400; i++) matchG("xxab", 2);
  reG.lastIndex = 5;
  log("20B.global", matchG("xxaba", 2), reG.lastIndex, matchG("xxbbb", 2), reG.lastIndex);

  const rope = ("prefix_" + "middle_") + ("tail-" + "99!");
  log("20B.rope", getCap(rope, 14));
  log("20B.utf8", getTok("caf\u00e9_bar baz", 5, 0), getCap("éééabc-5", 3));

  getCap("___hello-88___", 3);
  log("20B.stat.inputFirst", RegExp.input, RegExp.$_, RegExp.lastMatch, RegExp.leftContext, RegExp.rightContext, RegExp.$1, RegExp.$2, RegExp.lastParen);
  getCap("@@@world-77###", 3);
  log("20B.stat.matchFirst", RegExp.lastMatch, RegExp.$1, RegExp.input, RegExp.leftContext, RegExp.rightContext);
  getCap("111foo-22---", 3);
  RegExp.input = "CUSTOM";
  log("20B.stat.override", RegExp.input, RegExp.lastMatch, RegExp.leftContext, RegExp.rightContext);
  "zz-55".match(/([a-z]+)-(\d+)/);
  log("20B.stat.afterNormal", RegExp.input, RegExp.lastMatch, RegExp.leftContext, RegExp.rightContext);
  function matchEmpty(s, start) {
    const m = s.slice(start).match(/^/);
    return m ? m[0].length : -1;
  }
  for (let i = 0; i < 400; i++) matchEmpty("abc", 3);
  log("20B.stat.empty", matchEmpty("abc", 3), JSON.stringify(RegExp.input), JSON.stringify(RegExp.leftContext));

  const origSlice = String.prototype.slice;
  const origMatch = String.prototype.match;
  String.prototype.slice = function () { return "patched-1"; };
  const pSliceRes = getCap("xxxfoo-42", 3);
  String.prototype.slice = origSlice;
  String.prototype.match = function () { return ["mm", "gg", "5"]; };
  const pMatchRes = getCap("xxxfoo-42", 3);
  String.prototype.match = origMatch;
  let getterHits = 0;
  Object.defineProperty(String.prototype, "match", {
    configurable: true,
    get() { getterHits++; return origMatch; },
  });
  const pGetRes = getCap("xxxfoo-42", 3);
  Object.defineProperty(String.prototype, "match", {
    value: origMatch, writable: true, configurable: true, enumerable: false,
  });
  log("20B.patch", pSliceRes, pMatchRes, pGetRes, getterHits);

  const fake = { slice(n) { return { match() { return ["fake" + n, "fk", "10"]; } }; } };
  log("20B.poly", getCap(fake, 4));
}

// --- 20C: Single-scan str.replace + unused D3 arg skip ---
{
  const rLit = /foo/g;
  const rPlan = /\s+/g;
  const rPlanNg = /[a-z]+/;
  const rPref = /([\r\n][\t ]*)#/g;
  const rNamed = /(?<w>[a-z]+)/g;
  log("20C.str.lit", "a foo b foo".replace(rLit, "X"), "no match".replace(rLit, "X"));
  log("20C.str.plan", "a  \t b   c".replace(rPlan, "-"), "abc".replace(rPlan, "-"));
  rPlanNg.lastIndex = 4;
  log("20C.str.ng", "12abc34def".replace(rPlanNg, "[$&]"), rPlanNg.lastIndex);
  log("20C.str.pref", "a\n  #b".replace(rPref, "$1*"), "a\n  b".replace(rPref, "$1*"));
  log("20C.str.named", "hi yo".replace(rNamed, "<$<w>>"), "12 34".replace(rNamed, "<$<w>>"));
  log("20C.str.dollar", "a foo b".replace(/foo/g, "($`|$&|$'|$$)"));
  log("20C.str.uni", "a foo b".replace(/foo/g, "é"));

  const rCamel = /-([a-z])/g;
  const rWholeCap = /(ab)/g;
  const cbNone = () => "X";
  const cbM = (m) => "[" + m + "]";
  const cbCap = (_, c) => c.toUpperCase();
  const cbOff = (_, _c, off) => String(off);
  const cbSameCap = (_, c) => c.toUpperCase();
  function coldWhole(x) { return "COLD:" + x; }
  function cbPartial(m, c) {
    if (c === "z") return coldWhole(m);
    return c.toUpperCase();
  }
  rPlanNg.lastIndex = 0;
  let litResult, planResult, onceResult;
  for (let i = 0; i < 500; i++) {
    "a-b-c".replace(rCamel, cbNone);
    "a-b-c".replace(rCamel, cbM);
    "a-b-c".replace(rCamel, cbCap);
    "a-b-c".replace(rCamel, cbOff);
    "xabyab".replace(rWholeCap, cbSameCap);
    "a-b-c".replace(rCamel, cbPartial);
    litResult = "abcfoofoo".replace(rLit, cbM);
    planResult = "abc  d   e".replace(rPlan, cbNone);
    onceResult = "12abc34def".replace(rPlanNg, cbM);
  }
  log("20C.cb.first", litResult, planResult, onceResult, RegExp.lastMatch, rLit.lastIndex);
  log("20C.cb.none", "a-b-c".replace(rCamel, cbNone));
  log("20C.cb.m", "a-b-c".replace(rCamel, cbM));
  log("20C.cb.cap", "data-foo-bar-baz".replace(rCamel, cbCap), RegExp.lastMatch, RegExp.$1);
  log("20C.cb.off", "a-b-cd-e".replace(rCamel, cbOff));
  log("20C.cb.sameCap", "xabyab".replace(rWholeCap, cbSameCap));
  log("20C.cb.partial", "a-b-z-c".replace(rCamel, cbPartial));
}

// --- 20D: ArraySpeciesWitness + hot-mirror is_callable + D3 completion early return ---
{
  const dbl = (x) => x * 2;
  const isOdd = (x) => (x & 1) === 1;
  const add = (a, b) => a + b;
  function coldMap(x) {
    if (x === 99) return [x].join("");
    return x + 10;
  }
  for (let i = 0; i < 400; i++) {
    [1, 2, 3].map(dbl);
    [1, 2, 3].filter(isOdd);
    [1, 2, 3].reduce(add, 0);
    [1, 2, 3].map(coldMap);
  }
  log("20D.basic", [1, 2, 3, 4].map(dbl).join(","), [1, 2, 3, 4].filter(isOdd).join(","), [1, 2, 3, 4].reduce(add, 10));
  log("20D.empty", [].map(dbl).length, [].filter(isOdd).length);
  log("20D.midDeopt", [1, 99, 2].map(coldMap).join(","));

  let ncErr = [];
  for (const bad of [null, undefined, 42, {}, new Proxy({}, {})]) {
    try { [1].map(bad); ncErr.push("ok"); } catch (e) { ncErr.push(e.name); }
  }
  log("20D.noncall", ncErr.join(","));

  const explicitProto = [3, 4, 5];
  Object.setPrototypeOf(explicitProto, Array.prototype);
  log("20D.explicitProto", explicitProto.map(dbl).join(","));

  class MyArr extends Array {}
  const sub = new MyArr(2, 3, 4);
  const subMapped = sub.map(dbl);
  log("20D.sub", subMapped instanceof MyArr, subMapped.join(","));

  const origCtor = Array.prototype.constructor;
  let customCtorCalls = 0;
  function CustomArr(len) {
    customCtorCalls++;
    return new Array(len);
  }
  CustomArr[Symbol.species] = CustomArr;
  Array.prototype.constructor = CustomArr;
  const rCtor = [5, 6].map(dbl);
  Array.prototype.constructor = origCtor;
  log("20D.ctorOverride", customCtorCalls, rCtor.join(","));

  const origDesc = Object.getOwnPropertyDescriptor(Array, Symbol.species);
  let spCalls = 0;
  Object.defineProperty(Array, Symbol.species, {
    configurable: true,
    get() { spCalls++; return CustomArr; },
  });
  const rSp = [7, 8].map(dbl);
  Object.defineProperty(Array, Symbol.species, origDesc);
  log("20D.speciesOverride", spCalls, customCtorCalls, rSp.join(","));

  const pfn = new Proxy((x) => x + 1, {});
  log("20D.proxy", [10, 20].map(pfn).join(","), typeof Function.prototype);
}
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step20_answers_as_node() {
    let expected: &[&str] = &[
        "20A.shapes.1 1x1:93fc3591/3a2da155/cd7babbe/71a46d10 4x4:acd441d9/a6afb091/d11c8567/88e780f8 7x5:afdc5c2b/abbdc57f/94ea808a/6b684e6c 15x9:938e6729/4ff63d53/24ffaa4b/a7254aed 16x4:ca5ec5bc/5750d8bc/6ba92c97/525e6419 17x13:6fb0a0e2/fe215c66/c3383f06/bd9d4df6 31x32:4668e9db/4e88f0b9/a0e513ce/41d98409 32x96:ae6bda0b/c971699c/9b967eec/332164df 35x19:f2aab68e/838eab65/a7aad4c9/404a1c18",
        "20A.shapes.2 48x7:c2b97e47/ef32a0e/5d7197de/85e3b5b7 51x33:796f3125/4767b8bb/7f56d97b/1ded708e 64x67:7959c34/39aad155/5601c249/6461aebd 96x32:427dc712/66b1953c/46b11580/7e38a265 33x255:89984a57/678c5dff/9eb6e7b5/9ad0d25a 32x256:84020b28/7cde1a9f/870fe6d3/700ebeba 35x257:857622eb/5454396e/3060ad67/aa3f1f58 49x300:d76f035b/754ab7c3/b5a5f481/3ca99514",
        "20A.special c63dcb44 Infinity true false",
        "20B.tok.basic note-link:0 null",
        "20B.tok.float cdef:0 ef:0 abcdef:0",
        "20B.tok.edge abcdef:0 null null",
        "20B.tok.naninf abcdef:0 abcdef:0 abcdef:0 null",
        "20B.tok.undef foo-7|foo(3)|8@0",
        "20B.tok.obj bar-9|bar(3)|10@0 1",
        "20B.cap foo-42|foo(3)|43@0 none",
        "20B.named 5:42 none",
        "20B.anchors 1 1 0",
        "20B.exact 1 0",
        "20B.sticky.hit bar@1 4",
        "20B.sticky.miss null 0",
        "20B.sticky.oob null 0",
        "20B.sticky.ro TypeError",
        "20B.global 1 0 0 0",
        "20B.rope tail-99|tail(4)|100@0",
        "20B.utf8 bar:0 abc-5|abc(3)|6@0",
        "20B.stat.inputFirst hello-88___ hello-88___ hello-88  ___ hello 88 88",
        "20B.stat.matchFirst world-77 world world-77###  ###",
        "20B.stat.override CUSTOM foo-22  ---",
        "20B.stat.afterNormal zz-55 zz-55  ",
        "20B.stat.empty 0 \"\" \"\"",
        "20B.patch patched-1|patched(7)|2@0 mm|gg(2)|6@undefined foo-42|foo(3)|43@0 1",
        "20B.poly fake4|fk(2)|11@undefined",
        "20C.str.lit a X b X no match",
        "20C.str.plan a-b-c abc",
        "20C.str.ng 12[abc]34def 4",
        "20C.str.pref a\n  *b a\n  b",
        "20C.str.named <hi> <yo> 12 34",
        "20C.str.dollar a (a |foo| b|$) b",
        "20C.str.uni a é b",
        "20C.cb.first abc[foo][foo] abcXdXe 12[abc]34def abc 0",
        "20C.cb.none aXX",
        "20C.cb.m a[-b][-c]",
        "20C.cb.cap dataFooBarBaz -b b",
        "20C.cb.off a13d6",
        "20C.cb.sameCap xAByAB",
        "20C.cb.partial aBCOLD:-zC",
        "20D.basic 2,4,6,8 1,3 20",
        "20D.empty 0 0",
        "20D.midDeopt 11,99,12",
        "20D.noncall TypeError,TypeError,TypeError,TypeError,TypeError",
        "20D.explicitProto 6,8,10",
        "20D.sub true 4,6,8",
        "20D.ctorOverride 1 10,12",
        "20D.speciesOverride 1 2 14,16",
        "20D.proxy 11,21 function",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step20_all_modes_answer_identically() {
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
        ("no_20a_gemv_wide_avx", "ZIPP_NO_GEMV_WIDE_AVX", "1"),
        ("no_20b_str_slice_match_fuse", "ZIPP_NO_STR_SLICE_MATCH_FUSE", "1"),
        ("no_20c_replace_double_scan", "ZIPP_NO_REPLACE_DOUBLE_SCAN", "1"),
        ("no_20d_array_cb_fast_path", "ZIPP_NO_ARRAY_CB_FAST_PATH", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step20_answers_as_node")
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
