//! Optimized exec must start on a code point boundary in Unicode mode,
//! including when only a capture length and the match index are observed.

#[test]
fn warm_exec_normalizes_mid_pair_last_index_only_for_unicode() {
    let result = zipp_vm::run(
        r#"
        function read(re, s) {
            let sum = 0;
            for (let i = 0; i < 2048; ++i) {
                re.lastIndex = 2;
                const m = re.exec(s);
                if (!m) return -1;
                sum += 10 * m.index + m[1].length;
            }
            return sum;
        }
        const str = 'A\uD83D\uDCA1B';
        const global = /(.)(.)/gu;
        for (let i = 0; i < 24; ++i) read(global, str);
        for (const re of [global, /(.)(.)/uy, /(.)(.)/gv, /(.)(.)/vy, /(.)(.)/g, /(.)(.)/y]) {
            console.log(read(re, str), re.lastIndex);
        }
        console.log(read(global, 'AB\uDCA1C'), global.lastIndex);
        console.log(read(/(B)(.)/uy, 'A\uD83D\uDCA1BC'));
        "#,
    )
    .unwrap();
    assert_eq!(result.error, None, "{:?}", result.errput);
    // Within a pair, Unicode reads index 1 and length 2. Code-unit mode
    // and an unpaired trailing surrogate read index 2 and length 1.
    assert_eq!(
        result.output,
        ["24576 4", "24576 4", "24576 4", "24576 4", "43008 4", "43008 4", "43008 4", "-1"]
    );
}
