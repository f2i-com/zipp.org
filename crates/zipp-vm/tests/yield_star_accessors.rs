//! A `for-of` over a generator that delegates with `yield*` reads `done` and
//! `value` of the inner iterator's own result object. Accessors there run
//! code, compiled or not, after the generator's frame is gone.

fn run_ok(src: &str) -> Vec<String> {
    let src = format!("var log = (...a) => console.log(...a.map(String));\n{src}");
    zipp_vm::run(&src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn the_loop_goes_on_from_where_it_was() {
    let src = r##"
function lazy(d) {
  var o = {};
  for (let k of Reflect.ownKeys(d)) Object.defineProperty(o, k, { get: () => { var r = d[k](); return r; }, enumerable: true, configurable: true });
  return o;
}
function items(values) {
  var n = 0;
  return { [Symbol.iterator]: () => ({ next: () => { var m = n++; return lazy({ done: () => m >= values.length, value: () => m < values.length ? values[m]() : undefined }); } }) };
}
function* g() { yield* items([() => "one", () => "two"]); }
function f() { var r = []; for (var y of g()) r.push(y); return r.join(); }
var last;
for (var i = 0; i < 1500; i++) { var s = f(); if (s !== last) { log(i + " " + s); last = s; } }
var top = []; for (var y of g()) top.push(y); log(top.join());
top = []; for (var y of g()) top.push(y); log(top.join());
"##;
    assert_eq!(run_ok(src), ["0 one,two", "one,two", "one,two"]);
}

#[test]
fn value_is_read_only_while_not_done() {
    let src = r##"
var L = [];
function it() {
  var n = 0;
  return { [Symbol.iterator]() { return { next() { n++; var m = n, d = 0; return { get done() { L.push("done" + m); return ++d > 1 && m === 2; }, get value() { L.push("value" + m); return m; } }; } }; } };
}
function* g() { yield* it(); }
for (var y of g()) L.push(y);
log(L.join()); L = [];
function f() { var s = 0; for (var y of g()) s += y; return s; }
log(f() + " " + L.join());
"##;
    assert_eq!(
        run_ok(src),
        ["done1,done1,value1,1,done2,done2", "1 done1,done1,value1,done2,done2"]
    );
}

#[test]
fn every_nested_delegation_reads_done() {
    let src = r##"
var L = [];
function it(at) {
  var n = 0;
  return { [Symbol.iterator]() { return { next() { n++; var m = n, d = 0; return { get done() { L.push("done" + m); return m === 2 && ++d >= at; }, get value() { L.push("value" + m); return m; } }; } }; } };
}
function* one(at) { L.push("one " + (yield* it(at))); }
function* two(at) { L.push("two " + (yield* one(at))); }
function* three(at) { L.push("three " + (yield* two(at))); }
function run(at) { L = []; for (var y of three(at)) L.push(y); return L.join(); }
var last = {};
for (var i = 0; i < 400; i++) for (var at of [1, 2, 3, 4]) { var s = run(at); if (s !== last[at]) { log(i + " " + s); last[at] = s; } }
"##;
    assert_eq!(
        run_ok(src),
        [
            "0 done1,done1,done1,done1,value1,1,done2,value2,one 2,two undefined,three undefined",
            "0 done1,done1,done1,done1,value1,1,done2,done2,value2,two 2,three undefined",
            "0 done1,done1,done1,done1,value1,1,done2,done2,done2,value2,three 2",
            "0 done1,done1,done1,done1,value1,1,done2,done2,done2,done2",
        ]
    );
}

#[test]
fn a_throwing_accessor_is_caught_in_the_loops_function() {
    let src = r##"
function it(k) {
  var n = 0;
  return { [Symbol.iterator]() { return { next() { n++; var m = n; return {
    get done() { if (k === "done" && m === 2) throw new Error("done"); return m > 2; },
    get value() { if (k === "value" && m === 2) throw new Error("value"); return "v" + m; } }; } }; } };
}
function* g(k) { yield* it(k); }
function f(k) { var r = []; try { for (var y of g(k)) r.push(y); } catch (e) { r.push("caught " + e.message); } finally { r.push("finally"); } return r.join(); }
var last = {};
for (var i = 0; i < 400; i++) for (var k of ["done", "value", ""]) { var s = f(k); if (s !== last[k]) { log(i + " " + s); last[k] = s; } }
"##;
    assert_eq!(
        run_ok(src),
        ["0 v1,caught done,finally", "0 v1,caught value,finally", "0 v1,v2,finally"]
    );
}

#[test]
fn every_mode_agrees() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, var, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("no_jit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "7"),
        ("no_inline_generators", "ZIPP_NO_GEN_INLINE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["--skip", "every_mode_agrees"])
            .env(var, value)
            .output()
            .expect("spawn mode child");
        assert!(out.status.success(), "{name} mode failed:\n{}", String::from_utf8_lossy(&out.stdout));
    }
}
