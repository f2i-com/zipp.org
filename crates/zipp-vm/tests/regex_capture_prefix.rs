//! A required captured prefix can discard impossible literal positions.
//! Every possible match must still pass through the original executor.

#[test]
fn capture_prefix_respects_resume_captures_and_fallbacks() {
    let result = zipp_vm::run(
        r#"
        "use strict";
        function exec(re, value) { return re.exec(value); }
        const optional = /([AB][ \t]*):/g;
        const number = /([\r\n][ \t]*(?:\d+))\.(?:\s|$)/g;
        const sticky = /([AB][ \t]*):/y;
        const indexed = /([AB][ \t]*):/dg;
        for (let i = 0; i < 512; i++) {
            const prefix = "x:".repeat(i % 9);
            const s = prefix + "A:B \t:";
            let m = exec(optional, s);
            if (!m || m.index !== prefix.length || m[1] !== "A") throw i;
            m = exec(optional, s);
            if (!m || m[1] !== "B \t" || optional.lastIndex !== s.length) throw i;
            if (exec(optional, s) !== null || optional.lastIndex !== 0) throw i;
            sticky.lastIndex = prefix.length;
            if (exec(sticky, s)[1] !== "A") throw i;
            sticky.lastIndex = 1;
            if (exec(sticky, "x?A:") !== null || sticky.lastIndex !== 0) throw i;
            number.lastIndex = 1;
            m = exec(number, "0.x.\n42.x\r\t9. ");
            if (!m || m[1] !== "\r\t9" || number.lastIndex !== 14) throw i;
            number.lastIndex = 2;
            if (exec(number, "\n1. x.") !== null || number.lastIndex !== 0) throw i;
        }
        const m = exec(indexed, "😀A :");
        console.log(m.index, indexed.lastIndex, m.indices[1].join(","));
        console.log(exec(/([AB][ ]*):|X/g, "X")[0], exec(/([AB][ ]*)?:/g, ":")[0]);
        console.log(exec(/([AB][ ]*(?:\d+)?):/g, "B:")[0], exec(/([AB][ ]*):/gi, "a:")[1]);
        Object.defineProperty(optional, "lastIndex", {writable: false});
        try { exec(optional, "x:"); } catch (e) { console.log(e instanceof TypeError); }
        "#,
    )
    .unwrap();
    assert_eq!(result.error, None, "{:?}", result.errput);
    assert_eq!(result.output, ["2 5 2,4", "X :", "B: a", "true"]);
}
