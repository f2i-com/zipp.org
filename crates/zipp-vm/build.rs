// Writes comment-stripped copies of the Python frontend's embedded library
// and runtime sources to `$OUT_DIR/pysrc/<same relative path>`, which
// `src/lang/python/frontend/mod.rs` embeds in place of the originals. The
// WebAssembly artifact carries this text verbatim, so comments are shipped
// bytes; see `build/minify.rs` for what is removed and why every line and
// column of code is preserved.
use std::path::{Path, PathBuf};

#[path = "build/minify.rs"]
mod minify;
#[path = "build/pyimports.rs"]
mod pyimports;
#[path = "build/sha256.rs"]
mod sha256;
#[path = "build/abi.rs"]
mod abi;

fn main() {
    // `jit_native`: the x86-64 code generator is compiled in. On ARM64 its
    // output is translated (`src/codegen/a64.rs`), under a feature of its own.
    println!("cargo:rustc-check-cfg=cfg(jit_native)");
    let on = |v: &str| std::env::var_os(v).is_some();
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if on("CARGO_FEATURE_JIT") && (arch == "x86_64" || arch == "aarch64" && on("CARGO_FEATURE_JIT_A64")) {
        println!("cargo:rustc-cfg=jit_native");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build/minify.rs");
    println!("cargo:rerun-if-changed=build/pyimports.rs");
    println!("cargo:rerun-if-changed=build/sha256.rs");
    println!("cargo:rerun-if-changed=build/abi.rs");
    println!("cargo:rerun-if-changed=src/lang/python/vm/py_tensor/args.rs");
    println!("cargo:rerun-if-changed=src/lang/python/vm/py_tensor/wire.rs");
    let root = Path::new("src/lang/python");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("pysrc");
    for dir in ["lib", "runtime"] {
        // A directory path makes cargo rescan everything under it.
        println!("cargo:rerun-if-changed={}", root.join(dir).display());
        mirror(&root.join(dir), &out.join(dir));
    }
    let php_rt = Path::new("src/lang/php/runtime");
    if php_rt.is_dir() {
        let php_out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"))
            .join("phpsrc")
            .join("runtime");
        println!("cargo:rerun-if-changed={}", php_rt.display());
        mirror(php_rt, &php_out);
    }
    let rust_rt = Path::new("src/lang/rust/runtime");
    if rust_rt.is_dir() {
        let rust_out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"))
            .join("rssrc")
            .join("runtime");
        println!("cargo:rerun-if-changed={}", rust_rt.display());
        mirror(rust_rt, &rust_out);
    }
    let gen = out.parent().unwrap();
    bundled(&root.join("lib"), "base", &gen.join("bundled.rs"));
    bundled(&root.join("lib"), "torch", &gen.join("bundled_torch.rs"));
    write_if_changed(&gen.join("package_abi.txt"), &abi::package_abi(Path::new(".")));
    for package in ["base", "torch"] {
        let names: Vec<String> = std::fs::read_to_string(root.join("lib/modules.txt"))
            .expect("read lib/modules.txt")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                (f.get(2) == Some(&package)).then(|| f[0].to_owned())
            })
            .collect();
        write_if_changed(&gen.join(format!("library_{package}.txt")), &names.join("\n"));
    }
    compress_node_parts(gen);
}

