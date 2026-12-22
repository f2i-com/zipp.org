//! `"length" in a` and `"0" in a` on an array answer from the array itself
//! in compiled code (`Vm::array_holds_str_key`). The rules around it: holes,
//! deleted and redefined indexes, keys that only look like one, elements
//! past the store, `arguments`, prototypes that supply or trap an index,
//! and a proxy's `get` trap asking before each read.
//! `EXPECTED` is Node 24's output, and every mode must print it.

const PROGRAM: &str = r##""use strict";
// `key in array` for string keys, asked from compiled code.
class List extends Array { get first() { return this[0]; } }
const has = (o, k) => k in o;
function row(o, keys) { let r = ""; for (const k of keys) r += has(o, k) ? "1" : "0"; return r; }
const keys = ["length", "0", "1", "2", "9", "10", "12", "01", "00", "-0", "-1", "1.0", " 1", "", "1e0", "lengt", "Length",
  "99999999", "100000000", "999999999", "1000000000", "4294967294", "4294967295", "4294967296", "first", "push", "toString", "nope"];
const list = (n) => { const l = new List(); for (let i = 0; i < n; i++) l.push(i); return l; };
const shapes = {
  empty: [], one: [undefined], three: [1, 2, 3], twelve: list(12), thirteen: list(13),
  holes: [, 1, , 3], sub: list(2), regexp: /b(c)?/.exec("abd"),
};
const deleted = [1, 2, 3]; delete deleted[1]; shapes.deleted = deleted;
const accessor = [1, 2, 3]; Object.defineProperty(accessor, 1, { get() { throw new Error("read"); }, enumerable: false }); shapes.accessor = accessor;
const cut = [1, 2, 3]; cut.length = 1; shapes.cut = cut;
const frozen = Object.freeze([1, , 3]); shapes.frozen = frozen;
const far = [1]; far[1000000000] = 2; far[99999999] = 3; shapes.far = far;
const named = [1]; named.nope = 1; named["01"] = 2; shapes.named = named;
const nullProto = [1, 2]; Object.setPrototypeOf(nullProto, null); shapes.nullProto = nullProto;
const giver = [1]; Object.setPrototypeOf(giver, { 1: "x", nope: 1, __proto__: Array.prototype }); shapes.giver = giver;
shapes.args = (function () { return arguments; })(1, 2);
const bare = (function () { return arguments; })(1, 2); delete bare.length; delete bare[0]; shapes.bareArgs = bare;
shapes.typed = new Uint8Array(3); shapes.object = { length: 1, 0: 1 }; shapes.proto = Array.prototype;
const first = {};
for (const n in shapes) first[n] = row(shapes[n], keys);
let same = true;
for (let r = 0; r < 300; r++) for (const n in shapes) if (row(shapes[n], keys) !== first[n]) same = false;
for (const n in first) console.log(n, first[n]);
console.log("steady", same);

// Built at run time: a rope, and digits cut from longer text.
const len = "len", gth = "gth"; let made = "";
for (let i = 0; i < 400; i++) made = [has(shapes.three, len + gth), has(shapes.three, "x2y".slice(1, 2)), has(shapes.three, "x3y".slice(1, 2)), has(shapes.three, String(i % 4))].join();
console.log(made);

// The array changes under the same site.
const live = [1, 2, 3]; let log = "";
for (let i = 0; i < 600; i++) {
  if (i === 200) live.length = 1;
  if (i === 300) live[2] = 5;
  if (i === 400) delete live[0];
  if (i === 500) Array.prototype[0] = "inherited";
  if (i % 100 === 50) log += +has(live, "0") + "" + +has(live, "1") + +has(live, "2") + +has(live, "length") + " ";
  else { has(live, "0"); has(live, "2"); }
}
delete Array.prototype[0];
console.log(log + has(live, "0"));

// linkedom's attributes: a proxy whose trap asks before it reads.
const handler = { get(target, key) { return key in target ? target[key] : target.find(({ name }) => name === key); } };
let sum = 0, found = "";
for (let i = 0; i < 400; i++) {
  const l = new List(); for (let j = 0; j < i % 5; j++) l.push({ name: "n" + j, value: j });
  const p = new Proxy(l, handler);
  sum += Array.from(p).length; for (const a of p) sum += a.value;
  p.forEach((a) => { sum += a.value; });
  found = String(p.n1 && p.n1.value) + p.length + (p.zz === undefined);
}
console.log(sum, found);

// A trap above an array is still asked for what the array lacks.
const asked = []; const under = [1]; Object.setPrototypeOf(under, new Proxy({}, { has(t, k) { asked.push(String(k)); return k === "7"; } }));
let up = 0; for (let i = 0; i < 300; i++) up += has(under, "0") + has(under, "length") + has(under, "7") + has(under, "8");
console.log(up, asked.length, asked[0], asked[1]);
let thrown = 0; for (let i = 0; i < 300; i++) try { has(i % 2 ? "text" : 5, "length"); } catch (e) { thrown += e instanceof TypeError; }
console.log(thrown);
"##;

const EXPECTED: &str = r##"empty 1000000000000000000000000110
one 1100000000000000000000000110
three 1111000000000000000000000110
twelve 1111110000000000000000001110
thirteen 1111111000000000000000001110
holes 1010000000000000000000000110
sub 1110000000000000000000001110
regexp 1110000000000000000000000110
deleted 1101000000000000000000000110
accessor 1111000000000000000000000110
cut 1100000000000000000000000110
frozen 1101000000000000000000000110
far 1100000000000000010010000110
named 1100000100000000000000000111
nullProto 1110000000000000000000000000
giver 1110000000000000000000000111
args 1110000000000000000000000010
bareArgs 0010000000000000000000000010
typed 1111000000000000000000000010
object 1100000000000000000000000010
proto 1000000000000000000000000110
steady true
true,true,false,false
1111 1111 1001 1011 0011 1011 false
2400 14true
900 600 7 8
300"##;

#[test]
fn array_string_key_has_answer_as_node() {
    let out = zipp_vm::run(PROGRAM).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let got: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    for (i, want) in EXPECTED.lines().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(want), "line {i}");
    }
    assert_eq!(got.len(), EXPECTED.lines().count());
}

#[test]
fn array_string_key_has_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no helper thread", "ZIPP_NO_OPT_THREAD", "1"),
        ("general walk", "ZIPP_NO_ARR_STR_HAS", "1"),
        ("verify barriers", "ZIPP_NURSERY_VERIFY", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["array_string_key_has_answer_as_node", "--exact", "--nocapture"])
            .env(key, value)
            .output()
            .expect("spawn child");
        assert!(
            out.status.success(),
            "{name}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
