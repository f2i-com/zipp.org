//! Native fast paths must agree with JS when inputs change after warmup.

fn check(program: &str, expected: &str) {
    let out = zipp_vm::run(program).expect("valid JavaScript");
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output.join("\n").trim(), expected);
}

#[test]
fn shifted_products_keep_range_checks_and_conditional_operands() {
    check(
        r#"
        let factor = 3, total = 0, product;
        for (let i = 0; i < 20000; ++i) {
            if (i === 19000) factor = 8;
            total += i * factor;
        }
        console.log(total);
        for (const x of [2 ** 53, -(2 ** 53), 2 ** 45 + 1, -0]) {
            for (let j = 0; j < 2000; ++j) {
                product = x * 512;
            }
            if (!Object.is(product, x / (1 / 512))) throw Error("product");
        }
        "#,
        "697467500",
    );
}

#[test]
fn double_map_filter_falls_back_before_coercion() {
    check(
        r#"
        const values = [0.5, -0, 1.5, NaN, Infinity, 3, -3, 4.5];
        const even = values.map(x => x * 2).filter(x => x % 3 === 0);
        console.log(even.join(), Object.is(even[0], -0));
        let n = 0;
        const obj = {valueOf() { ++n; return 4 }};
        console.log([2.5, 3.5, obj, , 8].map(x => x + 1).join(), n);
        console.log([2.5, 3.5, obj, , 8].filter(x => x > 3).length, n);
        "#,
        "0,3,6,-6,9 true\n3.5,4.5,5,,9 1\n3 2",
    );
}

#[test]
fn integer_sort_retains_js_ties_and_undefined() {
    check(
        r#"
        const sub = (a, b) => a - b;
        const a = [2147483647, 0, -2147483648, 1, -1, 1, , undefined];
        a.sort(sub);
        console.log(a.join(), 6 in a, 7 in a);
        const b = [0, -0, -1, 0].sort(sub);
        console.log(b.map(x => Object.is(x, -0)).join());
        let calls = 0;
        const v = {valueOf() { ++calls; throw 'stop' }};
        try { [1, v].sort(sub) } catch (e) { console.log(e, calls) }
        "#,
        "-2147483648,-1,0,1,1,2147483647,, true false\nfalse,false,true,false\nstop 1",
    );
}

#[test]
fn push_spread_uses_the_captured_method_and_respects_length() {
    check(
        r#"
        function append(a, xs) { return a.push(...xs) }
        const dst = [];
        for (let i = 0; i < 3000; ++i) append(dst, [i]);
        const src = { *[Symbol.iterator]() {
            dst.push = () => 42;
            yield 7;
        }};
        console.log(append(dst, src), dst[3000], append(dst, [8]));
        const locked = Object.defineProperty([], 'length', {writable:false});
        try { append(locked, [9]) } catch (e) { console.log(e.name, locked.length) }
        const a = [1, , 3];
        console.log(append(a, a), a.join(), 4 in a);
        "#,
        "3001 7 42\nTypeError 0\n6 1,,3,1,,3 true",
    );
}
