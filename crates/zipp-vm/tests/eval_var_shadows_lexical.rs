//! A sloppy direct eval's `var` is a binding of the function that called it,
//! nearer than the program's own `let`, `const` or class of that name, and a
//! top-level lexical binding cannot be assigned before its declaration by
//! any code. With Node 24's answers for the script run as a Script
//! (`vm.runInThisContext`), except the one line noted.
//!
//!   before its declaration   a read, a `typeof` and an assignment (including
//!                    a hoisted function declared after a top-level `const`
//!                    and destructuring/loop writes) are ReferenceErrors: from
//!                    the program's own code, from a function that holds an
//!                    eval, from an eval's code, an indirect eval and
//!                    `Function` (an `eval("x = 1")` before `let x`
//!                    initialized the binding)
//!   ... shadowed     unless an eval's `var` of the name is nearer
//!   an eval's var is nearer   `const k = 1; function f() { eval("var k");
//!                    k = 2; }` writes the var (it threw the TypeError of
//!                    the const, and wrote a top-level `let`); `typeof` reads
//!                    the var; the program's bindings keep their values
//!   every kind of assignment   compound, logical, update, destructuring,
//!                    `for-in` and `for-of` heads, `delete`
//!   from functions inside and around   closures, arrows, strict functions
//!                    and strict direct evals (both writing an outer eval
//!                    `var` and keeping their own `var`s local), generators
//!                    and a `with` inside the function that evals
//!   no var of the name   the program's binding as before: a const is a
//!                    TypeError, a `let` is written; a strict eval's `var`
//!                    is its own; a var deleted or not yet declared is none
//!   eval's own lexicals   an assignment before a `let`, `const` or `class`
//!                    in an eval's own body is a ReferenceError, and a
//!                    forward-captured `const` throws ReferenceError before
//!                    its declaration and TypeError after
//!   the target is found first   an assignment's target is resolved before
//!                    its right side runs (ECMA-262 13.15.2), so an eval
//!                    there that declares the name does not move the store.
//!                    V8 looks again after the right side and answers
//!                    `undefined | 9 | 50`.
//!   hot              the same in loops, compiled

const SCRIPT: &str = r##"
const out = [];
function t(f) { try { out.push(String(f())); } catch (e) { out.push(e.constructor.name); } }
function say(tag) { console.log(tag + ": " + out.join(" | ")); out.length = 0; }

// Before the declarations below: a read, a typeof and an assignment are ReferenceErrors, from the
// program's own code, from a function that holds an eval, and from code compiled at run time.
t(function () { return late; }); t(function () { return typeof late; }); t(function () { late = 2; }); t(function () { lateConst = 2; });
t(function () { eval(""); return late; }); t(function () { eval(""); return typeof late; }); t(function () { eval(""); late = 2; });
t(function () { eval(""); lateConst = 2; }); t(function () { eval(""); late += 1; }); t(function () { eval(""); return LateClass; });
t(function () { return eval("late"); }); t(function () { return eval("typeof late"); }); t(function () { return eval("late = 2"); });
t(function () { return eval("lateConst = 2"); }); t(function () { return eval("late += 1"); }); t(function () { return eval("LateClass = 1"); });
t(function () { return eval("typeof lateConst"); }); t(function () { return new Function("return late")(); });
t(function () { return new Function("late = 3")(); }); t(function () { return (0, eval)("late"); }); t(function () { return (0, eval)("late = 4"); });
t(function () { return writeLateConstAfter(); }); t(function () { eval("[lateConst] = [2]"); }); t(function () { eval("for (lateConst of [2]) {}"); });
t(function () { return eval("'use strict'; late = 2"); }); t(function () { return eval("'use strict'; lateConst = 2"); });
say("before its declaration");
// ... unless an eval's var of the name is nearer.
t(function () { eval("var late = 'var'"); late += "!"; return typeof late + " " + late; });
t(function () { eval("var lateConst = 1"); lateConst++; return lateConst; });
t(function () { eval("var LateClass = 5"); return typeof LateClass; });
say("before its declaration, shadowed");
let late = 1;
const lateConst = 3;
class LateClass {}
function writeLateConstAfter() { lateConst = 2; }
t(function () { return late + " " + lateConst + " " + typeof LateClass; });
say("declared");

