//! Reuse hot reduce sites with different seeds, receivers and callbacks.

#[test]
fn fused_callbacks_need_real_rest_arrays() {
    let out = zipp_vm::run(
        r#"
        const a = [3, 4];
        function run() {
            const r = a.reduce((acc, v, ...rest) => rest, 0);
            const m = a.map((v, ...rest) => rest);
            if (!Array.isArray(r) || r.length !== 2 || r[0] !== 1 || r[1] !== a)
                throw Error("reduce rest");
            if (m[0] === m[1] || m[0][0] !== 0 || m[1][0] !== 1 || m[1][1] !== a)
                throw Error("map rest");
        }
        for (let i = 0; i < 500; i++) run();
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
}

#[test]
fn reduce_preserves_seed_presence_and_live_reads() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function seeded(a, f, value) { return a.reduce(f, value); }
        function unseeded(a, f) { return a.reduce(f); }
        const add = (a, b) => a + b;
        let total = 0;
        for (let i = 0; i < 500; i++) {
            total += seeded([1, 2], add, 4) + unseeded([1, 2], add);
        }
        console.log(total, seeded([], add, undefined), unseeded([7], add));
        try { unseeded([], add); } catch (e) { console.log(e.name); }
        try { seeded([], null, 0); } catch (e) { console.log(e.name); }
        let visits = 0;
        const a = [2, 3, 4, 5];
        console.log(seeded(a, function(acc, v, i, arr) {
            if (this !== undefined || arr !== a || arguments.length !== 4) throw "arguments";
            visits++;
            if (!i) { arr[1] = 10; arr.length = 2; }
            return (acc === undefined ? 1 : acc) + v;
        }, undefined), visits);
        let sum;
        try {
            Array.prototype[1] = 6;
            sum = unseeded([, , 4], add) + seeded([1, , 2], add, 0);
        } finally { delete Array.prototype[1]; }
        console.log(sum);
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(
        out.output,
        ["5000 undefined 7", "TypeError", "TypeError", "13 2", "19"]
    );
}

#[test]
fn reduce_handles_throws_and_method_changes_without_replay() {
    let out = zipp_vm::run(
        r#"
        function fold(a, f) { return a.reduce(f, 1); }
        const add = (a, b) => a + b;
        for (let i = 0; i < 500; i++) if (fold([1, 2], add) !== 4) throw "warmup";
        let calls = 0;
        try {
            fold([2, 3, 4], (acc, v) => {
                calls++;
                if (v === 3) throw acc;
                return acc + v;
            });
        } catch (e) { console.log(e, calls); }
        const original = Array.prototype.reduce;
        let result;
        try {
            Array.prototype.reduce = function(f, seed) { return this[0] * 10 + seed; };
            result = fold([5], null);
        } finally { Array.prototype.reduce = original; }
        const a = [1, 2];
        let gets = 0;
        Object.defineProperty(a, "reduce", { get() {
            gets++;
            return function(f, seed) { return seed - this[1]; };
        }});
        console.log(result, fold(a, null), gets, fold([3, 4], add));
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["3 2", "51 -1 1 8"]);
}
