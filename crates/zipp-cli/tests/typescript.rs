//! TypeScript files run as the JavaScript their language makes of them:
//! through the TypeScript plugin, or the front end built into the engine.
//! Imports of `.ts` files link in the module loader whoever asks for them.
#![cfg(any(feature = "plugin-tests", feature = "static-typescript"))]
use std::{fs, path::PathBuf, process::Command};

struct Dir(PathBuf);
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
impl Dir {
    fn new(files: &[(&str, &str)]) -> Self {
        let path = std::env::temp_dir().join(format!(
            "zipp-typescript-{}-{}",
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
    fn run(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_zipp"))
            .args(args)
            .current_dir(&self.0)
            .env("ZIPP_CACHE_DIR", "")
            .output()
            .unwrap();
        let text = |b: Vec<u8>| String::from_utf8_lossy(&b).replace("\r\n", "\n");
        (out.status.code(), text(out.stdout), text(out.stderr))
    }
    fn prints(&self, file: &str, want: &str) {
        for command in [&["ts", file][..], &["node", file], &[file]] {
            let (code, out, err) = self.run(command);
            assert_eq!((code, out.as_str()), (Some(0), want), "{command:?}: {err}");
        }
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// One statement a line that a JavaScript printer has to get right.
#[test]
fn the_program_keeps_its_meaning() {
    let dir = Dir::new(&[
        (
            "private.ts",
            "class A { #x = 1; x = 2; get both() { return [this.#x, this.x]; } static has(o: object) { return #x in o; } read(o: A) { return o.#x; } }
const a = new A();
console.log(a.both.join(), JSON.stringify(a), A.has(a), A.has({}));
try { a.read({} as A); console.log('no error'); } catch (e) { console.log((e as Error).name); }
",
        ),
        (
            "names.ts",
            "class B { v = 1; } class C extends B { y = this.v + 1; constructor(public p = 3) { super(); } }
namespace N { export let n = 1; export function inc() { n++; return n; } }
const $ts$args = 'mine';
console.log(new C().y, new C().p, N.inc(), N.n, $ts$args);
",
        ),
        (
            "shapes.ts",
            "const a = { get: () => ({ K: class { constructor(public v: number) {} } }) };
const __proto__ = 1; const o = { __proto__ };
console.log(new (a.get().K)(5).v, Object.keys(o).join(), 1 as number < 2, (-2) ** 2, [, 1].length);
",
        ),
    ]);
    dir.prints("private.ts", "1,2 {\"x\":2} true false\nTypeError\n");
    dir.prints("names.ts", "2 3 2 2 mine\n");
    dir.prints("shapes.ts", "5 __proto__ true 4 2\n");
}

const MODULES: &[(&str, &str)] = &[
    (
        "main.ts",
        "import Main, { info, Color, Deep, again, inc, count, nsx, type Shape } from './lib/a.ts';
import eq = require('./cjs/legacy.cts');
import path = require('node:path');
import type { Nothing } from './no-such-file';
const shape: Shape = { a: 'q' };
console.log(info.join(), Color.Blue, Deep.Y, again(1), new Main<string>('v').get());
inc(); console.log(count, nsx.count, nsx.Space.f(), eq.value, path.posix.sep, shape.a);
const later = await import('./lib/star.ts');
console.log(Object.keys(later).join(), later.count, import.meta.url.endsWith('main.ts'), typeof process.exitCode);
",
    ),
    (
        "lib/a.ts",
        "import { b, type Unused } from './b.js';
import * as path from 'node:path';
import { existsSync } from 'fs';
import { fromCjs } from '../cjs/c.cjs';
export enum Color { Red = 'r', Blue = 'b' }
export const enum Deep { X = 1 << 3, Y = X | 1 }
export interface Shape { a: string }
export type { Unused } from './b.js';
export { b as again } from './b.js';
export * from './star.ts';
export * as nsx from './star.ts';
export default class Main<T> { constructor(private readonly v: T) {} get(): T { return this.v; } }
export const info = [b(3), path.posix.join('x', 'y'), existsSync('nope'), fromCjs];
",
    ),
    ("lib/b.js", "export function b(x) { return x + 1; }"),
    (
        "lib/star.ts",
        "export let count: number = 0;
export function inc(): void { count += 1; }
export namespace Space { const deep = { v: 1 as const }; export function f(): number { return deep.v; } }
",
    ),
    ("cjs/c.cjs", "exports.fromCjs = require('./legacy.cts').value + ':' + require('./plain.ts').r;"),
    (
        "cjs/legacy.cts",
        "import type { Foo } from './types';
import os = require('node:os');
const value: string = typeof os.platform;
export = { value };
",
    ),
    ("cjs/plain.ts", "const r: number = 7;\nmodule.exports = { r } as { r: number };"),
    ("from.mjs", "import Main, { Color } from './lib/a.ts';\nconsole.log(Color.Red, new Main(3).get());"),
    (
        "equals.ts",
        "import Eq = require('./lib/equals.ts');
import Same from './lib/equals';
console.log(Eq.n, Eq === Same);
",
    ),
    (
        "lib/equals.ts",
        "import { existsSync } from 'node:fs';\nclass Eq { static n: number = typeof existsSync === 'function' ? 4 : 0; }\nexport = Eq;\n",
    ),
    ("requires.cjs", "console.log(require('./lib/equals.ts').n, require('./lib/star.ts').count);"),
    ("bad.cts", "const a: number = 1;\nimport { b } from './lib/b.js';\n"),
];

#[test]
fn modules_link_through_the_loader() {
    let dir = Dir::new(MODULES);
    dir.prints(
        "main.ts",
        "4,x/y,false,function:7 b 9 2 v\n1 1 1 function / q\nSpace,count,inc 1 true undefined\n",
    );
    dir.prints("equals.ts", "4 true\n");
    for (file, want) in [("from.mjs", "r 3\n"), ("requires.cjs", "4 0\n")] {
        let (code, out, err) = dir.run(&[file]);
        assert_eq!((code, out.as_str()), (Some(0), want), "{file}: {err}");
    }
    let (code, _, err) = dir.run(&["bad.cts"]);
    assert_eq!(code, Some(1));
    assert!(err.starts_with("zipp: SyntaxError: Cannot use import statement outside a module\n"), "{err}");
    assert!(err.trim_end().ends_with("bad.cts:2:1"), "{err}");
}

#[test]
fn errors_and_exits_are_the_files_own() {
    let dir = Dir::new(&[
        ("exit.ts", "setTimeout(() => console.log('t'), 5);\nconsole.log('s' as string);\nprocess.exitCode = 3;\n"),
        (
            "stack.ts",
            "interface Gone {\n  a: number;\n}\nfunction fail(n: number): never {\n  throw new Error('x' + n);\n}\ntry { fail(1); } catch (e: any) {\n  console.log(e.stack.split('\\n').slice(1, 3).map((l: string) => l.replace(/^.*[\\\\/]/, '').replace(')', '')).join());\n}\n",
        ),
        ("syntax.ts", "const a: number = 1;\nlet b: string = ;\n"),
        ("throws.mts", "type A = 1;\n\nexport const x: number = (null as any).y;\n"),
    ]);
    let (code, out, _) = dir.run(&["exit.ts"]);
    assert_eq!((code, out.as_str()), (Some(3), "s\nt\n"));
    dir.prints("stack.ts", "stack.ts:5:9,stack.ts:7:7\n");
    let (code, _, err) = dir.run(&["syntax.ts"]);
    assert_eq!(code, Some(1));
    assert!(err.contains("SyntaxError") && err.trim_end().ends_with("syntax.ts:2:17"), "{err}");
    let (code, _, err) = dir.run(&["throws.mts"]);
    assert_eq!(code, Some(1));
    assert!(err.contains("TypeError"), "{err}");
}

#[test]
fn a_jsx_file_uses_the_projects_runtime() {
    let dir = Dir::new(&[
        ("node_modules/react/package.json", r#"{ "name": "react", "exports": { "./jsx-runtime": "./jsx-runtime.js" } }"#),
        (
            "node_modules/react/jsx-runtime.js",
            "exports.jsx = exports.jsxs = (t, p) => typeof t === 'function' ? t(p) : `<${t}>${[].concat(p.children).join('')}</${t}>`;\nexports.Fragment = (p) => [].concat(p.children).join('');\n",
        ),
        ("comp.tsx", "export function Comp({ n }: { n: number }) { return <b>{n * 2}</b>; }\n"),
        ("main.tsx", "import { Comp } from './comp.tsx';\nconsole.log(<div>a<Comp n={2} /><>z{1}</></div>);\n"),
        (
            "classic.tsx",
            "/** @jsxRuntime classic */ /** @jsx h */\nconst h = (t: string, p: any, ...c: any[]) => t + JSON.stringify(p) + c.join('');\nconsole.log(<i a={1}>x</i>);\n",
        ),
    ]);
    dir.prints("main.tsx", "<div>a<b>4</b>z1</div>\n");
    dir.prints("classic.tsx", "i{\"a\":1}x\n");
}
