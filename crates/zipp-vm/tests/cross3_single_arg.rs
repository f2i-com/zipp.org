//! Alternate callees at the same site so a previously used argument slot
//! cannot serve as a missing parameter, a local or a rest array.

fn check(source: &str, expected: &[&str]) {
    let out = zipp_vm::run(source).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn one_argument_with_different_frame_requirements() {
    check(
        r#"
"use strict";
function dispatch(o, x) { return o.invoke(x); }
const callbacks = [
    function exact(x) { this.last = x; return x + this.bias; },
    function missing(x, y) { return y === undefined ? x : -1; },
    function extra() { return this.bias; },
    function local(x) {
        if (x & 8) var previous = x;
        return previous === undefined ? 0 : previous;
    },
    function rest(x, ...tail) { return x + this.count.apply(this, tail); },
    function observed(x) { return arguments.length + x; }
];
const o = {bias: 3, count() { return arguments.length; }, invoke: null, last: -1};
let sum = 0;
for (let i = 0; i < 3000; i++) {
    o.invoke = callbacks[i % callbacks.length];
    sum += dispatch(o, i);
}
console.log(sum, o.last);
"#,
        &["3377500 2994"],
    );
}

#[test]
fn apply_changes_arity_and_unwinds_back_to_single_argument() {
    check(
        r#"
"use strict";
function invoke(o, args) { return o.run.apply(o, args); }
const obj = {
    bias: 4,
    last: null,
    run(x) {
        if (x === -1) throw this;
        this.last = x;
        return x === undefined ? 0 : x + this.bias;
    }
};
let sum = 0, caught = 0;
const calls = [[5], [], [6, 7, 8, 9, 10], [-1], [10]];
for (let i = 0; i < 2000; i++) {
    try { sum += invoke(obj, calls[i % calls.length]); }
    catch (e) { if (e !== obj) throw e; caught++; }
}
console.log(sum, caught, obj.last);
"#,
        &["13200 400 10"],
    );
}
