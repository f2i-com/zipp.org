//! Fused slice and match must observe changes even when the shape is stable.

const WARM: &str = r#"
    "use strict";
    const re = /^[a-z]+/;
    function first(text, start) {
        const m = text.slice(start).match(re);
        if (!m) return '-';
        const [word] = m;
        return word;
    }
    for (let i = 0; i < 1400; i++) {
        if (first("xxabc!", 2) !== "abc") throw i;
    }
    let count = 0;
"#;

#[test]
fn slice_match_checks_live_values_after_warmup() {
    // Warm a fresh VM per override so each case exercises the original
    // optimized site, independent of invalidation by an earlier mutation.
    for (receiver, key, replacement) in [
        ("String.prototype", "'slice'", "return 'changed!'"),
        ("String.prototype", "'match'", "return ['changed']"),
        ("RegExp.prototype", "Symbol.match", "return ['changed']"),
        ("RegExp.prototype", "'exec'", "return ['changed']"),
        ("re", "Symbol.match", "return ['changed']"),
        ("re", "'exec'", "return ['changed']"),
    ] {
        let src = format!(
            "{WARM}
             const obj = {receiver}, key = {key}, saved = obj[key];
             obj[key] = function() {{ count++; {replacement}; }};
             const result = first('xxabc!', 2);
             obj[key] = saved;
             console.log(result, count, first('xxrestored?', 2));"
        );
        let out = zipp_vm::run(&src).unwrap();
        assert_eq!(out.error, None, "{receiver} {key}: {:?}", out.errput);
        assert_eq!(out.output, ["changed 1 restored"], "{receiver} {key}");
    }
}

#[test]
fn slice_match_observes_getters_and_preserves_sliced_statics() {
    let src = format!(
        "{WARM}{}",
        r#"
        console.log(first('xx123', 2), RegExp.input, RegExp.lastMatch, RegExp.rightContext);
        const saved = String.prototype.match;
        Object.defineProperty(String.prototype, 'match', {
            configurable: true,
            get() { count++; return saved; }
        });
        const word = first('xxvalue?', 2);
        Object.defineProperty(String.prototype, 'match', {
            configurable: true, writable: true, value: saved
        });
        console.log(word, count, RegExp.input, RegExp.lastMatch, RegExp.rightContext);
        const arg = { valueOf() {
            count++;
            re.exec = function() { count++; return ['observed']; };
            return 2;
        }};
        console.log(first('xxabc', arg), count);
        "#
    );
    let out = zipp_vm::run(&src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        ["- abc! abc !", "value 1 value? value ?", "observed 3"]
    );
}
