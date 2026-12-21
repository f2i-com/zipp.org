//! A successful own-data read can preserve an earlier class guard. A
//! getter or the cold part of the method can invalidate it before dispatch.

const CASE: &str = r#"
"use strict";
class Cursor {
    constructor() {
        this.source = {done: false};
        this.extra = 7;
        this.skip = false;
    }
    ready() {
        if (this.source.done) return this.refill();
        return false;
    }
    refill() {
        this.next = n => n + 100;
        return false;
    }
    next(n) {
        if (this.skip) return this.refill();
        return n + this.extra;
    }
}
function scan(cursor) {
    let sum = 0;
    for (let i = 0; i < 8; i++) {
        if (!cursor.ready()) sum += cursor.next(i);
    }
    return sum;
}
const c = new Cursor();
for (let i = 0; i < 800; i++) {
    if (scan(c) !== 84) throw i;
}
for (const done of [false, 0, "", null, undefined, NaN]) {
    c.source.done = done;
    if (scan(c) !== 84) throw "wrong falsy value";
}
console.log(scan(c));
const refill = true;
if (refill) {
    c.source.done = true;
    console.log(scan(c));
    delete c.next;
}
let calls = 0;
Object.defineProperty(c.source, "done", {configurable:true, get() {
    ++calls;
    if (calls === 1) Cursor.prototype.next = n => n + 200;
    return false;
}});
console.log(scan(c), calls);
Object.defineProperty(c.source, "done", {get() { throw "getter"; }});
try { scan(c); } catch (err) { console.log(err); }
"#;

#[test]
fn getter_or_refill_can_replace_the_following_method() {
    for target in ["Cursor.prototype", "c"] {
        let source = CASE.replace("Cursor.prototype.next", &format!("{target}.next"));
        for refill in [true, false] {
            // In a fresh VM the getter can be the very first guard miss.
            let source = source.replace("const refill = true", &format!("const refill = {refill}"));
            let out = zipp_vm::run(&source).unwrap();
            assert_eq!(out.error, None, "{:?}", out.errput);
            let expected = if refill {
                &["84", "828", "1628 8", "getter"][..]
            } else {
                &["84", "1628 8", "getter"][..]
            };
            assert_eq!(out.output, expected, "{target}, refill={refill}");
        }
    }
}
