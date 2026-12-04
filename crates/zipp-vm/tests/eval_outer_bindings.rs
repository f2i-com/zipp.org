//! What code compiled at run time sees of the program that calls it, with
//! Node 24's answers (the script's are a true Script's: `vm.runInThisContext`).
//!
//! `MAIN` and `DEP` are two modules. A direct `eval` in a module's code
//! resolves its free names in that module's scope before the globals:
//!   reads            a `const`, `let`, `var`, function and class of the module
//!   imports          named, default and namespace imports, live
//!   writes           to a `let`, `var`, class and function binding; a `const`
//!                    and an import are a TypeError and keep their values
//!   nearer names     a local, a parameter and the eval's own declarations win
//!   code made by eval    an arrow, a nested eval, a function that evals
//!                    later, a class with computed keys, a method's eval
//!   not a direct eval    an indirect eval and `Function` see only globals
//!   another module   an eval in the other module sees that module's scope
//!   before its declaration   a ReferenceError; a hoisted `var` and function
//!   hot              evals in loops, with the module's own code reading and
//!                    writing the same binding between them
//!
//! `SCRIPT` is a script with top-level `const`s:
//!   a const is not assigned   by a direct eval, an indirect one, `Function`,
//!                    an update, a compound assignment, an arrow the eval
//!                    made, destructuring, or a `for-of` head
//!   the rest is as it was     `let` and `var` are assigned and read
//!   a nearer binding of the name is   a local, parameter, the eval's own
//!                    `let`/`var`/parameter/catch parameter, a `with` object
//!   only when it runs   an assignment that is not reached throws nothing
//!   before its declaration   the ReferenceError first, then the TypeError

const DEP: &str = r##"
export const dep = 'dep-value';
export let counter = 0;
export function bump() { counter++; }
export default function dflt() { return 'default'; }
const hidden = 'only in dep';
export function peek(src) { return eval(src); }
export function peekLater() { return (s) => eval(s); }
"##;

const MAIN: &str = r##"
import dflt, { dep, counter, bump, peek, peekLater } from './dep.mjs';
import * as ns from './dep.mjs';
const k = (s) => s + '!';
let n = 5;
var v = 'var';
function decl() { return 'decl'; }
class Cls { static tag = 'cls'; static viaEval() { return eval("k('static') + Cls.tag"); } viaEval() { return eval("n + decl()"); } }
class Spare {}
const out = [];
const t = (f) => { try { out.push(String(f())); } catch (e) { out.push(e.constructor.name); } };
const say = (tag) => { console.log(tag + ': ' + out.join(' | ')); out.length = 0; };

t(() => eval("k('a')")); t(() => eval("n + 1")); t(() => eval("v")); t(() => eval("decl()")); t(() => eval("Cls.tag"));
t(() => eval("typeof k + typeof missing")); t(() => eval("this"));
say('reads');

t(() => eval("dep")); t(() => { bump(); return eval("counter"); }); t(() => eval("dflt()")); t(() => eval("ns.dep + Object.keys(ns).length"));
t(() => { bump(); return eval("counter + ns.counter"); });
say('imports');

t(() => { eval("n = 9"); return n; }); t(() => { n = 20; return eval("n"); }); t(() => { eval("v += '+'; n++"); return v + n; });
t(() => eval("k = 1")); t(() => eval("dep = 1")); t(() => eval("counter++")); t(() => eval("ns = 1")); t(() => typeof k + dep + counter);
t(() => { eval("Spare = null"); return Spare; }); t(() => { eval("decl = () => 'again'"); return decl(); });
say('writes');

t(() => { const j = 2; return eval("j + n"); }); t(() => { const n = 'shadow'; return eval("n"); }); t(() => ((n) => eval("n"))('param'));
t(() => eval("let n = 1; n")); t(() => eval("var n = 2; n")); t(() => eval("const k = 3; k")); t(() => eval("function decl() { return 'inner'; } decl()"));
t(() => n + typeof k + decl());
say('nearer names');

t(() => eval("(() => k('b'))")()); t(() => eval("eval('n')")); t(() => eval("(s) => eval(s)")("k('later')"));
t(() => eval("(class F { static [k('a')]() {} static get [k('g')]() { return n; } })")['g!']);
t(() => eval("(function () { return eval('decl()') + n; })")()); t(() => Cls.viaEval()); t(() => new Cls().viaEval());
say('code made by eval');

t(() => (0, eval)("typeof k + typeof n + typeof dep")); t(() => new Function("return typeof k + typeof decl")());
t(() => { const e = eval; return e("typeof v"); }); t(() => globalThis.k === undefined);
say('not a direct eval');

t(() => peek("dep + hidden")); t(() => peek("typeof k + typeof n")); t(() => peek("counter")); t(() => peekLater()("hidden + typeof dflt"));
t(() => peek("counter = 5")); t(() => { peek("bump()"); return counter; });
say('another module');

t(() => eval("later")); t(() => eval("typeof laterVar + laterFn()"));
const later = 1; var laterVar = 2; function laterFn() { return 'hoisted'; }
t(() => eval("later"));
say('before its declaration');

let hot = 0, sum = 0;
function read() { return hot; }
for (let i = 0; i < 3000; i++) { eval("hot = hot + 1"); sum += read() + eval("hot"); if (i % 1000 === 999) hot = hot * 2; }
t(() => hot + ' ' + sum);
function inLoop(i) { return eval("n + i"); }
let s2 = 0; n = 1;
for (let i = 0; i < 3000; i++) { s2 += inLoop(i); if (i === 1500) n = 2; }
t(() => s2);
say('hot');
"##;

