//! Start-anchored patterns and the first character of their subject.
//!
//! A pattern anchored to the start of input has no search to speed up, so it
//! carried no first-byte predicate, and every call entered the regex program
//! to learn what the subject's first byte already said. Such a pattern now
//! carries the set of ASCII characters a match can begin with
//! (`anchored_first_ascii` in the regex crate), and the single-attempt entry
//! (`Regex::attempt_ascii_spans`) answers "no match" from the caller when the
//! byte at the attempt's offset is not one of them.
//!
//! What can go wrong is a set that is too small: a match that begins with a
//! character the set leaves out is then reported as no match. So the
//! patterns below are the ones where "begins with" takes some working out:
//! an optional or empty first element, a first loop that may run zero times,
//! alternatives (one of them empty, one of them anchored again), look-ahead
//! and look-behind at the start, a back-reference first, word boundaries,
//! case folding with and without the `u` flag (`k`, `s` and the Kelvin
//! sign), negated and non-ASCII classes, `.` with and without `s`, `m`
//! (which must not take the lane at all), and patterns that match the empty
//! string. Each one is asked through `test`, `exec`, `search`, `replace`,
//! `match` with `g`, `split`, and sticky attempts at offsets 0 and 1, over
//! subjects whose first character is and is not in the set, with one regex
//! object for all rounds so that its native program is the one answering.
//! `hot` asks regex literals from compiled code.
//!
//! The expected lines are Node 24's.

const PROGRAM: &str = r##"
"use strict";
// Start-anchored patterns over subjects whose first character does and does
// not belong to the set a match can begin with: test, exec, match, replace,
// search, sticky attempts at an offset, with every flag that changes what
// "begin with" means.
var out = [];
function h(s) { var x = 2166136261; for (var i = 0; i < s.length; i++) { x ^= s.charCodeAt(i); x = Math.imul(x, 16777619); } return x >>> 0; }
var pats = [
  ["^-?\\d+(?:\\.\\d+)?$", ""], ["^([a-z_]+)=(.*)$", ""], ["^[a-z]+=", "i"], ["^k", "i"], ["^K\\w*", "iu"], ["^\\u212A", "iu"], ["^s+", "iu"],
  ["^(?:|a)b", ""], ["^a*", ""], ["^a*b", ""], ["^(?:a|b|cd)+$", ""], ["^(?=x)\\w+", ""], ["^(?!x)\\w+", ""], ["^(?<=)a", ""], ["^\\b\\w", ""],
  ["^\\Bx", ""], ["^(a)?\\1b", ""], ["^(?:(a)|b)\\1", ""], ["^.", ""], ["^.", "s"], ["^[^a]", ""], ["^[^\\x00-\\x7f]", ""], ["^\\W", ""], ["^\\S+@", ""],
  ["^\\s*$", ""], ["^$", ""], ["^", ""], ["^(?:)", ""], ["^a", "m"], ["^a|^b", ""], ["^a|b", ""], ["^(a|^b)c", ""], ["^[A-Z]{2,}(\\d*)", ""],
  ["^\\d{4}-\\d\\d", ""], ["^#[0-9a-f]{3,6}$", "i"], ["^(?:https?|ftp)://", ""], ["^\\+?[1-9]\\d*$", ""], ["^[\\w.+-]+@", ""], ["^\\p{Lu}", "u"],
  ["^[\\p{L}--[a-f]]", "v"], ["^é", ""], ["^é", "i"], ["^\\x41", ""], ["^(?<n>[xyz])\\k<n>", ""], ["^a{0}b", ""], ["^(?:a{0,2}|c)d", ""],
  ["^[a-c][^a-c]", ""], ["^\\cJ", ""], ["^\\0", ""], ["^(?:\\d|$)", ""],
];
var subs = ["", "12", "-3.5", "abc", "x=1", "4.0", "key_a=val", "KEY=1", "7", "q", "k", "K", "K", "S", "s", "ſ", "b", "ab", "aab", "cd", "acdb",
  "xy", "yx", " a", "a ", "\n", "\na", "a\nb", "é", "É", "ée", "A", "AB12", "ab", "2024-01", "#FFF", "#ggg", "http://x", "ftp://y", "+12", "0", "a.b+c@d",
  "@", "xx", "zz", "xz", "d", "aad", "cd", "b!", "\u0000", "\u007f", "\u0080x", "🙂a", "_", "=", "-", ".", "bc", "ac", "c"];
