//! Exercise both ways of the lookup caches and a dynamic call with live
//! captured values, including mutations after the sites have warmed up.
#[test]
fn collection_versions_and_key_identity() {
    let out = zipp_vm::run(
        r#"
"use strict";
const x = {}, y = {};
const keys = ["a", "a\0", "abcdefg", "abcdefgh", "abcdefghi", x, y, 0];
const m = new Map(), s = new Set();
function check(k, expected) {
    if (!m.has(k) || !s.has(k) || m.get(k) !== expected) throw Error("stale hit");
}
for (let i=0; i<keys.length; i++) {
    m.set(keys[i], i);
    s.add(keys[i]);
}
let changes = 0;
for (let i=0; i<24000; i++) {
    const j = i & 7, k = keys[j];
    check(k, j);
    if (i % 31 === 0) {
        m.delete(k);
        s.delete(k);
        if (m.get(k) !== undefined || m.has(k) || s.has(k)) throw Error("stale version");
        m.set(k, -1);
        s.add(k);
        check(k, -1);
        m.set(k, j);
        changes++;
    }
}
console.log(changes);
"#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output.join("\n").trim(), "775");
}

#[test]
fn nested_dynamic_calls_preserve_captures_on_return_and_throw() {
    let out = zipp_vm::run(
        r#"
"use strict";
function factory(a) {
    return function(call, n) {
        const before = a;
        const v = call(n, a, 3, 4);
        if (before !== a) throw Error("lost capture");
        return v+a;
    };
}
const left = factory(12), right = factory(34);
function add(n,a,c,d) { return n + a + c + d; }
function sub(n,a,c,d) { if (n === 22001) throw 81; return n + a - c - d; }
let total=0;
for (let i=0; i<24000; i++) {
    const fn = (i&2) ? left : right;
    try {
        const v = fn((i&1) ? sub : add, i);
        const expected = i + ((i&2) ? 24 : 68) + ((i&1) ? -7 : 7);
        if (v !== expected) throw Error("bad result");
        total++;
    } catch (e) { if (e !== 81 || i !== 22001) throw e; }
}
console.log(total);
"#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output.join("\n").trim(), "23999");
}
