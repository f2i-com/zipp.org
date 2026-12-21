//! Reuse a checked bit index and an unchanged integer across character transitions.

#[test]
fn nested_masks_preserve_range_priority_and_effects() {
    let out = zipp_vm::run(
        r#"
"use strict";
function classify(x) {
    if (x === -1 || x === 0 || x === 38 || x === 60) return 1;
    if (x === 9 || x === 10 || x === 12 || x === 32) return 2;
    return 3;
}
function overlap(x) {
    if (x === 5 || x === 20 || x === 31 || x === 68) return 1;
    if (x === 19 || x === 20 || x === 65 || x === 68) return 2;
    return 3;
}
let calls = 0;
function observed(x) {
    if (x === -1 || x === 0 || x === 60) return 1;
    ++calls;
    if (x === 9 || x === 10 || x === 32) return 2;
    return 3;
}
let sum = 0;
for (let i = 0; i < 4000; ++i) {
    const x = i % 100 - 15;
    sum += classify(x) + overlap(x) + observed(x);
}
let s = "";
for (const v of [-2147483648,-1,-0,0.1,5,9,10,12,19,20,32,38,60,65,68,69,2147483647,
                 4294967305,Infinity,NaN,"9",false,null,undefined,{valueOf(){throw 1}}]) {
    s += classify(v);
    s += overlap(v);
}
console.log(sum, calls, s);
"#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        ["34760 3880 33131333312323233231231313323133333333333333333333"]
    );
}

#[test]
fn changing_kind_after_a_match_and_after_a_getter() {
    let out = zipp_vm::run(
        r#"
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
    feed(seq, gate) {
        for (let i = 0; i < seq.length; ++i) {
            if (gate.skip) continue;
            this.put(seq[i]);
        }
    }
}
const sink = new Sink(), gate = {skip:false};
for(let i = 0; i < 1100; ++i) sink.feed([32,32,32,65,66,67,9,10,68,69],gate);
const old = sink.pending;
sink.pending.kind = -0;
sink.feed([65,66,67,32,9,10,88,89,90],gate);
console.log(old.text, sink.pending.text);
let calls = 0;
Object.defineProperty(gate, "skip", {get() {
    if (++calls === 3) sink.pending.kind = 2;
    if (calls === 6) sink.pending = {kind:0, text:"replace"};
    return false;
}});
sink.feed([70,71,32,32,9,65,66],gate);
console.log(calls, sink.pending.text);
"#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["DEABC XYZ", "7 replaceAB"]);
}
