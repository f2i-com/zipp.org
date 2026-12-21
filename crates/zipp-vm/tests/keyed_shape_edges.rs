//! An own-data branch can reuse its receiver for a following constant-key
//! load. Accessors, proxies and mutations must still run the complete lookup.
const PROGRAM: &str = r#"
const link = Symbol('link');
const other = Symbol('other');
function read(item, visit) {
    let count = 0;
    if (item.kind === 1 && visit(item)) count++;
    const out = item.kind === 1 && item.skip ? item[other] : item[link];
    return count + out;
}
function active(item) { return item.live; }
const a = {kind: 0, [link]: 10};
const b = {[link]: 20, kind: 2};
const c = {kind: 1, [link]: 30, live: true, skip: false};
const d = {kind: 1, [link]: 40, live: false, skip: true, [other]: 50};
const items = [a, b, c, d];
// Feed every shape to the link load, including d which ordinarily reads other.
d.skip = false;
for (const item of items) read(item, active);
d.skip = true;
let sum = 0;
for (let i = 0; i < 16000; ++i) sum += read(items[i & 3], active);
console.log(sum);
let reads = 0;
const changed = {
    get kind() { return ++reads === 1 ? 0 : 1; },
    skip: true, [link]: 60, [other]: 70
};
console.log(read(changed, active), reads);
let log = '';
const proxy = new Proxy(a, {
    get(target, key) {
        log += key === link ? 'L' : 'K';
        return target[key];
    }
});
console.log(read(proxy, active), log);
console.log(read(c, item => {
    item.kind = 0;
    delete item[link];
    Object.setPrototypeOf(item, {[link]: 80});
    return true;
}));
Object.defineProperty(b, link, {get() { ++reads; return 90; }});
console.log(read(b, active), reads);
try {
    read({get kind() { ++reads; throw 'stop'; }}, active);
} catch (e) { console.log(e, reads); }
console.log(read(a, active));

// Exercise named and symbol stores at different offsets, including offset
// zero, two shapes sharing a slot, and a getter/setter added after warmup.
const boxes = [
    {[link]: null, value: null},
    {value: null, [link]: null},
    {a: 1, [link]: null, value: null},
    {a: 1, b: 2, [link]: null, value: null},
    {a: 1, b: 2, c: 3, [link]: null, value: null},
    {a: 1, b: 2, c: 3, d: 4, [link]: null, value: null},
];
function put(box, obj) {
    box[link] = obj;
    box.value = obj;
    return box[link] === obj && box.value === obj;
}
for (let i = 0; i < 12000; ++i) {
    if (!put(boxes[i % boxes.length], {i})) throw Error("store mismatch");
}
let saved, calls = '';
Object.defineProperty(boxes[1], link, {
    get() { calls += 'g'; return saved; },
    set(v) { calls += 's'; saved = v; }
});
console.log(put(boxes[1], {i: 42}), calls, saved.i, boxes[0][link].i, boxes[5].value.i);

// Several shapes share a link slot. Exercise both the threaded edge and
// the ordinary guard through the exceptional layout, then change a shape.
function follow(n) {
    if (n.kind === 1 && n.skip) return -1;
    return n[link];
}
const nodes = [
    {kind: 0, [link]: 11, a: 1},
    {kind: 2, [link]: 12, b: 1},
    {kind: 1, [link]: 13, skip: false},
    {[link]: 14, kind: 0},
    {kind: 3, [link]: 15, c: 1}
];
let total = 0;
for (let i = 0; i < 15000; ++i) total += follow(nodes[i % 5]);
nodes[2].skip = true;
Object.defineProperty(nodes[3], link, {get() { ++reads; return 99; }});
console.log(total, follow(nodes[2]), follow(nodes[3]), reads, follow(nodes[4]));
"#;

#[test]
fn keyed_edge_effects() {
    let run = zipp_vm::run(PROGRAM).unwrap();
    assert!(run.error.is_none(), "{:?}", run.error);
    assert_eq!(
        run.output.join("\n").lines().collect::<Vec<_>>(),
        ["444000", "70 2", "10 KKL", "81", "90 3", "stop 4", "10",
         "true sg 42 11994 11999", "195000 -1 99 5 15"]
    );
}

#[test]
fn keyed_edge_modes() {
    for (key, value) in [
        ("ZIPP_NO_OPT_KEYED_SHAPE_REUSE", "1"),
        ("ZIPP_NOJIT", "1"),
        ("ZIPP_OPT_DEOPT_EVERY", "3"),
        ("ZIPP_NURSERY_VERIFY", "1"),
    ] {
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "keyed_edge_effects"])
            .env("ZIPP_JIT_THRESHOLD", "1")
            .env(key, value)
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&run.stdout);
        assert!(
            run.status.success() && log.contains("1 passed"),
            "{key}\n{log}\n{}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
}
