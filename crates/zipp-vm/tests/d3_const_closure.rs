//! A field supplies the argument after class method lookup. The direct call
//! must still use the matching closure, receiver and ordinary exception path.

fn check(source: &str, expected: &[&str]) {
    let out = zipp_vm::run(source).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn throw_does_not_replay_a_mutation_or_overwrite_the_result() {
    check(
        r#"
"use strict";
function send(box) {
    const result = box.handler.accept(box.token);
    box.result = result;
    return result;
}
class Handler {
    constructor() { this.calls = 0; }
    accept(token) {
        this.calls++;
        if (token.fail) throw token;
        return token.value + this.calls;
    }
}
const handler = new Handler();
const box = {handler, token: {value: 8, fail: false}, result: null};
for (let i = 0; i < 500; i++) {
    if (send(box) !== 9 + i) throw Error("warm");
}
box.token.fail = true;
try { send(box); } catch (e) { console.log(e === box.token, handler.calls, box.result); }
box.token.fail = false;
console.log(send(box), handler.calls);
Handler.prototype.accept = function(token) { this.calls += 2; return token.value + 1; };
console.log(send(box), handler.calls, box.result);
"#,
        &["true 501 508", "510 502", "9 504 9"],
    );
}

#[test]
fn two_instances_of_the_same_method_body_keep_distinct_captures() {
    check(
        r#"
"use strict";
function send(box) {
    return box.handler.accept(box.token);
}
function make(bias) {
    return new class {
        constructor() { this.total = 0; }
        accept(value) {
            this.total += value + bias;
            return this.total;
        }
    }();
}
const first = make(1), next = make(10);

const box = {handler: first, token: 2};
for (let i = 0; i < 500; ++i) send(box);
let reads = 0;
Object.defineProperty(box, "token", {get() {
    ++reads;
    box.handler = next;
    first.accept = () => -1;
    return 3;
}});
console.log(send(box), send(box), first.total, next.total, reads);
"#,
        &["1504 13 1504 13 2"],
    );
}
