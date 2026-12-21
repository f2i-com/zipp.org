//! Captured registers must agree across ready-slot allocation and helper returns.

#[test]
fn shared_cells_and_captured_functions_survive_refills_and_reentry() {
    let js = r#"
'use strict';
function make(start, step) {
    let value = start;
    function add(n) { value += step * n; }
    function read() { return value; }
    function run(n, callback) {
        add(n);
        if (callback) callback();
        return read();
    }
    return {read, run};
}
const saved = [];
for (let i = 1; i <= 4000; i++) {
    const counter = make(i, 2);
    if (counter.run(3) !== i + 6 || counter.read() !== i + 6) throw i;
    if (i % 200 === 0) saved.push(counter);
}
const a = saved[0], b = saved[19];
console.log(a.run(5, () => { b.run(-1); a.run(2); }), b.read(), saved[1].read());
"#;
    let out = zipp_vm::run(js).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["220 4004 406"]);
}

#[test]
fn escaped_getter_observes_tdz_then_initialization() {
    let js = r#"
'use strict';
function make(i, before) {
    const read = () => state;
    const call = () => read();
    if (before) before(call);
    let state = i;
    return call;
}
let last;
for (let i = 0; i < 3000; i++) last = make(i, null);
let escaped;
const next = make(7, f => {
    escaped = f;
    try { f(); } catch (e) { console.log(e.name); }
});
console.log(last(), escaped(), next());
"#;
    let out = zipp_vm::run(js).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["ReferenceError", "2999 7 7"]);
}
