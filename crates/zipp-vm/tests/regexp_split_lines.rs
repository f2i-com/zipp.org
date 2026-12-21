//! RegExp split keeps CRLF together and publishes a fresh array even for
//! a miss. The limit counts output pieces, including empty pieces.

#[test]
fn line_splits_preserve_limits_empty_parts_and_identity() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function lines(s) { return s.split(/\r?\n|\r/g); }
        function limited(s, limit) { return s.split(/\r\n|\n|\r/, limit); }
        const inputs = [
            "", "no break", "\r", "\n", "\r\n", "a\r\nb\rc\n", "\n\n\n",
            "a\nb\nc\nd\ne", "\r\r\n\n\r\n", "😀\r\n\ud800\nç",
            "x".repeat(510) + "\r\n", "x".repeat(511) + "\r\n"
        ];
        const expected = [
            [""], ["no break"], ["", ""], ["", ""], ["", ""], ["a", "b", "c", ""],
            ["", "", "", ""], ["a", "b", "c", "d", "e"], ["", "", "", "", ""],
            ["😀", "\ud800", "ç"], ["x".repeat(510), ""], ["x".repeat(511), ""]
        ];
        for (let i = 0; i < 720; i++) {
            const k = i % inputs.length, s = inputs[k], parts = expected[k];
            const a = lines(s);
            if (JSON.stringify(a) !== JSON.stringify(parts)) throw i;
            a[0] = "changed";
            const limit = Math.floor(i / inputs.length) % 6;
            const b = limited(s, limit);
            if (a === b || JSON.stringify(b) !== JSON.stringify(parts.slice(0, limit))) throw i;
        }
        console.log(limited("a\nb\nc", 2.9).join("-"), limited("a\nb\nc", -1).length);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["a-b 3"]);
}

#[test]
fn split_respects_custom_methods_and_updates_only_successful_statics() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function parts(s, re, n) { return s.split(re, n); }
        const re = /\r?\n|\r/gy;
        re.lastIndex = 9;
        for (let i = 0; i < 500; i++) parts("one line", re);
        console.log(parts("a\nb\r\nc\rd", re, 2).join("-"), re.lastIndex);
        console.log(RegExp.lastMatch === "\r\n", RegExp.rightContext === "c\rd");
        parts("no match", re);
        parts("x\ny", re, 0);
        console.log(RegExp.lastMatch === "\r\n", RegExp.rightContext === "c\rd");
        console.log(parts("one\r\ntwo", /(\r?\n|\r)/g)[1] === "\r\n");
        let calls = 0;
        re[Symbol.split] = function(s, n) { calls++; return [this === re, s, n]; };
        console.log(parts("word", re, 4).join("-"), calls);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        ["a-b 9", "true true", "true true", "true", "true-word-4 1"]
    );
}
