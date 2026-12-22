//! `x.apply(self, rest)` in a function whose rest parameter goes nowhere else:
//! compiled callers pass such a function its rest arguments as a token, not an
//! Array. Only the call itself may see the token: a program's own method named
//! `apply`, and the interpreter after a bail, must get the Array.
//!
//! Expected outputs are Node 24's.

const FORWARD: &str = r##""use strict";
const show = (v) => (Array.isArray(v) ? "[" + v.join() + "]" : typeof v + ":" + String(v));
const report = (name, turns, f) => {
  const seen = new Map();
  for (let r = 0; r < turns; r++) {
    const v = show(f(r));
    seen.set(v, (seen.get(v) || 0) + 1);
  }
  console.log(name, [...seen].map((x) => x.join(" x")).join(" "));
};

// Methods of the program's own named `apply`, small enough to inline.
class Echo { apply(self, args) { return args; } }
class Sub extends Echo {}
class Count { constructor(k) { this.k = k; } apply(self, args) { return args.length * this.k + args[0]; } }
function Old() {}
Old.prototype.apply = function (self, args) { return args; };
const literal = { apply(self, args) { return args; } };
const add = function (a, b, c) { return a + b + c; };
const owned = Object.assign(() => 1, { apply: (self, args) => args });

const only = (x) => function (...rest) { return x.apply(this, rest); };
const after = (x) => function (first, ...rest) { return x.apply(first, rest); };
const all = (list) => function (...rest) {
  let out = "";
  for (let i = 0; i < list.length; i++) out += show(list[i].apply(this, rest)) + ";";
  return out;
};
for (const [name, x] of Object.entries({ echo: new Echo(), sub: new Sub(), old: new Old(), literal, add, owned })) {
  const f = only(x), g = after(x);
  report("only." + name, 2000, () => f(5, 6, 7));
  report("after." + name, 2000, () => g(5, 6, 7, 8));
}
const counts = all([new Count(1), new Count(2)]);
report("counts", 2000, () => counts(5, 6, 7));
const mixed = all([add, new Echo(), owned, add]);
report("mixed", 2000, () => mixed(5, 6, 7));

// The array is one array, however many calls take it.
const kept = [];
const keep = { apply(self, args) { kept.push(args); return args.length; } };
const twice = (function (x, y) { return function (...rest) { return x.apply(this, rest) + y.apply(this, rest); }; })(keep, keep);
report("identity", 2000, () => {
  kept.length = 0;
  const n = twice(1, 2);
  return n === 4 && kept[0] === kept[1] && show(kept[0]);
});
"##;

const LATER_CALL: &str = r##""use strict";
const show = (v) => (Array.isArray(v) ? "[" + v.join() + "]" : typeof v + ":" + String(v));
// `rest` is empty and a later call's second argument is a plain 0. Its inlined
// callee then changes, so the body is left at that call.
class One { two(a, b) { return b; } }
class Two { two(a, b) { return b; } }
const none = function () { return 1; };
function later(o, ...rest) {
  none.apply(null, rest);
  return o.two(1, 0);
}
const one = new One(), two = new Two(), other = { two(a, b) { return b; } };
const seen = new Map();
for (let r = 0; r < 4000; r++) {
  const v = show(later(r < 3000 ? one : r % 3 ? two : other));
  seen.set(v, (seen.get(v) || 0) + 1);
}
console.log("later", [...seen].map((x) => x.join(" x")).join(" "));
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"));
    assert_eq!(out.error, None, "{:?}", out.errput);
    out.output
}

#[test]
fn forwarded_rest_answers_as_node() {
    let expected: &[&str] = &[
        "only.echo [5,6,7] x2000",
        "after.echo [6,7,8] x2000",
        "only.sub [5,6,7] x2000",
        "after.sub [6,7,8] x2000",
        "only.old [5,6,7] x2000",
        "after.old [6,7,8] x2000",
        "only.literal [5,6,7] x2000",
        "after.literal [6,7,8] x2000",
        "only.add number:18 x2000",
        "after.add number:21 x2000",
        "only.owned [5,6,7] x2000",
        "after.owned [6,7,8] x2000",
        "counts string:number:8;number:11; x2000",
        "mixed string:number:18;[5,6,7];[5,6,7];number:18; x2000",
        "identity string:[1,2] x2000",
    ];
    assert_eq!(run_ok(FORWARD), expected);
}

/// The token of an empty rest parameter has the bits of the int 0.
#[test]
fn later_call_arguments_answer_as_node() {
    assert_eq!(run_ok(LATER_CALL), ["later number:0 x4000"]);
}

#[test]
fn forwarded_rest_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("deopt1", "ZIPP_OPT_DEOPT_EVERY", "1"),
        ("deopt3", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("deopt5", "ZIPP_OPT_DEOPT_EVERY", "5"),
        ("deopt11", "ZIPP_OPT_DEOPT_EVERY", "11"),
        ("deopt29", "ZIPP_OPT_DEOPT_EVERY", "29"),
        ("deopt47", "ZIPP_OPT_DEOPT_EVERY", "47"),
        ("gc_stress", "ZIPP_GC_STRESS", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("_as_node")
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
