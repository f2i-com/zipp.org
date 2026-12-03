//! `find`, `findIndex`, `findLast` and `findLastIndex` on an array with an
//! element that `Object.defineProperty` gave a getter or attributes of its
//! own.
//!
//! Such an element is kept in the array's side table, and its place in the
//! dense store still holds what was there before. The find family's dense
//! arms read that place: on `[1, 2, 0, 4, 3]` with a getter returning 3 at
//! index 2, `find(x => x > 2)` answered 4 and `findIndex` 3, the getter was
//! never called, a getter that throws threw nothing, and a read-only or
//! hidden 3 defined there was passed over the same way. `some`, `every`,
//! `map`, `filter` and the search methods already left the dense arms for
//! such an array; the find family now does too
//! (`Vm::array_elements_overlaid`).
//!
//! Asked here: each kind of redefined element (getter, read-only, hidden,
//! non-configurable, all defaults, setter only), the predicate's arguments,
//! `Boolean` as predicate, a getter that throws and one that shortens the
//! array, a this argument and a predicate that is not callable; and arrays
//! the dense arms must keep answering for: far-apart elements, frozen and
//! sealed arrays, a named property, a RegExp match result.
//!
//! The expected lines are Node 24's.
const PROGRAM: &str = r##"
// find, findIndex, findLast and findLastIndex on arrays whose elements are
// not all plain values: an element with a getter, a read-only or hidden
// value, far-apart elements, frozen and sealed arrays.
function t(f) { try { return String(f()); } catch (e) { return "!" + e.constructor.name; } }
var s = [1, 2, 3]; s[70000] = 3; s[90000] = 4;
console.log("sparse find", t(function () { return s.find(function (x) { return x === 4; }); }),
  t(function () { return s.findIndex(function (x) { return x === 4; }); }),
  t(function () { return s.findLast(function (x) { return x === 4; }); }),
  t(function () { return s.findLastIndex(function (x) { return x === 3; }); }),
  t(function () { return s.findIndex(function (x) { return x === undefined; }); }),
  t(function () { return s.findLastIndex(function (x) { return x === undefined; }); }));
var n = 0;
s.find(function () { n++; return false; });
console.log("sparse visits", n);
var big = []; big[1100000] = 7; big[5] = 1;
console.log("huge find", t(function () { return big.find(function (x) { return x === 7; }); }));
// The element is a getter, a read-only value, a value redefined with defaults.
function mk(desc) { var a = [1, 2, 0, 4, 3]; Object.defineProperty(a, 2, desc); return a; }
var hits = 0;
var kinds = {
  getter: { get: function () { hits++; return 3; }, configurable: true },
  readonly: { value: 3, writable: false, enumerable: true, configurable: true },
  hidden: { value: 3, writable: true, enumerable: false, configurable: true },
  fixed: { value: 3, writable: true, enumerable: true, configurable: false },
  plain: { value: 3, writable: true, enumerable: true, configurable: true },
  setter: { set: function () {}, configurable: true }
};
for (var k in kinds) {
  var a = mk(kinds[k]);
  console.log(k, t(function () { return a.find(function (x) { return x > 2 || x === undefined; }); }),
    t(function () { return a.findIndex(function (x) { return x > 2 || x === undefined; }); }),
    t(function () { return a.findLast(function (x) { return x < 4 || x === undefined; }); }),
    t(function () { return a.findLastIndex(function (x) { return x === 3 || x === undefined; }); }),
    t(function () { return a.find(Boolean); }), t(function () { return a.findLast(Boolean); }),
    t(function () { var seen = []; a.find(function (x, i, arr) { seen[seen.length] = x + ":" + i + ":" + (arr === a); return false; }); return seen.length + "/" + seen[2]; }),
    "hits", hits);
}
// A getter that throws, and one that shortens the array.
var bad = mk({ get: function () { throw new RangeError("no"); }, configurable: true });
console.log("throwing getter", t(function () { return bad.find(function (x) { return x > 2; }); }), t(function () { return bad.findLast(function (x) { return x < 1; }); }));
var cut = [1, 2, 0, 4, 3]; Object.defineProperty(cut, 1, { get: function () { cut.length = 3; return 9; }, configurable: true });
var seen = [];
cut.find(function (x, i) { seen[seen.length] = i + "=" + x; return false; });
var line = ""; for (var i = 0; i < seen.length; i++) line += seen[i] + " ";
console.log("shortening getter", line);
// Frozen and sealed arrays, an array with a named property, a match result.
var fr = Object.freeze([1, 2, 3, 4]), se = Object.seal([1, 2, 3, 4]), nm = [1, 2, 3, 4]; nm.tag = "t";
var m = /(b)(c)/.exec("abcd");
console.log("frozen", fr.find(function (x) { return x > 2; }), fr.findLastIndex(function (x) { return x < 3; }),
  "sealed", se.find(function (x) { return x > 2; }), se.findLast(function (x) { return x < 3; }),
  "named", nm.find(function (x) { return x > 2; }), nm.findIndex(function (x) { return x > 3; }),
  "match", m.find(function (x) { return x === "c"; }), m.findLastIndex(function (x) { return x === "b"; }));
// The thisArg and a non-callable predicate on such an array.
var ga = mk(kinds.getter);
console.log("thisArg", ga.find(function (x) { return x === this.want; }, { want: 3 }), t(function () { return ga.find(5); }), t(function () { return ga.findLast(); }));
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn find_overlay_answers_as_node() {
    let expected: &[&str] = &[
        r##"sparse find 4 90000 4 70000 3 89999"##,
        r##"sparse visits 90001"##,
        r##"huge find 7"##,
        r##"getter 3 2 3 4 1 3 5/3:2:true hits 3"##,
        r##"readonly 3 2 3 4 1 3 5/3:2:true hits 3"##,
        r##"hidden 3 2 3 4 1 3 5/3:2:true hits 3"##,
        r##"fixed 3 2 3 4 1 3 5/3:2:true hits 3"##,
        r##"plain 3 2 3 4 1 3 5/3:2:true hits 3"##,
        r##"setter undefined 2 3 4 1 3 5/undefined:2:true hits 3"##,
        r##"throwing getter !RangeError !RangeError"##,
        r##"shortening getter 0=1 1=9 2=0 3=undefined 4=undefined "##,
        r##"frozen 3 1 sealed 3 2 named 3 3 match c 1"##,
        r##"thisArg 3 !TypeError !TypeError"##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with the JIT compiling at once and with no native code.
#[test]
fn find_overlay_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [("eager", "ZIPP_JIT_THRESHOLD", "1"), ("nojit", "ZIPP_NOJIT", "1")] {
        let out = std::process::Command::new(&exe)
            .arg("find_overlay_answers")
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
