//! Warm the D3 no-match path before changing one guard at a time.

const SETUP: &str = r#"
"use strict";
function clean(s) { return s.replace(pattern, decode); }
function decode(_, ch) { calls++; return ch; }
const pattern = /\\(.)/g;
let calls = 0;
for (let i = 0; i < 600; ++i) {
    if (clean("plain") !== "plain") throw Error("no match");
}
"#;

fn check(case: &str, expected: &[&str]) {
    let out = zipp_vm::run(&[SETUP, case].concat()).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn replacement_strings_survive_sharing_and_append() {
    check(
        r#"
const re = /[.-]/g;
const kept = [];
for (const text of ["a.b", "a.b.c", "alpha-beta", "a.b.c.d.e.f.g.h", "a.b.c.d.e.f.g.hi", "a.b.c.d.e.f.g.hij", "é.a"]) {
    const original = text.replace(re, "_$&");
    const table = { [original]: text };
    for (let i = 0; i < 800; ++i) {
        let copy = text.replace(re, "_$&");
        copy += "!";
        if (copy !== original + "!" || table[text.replace(re, "_$&")] !== text) throw Error("alias");
    }
    kept.push(original);
}
console.log(kept.join("|"), re.lastIndex, RegExp.lastMatch);
const split = /([.-])/g;
const a = "alpha.beta".replace(split, "_");
const b = "alpha-beta".replace(split, "_");
console.log(a, b, split.lastIndex, RegExp.input, RegExp.$1, RegExp.lastMatch, RegExp.leftContext, RegExp.rightContext);
"#,
        &[
            "a_.b|a_.b_.c|alpha_-beta|a_.b_.c_.d_.e_.f_.g_.h|a_.b_.c_.d_.e_.f_.g_.hi|a_.b_.c_.d_.e_.f_.g_.hij|é_.a 0 .",
            "alpha_beta alpha_beta 0 alpha-beta - - alpha beta",
        ],
    );
}

#[test]
fn class_escapes_keep_dollar_syntax_and_original_match_positions() {
    check(
        r#"
const re = /[.:]/g;
function escape(s, template) { return s.replace(re, template); }
for (let i = 0; i < 600; ++i) escape("a.b:c", "\\$&");
re.lastIndex = 3;
const text = escape(".a::b.c", "\\$&");
console.log(text, re.lastIndex, RegExp.lastMatch, RegExp.leftContext, RegExp.rightContext);
console.log(escape("a.b:c", "$$&"), escape("a.b:c", "é$&"), escape("a.b:c", "$&!"));
console.log(escape("...", "\0$&").split("\0").join("*"));
console.log(escape(".".repeat(12), "_$&") === "_.".repeat(12), escape("no hit", "_$&"));
"#,
        &[r"\.a\:\:b\.c 0 . .a::b c", "a$&b$&c aé.bé:c a.!b:!c", "*.*.*.", "true no hit"],
    );
}

#[test]
fn exec_assignment_is_observable_even_without_a_match() {
    check(
        r#"
RegExp.prototype.exec = function(s) {
    console.log(this === pattern, s, this.lastIndex);
    return null;
};
console.log(clean("plain"), calls);
"#,
        &["true plain 0", "plain 0"],
    );
}

#[test]
fn symbol_replace_assignment_changes_dispatch() {
    check(
        r#"
RegExp.prototype[Symbol.replace] = function(s, fn) {
    return this === pattern && fn === decode ? "changed" : "wrong";
};
console.log(clean("plain"), calls);
"#,
        &["changed 0"],
    );
}

#[test]
fn global_reset_and_frozen_last_index() {
    check(
        r#"
pattern.lastIndex = -0;
console.log(clean("plain"), Object.is(pattern.lastIndex, 0));
console.log(clean("a\\bc"), calls, pattern.lastIndex);
Object.freeze(pattern);
try { clean("plain"); } catch (error) { console.log(error instanceof TypeError); }
"#,
        &["plain true", "abc 1 0", "true"],
    );
}

#[test]
fn flag_accessor_and_own_replacement_override_cached_methods() {
    check(
        r#"
let reads = 0;
Object.defineProperty(RegExp.prototype, "global", {get() { reads++; return true; }});
console.log(clean("plain"), reads);
pattern[Symbol.replace] = function(s) { return s + "!"; };
console.log(clean("plain"), reads);
"#,
        &["plain 1", "plain! 1"],
    );
}
