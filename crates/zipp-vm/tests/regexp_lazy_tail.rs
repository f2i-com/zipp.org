//! The end of a lazy loop's scan for the literal that follows it.
//!
//! `.*?end$` looks for its `e` sixteen bytes at a time (with the `d` two
//! bytes on, where the loop may run to the end of the input). Fewer bytes
//! than one block before the end were then scanned one at a time. The regex
//! compiler now tests one more block there, the last that fits, laid over
//! bytes it has already scanned, and shifts the positions before the scan's
//! own out of the mask (`emit_lazy_last_block` in the regex crate's
//! `rxjit.rs`; `ZIPP_NO_RX_LAZY_LAST_BLOCK=1` keeps the byte loop).
//!
//! What that block can get wrong is all at the end of a subject, so the
//! subjects here are of every length from 0 to 70, and the literal stands at
//! every distance from the end: whole, cut short by the end, doubled, behind
//! a byte the loop cannot consume, with such a byte inside it. The patterns
//! take the loop through each of its forms: every byte, all but one, all but
//! two (`.`), a class (which has no block scan), bounded and unbounded, a
//! bound of exactly one block and one either side of it, a capture closing
//! between the loop and the literal, the literal's first byte or its second
//! tested byte outside the loop's class, two lazy loops in a row, a lazy loop
//! inside a repeated group. Each is searched, tested, walked with `g`,
//! replaced, tried sticky at four offsets and searched from the middle.
//!
//! With the shift of the mask taken out of the emitted block this test fails.
//!
//! The expected lines are Node 24's.

