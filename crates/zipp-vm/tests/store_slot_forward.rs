//! A direct field store followed by a guarded method read and a reload
//! can forward the value only on the guard's successful path.

fn check(source: &str, expected: &[&str]) {
    let out = zipp_vm::run(source).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn class_guard_exit_observes_the_store_and_reloads_after_getter() {
    check(
        r#"
"use strict";
function publish(s, value) {
    s.current = value;
    return s.consume(s.current);
}
class Sender {
    constructor() { this.current = null; }
    consume(value) { return value; }
}
const s = new Sender(), x = {}, y = {};
for (let i = 0; i < 500; ++i) {
    const v = i & 1 ? x : y;
    if (publish(s, v) !== v || s.current !== v) throw Error("identity");
}
console.log(1 / publish(s, -0), Number.isNaN(publish(s, NaN)));
Object.defineProperty(Sender.prototype, "consume", {
    get() {
        if (this.current === y) throw y;
        console.log(this.current === x);
        this.current = y;
        return function(value) { return value; };
    }
});
console.log(publish(s, x) === y, s.current === y);
try { publish(s, y); } catch (e) { console.log(e === y, s.current === y); }
"#,
        &["-Infinity true", "true", "true true", "true true"],
    );
}

#[test]
fn intervening_aliased_store_or_setter_invalidates_the_value() {
    check(
        r#"
"use strict";
function swap(dst, other, first, second) {
    dst.current = first;
    other.current = second;
    return dst.current;
}
const a = {current:0}, b = {current:0};
for (let i = 0; i < 500; ++i) {
    if (swap(a, b, i, -1) !== i) throw Error("different");
}
console.log(swap(a, a, 11, 22));
const setter = {set current(v) { a.current = v + 1; }};
console.log(swap(a, setter, 33, 44));
"#,
        &["22", "45"],
    );
}
