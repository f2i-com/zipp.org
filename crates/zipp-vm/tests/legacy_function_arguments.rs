//! `f.arguments` and `f.caller` read the frame of a running sloppy function,
//! so a program that reads them keeps its functions on real frames, compiled
//! or not, whatever name or spelling the read goes through.

fn run_ok(src: &str) -> Vec<String> {
    let src = format!("var log = (...a) => console.log(...a.map(String));\n{src}");
    zipp_vm::run(&src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn a_helper_reads_the_running_functions_arguments() {
    let src = r##"
function count(q) { return q ? q.length : -1; }
function h1() { return count(f1.arguments); } function f1(a) { return h1(); }
function h2() { return count(f2["arguments"]); } function f2(a) { return h2(); }
function h3(f) { return count(f["argu" + "ments"]); } function f3(a) { return h3(f3); }
function h4({ arguments: q }) { return count(q); } function f4(a) { return h4(f4); }
function h5(f) { return count(Reflect.get(f, "arguments")); } function f5(a) { return h5(f5); }
function f6(a) { return [1].map(function () { return count(f6.arguments); })[0]; }
function h7(f) { return f.caller === f7 ? 2 : 3; } function f7(a) { return h7(h7); }
function f8(a) { var x = f8.arguments; return x ? x[0] : -1; }
function f9(n, a) { return n > 0 ? f9(n - 1, a) : count(f9.arguments); }
var last;
for (var i = 0; i < 1500; i++) {
  var s = [f1(0, 1), f2(0, 1), f3(0, 1), f4(0, 1), f5(0, 1), f6(0, 1), f7(0), f8(5), f9(3, 1, 2)].join(" ");
  if (s !== last) { log(i + ": " + s); last = s; }
}
"##;
    assert_eq!(run_ok(src), ["0: 2 2 2 2 2 2 2 5 2"]);
}

#[test]
fn the_object_is_an_arguments_object_whatever_the_function_uses_of_it() {
    let src = r##"
function peek(f) { return f.arguments; }
function show(x) { return Object.prototype.toString.call(x) + [].map.call(x, v => typeof v + ":" + String(v)); }
function length_only(a) { var n = arguments.length; return show(peek(length_only)) + n; }
function in_an_arrow() { var g = () => arguments[0]; return show(peek(in_an_arrow)) + g(); }
function named(a) { return show(peek(named)); }
function captured(a, b) { var g = () => a; return show(peek(captured)) + g(); }
function written(a, b) { var g = () => { b = b; }; g(); return show(peek(written)); }
function rebound(a) { arguments = 5; return show(peek(rebound)); }
function rest(a, ...r) { return show(peek(rest)); }
function defaults(a = 4) { var g = () => a; return show(peek(defaults)) + g(); }
for (var i = 0; i < 3; i++) {
  var out = [length_only(1, 2, 3), in_an_arrow(1, 2), named(1, 2), captured(1, 2), written(1, 2), rest(1, 2, 3), defaults(3)];
  if (i === 2) out.forEach(x => log(x));
}
log(peek(named) === null);
"##;
    assert_eq!(
        run_ok(src),
        [
            "[object Arguments]number:1,number:2,number:33",
            "[object Arguments]number:1,number:21",
            "[object Arguments]number:1,number:2",
            "[object Arguments]number:1,number:21",
            "[object Arguments]number:1,number:2",
            "[object Arguments]number:1,number:2,number:3",
            "[object Arguments]number:33",
            "true",
        ]
    );
}

#[test]
fn a_property_of_that_name_costs_nothing_and_a_function_read_is_safe_later() {
    // `node.arguments` on an ordinary object is no such read; the first real
    // one comes after everything has been compiled.
    let src = r##"
function callee(n) { return n.arguments.length + n.caller; }
function outer(a, b) { return callee({ arguments: [a, b], caller: a }); }
var t = 0; for (var i = 0; i < 5000; i++) t += outer(1, 2);
log(t);
function peek() { return outer2.arguments; }
function outer2(a, b) { return on ? peek() : a + b; }
var on = false; for (var i = 0; i < 5000; i++) t += outer2(1, 2);
on = true; outer2(1, 2);
log(outer2(1, 2, 3).length + " " + outer2(7)[0] + " " + t);
"##;
    assert_eq!(run_ok(src), ["15000", "3 7 30000"]);
}

#[test]
fn every_mode_agrees() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, var, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("no_jit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "7"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["--skip", "every_mode_agrees"])
            .env(var, value)
            .output()
            .expect("spawn mode child");
        assert!(out.status.success(), "{name} mode failed:\n{}", String::from_utf8_lossy(&out.stdout));
    }
}
