//! String search on a receiver holding a lone surrogate (searched in its own
//! WTF-8 bytes, never a lossy copy) and `Array.prototype.slice` deciding the
//! dense copy from the sliced range alone. The expected lines are Node's.

const SOURCE: &str = r#"
var out = [];
var log = function () { out.push(Array.prototype.join.call(arguments, " ")); };
var methods = ["indexOf", "lastIndexOf", "includes", "startsWith", "endsWith"];
function probe(label, s, needles) {
  for (var m = 0; m < methods.length; m++) {
    var row = [];
    for (var n = 0; n < needles.length; n++) {
      for (var p = -1; p <= s.length + 1; p++) row.push(String(s[methods[m]](needles[n], p)));
      row.push(String(s[methods[m]](needles[n])));
    }
    log(label, methods[m], row.join(","));
  }
}
var base = "abé日x😀yx";
var lone = base.slice(0, 3) + "\ud800" + base.slice(3) + "\udc00x�";
var needles = ["x", "é", "日x", "😀", "�", "x�", "", "\ud800", "\ude00y", "zz"];
probe("lone", lone, needles);
probe("wellformed", base + "�", needles);
var pairSplit = "😀😀";
probe("pair", pairSplit, ["😀", "\ude00", "\ud83d"]);
// A find-all loop over a long receiver with one lone surrogate.
var long = ("abcéx").repeat(2000);
long = long.slice(0, 7) + "\udbff" + long.slice(7);
var hits = 0, at = long.indexOf("x");
while (at >= 0) { hits++; at = long.indexOf("x", at + 1); }
var back = 0, last = long.lastIndexOf("x");
while (last >= 0) { back++; last = last === 0 ? -1 : long.lastIndexOf("x", last - 1); }
log("find-all", hits, back);

// slice: a hole outside the range keeps the dense copy exact; one inside
// reads through the prototype; a hole sliced out stays a hole.
var a = [0, 1, 2, 3, 4, 5, 6, 7];
delete a[1];
log("outside", JSON.stringify(a.slice(3, 6)), a.slice(3, 6).length);
log("inside", JSON.stringify(a.slice(0, 3)), 1 in a.slice(0, 3));
Array.prototype[1] = "proto";
log("inside-proto", JSON.stringify(a.slice(0, 3)), a.slice(-8, 2).join("|"));
delete Array.prototype[1];
var big = []; for (var i = 0; i < 1000; i++) big.push(i); delete big[999];
log("big", big.slice(8, 24).join(","), big.slice(990).length, 9 in big.slice(990));
console.log(out.join("\n"));
"#;

