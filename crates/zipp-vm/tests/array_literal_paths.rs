//! Array literals and short split results must remain independent as storage is reused.

#[test]
fn spread_after_push_observes_prototypes_getters_and_iterators() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function copy(a, tail) {
            const b = [1, ...a, tail, 5];
            return b.slice();
        }
        let total = 0;
        for (let i = 0; i < 4000; ++i) {
            const a = [2];
            a.push(3);
            const b = copy(a, 4);
            b[1] = 9;
            total += a[0] + b[2] + b[3] + b[4];
        }
        const sparse = [2, , 4];
        const proto = Object.create(Array.prototype);
        proto[1] = 7;
        Object.setPrototypeOf(sparse, proto);
        let calls = 0;
        const getter = [2, 3];
        Object.defineProperty(getter, 1, { get() { ++calls; return 8; } });
        const custom = [2, 3];
        custom[Symbol.iterator] = function* () { ++calls; yield 9; };
        console.log(total, copy(sparse, 6).join(), copy(getter, 6).join(),
                    copy(custom, 6).join(), calls);
        "#,
    )
    .unwrap();
    assert_eq!(out.output, ["56000 1,2,7,4,6,5 1,2,8,6,5 1,9,6,5 2"]);
}

#[test]
fn small_splits_keep_limits_empty_parts_and_regexp_statics() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function cut(s, limit) { return s.split(/[,;]/, limit); }
        const saved = cut("a,,b;", 4);
        let n = 0;
        for (let i = 0; i < 4000; i++) {
            const parts = cut("a,b;c,d;e", 1 + (i % 5));
            n += parts.length;
            parts[0] = "changed";
        }
        const capped = cut("one,two;three,four", 2);
        console.log(n, saved.join("|"), capped.join("|"), RegExp.lastMatch, RegExp.input);
        console.log("x12".split(/(?=\d)/).join("|"), "x y z".split(/\s+/).join("|"));
        "#,
    )
    .unwrap();
    assert_eq!(
        out.output,
        ["12000 a||b| one|two ; one,two;three,four", "x|1|2 x|y|z"]
    );
}
