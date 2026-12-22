//! Build script for `zipp-plugin-node`:
//! Compresses all Node.js compatibility JavaScript polyfills from
//! `crates/zipp-vm/src/lang/js/node/` with `zipp_plugin_api::lz::compress` (ZLZ1),
//! shrinking ~386 KB of raw JS down to ~115 KB inside `zipp_plugin_node.dll`.

use std::env;
use std::fs;
use std::path::PathBuf;

const PARTS: &[(&str, &str)] = &[
    ("bootstrap", "bootstrap.js"),
    ("primordials", "primordials.js"),
    ("timers", "timers.js"),
    ("clone", "clone.js"),
    ("url_whatwg", "url_whatwg.js"),
    ("web_events", "web_events.js"),
    ("process", "process.js"),
    ("cjs", "cjs.js"),
    ("builtin/path", "builtins/path.js"),
    ("builtin/events", "builtins/events.js"),
    ("builtin/util", "builtins/util.js"),
    ("builtin/fs", "builtins/fs.js"),
    ("builtin/os", "builtins/os.js"),
    ("builtin/tty", "builtins/tty.js"),
    ("builtin/url", "builtins/url.js"),
    ("builtin/module", "builtins/module.js"),
    ("builtin/assert", "builtins/assert.js"),
    ("builtin/buffer", "builtins/buffer.js"),
    ("builtin/crypto", "builtins/crypto.js"),
    ("builtin/stream", "builtins/stream.js"),
    ("builtin/readline", "builtins/readline.js"),
    ("builtin/string_decoder", "builtins/string_decoder.js"),
];

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let node_dir = manifest_dir.join("../../crates/zipp-vm/src/lang/js/node");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let mut table = String::from("pub static COMPRESSED_PARTS: &[(&str, &[u8])] = &[\n");
    for (i, (name, rel)) in PARTS.iter().enumerate() {
        let src_path = node_dir.join(rel);
        println!("cargo:rerun-if-changed={}", src_path.display());
        let raw = fs::read(&src_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", src_path.display()));
        let compressed = zipp_plugin_api::lz::compress(&raw);
        let bin_name = format!("part_{i:02}.zlz1");
        fs::write(out_dir.join(&bin_name), &compressed).unwrap();
        table.push_str(&format!(
            "    ({name:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{bin_name}\"))),\n"
        ));
    }
    table.push_str("];\n");
    fs::write(out_dir.join("node_parts.rs"), table).unwrap();
}
