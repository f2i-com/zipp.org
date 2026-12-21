//! Moving the backing-store probe before character classification must
//! preserve the original slow call and never read through a stale pointer.

const SETUP: &str = r#"
"use strict";
class Sink {
    constructor() { this.pending = {kind: 0, text: ""}; this.mode = 0; }
    put(cp) {
        if (this.mode !== 0) return;
        if (cp === -1 || cp === 0 || cp === 38 || cp === 60) return;
        const kind = cp === 9 || cp === 10 || cp === 32 ? 2 : 0;
        this.append(kind, String.fromCodePoint(cp));
    }
    append(kind, ch) {
        if (this.pending && this.pending.kind === kind) {
            this.pending.text += ch;
            return;
        }
        this.pending = {kind, text: ch};
    }
}
function feed(s, codes) {
    for (let i = 0; i < codes.length; i++) {
        // Resolve the indexed load before the class-method guard so the
        // pending slot can be probed across the classification branches.
        const cp = codes[i];
        s.put(cp);
    }
}
const s = new Sink();
for (let i = 0; i < 500; i++) feed(s, [32,65,66,67,68,69]);
"#;

fn check(body: &str, expected: &[&str]) {
    let out = zipp_vm::run(&format!("{SETUP}\n{body}")).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn misses_preserve_truthiness_and_accessors() {
    check(
        r#"
const old = s.pending;
for (const absent of [null, undefined, false, 0, ""]) {
    s.pending = absent;
    feed(s, [66,67]);
    if (s.pending.text !== "BC") throw 1;
}
let calls = 0;
const other = {extra: 5, get kind() { ++calls; return 0; }, text: "v"};
s.pending = other;
feed(s, [-1,0,38,60]);
console.log(calls,old.text);
feed(s, [65,32,9,10]);
console.log(calls,other.text,s.pending.kind,s.pending.text.length);
"#,
        &["0 ABCDE", "2 vA 2 3"],
    );
}

#[test]
fn argument_conversion_and_method_replacement_keep_their_order() {
    check(
        r#"
let calls = 0;
const old = s.pending;
const code = { valueOf() {
    ++calls;
    s.pending = {kind: 0, text: "new"};
    for (let i = 0; i < 80; ++i) s.pending["x"+i] = i;
    return 90;
}};
feed(s, [code,0x1f642]);
console.log(calls, old.text, s.pending.text.slice(0,4), s.pending.text.codePointAt(4));
try { feed(s, [0x110000]); } catch (e) { console.log(e instanceof RangeError); }
s.append = function(kind, ch) { console.log(kind, ch, this === s); };
feed(s, [65,60]);
"#,
        &["1 ABCDE newZ 128578", "true", "0 A true"],
    );
}
