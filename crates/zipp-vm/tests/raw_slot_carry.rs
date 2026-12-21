//! The transition may install a different integer. A subsequent comparison
//! must use the actual field, and must preserve strict equality for doubles.

#[test]
fn transitions_observe_the_new_field_and_leave_getters_in_order() {
    let src = r#"
"use strict";
class Sink {
    constructor() {
        this.pending = { kind: 0, text: "" };
        this.mode = 0;
        this.changes = 0;
        this.redirect = false;
    }
    make(kind, ch) {
        this.changes++;
        if (this.redirect) { this.redirect = false; kind = 2; }
        return { kind, text: ch };
    }
    append(kind, ch) {
        if (this.pending && this.pending.kind === kind) {
            this.pending.text += ch;
            return;
        }
        this.pending = this.make(kind, ch);
    }
    put(cp) {
        if (this.mode !== 0) return;
        if (cp === -1 || cp === 0 || cp === 38 || cp === 60) return;
        const kind = cp === 9 || cp === 10 || cp === 32 ? 2 : 0;
        this.append(kind, String.fromCodePoint(cp));
    }
    feed(text) {
        for (let i = 0; i < text.length; i++) {
            const cp = text.charCodeAt(i);
            this.put(cp);
        }
    }
}
const s = new Sink();
for (let i = 0; i < 1400; i++) s.feed("ab cd  ef ");
s.redirect = true;
s.changes = 0;
s.feed("XYZ");
console.log(s.pending.text, s.changes);
const result = [];
for (const kind of [-0, 1.25, "0", NaN, {}, 0n, 2]) {
    s.pending = { kind, text: "!" };
    s.feed("ABC");
    result.push(s.pending.text);
}
console.log(result.join("|"));
let reads = 0;
s.pending = { get kind() { return ++reads === 1 ? 0 : 2; }, text: "!" };
s.feed("DEF");
console.log(s.pending.text, reads);
"#;
    let out = zipp_vm::run(src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["YZ 2", "!ABC|ABC|ABC|ABC|ABC|ABC|ABC", "EF 2"]);
}

#[test]
fn negative_kinds_do_not_alias_an_empty_entry() {
    let src = r#"
"use strict";
class Sink {
    constructor() {
        this.pending = { kind: 0, text: "" };
        this.mode = 0;
        this.changes = 0;
        this.redirect = false;
    }
    make(kind, ch) {
        this.changes++;
        if (this.redirect) { this.redirect = false; kind = 2; }
        return { kind, text: ch };
    }
    append(kind, ch) {
        if (this.pending && this.pending.kind === kind) {
            this.pending.text += ch;
            return;
        }
        this.pending = this.make(kind, ch);
    }
    put(cp) {
        if (this.mode !== 0) return;
        if (cp === -1 || cp === 0 || cp === 38 || cp === 60) return;
        const kind = cp === 9 || cp === 10 || cp === 32 ? -1 : -2147483648;
        this.append(kind, String.fromCodePoint(cp));
    }
    feed(text) {
        for (let i = 0; i < text.length; i++) {
            const cp = text.charCodeAt(i);
            this.put(cp);
        }
    }
}
const s = new Sink();
for (let i = 0; i < 1600; i++) s.feed("a abc  def");
for (const k of [0, -1, 2147483647, -2147483648, 4294967295]) {
    s.pending = {kind:k, text:"!"};
    s.feed("   ");
    console.log(s.pending.kind, s.pending.text.length);
    s.feed("AB");
    if (s.pending.kind !== -2147483648 || s.pending.text !== "AB") throw k;
}
"#;
    let out = zipp_vm::run(src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["-1 3", "-1 4", "-1 3", "-1 3", "-1 3"]);
}
