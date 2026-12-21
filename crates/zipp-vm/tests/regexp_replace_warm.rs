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
