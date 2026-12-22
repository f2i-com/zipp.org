use std::path::{Path, PathBuf};

#[path = "../../crates/zipp-vm/build/minify.rs"]
mod minify;
#[path = "../../crates/zipp-vm/build/pyimports.rs"]
mod pyimports;

use pyimports::ImportStmt;

#[cfg(feature = "precompile-runtime")]
#[path = "../runtime_seed.rs"]
mod runtime_seed;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let py_root = Path::new("../../crates/zipp-vm/src/lang/python");
    let rt_dir = py_root.join("runtime");
    let lib_dir = py_root.join("lib");
    let out_pysrc = out.join("pysrc");
    let out_rt = out_pysrc.join("runtime");
    std::fs::create_dir_all(&out_rt).expect("mkdir pysrc/runtime");

    // 1. Minify + ZLZ1-compress Python base, entry, and torch runtime JS separately (zero duplication).
    const BASE_PARTS: &[&str] = &[
        "core.js",
        "types.js",
        "builtins.js",
        "stdlib.js",
        "storage.js",
        "native_gpu.js",
    ];
    let mut base_js = String::from(PY_TABLE_POLYFILL_JS);
    for name in BASE_PARTS.iter() {
        let p = rt_dir.join(name);
        println!("cargo:rerun-if-changed={}", p.display());
        let raw = std::fs::read_to_string(&p)
            .unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
        let stripped = minify::strip_javascript(&raw.replace("\r\n", "\n"));
        base_js.push('\n');
        base_js.push_str(&stripped);
        let stub = if *name == "core.js" { "/*ZIPP_PY_BASE*/" } else { "" };
        write_if_changed(&out_rt.join(name), stub);
    }

    let entry_path = rt_dir.join("entry.js");
    println!("cargo:rerun-if-changed={}", entry_path.display());
    let entry_raw = std::fs::read_to_string(&entry_path).expect("read entry.js");
    let entry_js = minify::strip_javascript(&entry_raw.replace("\r\n", "\n"));
    write_if_changed(&out_rt.join("entry.js"), "");

    let tensor_path = rt_dir.join("tensor.js");
    println!("cargo:rerun-if-changed={}", tensor_path.display());
    let tensor_raw = std::fs::read_to_string(&tensor_path).expect("read tensor.js");
    let tensor_js = minify::strip_javascript(&tensor_raw.replace("\r\n", "\n"));
    write_if_changed(&out_rt.join("tensor.js"), "/*ZIPP_PY_TORCH*/");

    // The plugin registers the entire library for lazy imports, including
    // torch. Its seed must match expand_runtime_marker even for short scripts.
    #[cfg(feature = "precompile-runtime")]
    runtime_seed::write(&out, &format!("{base_js}\n{tensor_js}\n\n\n{entry_js}"), "__zipp_py_entry");
    #[cfg(not(feature = "precompile-runtime"))]
    for (name, text) in [("base", &base_js), ("entry", &entry_js), ("tensor", &tensor_js)] {
        write_bytes_if_changed(
            &out.join(format!("py_runtime_{name}.zlz1")),
            &zipp_plugin_api::lz::compress(text.as_bytes()),
        );
    }

    // What compiled code on disk belongs to: the runtime it calls and the
    // compiler that made it.
    let mut key = zipp_plugin_api::sha256::Sha256::new();
    for text in [&base_js, &entry_js, &tensor_js] {
        key.update(text.as_bytes());
    }
    hash_sources(&py_root.join("frontend"), &mut key);
    hash_sources(&py_root.join("parser/src"), &mut key);
    write_bytes_if_changed(&out.join("code_key.bin"), &key.finalize());

    // The frontend needs the import graph up front. Keep bodies compressed
    // in bounded groups so adjacent files can share compression history.
    println!("cargo:rerun-if-changed={}", lib_dir.display());
    let manifest = std::fs::read_to_string(lib_dir.join("modules.txt")).expect("read lib/modules.txt");
    let mut entries = Vec::new();
    let mut blocks = Vec::new();
    let mut block = String::new();
    let mut blob = Vec::new();
    for line in manifest.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [name, file, package] = fields.as_slice() else {
            panic!("lib/modules.txt: bad line {line:?}");
        };
        assert!(matches!(*package, "base" | "torch"));
        let raw = std::fs::read_to_string(lib_dir.join(file))
            .unwrap_or_else(|e| panic!("lib/{file}: {e}"));
        let stripped = minify::strip_python(&raw);
        let mut imports = Vec::new();
        for stmt in pyimports::imports(&raw) {
            imports.push(match stmt {
                ImportStmt::Plain(v) => format!("i|{}", v.join(",")),
                ImportStmt::From(level, module, v) => {
                    format!("{level}|{}|{}", module.unwrap_or_default(), v.join(","))
                }
            });
        }
        if !block.is_empty() && block.len() + stripped.len() > 128 * 1024 {
            blocks.push(pack_block(&mut blob, &mut block));
        }
        let start = block.len();
        block.push_str(&stripped);
        entries.push(format!(
            "    PackedModule {{ name: {name:?}, imports: {:?}, block: {}, start: {start}, end: {} }},\n",
            imports.join(";"), blocks.len(), block.len()
        ));
    }
    blocks.push(pack_block(&mut blob, &mut block));
    let entries = format!(
        "static BLOCKS: [Block; {}] = [\n{}];\nstatic MODULES: &[PackedModule] = &[\n{}];\n",
        blocks.len(), blocks.concat(), entries.concat()
    );
    write_if_changed(&out.join("stdlib_index.rs"), &entries);
    write_bytes_if_changed(&out.join("py_stdlib.zlz1"), &blob);
    // The plugin supplies the import graph via python_packages::installed().
    write_if_changed(&out.join("bundled.rs"), "&[]");
    write_if_changed(&out.join("bundled_torch.rs"), "&[]");
}

