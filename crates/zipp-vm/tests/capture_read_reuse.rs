//! Captured reads can be shared along a pure path. A write, a callback or
//! a backedge can put a different value into the same cell.

fn check(js: &str, expected: &[&str]) {
    let out = zipp_vm::run(js).expect("source compiles");
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn captured_cursor_advances_and_guard_misses_resume_at_the_read() {
    check(
        r#"
        "use strict";
        function make(text, i) {
            function skip(n) {
                i += n;
                while (i < text.length && text.charCodeAt(i) === 32) i++;
                return i;
            }
            return [skip, (s, n) => { text = s; i = n; }];
        }
        const [skip, reset] = make("", 0);
        let sum = 0;
        for (let j = 0; j < 5000; j++) {
            reset(j & 1 ? "   x" : "a b", 0);
            sum += skip(1);
        }
        let reads = 0;
        reset({get length() { reads++; reset("zz  x", 2); return 5; }}, 0);
        console.log(sum, skip(0), reads);
        reset({length: 3, charCodeAt(n) { reset("xyz", 1); return 32; }}, 0);
        console.log(skip(0));
        "#,
        &["12500 4 1", "2"],
    );
}

#[test]
fn calls_and_branch_joins_observe_cell_writes() {
    check(
        r#"
        "use strict";
        function outer(n, update) {
            function change() { n += 3; }
            function inner(cb, flag) {
                const before = n;
                if (flag) cb();
                const after = n;
                n++;
                return before + after + n;
            }
            const before = n;
            if (update) change();
            const after = n;
            const r = inner(change, update);
            return [before, after, r, n].join(",");
        }
        for (let i = 0; i < 3000; i++) {
            if (outer(1, !!(i & 1)) !== (i & 1 ? "1,4,19,8" : "1,1,4,2"))
                throw new Error("stale read");
        }
        console.log(outer(7, true), outer(7, false));
        "#,
        &["7,10,37,14 7,7,22,8"],
    );
}
