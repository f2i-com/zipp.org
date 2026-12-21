//! The two partially inlined methods share a receiver. The hot return
//! supplies the argument via a phi, but the cold return can replace value.

const CASE: &str = r#"
"use strict";
function run(s, start, end, sum) {
    for (let i = start; i < end; i++) {
        const cp = s.read();
        sum += s.value(cp);
    }
    return sum;
}
class Scanner {
    constructor() { this.pending = false; this.skip = false; }
    read() { if (this.pending) return this.slow(); return 3; }
    value(cp) { if (this.skip) return this.slow(); return cp; }
    slow() {
        this.pending = false;
        this.value = x => x + 100;
        return 7;
    }
}
const s = new Scanner();
for (let i = 0; i < 400; i++) run(s, 0, 8, 0);
console.log(run(s, 0, 3, 1));
s.pending = true;
console.log(run(s, 0, 3, 1));
"#;

#[test]
fn cold_return_rechecks_receiver_shape_and_class_version() {
    for target in ["this", "Scanner.prototype"] {
        let source = CASE.replace("this.value =", &format!("{target}.value ="));
        let out = zipp_vm::run(&source).unwrap();
        assert_eq!(out.error, None, "{:?}", out.errput);
        assert_eq!(out.output, ["10", "314"], "{target}");
    }
}
