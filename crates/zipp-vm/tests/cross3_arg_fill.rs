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
