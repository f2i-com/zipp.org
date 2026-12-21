//! Short RegExp exec probes must return the first byte on a hit and only
//! reject a search when a byte required by the entire expression is absent.

#[test]
fn bounded_search_respects_offsets_and_the_first_occurrence() {
    let result = zipp_vm::run(
        r#"
        "use strict";
        function exec(re, s) { return re.exec(s); }
        const marker = /\[/g;
        let checked = 0;
        for (let n = 0; n <= 260; n++) {
            const text = "x".repeat(n);
            const subject = "[_" + text + "[[";
            marker.lastIndex = 2;
            let m = exec(marker, subject);
            if (!m || m.index !== n + 2 || marker.lastIndex !== n + 3) throw n;
            m = exec(marker, subject);
            if (!m || m.index !== n + 3 || marker.lastIndex !== n + 4) throw n;
            if (exec(marker, subject) !== null || marker.lastIndex !== 0) throw n;
            if (exec(marker, text) !== null || marker.lastIndex !== 0) throw n;
            checked++;
        }
        console.log(checked);
        "#,
    )
    .unwrap();
    assert_eq!(result.error, None, "{:?}", result.errput);
    assert_eq!(result.output, ["261"]);
}

#[test]
fn mandatory_bytes_do_not_replace_the_matcher() {
    let result = zipp_vm::run(
        r#"
        "use strict";
        function exec(re, s) { return re.exec(s); }
        const before = /([\r\n][\t ]*)\*(?:[ \t\r\n*])/g;
        const after = /&(?:[#A-Za-z])/g;
        const sticky = /&(?:[#A-Za-z])/y;
        const optional = /([a-z]+)\*?|!/g;
        let matches = 0;
        for (let i = 0; i <= 256; i++) {
            const body = "x".repeat(i);
            if (exec(before, "\n" + body + "   ") !== null) throw i;
            if (exec(before, body + "x* ") !== null) throw i;
            const s = body + "\r\t * ";
            let m = exec(before, s);
            if (!m || m.index !== i || m[1] !== "\r\t " || before.lastIndex !== s.length) throw i;
            if (exec(before, s) !== null || before.lastIndex !== 0) throw i;
            if (exec(after, body + "& ") !== null) throw i;
            sticky.lastIndex = i;
            if (exec(sticky, body + " &a") !== null || sticky.lastIndex !== 0) throw i;
            sticky.lastIndex = i;
            if (exec(sticky, body + "&a")[0] !== "&a") throw i;
            matches++;
        }
        console.log(matches, exec(optional, "123456789!")[0]);
        const unicode = "😀 leading text &a";
        console.log(exec(after, unicode).index, after.lastIndex);
        Object.defineProperty(after, "lastIndex", {writable: false});
        try { exec(after, "no match in this subject"); }
        catch (e) { console.log(e instanceof TypeError, after.lastIndex); }
        "#,
    )
    .unwrap();
    assert_eq!(result.error, None, "{:?}", result.errput);
    assert_eq!(result.output, ["257 !", "16 18", "true 18"]);
}
