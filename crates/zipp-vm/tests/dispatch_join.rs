//! Guarded reads and repeated integer membership tests in the optimizing JIT.

fn check(src: &str, expected: &[&str]) {
    let result = zipp_vm::run(src).unwrap();
    assert_eq!(result.error, None, "{:?}", result.errput);
    assert_eq!(result.output, expected);
}

#[test]
fn mask_misses_preserve_in_range_bits_and_intervening_effects() {
    check(
        r#"
"use strict";
function classify(x) {
    if (x === -1 || x === 0 || x === 38 || x === 60) return 1;
    if (x === 9 || x === 10 || x === 12 || x === 32) return 2;
    return 3;
}
function outside(x) {
    if (x === 1 || x === 12 || x === 22) return 1;
    if (x === 0 || x === 9 || x === 23) return 2;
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
for (let i = 0; i < 1200; ++i) {
    const x = (i % 120) - 30;
    sum += classify(x) + outside(x) + observed(x);
}
let s = "";
for (const v of [-2147483648,-1,-0,0.1,9,10,12,32,38,60,61,2147483647,
                 4294967305,Infinity,NaN,"9",false,null,undefined,{valueOf(){throw 1}}]) {
    s += classify(v);
}
console.log(sum, calls, s);
"#,
        &["10500 1170 31132222113333333333"],
    );
}

#[test]
fn unselected_branches_do_not_read_a_getter() {
    check(
        r#"
"use strict";
class Receiver {
    constructor() { this.pending = {type:0, value:""}; this.mode = 0; }
    put(cp) {
        if (this.mode !== 0) return;
        if (cp === -1 || cp === 0 || cp === 38 || cp === 60) return;
        const type = cp === 9 || cp === 10 || cp === 32 ? 2 : 0;
        this.append(type, String.fromCodePoint(cp));
    }
    append(type, s) {
        if (this.pending && this.pending.type === type) {
            this.pending.value += s;
            return;
        }
        this.pending = {type, value:s};
    }
}
function feed(r, codes) {
    for (let i = 0; i < codes.length; ++i) {
        const cp = codes[i];
        r.put(cp);
    }
}
const r = new Receiver();
for (let i = 0; i < 500; ++i) feed(r, [32,65,66,67,68,69]);
let reads = 0;
const same = r.pending;
Object.defineProperty(r, "pending", {
    get() { ++reads; return same; },
    set(v) { throw Error("unexpected replacement"); }
});
feed(r,[0,60,38,-1]);
console.log(reads, same.value);
feed(r,[70]);
console.log(reads,same.value);
r.mode = 1;
feed(r,[71]);
console.log(reads,same.value);
"#,
        &["0 ABCDE", "3 ABCDEF", "3 ABCDEF"],
    );
}

#[test]
fn ascii_append_exits_preserve_conversion_and_unicode() {
    check(
        r#"
"use strict";
class Text {
    constructor() { this.token = {kind:0, value:""}; }
    emit(cp) { this.append(cp === 32 ? 2 : 0, String.fromCodePoint(cp)); }
    append(kind, text) {
        if (this.token && this.token.kind === kind) {
            this.token.value += text;
            return;
        }
        this.token = {kind, value:text};
    }
}
function visit(t, codes, first, last) {
    for (let i = first; i < last; ++i) t.emit(codes[i]);
}
const t = new Text();
for (let i = 0; i < 600; ++i) visit(t,[32,65,66,67,68,69],0,6);
visit(t,[0,127,128,233,0x1f600],0,5);
console.log(t.token.value.length, t.token.value.charCodeAt(5),
            t.token.value.charCodeAt(7), t.token.value.codePointAt(9));
let n = 0;
const code = {valueOf() { ++n; t.token = {kind:0, value:"replaced"}; return 88; }};
visit(t,[code],0,1);
console.log(n,t.token.value);
try { visit(t,[-1],0,1); } catch (e) { console.log(e instanceof RangeError, t.token.value); }
"#,
        &["11 0 128 128512", "1 replacedX", "true replacedX"],
    );
}
