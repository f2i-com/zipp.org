//! `out += x` in a compiled loop, where `x` is what a call the compiler
//! knows answered: `list.pop()`, `list.shift()`, `list.at(i)`.
//!
//! A loop that appends to a local string appends in place
//! (`StrAppendInPlace`), through a helper that declines any operand it
//! cannot append without running code: an object, whose conversion calls
//! `toString` / `valueOf`, or a Symbol, which throws. Tier O's code then
//! takes the general `+`. That slow path reads both operands again, and
//! the helper's call was made without keeping the two registers a native
//! call is free to change; an operand whose last use is the append can sit
//! in one. `while (list.length) out += list.pop()` appended "\0" for every
//! object popped and never called its `toString`: the operand read after
//! the call was whatever the helper left there.
//!
//! Asked here, with Node 24's answers: the three calls feeding `+=`,
//! `s = s + x` and an append through a local, over a list of an array, an
//! object, a function, a string, numbers, booleans, null and undefined; the
//! forms that were right (a single append outside a loop, `String(x)`, a
//! template, an element read, a call of a user function, `concat`); objects
//! with `toString` and `valueOf`, and that each conversion runs once (a
//! counter); a Symbol, which throws a TypeError with the rest of the list
//! intact; a conversion that throws its own value; a number accumulator;
//! nested arrays, a Date's number, a RegExp and an Error; and two lists
//! drained in one loop. Before the fix eight of the lines differ.
const PROGRAM: &str = r##"
// `out += x` in a compiled loop where `x` is the result of a call the compiler knows (`pop`, `shift`, `at`). One line per check; compared with Node.
function run(name, f, mk) { var r; for (var i = 0; i < 400; i++) r = f(mk()); console.log(name, JSON.stringify(r)); }
var mk = function () { return [[1, 2], 'x', {}, null, 7, undefined, true, 1.5, function f() {}]; };
run('pop +=      ', function (a) { var s = ''; while (a.length) s += a.pop(); return s; }, mk);
run('pop s=s+    ', function (a) { var s = ''; while (a.length) s = s + a.pop(); return s; }, mk);
run('pop local   ', function (a) { var s = ''; while (a.length) { var v = a.pop(); s += v; } return s; }, mk);
run('pop once    ', function (a) { var s = 'p'; s += a.pop(); s += a.pop(); s += a.pop(); return s; }, function () { return [{}, [3, 4], 'z']; });
run('pop no loop ', function (a) { return 'q' + a.pop(); }, function () { return [[5, 6]]; });
run('pop String  ', function (a) { var s = ''; while (a.length) s += String(a.pop()); return s; }, mk);
run('pop template', function (a) { var s = ''; while (a.length) s = `${s}${a.pop()}`; return s; }, mk);
run('index +=    ', function (a) { var s = ''; for (var i = a.length - 1; i >= 0; i--) s += a[i]; return s; }, mk);
run('call +=     ', function (a) { function last() { return a.pop(); } var s = ''; while (a.length) s += last(); return s; }, mk);
run('at +=       ', function (a) { var s = ''; for (var i = 0; i < a.length; i++) s += a.at(i); return s; }, mk);
run('shift +=    ', function (a) { var s = ''; while (a.length) s += a.shift(); return s; }, mk);
run('pop push    ', function (a) { var o = []; while (a.length) o.push('' + a.pop()); return o.join('|'); }, mk);
run('pop concat  ', function (a) { var s = ''; while (a.length) s = s.concat(a.pop()); return s; }, mk);
run('pop num     ', function (a) { var s = ''; while (a.length) s += a.pop(); return s; }, function () { return [1, 2, 3]; });
run('pop objs    ', function (a) { var s = ''; while (a.length) s += a.pop(); return s; }, function () { return [{ toString: function () { return 'T'; } }, { valueOf: function () { return 42; } }, new Date(0).getTime(), Symbol.iterator.description]; });
var calls = 0, noisy = { toString: function () { calls++; return 'n' + calls; } };
run('conversions ', function (a) { var s = ''; while (a.length) s += a.pop(); return s + calls % 3; }, function () { return [noisy, 'k', noisy]; });
run('throws      ', function (a) { var s = ''; try { while (a.length) s += a.shift(); } catch (e) { s += e.constructor.name + a.length; } return s; }, function () { return ['a', Symbol('s'), 'b']; });
run('thrown by   ', function (a) { var s = ''; try { while (a.length) s += a.pop(); } catch (e) { s += '<' + e + '>' + a.length; } return s; }, function () { return ['z', { toString: function () { throw 'mine'; } }, 'y']; });
run('number first', function (a) { var s = 0; while (a.length) s += a.pop(); return typeof s + s; }, function () { return [{ valueOf: function () { return 2; } }, 5, 1]; });
run('at mixed    ', function (a) { var s = ''; for (var i = -1; i >= -a.length; i--) s += a.at(i); return s; }, function () { return [[['deep']], { a: 1 }, 'm', new Date(86400000).getUTCDate(), /re/g, new Error('boom')]; });
run('two lists   ', function (a) { var s = '', t = ''; while (a.length) { s += a.pop(); t += a.length ? a.shift() : '.'; } return s + '|' + t; }, mk);
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn str_append_operand_answers_as_node() {
    let expected: &[&str] = &[
        r##"pop +=       "function f() {}1.5trueundefined7null[object Object]x1,2""##,
        r##"pop s=s+     "function f() {}1.5trueundefined7null[object Object]x1,2""##,
        r##"pop local    "function f() {}1.5trueundefined7null[object Object]x1,2""##,
        r##"pop once     "pz3,4[object Object]""##,
        r##"pop no loop  "q5,6""##,
        r##"pop String   "function f() {}1.5trueundefined7null[object Object]x1,2""##,
        r##"pop template "function f() {}1.5trueundefined7null[object Object]x1,2""##,
        r##"index +=     "function f() {}1.5trueundefined7null[object Object]x1,2""##,
        r##"call +=      "function f() {}1.5trueundefined7null[object Object]x1,2""##,
        r##"at +=        "1,2x[object Object]null7undefinedtrue1.5function f() {}""##,
        r##"shift +=     "1,2x[object Object]null7undefinedtrue1.5function f() {}""##,
        r##"pop push     "function f() {}|1.5|true|undefined|7|null|[object Object]|x|1,2""##,
        r##"pop concat   "function f() {}1.5trueundefined7null[object Object]x1,2""##,
        r##"pop num      "321""##,
        r##"pop objs     "Symbol.iterator042T""##,
        r##"conversions  "n799kn8002""##,
        r##"throws       "aTypeError1""##,
        r##"thrown by    "y<mine>1""##,
        r##"number first "number8""##,
        r##"at mixed     "Error: boom/re/g2m[object Object]deep""##,
        r##"two lists    "function f() {}1.5trueundefined7|1,2x[object Object]null.""##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with the JIT compiling at once, with no native code, with
/// Tier O leaving its code at every third guard, with a collection at every
/// safe point, and with each switch below.
#[test]
fn str_append_operand_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("no opt", "ZIPP_NO_OPT", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("str_append_operand_answers")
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
