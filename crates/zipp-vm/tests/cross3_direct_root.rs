//! Alternate resolved methods with explicitly retained callees while nested
//! calls detach both methods, allocate, and occasionally throw.

#[test]
fn dynamic_roots_survive_detachment_and_unwind() {
    let src = r#"
"use strict";
function make() {
    return {
        run(n) {
            this.run = null;
            return this.child.call(n) + this.bias;
        },
        child: {
            call(n) {
                this.call = null;
                const batch = [{n}, {n: n + 1}];
                if (n % 32 === 0) throw batch[0];
                return batch[1].n;
            }
        },
        bias: 3
    };
}
function invoke(o, n) {
    if (n & 1) return o.run(n);
    const saved = o.run;
    return saved.call(o, n);
}
let sum = 0, caught = 0;
for (let n = 0; n < 2048; n++) {
    const o = make();
    if (n & 2) o.run = function(n) {
        this.run = null;
        return this.bias + this.child.call(n);
    };
    try { sum += invoke(o, n); }
    catch (e) {
        if (e.n !== n) throw e;
        caught++;
    }
    if (o.run !== null || o.child.call !== null) throw 'lost update';
}
console.log(sum, caught);
"#;
    let out = zipp_vm::run(src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["2039552 64"]);
}
