//! The text read back is the tree that was written.

use super::*;
use crate::lang::ts::{self, TsConfig};
use crate::parse::parser::ParseOptions;
use crate::parse::stmt::parse;

fn read_ts(src: &str, config: TsConfig) -> Program {
    ts::parse_auto(src, config).unwrap_or_else(|f| panic!("{}: {src}", f.message))
}

fn read_js(js: &str, goal: Goal) -> Result<Program, String> {
    let opts = if goal == Goal::Module {
        ParseOptions::module()
    } else {
        ParseOptions { allow_return: true, ..ParseOptions::script() }
    };
    parse(js, opts).map_err(|e| format!("{} at {}", e.msg, e.pos))
}

/// The tree as text, without what the text of a program decides rather than
/// its meaning: offsets, and which literals and assignments had parentheses.
/// Also the calls' offsets, in the order they are written in.
fn outline(p: &Program) -> (String, Vec<u32>) {
    let text = format!("{:?}{:?}", p.directives, p.body);
    let mut out = String::with_capacity(text.len());
    let mut calls = Vec::new();
    let mut rest = text.as_str();
    'next: while !rest.is_empty() {
        for (open, close) in [("LiteralFlags {", "}"), ("Span {", "}"), ("pos: ", " }")] {
            if let Some(tail) = rest.strip_prefix(open) {
                let end = tail.find(close).expect("a closed field");
                if open == "pos: " {
                    calls.push(tail[..end].trim().parse().expect("an offset"));
                }
                rest = &tail[end + close.len()..];
                continue 'next;
            }
        }
        if let Some(tail) = rest.strip_prefix(", simple: ") {
            rest = tail.trim_start_matches("true").trim_start_matches("false");
            continue;
        }
        // An assignment pattern's `{ a = 1 }` is `{ a: a = 1 }`.
        if let Some(tail) = rest.strip_prefix(", shorthand: ") {
            let tail = tail.trim_start_matches("true").trim_start_matches("false");
            if tail.starts_with(" }") {
                rest = tail;
                continue;
            }
        }
        // That of a plain assignment's name decides a function's and stays.
        if let Some(tail) = rest.strip_prefix(", covered: ") {
            let named = out.rfind("Ident { name: ").is_some_and(|at| out[..at].ends_with("op: Assign, target: "));
            if !out.ends_with('"') || !named {
                rest = tail.trim_start_matches("true").trim_start_matches("false");
                continue;
            }
        }
        // A string holding any of the above is a value: copied whole.
        let c = rest.chars().next().unwrap();
        let mut len = c.len_utf8();
        if c == '"' {
            let b = rest.as_bytes();
            while b[len] != b'"' {
                len += if b[len] == b'\\' { 2 } else { 1 };
            }
            len += 1;
        }
        out.push_str(&rest[..len]);
        rest = &rest[len..];
    }
    (out, calls)
}

/// Lowering's names and constants as the text spells them.
fn spelled(outline: &str) -> String {
    let mut out = outline
        .replace("Utf8(\"%", "Utf8(\"\0%")
        .replace("\\\"%", "\\\"\0%")
        .replace("\"%", "\"$ts$")
        .replace("\"\0%", "\"%")
        .replace("Num(NaN)", "Binary { op: Div, left: Num(0.0), right: Num(0.0) }");
    while let Some(at) = out.find("Num(-") {
        let end = at + out[at..].find(')').unwrap();
        out = format!("{}Unary {{ op: Minus, arg: Num({}) }}{}", &out[..at], &out[at + 5..end], &out[end + 1..]);
    }
    out
}