const k = 1;
let l = 1;
var v = 1;
class C { static tag() { return "top"; } }

t(function () { eval("var k"); k = 2; return typeof k + " " + k; }); t(function () { eval("var k = 5"); k += 1; return k; });
t(function () { eval("var l = 7"); l++; return l; }); t(function () { eval("var v = 9"); v++; return v; });
t(function () { eval("var k = 'inner'"); return k; }); t(function () { eval("var k = function () {}"); return typeof k; });
t(function () { eval("function k() { return 3; }"); return k(); }); t(function () { eval("var C = 4"); C++; return C; });
t(function () { eval("function C() { return 'inner'; }"); return C(); });
t(function () { return k + " " + l + " " + v + " " + C.tag(); });
say("an eval's var is nearer than the program's binding");

t(function () { eval("var k = 1"); k += 4; k *= 3; return k; }); t(function () { eval("var k = 0, l = null"); k ||= 21; l ??= 22; k &&= k + 1; return k + " " + l; });
t(function () { eval("var l = 1"); return ++l + l++ + l; }); t(function () { eval("var k"); [k] = [61]; return k; });
t(function () { eval("var k, l"); ({ k, l = 9 } = { k: 31 }); return k + " " + l; });
t(function () { eval("var k"); for (k in { z: 1 }) { } return k; }); t(function () { eval("var k"); var s = ""; for (k of [1, 2]) s += k; return s + k; });
t(function () { eval("var k = 30"); var before = k; var gone = delete k; return before + " " + gone + " " + k; });
t(function () { return k + " " + l; });
say("every kind of assignment");

t(function () { eval("var k = 10"); return (function () { return k; })(); }); t(function () { eval("var k = 10"); (function () { k = 11; })(); return k; });
t(function () { eval("var k = 20"); return (() => k + 1)(); }); t(function () { return (() => { eval("var k = 41"); k++; return k; })(); });
t(function () { eval("var k = 10"); (function () { "use strict"; k = 11; })(); return k; });
t(function () { eval("var k = 10"); return (function () { "use strict"; return typeof k + k; })(); });
t(function () { eval("var k = 10"); eval("'use strict'; k = 11"); return k; });
t(function () { eval("var k = 10"); eval("(function () { 'use strict'; k = 11; })()"); return k; });
t(function () { eval("var k = 10"); (function () { "use strict"; eval("k = 11"); })(); return k; });
t(function () { eval("var l = 10"); eval("'use strict'; l = 11"); return l; });
t(function () { eval("var u = 10"); (function () { "use strict"; u = 11; })(); return u; });
t(function () { eval("var u = 10"); eval("'use strict'; u = 11"); return u; });
t(function () { eval("var v = 10"); (function () { "use strict"; v = 11; })(); return v; });
t(function () { eval("var k = 10"); eval("'use strict'; var k = 99;"); return k; });
t(function () { eval("var k = 10"); (function () { "use strict"; eval("var k = 99;"); })(); return k; });
t(function () { eval("var k = 70"); function a() { function b() { k -= 1; return typeof k; } return b(); } return a() + " " + k; });
t(function () { function mid() { return (function () { eval("var k = 80"); k = k + 1; return k; })(); } return mid(); });
t(function () { function* g() { eval("var k = 100"); k++; yield k; } return g().next().value; });
t(function () { var o = { k: "with" }; eval("var k = 60"); with (o) { k += "!"; } return o.k + " " + k; });
t(function () { return k + " " + l + " " + v; });
say("from functions inside and around");

