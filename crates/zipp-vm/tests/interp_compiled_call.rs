//! Returning to an interpreted caller from a compiled ordinary function.

#[test]
fn strict_calls_deliver_the_result_or_original_throw_exactly_once() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        const marker = { id: 17 };
        let calls = 0, caught = 0, cleanups = 0, values = 0;
        function work(i, obj) {
            calls++;
            if (this !== undefined) throw "wrong receiver";
            if ((i & 7) === 0) throw obj;
            if ((i & 7) === 1) throw i;
            return { index: i, obj };
        }
        for (let i = 0; i < 4000; i++) {
            try {
                const v = work(i, marker);
                if (v.index !== i || v.obj !== marker) throw "wrong result";
                values++;
            } catch (e) {
                if (e !== ((i & 7) === 0 ? marker : i)) throw e;
                caught++;
            } finally {
                cleanups++;
            }
        }
        console.log(calls, values, caught, cleanups);
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["4000 3000 1000 4000"]);
}

#[test]
fn mid_call_guard_miss_preserves_effects_and_captured_state() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function exercise(offset) {
            let count = 0, reads = 0, result = 0;
            function add(obj) {
                count++;
                return offset + obj.n;
            }
            const plain = { n: 1 };
            const special = { get n() { reads++; return 2; } };
            for (let i = 0; i < 3000; i++) {
                try {
                    result += add(i === 2900 ? special : plain);
                } finally {
                    if (count !== i + 1) throw "repeated an effect";
                }
            }
            console.log(count, reads, result);
        }
        exercise(3);
        exercise(4);
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["3000 1 12001", "3000 1 15001"]);
}

#[test]
fn uncaught_throw_after_warmup_keeps_its_message() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function check(i) {
            if ((i & 7) === 0) throw "unhandled marker";
            return i;
        }
        for (let i = 1; i < 4000; i++) {
            try { check(i); } catch (e) {
                if (e !== "unhandled marker") throw "lost identity";
            }
        }
        check(4000);
        "#,
    )
    .unwrap();
    assert!(out.error.as_deref().is_some_and(|s| s.contains("unhandled marker")));
}
