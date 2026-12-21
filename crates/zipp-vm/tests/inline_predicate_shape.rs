//! An inlined predicate and its caller read two fields on the same object.

const SETUP: &str = r#"
"use strict";
function append(node, suffix) {
    if (adapter.accept(node)) node.text += suffix;
}
const adapter = {accept(n) { return n.kind === 'text'; }};
const node = {kind: 'text', text: 'a'};
for (let i = 0; i < 1200; i++) {
    node.text = 'a';
    append(node, '!');
}
"#;

fn check(case: &str, expected: &[&str]) {
    let out = zipp_vm::run(&[SETUP, case].concat()).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn predicate_result_and_property_layout_are_independent() {
    check(
        r#"
const other = {extra: 1, kind: 'break', text: 'b'};
for (let i = 0; i < 100; i++) append(other, '?');
node.kind = 'break';
append(node, '-');
other.kind = ['te', 'xt'].join('');
append(other, '?');
console.log(node.text, other.text, other.extra);
adapter.accept = n => n.kind === 'break';
append(node, '+');
append(other, '+');
console.log(node.text, other.text);
"#,
        &["a! b? 1", "a!+ b?"],
    );
}

#[test]
fn getter_can_reshape_or_throw_before_the_second_read() {
    check(
        r#"
const log = [];
const other = {
    get kind() {
        log.push('kind');
        Object.defineProperty(this, 'text', {
            get() { log.push('read'); return 'new'; },
            set(v) { log.push(v); }
        });
        return 'text';
    },
    text: 'old'
};
append(other, '!');
Object.defineProperty(node, 'kind', {get() { log.push('throw'); throw 42; }});
try { append(node, '?'); } catch (e) { log.push(e); }
console.log(log.join(','), node.text);
"#,
        &["kind,read,new!,throw,42 a!"],
    );
}
