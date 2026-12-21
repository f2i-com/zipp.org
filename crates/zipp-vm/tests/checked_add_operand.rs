//! Unboxing and arithmetic overflow recover at their respective frame states.

#[test]
fn field_accumulation_preserves_overflow_coercion_and_effect_order() {
    let js = r#"
'use strict';
let visits = 0;
function sum(nodes) {
    let a=0, b=0, c=0, d=0, e=0, f=0;
    for (let i=0; i<nodes.length; i++) {
        const x = nodes[i];
        visits++;
        a += x.a;
        b += x.b;
        c += x.c;
        d += x.d;
        e += x.e;
        f += x.f;
    }
    return [a,b,c,d,e,f].join(',');
}
function row(n) { return {a:1,b:2,c:n,d:4,e:5,f:6}; }
const items = [row(1), row(2), row(3)];
for (let i=0; i<2400; i++) sum(items);
let reads = 0;
visits = 0;
for (const n of [2147483647, -2147483648, 1.5, 'x', {valueOf(){reads++;return 3;}}]) {
    console.log(sum([row(1),row(n)]));
}
console.log(visits, reads);
"#;
    let out = zipp_vm::run(js).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            "2,4,2147483648,8,10,12",
            "2,4,-2147483647,8,10,12",
            "2,4,2.5,8,10,12",
            "2,4,1x,8,10,12",
            "2,4,4,8,10,12",
            "10 1"
        ]
    );
}
