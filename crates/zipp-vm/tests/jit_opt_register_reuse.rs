//! Keep more accumulators live than there are registers. A guard exit must
//! still see the original inputs when the result reuses an input location.
#![cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]

#[test]
fn last_use_preserves_values_across_overflow_and_getters() {
    let out = zipp_vm::run(
        r#"
"use strict";
function sum(rows, n) {
    let a=1, b=2, c=3, d=4, e=5, f=6, g=7, h=8, i=9;
    let x=1.25, y=2.75;
    for (let k=0; k<n; ++k) {
        const r=rows[k&15];
        a+=r.a; b+=r.b; c+=r.c; d+=r.d; e+=r.e;
        f-=r.f; g-=r.g; h-=r.h; i-=r.i;
        x=(y-x)*0.5; y=(y+x)*0.5;
    }
    return [a,b,c,d,e,f,g,h,i,x,y].join();
}
const rows=[];
for (let i=0; i<16; i++) rows.push({a:i,b:i+1,c:i+2,d:i+3,e:i+4,f:i+5,g:i+6,h:i+7,i:i+8});
for (let i=0; i<1000; i++) sum(rows,32);
console.log(sum(rows,8));
rows[7].e=2147483647;
console.log(sum(rows,8));
let gets=0;
Object.defineProperty(rows[5],"b",{get(){ ++gets; return 12.5; }});
console.log(sum(rows,8),gets);
Object.defineProperty(rows[6],"c",{get(){ throw 42; }});
try { sum(rows,8); } catch(e) { console.log(e,gets); }
"#,
    )
    .expect("compiles");
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            "29,38,47,56,65,-62,-69,-76,-83,0.03399658203125,0.077484130859375",
            "29,38,47,56,2147483701,-62,-69,-76,-83,0.03399658203125,0.077484130859375",
            "29,44.5,47,56,2147483701,-62,-69,-76,-83,0.03399658203125,0.077484130859375 1",
            "42 2",
        ]
    );
}
