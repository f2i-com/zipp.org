//! RegExp searches of text that is ASCII but for a few characters. Compiled
//! code tries the ASCII stretch a search starts in on its own; these compare
//! it, pattern by pattern and position by position, with the same search made
//! through an ordinary match result, which reads the whole text as UTF-16.

fn run(source: &str) -> Vec<String> {
    let out = zipp_vm::run(source).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output
}

/// `hot` uses its match without keeping it, `whole` returns it.
const COMPARE: &str = r#"
function hot(re, s, k) {
  re.lastIndex = k;
  const m = re.exec(s);
  if (!m) return "none " + re.lastIndex;
  return m[0] + "|" + m[1] + "|" + re.lastIndex;
}
function whole(re, s, k) { re.lastIndex = k; return re.exec(s); }
function same(re, s) {
  let n = 0;
  for (let k = 0; k <= s.length + 1; k++) {
    const a = hot(re, s, k), statics = RegExp.leftContext + "~" + RegExp.rightContext + "~" + RegExp.$1;
    const m = whole(re, s, k);
    const b = m ? m[0] + "|" + m[1] + "|" + re.lastIndex : "none " + re.lastIndex;
    if (a !== b) throw new Error(re + " at " + k + " of " + JSON.stringify(s) + ": " + a + " / " + b);
    if (m && statics !== RegExp.leftContext + "~" + RegExp.rightContext + "~" + RegExp.$1) throw new Error("statics of " + re);
    n++;
  }
  return n;
}
for (let i = 0; i < 9000; i++) hot(/(a)|b/g, "xxab\u00e9", i % 4);
"#;

#[test]
fn a_match_in_an_ascii_stretch_is_the_whole_texts() {
    let out = run(&format!(
        "{COMPARE}{}",
        r#"
const sources = [
  "(?:(\\/)?([a-z]+)>)|[\\s\\S]", "[^&<\\r\\u0000\\uffff]*", "[^<\\r]*", "([^<]*)", "[^<]+", "a[^<]*", "[a-z]+",
  "([a-z]+)([^>]*)", "([-a-z]+)=(\"[^\"&]*\"|[^ >]*)", "(a|b)|[\\s\\S]", "<", "ab", "(?:ab|cd)", "[^a]{1,3}", "a+[^b]*",
  "(a)?[^b]*?", "^[ \\n]+", "^([a-z]+)", "\\b[a-z]+\\b", "\\B", "[a-z]+$", "$", "(?=[^a])[a-z]", "(?!.*b)a", "(?<=a)b",
  "(?<!\\u00e9)a", ".*b", "a.{0,2}b", "(k|s)+", "\\w+", "\\W", "(a)\\1", "[^]*?c", "x*", "\\u00e9?a",
];
const texts = [
  "<p>ab</p>\uffff", "ab\u00e9ab", "\u00e9ab", "ab ab\u00e9 <b>k</b> s\u017f", "aab<b>\u2028ab", "k\u212ak", "a=\"b\u00e9\" b=c>",
  "ab\ud83d\ude00ab", "ab\ud83dab", "\n ab\n\u00e9\n ab\n", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab\u3042aab",
];
let n = 0;
for (const src of sources) for (const flags of ["g", "y", "gi", "gm", "ys", "gu", "giu", "yu"]) {
  const re = new RegExp(src, flags);
  for (const s of texts) n += same(re, s);
}
print(n > 20000);
"#
    ));
    assert_eq!(out, ["true"]);
}

#[test]
fn a_text_that_grows_or_changes_is_searched_as_it_is() {
    // One slot, several contents: the stretch kept from the last search has
    // to be the current text's.
    let out = run(&format!(
        "{COMPARE}{}",
        r#"
const word = /([a-z]+)/g;
let n = 0;
for (let round = 0; round < 300; round++) {
  let s = "ab\u00e9";
  for (let i = 0; i < 6; i++) { s += i % 2 ? "\u00e9cd" : "xy" + round; n += same(word, s); }
  const t = s.slice(1); n += same(word, t);
}
// Two texts in turn, and two places in one.
const a = "ab ".repeat(500) + "\uffff" + "cd ".repeat(500), b = "ef ".repeat(700) + "\u00e9";
for (let i = 0; i < 2000; i++) {
  const x = hot(word, a, 3 * (i % 400)), y = hot(word, a, 1501 + 3 * (i % 400)), z = hot(word, b, 3 * (i % 600));
  if (!x.startsWith("ab|ab|") || !y.startsWith("cd|cd|") || !z.startsWith("ef|ef|")) throw new Error(x + y + z);
}
print(n > 10000);
"#
    ));
    assert_eq!(out, ["true"]);
}

#[test]
fn a_group_has_no_value_inside_itself() {
    let out = run(r#"
const t = (re, s) => { const m = re.exec(s); return m ? m.index + JSON.stringify([...m]) : "null"; };
print(t(/((?:sa|)\1\w)</, "sakk<"), t(/((sa)?\1\w)</, "sakk<"), t(/((sa)?\1\w)</, "\u00e9sakk<"));
print(t(/(a\1){2}/, "aaaa"), t(/(?:(a\1)b?){2}/, "abaab"), t(/(?<=(\1a))b/, "aab"));
print(t(/(?:(?<x>(?:sa|)\k<x>\w)|(?<x>q))</, "sakk<"), t(/((a)|\1b)+/, "aab"));
"#);
    assert_eq!(
        out,
        [
            r#"3["k<","k"] 3["k<","k",null] 4["k<","k",null]"#,
            r#"0["aa","a"] 0["aba","a"] 2["b","a"]"#,
            r#"3["k<","k",null] 0["aab","b",null]"#,
        ]
    );
}

#[test]
fn a_buffer_emptied_through_its_length_is_reused() {
    let out = run(r#"
function clear(buf) { buf.length = 0; }
function fill(buf, n) { clear(buf); for (let i = 0; i < n; i++) buf.push(i); return buf.length; }
const plain = []; let n = 0;
for (let i = 0; i < 20000; i++) n += fill(plain, i % 5);
print(n, plain.length, plain.join());
// The arrays whose length is not only their store's.
const outcomes = [];
const attempt = (label, buf) => { let r; try { clear(buf); r = "ok"; } catch (e) { r = e.name; } outcomes.push(label + " " + r + " " + buf.length); };
attempt("frozen", Object.freeze([1, 2])); attempt("sealed", Object.seal([1, 2]));
attempt("fixed", Object.defineProperty([1, 2], "length", { writable: false }));
attempt("element", Object.defineProperty([1, 2, 3], 1, { configurable: false, value: 5 }));
const sparse = [1]; sparse[4000000] = 2; attempt("sparse", sparse);
attempt("arguments", (function () { return arguments; })(1, 2)); attempt("typed", new Uint8Array(3));
class Buf extends Array {} const b = new Buf(); b.push(1, 2); b.name = "kept"; attempt("subclass " + b.name, b);
attempt("holes", [, , 1]); attempt("empty", []);
print(outcomes.join("; "));
const half = [1, 2, 3, 4]; function cut(a, n) { a.length = n; } for (let i = 0; i < 9000; i++) cut([1, 2, 3], i % 3);
cut(half, 2); print(half.join(), half[2], 3 in half); half.push(9); print(half.join(), half.length);
"#);
    assert_eq!(
        out,
        [
            "40000 4 0,1,2,3",
            "frozen ok 2; sealed ok 2; fixed ok 2; element ok 2; sparse ok 0; arguments ok 0; typed ok 3; subclass kept ok 0; holes ok 0; empty ok 0",
            "1,2 undefined false",
            "1,2,9 3",
        ]
    );
}