/// ZLZ1-compress Node's 21 JS runtime polyfill files (~386 KB raw -> ~115 KB)
/// into `$OUT_DIR/node_parts.rs` so core `zipp.exe` stays lightweight while
/// supporting full unmodified npm ESM/CJS applications out of the box.
fn compress_node_parts(gen: &Path) {
    const NODE_PARTS: &[(&str, &str)] = &[
        ("bootstrap", "bootstrap.js"),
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
    let node_dir = Path::new("src/lang/js/node");
    let mut table = String::from("const COMPRESSED_PARTS: &[(&str, &[u8])] = &[\n");
    for (i, (name, rel)) in NODE_PARTS.iter().enumerate() {
        let src_path = node_dir.join(rel);
        println!("cargo:rerun-if-changed={}", src_path.display());
        let raw = std::fs::read(&src_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", src_path.display()));
        let compressed = zipp_plugin_api::lz::compress(&raw);
        let bin_name = format!("node_part_{i:02}.zlz1");
        let dst = gen.join(&bin_name);
        if std::fs::read(&dst).ok().as_deref() != Some(compressed.as_slice()) {
            std::fs::write(&dst, &compressed).expect("write compressed node part");
        }
        table.push_str(&format!(
            "    ({name:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{bin_name}\"))),\n"
        ));
    }
    table.push_str("];\n");
    write_if_changed(&gen.join("node_parts.rs"), &table);
}

/// `$OUT_DIR/bundled.rs` / `bundled_torch.rs`: the rows of the bundled
/// library table (`lib/modules.txt`) of one package (`base`, `torch`), each
/// module with its source (the stripped copy) and its import statements,
/// which `mod.rs` includes as `BUNDLED_MODULES` / `TORCH_MODULES`.
fn bundled(lib: &Path, only: &str, dst: &Path) {
    use pyimports::ImportStmt;
    use std::fmt::Write;
    let list = std::fs::read_to_string(lib.join("modules.txt")).expect("read lib/modules.txt");
    let quote = |s: &str| format!("{s:?}");
    let mut out = String::from("&[\n");
    for line in list.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [name, file, package] = fields[..] else {
            panic!("lib/modules.txt: expected `name file package`, got {line:?}");
        };
        assert!(matches!(package, "base" | "torch"), "lib/modules.txt: unknown package {package:?}");
        if package != only {
            continue;
        }
        let source = std::fs::read_to_string(lib.join(file)).unwrap_or_else(|e| panic!("lib/{file}: {e}"));
        // The import statements as one string: `;` between statements, a
        // statement `i|a.b,c` (`import a.b, c`) or `2|m|x,y` (`from ..m
        // import x, y`; `2||x` without a module). Identical strings (the
        // aliases sharing a file) are stored once.
        let mut imports = Vec::new();
        for stmt in pyimports::imports(&source) {
            imports.push(match stmt {
                ImportStmt::Plain(v) => format!("i|{}", v.join(",")),
                ImportStmt::From(level, module, v) => format!("{level}|{}|{}", module.unwrap_or_default(), v.join(",")),
            });
        }
        writeln!(
            out,
            "    Bundled {{ name: {}, source: pysrc!({}), imports: {}, #[cfg(test)] file: {}, #[cfg(test)] package: {} }},",
            quote(name),
            quote(&format!("lib/{file}")),
            quote(&imports.join(";")),
            quote(file),
            quote(package),
        )
        .unwrap();
    }
    out.push(']');
    write_if_changed(dst, &out);
}

fn mirror(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).expect("create pysrc directory");
    let mut entries: Vec<_> = std::fs::read_dir(src)
        .unwrap_or_else(|e| panic!("read {}: {e}", src.display()))
        .map(|e| e.expect("directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().unwrap();
        if path.is_dir() {
            mirror(&path, &dst.join(name));
            continue;
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(_) => continue, // not UTF-8 text (e.g. a stray .pyc): never embedded
        };
        let stripped = match path.extension().and_then(|e| e.to_str()) {
            Some("py") => minify::strip_python(&text),
            Some("js") => minify::strip_javascript(&text),
            _ => continue,
        };
        assert_eq!(
            text.matches('\n').count(),
            stripped.matches('\n').count(),
            "stripping {} changed its line count",
            path.display()
        );
        write_if_changed(&dst.join(name), &stripped);
    }
}

/// Leave an unchanged file's mtime alone so dependents are not rebuilt.
fn write_if_changed(path: &Path, text: &str) {
    if std::fs::read_to_string(path).ok().as_deref() != Some(text) {
        std::fs::write(path, text).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
    }
}
