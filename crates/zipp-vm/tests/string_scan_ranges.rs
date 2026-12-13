use zipp_vm::run;

#[test]
fn whole_and_empty_ranges_keep_utf16_and_coercion() {
    let r = run(r#"
        const text = "a".repeat(128) + "\u{1f4a1}\ud800";
        function copy(s, a, b) { return s.slice(a, b); }
        function sub(s, a, b) { return s.substring(a, b); }
        for (let i = 0; i < 500; i++) {
            const s = i % 2 ? text : "value" + i;
            if (copy(s, 0, undefined) !== s || copy(s, -500, 500) !== s ||
                sub(s, 500, 0) !== s || copy(s, 4, 1) !== "" || sub(s, 4, 4) !== "")
                throw Error("incorrect range");
        }
        let calls = 0;
        const start = {valueOf() { calls++; return 129; }};
        console.log(copy(text, start, 130).charCodeAt(0), calls);
        console.log(sub(text, 131, 130).charCodeAt(0));
        "#)
    .unwrap();
    assert!(r.error.is_none(), "{:?}", r.errput);
    assert_eq!(r.output, ["56481 1", "55296"]);
}

#[test]
fn match_and_split_cover_inline_and_spilled_ranges() {
    let r = run(
        r#"
        for (const n of [31, 32, 33, 65]) {
            const s = "ab ".repeat(n) + "z";
            const words = s.match(/[a-z]+/g);
            const groups = s.match(/(a)(b)/g);
            if (words.length !== n + 1 || words[n] !== "z" ||
                groups.length !== n || groups[n - 1] !== "ab" || RegExp.$2 !== "b")
                throw Error("match");
            for (const sep of [/ /, /\s+/, /(?= )/]) {
                const parts = s.split(sep);
                const limited = s.split(sep, 32);
                if (parts.length !== n + 1 || limited.length !== 32 ||
                    limited.join("|") !== parts.slice(0, 32).join("|"))
                    throw Error("split");
            }
            const empty = s.split(/(?= )/);
            console.log(empty.join("") === s, RegExp.lastMatch.length, RegExp.rightContext === " z");
        }
        "#,
    )
    .unwrap();
    assert!(r.error.is_none(), "{:?}", r.errput);
    assert_eq!(r.output, ["true 0 true"; 4]);
}

#[test]
fn exec_updates_last_index_and_honors_frozen_descriptors() {
    let r = run(r#"
        const re = /!/g;
        for (let i = 0; i < 500; i++) {
            if (re.exec("a!b").index !== 1 || re.lastIndex !== 2 ||
                re.exec("a!b") !== null || re.lastIndex !== 0)
                throw Error("exec");
        }
        Object.freeze(re);
        for (const subject of ["no", "yes!"]) {
            try { re.exec(subject); }
            catch (e) { console.log(e.name, re.lastIndex); }
        }
        "#)
    .unwrap();
    assert!(r.error.is_none(), "{:?}", r.errput);
    assert_eq!(r.output, ["TypeError 0"; 2]);
}
