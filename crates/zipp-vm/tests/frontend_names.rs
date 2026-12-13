use zipp_vm::run;

#[test]
fn static_keys_keep_guest_names_and_end_the_prefix_on_duplicates() {
    let result = run(
        r#"
        const proto = { v: 17 };
        const obj = {
            "@@iterator": function() {},
            "@@label"() { return super.v; },
            1: "first", "1": "second", 1n: "third",
            "__proto__": proto,
            [Symbol.iterator]: 23,
            "@@later": () => 1,
            999999999999999999n: true
        };
        console.log([obj["@@iterator"].name, obj["@@label"].name, obj["@@later"].name].join(","));
        console.log([obj["@@label"](), obj[1], obj[Symbol.iterator], obj["999999999999999999"]].join(","));
        "#,
    )
    .unwrap();
    assert!(result.error.is_none(), "{:?}", result.errput);
    assert_eq!(
        result.output,
        ["@@iterator,@@label,@@later", "17,third,23,true"]
    );
}

#[test]
fn binding_names_keep_tdz_const_and_parameter_rules() {
    let result = run(r#"
        "use strict";
        function outer(x, {y}, [z], ...rest) {
            return () => {
                const read = () => [b, a, C.name].join(",");
                try { read(); } catch (e) { console.log(e.name); }
                const [b, {a}] = [x + y, {a: z + rest[0]}];
                class C {}
                try { a = 10; } catch (e) { console.log(e.name); }
                return read();
            };
        }
        console.log(outer(1, {y: 2}, [3], 4)());
        "#)
    .unwrap();
    assert!(result.error.is_none(), "{:?}", result.errput);
    assert_eq!(result.output, ["ReferenceError", "TypeError", "3,7,C"]);

    for src in [
        "let let = 1;",
        "const f = ([a, a]) => a;",
        "function f(x, {y}, [x]) {}",
        "try {} catch (e) { let e; }",
        "({ '__proto__': null, __proto__: null })",
        r#""use strict"; ({ "\123": 1 })"#,
    ] {
        assert!(run(src).is_err(), "accepted {src}");
    }
}

#[test]
fn capture_uses_parameter_patterns_and_hoisted_variables() {
    let result = run(r#"
        function make({n}, [key], read = () => n, ...rest) {
            if (n) { var count = n; }
            for (var i = 0; i < 2; ++i) count++;
            try { throw 3; } catch (e) {
                var saved = () => [read(), key, count, i, e, rest[0]].join(",");
            }
            return saved;
        }
        console.log(make({n: 7}, ["name"], undefined, 19)());
        const outer = function named([left], ...[right]) {
            return () => [named === outer, left, right].join(",");
        };
        console.log(outer([11], 12)());
        const arrow = ({a = 13}, ...rest) => () => a + rest[0];
        console.log(arrow({}, 14)());
        const wrapped = x => () => () => x;
        console.log(wrapped(15)()());
    "#).unwrap();
    assert_eq!(result.error, None);
    assert_eq!(result.output, ["7,name,9,2,3,19", "true,11,12", "27", "15"]);
}

#[test]
fn capture_preserves_with_and_class_eval_bindings() {
    let result = run(r#"
        function make() {
            with ({x: 99, local: 98, external: 5}) {
                return function ({x}, ...other) {
                    if (x) { var local = other[0]; }
                    return () => x + local + external;
                };
            }
        }
        console.log(make()({x: 1}, 2)());
        class C {
            method({a}, ...rest) {
                if (a) { var value = a + 1; }
                return () => value + rest[0];
            }
            evaluate({a}, ...rest) {
                var value = 4;
                return eval("a + rest[0] + value");
            }
        }
        const c = new C();
        console.log(c.method({a: 20}, 3)(), c.evaluate({a: 30}, 5));
    "#).unwrap();
    assert_eq!(result.error, None);
    assert_eq!(result.output, ["8", "24 39"]);
}
