//! Hoisted functions captured by later siblings still have a mutable,
//! activation-local binding even when their cells are initialized directly.

#[test]
fn siblings_keep_live_cells_across_activations() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function factory(n) {
            function next() { return ++n; }
            function read() { return next(); }
            function replace() { next = () => n * 10; }
            return [next, read, replace];
        }
        const keep = factory(2);
        for (let i = 0; i < 7000; i++) {
            const a = factory(i);
            if (a[0] === keep[0] || a[1]() !== i + 1) throw i;
            a[2]();
            if (a[0]() !== i + 2 || a[1]() !== 10 * (i + 2)) throw i;
        }
        keep[2]();
        console.log(keep[0](), keep[1]());
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["3 30"]);
}

#[test]
fn earlier_and_recursive_references_keep_the_original_cell() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function make(n) {
            function before() { return next(); }
            function next() { return ++n; }
            function rec(k) { return k ? rec(k - 1) + 1 : n; }
            function read() { return rec(2); }
            return [before, next, read];
        }
        const a = make(5);
        console.log(a[0](), a[1](), a[2]());
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["6 7 9"]);
}

#[test]
fn tdz_and_dynamic_reassignment_are_preserved() {
    let out = zipp_vm::run(
        r#"
        function make(n) {
            "use strict";
            function next() { return ++v + n; }
            function read() { return next(); }
            let caught = false;
            try { read(); } catch (e) { caught = e.name === "ReferenceError"; }
            let v = 4;
            return [caught, read()];
        }
        function dynamic(n) {
            function next() { return ++n; }
            function read() { return next(); }
            arguments[0] = 20;
            const first = read();
            eval("next = () => n * 2");
            return [first, read()];
        }
        console.log(make(3).join(), dynamic(1).join());
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["true,8 21,42"]);
}
