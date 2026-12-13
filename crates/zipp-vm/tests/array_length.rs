//! Array's numeric length and single-element forms, including derived constructors.

#[test]
fn numeric_lengths_keep_holes_sparse_limits_and_error_order() {
    let result = zipp_vm::run(
        r#"
class Sub extends Array {}
class Explicit extends Array { constructor(x) { super(x); } }
const wrapped = { valueOf() { throw "coerced"; } };
for (const make of [x => Array(x), x => new Array(x), x => Reflect.construct(Array, [x]),
                    x => new Sub(x), x => new Explicit(x)]) {
    let rejected = 0;
    for (const n of [-1, -0.5, 0.5, 5e-324, 4294967295.5, 4294967296, NaN, Infinity, -Infinity]) {
        try { make(n); } catch (e) { if (e instanceof RangeError) rejected++; }
    }
    const dense = make(3), sparse = make(4294967295);
    console.log(rejected, Object.is(make(-0).length, 0), dense.length, 2 in dense,
                sparse.length, 4294967294 in sparse, make(wrapped)[0] === wrapped, make("3")[0]);
}
const marker = {};
const target = new Proxy(function () {}, {
    get(obj, key) {
        if (key === "prototype") throw marker;
        return obj[key];
    }
});
try { Reflect.construct(Array, [-1], target); } catch (e) { console.log(e === marker); }
console.log(Array().length, Array(-1, 3).join(","), new Sub(2) instanceof Sub);
"#,
    )
    .expect("script compiles");
    assert!(result.error.is_none(), "{:?}", result.error);
    let mut expected = vec!["9 true 3 false 4294967295 false true 3"; 5];
    expected.extend(["true", "0 -1,3 true"]);
    assert_eq!(result.output, expected);
}
