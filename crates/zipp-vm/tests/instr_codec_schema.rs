//! Lite's subtractive instruction set must not renumber the native Python cache,
//! while still emitting `wasm-lite` guards so `wasm-lite` + `zbc-codec` builds cleanly.
#[path = "../../zipp-bytecode/build/instr_codec.rs"]
mod instr_codec;

fn strip_lite_guards(generated: &str) -> String {
    let mut out = String::with_capacity(generated.len());
    let mut lines = generated.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed == "#[cfg(not(feature = \"wasm-lite\"))]" {
            continue;
        }
        if trimmed == "#[cfg(feature = \"wasm-lite\")]" {
            // Skip the paired `wasm-lite` decode error arm on the next line.
            let _ = lines.next();
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[test]
fn lite_exclusions_preserve_the_complete_codec_schema() {
    let source = include_str!("../../zipp-bytecode/src/bytecode.rs");
    let full_source = source.replace("#[cfg(not(feature = \"wasm-lite\"))]", "");
    let generated = instr_codec::generate(source);
    let full_generated = instr_codec::generate(&full_source);
    // Tag numbers and INSTR_VARIANTS must be byte-for-byte identical once the
    // `wasm-lite` compile guards are stripped.
    assert_eq!(strip_lite_guards(&generated), full_generated);
    assert!(generated.contains("Instr::PyArith {"));
    assert!(generated.contains("Instr::PyCall {"));
    assert!(generated.contains("fn enc_PyArithOp"));
    // Lite-excluded variants must emit compile guards and decode rejections for
    // `wasm-lite` + `zbc-codec` builds.
    assert!(generated.contains("#[cfg(not(feature = \"wasm-lite\"))]"));
    assert!(generated.contains("is not enabled in wasm-lite builds"));
}

#[test]
fn unrelated_conditional_variants_are_still_rejected() {
    let source = include_str!("../../zipp-bytecode/src/bytecode.rs").replacen(
        "#[cfg(not(feature = \"wasm-lite\"))]",
        "#[cfg(feature = \"python\")]",
        1,
    );
    assert!(std::panic::catch_unwind(|| instr_codec::generate(&source)).is_err());
}