t(function () { eval(""); k = 3; return k; }); t(function () { eval(""); l = 3; return l; }); t(function () { eval(""); return typeof k + typeof l + typeof C; });
t(function () { eval("'use strict'; var k = 50"); return k; }); t(function () { eval("'use strict'; var k = 50"); k = 51; });
t(function () { var r = k; eval("var k = 40"); return r + " " + k; });
t(function (n) { if (n) eval("var k = 90"); k = 91; return k; }); t(function () { return (function (n) { if (n) eval("var k = 90"); k = 91; return k; })(true); });
t(function () { eval("var k = 110"); delete k; k = 111; }); t(function () { eval("var k = 1"); eval("var k = 2"); k = k * 10; return k; });
t(function () { return eval("var k = 1; k = 2; k += 3; k"); }); t(function () { eval("l = 50"); return l; }); t(function () { eval("k = 50"); });
t(function () { const k = "outer fn"; function inner() { eval("var k = 'inner fn'"); k += "!"; return k; } return inner() + " " + k; });
t(function () { return (function (k) { eval("var k"); k = 70; return k; })(1); });
t(function () { return k + " " + l; });
say("no var of the name, or not this function's");

t(function () { return eval("x = 1; let x;"); });
t(function () { return eval("x = 1; const x = 2;"); });
t(function () { return eval("C2 = 1; class C2 {}"); });
t(function () { return eval("'use strict'; x = 1; let x;"); });
t(function () { return eval("function f() { c = 2; } f(); const c = 1;"); });
t(function () { return eval("function f() { c = 2; } const c = 1; f();"); });
t(function () { return eval("let x = 1; x = 2; x"); });
t(function () { return eval("class C2 {} C2 = 2; C2"); });
say("eval's own lexicals");

// The target of an assignment is found before its right side runs (ECMA-262 13.15.2; V8 looks
// again after it): an eval there that declares the name does not move the store.
t(function () { k = eval("var k = 5; 9"); }); t(function () { l = eval("var l = 5; 9"); return l; }); t(function () { return l; });
say("the target is found first");

function hot(i) { eval("var k = " + i); k = k + 1; return k; }
function hotLet(i) { eval("var l = " + i); l += 2; return typeof l === "number" ? l : -1; }
function hotPlain(i) { eval(""); l = i; return l; }
var sum = 0;
for (var i = 0; i < 3000; i++) sum += hot(i) + hotLet(i) + hotPlain(i);
t(function () { return sum + " " + k + " " + l; });
say("hot");
"##;

fn script_lines() -> Vec<String> {
    let out = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || zipp_vm::run(SCRIPT))
        .expect("spawn")
        .join()
        .expect("join")
        .expect("the script compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn eval_var_shadows_lexical_answers() {
    let expected: &[&str] = &[
        r##"before its declaration: ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError"##,
        r##"before its declaration, shadowed: string var! | 2 | number"##,
        r##"declared: 1 3 function"##,
        r##"an eval's var is nearer than the program's binding: number 2 | 6 | 8 | 10 | inner | function | 3 | 5 | inner | 1 1 1 top"##,
        r##"every kind of assignment: 15 | 22 22 | 7 | 61 | 31 9 | z | 122 | 30 true 1 | 1 1"##,
        r##"from functions inside and around: 10 | 11 | 21 | 42 | 11 | number10 | 11 | 11 | 11 | 11 | 11 | 11 | 11 | 10 | 10 | number 69 | 81 | 101 | with! 60 | 1 1 1"##,
        r##"no var of the name, or not this function's: TypeError | 3 | numbernumberfunction | 1 | TypeError | 1 40 | TypeError | 91 | TypeError | 20 | 5 | 50 | TypeError | inner fn! outer fn | 70 | 1 50"##,
        r##"eval's own lexicals: ReferenceError | ReferenceError | ReferenceError | ReferenceError | ReferenceError | TypeError | 2 | 2"##,
        r##"the target is found first: TypeError | 5 | 9"##,
        r##"hot: 13504500 1 2999"##,
    ];
    let got = script_lines();
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with the JIT compiling at once, with no native code,
/// with a collection at every safe point, and without Tier O.
#[test]
fn eval_var_shadows_lexical_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("no opt", "ZIPP_NO_OPT", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("eval_var_shadows_lexical_answers")
            .arg("--exact")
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
