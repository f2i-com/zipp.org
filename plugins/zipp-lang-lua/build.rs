use std::path::{Path, PathBuf};

#[path = "../../crates/zipp-vm/build/minify.rs"]
mod minify;

/// Writes the runtime, without its comments and compressed, to `OUT_DIR`, and
/// what it compiles to, so that a program does not wait for that.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../crates/zipp-vm/build/minify.rs");
    let mut runtime = String::new();
    for name in ["core.js", "string.js", "lib.js"] {
        let path = Path::new("src/runtime").join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let text = minify::strip_javascript(&text.replace("\r\n", "\n"));
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            runtime.push_str(line);
            runtime.push('\n');
        }
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let write = |name: &str, data: &[u8]| {
        std::fs::write(out.join(name), zipp_plugin_api::lz::compress(data)).unwrap_or_else(|e| panic!("write {name}: {e}"));
    };
    write("lua_runtime.zlz1", runtime.as_bytes());
    #[cfg(feature = "precompile-runtime")]
    {
        runtime.push_str("$start_program();\n");
        write("lua_runtime.zbc.zlz1", &zipp_vm::zbc::encode_js_source(&runtime, false).expect("compile the runtime"));
    }
}
