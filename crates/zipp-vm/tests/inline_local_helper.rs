//! Compile-time inlining of private non-escaping local helper `function`
//! declarations (`lang/js/compile/inline_local.rs`).

#[test]
fn inlines_parser_helpers_with_zero_closures_and_cells() {
    let src = r#"
        "use strict";
        function parse(subselects, selector, idx) {
            let tokens = [];
            function stripWs(off) {
                idx += off;
                while (idx < selector.length && selector.charCodeAt(idx) === 32) {
                    idx++;
                }
            }
            function readWord(off) {
                idx += off;
                const start = idx;
                while (idx < selector.length) {
                    const c = selector.charCodeAt(idx);
                    if (c === 32 || c === 44 || c === 46) break;
                    idx++;
                }
                return selector.slice(start, idx);
            }
            function addClass(name) {
                tokens.push({ type: "attr", name, value: readWord(1) });
            }
            function finish() {
                if (tokens.length === 0) throw new Error("empty");
                subselects.push(tokens);
            }
            stripWs(0);
            while (idx < selector.length) {
                const c = selector.charCodeAt(idx);
                if (c === 32) {
                    stripWs(1);
                } else if (c === 46) {
                    addClass("class");
                } else if (c === 44) {
                    finish();
                    tokens = [];
                    stripWs(1);
                } else {
                    const name = readWord(0);
                    tokens.push({ type: "tag", name });
                }
            }
            finish();
            return idx;
        }
        let acc = 0;
        for (let i = 0; i < 3000; i++) {
            const out = [];
            const end = parse(out, " div.foo , span.bar.baz ", 0);
            if (end !== 24 || out.length !== 2 || out[0].length !== 2 || out[1].length !== 3) {
                throw new Error("bad parse at " + i);
            }
            if (out[0][0].name !== "div" || out[0][1].value !== "foo" || out[1][2].value !== "baz") {
                throw new Error("bad token at " + i);
            }
            acc += out[1].length;
        }
        console.log(acc);
    "#;
    let code = zipp_vm::compile_to_text(src, false).unwrap();
    // All four helpers in `parse` must be inlined with zero closures and zero cells.
    assert!(
        !code.contains("MakeClosure {"),
        "expected no MakeClosure in compiled output:\n{code}"
    );
    assert!(
        !code.contains("MakeCell {"),
        "expected no MakeCell in compiled output:\n{code}"
    );
    let out = zipp_vm::run(src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["9000"]);
}

#[test]
fn args_evaluation_order_extra_missing_early_return_tail_and_throw() {
    let src = r#"
        "use strict";
        function test(seed) {
            const log = [];
            let x = seed;
            function pair(a, b) {
                if (a === 0) return;
                if (a < 0) throw new Error("neg:" + a);
                return [a, b, x];
            }
            function loopReturn(n) {
                for (let i = 0; i < n; i++) {
                    switch (i) {
                        case 3: return i * 10 + x;
                        default: x += 1;
                    }
                }
            }
            function tailWrap(v) {
                return v + x;
            }
            // Argument mutation order: first arg reads old `x`, second mutates `x`.
            const r1 = pair(x, (x = 10, log.push("arg2"), 99), (log.push("extra"), 123));
            // Missing second arg -> undefined; early void return -> undefined.
            const r2 = pair(5);
            const r3 = pair(0, (log.push("zero-arg2"), 1));
            const r4 = loopReturn(10);
            const r5 = loopReturn(2);
            let caught = "";
            try {
                pair(-7, 1);
            } catch (e) {
                caught = e.message;
            }
            log.push(
                JSON.stringify(r1),
                JSON.stringify(r2),
                String(r3),
                String(r4),
                String(r5),
                caught,
            );
            return tailWrap(log.join("|") + ":");
        }
        for (let i = 0; i < 500; i++) {
            const res = test(1);
            const want = 'arg2|extra|zero-arg2|[1,99,10]|[5,null,10]|undefined|43|undefined|neg:-7:15';
            if (res !== want) throw new Error("mismatch: " + res + " vs " + want);
        }
        console.log("ok");
    "#;
    let out = zipp_vm::run(src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["ok"]);
}

