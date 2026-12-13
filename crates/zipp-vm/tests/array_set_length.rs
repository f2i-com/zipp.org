//! Coercion order and partial writes when changing an Array's length.

#[test]
fn array_length_conversions_precede_mutation_and_descriptor_checks() {
    let result = zipp_vm::run(
        r#"
const marker = {};
for (const write of [
    (a, v) => { a.length = v; },
    (a, v) => Reflect.set(a, "length", v),
    (a, v) => Object.defineProperty(a, "length", {value: v})
]) {
    const a = [1, 2];
    let calls = 0;
    // The first result must be reduced modulo 2^32 before the second
    // result is compared. Converting via a saturating i64 gives 2^32-1.
    write(a, {valueOf() { return ++calls === 1 ? 2 ** 63 : 0; }});
    try {
        write(a, {valueOf() { if (++calls === 3) return -1; throw marker; }});
    } catch (e) { console.log(a.length, calls, e === marker); }
}
let count = 0;
Array.prototype.length = {valueOf() { return ++count === 1 ? 2 ** 63 : 0; }};
console.log(count, Array.prototype.length);
try { Object.defineProperty([], "length", {value: -1, enumerable: true}); }
catch (e) { console.log(e instanceof RangeError); }
const a = [0, 1, 2];
Object.defineProperty(a, "1", {configurable: false});
console.log(Reflect.set(a, "length", 0), a.length, 2 in a);
a[2] = 3;
try { (function () { "use strict"; a.length = 0; })(); }
catch (e) { console.log(e instanceof TypeError, a.length, 2 in a); }
const b = [1];
let calls = 0;
const v = {valueOf() { if (++calls === 2) Object.freeze(b); return 0; }};
console.log(Reflect.set(b, "length", v), calls, b.length);
const receiver = {};
console.log(Reflect.set([], "length", v, receiver), receiver.length === v, calls);
"#,
    )
    .expect("script compiles");
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(
        result.output,
        [
            "0 4 true",
            "0 4 true",
            "0 4 true",
            "2 0",
            "true",
            "false 2 false",
            "true 2 false",
            "false 2 1",
            "true true 2",
        ]
    );
}
