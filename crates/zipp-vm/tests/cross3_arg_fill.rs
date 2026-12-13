//! Alternate calls with and without missing parameters. A reused window
//! must not expose the preceding call's arguments or branch-local values.

#[test]
fn constructors_and_apply_clear_missing_arguments_on_reuse() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        class Base {
            constructor(a, b, c, d, e) {
                var last;
                if (d !== undefined) last = d + e;
                this.sum = (a ?? 10) + (b ?? 20) + (c ?? 30) + (last ?? 40);
            }
        }
        class Child extends Base {
            constructor(a, b, c, d, e) {
                if (a === undefined) super();
                else if (c === undefined) super(a, b);
                else super(a, b, c, d, e);
            }
        }
        function make(C, k) {
            if (k === 0) return new C(1, 2, 3, 4, 5);
            if (k === 1) return new C();
            if (k === 2) return new C(1, 2, 3, 4, 5, 99);
            return new C(1, 2);
        }
        function read(a, b, c, d, e) {
            return this.n + (a ?? 10) + (b ?? 20) + (c ?? 30) + (d ?? 40) + (e ?? 50);
        }
        function invoke(f, args) { return f.apply({n: 1}, args); }
        const args = [[1, 2, 3, 4, 5], [], [1, 2, 3, 4, 5, 99], [1, 2]];
        let base = 0, child = 0, applied = 0;
        for (let i = 0; i < 4000; i++) {
            const k = i % 4;
            base += make(Base, k).sum;
            child += make(Child, k).sum;
            applied += invoke(read, args[k]);
        }
        console.log(base, child, applied);
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["203000 203000 307000"]);
}

// Four arguments force a window even when the small D3 entry is available.
// A late throw must restore the caller without replaying the getter.
#[test]
fn dynamic_windows_preserve_receivers_rest_and_throws() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        let reads = 0;
        class Box {
            constructor(k) { this.k = k; }
            get n() {
                reads++;
                if (this.k < 0) throw this.k;
                return this.k;
            }
        }
        function regular(a, b, c, d, e) {
            return this.n + a + b + c + d + (e ?? 9);
        }
        function relay(...args) { return regular.apply(this, args); }
        function maker() { return (a, b, c, d) => this.n - a + b + c + d; }
        const fns = [regular, relay, maker.call(new Box(100))];
        function invoke(f, receiver, x) {
            return f.call(receiver, x, 2, 3, 4);
        }
        const receiver = new Box(10);
        let sum = 0, caught = 0;
        for (let i = 0; i < 6000; i++) {
            if (i === 5400) receiver.k = -5;
            if (i === 5412) receiver.k = 17;
            try { sum += invoke(fns[i % 3], receiver, i); }
            catch (e) { caught += e; }
        }
        console.log(sum, reads, caught);
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["6284280 6000 -40"]);
}

// Nested calls alternate captured state with an activation-free reader.
// The late getter changes the exit path after the windows have been reused.
#[test]
fn nested_dynamic_calls_restore_live_captures_after_unwinding() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function plain(obj, b, c, d) { return obj.n + b + c + d; }
        function captured(k) {
            return function(obj, b, c, d) { return obj.n + b + c + d + k; };
        }
        function makeCaller(base) {
            return function(f, obj, x, y) {
                const a = f(obj, x, y, 3);
                const b = f(obj, 7, 8, 9);
                return a + b + base;
            };
        }
        const readers = [plain, captured(5), captured(17)];
        const callers = [makeCaller(31), makeCaller(43)];
        const obj = { n: 1 };
        let hits = 0, caught = 0, total = 0;
        function invoke(f, g, i) { return f(g, obj, i, 2); }
        for (let i = 0; i < 15000; ++i) {
            if (i === 12000) Object.defineProperty(obj, "n", {
                get() { if (++hits % 11 === 0) throw 13; return 19; }
            });
            try { total += invoke(callers[i & 1], readers[i % 3], i); }
            catch (e) { if (e !== 13) throw e; ++caught; }
        }
        console.log(total, hits, caught);
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["107017500 5500 500"]);
}

// Rotate the same call sites through strict and sloppy functions. Four
// supplied arguments reach the wide copy loop even on a partial call.
#[test]
fn partial_wide_calls_preserve_this_and_clear_the_parameter_suffix() {
    let out = zipp_vm::run(
        r#"
        function strict(a, b, c, d, e, f, g) {
            "use strict";
            const tag = this === undefined ? 1 : this === null ? 2 : this === false ? 3 : 4;
            return tag * 1000 + a + b + c + d + (e ?? 50) + (f ?? 60) + (g ?? 70);
        }
        function sloppy(a, b, c, d, e, f, g) {
            const tag = this === globalThis ? 5 : this === obj ? 6 : 7;
            return tag * 1000 + a + b + c + d + (e ?? 50) + (f ?? 60) + (g ?? 70);
        }
        const obj = {};
        function invoke(fn, k) {
            if (k === 0) return fn.call(obj, 1, 2, 3, 4, 5, 6, 7);
            if (k === 1) return fn(1, 2, 3, 4);
            if (k === 2) return fn.call(null, 1, 2, 3, 4, 5);
            return fn.call(false, 1, 2, 3, 4, 5, 6);
        }
        let sum = 0;
        for (let i = 0; i < 16000; ++i)
            sum += invoke(i & 4 ? strict : sloppy, i & 3);
        console.log(sum);
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["67816000"]);
}
