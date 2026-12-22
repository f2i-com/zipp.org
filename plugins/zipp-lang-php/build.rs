use std::path::{Path, PathBuf};

#[path = "../../crates/zipp-vm/build/minify.rs"]
mod minify;

#[cfg(feature = "precompile-runtime")]
#[path = "../runtime_seed.rs"]
mod runtime_seed;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let rt_dir = Path::new("../../crates/zipp-vm/src/lang/php/runtime");
    let stub_dir = out.join("phpsrc").join("runtime");
    std::fs::create_dir_all(&stub_dir).expect("mkdir phpsrc/runtime");

    const PARTS: &[&str] = &[
        "core.js",
        "array.js",
        "oop.js",
        "stdlib.js",
        "preg.js",
        "params.js",
        "spl_reflection.js",
        "streams.js",
        "dates.js",
        "extra.js",
        "sapi.js",
        "db.js",
        "entry.js",
    ];
    let mut combined = String::new();
    for (i, name) in PARTS.iter().enumerate() {
        let src_path = rt_dir.join(name);
        println!("cargo:rerun-if-changed={}", src_path.display());
        let raw = std::fs::read_to_string(&src_path)
            .unwrap_or_else(|e| panic!("read {}: {e}", src_path.display()));
        let stripped = minify::strip_javascript(&raw.replace("\r\n", "\n"));
        if i > 0 {
            combined.push('\n');
        }
        combined.push_str(&stripped);
        let stub = stub_dir.join(name);
        if std::fs::read(&stub).ok().as_deref() != Some(b"".as_slice()) {
            std::fs::write(&stub, b"").expect("write stub");
        }
    }
    #[cfg(feature = "precompile-runtime")]
    runtime_seed::write(&out, &combined, "__zipp_php_entry");
    let compressed = zipp_plugin_api::lz::compress(combined.as_bytes());
    let dst = out.join("php_runtime.zlz1");
    if std::fs::read(&dst).ok().as_deref() != Some(compressed.as_slice()) {
        std::fs::write(&dst, &compressed).expect("write php_runtime.zlz1");
    }
}