const PROGRAM: &str = r##"
"use strict";
// Lazy one-character loops followed by a literal, over subjects of every
// length from 0 to 70: the literal at every distance from the end, cut short
// by the end, absent; bytes the loop cannot consume before it, after it and
// inside it; loops with and without an upper bound; a capture closing between
// the loop and the literal; searches, sticky attempts and global walks.
var out = [];
function h(s) { var x = 2166136261; for (var i = 0; i < s.length; i++) { x ^= s.charCodeAt(i); x = Math.imul(x, 16777619); } return x >>> 0; }
function mulberry32(a) {
  return function () {
    a = (a + 0x6D2B79F5) | 0;
    var t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
var rnd = mulberry32(77);
var subs = [];
function fill(n, alphabet) { var s = ""; for (var i = 0; i < n; i++) s += alphabet[(rnd() * alphabet.length) | 0]; return s; }
var alphabets = ["xyz ", "xe n", "endx", "en d\n", "ab,x", "e", "xyzw7q", "word3 ", "a\rb\nc"];
var lits = ["end", "ab", "word3", "q7", "ee", "a"];
// every length, random filler
for (var n = 0; n <= 70; n++) for (var k = 0; k < 2; k++) subs.push(fill(n, alphabets[(n + k) % alphabets.length]));
// a literal at each distance from the end, whole and cut short
for (var n = 0; n <= 38; n += 1) {
  for (var li = 0; li < lits.length; li++) {
    var lit = lits[li], pre = fill(n, "xyz w");
    for (var tail = 0; tail <= 6; tail += (n % 3) + 1) subs.push(pre + lit + fill(tail, "xy"));
    for (var cut = 1; cut < lit.length; cut++) subs.push(pre + lit.slice(0, cut));
    subs.push(pre + lit + lit);
    subs.push("word0 " + pre + lit + " " + pre + "end");
    subs.push(pre + "\n" + lit);
    subs.push(pre + lit.slice(0, 1) + "\n" + lit.slice(1) + pre);
    subs.push(pre + "," + lit + "," + pre + lit);
  }
}
var pats = [
  [".*?end$", ""], ["^word0.*?word3.*?end$", ""], [".*?end", ""], ["x.*?ab", ""], ["[^]*?ab", ""], [".*?ab", "s"], ["[^,]*?ab", ""],
  ["[^,]*?end$", ""], ["[a-z]*?q7", ""], [".{0,5}?ab", ""], [".{2,}?ab", ""], [".{3,20}?end", ""], [".*?a", ""], ["[^,]*?a", ""],
  ["(.*?)end", ""], ["(.*?)(e)nd", ""], ["(x.*?)ab(.*?)end", ""], [".*?(?:end|ab)", ""], [".*?ee", ""], ["[^e]*?end", ""],
  ["[^n]*?end", ""], ["[^d]*?end", ""], ["[^w]*?word3", ""], [".*?word3", ""], ["[^]*?word3", ""], ["[^ ]*?word3", ""],
  [".*?q7$", ""], ["[^7]*?q7", ""], ["\\w*?q7", ""], ["\\s*?end", ""], [".*?end.*?end", ""], ["(?:.*?end)+", ""],
  ["(?:(.*?)end|\\1x)", ""], [".*?end(?=x)", ""], ["^.*?ab.*?ab$", ""], [".*?ab", "m"], ["^.*?end$", "m"], [".*?END", "i"],
  [".{17}?end", ""], [".{16,}?end", ""], [".{0,16}?end", ""], [".{0,17}?end", ""], [".{0,18}?ab", ""], [".{1,33}?word3", ""],
];
function run(src, flags) {
  var acc = 0, hits = 0;
  var re = new RegExp(src, flags), reG = new RegExp(src, flags + "g"), reY = new RegExp(src, flags + "y");
  for (var round = 0; round < 1; round++) {
    for (var i = 0; i < subs.length; i++) {
      var s = subs[i];
      var m = re.exec(s);
      if (m !== null) { hits++; acc = (acc + h(m.index + ":" + m.join("|"))) | 0; }
      if (re.test(s)) acc = (acc + 1) | 0;
      var all = s.match(reG);
      if (all !== null) acc = (acc + all.length * 31 + h(all.join("|"))) | 0;
      acc = (acc + h(s.replace(reG, "<$&>"))) | 0;
      for (var at = 0; at <= 3 && at <= s.length; at++) {
        reY.lastIndex = at;
        var my = reY.exec(s);
        if (my !== null) acc = (acc + 7 * at + my[0].length + reY.lastIndex) | 0;
      }
      // a search from a later offset
      reG.lastIndex = s.length >> 1;
      var mg = reG.exec(s);
      if (mg !== null) acc = (acc + mg.index * 13 + mg[0].length) | 0;
      reG.lastIndex = 0;
    }
  }
  return hits + ":" + acc;
}
for (var p = 0; p < pats.length; p++) {
  var line;
  try { line = run(pats[p][0], pats[p][1]); } catch (e) { line = "throws " + e.constructor.name; }
  out.push("/" + pats[p][0] + "/" + pats[p][1] + " " + line);
}
out.push("subjects " + subs.length);
console.log(out.join("\n"));
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn lazy_tail_answers_as_node() {
    let expected: &[&str] = &[
        r##"/.*?end$/ 390:1650760676"##,
        r##"/^word0.*?word3.*?end$/ 39:-749346096"##,
        r##"/.*?end/ 538:1337001455"##,
        r##"/x.*?ab/ 277:-1724074894"##,
        r##"/[^]*?ab/ 358:-1712866651"##,
        r##"/.*?ab/s 358:-1712866651"##,
        r##"/[^,]*?ab/ 358:1713634113"##,
        r##"/[^,]*?end$/ 390:1344099338"##,
        r##"/[a-z]*?q7/ 346:-1481397416"##,
        r##"/.{0,5}?ab/ 358:-1589555214"##,
        r##"/.{2,}?ab/ 304:-1457873972"##,
        r##"/.{3,20}?end/ 485:953366704"##,
        r##"/.*?a/ 821:394063302"##,
        r##"/[^,]*?a/ 821:-1101603946"##,
        r##"/(.*?)end/ 538:-1640012943"##,
        r##"/(.*?)(e)nd/ 538:-1100849993"##,
        r##"/(x.*?)ab(.*?)end/ 35:-1382048121"##,
        r##"/.*?(?:end|ab)/ 857:-203046887"##,
        r##"/.*?ee/ 385:54944965"##,
        r##"/[^e]*?end/ 538:-277152134"##,
        r##"/[^n]*?end/ 538:107818160"##,
        r##"/[^d]*?end/ 538:2095232471"##,
        r##"/[^w]*?word3/ 339:1874056737"##,
        r##"/.*?word3/ 339:-1975539646"##,
        r##"/[^]*?word3/ 339:-29865614"##,
        r##"/[^ ]*?word3/ 339:1907066327"##,
        r##"/.*?q7$/ 156:547710350"##,
        r##"/[^7]*?q7/ 346:-1864890300"##,
        r##"/\w*?q7/ 346:-1842099337"##,
        r##"/\s*?end/ 538:891017661"##,
        r##"/.*?end.*?end/ 121:-2080197455"##,
        r##"/(?:.*?end)+/ 538:-1659091527"##,
        r##"/(?:(.*?)end|\1x)/ 2518:1693238282"##,
        r##"/.*?end(?=x)/ 67:-620484289"##,
        r##"/^.*?ab.*?ab$/ 78:-1367796706"##,
        r##"/.*?ab/m 358:350892784"##,
        r##"/^.*?end$/m 390:1650548375"##,
        r##"/.*?END/i 538:1337001455"##,
        r##"/.{17}?end/ 372:1754175711"##,
        r##"/.{16,}?end/ 380:-2096498893"##,
        r##"/.{0,16}?end/ 538:-1689540661"##,
        r##"/.{0,17}?end/ 538:-1310128990"##,
        r##"/.{0,18}?ab/ 358:529753098"##,
        r##"/.{1,33}?word3/ 293:490502370"##,
        r##"subjects 2755"##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with every regex compiled at its first use, with the byte loop kept for every
/// tail, and with no native code for the regexes.
#[test]
fn lazy_tail_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_RX_JIT_THRESHOLD", "1"),
        ("bytes", "ZIPP_NO_RX_LAZY_LAST_BLOCK", "1"),
        ("norxjit", "ZIPP_NO_RX_JIT", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("lazy_tail_answers")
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
