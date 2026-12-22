//! A `.js` file is a CommonJS script or an ES module as Node decides it: the
//! `"type"` of its package, else what its text parses as. The same for the
//! file on the command line and for the files it loads. Expected lines are
//! Node 24's for the same files.
use std::{fs, path::Path, path::PathBuf, process::Command};

struct Dir(PathBuf);
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
impl Dir {
    fn new(files: &[(&str, &str)]) -> Self {
        let path = std::env::temp_dir().join(format!(
            "zipp-entry-format-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        for (name, text) in files {
            let file = path.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        Self(std::path::absolute(path).unwrap())
    }
    /// `zipp <args>` in the folder: exit code, stdout and stderr.
    fn run(&self, args: &[&str], cache: &Path) -> (Option<i32>, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_zipp"))
            .args(args)
            .current_dir(&self.0)
            .env("ZIPP_CACHE_DIR", cache)
            .output()
            .unwrap();
        let text = |b: Vec<u8>| String::from_utf8_lossy(&b).replace("\r\n", "\n");
        (out.status.code(), text(out.stdout), text(out.stderr))
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const NO_CACHE: &str = "";

const FILES: &[(&str, &str)] = &[
    ("dep.js", "export const x = 41; export default function d() { return 'dflt'; }"),
    ("side.js", "console.log('side effect ran');\nexport {};"),
    ("sidemain.js", "import './side.js';\nconsole.log('main done');"),
    ("named.js", "import d, { x } from './dep.js'; import * as ns from './dep.js'; console.log(d(), x, ns.x);"),
    ("builtin.js", "import { posix } from 'node:path'; console.log(posix.join('a', 'b'));"),
    ("meta.js", "console.log(typeof this, typeof require, import.meta.url.slice(-8));"),
    ("tla.js", "console.log(await Promise.resolve(3));\nexport {};"),
    ("missing.js", "import './does-not-exist.js';\nconsole.log('ran');"),
];

const EXPECTED: &[(&str, &str)] = &[
    ("sidemain.js", "side effect ran\nmain done\n"),
    ("named.js", "dflt 41 41\n"),
    ("builtin.js", "a/b\n"),
    ("meta.js", "undefined undefined /meta.js\n"),
    ("tla.js", "3\n"),
];

fn check_modules(dir: &Dir) {
    for (file, want) in EXPECTED {
        for command in [&["run", file][..], &["js", file], &["node", file], &[file]] {
            let (code, out, err) = dir.run(command, NO_CACHE.as_ref());
            assert_eq!((code, out.as_str()), (Some(0), *want), "{command:?}: {err}");
        }
    }
    let (code, out, err) = dir.run(&["missing.js"], NO_CACHE.as_ref());
    assert_eq!((code, out.as_str()), (Some(1), ""), "{err}");
    assert!(err.contains("does-not-exist.js"), "{err}");
}

#[test]
fn in_a_module_package() {
    let mut files = vec![("package.json", r#"{ "type": "module" }"#)];
    files.extend(FILES);
    files.push(("plain.js", "console.log(typeof this, typeof require);"));
    let dir = Dir::new(&files);
    check_modules(&dir);
    let (code, out, _) = dir.run(&["plain.js"], NO_CACHE.as_ref());
    assert_eq!((code, out.as_str()), (Some(0), "undefined undefined\n"));
}

#[test]
fn by_their_text_without_a_type() {
    let mut files = vec![("package.json", "{}")];
    files.extend(FILES);
    files.extend([
        ("plain.js", "console.log(typeof this, typeof require, typeof module.exports);"),
        // Neither a word in a string nor a dynamic import makes a module.
        ("looks.js", "const s = `\nimport x from 'y';\nexport default 1`;\nimport('./dep.js').then((m) => console.log(m.x, s.length, typeof module));"),
        ("sloppy.js", "with ({ a: 1 }) { console.log(a, 010); }"),
        ("requires.js", "const m = require('./dep.js'); console.log(m.x, m.default());"),
        // CommonJS's own names cannot be declared again in its function.
        ("redeclares.js", "const require = 5; console.log(require, typeof module);"),
        ("class.js", "class module {}\nlet { a: exports } = { a: 6 }; console.log(typeof module, exports, typeof this);"),
    ]);
    let dir = Dir::new(&files);
    check_modules(&dir);
    for (file, want) in [
        ("plain.js", "object function object\n"),
        ("looks.js", "41 36 object\n"),
        ("sloppy.js", "1 8\n"),
        ("requires.js", "41 dflt\n"),
        ("redeclares.js", "5 undefined\n"),
        ("class.js", "function 6 undefined\n"),
    ] {
        let (code, out, err) = dir.run(&[file], NO_CACHE.as_ref());
        assert_eq!((code, out.as_str()), (Some(0), want), "{file}: {err}");
    }
}

#[test]
fn a_commonjs_package_has_no_import_statements() {
    let dir = Dir::new(&[
        ("package.json", r#"{ "type": "commonjs" }"#),
        ("main.js", "const a = 1;\nimport './side.js';\nconsole.log('ran');"),
        ("exports.js", "console.log('ran');\nexport const a = 1;"),
        ("meta.js", "console.log('ran');\nimport.meta.url;"),
        ("side.js", "console.log('side');"),
        ("redeclares.js", "console.log('ran');\nconst { require } = {};"),
    ]);
    let (code, out, err) = dir.run(&["redeclares.js"], NO_CACHE.as_ref());
    assert_eq!((code, out.as_str()), (Some(1), ""), "{err}");
    assert!(err.contains("SyntaxError: Identifier 'require' has already been declared"), "{err}");
    for (file, want) in [
        ("main.js", "SyntaxError: Cannot use import statement outside a module"),
        ("exports.js", "SyntaxError: Unexpected token 'export'"),
        ("meta.js", "SyntaxError: Cannot use 'import.meta' outside a module"),
    ] {
        let (code, out, err) = dir.run(&[file], NO_CACHE.as_ref());
        assert_eq!((code, out.as_str()), (Some(1), ""), "{err}");
        assert!(err.starts_with(&format!("zipp: {want}\n    at ")), "{err}");
        assert!(err.trim_end().ends_with(":2:1"), "{err}");
    }
}

/// What the main script declares under the name of a global is not the global
/// of the files it loads, nor in the way of the global.
#[test]
fn a_script_has_its_names_to_itself() {
    let kinds = "[typeof Map, typeof new Map().set, typeof process.version, typeof Buffer.from, typeof URL.canParse, typeof Promise.resolve, typeof setTimeout(() => {}, 0)].join()";
    let dep = format!("module.exports = {kinds};");
    let module = format!("export default {kinds};");
    let theirs = "function,function,string,function,function,function,object";
    let mut files = vec![("package.json", "{}"), ("dep.js", dep.as_str()), ("esm.mjs", module.as_str())];
    files.push(("own.mjs", "export default [typeof require, typeof module, typeof exports, typeof __filename].join();"));
    let scripts = [
        ("var process = require('process'), URL = require('url').URL, Buffer = require('buffer').Buffer; const dep = require('./dep'); console.log(typeof process.version, dep);", "string "),
        ("const Promise = { mine: 1 }, process = require('process'); const dep = require('./dep'); console.log(Promise.mine, typeof process.version, dep);", "1 string "),
        ("class Map {} function Buffer() { return 3; } console.log(typeof new Map().set, Buffer(), require('./dep'));", "undefined 3 "),
        ("var setTimeout = function () { return 'mine'; }; console.log(setTimeout(), require('./dep'));", "mine "),
        ("function setTimeout() { return 'mine'; } console.log(setTimeout(), require('./dep'));", "mine "),
        ("var module = module, exports = module.exports, require = require; console.log(exports === module.exports, require('./dep'));", "true "),
        ("let load = require; { let require = 1; } var process = process || 7, global; console.log(process, typeof global, load('./dep'));", "7 undefined "),
        ("let Map = 1, URL = 2; import('./esm.mjs').then((m) => console.log(Map + URL, m.default));", "3 "),
        ("function require(x) { return x; } var __filename; console.log(require(4), typeof __filename, typeof __dirname);", "4 string string"),
        ("import('./own.mjs').then((m) => console.log(typeof require, m.default));", "function undefined,undefined,undefined,undefined"),
        ("globalThis.require = require; import('./own.mjs').then((m) => console.log(m.default));", "function,undefined,undefined,undefined"),
        ("globalThis.require = (x) => x; import('./own.mjs').then((m) => console.log(m.default));", "function,undefined,undefined,undefined"),
    ];
    let names: Vec<String> = (0..scripts.len()).map(|i| format!("s{i}.js")).collect();
    files.extend(names.iter().zip(&scripts).map(|(name, (text, _))| (name.as_str(), *text)));
    let dir = Dir::new(&files);
    for (name, (text, want)) in names.iter().zip(&scripts) {
        let want = format!("{want}{}\n", if want.ends_with(' ') { theirs } else { "" });
        let (code, out, err) = dir.run(&[name], NO_CACHE.as_ref());
        assert_eq!((code, out), (Some(0), want), "{text}: {err}");
    }
}

/// `import` and `require` of one CommonJS file give one module, whose
/// `__filename` is the plain path.
#[test]
fn a_commonjs_file_runs_once_however_it_is_loaded() {
    let dir = Dir::new(&[
        ("package.json", "{}"),
        ("once.cjs", "globalThis.runs = (globalThis.runs || 0) + 1; module.exports = { file: __filename };"),
        ("requires.cjs", "module.exports = require('./once.cjs');"),
        ("main.mjs", "import a from './once.cjs'; import b from './requires.cjs'; import { sep } from 'node:path';\nconsole.log(runs, a === b, a.file.endsWith(sep + 'once.cjs'), a.file.includes('?'));"),
        ("main.js", "const a = require('./once.cjs'); import('./once.cjs').then((m) => console.log(runs, m.default === a, require.cache[a.file].exports === a));"),
    ]);
    for (file, want) in [("main.mjs", "1 true true false\n"), ("main.js", "1 true true\n")] {
        let (code, out, err) = dir.run(&[file], NO_CACHE.as_ref());
        assert_eq!((code, out.as_str()), (Some(0), want), "{file}: {err}");
    }
}

/// A script large enough for the code cache, and a module as large, each run
/// from the text and then again.
#[test]
fn large_files_with_the_code_cache() {
    let filler: String = (0..3000).map(|i| format!("function f{i}(a) {{ return a + {i}; }}\n")).collect();
    let script = format!("{filler}console.log(typeof require, f2999(1), typeof module.exports);\n");
    let module = format!("import {{ x }} from './dep.js';\n{filler}console.log(typeof require, f2999(x));\n");
    let own = format!("{filler}const require = 1; console.log(typeof module, f2999(require));\n");
    let dir = Dir::new(&[
        ("script.js", &script),
        ("module.js", &module),
        ("own.js", &own),
        ("dep.js", "export const x = 1;"),
    ]);
    let cache = dir.0.join("cache");
    for _ in 0..2 {
        for (file, want) in [("script.js", "function 3000 object\n"), ("module.js", "undefined 3000\n"), ("own.js", "undefined 3000\n")] {
            let (code, out, err) = dir.run(&[file], &cache);
            assert_eq!((code, out.as_str()), (Some(0), want), "{file}: {err}");
        }
    }
}
