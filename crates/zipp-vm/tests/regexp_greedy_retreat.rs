//! Greedy one-character loops that have to give back.
//!
//! Two things changed in how they do it.
//!
//! A loop whose continuation begins with one byte test (a class, a
//! character, the first byte of a literal, past any capture that closes on
//! the way) retreats straight to the next position that test holds at
//! (`Handler::GreedyFollow` in the regex crate's `rxjit.rs`;
//! `ZIPP_NO_RX_GREEDY_RETREAT=1` keeps one position a visit). It gave back
//! one byte, jumped to the continuation, failed its first test and came back
//! through the backtrack stack: `[^@]+\.` over `host.org` four times to find
//! its dot.
//!
//! A loop followed by a `$` that no flag turns into a line end keeps no
//! backtrack entry at all (`possessify.rs`): the end of the input is not
//! inside the run the loop consumed, so no shorter run can satisfy it.
//! `^[a-z]+$` over `abc1` retreated three times to ask `$` again.
//!
//! The first can go wrong by passing over a position the continuation would
//! have matched at, or by leaving a capture's end where the loop last stood;
//! the second by dropping an entry that was not dead. So the patterns are
//! loops followed by a character of their own class, by a literal, by a
//! capture end and then either, with and without bounds, the group read back
//! by a backreference, nested in a repeated group, under `i`, `s` and `m`,
//! and followed by `$` alone, in a group, in one arm of an alternation, with
//! `m` (which is not that `$`). Each is searched, tested, walked with `g`,
//! replaced with its first group, split, and tried sticky at three offsets.
//!
//! With the retreat's test inverted this test fails.
//!
//! The expected lines are Node 24's.

const PROGRAM: &str = r##"
"use strict";
// Greedy one-character loops that have to give back: followed by a character
// of their own class, by a literal, by a capture end and then either, by the
// end of the input; with and without bounds; the group they fill read back
// by a backreference; searched, anchored, sticky and walked with `g`.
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
var rnd = mulberry32(4242);
function fill(n, alphabet) { var s = ""; for (var i = 0; i < n; i++) s += alphabet[(rnd() * alphabet.length) | 0]; return s; }
var alphabets = ["ab", "abz.", "a.b,c", "x1y2", "a b\n", "user@host.org", "k=v;", "/a/b.c", "aaab", "word 12\n", " \t x", "a,b;c"];
var subs = [];
for (var n = 0; n <= 40; n++) for (var k = 0; k < 5; k++) subs.push(fill(n, alphabets[(n * 5 + k) % alphabets.length]));
var crafted = ["user1@host5.org", "bad user@@x", "a@b.c", "a@b.", "a@.c", "@b.c", "a@b.c.d.e.f", "x.y.z.tar.gz", "/usr/local/lib/x.so", "k=v=w", "a,b,c,d",
  "aaaa", "aaab", "aaaab", "ab", "b", "", "123", "123abc", "abc123", "abc", "abc1", "  trim me  ", "\n", "a\n", "a\nb", "line1\nline2\n", "zzzz", "azbzcz",
  "abcabc", "abab", "aab", "x.yx.y", "w1", "word9", "9", "a1a1", "aXbXc", ",", ";", ",,", "end", "a,end", "a,b,end", "..", "...", "a..b"];
