//! Node 24.19.0 reference output for copying a source before replacing fields.

fn check(source: &str, expected: &[&str]) {
    let out = zipp_vm::run(source).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn replacement_preserves_order_and_shallow_aliases_across_slab_sizes() {
    check(
        r#"
"use strict";
function update(o, n) {
    return {...o, children: [n], score: n, score: n + 1};
}
const original = {kind: "item", children: [7], score: -1, shared: {id: 3}};
let sum = 0, copy;
for (let i = 0; i < 1200; i++) {
    copy = update(original, i);
    sum += copy.score + copy.children[0];
}
copy.kind = "copy";
original.score = 8;
copy.shared.id++;
console.log(Object.keys(copy).join(","), sum, copy.score, original.score);
console.log(original.kind, original.children[0], original.shared.id, copy.shared === original.shared);
const extended = {...copy, first: 1, second: 2, children: null};
console.log(Object.keys(extended).join(","), extended.children, copy.children[0]);
const widths = [];
for (const n of [1, 4, 5, 6, 8, 12, 16, 24, 32, 33]) {
    const o = {children: "old"};
    for (let i = 1; i < n; i++) o["p" + i] = i;
    const result = update(o, n);
    if (o.children !== "old" || result.children[0] !== n || result.score !== n + 1)
        throw Error("width " + n);
    widths.push(Object.keys(result).length);
}
console.log(widths.join(","));
"#,
        &[
            "kind,children,score,shared 1440000 1200 8",
            "item 7 4 true",
            "kind,children,score,shared,first,second null 1199",
            "2,5,6,7,9,13,17,25,33,34",
        ],
    );
}

#[test]
fn copy_precedes_rhs_even_when_the_property_will_be_overwritten() {
    check(
        r#"
"use strict";
const events = [];
function replace(o, rhs) { return {...o, children: rhs(o)}; }
function change(o) {
    events.push("rhs");
    o.kind = "changed";
    return 9;
}
const plain = {kind: "old", children: 3};
for (let i = 0; i < 800; i++) replace(plain, () => 0);
const snapshot = replace(plain, change);
console.log(snapshot.kind, plain.kind, snapshot.children);
const key = Symbol("meta");
const special = {
    kind: "original",
    get children() { events.push("get"); this.after++; return 4; },
    after: 1, 2: "two", [key]: 5, ["__proto__"]: "data"
};
Object.defineProperty(special, "hidden", {value: 6});
const copy = replace(special, change);
const desc = Object.getOwnPropertyDescriptor(copy, "children");
console.log(events.join(","), Object.keys(copy).join(","), copy.kind, copy.after, copy[key]);
console.log(desc.value, desc.writable, desc.enumerable, desc.configurable,
            copy.__proto__, Object.getPrototypeOf(copy) === Object.prototype);
try {
    replace({get children() { events.push("throw"); throw "stop"; }}, change);
} catch (e) { console.log(e, events.join(",")); }
events.length = 0;
const proxy = new Proxy({kind: "proxy", children: 1}, {
    get(target, k) { events.push(k); return target[k]; }
});
const proxied = replace(proxy, change);
console.log(events.join(","), proxied.kind, proxied.children);
"#,
        &[
            "old changed 9",
            "rhs,get,rhs 2,kind,children,after,__proto__ original 2 5",
            "9 true true true data true",
            "stop rhs,get,rhs,throw",
            "kind,children,rhs proxy 9",
        ],
    );
}

#[test]
fn retained_aliases_and_replacement_values() {
    check(
        r#"
"use strict";
function make(n) {
    return [{id: n + 1}];
}
function replace(o, n) {
    return {...o, children: make(n)};
}
const keep = [];
for (let i = 0; i < 1536; i++) {
    const src = {id: i, children: null, meta: {index: i}, tail: "kept"};
    const copy = replace(src, i);
    if (copy.meta !== src.meta) throw Error("alias");
    src.meta = null;
    src.tail = "gone";
    if (i % 32 === 0) keep.push(copy);
}
let sum = 0;
for (let i = 0; i < keep.length; i++) {
    const obj = keep[i];
    if (obj.tail !== "kept" || obj.id !== 32 * i) throw Error("changed");
    sum += obj.meta.index + obj.children[0].id;
}
console.log(keep.length, sum);
"#,
        &["48 72240"],
    );
}

#[test]
fn retained_values_survive_collections() {
    // The RHS can allocate after the copy and before the final write.
    for (key, value) in [
        ("ZIPP_NURSERY_YOUNG_BUDGET", "1024"),
        ("ZIPP_GC_STRESS", "1"),
    ] {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "retained_aliases_and_replacement_values"])
            .env_remove("ZIPP_GC_STRESS")
            .env(key, value)
            .env("ZIPP_NURSERY_VERIFY", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{key}: {stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
