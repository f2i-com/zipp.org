//! A bucket hint must not change property identity or skip function guards.

#[test]
fn first_stores_from_different_sites_keep_their_keys() {
    let js = r#"
'use strict';
function factory(i) { return () => i; }
function left(i) { const f = factory(i); f.flag = i; return f; }
function right(i) { const f = factory(i); f.flAg = -i; return f; }
function again(i) { const f = factory(i); f.flag = { n: i }; return f; }
let keep = [];
for (let i = 0; i < 1800; i++) {
    const a = left(i), b = right(i), c = again(i);
    if (a.flag !== i || b.flAg !== -i || c.flag.n !== i) throw i;
    if ('flAg' in a || 'flag' in b || 'flAg' in c) throw i;
    if (i % 300 === 0) keep.push(a, b, c);
}
console.log(keep.length, keep[15].flag, keep[16].flAg, keep[17].flag.n);
let hits = 0;
Object.defineProperty(Function.prototype, 'flag', {
   configurable: true, set(n) { hits++; this.actual = n; }
});
const special = left(7);
console.log(hits, Object.keys(special).join(','), special.actual);
delete Function.prototype.flag;
console.log(left(8).flag, right(9).flAg);
"#;
    let out = zipp_vm::run(js).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["18 1500 -1500 1500", "1 actual 7", "8 -9"]);
}