fn node_output(source: &str) -> Vec<String> {
    let out = std::process::Command::new("node")
        .arg("-e")
        .arg(source)
        .output()
        .expect("node on PATH");
    assert!(out.status.success(), "node failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout)
        .expect("node output is UTF-8")
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn search_and_slice_match_node() {
    let out = zipp_vm::run(SOURCE).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let lines: Vec<String> = out.output.join("\n").lines().map(str::to_owned).collect();
    assert_eq!(lines, node_output(SOURCE));
}

#[test]
fn dense_search_matches_node_after_warmup_and_from_index_coercion() {
    let src = r#"
function has(a, x) { return a.includes(x); }
function last(a, x) { return a.lastIndexOf(x); }
const a = ['foo', 'bar', 'foo', , NaN, -0, undefined, BigInt('42')];
let sum = 0;
for (let i = 0; i < 3000; i++) {
  sum += last(a, 'foo') + has(a, 'bar') + has('foo:bar', ':');
}
console.log(sum, last(a, BigInt('42')), last(a, undefined), last(a, 0), last(a, NaN));
console.log(has(a, NaN), has([,], undefined), last([,], undefined));
console.log(has('a\ud800b', 'b'), has('😀', '\ude00'), has('😀', '😀'), has('', ''));
console.log(last('abcabc', ''), last('abcabc', 'bc'), last('éaé', 'é'));
for (const p of [undefined, null, true, false, '2', '-1', ' 0x2 ', 'bad', NaN, 2.8, -0.5, -1, -8, -9, Infinity, -Infinity, 2**40]) {
  console.log(a.indexOf('foo', p), a.lastIndexOf('foo', p), a.includes(undefined, p));
}
// Capture the original length, then observe mutations made during ToInteger.
const grow = ['x', 'y'], getter = ['x', 'y'], proto = ['x', 'y'];
console.log(grow.indexOf('z', {valueOf() { grow.push('z'); return 0; }}));
console.log(getter.lastIndexOf('z', {valueOf() {
  Object.defineProperty(getter, '1', {get() { return 'z'; }}); return 1;
}}));
console.log(proto.includes('z', {valueOf() {
  delete proto[1]; Object.setPrototypeOf(proto, {1: 'z'}); return 0;
}}));
console.log([].lastIndexOf(1, {valueOf() { throw Error('unreachable'); }}));
"#;
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    assert_eq!(out.output, node_output(src));
}

#[test]
fn last_index_of_starts_at_the_logical_stack_top() {
    let src = r#"
function lookup(items, value, top) { return items.lastIndexOf(value, top); }
const a = {}, b = {}, items = [a, b, a, b, a];
let sum = 0;
for (let i = 0; i < 3000; i++) {
  sum += lookup(items, i & 1 ? a : b, i & 1 ? 2 : 1);
  sum += lookup([7, 9, 7], 7, 0);
}
console.log(sum, lookup(items, a, 3), lookup(items, a, 99), lookup(items, a, -2), lookup(items, a, -6));
console.log(lookup([undefined, , 2], undefined, 1), lookup([NaN], NaN, 0), lookup([-0], 0, 0));
let calls = 0;
console.log(lookup(items, a, { valueOf() { calls++; items[2] = b; return 2; } }), calls);
"#;
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    assert_eq!(out.output, node_output(src));
}

#[test]
fn array_search_rechecks_the_store_after_coercion() {
    let src = r#"
const a = [0, 'x', , 'x', undefined, NaN];
for (const pos of [new Number(2), Object('-2'), Object(true), [1], {valueOf() {return -1.8;}}]) {
  console.log(a.indexOf('x', pos), a.lastIndexOf('x', pos), a.includes(NaN, pos));
}
let calls = 0;
for (const method of ['indexOf', 'lastIndexOf', 'includes']) {
  for (const start of [-3, -1, 0, 1, 2, 4, Infinity]) {
    const b = [0, 1, 2, 3];
    console.log(b[method](undefined, {valueOf() { calls++; b.length = 1; return start; }}));
  }
  const c = [0, 0, 0];
  console.log(c[method](1, {valueOf() { calls++; c[1] = 1; c[2**22] = 1; return -1; }}));
  const d = new Array(2**32 - 1);
  console.log(d[method](undefined, {valueOf() {
    calls++; d.length = 2; return method === 'lastIndexOf' ? 3 : -2;
  }}));
  try { a[method](1, {valueOf() { calls++; throw 'stop'; }}); } catch (e) { console.log(e); }
  const seen = [];
  const proxy = new Proxy([0, , 2], {
    get(o, k) { seen.push('get' + k); return o[k]; },
    has(o, k) { seen.push('has' + k); return k in o; }
  });
  const p = {valueOf() { seen.push('from'); return method === 'lastIndexOf' ? 2 : 0; }};
  console.log(Array.prototype[method].call(proxy, 5, p), seen.join('|'));
}
console.log(calls);
const inherited = [0, 1, 2];
console.log(inherited.includes(8, {valueOf() {
  inherited.length = 1;
  Array.prototype[2] = 8;
  return -1;
}}));
delete Array.prototype[2];
"#;
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    assert_eq!(out.output, node_output(src));
}

#[test]
fn colliding_slices_and_shared_outputs() {
    let out = zipp_vm::run(
        r##"
function checkStrings() {
    const saved = [];
    for (let k = 0; k < 800; k++) {
        const value = "abcdefgh" + (1000 + k % 7) + "ijklmnop";
        const source = "(" + value + ")";
        const piece = source.slice(1,-1);
        const other = /\((.*)\)/.exec(source)[1];
        let growing = source.substring(1,21);
        growing += "!";
        if (growing !== value + "!" || piece !== value || other !== piece) throw "piece";
        if (k < 7) saved.push(other);
        for (const n of [9, 23, 24, 64, 256, 257]) {
            const txt = value.padEnd(n, "xyz").slice(0,n);
            const slice = ("#" + txt + "#").slice(1,-1);
            if (slice !== txt || ("é" + txt).slice(1) !== slice) throw "length";
        }
    }
    console.log(saved.join("|"));
}
checkStrings();
"##,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["abcdefgh1000ijklmnop|abcdefgh1001ijklmnop|abcdefgh1002ijklmnop|abcdefgh1003ijklmnop|abcdefgh1004ijklmnop|abcdefgh1005ijklmnop|abcdefgh1006ijklmnop"]);
}
