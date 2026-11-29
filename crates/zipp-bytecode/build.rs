use std::path::{Path, PathBuf};

#[path = "build/instr_codec.rs"]
mod instr_codec;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build/instr_codec.rs");
    println!("cargo:rerun-if-changed=src/bytecode.rs");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let bytecode = std::fs::read_to_string("src/bytecode.rs").expect("read src/bytecode.rs");
    let generated = instr_codec::generate(&bytecode);
    write_if_changed(&out.join("instr_codec.rs"), &generated);
}

fn write_if_changed(dst: &Path, text: &str) {
    if std::fs::read_to_string(dst).ok().as_deref() == Some(text) {
        return;
    }
    std::fs::write(dst, text).unwrap_or_else(|e| panic!("write {}: {e}", dst.display()));
}
