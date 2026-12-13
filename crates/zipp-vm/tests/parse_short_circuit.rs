#[test]
fn trivia_and_short_circuit_precedence() {
    let out = zipp_vm::run(
        "\u{feff} /* start */--> comment\n\
         let n=0, a=null, x=2;\n\
         <!-- comment\n\
         const f = () => { return /*\u{2028}*/ 99; };\n\
         const b = true || false && ++n;\n\
         const c = (false || a) ?? (x/**/ / 2 && 7);\n\
         const d = (a ?? 0) || true && (x < 3 ? 5 : 9);\n\
         x-- > 1;\n\
         console.log(b, c, d, n, f(), x, null\u{a0}?? null ?? 6);",
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.errput);
    assert_eq!(out.output.join("\n").trim(), "true 7 5 0 undefined 1 6");
}

#[test]
fn reject_mixed_chains_and_unparenthesized_arrows() {
    for bad in [
        "x ?? y && z",
        "x || y ?? z",
        "x && y ?? z",
        "x ?? y || z",
        "x ?? () => {}",
        "x || () => {}",
        "x && () => {}",
        "() => {} ? x : y",
        "() => {} || x",
    ] {
        assert!(zipp_vm::compile_to_text(bad, false).is_err(), "{bad}");
    }
    for good in [
        "x ?? (y && z)",
        "(x || y) ?? z",
        "x || (() => {}) && y",
        "(() => {}) ? x : y",
    ] {
        assert!(zipp_vm::compile_to_text(good, false).is_ok(), "{good}");
    }
}
