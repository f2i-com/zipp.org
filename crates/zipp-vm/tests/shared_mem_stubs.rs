//! Shared dynamic calls must use the current caller's register window.
//! Mix widths, explicit receivers and keyed reads around nested calls.
#[test]
fn variable_windows_and_keyed_receivers() {
    let locals = (0..72)
        .map(|i| format!("let v{i}=i+{i};"))
        .collect::<String>();
    let src = r#"
"use strict";
function plus(a,b,c,d) { return this.n+a+b+c+d; }
function minus(a,b,c,d) { return this.n+a-b-c-d; }
function narrow(o, fn, i) { return fn.call(o, i, 2, 3, 4); }
function wide(o, fn, i) {
    LOCALS
    let value = fn.apply(o, [i, 2, 3, 4]);
    return value + v71 - v0;
}
const rows = [];
for (let i=0; i<32; i++) {
    const o = {n:i, x:1, y:2};
    o["extra"+i] = i;
    if (i&4) { o.drop = 0; o.keep = 1; delete o.drop; }
    rows.push(o);
}
function run(n) {
    let sum = 0;
    for (let i=0; i<n; i++) {
        let o = rows[i & 31], fn = i&1 ? plus : minus;
        let key = i&2 ? "x" : "y";
        let other = i&2 ? "y" : "x";
        let a = narrow(o, fn, i), b = wide(o, fn, i);
        let expected = (i&31) + i + (i&1 ? 9 : -9);
        if (a!==expected || b!==expected+71) throw Error("wrong window");
        if (!(key in o) || ("absent" in o)) throw Error("membership");
        o[key] = a;
        if (o[key]!==a || o[other] !== (i&2 ? 2 : 1)) throw Error("key mismatch");
        sum += b-a;
    }
    return sum;
}
console.log(run(16000));
"#
    .replace("LOCALS", &locals);
    let out = zipp_vm::run(&src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output.join("\n").trim(), "1136000");
}

#[test]
fn mapped_arguments_do_not_alias_callee_rest() {
    let out = zipp_vm::run(
        r#"
function first(change, ...tail) {
    change();
    return tail[0];
}
function mapped(fn, n) {
    const alias = arguments;
    const original = fn(() => { alias[1] += 1; }, n);
    return n - original;
}
let sum = 0;
for (let i = 0; i < 12000; i++) sum += mapped(first, i);
console.log(sum);
"#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output.join("\n").trim(), "12000");
}