#[test]
fn preserves_lexical_shadowing_tdz_recursion_and_escapes() {
    let src = r#"
        "use strict";
        // 1. Inner block shadows helper's free var `x` -> helper must STILL see outer `x`.
        function shadowFree() {
            let x = 10;
            function readX() { return x; }
            let inner = 0;
            {
                let x = 999;
                inner = readX() + x;
            }
            return inner;
        }
        // 2. Inner block shadows helper's own name `h`.
        function shadowHelperName() {
            function h() { return 1; }
            let a = h();
            let b = 0;
            {
                const h = () => 2;
                b = h();
            }
            return a * 10 + b;
        }
        // 3. Outer lexical TDZ before declaration must still throw ReferenceError.
        function tdzCheck() {
            let threw = false;
            try {
                readY();
            } catch (e) {
                threw = e instanceof ReferenceError;
            }
            let y = 42;
            function readY() { return y; }
            return threw && readY() === 42;
        }
        // 4. Mutual recursion must not be inlined and must compute correctly.
        function mutual(n) {
            function even(k) { return k === 0 ? true : odd(k - 1); }
            function odd(k) { return k === 0 ? false : even(k - 1); }
            return [even(n), odd(n)];
        }
        // 5. Reassigned helper binding must use updated function.
        function reassigned() {
            function f() { return 1; }
            const a = f();
            f = () => 2;
            return a * 10 + f();
        }
        // 6. Escaping helper captured by a sibling or returned.
        function escaping(n) {
            function inc() { return ++n; }
            function runTwice() { return inc() + inc(); }
            const sum = runTwice();
            return [sum, inc];
        }
        const [eSum, eFn] = escaping(1);
        // 7. Outer `const name = getName()` must not poison helper's own local `const [name] = ...`,
        //    while `const bad = id(bad)` must still throw ReferenceError in the argument!
        function sameLocalNameInConstInit(src) {
            let pos = 0;
            function getName(off) {
                pos += off;
                const [name] = [src.slice(pos)];
                pos += name.length;
                return name.toUpperCase();
            }
            let out = "";
            {
                const name = getName(1).toLowerCase();
                out = name + ":" + pos;
            }
            let argTdzThrew = false;
            try {
                const bad = getName(bad);
                void bad;
            } catch (e) {
                argTdzThrew = e instanceof ReferenceError;
            }
            return out + ":" + argTdzThrew;
        }
        console.log(
            shadowFree(),
            shadowHelperName(),
            tdzCheck(),
            mutual(6).join(","),
            reassigned(),
            eSum,
            eFn(),
            sameLocalNameInConstInit(":HoVeR"),
        );
    "#;
    let out = zipp_vm::run(src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["1009 12 true true,false 12 5 4 hover:6:true"]);
}

#[test]
fn inlines_const_arrow_and_fn_expr_helpers_in_arrows_and_functions() {
    let src = r#"
        "use strict";
        const TABLE = new Uint32Array(256);
        for (let i = 0; i < 256; i++) TABLE[i] = ((i * 2654435761) >>> 0);
        const crcUpdate = (crc, text) => {
            let state = crc >>> 0;
            const push = (byte) => {
                state = (TABLE[(state ^ byte) & 255] ^ (state >>> 8)) >>> 0;
            };
            const dbl = (x) => x * 2;
            const mix = function(a, b) {
                return (a + b) & 255;
            };
            for (let i = 0; i < text.length; i++) {
                const c = text.charCodeAt(i);
                push(c);
                push(mix(dbl(c), i));
            }
            return state;
        };
        let acc = 0;
        for (let i = 0; i < 1500; i++) {
            acc = (acc ^ crcUpdate(4294967295, "hello-zipp-" + (i & 7))) >>> 0;
        }
        console.log(acc);
    "#;
    let code = zipp_vm::compile_to_text(src, false).unwrap();
    // `crcUpdate` is an outer arrow itself (so 1 MakeArrow for `crcUpdate`),
    // while `push`, `dbl`, and `mix` must ALL be inlined with zero MakeClosure
    // and zero MakeCell!
    assert!(
        !code.contains("MakeClosure {"),
        "expected no MakeClosure in compiled output:\n{code}"
    );
    assert!(
        !code.contains("MakeCell {"),
        "expected no MakeCell in compiled output:\n{code}"
    );
    let out = zipp_vm::run(src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    // Cross-check against ZIPP_NO_INLINE_LOCAL_HELPER behavior by direct math.
    let expected = zipp_vm::run(&src.replace("const push =", "let push =")).unwrap();
    assert_eq!(expected.error, None);
    assert_eq!(out.output, expected.output);
}

#[test]
fn const_arrow_tdz_and_sibling_tdz_preserved() {
    let src = r#"
        "use strict";
        function directTdz() {
            let threw = false;
            try {
                f();
            } catch (e) {
                threw = e instanceof ReferenceError;
            }
            const f = () => 123;
            return threw && f() === 123;
        }
        function siblingTdz() {
            let threw = false;
            const a = () => b() + 1;
            try {
                a();
            } catch (e) {
                threw = e instanceof ReferenceError;
            }
            const b = () => 41;
            return threw && a() === 42;
        }
        const okOrder = () => {
            const a = () => b() + 1;
            const b = () => 41;
            return a();
        };
        let s = 0;
        for (let i = 0; i < 300; i++) {
            if (!directTdz() || !siblingTdz()) throw new Error("tdz failed");
            s += okOrder();
        }
        console.log(s);
    "#;
    let out = zipp_vm::run(src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["12600"]);
}