fn pack_block(blob: &mut Vec<u8>, block: &mut String) -> String {
    let start = blob.len();
    blob.extend(zipp_plugin_api::lz::compress(block.as_bytes()));
    block.clear();
    format!("    Block {{ start: {start}, end: {}, text: OnceLock::new() }},\n", blob.len())
}

fn hash_sources(dir: &Path, key: &mut zipp_plugin_api::sha256::Sha256) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|entry| entry.expect("read folder entry").path())
        .collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            hash_sources(&path, key);
        } else {
            key.update(&std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display())));
        }
    }
}

fn write_if_changed(path: &Path, text: &str) {
    if std::fs::read_to_string(path).ok().as_deref() != Some(text) {
        std::fs::write(path, text).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
    }
}

fn write_bytes_if_changed(path: &Path, bytes: &[u8]) {
    if std::fs::read(path).ok().as_deref() != Some(bytes) {
        std::fs::write(path, bytes).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
    }
}

/// Pure-JS implementation of `__zipp_py_table` (CPython-3.13 ordered hash table
/// split protocol) compiled onto core `zipp.exe`'s shared PGO VM + JIT.
/// Declare the slot without a hoisted function. A declaration would overwrite
/// the host's native table and give the opcode handlers incompatible objects.
const PY_TABLE_POLYFILL_JS: &str = r#"var __zipp_py_table;
if (typeof __zipp_py_table !== "function") __zipp_py_table = function(op, a, b, c, d, e) {
  switch (op) {
    case 23: return new Map();
    case 0: return { __pt: 1, set: !!a, e: [], byH: new Map(), live: 0, ver: 0, get size() { return this.live; } };
    case 1: case 2: case 3: return a;
    case 4:
      if (!a || !a.__pt) return a;
      a.e.length = 0; a.byH.clear(); a.live = 0; a.ver++; return 0;
    case 5: {
      if (!a || !a.__pt) return undefined;
      var cp = { __pt: 1, set: a.set, e: [], byH: new Map(), live: 0, ver: 0, get size() { return this.live; } };
      for (var i = 0; i < a.e.length; i++) {
        var en = a.e[i]; if (!en) continue;
        var p = cp.e.length; cp.e.push([en[0], en[1], en[2]]);
        var bk = cp.byH.get(en[0]); if (!bk) { bk = []; cp.byH.set(en[0], bk); }
        bk.push(p); cp.live++;
      }
      return cp;
    }
    case 6: {
      if (!a || !a.__pt) return a;
      var ks = []; for (var i = 0; i < a.e.length; i++) { var en = a.e[i]; if (en) ks.push(en[1]); }
      return ks;
    }
    case 7: {
      if (!a || !a.__pt) return a;
      var vs = []; for (var i = 0; i < a.e.length; i++) { var en = a.e[i]; if (en) vs.push(en[2]); }
      return vs;
    }
    case 8: {
      if (!a || !a.__pt) return a;
      var es = []; for (var i = 0; i < a.e.length; i++) { var en = a.e[i]; if (en) es.push([en[1], en[2]]); }
      return es;
    }
    case 9: {
      if (!a || !a.__pt) return a;
      if (a.live === 0) return undefined;
      var idx = -1;
      if (b) { for (var i = 0; i < a.e.length; i++) if (a.e[i]) { idx = i; break; } }
      else { for (var i = a.e.length - 1; i >= 0; i--) if (a.e[i]) { idx = i; break; } }
      if (idx < 0) return undefined;
      var en = a.e[idx]; a.e[idx] = null;
      var bk = a.byH.get(en[0]);
      if (bk) { var bi = bk.indexOf(idx); if (bi >= 0) bk.splice(bi, 1); if (bk.length === 0) a.byH.delete(en[0]); }
      a.live--; a.ver++; return [en[1], en[2]];
    }
    case 10: {
      if (!a || !a.__pt) return a;
      if (a.live === 0) return undefined;
      for (var i = 0; i < a.e.length; i++) {
        var en = a.e[i]; if (!en) continue;
        a.e[i] = null;
        var bk = a.byH.get(en[0]);
        if (bk) { var bi = bk.indexOf(i); if (bi >= 0) bk.splice(bi, 1); if (bk.length === 0) a.byH.delete(en[0]); }
        a.live--; a.ver++; return en[1];
      }
      return undefined;
    }
    case 11: {
      if (!a || !a.__pt) return a;
      var bk = a.byH.get(b);
      if (!bk || bk.length === 0) return -1 - a.ver;
      for (var i = 0; i < bk.length; i++) {
        var p = bk[i], en = a.e[p];
        if (en && en[1] === c) return p;
      }
      var res = [a.ver];
      for (var i = 0; i < bk.length; i++) {
        var p = bk[i], en = a.e[p];
        if (en) { res.push(p); res.push(en[1]); }
      }
      return res;
    }
    case 12: {
      var en = a && a.__pt ? a.e[b] : null;
      if (en && en[1] === c) return a.set ? true : en[2];
      return a;
    }
    case 13: {
      var en = a && a.__pt ? a.e[b] : null;
      if (en && en[1] === c) { en[2] = d; return a.live; }
      return a;
    }
    case 14: {
      var en = a && a.__pt ? a.e[b] : null;
      if (en && en[1] === c) {
        a.e[b] = null;
        var bk = a.byH.get(en[0]);
        if (bk) { var bi = bk.indexOf(b); if (bi >= 0) bk.splice(bi, 1); if (bk.length === 0) a.byH.delete(en[0]); }
        a.live--; a.ver++; return a.set ? true : en[2];
      }
      return a;
    }
    case 15: {
      if (!a || !a.__pt || b !== a.ver) return a;
      var p = a.e.length;
      a.e.push([c, d, a.set ? true : e]);
      var bk = a.byH.get(c); if (!bk) { bk = []; a.byH.set(c, bk); }
      bk.push(p); a.live++; a.ver++; return a.live;
    }
    case 16: case 18: case 19: case 20: return undefined;
    case 17: case 21: return -2;
    case 22: return a instanceof Map ? a.size : (a && a.__pt ? a.live : 0);
    default: return undefined;
  }
};
"#;

