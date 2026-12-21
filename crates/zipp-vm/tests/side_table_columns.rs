//! A shared key layout must still yield independent, writable function properties.

#[test]
fn fresh_function_properties_keep_values_and_descriptors_independent() {
    let js = r#"
'use strict';
function make(i) {
    const test = n => n === i;
    test.needsSibling = (i & 1) === 1;
    return test;
}
const keep = [];
for (let i = 0; i < 3200; i++) {
    const fn = make(i);
    if (fn.needsSibling !== !!(i & 1)) throw i;
    if (i % 101 === 0) keep.push(fn);
}
for (let i = 0; i < keep.length; i++) {
    const fn = keep[i];
    const d = Object.getOwnPropertyDescriptor(fn, 'needsSibling');
    if (!fn(i * 101) || d.value !== !!(i & 1) || !d.enumerable ||
        !d.writable || !d.configurable) throw i;
}
keep[0].extra = 12;
delete keep[0].needsSibling;
keep[0].needsSibling = 17;
Object.defineProperty(keep[1], 'needsSibling', { get() { return 42; } });
console.log(Object.keys(keep[0]).join(','), keep[0].needsSibling, keep[1].needsSibling,
            keep[2].needsSibling, keep[3].needsSibling);
"#;
    let out = zipp_vm::run(js).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["extra,needsSibling 17 42 false true"]);
}

#[test]
fn stored_objects_survive_growth_and_replacing_the_first_property() {
    let js = r#"
function make(n) {
    const fn = function () { return n; };
    fn.metadata = { value: n };
    return fn;
}
const list = [];
for (let i = 0; i < 1800; i++) list.push(make(i));
for (let i = 0; i < list.length; i += 3) {
    list[i].metadata = { value: -i };
    list[i].next = list[i + 1];
}
for (let i = 0; i < list.length; ++i) {
    if (list[i].metadata.value !== (i % 3 ? i : -i)) throw i;
    if (i % 3 === 0 && list[i].next() !== i + 1) throw i;
}
console.log(list[9].metadata.value, list[10].metadata.value);
"#;
    let out = zipp_vm::run(js).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["-9 10"]);
}
