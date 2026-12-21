//! Sibling declarations with mixed captures may share the copy of a
//! read-only parameter. Every activation retains its own bindings.

#[test]
fn escaped_siblings_preserve_identity_and_their_own_activation() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function pair(box, n) {
            function increment() { return box.x + ++n; }
            function read() { return box.x + n; }
            function repeat() { return [box.x + n, increment, read]; }
            const scratch = box.x + n;
            return [increment, read, repeat, scratch];
        }
        const first = {x: 10}, keep = pair(first, 2);
        for (let i = 0; i < 7000; i++) {
            const a = pair({x:i}, i);
            if (a[3] !== 2*i || a[0]() !== 2*i+1 || a[1]() !== 2*i+1) throw i;
            if (a[0] === keep[0] || a[1] === keep[1] || a[0] === a[1]) throw i;
        }
        first.x = 30;
        const same = keep[2]();
        console.log(keep[3], same[0], same[1] === keep[0], same[2] === keep[1]);
        console.log(keep[0](), keep[1](), pair(first, 0)[1]());
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["12 32 true true", "33 33 30"]);
}

#[test]
fn mapped_arguments_eval_and_nested_writes_stay_live() {
    let out = zipp_vm::run(
        r#"
        function mapped(x, n) {
            function read() { return x + n; }
            function tick() { return x + ++n; }
            arguments[0] = 30;
            return [read(), tick(), read()];
        }
        function written(x, n) {
            "use strict";
            function read() { return x + n; }
            function tick() { return x + ++n; }
            function change(v) { return () => { x = v; }; }
            const set = change(40);
            set();
            return [read(), tick(), read()];
        }
        function dynamic(x, n) {
            "use strict";
            function read() { return x + n; }
            function tick() { return x + ++n; }
            eval("x = 50");
            return [read(), tick(), read()];
        }
        console.log(mapped(1, 2).join(), written(1, 2).join(), dynamic(1, 2).join());
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["32,33,33 42,43,43 52,53,53"]);
}

#[test]
fn parameter_copy_keeps_tdz_and_shadowed_bindings_separate() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function make(x) {
            function read() { return x + a; }
            function next() { return x + ++a; }
            let caught = false;
            try { read(); } catch (e) { caught = e.name === "ReferenceError"; }
            let a = 4;
            return [read(), next(), x, caught];
        }
        function outer(x, n) {
            function read() { return x + n; }
            function next() { return x + ++n; }
            function other(x) { return x + n; }
            return [read(), next(), other(100)];
        }
        console.log(make(5).join(), outer(2, 8).join());
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["9,10,5,true 10,11,109"]);
}
