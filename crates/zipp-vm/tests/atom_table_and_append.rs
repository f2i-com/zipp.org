//! String table reads and inlined field updates must remain observable in order.

#[test]
fn watched_string_table_observes_alias_writes_and_replacement() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        let kind = {start: "openTag", end: "closeTag", text: "plainText", other: "other"};
        function classify(x) {
            if (x === kind.start) return kind.end;
            if (kind.end === x) return kind.start;
            if (x !== kind.text) return kind.other;
            return kind.text;
        }
        let hits = 0;
        for (let i = 0; i < 2000; i++)
            hits += classify(i & 1 ? "openTag" : "closeTag") === "openTag";
        const alias = kind;
        console.log(hits, classify(["open", "Tag"].join("")), classify("plainText"));
        alias.end = "newEnd";
        console.log(classify("openTag"), classify("closeTag"), classify("newEnd"));
        kind = {start: "a", end: "b", text: "c", other: "d"};
        console.log(classify("newEnd"), classify("b"));

        const table = {a: "north", b: "east", c: "south", d: "west"};
        function north(x) { return x === table.a; }
        for (let i = 0; i < 2000; i++) north("north");
        let reads = 0;
        Object.defineProperty(table, "a", {get() { reads++; return "west"; }});
        console.log(north("north"), north("west"), reads);
        delete table.a;
        console.log(north(undefined));
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            "1000 closeTag plainText",
            "newEnd other openTag",
            "d a",
            "false true 2",
            "true",
        ]
    );
}

#[test]
fn literal_branches_compare_packed_lengths_and_fall_back_for_other_values() {
    let out = zipp_vm::run(
        r#"
        function code(x) {
            if (x === "ab") return 1;
            if ("ab\0" === x) return 2;
            if (x === "abcdefgh") return 3;
            if (x === "abcdefghij") return 4;
            if (x !== "λx") return 0;
            return 5;
        }
        const inputs = JSON.parse('["ab","ab\\u0000","ab\\u0000\\u0000","ac","abcdefgh","abcdefghij","λx"]');
        let sum = 0;
        for (let i = 0; i < 3500; i++) sum += code(inputs[i % inputs.length]);
        console.log(sum, inputs.map(code).join(","));
        console.log(code(null), code({}), code(23), code(new String("ab")), code("ab" + "\0"));
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["7500 1,2,0,0,3,4,5", "0 0 0 0 2"]);
}

#[test]
fn appended_text_is_visible_once_to_the_read_after_the_call() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        const adapter = {
            append(node, text) {
                if (node.active) {
                    node.value += text;
                    return;
                }
                throw "inactive";
            }
        };
        function write(node, token) {
            adapter.append(node, token.chars);
            if (!token.inspect) return;
            console.log(node.value);
        }
        const n = {active: true, value: ""};
        const t = {chars: "x", inspect: false};
        for (let i = 0; i < 1500; i++) write(n, t);
        console.log(n.value.length);
        n.value = "A";
        let reads = 0;
        write(n, {chars: "B", get inspect() { reads++; return n.value === "AB"; }});
        try {
            write(n, {chars: "C", get inspect() { throw n.value; }});
        } catch (e) { console.log(e, reads); }
        let calls = 0;
        write(n, {chars: {toString() { calls++; return "D"; }}, inspect: true});
        adapter.append = (node, text) => { node.value += "@" + text; };
        write(n, t);
        console.log(n.value, calls);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["1500", "AB", "ABC 1", "ABCD", "ABCD@x 1"]);
}