fn round_trip_with(src: &str, config: TsConfig) -> Result<String, String> {
    let ast = read_ts(src, config);
    let (js, marks) = emit_marked(&ast, src);
    let back = read_js(&js, ast.goal).map_err(|e| format!("{e}\n--- wrote\n{js}"))?;
    let (was, was_calls) = outline(&ast);
    let (is, is_calls) = outline(&back);
    let was = spelled(&was);
    // `export {};` marks a module that kept nothing else that says so.
    let unmarked = |s: String| {
        s.replace(", Export(Named { specifiers: [], source: None, attributes: [] })]", "]")
            .replace("[Export(Named { specifiers: [], source: None, attributes: [] })]", "[]")
    };
    let (was, is) = (unmarked(was), unmarked(is));
    if was != is {
        let at = was.bytes().zip(is.bytes()).take_while(|(a, b)| a == b).count();
        let from = (0..=at.saturating_sub(120)).rev().find(|&i| was.is_char_boundary(i) && is.is_char_boundary(i));
        let from = from.unwrap_or(0);
        let show = |s: &str| s[from..].chars().take(260).collect::<String>();
        return Err(format!("wrote\n{js}\n--- was\n{}\n--- is\n{}", show(&was), show(&is)));
    }
    let mut marks = marks;
    marks.sort_unstable();
    for (gen, orig) in is_calls.iter().zip(&was_calls) {
        match marks.binary_search_by_key(gen, |m| m.0) {
            Ok(i) if marks[i].1 == *orig => {}
            found => return Err(format!("the call at {gen} came from {orig}, not {found:?}\n{js}")),
        }
    }
    if is_calls.len() != was_calls.len() {
        return Err(format!("{} calls became {}\n{js}", was_calls.len(), is_calls.len()));
    }
    Ok(js)
}

fn round_trip(src: &str) -> String {
    let config = TsConfig { define_fields: true, ..TsConfig::default() };
    round_trip_with(src, config).unwrap_or_else(|e| panic!("{src}\n{e}"))
}

#[test]
fn operators_keep_their_grouping() {
    for src in [
        "x = (a + b) * c - d - (e - f) ** 2 ** g;",
        "x = (-a) ** b + (await_ ? 1 : 2);",
        "x = - -a + + +b - (-1) - --c + ++d; y = a - -1; z = -(-1);",
        "x = (a ?? b) || c; y = a ?? (b || c); z = (a && b) ?? c; w = a ?? (b ?? c);",
        "x = a && (b && c) || d; y = (a, b), c;",
        "x = a ? (b, c) : d ? e : (f = g);",
        "x = !(a in b) && !(c instanceof d); y = typeof (a + b); z = (typeof a) + b;",
        "x = a / /re/g.exec(b).length / /[/]\\//u.lastIndex;",
        "x = a < !--b; y = a-- > b;",
        "x = (a, b)(); (0, a.b)(); (a.b)(); (a ? b : c)(d); (a = b)(c);",
        "x = 1..toString() + (1.5).toFixed() + 1e21.x + 5e-324 + 1e999 + 0x10 + 10n;",
        "x = (() => 1)(); y = (() => ({}))(); z = () => ({ a: 1 }).a; w = () => ({} = a); v = () => [1];",
        "x = async (a) => { await a; return (await a).b + -(await a); };",
        "function* g() { const x = yield; yield* (yield 1, yield 2); (yield x) + 1; return yield; }",
        "delete a.b, void 0, typeof typeof a;",
        "a.b++; ++a.b; -(a++); (a++).b; a = b = c; a ||= b ??= c; a **= 2;",
        "x = `a${b + `c${d}`}e\\n${(a, b)}` + tag`x\\u{zz}${1}` + a.b`y` + (a?.b)`z`;",
    ] {
        round_trip(src);
    }
}

#[test]
fn a_long_sum_is_not_nested() {
    let sum = || {
        let js = round_trip(&format!("x = a{};", " + b".repeat(3000)));
        assert!(!js.contains('('), "parentheses in a plain sum");
    };
    // The tree is as deep as the sum is long.
    std::thread::Builder::new().stack_size(256 << 20).spawn(sum).unwrap().join().unwrap();
}

