//! A false start inside a string can overlap a real hit. The first match
//! belongs to the caller and all later matches must start after its end.

#[test]
fn literal_growth_and_match_state() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        const re = /aba/g;
        const subject = "aba-aba-aaba-aba-ab";
        for (let i = 0; i < 500; i++) {
            const result = subject.replace(re, "abacus");
            if (result !== "abacus-abacus-aabacus-abacus-ab") throw result;
            if (RegExp.rightContext !== "-ab" || re.lastIndex !== 0) throw "statics";
            if (subject.replaceAll("aba", "abacus") !== result) throw "replaceAll";
            if ("aaaaa".replaceAll("aa", "b") !== "bba") throw "overlap";
            if ("🐾🐾".replaceAll("🐾", "é") !== "éé") throw "unicode";
            if (subject.replace(re, "$&") !== subject) throw "unchanged";
        }
        const pattern = /x/;
        let calls = 0;
        pattern.lastIndex = { valueOf() { calls++; pattern.compile("a", "g"); return 2; } };
        const match = "xxax".match(pattern);
        console.log(calls, match[0], match.index, match.input, pattern.lastIndex);
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["1 a 2 xxax 3"]);
}
