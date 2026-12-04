//! A compile error thrown by code compiled at run time (`eval`, indirect
//! `eval`, `Function`, dynamic `import()`) is a `SyntaxError` (or the
//! `RangeError` of nesting past the limit) whose message does not begin with
//! the name of an error. Before `Thrown::from_compile_error`, compiler errors
//! that already named their kind (an invalid regular expression literal,
//! `import.meta` outside a module, a strict-mode early error, an undeclared
//! private name) were prefixed again, so `eval("/(/")` threw a `SyntaxError`
//! whose message began `"SyntaxError: "` and `String(e)` named it twice.
//!
//! Verified against Node 24's answers for the same script.

const SCRIPT: &str = r##"
var out = [];
function probe(f) {
  try { f(); return "no error"; } catch (e) {
    var named = /^(Syntax|Range|Type|Reference)Error\b/.test(e.message);
    var twice = /Error: \w*Error: /.test(String(e));
    return e.constructor.name
      + (e.name === e.constructor.name ? "" : " name=" + e.name)
      + (named ? " MESSAGE NAMES AN ERROR" : "")
      + (twice ? " NAMED TWICE" : "");
  }
}
function t(src) { out.push(probe(function () { eval(src); })); }
function ti(src) { out.push(probe(function () { (0, eval)(src); })); }
function tf(src) { out.push(probe(function () { new Function(src); })); }
function say(tag) { console.log(tag + ": " + out.join(" | ")); out.length = 0; }

t("/(/"); t("/a/gg"); t("/[b-a]/"); t("/(?<n>a)(?<n>b)/"); t("/\\p{Nope}/u"); t("/a**/");
say("regular expression literals");

t("1 +"); t("let x; let x;"); t("break;"); t("({a:1} = 1)"); t("0++"); t("x = 08n"); t("a => { return"); t("'unterminated");
say("the parser's errors");

t("'use strict'; with (a) {}");
t("'use strict'; function f(a, a) {}");
t("'use strict'; var let = 1;");
t("'use strict'; delete x;");
t("'use strict'; arguments = 1;");
t("'use strict'; var eval;");
t("import.meta");
t("class A { m() { this.#x; } }");
t("function* g(a = yield) {}");
t("async function f(a = await 1) {}");
t("class A { x = arguments; }");
t("super.x");
t("class A extends B { constructor() { super(); } } class A {}");
t("label: label: ;");
t("continue nowhere;");
t("export var a;");
t("import a from 'b';");
t("({ a, ...b, c } = {})");
t("for (let x of [], []) ;");
say("the compiler's errors");

ti("/(/"); ti("'use strict'; with (a) {}"); ti("import.meta"); ti("1 +"); ti("new.target");
say("an indirect eval");

tf("/(/"); tf("'use strict'; with (a) {}"); tf("import.meta"); tf("1 +"); tf("return /a/gg"); tf("'use strict'; var eval;");
out.push(probe(function () { new Function("a", "a", "'use strict';"); }));
out.push(probe(function () { new Function("...a, b", ""); }));
say("Function");

function text(f) {
  try { f(); return "no error"; } catch (e) {
    return String(e) === e.name + ": " + e.message && e.message.length > 0 && !/^(Syntax|Range)Error\b/.test(e.message)
      ? "name: message"
      : "OTHER " + String(e);
  }
}
out.push(text(function () { eval("/(/"); }));
out.push(text(function () { eval("import.meta"); }));
out.push(text(function () { eval("1 +"); }));
out.push(text(function () { new Function("/a/gg"); }));
out.push(text(function () { (0, eval)("'use strict'; with (a) {}"); }));
out.push(text(function () { new Function("a", "a", "'use strict';"); }));
say("String(error)");

var deep = ""; for (var i = 0; i < 100000; i++) deep += "(";
out.push(probe(function () { eval(deep); }));
out.push(probe(function () { new Function(deep); }));
say("nesting past the limit");
"##;

fn script_lines() -> Vec<String> {
    let out = std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || zipp_vm::run(SCRIPT))
        .expect("spawn")
        .join()
        .expect("join")
        .expect("the script compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn eval_compile_error_answers() {
    // The hardened profile reports source nesting past its budget as a
    // SyntaxError; the default profile reports a RangeError, as Node does.
    let nesting = if cfg!(feature = "safe-sandbox") {
        "nesting past the limit: SyntaxError | SyntaxError"
    } else {
        "nesting past the limit: RangeError | RangeError"
    };
    let expected: &[&str] = &[
        "regular expression literals: SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError",
        "the parser's errors: SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError",
        "the compiler's errors: SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError",
        "an indirect eval: SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError",
        "Function: SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError | SyntaxError",
        "String(error): name: message | name: message | name: message | name: message | name: message | name: message",
        nesting,
    ];
    let got = script_lines();
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

#[test]
fn eval_compile_error_in_dynamic_import() {
    let dir = std::env::temp_dir().join(format!("zipp eval compile error {}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create module dir");
    std::fs::write(dir.join("bad_rx.mjs"), "export const r = /(/;\n").expect("write bad_rx.mjs");
    std::fs::write(dir.join("bad_priv.mjs"), "class A { m() { this.#x; } }\n").expect("write bad_priv.mjs");
    std::fs::write(
        dir.join("main.mjs"),
        r##"
for (const spec of ["./bad_rx.mjs", "./bad_priv.mjs"]) {
  try {
    await import(spec);
    console.log(spec + ": no error");
  } catch (e) {
    const named = /^(Syntax|Range|Type|Reference)Error\b/.test(e.message);
    const twice = /Error: \w*Error: /.test(String(e));
    console.log(spec + ": " + e.constructor.name + (named ? " NAMED" : "") + (twice ? " TWICE" : ""));
  }
}
"##,
    )
    .expect("write main.mjs");
    let path = dir.join("main.mjs");
    let out = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || zipp_vm::run_module_file(&path, None))
        .expect("spawn")
        .join()
        .expect("join")
        .expect("module runs");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let lines: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    assert_eq!(
        lines,
        vec![
            "./bad_rx.mjs: SyntaxError".to_string(),
            "./bad_priv.mjs: SyntaxError".to_string(),
        ]
    );
}
