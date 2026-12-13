//! Warm the same constructor bodies with distinct closures, then throw out
//! of the innermost super() and resume calls into both families.

#[test]
fn nested_constructors_keep_their_own_closure_across_throw() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function family(seed) {
            let calls = 0;
            class Root {
                constructor(x) {
                    ++calls;
                    if (x < 0) throw seed + calls;
                    this.value = x + seed;
                }
            }
            class Mid extends Root {
                constructor(x) {
                    super(x);
                    this.value += seed;
                }
            }
            return class Leaf extends Mid {
                constructor(x) {
                    super(x);
                    this.value += calls;
                }
            };
        }
        function make(C, x) { return new C(x).value; }
        function nested(C, x) { return make(C, x) + 1; }
        const A = family(5), B = family(20);
        let sum = 0;
        for (let i = 0; i < 8000; ++i) sum += nested(i < 4000 ? B : A, i);
        try { nested(A, -1); } catch (e) { console.log(e); }
        console.log(sum, nested(B, 0), nested(A, 1));
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["4006", "48208000 4042 4014"]);
}
