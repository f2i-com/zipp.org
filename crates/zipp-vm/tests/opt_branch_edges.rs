//! Mixed branch outcomes after Tier O has seen each site many times.

#[test]
fn computed_integer_against_tagged_field() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function classify(token, i) {
            const kind = (i & 1) ? 0 : -7;
            let result = 0;
            if (token.type === kind) result += 1;
            if (kind !== token.type) result += 2;
            if (kind === token.type) result += 4;
            if (token.type !== kind) result += 8;
            return result;
        }
        const values = [-7, -0, -7.5, NaN, 7, 0, -7, 0.5, null, undefined,
                        "-7", false, { valueOf() { throw 1; } }, Infinity, -Infinity, 0n];
        const token = {type: 0};
        function run() {
            let sum = 0;
            for (let i = 0; i < 16; i++) {
                token.type = values[i];
                sum += classify(token, i);
            }
            return sum;
        }
        let total = 0;
        for (let i = 0; i < 1000; i++) total += run();
        console.log(total);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["140000"]);
}

#[test]
fn floating_truthiness_and_joined_values() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function classify(x, fallback) {
            const n = x * 1.0;
            const flag = !!n;
            let v = fallback;
            if (n) v = 1;
            return (flag ? 100 : 0) + v + (n && 10 || 0);
        }
        const numbers = [0, -0, NaN, -NaN, Number.MIN_VALUE, -Number.MIN_VALUE,
                         Infinity, -Infinity, 1.25, -2.5];
        let sum = 0;
        for (let i = 0; i < 10000; i++) {
            sum += classify(numbers[i % numbers.length], 7);
        }
        console.log(sum);
        "#,
    )
    .unwrap();
    assert_eq!(out.output, ["694000"]);
}

#[test]
fn shared_property_slots_and_prototype_changes() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function inspect(o, fallback) {
            let v = fallback;
            if (o != null && typeof o === "object" && "x" in o) {
                v = 1;
            }
            return v;
        }
        let reads = 0;
        const proto = { get x() { ++reads; return 3; } };
        const inherited = Object.create(proto);
        const objects = [{x: 1, a: 2}, {x: undefined, b: 3}, {c: 4, x: 5},
                         inherited, {}, null, "x", undefined];
        let sum = 0;
        for (let i = 0; i < 8000; i++) {
            if (i === 4000) {
                delete objects[1].x;
                delete proto.x;
            }
            sum += inspect(objects[i & 7], 2);
        }
        console.log(sum, reads);
        "#,
    )
    .unwrap();
    assert_eq!(out.output, ["13000 0"]);
}

#[test]
fn nested_constructor_captures_survive_calls_and_throws() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function make(offset) {
            class A {
                constructor(v) {
                    if (v === -1) throw offset;
                    this.value = v + offset;
                }
            }
            class B extends A {
                constructor(v) {
                    super(v);
                    this.value += offset;
                }
            }
            return B;
        }
        function caller(delta) {
            const B = make(5);
            return function(v) {
                try { return new B(v).value + delta; }
                catch (e) { return e + delta; }
            };
        }
        const run = caller(2);
        let sum = 0;
        for (let i = 0; i < 6000; i++) sum += run(i % 3 - 1);
        console.log(sum);
        "#,
    )
    .unwrap();
    assert_eq!(out.output, ["64000"]);
}