for (var i = 0; i < crafted.length; i++) { subs.push(crafted[i]); subs.push("  " + crafted[i] + crafted[i]); }
var pats = [
  ["^[^\\s@]+@[^\\s@]+\\.[^\\s@]+$", ""], ["(.*)\\.(\\w+)$", ""], ["^(.*)/([^/]*)$", ""], ["(.*),(.*)", ""], ["(.+)=(.+)", ""], [".*ab", ""], [".*a", ""],
  ["(.*)(a)", ""], ["(.*)ab\\1", ""], ["x(.*)\\.y", ""], ["[a-z]*z", ""], ["[a-z]{2,5}z", ""], ["[a-z]{0,3}z", ""], ["\\w+\\d", ""], ["(\\w+)(\\d)", ""],
  ["(\\w*)(\\d)\\2", ""], [".*\\n", ""], ["[^]*x", ""], ["(?:.*,)+end", ""], ["((.*),)+", ""], ["(.*)(?:,|;)", ""], [".*.", ""], ["(.*)\\b", ""], ["a*a", ""],
  ["a*ab", ""], ["(a*)*b", ""], ["(a|ab)(c|bcd)(d*)", ""], ["(.*)a(.*)a", ""], ["((a*)b)*", ""], ["(.*?)(.*)\\.", ""], ["(.{2,})\\.\\1", ""], ["[^.]*\\.[^.]*$", ""],
  [".*\\.", "s"], [".*a", "i"], [".*A", "i"], [".*\\.", "g"], ["(?<n>.*)=\\k<n>", ""], ["(?=(.*)\\.)\\1x", ""], ["(?<!a)(.*)b", ""],
  ["^\\d+$", ""], ["\\d+$", ""], ["^[a-z]+$", ""], ["[a-z]+$", ""], ["a*$", ""], ["^(\\w+)$", ""], ["(\\w+)$", ""], ["\\s+$", ""], ["^\\s+|\\s+$", ""],
  ["[a-z]+$", "m"], [".+$", ""], [".*$", ""], ["^.*$", "m"], ["(a+)$", ""], ["(?:a+$|b)", ""], ["a+$|a+b", ""], ["[^,]+$", ""], ["\\w{2,4}$", ""],
  ["^-?\\d+(?:\\.\\d+)?$", ""], ["(\\d+)$|(\\d+)a", ""], ["(a*)$\\1", ""], ["a{2,3}$", ""], ["[ab]*$", ""], ["([ab]*)$", "i"], ["\\S+$", ""], ["\\S+\\s*$", ""],
];
function run(src, flags) {
  var acc = 0, hits = 0;
  var g = flags.indexOf("g") >= 0;
  var re = new RegExp(src, flags.replace("g", "")), reG = new RegExp(src, g ? flags : flags + "g"), reY = new RegExp(src, flags.replace("g", "") + "y");
  for (var round = 0; round < 3; round++) {
    for (var i = 0; i < subs.length; i++) {
      var s = subs[i];
      var m = re.exec(s);
      if (m !== null) { hits++; acc = (acc + h(m.index + ":" + m.join("|") + ":" + (m.groups ? m.groups.n : ""))) | 0; }
      if (re.test(s)) acc = (acc + 1) | 0;
      var all = s.match(reG);
      if (all !== null) acc = (acc + all.length * 31 + h(all.join("|"))) | 0;
      acc = (acc + h(s.replace(reG, "<$1|$&>"))) | 0;
      for (var at = 0; at <= 2 && at <= s.length; at++) {
        reY.lastIndex = at;
        var my = reY.exec(s);
        if (my !== null) acc = (acc + 7 * at + h(my.join("|")) + reY.lastIndex) | 0;
      }
      acc = (acc + s.split(re, 4).length) | 0;
      acc = (acc + s.search(re)) | 0;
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
fn greedy_retreat_answers_as_node() {
    let expected: &[&str] = &[
        r##"/^[^\s@]+@[^\s@]+\.[^\s@]+$/ 12:1038336424"##,
        r##"/(.*)\.(\w+)$/ 129:-164997884"##,
        r##"/^(.*)/([^/]*)$/ 54:2147347671"##,
        r##"/(.*),(.*)/ 120:-1236868959"##,
        r##"/(.+)=(.+)/ 51:114282430"##,
        r##"/.*ab/ 288:1106152055"##,
        r##"/.*a/ 480:-237634344"##,
        r##"/(.*)(a)/ 480:944734794"##,
        r##"/(.*)ab\1/ 288:690452283"##,
        r##"/x(.*)\.y/ 12:-1961677246"##,
        r##"/[a-z]*z/ 60:-513465485"##,
        r##"/[a-z]{2,5}z/ 51:-642703728"##,
        r##"/[a-z]{0,3}z/ 60:894118551"##,
        r##"/\w+\d/ 153:938262439"##,
        r##"/(\w+)(\d)/ 153:1758837849"##,
        r##"/(\w*)(\d)\2/ 60:-774733722"##,
        r##"/.*\n/ 105:-1409651351"##,
        r##"/[^]*x/ 120:1188174365"##,
        r##"/(?:.*,)+end/ 12:1464040811"##,
        r##"/((.*),)+/ 120:-1704282039"##,
        r##"/(.*)(?:,|;)/ 174:1088463094"##,
        r##"/.*./ 876:-1535750312"##,
        r##"/(.*)\b/ 831:1950678586"##,
        r##"/a*a/ 480:728119312"##,
        r##"/a*ab/ 288:-1320028725"##,
        r##"/(a*)*b/ 453:256651906"##,
        r##"/(a|ab)(c|bcd)(d*)/ 117:1891748255"##,
        r##"/(.*)a(.*)a/ 381:602115837"##,
        r##"/((a*)b)*/ 897:108937670"##,
        r##"/(.*?)(.*)\./ 240:-76016600"##,
        r##"/(.{2,})\.\1/ 48:1543714219"##,
        r##"/[^.]*\.[^.]*$/ 240:-1309958987"##,
        r##"/.*\./s 240:404498800"##,
        r##"/.*a/i 480:-237634344"##,
        r##"/.*A/i 480:-237634344"##,
        r##"/.*\./g 240:404498800"##,
        r##"/(?<n>.*)=\k<n>/ 57:1194094781"##,
        r##"/(?=(.*)\.)\1x/ 0:1655570120"##,
        r##"/(?<!a)(.*)b/ 453:-687031344"##,
        r##"/^\d+$/ 9:-1490053411"##,
        r##"/\d+$/ 84:-797170674"##,
        r##"/^[a-z]+$/ 159:1458308111"##,
        r##"/[a-z]+$/ 561:-822245050"##,
        r##"/a*$/ 897:1712878983"##,
        r##"/^(\w+)$/ 240:-99015371"##,
        r##"/(\w+)$/ 645:-709158740"##,
        r##"/\s+$/ 105:-1275338722"##,
        r##"/^\s+|\s+$/ 252:-1746111238"##,
        r##"/[a-z]+$/m 609:-286130391"##,
        r##"/.+$/ 840:-1642664477"##,
        r##"/.*$/ 897:1886421927"##,
        r##"/^.*$/m 897:1949369846"##,
        r##"/(a+)$/ 123:429640334"##,
        r##"/(?:a+$|b)/ 471:-1832665385"##,
        r##"/a+$|a+b/ 330:1342406091"##,
        r##"/[^,]+$/ 849:900155675"##,
        r##"/\w{2,4}$/ 492:954060843"##,
        r##"/^-?\d+(?:\.\d+)?$/ 9:-1490053411"##,
        r##"/(\d+)$|(\d+)a/ 90:-951779150"##,
        r##"/(a*)$\1/ 897:-2083455537"##,
        r##"/a{2,3}$/ 54:1086036735"##,
        r##"/[ab]*$/ 897:-352049714"##,
        r##"/([ab]*)$/i 897:-496588042"##,
        r##"/\S+$/ 774:-836600673"##,
        r##"/\S+\s*$/ 864:-68198001"##,
        r##"subjects 299"##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with every regex compiled at its first use, with one position a visit, with no
/// loop marked possessive, and with no native code for the regexes.
#[test]
fn greedy_retreat_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_RX_JIT_THRESHOLD", "1"),
        ("step", "ZIPP_NO_RX_GREEDY_RETREAT", "1"),
        ("nopossess", "ZIPP_NO_RX_POSSESS", "1"),
        ("norxjit", "ZIPP_NO_RX_JIT", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("greedy_retreat_answers")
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
