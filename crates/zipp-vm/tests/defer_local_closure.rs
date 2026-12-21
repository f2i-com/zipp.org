//! Private helpers may first be needed after a branch or a loop backedge.

#[test]
fn only_private_calls_get_a_first_use_guard() {
    let source = r"
        'use strict';
        function run(n, flag) {
            function bump() { return ++n; }
            function down() { return --n; }
            function read() { return n; }
            function clear() { return n = 0; }
            if (flag) { bump(); bump(); }
            return [n, down, read, clear];
        }
        run(1, true);
    ";
    let guards = |js: &str| {
        let code = zipp_vm::compile_to_text(js, false).unwrap();
        code.split("JumpIfTrue {")
            .skip(1)
            .filter(|tail| {
                tail.split_once("},")
                    .is_some_and(|(_, next)| next.trim_start().starts_with("MakeClosure {"))
            })
            .count()
    };
    assert_eq!(guards(source), 2);
    for change in [
        "bump = down;",
        "const alias = bump;",
        "function call() { bump(); }",
    ] {
        let js = source.replace("if (flag)", &format!("{change} if (flag)"));
        assert_eq!(guards(&js), 0, "{change}");
    }
}

#[test]
fn late_calls_keep_shared_parameters_and_live_cells() {
    let js = r#"
        "use strict";
        function run(text, n, flags) {
            function read() { return text.charCodeAt(n & 3); }
            function step() { return text.charCodeAt(++n & 3); }
            function skip() { return n += 2; }
            function reset() { return n = 0; }
            let total = 0;
            for (let i = 0; i < 6; ++i) {
                switch ((flags + i) & 7) {
                    case 1: total += read(); break;
                    case 2: total += skip(); continue;
                    case 3: total += step(); break;
                    case 6: total += read(); break;
                    case 7: total += reset(); break;
                }
            }
            return total + n;
        }
        let sum = 0;
        for (let i = 0; i < 6000; ++i) sum += run(i & 1 ? "abcd" : "WXYZ", i, i);
        console.log(sum);
    "#;
    let out = zipp_vm::run(js).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["12510750"]);
}

#[test]
fn reassignment_escape_and_sibling_reads_stay_eager() {
    let js = r#"
        "use strict";
        function make(n, replace) {
            function next() { return ++n; }
            function sibling() { return next(); }
            function action() { return n += 2; }
            function read() { return n; }
            function change() { return n += 10; }
            if (replace) action = null;
            if (n > 1) change();
            if (replace) action();
            return [read, next, sibling, action];
        }
        const a = make(2, false);
        const b = make(2, false);
        let caught = 0;
        try { make(1, true); } catch (e) { caught = e instanceof TypeError; }
        console.log(caught, a[1] === b[1], a[2](), a[3](), a[0](), b[0]());
    "#;
    let out = zipp_vm::run(js).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["true false 13 15 15 12"]);
}
