//! Self-recursive integer functions run on the integer tier, which leaves for
//! the interpreter when a value stops being an integer. The register holding
//! the callee must then hold the function, wherever in the call's set-up the
//! exit is.

fn run_ok(src: &str) -> Vec<String> {
    let src = format!("var log = (...a) => console.log(...a.map(String));\n{src}");
    zipp_vm::run(&src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn leaving_between_the_callee_and_the_call_keeps_the_callee() {
    let src = r##"
function test(name, warm, probe) {
  var r;
  try { for (var i = 0; i < 40; i++) warm(i); r = String(probe()); } catch (e) { r = String(e); }
  log(name + ": " + r);
}
function f1(a, b) { if (a <= 0) return b; return f1(a - 3, b + a); }
test("undefined", i => f1(5, i), () => f1(1));
function f2(a, b) { if (a <= 0) return b; return f2(a - 3, b + a); }
test("string", i => f2(5, i), () => f2(4, "x"));
function f3(a, b) { if (a <= 0) return b; return f3(a - 3, b + a); }
test("double", i => f3(5, i), () => f3(4, 1.5));
function f4(a, b) { if (a <= 0) return b; return f4(a - 3, b + a); }
test("sum overflow", i => f4(5, i), () => f4(4, 2147483647));
function f5(a, b) { if (a <= 0) return b; return 1 + f5(a - 3, b + a); }
test("not in tail position", i => f5(5, i), () => f5(4, "x"));
function f6(a, b) { if (a <= 0) return b; return f6(a - 3, b * 2); }
test("product overflow", i => f6(5, i), () => f6(9, 1073741824));
function f7(a, b) { return a <= 0 ? b : f7(a - 1, b - a); }
test("conditional", i => f7(5, i), () => f7(4));
function f8(n) { return n < 2 ? n : f8(n - 1) + f8(n - 2); }
test("two calls", i => f8(9), () => f8(9.5) + "," + f8("9"));
function f9(n, k) { if (n <= 1) return k; return f9(n - 1, n * k); }
test("factorial", i => f9(5, 1), () => f9(20, 1));
"##;
    assert_eq!(
        run_ok(src),
        [
            "undefined: NaN",
            "string: x41",
            "double: 6.5",
            "sum overflow: 2147483652",
            "not in tail position: 11x41",
            "product overflow: 8589934592",
            "conditional: NaN",
            "two calls: 61.5,34",
            "factorial: 2432902008176640000",
        ]
    );
}

#[test]
fn nested_self_calls_keep_the_outer_callee() {
    let src = r##"
function ack(m, n) { if (m === 0) return n + 1; if (n === 0) return ack(m - 1, 1); return ack(m - 1, ack(m, n - 1)); }
log(ack(3, 3));
function mc(n) { return n > 100 ? n - 10 : mc(mc(n + 11)); }
let h = 0; for (let i = 0; i < 100; i++) h += mc(i); log(h);
function tak(x, y, z) { return y >= x ? z : tak(tak(x - 1, y, z), tak(y - 1, z, x), tak(z - 1, x, y)); }
log(tak(12, 8, 4));
"##;
    assert_eq!(run_ok(src), ["61", "9100", "5"]);
}

#[test]
fn the_function_as_a_value_is_the_function() {
    let src = r##"
function f(n) { if (n === 0) return f; return f(n - 1); }
var bad = 0;
for (var i = 0; i < 40; i++) if (f(3) !== f) bad++;
function g(n) { if (n > 0) return g(n - 1); if (g) return 7; return 8; }
for (var i = 0; i < 40; i++) if (g(3) !== 7) bad++;
function h(n, x) { if (n > 0) return h(n - 1, x); return h === x ? 1 : 0; }
for (var i = 0; i < 40; i++) if (h(3, h) !== 1 || h(3, 5) !== 0) bad++;
log(bad);
"##;
    assert_eq!(run_ok(src), ["0"]);
}

#[test]
fn a_runaway_recursion_throws_once() {
    let src = r##"
function up(a) { if (a > 60) return a; return 1 + up(a - 1); }
function tail(a, n) { if (a > 60) return n; return tail(a - 1, n + 1); }
for (var i = 0; i < 600; i++) { up(61 + (i & 3)); tail(61 + (i & 3), 0); }
var caught = 0;
for (var i = 0; i < 20; i++) {
  try { up(5); } catch (e) { if (e instanceof RangeError) caught++; }
  try { tail(5, 0); } catch (e) { if (e instanceof RangeError) caught++; }
}
log(caught + " " + up(62) + " " + tail(62, 3));
function deep(a, n) { return a >= n ? 0 : 1 + deep(a + 1, n); }
var total = 0;
for (var i = 0; i < 50; i++) total += deep(0, 1500);
log(total);
"##;
    assert_eq!(run_ok(src), ["40 62 3", "75000"]);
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
