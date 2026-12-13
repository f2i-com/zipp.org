use zipp_vm::run;

#[test]
fn match_length_preserves_misses_statics_and_last_index() {
    let r = run(
        r#"
        function count(s, re) { return s.match(re).length; }
        function literal(s) { return s.match(/ /g).length; }
        function fallback(s, re) { return (s.match(re) ?? []).length; }
        const re = /x/g, captures = /(a)|(b)/g;
        const many = "a".repeat(128) + "b!";
        for (let i = 0; i < 500; i++) {
            re.lastIndex = 9;
            if (count("xoxo", re) !== 2 || re.lastIndex !== 0 ||
                RegExp.leftContext !== "xo" || RegExp.rightContext !== "o" ||
                literal("a  b ") !== 3 || fallback("nothing", re) !== 0)
                throw Error("length");
            if (count(many, captures) !== 129 || RegExp.$1 !== "" ||
                RegExp.$2 !== "b" || RegExp.rightContext !== "!")
                throw Error("capture");
        }
        re.lastIndex = 9;
        try { count("nothing", re); }
        catch (e) { console.log(e.name, re.lastIndex, RegExp.$2); }
        try { literal("nothing"); }
        catch (e) { console.log(e.name); }
        console.log(count("aaaaa", /aa/g), RegExp.rightContext);
        console.log(count("abc", /(?:)/g), RegExp.leftContext);
        console.log("\u{1f4a1} x ".match(/ /g).join("|"), RegExp.leftContext.length);
        "#,
    )
    .unwrap();
    assert!(r.error.is_none(), "{:?}", r.errput);
    assert_eq!(r.output, ["TypeError 0 b", "TypeError", "2 a", "4 abc", " |  4"]);
}

#[test]
fn length_with_numeric_arguments_and_custom_match() {
    let r = run(
        r#"
        function numeric(x) { return "a1.5".match(x + 0.5).length; }
        function length(s, re) { return s.match(re).length; }
        const re = /a/g;
        let calls = 0;
        for (let i = 0; i < 2000; ++i) {
            if (numeric(1) !== 1 || length("aa", re) !== 2)
                throw Error("wrong count");
        }
        re[Symbol.match] = () => {
            calls++;
            return { get length() { calls++; return 19; } };
        };
        console.log(length("aa", re), calls);
        const fixed = Object.freeze(/a/g);
        try { length("aa", fixed); } catch (e) { console.log(e.name); }
        "#,
    )
    .unwrap();
    assert!(r.error.is_none(), "{:?}", r.errput);
    assert_eq!(r.output, ["19 2", "TypeError"]);
}

#[test]
fn deferred_statics_reset_groups_and_keep_the_actual_last_group() {
    let r = run(
        r#"
        /(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)/.test("xabcdefghij!");
        console.log(RegExp.$9, RegExp.lastParen, RegExp.leftContext, RegExp.rightContext);
        /(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)?/.test("abcdefghi");
        console.log(RegExp.$9, RegExp.lastParen.length);
        /(foo)/.exec("foo");
        console.log(RegExp.$1, RegExp.$9.length, RegExp.lastParen);
        "bar".match(/a/g);
        console.log(RegExp.$1.length, RegExp.lastParen.length, RegExp.lastMatch);
        "#,
    )
    .unwrap();
    assert!(r.error.is_none(), "{:?}", r.errput);
    assert_eq!(r.output, ["i j x !", "i 0", "foo 0 foo", "0 0 a"]);
}