#[test]
fn members_calls_and_new() {
    for src in [
        "new (a.get().K)(5); new a.b.K(5); new (a())(); new (a())().b; new a().b; (new a).b();",
        "new (a?.b)(); new (a`x`)(); new (a.b().c.d)(1, ...e); new (class {})(); new (function () {})();",
        "new (new a())(); new (a[b()])(); new (import('x')).y;",
        "a?.b.c(d)?.[e]?.(f); (a?.b).c; (a?.b)(); (a?.b.c)?.d; a?.(b).c;",
        "a.b.c(d)(e)[f](g).#h;".replace(".#h", "").as_str(),
        "(function () { return this; })(); (class { static x = 1 }).x; (async () => {})();",
        "({}).x; ({ a: 1 }).a(); [1, , 2, ,].length; [, ,]; [...a, ...b]; f(...a, b);",
    ] {
        round_trip(src);
    }
}

#[test]
fn statements_read_as_statements() {
    for src in [
        "({ a } = b); ({}).toString(); (function () {}); (class {}); (function () {})(), 1; ({}), 2;",
        "if (a) { if (b) c(); } else d(); if (a) for (;;) if (b) c(); else d();",
        "if (a) { while (b) if (c) d(); } else e(); do if (a) b(); while (c);",
        "for (var i = 0, n = ('a' in b); i < n; i++) ; for (let i = (a in b) ? 1 : 2; ;) break;",
        "for (const f = () => (a in b); ;) break; for (const k in a, b) ; for (const v of (a, b)) ;",
        "for ((async) of a) ; for (a.b of c) ; for ([a, b = 1] of c) ; for ({ a, b: c.d, ...e } of f) ;",
        "async function f() { for await (const a of b) c(a); }",
        "a: for (;;) { b: for (;;) { continue a; break b; } } switch (a) { case 1: b(); default: c(); case (2, 3): }",
        "try { a(); } catch { b(); } finally { c(); } try { } catch ({ message: m }) { throw m; }",
        "function f() { 'use strict'; ('not a directive'); return; } function g() { return (a, b); }",
        "'a \"b\"'; \"c 'd'\"; x();",
        "var let_ = 1; if (a) ; else ; { } debugger;",
    ] {
        round_trip(src);
    }
    // Sloppy code may name a variable `let`.
    round_trip("var let = [1]; (let)[0] = 2; (let[0]); for ((let) of let) ; for (let.x in y) ;");
}

#[test]
fn literals_and_patterns() {
    for src in [
        "x = { a, 'b-c': 1, 2: 3, [d]: 4, ...e, f() {}, get g() { return 1; }, set g(v) {}, async *h() {}, async() {}, get: 1 };",
        "x = { __proto__ }; y = { __proto__: a }; z = { '__proto__': a }; w = { ['__proto__']: a }; v = { __proto__() {} };",
        "x = '\\\\ \\' \" \\n \\r \\t \\0 \\x7f \\u2028 \\ud800 \\u{1f600} é';",
        "const { a, b: { c = 1 } = {}, ['d']: e, ...f } = g, [h, , [i] = [], ...j] = k;",
        "({ a, b: c.d, e = 1, f: g = 2, ...h.i } = j); [a, , b.c = 1, , ...d] = e; [(a)] = b;",
        "(a) = function () {}; a = function () {}; a = (function () {}); a = class {};",
        "function f(a, { b, c = 1 }, [d], e = a, ...g) {} (async ({ a }, ...b) => a);",
    ] {
        round_trip(src);
    }
}

#[test]
fn classes_keep_private_names() {
    let js = round_trip(
        "class A<T> extends (B as any) { #x = 1; x = 2; static #y; static { this.#y = 1; }
         #m(): void {} get #g() { return this.#x; } set #g(v) {} accessor z = 1; static accessor #w = 2;
         has(o: any) { return #x in o && #m in o; } read(o: A<T>) { return o?.#x + this.#g; }
         constructor(private readonly p = 1) { super(); } static async *gen() {}
         [Symbol.iterator]() {} static name = 'n'; get; set; static; async; 1() {} 'a b' = 1; }",
    );
    assert!(js.contains("#x = 1;\nx = 2;"), "{js}");
    round_trip("@a @b.c(1) class C { @d() e = 1; @(f) static g() {} @h accessor i; } const D = @a class {};");
    round_trip("export default @a class C {}");
    round_trip("class A extends f() {} class B extends (a, b) {} class C extends (() => {}) {} class D extends a?.b {}");
}

