//! `unshift`, `push`, `shift`, `pop`, `splice`, `reverse` and `fill` on an
//! array whose `length` is not writable, and on frozen, sealed and
//! non-extensible ones: what is thrown, and what the array holds afterwards.
//!
//! `unshift` on an array with a fixed `length` threw before moving anything.
//! The steps move every element first (highest index down), write the
//! arguments, and only then set `length`, which is what throws: when the
//! moved elements still fit below the length (the array ends in holes) they
//! are moved and the arguments written before the TypeError. `shift` on such
//! an array leaves exactly that shape behind, so a `shift` then an `unshift`
//! differed from Node. `unshift` now takes the path that runs the steps, as
//! `pop`, `shift` and `splice` on a fixed length already did; `push` still
//! throws at once (its first write is at the length, which cannot be made).
//!
//! The expected lines are Node 24's; before the fix the three lines whose
//! arrays end in holes differ.
const PROGRAM: &str = r##"
function show(a) { var o = []; for (var i = 0; i < a.length; i++) o.push(i in a ? JSON.stringify(a[i]) : '<hole>'); return '[' + o.join(',') + '] ' + a.length; }
function attempt(f) { try { return String(f()); } catch (e) { return 'throws ' + e.constructor.name; } }
function fixed(v) { Object.defineProperty(v, 'length', { writable: false }); return v; }
var cases = [
  function () { var a = fixed(['l', 'm']); return attempt(function () { return a.unshift('U'); }) + ' ' + show(a); },
  function () { var a = fixed(['l', 'm']); a.shift; return attempt(function () { return a.unshift(); }) + ' ' + show(a); },
  function () { var a = fixed([]); return attempt(function () { return a.unshift('U'); }) + ' ' + show(a); },
  function () { var a = fixed(['l', , 'n']); return attempt(function () { return a.unshift('U', 'V'); }) + ' ' + show(a); },
  function () { var a = fixed([, 'm']); return attempt(function () { return a.unshift('U'); }) + ' ' + show(a); },
  function () { var a = fixed(['l', , ]); return attempt(function () { return a.unshift('U'); }) + ' ' + show(a); },
  function () { var a = fixed(['l', 'm', , , ]); return attempt(function () { return a.unshift('U', 'V'); }) + ' ' + show(a); },
  function () { var a = fixed(['l', 'm', , , ]); return attempt(function () { return a.unshift('U', 'V', 'W'); }) + ' ' + show(a); },
  function () { var a = fixed([, , ]); return attempt(function () { return a.unshift('U'); }) + ' ' + show(a); },
  function () { var a = fixed(['l', 'm']); return attempt(function () { return a.push('P'); }) + ' ' + show(a); },
  function () { var a = fixed(['l', 'm']); return attempt(function () { return a.push(); }) + ' ' + show(a); },
  function () { var a = fixed(['l', 'm']); return attempt(function () { return a.shift(); }) + ' ' + show(a); },
  function () { var a = fixed(['l', 'm']); return attempt(function () { return a.pop(); }) + ' ' + show(a); },
  function () { var a = fixed(['l', 'm', 'n']); return attempt(function () { return a.splice(1, 1); }) + ' ' + show(a); },
  function () { var a = fixed(['l', 'm', 'n']); return attempt(function () { return a.splice(1, 0, 'X'); }) + ' ' + show(a); },
  function () { var a = Object.freeze(['l', 'm']); return attempt(function () { return a.unshift('U'); }) + ' ' + show(a); },
  function () { var a = Object.freeze(['l', 'm']); return attempt(function () { return a.unshift(); }) + ' ' + show(a); },
  function () { var a = Object.seal(['l', 'm']); return attempt(function () { return a.unshift('U'); }) + ' ' + show(a); },
  function () { var a = Object.preventExtensions(['l', 'm']); return attempt(function () { return a.unshift('U'); }) + ' ' + show(a); },
  function () { var a = fixed(['l', 'm']); return attempt(function () { return a.reverse(); }) + ' ' + show(a); },
  function () { var a = fixed(['l', 'm']); return attempt(function () { return a.fill('F'); }) + ' ' + show(a); },
  // A `valueOf` that changes the array: `fill` sets each index up to the length it read first.
  function () { var a = [1, 2, 3, 4]; return attempt(function () { return a.fill('F', { valueOf: function () { a.length = 1; return 0; } }); }) + ' ' + show(a); },
  function () { var a = [1, 2, 3, 4]; return attempt(function () { return a.fill('F', 2, { valueOf: function () { a.length = 0; return 3; } }); }) + ' ' + show(a); },
  function () { var a = [1, 2, 3]; return attempt(function () { return a.fill('F', { valueOf: function () { Object.freeze(a); return 1; } }); }) + ' ' + show(a); },
  function () { var a = [1, 2]; return attempt(function () { return a.fill('F', { valueOf: function () { a.push(3); return 1; } }); }) + ' ' + show(a); },
];
for (var r = 0; r < 3; r++) var out = cases.map(function (c) { return c(); });
console.log(out.join('\n'));
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn array_fixed_length_mutators_answers_as_node() {
    let expected: &[&str] = &[
        r##"throws TypeError ["l","m"] 2"##,
        r##"throws TypeError ["l","m"] 2"##,
        r##"throws TypeError [] 0"##,
        r##"throws TypeError ["l",<hole>,"n"] 3"##,
        r##"throws TypeError [<hole>,"m"] 2"##,
        r##"throws TypeError ["U","l"] 2"##,
        r##"throws TypeError ["U","V","l","m"] 4"##,
        r##"throws TypeError ["l","m",<hole>,<hole>] 4"##,
        r##"throws TypeError ["U",<hole>] 2"##,
        r##"throws TypeError ["l","m"] 2"##,
        r##"throws TypeError ["l","m"] 2"##,
        r##"throws TypeError ["m",<hole>] 2"##,
        r##"throws TypeError ["l",<hole>] 2"##,
        r##"throws TypeError ["l","n",<hole>] 3"##,
        r##"throws TypeError ["l","m","n"] 3"##,
        r##"throws TypeError ["l","m"] 2"##,
        r##"throws TypeError ["l","m"] 2"##,
        r##"throws TypeError ["l","m"] 2"##,
        r##"throws TypeError ["l","m"] 2"##,
        r##"m,l ["m","l"] 2"##,
        r##"F,F ["F","F"] 2"##,
        r##"F,F,F,F ["F","F","F","F"] 4"##,
        r##",,F [<hole>,<hole>,"F"] 3"##,
        r##"throws TypeError [1,2,3] 3"##,
        r##"1,F,3 [1,"F",3] 3"##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

#[test]
fn array_fixed_length_mutators_answers_with_inherited_indices() {
    let got = run_ok(
        r#"
        "use strict";
        function push(a, value) { return a.push(value); }
        for (let i = 0; i < 400; i++) push([], i);
        const own = (a) => Object.prototype.hasOwnProperty.call(a, "1");
        const proto = Object.create(Array.prototype);
        Object.defineProperty(proto, "1", {set(v) { console.log("set", v, this[0], this.length); }});
        const make = () => Object.setPrototypeOf([4], proto);
        const a = make();
        console.log(push(a, 7), own(a));
        const b = make();
        console.log(b.unshift(8), own(b), b[0]);
        const c = make();
        c.splice(1, 0, 9);
        console.log(c.length, own(c));
        const d = make();
        Object.defineProperty(d, "length", {writable: false});
        try { Array.prototype.push.call(d, 10); } catch (e) { console.log("fixed", e instanceof TypeError, d.length); }
        const readOnly = Object.create(Array.prototype);
        Object.defineProperty(readOnly, "1", {value: 17, writable: false});
        const e = Object.setPrototypeOf([4], readOnly);
        try { push(e, 11); } catch (err) { console.log("readonly", err instanceof TypeError, e.length, own(e)); }
        const f = [4];
        Object.setPrototypeOf(f, new Proxy(proto, {
            set(t, k, v, receiver) { console.log("trap", k, v, receiver === f); return true; }
        }));
        console.log(f.push(12, 13), own(f));
        let log = "";
        const proxy = new Proxy([], {set(t, k, v) { log += k + ","; t[k] = v; return true; }});
        console.log(push(proxy, 14), log, proxy[0]);
        "#,
    );
    assert_eq!(
        got,
        [
            "set 7 4 1",
            "2 false",
            "set 4 4 1",
            "2 false 8",
            "set 9 4 1",
            "2 false",
            "set 10 4 1",
            "fixed true 1",
            "readonly true 1 false",
            "trap 1 12 true",
            "trap 2 13 true",
            "3 false",
            "1 0,length, 14",
        ]
    );
}

/// The same answers with the JIT compiling at once, with no native code, with
/// Tier O leaving its code at every third guard, with a collection at every
/// safe point, and with each switch below.
#[test]
fn array_fixed_length_mutators_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("no direct", "ZIPP_NO_ARR_MUTATE_DIRECT", "1"),
        ("no lane", "ZIPP_NO_ARR_MUTATE_LANE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("array_fixed_length_mutators_answers")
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
