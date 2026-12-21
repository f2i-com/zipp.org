//! Character classification crosses tagged integers, doubles, and object layouts.

fn check(src: &str, expected: &[&str]) {
    let out = zipp_vm::run(src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn mismatched_kind_keeps_strict_numeric_equality() {
    check(
        r#"
"use strict";
class Sink {
    constructor() { this.pending = {kind:0, text:""}; this.mode = 0; }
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
        const cp = codes[i];
        s.put(cp);
    }
}
const s = new Sink();
for (let i = 0; i < 600; ++i) feed(s,[32,65,66,67,68,69]);
let reads = 0, result = "";
for (const v of [0,-0,2,2.5,NaN,-2147483648,2147483647,4294967296,Infinity,
                 "0",false,null,undefined,{valueOf(){ throw 1; }}]) {
    for (const cp of [65,32]) {
        const old = s.pending;
        old.kind = v;
        feed(s,[cp]);
        result += s.pending === old ? "1" : "0";
    }
}
let old = s.pending;
Object.defineProperty(old, "kind", { get(){ ++reads; return 0; } });
feed(s,[65,32]);
console.log(result,reads);
"#,
        &["1010010000000000000000000000 2"],
    );
}

#[test]
fn polymorphic_field_keeps_shape_and_prototype_checks() {
    check(
        r#"
"use strict";
class Cursor {
    constructor(v) { this.mode = 0; this.info = v; }
    read() { return this.info.value; }
}
function load(cursor) { return cursor.read(); }
const a = new Cursor({value: 2}), b = new Cursor({value: 3});
b.extra = 1;
let sum = 0;
for (let i = 0; i < 2000; ++i) {
    if (b.read() !== 3) throw 1;
    sum += load(a);
}
let reads = 0;
Object.defineProperty(Cursor.prototype, "info", {
    get(){ ++reads; return {value: 5}; }, configurable: true
});
delete a.info;
console.log(sum,load(a),reads);
Object.defineProperty(a,"info",{value:{value: 6},configurable:true});
console.log(load(a),load(b),reads);
Object.defineProperty(a,"info",{get(){ ++reads; return {value: 9}; }});
console.log(load(a),reads);
Cursor.prototype.read = function(){ return 42; };
console.log(load(a),reads);
"#,
        &["4000 5 1", "6 3 1", "9 2", "42 2"],
    );
}