#[test]
fn modules() {
    for src in [
        "import a, { b, c as d, default as e, 'x y' as f } from 'm'; a; b; d; e; f;",
        "import a, * as b from 'm'; import 'n'; import j from './j.json' with { type: 'json' }; a; b; j;",
        "export { a, b as c, d as default } from 'm'; export * from 'm'; export * as n from 'm'; export * as 'x y' from 'm';",
        "export const a = 1, { b } = c; export function f() {} export class C {} export async function* g() {}",
        "const a = 1; export { a, a as 'b c' };",
        "export default function () {}",
        "export default async function f() {}",
        "export default class {}",
        "export default (function () {});",
        "export default (class {}).x;",
        "export default { a: 1 };",
        "export default (a, b);",
        "import.meta.url; await a; for await (const b of c) ; const d = await import('e', { with: {} });",
    ] {
        round_trip(src);
    }
}

#[test]
fn a_required_module_is_what_require_gives() {
    let js = round_trip("import p = require('p'); import { q } from 'q'; import type T = require('t'); import u = require('u'); q(p); export import r = require('r');");
    assert!(js.contains("import * as $ts$p from \"p\";\nconst p = \"module.exports\" in $ts$p ? $ts$p[\"module.exports\"] : $ts$p;"), "{js}");
    assert!(js.contains("const r = ") && !js.contains("\"t\"") && !js.contains("\"u\""), "{js}");
}

#[test]
fn a_script_has_module_items_of_types_only() {
    let script = |src: &str| -> Result<String, String> {
        let ast = ts::parse_script(src, true, TsConfig::default()).map_err(|f| f.message)?;
        Ok(emit_marked(&ast, src).0)
    };
    let js = script(
        "import type A from 'a'; import type { B } from 'b'; export type C = A; export interface D { d: B }
        export declare const e: C; export as namespace f; export type { D as G }; const h: number = 1; export = h;",
    )
    .unwrap();
    assert_eq!(js.trim_start_matches(";\n"), "const h = 1;\nmodule.exports = h;\n");
    for (src, message) in [
        ("import a from 'a';", "SyntaxError: Cannot use import statement outside a module"),
        ("let a = 1;\nexport { a };", "SyntaxError: Unexpected token 'export'"),
        ("export const a = 1;", "SyntaxError: Unexpected token 'export'"),
    ] {
        assert_eq!(script(src).unwrap_err(), message, "{src}");
    }
    // A module that says what `require` gives says it to an import too.
    let js = round_trip("import { a } from 'a'; export = a;");
    assert!(js.contains("as default") && js.contains("as \"module.exports\""), "{js}");
}

#[test]
fn a_module_without_imports_left_is_still_a_module() {
    let js = round_trip("import type { A } from './a'; const x: A = 1; console.log(this);");
    assert!(js.contains("export {};"), "{js}");
    assert!(!round_trip("const x: number = 1;").contains("export"));
}

#[test]
fn lowered_names_are_spelled_apart_from_the_program_s() {
    let js = round_trip("class A { v = 1 } class C extends A { constructor(private a = 1, ...r: any[]) { super(); } }");
    assert!(!js.contains('%'), "{js}");
    let fields = TsConfig { define_fields: false, ..TsConfig::default() };
    let js = round_trip_with("class A { v = 1 } class C extends A { y = this.v + 1 }", fields).unwrap();
    assert!(js.contains("constructor(...$ts$args)"), "{js}");
    // A program that has the name moves the prefix along.
    let taken = "class A { v = 1 } class C extends A { y = this.v + 1 } const $ts$args = 1, $ts$$ = 2;";
    let (js, _) = emit_marked(&read_ts(taken, fields), taken);
    assert!(js.contains("constructor(...$ts$$$args)"), "{js}");
}

