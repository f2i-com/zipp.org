//! Packed ASCII stores its marker in the same byte as the eighth character.
//! Check both case conversions against per-character arithmetic.
#[test]
fn packed_ascii_case_in_each_lane() {
    let run = zipp_vm::run(
        r#"
function lower(s) { return s.toLowerCase(); }
function upper(s) { return s.toUpperCase(); }
for (let lane = 0; lane < 8; ++lane) {
    for (let n = 0; n < 128; ++n) {
        const s = "Z".repeat(lane) + String.fromCharCode(n) + "a".repeat(7 - lane);
        const lo = lower(s), hi = upper(s);
        if (lo.length !== 8 || hi.length !== 8) throw Error("changed length");
        for (let i = 0; i < 8; ++i) {
            const c = s.charCodeAt(i);
            if (lo.charCodeAt(i) !== (c >= 65 && c <= 90 ? c + 32 : c) ||
                hi.charCodeAt(i) !== (c >= 97 && c <= 122 ? c - 32 : c))
                throw Error("bad lane " + lane + " byte " + n);
        }
    }
}
"#,
    )
    .unwrap();
    assert!(run.error.is_none(), "{:?}", run.error);
}

#[test]
fn adjacent_reads_and_mixed_strict_equality() {
    let run = zipp_vm::run(
        r#"
function equal(pair) { return pair.a === pair.b; }
function branch(pair) { if (pair.a !== pair.b) return 0; return 1; }
const marker = {};
const pairs = [
    {a: NaN, b: NaN}, {a: 0, b: -0},
    {a: 1.5, b: 1}, {a: 1.5, b: 1.5},
    {a: false, b: 0}, {a: undefined, b: undefined},
    {a: marker, b: {}}, {a: marker, b: marker},
    {a: "abc", b: "abc\0"}, {a: "AbC".toLowerCase(), b: "abc"}
];
for (let i = 0; i < 2400; ++i) {
    const p = pairs[i % pairs.length];
    if (equal(p) !== !!(i & 1) || branch(p) !== (i & 1))
        throw Error("pair " + i);
}
let calls = 0;
const changed = {
    b: 0,
    get a() { this.b = ++calls; return calls; }
};
if (!equal(changed) || !branch(changed) || calls !== 2) throw Error("getter order");
if (!equal(42) || !branch(false)) throw Error("primitive receiver");
"#,
    )
    .unwrap();
    assert!(run.error.is_none(), "{:?}", run.error);
}
