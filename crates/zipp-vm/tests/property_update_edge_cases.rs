//! Property writes, updates and class or array operations at the edges of
//! their steps: what is converted when, and with which receiver.

fn run_ok(src: &str) -> Vec<String> {
    let src = format!("var log = (...a) => console.log(...a.map(String));\n{src}");
    zipp_vm::run(&src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn a_write_through_a_proxy_reaches_every_kind_of_setter() {
    let src = r##"
var r = [], p;
function put(name, target, key = "g") {
  p = new Proxy(target, {});
  try { p[key] = 1; } catch (e) { r.push(e.name); }
  log(name + ": " + r.join() + " own:" + Object.prototype.hasOwnProperty.call(target, key));
  r = [];
}
class C { get g() { return 1; } set g(v) { r.push(this === p); } static set s(v) { r.push(this === p); } }
put("class accessor", new C());
put("static accessor", C, "s");
class D extends C {}
put("inherited static accessor", D, "s");
put("inherited accessor", new D());
put("literal accessor", { set g(v) { r.push(this === p); } });
put("prototype literal", Object.create({ set g(v) { r.push(this === p); } }));
put("getter only", new (class { get g() { return 1; } })());
put("own data", { g: 0 });
put("new data", {});
put("proxy of a proxy", new Proxy(new C(), {}));
var outer = new Proxy({ __proto__: new Proxy({}, { set(t, k, v, q) { r.push("trap " + (q === outer)); return true; } }) }, {});
outer.g = 1; log("trap on the chain: " + r.join()); r = [];
p = new Proxy(new C(), { set(t, k, v, q) { return Reflect.set(t, k, v, q); } });
p.g = 1; log("Reflect.set: " + r.join()); r = [];
p = new Proxy(new C(), {}); p.g += 1; Object.assign(p, { g: 1 }); log("other writes: " + r.join()); r = [];
class E1 { #x = 1; set g(v) { this.#x = v; } }
put("private field", new E1());
class L extends Array { set tag(v) { r.push(this === p); } }
put("array subclass", new L(), "tag");
p = new Proxy([1, 2, 3], {}); p.length = 1; p[1] = 9; log(JSON.stringify(p) + " " + p.length);
var frozen = new Proxy(Object.freeze({ g: 0 }), {}); frozen.g = 1; log(frozen.g);
(function () { "use strict"; try { frozen.g = 1; } catch (e) { log(e.name); } })();
"##;
    assert_eq!(
        run_ok(src),
        [
            "class accessor: true own:false",
            "static accessor: true own:true",
            "inherited static accessor: true own:false",
            "inherited accessor: true own:false",
            "literal accessor: true own:true",
            "prototype literal: true own:false",
            "getter only:  own:false",
            "own data:  own:true",
            "new data:  own:true",
            "proxy of a proxy: true own:false",
            "trap on the chain: trap true",
            "Reflect.set: true",
            "other writes: true,true",
            "private field: TypeError own:false",
            "array subclass: true own:false",
            "[1,9] 2",
            "0",
            "TypeError",
        ]
    );
}

#[test]
fn a_postfix_update_gives_back_negative_zero() {
    let src = r##"
function s(v) { return Object.is(v, -0) ? "-0" : String(v); }
function local(x) { return x++; }
function down(x) { return x--; }
function kept(x) { let r = x++; return r; }
function coalesced(x) { return x++ ?? 5; }
function property(x) { var o = { v: x }; return o.v++; }
function element(x) { var o = [x]; return o[0]++; }
function captured(x) { let y = x; return (() => y++)(); }
var g; function shared(x) { g = x; return g++; }
class Q {
  #p = 0; static s = 0;
  priv(x) { this.#p = x; return this.#p++; }
  stat(x) { Q.s = x; return Q.s++; }
}
var q = new Q();
var T = new Float64Array(1); function typed(x) { T[0] = x; return T[0]++; }
function converted(x) { var o = { valueOf() { return x; } }; return o++; }
function big(x) { return x++; }
var all = [local, down, kept, coalesced, property, element, captured, shared, x => q.priv(x), x => q.stat(x), typed, converted];
log(all.map(f => s(f(-0))).join());
for (var i = 0; i < 1500; i++) for (var f of all) f(i & 1 ? 1.5 : i);
log(all.map(f => s(f(-0))).join());
log(all.map(f => s(f(0)) + s(f(-1.5)) + s(f(7))).join());
log(String(big(5n)) + typeof big(5n) + " " + s(local("-0")));
"##;
    let zeros = vec!["-0"; 12].join(",");
    let rest = vec!["0-1.57"; 12].join(",");
    assert_eq!(run_ok(src), [zeros.as_str(), &zeros, &rest, "5bigint -0"]);
}

#[test]
fn a_loop_adds_up_postfix_values_as_before() {
    let src = r##"
function run(n, z) { let x = z, t = 0, neg = 0; for (let i = 0; i < n; i++) { const o = x++; t += o; if (Object.is(o, -0)) neg++; if (x > 3) x = z; } return t + " " + neg; }
log(run(10, -0)); log(run(4000, -0)); log(run(4000, 0)); log(run(4000, 0.5));
"##;
    assert_eq!(run_ok(src), ["13 3", "6000 1000", "6000 0", "5999 0"]);
}

#[test]
fn a_computed_static_key_is_converted_before_any_initialiser() {
    let src = r##"
var L = [];
function K(n) { return { toString() { L.push("key " + n); return n; } }; }
function show() { log(L.join(", ")); L = []; }
class A { [K("m")]() {} static [K("s")] = L.push("init s"); static [K("t")] = L.push("init t"); [K("f")] = 1; static { L.push("block"); } }
show();
log(Object.keys(A).join());
try { class C { static [{ toString() { throw "key threw"; } }] = L.push("initialiser ran"); } } catch (e) { L.push(e); }
show();
var sym = Symbol("y");
class B { static [sym] = 1; static [1 + 1] = 2; static [null] = 3; static [{ [Symbol.toPrimitive]() { return sym; } }] = 4; }
log(B[sym] + " " + B[2] + " " + B.null);
try { class P { static ["proto" + "type"] = 1; } } catch (e) { L.push(e.name); }
show();
"##;
    assert_eq!(
        run_ok(src),
        ["key m, key s, key t, key f, init s, init t, block", "s,t", "key threw", "4 2 3", "TypeError"]
    );
}

#[test]
fn copying_methods_read_an_array_like_once_and_in_order() {
    let src = r##"
var L = [];
function show(x) { log(L.join(", ") + (x ? " = " + JSON.stringify(x) : "")); L = []; }
var o = { get length() { L.push("length"); return 3; }, get 0() { L.push("get 0"); return "c"; }, get 1() { L.push("get 1"); return "a"; }, get 2() { L.push("get 2"); return "b"; } };
var A = Array.prototype;
show(A.with.call(o, { valueOf() { L.push("index"); return 1; } }, "x"));
show(A.with.call(o, -1, "x"));
try { A.with.call(o, 9, "x"); } catch (e) { L.push(e.name); }
show();
try { A.with.call(o, -4, "x"); } catch (e) { L.push(e.name); }
show();
show(A.toSorted.call(o));
show(A.toSorted.call(o, (a, b) => a < b ? 1 : -1));
for (const m of ["with", "toSorted"]) {
  try { A[m].call({ length: 2 ** 32, get 0() { L.push("read"); } }, ...(m === "with" ? [0] : [])); } catch (e) { L.push(e.name); }
}
show();
log(JSON.stringify(A.with.call("abc", 1, "x")) + JSON.stringify(A.toSorted.call("bca")) + JSON.stringify([1, , 3].with(0, 5)));
try { A.with.call({ length: 0 }, 0, 1); } catch (e) { log(e.name); }
"##;
    assert_eq!(
        run_ok(src),
        [
            r#"length, index, get 0, get 2 = ["c","x","b"]"#,
            r#"length, get 0, get 1 = ["c","a","x"]"#,
            "length, RangeError",
            "length, RangeError",
            r#"length, get 0, get 1, get 2 = ["a","b","c"]"#,
            r#"length, get 0, get 1, get 2 = ["c","b","a"]"#,
            "RangeError, RangeError",
            r#"["a","x","c"]["a","b","c"][5,null,3]"#,
            "RangeError",
        ]
    );
}

#[test]
fn a_collection_reads_its_adder_from_new_targets_prototype() {
    let src = r##"
function P() {} P.prototype = { mark: 1 };
for (const [C, a] of [[Map, [[1, 2]]], [Set, [1]], [WeakMap, [[{}, 1]]], [WeakSet, [{}]]]) {
  try { Reflect.construct(C, [a], P); log(C.name + " did not throw"); } catch (e) { log(C.name + " " + e.name); }
}
function Q() {} Q.prototype = { __proto__: Map.prototype, set(k, v) { seen.push(k + "=" + v); return Map.prototype.set.call(this, k, v); } };
var seen = [], m = Reflect.construct(Map, [[["a", 1], ["b", 2]]], Q);
log(seen.join() + " " + m.size + " " + (Object.getPrototypeOf(m) === Q.prototype));
log(Reflect.construct(Map, [], P).mark + " " + Reflect.construct(Set, [null], P).mark);
"##;
    assert_eq!(
        run_ok(src),
        ["Map TypeError", "Set TypeError", "WeakMap TypeError", "WeakSet TypeError", "a=1,b=2 2 true", "1 1"]
    );
}

#[test]
fn concat_copies_holes() {
    let src = r##"
function show(r) { log(r.length + " " + Object.keys(r).join() + " " + r.map(String).join("|")); }
var a = [1, , 3];
show(a.concat([4, , 6], 7));
var b = []; b[5] = 1; show(b.concat(b));
class A extends Array {} var c = new A(1, 2, 3); delete c[1]; show([].concat(c));
A.prototype[1] = "p"; show([].concat(c)); show([,].concat(c, [,]));
var d = [, 2]; Object.setPrototypeOf(d, { 0: "z", __proto__: Array.prototype }); show([0].concat(d));
Object.prototype[1] = "op"; show(a.concat(a)); delete Object.prototype[1];
show(a.concat(a));
var v = []; v[3] = 1; v[1000000] = 2; v[7] = 5;
var w = v.concat([9], v); log(w.length + " " + Object.keys(w).join() + " " + w[1000001] + w[2000002]);
"##;
    assert_eq!(
        run_ok(src),
        [
            "7 0,2,3,5,6 1||3|4||6|7",
            "12 5,11 |||||1||||||1",
            "3 0,2 1||3",
            "3 0,1,2 1|p|3",
            "5 1,2,3 |1|p|3|",
            "3 0,1,2 0|z|2",
            "6 0,1,2,3,4,5 1|op|3|1|op|3",
            "6 0,2,3,5 1||3|1||3",
            "2000003 3,7,1000000,1000001,1000005,1000009,2000002 92",
        ]
    );
}

#[test]
fn every_mode_agrees() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, var, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("no_jit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "7"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["--skip", "every_mode_agrees"])
            .env(var, value)
            .output()
            .expect("spawn mode child");
        assert!(out.status.success(), "{name} mode failed:\n{}", String::from_utf8_lossy(&out.stdout));
    }
}
