//! Local helper functions must preserve lexical scope, evaluation order and
//! call-site identity regardless of whether the compiler inlines their bodies.

fn assert_probe(body: &str, expected: &str) {
    let src = format!(r#""use strict"; function probe() {{ {body} }} console.log(probe());"#);
    let out = zipp_vm::run(&src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, [expected]);
}

#[test]
fn helper_chain_beyond_inline_depth_keeps_the_last_binding() {
    // Reaching the emitter's depth limit must leave a callable h16 in scope.
    let mut chain = String::from("function f() {");
    for i in 0..16 {
        chain.push_str(&format!("function h{i}() {{ return h{}(); }}", i + 1));
    }
    chain.push_str("function h16() { return 42; } return h0(); } return f();");
    assert_probe(&chain, "42");
}

#[test]
fn sibling_helper_sees_outer_binding_inside_for_let() {
    assert_probe(
        r#"
        function f() {
            let i = 42;
            function g() { return i; }
            function h() {
                for (let i = 0; i < 1; i++) { return g(); }
            }
            return h();
        }
        return f();
        "#,
        "42",
    );
}

#[test]
fn helper_for_var_stays_local_to_the_helper() {
    assert_probe(
        r#"
        function f() {
            let i = 42;
            function h() {
                for (var i = 0; i < 1; i++) {}
                return i;
            }
            return h() + ":" + i;
        }
        return f();
        "#,
        "1:42",
    );
}

#[test]
fn left_operand_is_read_before_helper_mutates_it() {
    assert_probe(
        r#"
        function f() {
            let x = 1;
            function h() { return x++; }
            return x + h();
        }
        return f();
        "#,
        "2",
    );
}

#[test]
fn method_receiver_is_saved_before_helper_argument_reassigns_it() {
    assert_probe(
        r#"
        function f() {
            let x = { a: 1, m() { return this.a; } };
            function h() { x = { a: 2 }; }
            return x.m(h());
        }
        return f();
        "#,
        "1",
    );
}

#[test]
fn tagged_template_in_helper_keeps_one_template_object_across_calls() {
    assert_probe(
        r#"
        function tag(t) { return t; }
        function f() {
            function h() { return tag`hi`; }
            return h() === h();
        }
        return f();
        "#,
        "true",
    );
}

#[test]
fn pure_helpers_inline_only_with_explicit_opt_in() {
    let src = r#"
        "use strict";
        function compute(base) {
            function add(x) { return base + x; }
            const twice = x => x * 2;
            const adjust = function(x) { return x - 2; };
            return adjust(twice(add(2)));
        }
        console.log(compute(20));
    "#;
    let out = zipp_vm::run(src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["42"]);

    let code = zipp_vm::compile_to_text(src, false).unwrap();
    if cfg!(feature = "dev-switches") && std::env::var_os("ZIPP_INLINE_LOCAL_HELPER").is_some() {
        for op in ["MakeClosure {", "MakeArrow {", "MakeCell {"] {
            assert!(!code.contains(op), "unexpected {op} in bytecode:\n{code}");
        }
    } else {
        assert!(code.contains("MakeClosure {"), "missing helper:\n{code}");
        assert!(code.contains("MakeArrow {"), "missing arrow:\n{code}");
    }
}

#[test]
fn parser_helpers_share_the_cursor_and_tokens() {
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
fn arrow_and_function_helpers_preserve_crc_updates() {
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
    let out = zipp_vm::run(src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["2213816396"]);
    // A mutable helper binding must produce the same checksum.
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
