//! `new F(...)` of a plain function in the optimizing tier runs in the
//! shared construct stub, as a class's does (`CTOR_CHAIN_PLAIN`). The rules
//! around it: `F.prototype` replaced outside, by the body, or by a value
//! that is no object; bodies that return objects or primitives, throw,
//! recurse or collect; argument counts, `arguments`, rest, `new.target`;
//! closures of one body; classes over functions; and callees that are no
//! constructors. `EXPECTED` is Node 24's output, and every mode must print
//! it.

const PROGRAM: &str = r##"'use strict';
// `new F(...)` of plain constructor functions, many times from one place.
const N = 2000;
const say = (k, v) => console.log(k + ': ' + v);
const keysOf = (o) => Object.keys(o).join(',');
const make = (F, a, b, c) => new F(a, b, c);
const make0 = (F) => new F();
const make6 = (F, a) => new F(a, a + 1, a + 2, a + 3, a + 4, a + 5);
function Pt(x, y) { if (x > 1e9) throw new Error('big'); this.x = x; this.y = y; this.sum = add(x, y); }
Pt.prototype.len = function () { return this.sum; };
function add(a, b) { return a === undefined || b === undefined ? -1 : a + b; }
{ let s = 0, o; for (let i = 0; i < N * 3; i++) { o = make(Pt, i, i + 1); s += o.len() + (o instanceof Pt ? 1 : 0) + (o.constructor === Pt ? 1 : 0); } say('point', s + ' ' + keysOf(o) + ' ' + JSON.stringify(o)); }
{ // the prototype replaced: outside, by the body, by defineProperty, with values that are no objects
  function F(v) { this.v = add(v, 1); if (F.swap) { F.swap = false; F.prototype = F.next; } this.w = 2; }
  const log = []; let s = 0;
  const run = (t) => { let o; for (let i = 0; i < 700; i++) { o = make(F, i); s += o.v + (o.tag || 0); } log.push(t + ':' + (Object.getPrototypeOf(o) === F.prototype) + (Object.getPrototypeOf(o) === Object.prototype) + (o.tag || '') + (o instanceof Object)); };
  run('start'); F.prototype = { tag: 1 }; run('object'); F.prototype.tag = 2; run('same object');
  F.next = { tag: 3 }; F.swap = true; run('by the body'); Object.defineProperty(F, 'prototype', { value: { tag: 4 } }); run('defined');
  for (const p of [null, 5, 'str', undefined, Symbol.iterator]) { F.prototype = p; run(String(p)); }
  F.prototype = Pt.prototype; run('of another'); F.prototype = new Proxy({ tag: 5 }, {}); run('proxy'); F.prototype = function f() {}; F.prototype.tag = 6; run('function');
  F.other = 1; run('own property'); Object.freeze(F); run('frozen'); try { F.prototype = {}; } catch (e) { log.push(e.name); } run('kept');
  say('prototype', s + ' ' + log.join(' | '));
}
{ // what the body returns
  const shared = { shared: 1 }; const kinds = [undefined, null, 5, 'text', true, Symbol.iterator, 10n, shared, [1, 2], () => 7, new Date(0), NaN];
  function R(k) { this.k = k; this.pad = add(k, 1); return kinds[k]; }
  let s = 0; const log = [];
  for (let i = 0; i < N * 3; i++) { const o = make(R, i % 12); s += o.k === undefined ? 1000 : o.k; if (i < 12) log.push(o instanceof R ? 'new' : typeof o === 'function' ? o() : JSON.stringify(o)); }
  say('returned', s + ' ' + log.join(' | '));
}
{ // argument counts, `arguments`, rest, defaults, new.target, arrows that capture `this`
  function A(a, b, c) { this.a = a; this.b = b; this.c = c; this.n = add(a, b); }
  function B() { this.n = arguments.length; this.last = arguments[arguments.length - 1]; }
  function C(a, ...r) { this.a = a; this.r = r.length; }
  function D(a, b = a + 1, { c } = { c: b }) { this.a = a; this.b = b; this.c = c; }
  function E(a) { this.t = new.target === E; this.a = a; }
  function G(a) { this.a = a; this.get = () => this.a + a; }
  function H(a, b, c, d, e, f, g, h) { this.s = add(a, h) + (f || 0); this.h = h; }
  let s = 0, t = '';
  for (let i = 0; i < N; i++) for (const F of [A, B, C, D, E, G, H]) for (const m of [make, make0, make6]) { const o = m(F, i, i + 1, i + 2); if (i === N - 1) t += JSON.stringify(o) + (o.get ? o.get() : ''); s += (o.a || 0) + (o.n || 0) + (o.s || 0) + (o.get ? o.get() || 0 : 0); }
  say('arguments', s + ' ' + t);
}
{ // throws, before and after stores, and the frames above
  function T(i) { this.i = i; if (i % 7 === 3) throw new RangeError('no ' + i); this.j = add(i, i); if (i % 11 === 4) null.x; this.k = 1; }
  function Outer(i) { this.a = i; try { this.t = new T(i); } catch (e) { this.t = null; this.e = e.name; } this.b = add(i, 1); }
  let s = 0, names = {}; for (let i = 0; i < N * 2; i++) { const o = make(Outer, i); s += o.b + (o.t ? o.t.j : 0); names[o.e] = (names[o.e] || 0) + 1; }
  let st = 0; for (let i = 0; i < N; i++) { try { make(T, i); } catch (e) { if (/\bT\b/.test(e.stack) && /\bmake\b/.test(e.stack)) st++; } }
  say('throws', s + ' ' + JSON.stringify(names) + ' ' + st);
}
{ // closures of one body, each with its own prototype and variables; functions that die
  const mk = (n) => { function K(v) { this.v = v + n; this.w = add(n, v); } if (n % 3) K.prototype.n = n; else K.prototype = { n: -n }; return K; };
  const fs = Array.from({ length: 30 }, (_, n) => mk(n)); let s = 0, bad = 0;
  for (let i = 0; i < N * 3; i++) { const n = i % 30, o = make(fs[n], i); s += o.v + o.n; if (o.w !== i + n || Object.getPrototypeOf(o) !== fs[n].prototype) bad++; }
  for (let i = 0; i < N * 3; i++) { const K = mk(i % 100), a = make(K, i), b = make(K, i + 1); if (a.n !== b.n || a.v + 1 !== b.v || !(a instanceof K) || Object.getPrototypeOf(b) !== K.prototype) bad++; s += a.n; }
  say('closures', s + ' ' + bad);
}
{ // recursion, chains of constructors, many live objects, a collection in the body
  function Tree(d) { this.d = d; this.l = d > 0 ? new Tree(d - 1) : null; this.r = d > 0 ? new Tree(d - 1) : null; }
  const count = (t) => t ? 1 + count(t.l) + count(t.r) : 0; let s = 0; for (let i = 0; i < 40; i++) s += count(make(Tree, 8));
  function Deep(n) { this.n = n; this.next = n ? new Deep(n - 1) : null; } let e = ''; try { make(Deep, 1e6); } catch (x) { e = x.name; } let d = 0; for (let o = make(Deep, 500); o; o = o.next) d++;
  function Big(i) { this.i = i; this.junk = []; if (i % 400 === 0) for (let k = 0; k < 3e4; k++) this.junk = [k, this.junk.length]; this.end = i; this.self = this; }
  const live = []; for (let i = 0; i < N * 2; i++) live.push(make(Big, i)); let bad = 0; live.forEach((o, i) => { if (o.i !== i || o.end !== i || o.self !== o || !(o instanceof Big)) bad++; });
  say('trees', s + ' ' + e + ' ' + d + ' ' + bad);
}
{ // a class over a function, a function over a function, Reflect.construct, a bound one, a class after the function
  function Base(a) { this.a = a; this.nt = add(a, 1); } Base.prototype.hi = function () { return 'hi' + this.a; };
  class Sub extends Base { constructor(a) { super(a); this.sub = 1; } } class Sub2 extends Base {} function Kid(a) { Base.call(this, a); this.kid = 1; } Kid.prototype = Object.create(Base.prototype);
  const Bound = Base.bind(null, 9); let s = 0, t = '';
  for (let i = 0; i < N; i++) { const os = [make(Base, i), make(Sub, i), make(Sub2, i), make(Kid, i), make(Bound, i), Reflect.construct(Base, [i], Sub), Reflect.construct(Kid, [i], Base)]; for (const o of os) s += o.nt; if (i === N - 1) t = os.map((o) => o.hi() + keysOf(o) + (o instanceof Sub ? 'S' : '') + (o instanceof Kid ? 'K' : '')).join(' | '); }
  say('mixed', s + ' ' + t);
}
{ // things that are no constructors, in the same place
  const bad = [() => 1, { f() {} }.f, async function () {}, function* () {}, undefined, {}, Math.max]; let s = 0; const names = new Set();
  for (let i = 0; i < N; i++) { try { s += make(i % 3 ? Pt : bad[i % 7], i, 1).x || 0; } catch (e) { names.add(e.name); s += 1; } } say('not constructors', s + ' ' + [...names]);
}
"##;

