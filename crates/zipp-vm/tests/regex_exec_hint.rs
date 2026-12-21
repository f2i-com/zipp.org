//! A mandatory-byte hint belongs to one compiled pattern. Every successful
//! match and every observable lastIndex operation must retain exec semantics.

#[test]
fn exec_hint_respects_recompile_last_index_and_own_methods() {
    let result = zipp_vm::run(
        r##"
        "use strict";
        function lookup(re, str) { return re.exec(str); }
        function warm(re) {
            for (let i = 0; i < 750; i++) {
                if (lookup(re, i & 1 ? "xx" : "abc def") !== null) throw i;
            }
        }
        const r = /([AB][ \t]*):/g;
        warm(r);
        console.log(lookup(r, "x:A:")[1], r.lastIndex);
        console.log(lookup(r, "xx"), r.lastIndex);
        r.lastIndex = 1;
        console.log(lookup(r, "A:"), r.lastIndex);
        r.compile("([xy])#", "g");
        const match = lookup(r, "x#");
        console.log(match.index, match[1], r.lastIndex);
        warm(r);
        r.compile("ab|z", "ig");
        console.log(lookup(r, "Z")[0], r.lastIndex);
        const sticky = /([AB][ \t]*):/y;
        warm(sticky);
        sticky.lastIndex = 2;
        console.log(lookup(sticky, "xxB:")[1], sticky.lastIndex);
        sticky.lastIndex = 0;
        console.log(lookup(sticky, "xxB:"), sticky.lastIndex);
        const guarded = /([AB][ \t]*):/g;
        warm(guarded);
        guarded.lastIndex = {valueOf() { guarded.compile("q", "g"); return 0; }};
        console.log(lookup(guarded, "q")[0]);
        warm(guarded);
        Object.defineProperty(guarded, "lastIndex", {writable: false});
        try { lookup(guarded, "xx"); } catch(e) { console.log(e instanceof TypeError); }
        const custom = /([AB][ \t]*):/g;
        warm(custom);
        custom.exec = function(s) { return "own-" + s; };
        console.log(lookup(custom, "x"));
        "##,
    )
    .unwrap();
    assert_eq!(result.error, None, "{:?}", result.errput);
    assert_eq!(
        result.output,
        ["A 4", "null 0", "null 0", "0 x 2", "Z 1", "B 4", "null 0", "q", "true", "own-x"]
    );
}
