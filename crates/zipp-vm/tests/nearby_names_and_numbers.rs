//! Name reuse must not collapse the contiguous exclusion lists used by
//! object rest. Decimal and prefixed tokens retain their original syntax.
#[test]
fn property_reads_and_number_spellings() {
    let out = zipp_vm::run(
        r#"
function read(o) {
    const marker = "\ud800";
    const a = o.x + o.x + o.y;
    const {y, x, ...r} = o;
    let b, c, rest;
    ({x: b, y: c, ...rest} = o);
    if (Object.keys(rest).join() !== "z" || Object.keys(r).join() !== "z")
        throw Error("bad exclusion list");
    return [a, x, y, b, c, r.z + rest.z, marker.charCodeAt(0), o.\u0061].join(",");
}
const item = {x: 3, y: 5, z: 7};
for (let i=0; i<300; i++) read(item);
console.log(read(item));
console.log([.125, 5., 1_2.5_0E+0_2, 1e-2, 0xF_F, 0b10_01, 0o7_1, 1_000n, 0xABCDE_Fn].join(","));
console.log(String(0x1_0000_0000_0000_0000_0000_0000_0000_0000n));
"#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.errput);
    assert_eq!(
        out.output.join("\n").trim(),
        "11,3,5,3,5,14,55296,\n0.125,5,1250,0.01,255,9,57,1000,11259375\n340282366920938463463374607431768211456"
    );
}

#[test]
fn repeated_literals_preserve_marker_and_regexp_indices() {
    let out = zipp_vm::run(
        r#"
function check(o) {
    const lone = "\ud800", text = "\ufffdd800";
    const key = "word";
    const matched = /word/i.test(o.word) && /word/g.exec(o[key])[0] === key;
    return [lone.charCodeAt(0), text.charCodeAt(0), text.length, matched, o["word"]].join(",");
}
const item = {word: "word"};
for (let i = 0; i < 500; i++) check(item);
console.log(check(item));
function ordinary() { return "\ufffdd801"; }
function marker() { return "\ud801"; }
const normal = ordinary(), surrogate = marker();
console.log(normal.length, surrogate.length, normal === surrogate, surrogate === "\ud801");
"#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.errput);
    assert_eq!(
        out.output.join("\n").trim(),
        "55296,65533,5,true,word\n5 1 false true"
    );
}

#[test]
fn separators_cannot_cross_token_boundaries() {
    for bad in [
        "1_.0", "1._2", "1e_3", "1e+_3", "1e3_", "0x_1", "0o1__2", "0b_10", "1_n", "0_1", "1.1n",
        "0x1ng", "1e+", "1_",
    ] {
        assert!(zipp_vm::compile_to_text(bad, false).is_err(), "{bad}");
    }
}