const SCRIPT: &str = r##"
const k = 1; let n = 5; var v = 9; const obj = { k: 0 };
const out = [];
const t = (f) => { try { out.push(String(f())); } catch (e) { out.push(e.constructor.name); } };
const say = (tag) => { console.log(tag + ': ' + out.join(' | ')); out.length = 0; };

t(() => eval("k = 2")); t(() => (0, eval)("k = 3")); t(() => new Function("k = 4")()); t(() => eval("k++")); t(() => eval("k += 1"));
t(() => eval("(() => { k = 5; })")()); t(() => eval("[k] = [6]")); t(() => eval("({ k } = { k: 7 })")); t(() => eval("for (k of [8]) {}"));
t(() => k);
say('a const is not assigned');

t(() => eval("n = 6")); t(() => (0, eval)("n = n + 1")); t(() => new Function("return ++n")()); t(() => eval("v = 10")); t(() => n + ' ' + v);
t(() => eval("k + n")); t(() => eval("typeof k")); t(() => new Function("return k")());
say('the rest is as it was');

t(() => { const k = 'local'; return eval("k"); }); t(() => { let k = 0; eval("k = 3"); return k; });
t(() => ((k) => { eval("k = 'param'"); return k; })(0)); t(() => { 'use strict'; let k = 1; eval("k = 4"); return k; });
t(() => eval("let k = 2; k = 3; k")); t(() => (0, eval)("{ let k = 2; k = 3; k }")); t(() => new Function("let k = 5; k = 6; return k")());
t(() => new Function("k", "k = 7; return k")(0)); t(() => eval("with (obj) { k = 9 } obj.k")); t(() => eval("(function (k) { k = 1; return k; })(0)"));
t(() => { function inner() { var k; eval("k = 11"); return k; } return inner(); });
t(() => { function sloppy() { eval("var k = 12"); return k; } return sloppy(); });
t(() => eval("try { throw 1 } catch (k) { k = 13; k }")); t(() => eval("class Q { static k = 14; static f() { return Q.k; } } Q.f()"));
t(() => k);
say('a nearer binding of the name is');

t(() => eval("if (false) k = 1; 'not run'")); t(() => eval("(() => { if (n < 0) k = 1; return 'not run'; })")());
t(() => { const f = new Function("flag", "if (flag) k = 1; return 'made'"); return f(false) + f.length; });
t(() => { const f = new Function("flag", "if (flag) k = 1; return 'made'"); try { f(true); } catch (e) { return e.constructor.name; } });
say('only when it runs');

t(() => { soon = 2; }); t(() => eval("soon = 3")); t(() => { (function () { soon = 5; })(); }); t(() => eval("soon"));
const soon = 1;
t(() => eval("soon = 2")); t(() => new Function("soon = 4")()); t(() => soon);
say('before its declaration');
"##;

fn module_lines() -> Vec<String> {
    let dir = std::env::temp_dir().join(format!("zipp eval outer bindings {}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create the module directory");
    std::fs::write(dir.join("dep.mjs"), DEP).expect("write dep.mjs");
    std::fs::write(dir.join("main.mjs"), MAIN).expect("write main.mjs");
    let path = dir.join("main.mjs");
    let out = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || zipp_vm::run_module_file(&path, None))
        .expect("spawn")
        .join()
        .expect("join")
        .expect("the module runs");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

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

fn same(got: &[String], expected: &[&str], how: &str) {
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "{how}, line {i}");
    }
    assert_eq!(got.len(), expected.len(), "{how}");
}

#[test]
fn eval_outer_bindings_answer_in_a_module() {
    let expected: &[&str] = &[
        r##"reads: a! | 6 | var | decl | cls | functionundefined | undefined"##,
        r##"imports: dep-value | 1 | default | dep-value6 | 4"##,
        r##"writes: 9 | 20 | var+21 | TypeError | TypeError | TypeError | TypeError | functiondep-value2 | null | again"##,
        r##"nearer names: 23 | shadow | param | 1 | 2 | 3 | inner | 21functionagain"##,
        r##"code made by eval: b! | 21 | later! | 21 | again21 | static!cls | 21again"##,
        r##"not a direct eval: undefinedundefinedundefined | undefinedundefined | undefined | true"##,
        r##"another module: dep-valueonly in dep | undefinedundefined | 2 | only in depfunction | 5 | 6"##,
        r##"before its declaration: ReferenceError | undefinedhoisted | 1"##,
        r##"hot: 14000 19003000 | 4502999"##,
    ];
    same(&module_lines(), expected, "module");
}

#[test]
fn eval_outer_bindings_answer_in_a_script() {
    let expected: &[&str] = &[
        r##"a const is not assigned: TypeError | TypeError | TypeError | TypeError | TypeError | TypeError | TypeError | TypeError | TypeError | 1"##,
        r##"the rest is as it was: 6 | 7 | 8 | 10 | 8 10 | 9 | number | 1"##,
        r##"a nearer binding of the name is: local | 3 | param | 4 | 3 | 3 | 6 | 7 | 9 | 1 | 11 | 12 | 13 | 14 | 1"##,
        r##"only when it runs: not run | not run | made1 | TypeError"##,
        r##"before its declaration: ReferenceError | ReferenceError | ReferenceError | ReferenceError | TypeError | TypeError | 1"##,
    ];
    same(&script_lines(), expected, "script");
}

/// The same answers with the JIT compiling at once, with no native code,
/// with a collection at every safe point, and without Tier O.
#[test]
fn eval_outer_bindings_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("no opt", "ZIPP_NO_OPT", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("eval_outer_bindings_answer")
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
