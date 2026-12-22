//! `arguments_length_changed.rs` for one object at a time: descriptors, what
//! an object made from it or a proxy over it sees, and a `length` that
//! changes under a loop over the object.
//! `EXPECTED` is Node 24's output, and every mode must print it.

const PROGRAM: &str = r##""use strict";
function a() { return arguments; }
const say = (...x) => console.log(x.map(String).join(" "));
const o = a(1, 2);
say("before", "length" in o, Object.hasOwn(o, "length"), o.length, Reflect.has(o, "length"), Object.getOwnPropertyNames(o).join());
say("delete", delete o.length);
say("after", "length" in o, Object.hasOwn(o, "length"), o.length, Reflect.has(o, "length"), Object.getOwnPropertyNames(o).join());
say("desc", Object.getOwnPropertyDescriptor(o, "length"), o.propertyIsEnumerable("length"));
const child = Object.create(o); say("child", "length" in child, child.length);
const p = new Proxy(o, {}); say("proxy", "length" in p, p.length);
Object.setPrototypeOf(o, { length: 9 }); say("inherited", "length" in o, o.length, Object.hasOwn(o, "length"));
o.length = 4; say("again", "length" in o, Object.hasOwn(o, "length"), o.length, Object.getOwnPropertyNames(o).join());
(function () { delete arguments.length; say("sloppy-like", "length" in arguments, arguments.length, [].slice.call(arguments).length); })(1, 2, 3);
const q = a(5); delete q.length; Object.prototype.length = 3; say("from Object.prototype", "length" in q, q.length); delete Object.prototype.length;
const w = a(5, 6); Object.defineProperty(w, "length", { get() { return 1; } }); say("accessor", "length" in w, w.length, Array.from(w).length);
const s = a(7, 8); s[Symbol.iterator] = undefined; say("iterator", Symbol.iterator in s, "callee" in s);
with_: { const z = a(1); delete z[0]; say("index", "0" in z, 0 in z, z.length); }
// The length changes under a loop over the object itself.
function under(change) { const seen = []; for (const v of arguments) { seen.push(typeof v === "function" ? "f" : v); if (seen.length === 2) change(arguments); if (seen.length > 8) break; } return seen.join(); }
const during = [(o) => { delete o.length; }, (o) => { o.length = 3; }, (o) => { Object.defineProperty(o, "length", { get() { return 4; } }); }, (o) => { o.length = 7; }, () => {}, (o) => { o.length = { valueOf() { return 3; } }; }];
for (const c of during) { let last; for (let i = 0; i < 300; i++) last = under(c, 1, 2, 3, 4); say("during", last); }
function rest() { const [a, ...r] = arguments; return a + "/" + r; }
function gone() { delete arguments.length; const [a, ...r] = arguments; return a + "/" + r; }
function zero() { arguments.length = 0; const [a, ...r] = arguments; const [b] = arguments; return a + "/" + r + "/" + b; }
let lastRest; for (let i = 0; i < 300; i++) lastRest = [rest(1, 2, 3), gone(1, 2, 3), zero(1, 2, 3)].join(" ");
say(lastRest);
const kept = (function () { Object.defineProperty(arguments, "length", { value: 1 }); return arguments; })(1, 2, 3);
say("kept", kept[0], kept[1], kept[2], Object.keys(kept), [...kept]);
const objLen = (function () { arguments.length = { valueOf() { return 2; } }; return arguments; })(1, 2, 3);
say("object", [...objLen], [].slice.call(objLen), [].concat(objLen).length, Math.max(...objLen));
const both = (function () { delete arguments.length; Object.defineProperty(arguments, 0, { get() { return "g"; }, configurable: true }); delete arguments[0]; const s = []; for (const v of arguments) s.push(v); return [s.length, 0 in arguments, 1 in arguments, [...arguments].length]; })(1, 2, 3);
say("both", both);
"##;

const EXPECTED: &str = r##"before true true 2 true 0,1,length,callee
delete true
after false false undefined false 0,1,callee
desc undefined false
child false undefined
proxy false undefined
inherited true 9 false
again true true 4 0,1,callee,length
sloppy-like false undefined 0
from Object.prototype true 3
accessor true 1 1
iterator true true
index false false 1
during f,1
during f,1,2
during f,1,2,3
during f,1,2,3,4,,
during f,1,2,3,4
during f,1,2
1/2,3 undefined/ undefined//undefined
kept 1 2 3 0,1,2 1
object 1,2 1,2 1 2
both 0,false,true,0"##;

#[test]
fn arguments_length_in_loops_answer_as_node() {
    let out = zipp_vm::run(PROGRAM).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let got: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    for (i, want) in EXPECTED.lines().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(want), "line {i}");
    }
    assert_eq!(got.len(), EXPECTED.lines().count());
}

#[test]
fn arguments_length_in_loops_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no helper thread", "ZIPP_NO_OPT_THREAD", "1"),
        ("general entry", "ZIPP_NO_ARGS_COUNT_ENTRY", "1"),
        ("verify barriers", "ZIPP_NURSERY_VERIFY", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["arguments_length_in_loops_answer_as_node", "--exact", "--nocapture"])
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