function run(src, flags) {
  var acc = 0, hits = 0, first = "";
  // One object of each kind for all the rounds, so that the regex's native
  // program is the one answering by the later rounds.
  var re = new RegExp(src, flags), reY = new RegExp(src, flags + "y"), reG = new RegExp(src, flags + "g");
  for (var round = 0; round < 25; round++) {
    for (var i = 0; i < subs.length; i++) {
      var s = subs[i];
      if (re.test(s)) { hits++; acc = (acc + 1 + i) | 0; }
      var m = re.exec(s);
      if (m !== null) { acc = (acc + h(m.index + ":" + m.join("|"))) | 0; if (!first) first = JSON.stringify(m[0]) + "@" + i; }
      acc = (acc + s.search(re)) | 0;
      acc = (acc + h(s.replace(re, "<$&>"))) | 0;
      var all = s.match(reG);
      if (all !== null) acc = (acc + all.length + h(all.join("|"))) | 0;
      // a sticky attempt at offset 0 and at offset 1
      reY.lastIndex = 0;
      if (reY.test(s)) acc = (acc + 3 + reY.lastIndex) | 0;
      reY.lastIndex = 1;
      var my = reY.exec(s);
      if (my !== null) acc = (acc + 7 + my.index + reY.lastIndex) | 0;
      acc = (acc + s.split(re, 3).length) | 0;
    }
  }
  return hits + ":" + acc + ":" + first;
}
for (var p = 0; p < pats.length; p++) {
  var line;
  try { line = run(pats[p][0], pats[p][1]); } catch (e) { line = "throws " + e.constructor.name; }
  out.push("/" + pats[p][0] + "/" + pats[p][1] + " " + line);
}
// literals in hot functions: the compiled test and exec lanes
var reNum = /^-?\d+(?:\.\d+)?$/, reKey = /^([a-z_]+)=(.*)$/, reHex = /^#[0-9a-f]{3,6}$/i, reSt = /^(?:|a)b/;
function hot() {
  var n = 0, t = "";
  for (var r = 0; r < 3000; r++) {
    var s = subs[r % subs.length];
    if (reNum.test(s)) n += 1;
    var m = reKey.exec(s);
    if (m !== null) n += m[1].length + m[2].length;
    if (reHex.test(s)) n += 100;
    if (reSt.test(s)) n += 1000;
    if (r > 2990) t += RegExp.lastMatch + ",";
  }
  return n + ":" + t;
}
out.push("hot " + hot());
console.log(out.join("\n"));
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn anchored_first_answers_as_node() {
    let expected: &[&str] = &[
        r##"/^-?\d+(?:\.\d+)?$/ 125:-1643103795:"12"@1"##,
        r##"/^([a-z_]+)=(.*)$/ 50:683172744:"x=1"@4"##,
        r##"/^[a-z]+=/i 50:808444220:"x="@4"##,
        r##"/^k/i 100:-1356753797:"k"@6"##,
        r##"/^K\w*/iu 125:-349712493:"key_a"@6"##,
        r##"/^\u212A/iu 125:1826645957:"k"@6"##,
        r##"/^s+/iu 75:-64284507:"S"@13"##,
        r##"/^(?:|a)b/ 150:833068820:"ab"@3"##,
        r##"/^a*/ 1525:938547984:""@0"##,
        r##"/^a*b/ 175:-120678734:"ab"@3"##,
        r##"/^(?:a|b|cd)+$/ 175:-849975801:"b"@16"##,
        r##"/^(?=x)\w+/ 100:511836541:"x"@4"##,
        r##"/^(?!x)\w+/ 900:-393186767:"12"@1"##,
        r##"/^(?<=)a/ 250:19312166:"a"@3"##,
        r##"/^\b\w/ 1000:-2116132049:"1"@1"##,
        r##"/^\Bx/ 0:-2013419599:"##,
        r##"/^(a)?\1b/ 100:-1849206733:"b"@16"##,
        r##"/^(?:(a)|b)\1/ 125:-381998078:"b"@16"##,
        r##"/^./ 1450:13265736:"1"@1"##,
        r##"/^./s 1500:-2001206445:"1"@1"##,
        r##"/^[^a]/ 1250:261029086:"1"@1"##,
        r##"/^[^\x00-\x7f]/ 175:1229875942:"K"@12"##,
        r##"/^\W/ 500:-1898493995:"-"@2"##,
        r##"/^\S+@/ 25:1732060133:"a.b+c@"@41"##,
        r##"/^\s*$/ 50:-65738309:""@0"##,
        r##"/^$/ 25:1364093740:""@0"##,
        r##"/^/ 1525:2001401434:""@0"##,
        r##"/^(?:)/ 1525:2001401434:""@0"##,
        r##"/^a/m 275:-697878408:"a"@3"##,
        r##"/^a|^b/ 325:-1290149521:"a"@3"##,
        r##"/^a|b/ 325:169068017:"a"@3"##,
        r##"/^(a|^b)c/ 75:-252723190:"ac"@20"##,
        r##"/^[A-Z]{2,}(\d*)/ 50:1658397262:"KEY"@7"##,
        r##"/^\d{4}-\d\d/ 25:1586200715:"2024-01"@34"##,
        r##"/^#[0-9a-f]{3,6}$/i 25:-1601656743:"#FFF"@35"##,
        r##"/^(?:https?|ftp):/// 50:-700718165:"http://"@37"##,
        r##"/^\+?[1-9]\d*$/ 75:377427510:"12"@1"##,
        r##"/^[\w.+-]+@/ 25:1732060133:"a.b+c@"@41"##,
        r##"/^\p{Lu}/u 175:1197066214:"K"@7"##,
        r##"/^[\p{L}--[a-f]]/v 525:1246692526:"x"@4"##,
        r##"/^é/ 50:1142973151:"é"@28"##,
        r##"/^é/i 75:-409088074:"é"@28"##,
        r##"/^\x41/ 50:1357374276:"A"@31"##,
        r##"/^(?<n>[xyz])\k<n>/ 50:-691067122:"xx"@43"##,
        r##"/^a{0}b/ 75:972086010:"b"@16"##,
        r##"/^(?:a{0,2}|c)d/ 100:-691876007:"cd"@19"##,
        r##"/^[a-c][^a-c]/ 150:1446340115:"cd"@19"##,
        r##"/^\cJ/ 50:267075516:"\n"@25"##,
        r##"/^\0/ 25:-1355687371:"\u0000"@50"##,
        r##"/^(?:\d|$)/ 150:-690811122:""@0"##,
        r##"hot 300649:-3.5,ab,x=1,4.0,key_a=val,key_a=val,7,7,7,"##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with the JIT compiling at once, with no native code for
/// the program, and with no native code for the regexes.
#[test]
fn anchored_first_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("norxjit", "ZIPP_NO_RX_JIT", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("anchored_first_answers")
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
