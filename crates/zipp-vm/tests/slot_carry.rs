//! A previously matched integer field is valid only on uninterrupted paths.

const SETUP: &str = r#"
"use strict";
class Sink {
    constructor() {
        this.pending = {kind: 0, text: ""};
        this.mode = 0;
        this.skip = false;
        this.hook = null;
    }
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
    feed(cp, count, gate) {
        for (let i = 0; i < count; ++i) {
            if (gate.skip) continue;
            this.put(cp);
        }
    }
}
const sink = new Sink();
const gate = {skip: false};
for (let i = 0; i < 1400; ++i) {
    sink.feed(32, 2, gate);
    sink.feed(65, 9, gate);
}
"#;

fn check(body: &str, expected: &[&str]) {
    let out = zipp_vm::run(&format!("{SETUP}\n{body}")).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn callback_can_replace_the_pending_object_and_mutate_its_kind() {
    check(
        r#"
let reads = 0;
Object.defineProperty(gate, "skip", {get() {
    if (++reads === 3) sink.pending.kind = 2;
    if (reads === 5) sink.pending = {kind:2, text:"wrong"};
    return false;
}});
sink.feed(66, 7, gate);
console.log(sink.pending.text, reads);
sink.pending.kind = -0;
sink.feed(67, 2, gate);
console.log(sink.pending.text, reads);
"#,
        &["BBB 7", "BBBCC 9"],
    );
}

#[test]
fn direct_store_through_an_alias_invalidates_the_match() {
    check(
        r#"
function update(s, cp, count, alias) {
    for (let i = 0; i < count; ++i) {
        if (i === 3) alias.kind = 2;
        s.put(cp);
    }
}
const other = {kind: 0, text: ""};
for (let i = 0; i < 1400; ++i) {
    update(sink, 32, 2, other);
    update(sink, 65, 9, other);
}
update(sink, 66, 7, sink.pending);
console.log(sink.pending.text);
"#,
        &["BBBB"],
    );
}

#[test]
fn cold_calls_and_new_invocations_observe_current_fields() {
    check(
        r#"
sink.feed(65, 4, gate);
sink.pending.kind = 2;
sink.feed(66, 3, gate);
console.log(sink.pending.text);
let calls = 0;
const old = Sink.prototype.append;
Sink.prototype.append = function(k, c) {
    ++calls;
    if (calls === 3) this.pending.kind = 2;
    return old.call(this, k, c);
};
sink.feed(67, 5, gate);
console.log(sink.pending.text, calls);
sink.pending = null;
sink.feed(32, 3, gate);
sink.feed(68, 2, gate);
sink.feed(233, 1, gate);
console.log(sink.pending.text, calls);
"#,
        &["BBB", "CCC 5", "DDé 11"],
    );
}
