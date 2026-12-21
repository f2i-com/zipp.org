//! A partially inlined method begins with a field read on the guarded object.
//! Exercise both a local class version check and an inherited method.

const READ: &str = r#"
"use strict";
function run(s, limit, sum) {
    for (let i = 0; i < limit; ++i) sum += s.read();
    return sum;
}
class Reader {
    constructor(value) { this.value = value; }
    read() {
        const x = this.value;
        if (x < 0) return this.slow();
        return x;
    }
    slow() { this.read = () => 7; return -1; }
}
const Type = Reader;
const s = new Type(3), other = new Type(9);
for (let i = 0; i < 500; ++i) run(s, 8, 0);
console.log(run(s, 3, 0), run(other, 2, 0));
s.value = -2;
console.log(run(s, 3, 0), run(other, 3, 0));
Reader.prototype.read = function() { return this.value + 100; };
console.log(run(other, 2, 0));
"#;

#[test]
fn reads_use_the_guarded_receiver_until_a_method_changes() {
    for class in ["const Type = Reader;", "class Type extends Reader {}"] {
        let source = READ.replace("const Type = Reader;", class);
        let out = zipp_vm::run(&source).unwrap();
        assert_eq!(out.error, None, "{:?}", out.errput);
        assert_eq!(out.output, ["9 18", "13 27", "218"], "{class}");
    }
}