const EXPECTED: &str = r##"point: 36012000 x,y,sum {"x":5999,"y":6000,"sum":11999}
prototype: 3952899 start:truefalsetrue | object:truefalse1true | same object:truefalse2true | by the body:truefalse3true | defined:truefalse4true | null:falsetruetrue | 5:falsetruetrue | str:falsetruetrue | undefined:falsetruetrue | Symbol(Symbol.iterator):falsetruetrue | of another:truefalsetrue | proxy:truefalse5true | function:truefalse6true | own property:truefalse6true | frozen:truefalse6true | TypeError | kept:truefalse6true
returned: 2016000 new | new | new | new | new | new | new | {"shared":1} | [1,2] | 7 | "1970-01-01T00:00:00.000Z" | new
arguments: 38005000 {"a":1999,"b":2000,"c":2001,"n":3999}{"n":-1}{"a":1999,"b":2000,"c":2001,"n":3999}{"n":3,"last":2001}{"n":0}{"n":6,"last":2004}{"a":1999,"r":2}{"r":0}{"a":1999,"r":5}{"a":1999,"b":2000}{"b":null,"c":null}{"a":1999,"b":2000}{"t":true,"a":1999}{"t":true}{"t":true,"a":1999}{"a":1999}3998{}NaN{"a":1999}3998{"s":-1}{"s":-1}{"s":2003}
throws: 20470260 {"undefined":3117,"RangeError":571,"TypeError":312} 442
closures: 18212040 0
trees: 20440 RangeError 501 0
mixed: 12026000 hi1999a,nt | hi1999a,nt,subS | hi1999a,nt | hi1999a,nt,kidK | hi9a,nt | hi1999a,ntS | hi1999a,nt,kid
not constructors: 1333334 TypeError"##;

/// `program`'s outcome on a thread that declares its stack, as a host whose
/// programs may recurse without end must (`set_native_stack_bytes`).
fn run(program: &'static str) -> zipp_vm::Outcome {
    const STACK: usize = 64 << 20;
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            zipp_vm::set_native_stack_bytes(STACK);
            zipp_vm::run(program).expect("source compiles")
        })
        .expect("thread")
        .join()
        .expect("no panic")
}

#[test]
fn new_plain_function_stub_answer_as_node() {
    let out = run(PROGRAM);
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let got: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    for (i, want) in EXPECTED.lines().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(want), "line {i}");
    }
    assert_eq!(got.len(), EXPECTED.lines().count());
}

#[test]
fn new_plain_function_stub_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no helper thread", "ZIPP_NO_OPT_THREAD", "1"),
        ("helper call", "ZIPP_NO_NEW_PLAIN_STUB", "1"),
        ("verify barriers", "ZIPP_NURSERY_VERIFY", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["new_plain_function_stub_answer_as_node", "--exact", "--nocapture"])
            .env(key, value)
            .output()
            .expect("spawn child");
        assert!(
            out.status.success(),
            "{name}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
