//! Node 24.19.0 reference output for a shared rope on both sides of +=.

#[test]
fn shared_rope_suffix_and_self_append() {
    let out = zipp_vm::run(
        r#"
"use strict";
function append(node, text) { node.value += text; }
const head = "H".repeat(30), end = "s".repeat(24) + "\0";
const hi = String.fromCharCode(0xd83d), lo = String.fromCharCode(0xde42);
const a = {value: ""}, b = {value: lo};
for (let i = 0; i < 2048; i++) {
    a.value = head;
    append(a, hi);
}
append(b, end);
const prefix = a.value, suffix = b.value;
append(a, suffix);
append(a, "");
append(a, a.value);
const pair = a.value;
for (let i = 0; i < 24; i++) {
    append(a, suffix);
    append(a, "\0");
}
append(b, "!");
let calls = 0;
append(a, {valueOf() { calls++; return "?"; }});
const expected = (head + String.fromCodePoint(0x1f642) + end).repeat(2);
console.log(prefix === head + hi, suffix === lo + end, b.value === lo + end + "!");
console.log(pair === expected, pair.length, pair.codePointAt(30));
console.log(calls, a.value.length, a.value === expected + (lo + end + "\0").repeat(24) + "?");
"#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        ["true true true", "true 114 128578", "1 763 true"]
    );
}
