//! A positional `indexOf` / `includes` / `lastIndexOf` searches a needle of
//! up to eight bytes by probing its first byte before falling back to
//! memmem. Every needle length on both sides of that bound,
//! overlapping and self-similar needles, matches at the ends, positions
//! before, inside and past the string, and non-ASCII haystacks and needles
//! must give Node's answers.

const SOURCE: &str = r##"
var out = [];
var log = function () { out.push(Array.prototype.join.call(arguments, " ")); };
var hays = [
  "aaaaaaaaaabaaaaaaaaaab",
  "abcabcabcabdabcabcabcabd;rec1:7;rec22:14;\nrec333:21;",
  "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxy",
  "héllo wörld héllo wörld ünïcode ✓ check ✓ done",
  "a\u{1F600}b\u{1F600}a\u{1F600}b\u{1F600}c",
  ""
];
var needles = ["a", "b", "ab", "aab", "aaab", "aaaab", "aaaaaab", "aaaaaaab", "aaaaaaaab", "aaaaaaaaab",
  "abc", "abd", "abcabd", "abcabcabd", "rec", "rec3", ";\nrec", "x", "xy", "xxxxxxxxy", "xxxxxxxxxy",
  "é", "héllo", "wörld ü", "✓", "✓ d", "\u{1F600}", "\u{1F600}c", "b\u{1F600}a", "zz", ""];
var positions = [-5, 0, 1, 3, 7, 11, 20, 40, 1000, NaN, 2.5, Infinity, -Infinity];
for (var h = 0; h < hays.length; h++) {
  var s = hays[h], line = [];
  for (var n = 0; n < needles.length; n++) {
    var t = needles[n], cells = [];
    for (var p = 0; p < positions.length; p++) {
      var at = positions[p];
      cells.push(s.indexOf(t, at) + "/" + s.lastIndexOf(t, at) + "/" + (s.includes(t, at) ? 1 : 0));
    }
    line.push(cells.join(","));
  }
  log("hay" + h, line.join(" | "));
}
// A delimiter loop, the shape the change is for.
var rec = ""; for (var i = 0; i < 2000; i++) rec += "rec" + i + ":" + (i * 7 % 1000) + ";";
var sum = 0, pos = 0, count = 0;
while ((pos = rec.indexOf("rec", pos)) >= 0) { count++; sum = (sum + pos) | 0; pos += 1; }
var back = 0, at = rec.length;
while (at >= 0 && (at = rec.lastIndexOf(";", at)) >= 0) { back++; at -= 1; }
log("loops", count, sum, back);
console.log(out.join("\n"));
"##;

fn node_output(source: &str) -> Vec<String> {
    let out = std::process::Command::new("node")
        .arg("-e")
        .arg(source)
        .output()
        .expect("node on PATH");
    assert!(out.status.success(), "node failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout)
        .expect("node output is UTF-8")
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn string_search_short_needle_matches_node() {
    let out = zipp_vm::run(SOURCE).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let lines: Vec<String> = out.output.join("\n").lines().map(str::to_owned).collect();
    assert_eq!(lines, node_output(SOURCE));
}

#[test]
fn compiled_search_preserves_code_units_and_captured_methods() {
    let source = r#"
        function search(h, n, p) {
            return +h.startsWith(n, p) + 2 * h.endsWith(n, p) + 4 * h.includes(n);
        }
        for (let i = 0; i < 12000; ++i) {
            if (search("a-a", "-", 1) !== 5) throw "bad search";
        }
        for (const h of ["a-a", "", "abc\0", "🌐a", "x\ud800"]) {
            for (const n of ["", "a", "-", "🌐", "\ud800", "\ud83c", "\0"]) {
                console.log([-1, 0, 1, 2, 3, 2147483647, NaN, Infinity, 1.4, undefined]
                    .map(p => search(h, n, p)).join(""));
            }
        }
        try { search("a-a", /-/, 1); } catch (e) { console.log(e.name); }
        const saved = String.prototype.startsWith;
        const pos = {valueOf() { String.prototype.startsWith = () => false; return 1; }};
        try { console.log(search("a-a", "-", pos), search("a-a", "-", 1)); }
        finally { String.prototype.startsWith = saved; }
    "#;
    let out = zipp_vm::run(source).expect("source compiles");
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, node_output(source));
}

#[test]
fn short_search_preserves_overlapping_matches_after_failed_probes() {
    let source = r#"
        function check(s, n) {
            console.log(s.indexOf(n), s.lastIndexOf(n), s.includes(n),
                        s.indexOf(n, 1), s.lastIndexOf(n, s.length - 2));
        }
        // The fifth candidate overlaps the fourth in each direction.
        check("aaaaaaab", "aaab");
        check("aaabaaxxxy", "aaab");
        check("aaa", "aaaaaaa");
        check("aaaa", "ab");
        check("aaaaa", "ab");
        check("a".repeat(4096), "aaaaaaab");
        check("a".repeat(4096) + "baaaaaaaa", "aaaaaaab");
        check("\ud800🚀" + "é".repeat(32) + "zéééééé", "ééz");
    "#;
    let out = zipp_vm::run(source).expect("source compiles");
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, node_output(source));
}

#[test]
fn includes_literal_keeps_utf16_and_dynamic_method_semantics() {
    let source = r#"
        function has(s) { return s.includes("-"); }
        function control(s) { return s.includes("\0") || s.includes("\x7f"); }
        const samples = ["", "-", "\uD800-", "x\0", "z\x7f", "é", "😃-", "\uDC00"];
        let hits = 0;
        for (let i = 0; i < 12000; ++i) {
            const s = samples[i & 7];
            hits += has(s) + control(s);
        }
        console.log(hits, has(["-"]), has(new String("é-")), has({includes(x) { return x; }}));
        const desc = Object.getOwnPropertyDescriptor(String.prototype, "includes");
        let calls = 0;
        try {
            String.prototype.includes = () => "changed";
            console.log(has("x"), desc.value.call("a-b", "-"));
            Object.defineProperty(String.prototype, "includes", {
                configurable: true, get() { calls++; throw 42; }
            });
            try { has("-"); } catch (e) { console.log(e, calls); }
        } finally { Object.defineProperty(String.prototype, "includes", desc); }
        console.log(has("x-y"));
    "#;
    let out = zipp_vm::run(source).expect("source compiles");
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, node_output(source));
}