#[test]
fn legacy_decorators_and_namespaces() {
    let legacy = TsConfig { legacy_decorators: true, decorator_metadata: true, define_fields: true, ..TsConfig::default() };
    round_trip_with(
        "function d(...a: any[]): any {} @d class C { @d a: number = 1; @d m(@d x: string): void { C; } @d get g() { return 1 } @d ['k' + 1]() {} }",
        legacy,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    round_trip_with("import { T } from './t'; import { d } from './d'; export default @d class C { @d p!: T; }", legacy)
        .unwrap_or_else(|e| panic!("{e}"));
    round_trip("namespace N { export let n = 1; n++; n += 2; export const o = { n }; export namespace M { export function f() { return n } } } enum E { A = 1 << 2, B = 'x', C = A | 1, D = -1, F = 0 / 0 } const enum G { H = -1.5 } G.H ** 2; -G.H;");
}

#[test]
fn the_source_map_places_calls() {
    // The two calls of the original, at 1:29 and 2:3.
    let src = "const f = (x: number): any => g<number>(x);\n  f(1);";
    let js = emit_program(&read_ts(src, TsConfig::default()), src, "a \"b\".ts");
    let map = js.rsplit_once("base64,").expect("a map").1.trim();
    let decoded: Vec<u8> = {
        let mut bits = 0u32;
        let mut n = 0;
        let mut out = Vec::new();
        for c in map.bytes().filter(|&c| c != b'=') {
            bits = bits << 6 | BASE64.iter().position(|&b| b == c).unwrap() as u32;
            n += 6;
            if n >= 8 {
                n -= 8;
                out.push((bits >> n) as u8);
            }
        }
        out
    };
    assert_eq!(
        String::from_utf8(decoded).unwrap(),
        r#"{"version":3,"sources":["a \"b\".ts"],"names":[],"mappings":"iBAA8B;AAC5B","x_zipp_module":false}"#
    );
    assert!(js.starts_with("const f = (x) => g(x);\nf(1);\n"), "{js}");
}

/// Every `.js`, `.mjs`, `.cjs` and TypeScript file under the folders of
/// `ZIPP_TS_CORPUS` (`;`-separated), written and read back. JavaScript is
/// read as TypeScript would read it; files that do not parse are skipped.
#[test]
#[ignore = "needs ZIPP_TS_CORPUS"]
fn corpus() {
    // An unoptimized parser on a deep file needs more than a test's stack.
    std::thread::Builder::new().stack_size(1 << 30).spawn(read_corpus).unwrap().join().unwrap();
}

fn read_corpus() {
    let mut folders: Vec<std::path::PathBuf> =
        std::env::var("ZIPP_TS_CORPUS").unwrap_or_default().split(';').map(Into::into).collect();
    let (mut read, mut failed, mut skipped) = (0, 0, 0);
    while let Some(dir) = folders.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            let javascript = matches!(ext, "js" | "mjs" | "cjs");
            if !javascript && !matches!(ext, "ts" | "mts" | "cts" | "tsx") || path.to_string_lossy().contains(".d.") {
                continue;
            }
            let Ok(src) = std::fs::read_to_string(&path) else { continue };
            let config = TsConfig { javascript, define_fields: true, ..ts::config::config_for(&path) };
            if ts::parse_auto(&src, config).is_err() {
                skipped += 1;
                continue;
            }
            read += 1;
            if let Err(e) = round_trip_with(&src, config) {
                failed += 1;
                if failed <= 10 {
                    eprintln!("{}: {}", path.display(), e.chars().rev().take(700).collect::<Vec<_>>().iter().rev().collect::<String>());
                }
            }
        }
    }
    eprintln!("{read} files, {failed} failed, {skipped} skipped");
    assert_eq!(failed, 0);
}
