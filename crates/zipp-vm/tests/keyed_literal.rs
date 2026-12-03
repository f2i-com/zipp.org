//! Object literals whose first key is computed and whose members are all
//! plain data properties: `{ [NEXT]: null, [PREV]: this, nodeType: -1 }`.
//!
//! Such a literal was made by one instruction a member: `NewObject`, then for
//! each member a helper call that found the property's place again (the
//! transition memo, the shape's plan, a comparison of the key, room in the
//! value cell, the mirror). The six members of the literal above cost 180 ns,
//! where a literal of six static keys costs 11. The compiler now stages the
//! keys and values in one register block, in the literal's order of
//! evaluation, and `FinalizeObjectKeyed` makes the object from it. The site
//! remembers the shape its keys made, and when the keys it is given spell
//! that shape's keys again, the object is made whole.
//!
//! What can go wrong is the memo answering for keys that would have made
//! another object, and the order things happen in. Asked here: the order of
//! evaluation, with keys whose conversion runs code; a key repeated, among
//! computed keys and between a computed and a static one; numeric, empty,
//! non-ASCII and BigInt keys; a computed `__proto__`, the shorthand and the
//! colon form; two symbols of one description at one site, registered and
//! well-known symbols; strings spelled like the engine's internal keys; a
//! string that grows in place between two uses of it as a key, and ropes;
//! eight sets of keys at one site and six hundred; a key's conversion or a
//! value that throws; the names function values take; the object afterwards
//! (adds, deletes, redefinition, freezing, enumeration, JSON); values kept
//! across collections; the literal nested, in a class constructor, in a
//! generator across its yields, with sixteen and seventeen members, at the
//! top level of a loop, in a default parameter and in eval.
//!
//! The expected lines are Node 24's. With the memo's comparison cut to the
//! first key, three of them differ.
const PROGRAM: &str = r##"
// Object literals whose first key is computed. One line per check; compared with Node.
var out = [];
function log(s) { console.log(s); }
function desc(o) {
  var keys = Reflect.ownKeys(o), parts = [];
  for (var i = 0; i < keys.length; i++) {
    var k = keys[i], d = Object.getOwnPropertyDescriptor(o, k);
    var v = d.value;
    var vs = typeof v === 'function' ? 'fn:' + v.name : typeof v === 'symbol' ? v.toString() : typeof v === 'object' && v !== null ? '{' + Object.keys(v).join() + '}' : String(v);
    parts.push((typeof k === 'symbol' ? k.toString() : JSON.stringify(k)) + '=' + vs + (d.writable && d.enumerable && d.configurable ? '' : '!'));
  }
  return parts.join(' ') + ' proto:' + (Object.getPrototypeOf(o) === Object.prototype ? 'O' : Object.getPrototypeOf(o) === null ? 'null' : 'other');
}
var A = Symbol('a'), B = Symbol('b'), A2 = Symbol('a'), R = Symbol.for('reg');
var trace = [];
function t(x) { trace.push(x); return x; }
function key(name) { return { toString: function () { trace.push('ts:' + name); return name; } }; }

// 1. fixed symbol keys, the shape made many times
function fixed(i, v) { return { [A]: null, [B]: v, kind: -1, owner: i, parent: null }; }
var last = null, acc = 0;
for (var i = 0; i < 300; i++) { last = fixed(i, last && i % 7 ? null : { i: i }); acc += last.owner; }
log('fixed ' + desc(last) + ' ' + acc);

// 2. order of evaluation
function order() { return { [t(key('k1'))]: t('v1'), [t(key('k2'))]: t('v2'), s: t('v3'), [t('k4')]: t('v4') }; }
for (var i = 0; i < 40; i++) { trace = []; last = order(); }
log('order ' + trace.map(function (x) { return typeof x === 'object' ? 'obj' : x; }).join(',') + ' | ' + desc(last));

// 3. duplicates
function dup(a, b) { return { [a]: 1, [b]: 2, x: 3, [a]: 4 }; }
for (var i = 0; i < 40; i++) last = dup('p', 'q');
log('dup1 ' + desc(last));
for (var i = 0; i < 40; i++) last = dup('x', 'q');
log('dup2 ' + desc(last));
for (var i = 0; i < 40; i++) last = dup('q', 'q');
log('dup3 ' + desc(last));
for (var i = 0; i < 40; i++) last = dup(A, A);
log('dup4 ' + desc(last));
log('dup5 ' + desc(dup('p', 'q')) + ' | ' + desc(dup('x', 'x')));

// 4. numeric and odd keys
function odd(a, b, c) { return { [a]: 'a', [b]: 'b', z: 'z', [c]: 'c' }; }
for (var i = 0; i < 40; i++) last = odd(2, 0, 1);
log('num1 ' + desc(last));
log('num2 ' + desc(odd(1.5, -0, NaN)));
log('num3 ' + desc(odd('01', '1', 1)));
log('num4 ' + desc(odd(null, undefined, true)));
log('num5 ' + desc(odd('', ' ', 'é😀')));
log('num6 ' + desc(odd(4294967295, 4294967294, -1)));
log('num7 ' + desc(odd(10n, 'length', 'constructor')));
for (var i = 0; i < 40; i++) last = odd(i, i + 1, 'k' + i);
log('num8 ' + desc(last));

// 5. __proto__
function pr1(k, v) { return { [k]: v, a: 1 }; }
for (var i = 0; i < 40; i++) last = pr1('__proto__', Array.prototype);
log('proto1 ' + desc(last) + ' ' + Array.isArray(last) + ' ' + (last instanceof Array));
var __proto__ = 7;
function pr2(k) { return { [k]: 1, __proto__ }; }
for (var i = 0; i < 40; i++) last = pr2('w');
log('proto2 ' + desc(last));
function pr3(k, p) { return { [k]: 1, __proto__: p }; }
for (var i = 0; i < 40; i++) last = pr3('w', Array.prototype);
log('proto3 ' + desc(last) + ' ' + (last instanceof Array));
log('proto4 ' + desc(pr3('w', null)) + ' | ' + desc(pr3('__proto__', null)) + ' | ' + desc(pr3('w', 5)));

// 6. symbols that share a description, registered and well-known symbols
function sy(s, u) { return { [s]: 1, [u]: 2, n: 3 }; }
var ok = true;
for (var i = 0; i < 200; i++) {
  var s = i % 2 ? A : A2, o = sy(s, B);
  if (o[s] !== 1 || o[i % 2 ? A2 : A] !== undefined || o[B] !== 2) ok = false;
}
log('sym1 ' + ok + ' ' + desc(sy(A2, A)));
log('sym2 ' + desc(sy(R, Symbol.iterator)) + ' | ' + desc(sy(Symbol.for('reg'), Symbol.toStringTag)));
log('sym3 ' + String(sy(Symbol.toStringTag, A)) + ' ' + desc(sy(Symbol(), Symbol(''))));

// 7. strings that look like internal keys
log('at1 ' + desc(sy('@@iterator', '@@a')) + ' | ' + desc(sy('@@sym:1', '@@')));
var at = sy('@@iterator', 'x');
log('at2 ' + (at[Symbol.iterator] === undefined) + ' ' + at['@@iterator'] + ' ' + Object.keys(at).join());
for (var i = 0; i < 60; i++) last = sy(i % 2 ? '@@k' : A, 'x');
log('at3 ' + desc(last) + ' | ' + desc(sy(A, 'x')));

// 8. a string that grows in place between uses
function grow() {
  var s = 'a', seen = [];
  for (var i = 0; i < 40; i++) { var o = { [s]: i, tail: 1 }; seen.push(Object.keys(o)[0].length + ':' + o[s]); s += 'b'; }
  return seen.join(' ');
}
log('grow1 ' + grow());
function grow2() {
  var s = '', seen = [];
  for (var i = 0; i < 30; i++) { s += i % 10; var o = { [s]: i, [s + '!']: -i }; seen.push(Object.keys(o).join('/')); }
  return seen[0] + ' ' + seen[9] + ' ' + seen[29];
}
log('grow2 ' + grow2());
function ropes(a, b) { return { [a + b]: 1, [b + a]: 2, k: 3 }; }
for (var i = 0; i < 40; i++) last = ropes('left-side-of-the-key-', 'right-side-' + (i % 3));
log('rope ' + desc(last) + ' | ' + desc(ropes('x', 'x')));

// 9. few and many sets of keys at one site
function poly(k) { return { [k]: k.length, tag: 1, n: null }; }
var names = ['section', 'h2', 'p', 'ul', 'li', 'a', 'pre', 'code'], sum = 0, bad = 0;
for (var i = 0; i < 400; i++) { var k = names[i & 7], o = poly(k); if (Object.keys(o)[0] !== k || o[k] !== k.length || o.tag !== 1) bad++; sum += o[k]; }
log('poly ' + sum + ' ' + bad + ' ' + desc(poly('tag')) + ' | ' + desc(poly('n')));
bad = 0;
for (var i = 0; i < 600; i++) { var k = 'key' + i, o = poly(k); if (Object.keys(o).join() !== k + ',tag,n' || o[k] !== k.length) bad++; }
log('mega ' + bad + ' ' + desc(poly('after')) + ' | ' + desc(poly('section')));

// 10. the key's conversion throws, or the value does
function thr(k, f) { try { return desc({ [k]: 1, [f()]: 2, z: f() }); } catch (e) { return 'threw ' + e.message; } }
var calls = 0;
function fine() { calls++; return 'f' + calls % 2; }
function boom() { calls++; throw new Error('boom' + calls); }
for (var i = 0; i < 40; i++) last = thr('a', fine);
log('thr1 ' + last + ' ' + calls);
log('thr2 ' + thr('a', boom) + ' | ' + thr({ toString: function () { throw new Error('ts'); } }, fine) + ' | ' + thr(Symbol.iterator, boom) + ' ' + calls);
log('thr3 ' + thr({ [Symbol.toPrimitive]: function () { return A; } }, fine) + ' | ' + thr({ valueOf: function () { return 3; }, toString: null }, fine));
function thr4() { try { return { [{}]: 1, [Object.create(null)]: 2 }; } catch (e) { return e instanceof TypeError; } }
log('thr4 ' + thr4());

// 11. names of function values
function fns(k, s) { return { [k]: function () {}, [s]: () => 1, plain: function () {}, [k + '2']: class {}, named: function own() {}, arrow: () => 2 }; }
for (var i = 0; i < 40; i++) last = fns('kk', A);
log('fn1 ' + desc(last));
log('fn2 ' + desc(fns('', Symbol())) + ' | ' + desc(fns(5, R)));

// 12. the object afterwards: adds, deletes, redefinitions, freezing
function life(i) {
  var o = { [A]: i, [B]: null, a: 1, b: 2 };
  o.c = 3; delete o.a; o[A2] = 4; Object.defineProperty(o, 'b', { enumerable: false, value: 9 });
  return o;
}
for (var i = 0; i < 100; i++) last = life(i);
log('life1 ' + desc(last) + ' ' + JSON.stringify(last));
var fz = Object.freeze({ [A]: 1, z: 2 });
log('life2 ' + Object.isFrozen(fz) + ' ' + desc(fz));
var forin = [];
for (var k in { [names[0]]: 1, [2]: 2, b: 3, [1]: 4 }) forin.push(k);
log('life3 ' + forin.join());
log('life4 ' + JSON.stringify({ ['x']: [1, { ['y']: 2, z: [] }], w: { ['v']: null, u: undefined } }));

// 13. values kept across collections
function hold(i) { return { [A]: { i: i }, [B]: [i, i + 1], s: 'v' + i, n: i * 1.5 }; }
var kept = [], junk = null;
for (var i = 0; i < 4000; i++) { var o = hold(i); if (i % 400 === 0) kept.push(o); junk = [o, junk && junk[0]]; }
log('gc ' + kept.map(function (o) { return o[A].i + ':' + o[B][1] + ':' + o.s + ':' + o.n; }).join(' '));

// 14. nested, in a class constructor, in a generator, at sixteen and seventeen members
class Parent { constructor(doc) { this.doc = doc; this[A] = this[B] = { [A]: null, [B]: this, [A2]: this, kind: -1, doc: this.doc, parent: null }; } }
for (var i = 0; i < 200; i++) last = new Parent('d' + (i % 3));
log('class ' + desc(last[A]) + ' ' + (last[A][B] === last) + ' ' + (last[A] === last[B]) + ' ' + last[A].doc);
function* gen(k) { var o = { [k]: yield 1, [yield 2]: yield 3, z: yield 4 }; return o; }
var g = gen('gk'), steps = [];
steps.push(g.next().value, g.next('a').value, g.next('key2').value, g.next('c').value);
log('gen ' + steps.join() + ' ' + desc(g.next('d').value));
function nest(i) { return { [A]: { [B]: { [A]: i, x: 1 }, y: 2 }, z: { ['q' + (i & 1)]: i, r: 0 } }; }
for (var i = 0; i < 60; i++) last = nest(i);
log('nest ' + last[A][B][A] + ' ' + desc(last[A]) + ' ' + desc(last.z));
function wide(k) { return { [k]: 0, b: 1, c: 2, d: 3, e: 4, f: 5, g: 6, h: 7, i: 8, j: 9, k: 10, l: 11, m: 12, n: 13, o: 14, p: 15 }; }
function wider(k) { return { [k]: 0, b: 1, c: 2, d: 3, e: 4, f: 5, g: 6, h: 7, i: 8, j: 9, k: 10, l: 11, m: 12, n: 13, o: 14, p: 15, q: 16 }; }
for (var i = 0; i < 40; i++) { last = wide('a'); junk = wider('a'); }
log('wide ' + Object.keys(last).join('') + ' ' + Object.keys(junk).join('') + ' ' + Object.keys(wide('h')).join('') + ' ' + wider('q').q);

// 15. the literal at the top level of a loop, in an arrow, as a default, in eval
var top = 0;
for (var i = 0; i < 300; i++) { var o = { [A]: i, [names[i & 3]]: 1, t: i }; top += o[A] + o.t; }
log('top ' + top + ' ' + desc(o));
var arrow = (k, v = { [k]: 1, d: 2 }) => ({ [k]: v, e: 3 });
for (var i = 0; i < 40; i++) last = arrow('ak');
log('arrow ' + desc(last) + ' ' + desc(last.ak));
var ev = 0;
for (var i = 0; i < 30; i++) ev += eval('({ [A]: i, ["e" + (i & 1)]: 2, f: 3 })')[A];
log('eval ' + ev + ' ' + desc(eval('({ [B]: 1, g: 2 })')));
var two = (function (a, b) { return [{ [a]: 1, [b]: 2 }, { [b]: 1, [a]: 2 }]; })('m', 'n');
log('two ' + desc(two[0]) + ' | ' + desc(two[1]));
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn keyed_literal_answers_as_node() {
    let expected: &[&str] = &[
        r##"fixed "kind"=-1 "owner"=299 "parent"=null Symbol(a)=null Symbol(b)=null proto:O 44850"##,
        r##"order obj,ts:k1,v1,obj,ts:k2,v2,v3,k4,v4 | "k1"=v1 "k2"=v2 "s"=v3 "k4"=v4 proto:O"##,
        r##"dup1 "p"=4 "q"=2 "x"=3 proto:O"##,
        r##"dup2 "x"=4 "q"=2 proto:O"##,
        r##"dup3 "q"=4 "x"=3 proto:O"##,
        r##"dup4 "x"=3 Symbol(a)=4 proto:O"##,
        r##"dup5 "p"=4 "q"=2 "x"=3 proto:O | "x"=4 proto:O"##,
        r##"num1 "0"=b "1"=c "2"=a "z"=z proto:O"##,
        r##"num2 "0"=b "1.5"=a "z"=z "NaN"=c proto:O"##,
        r##"num3 "1"=c "01"=a "z"=z proto:O"##,
        r##"num4 "null"=a "undefined"=b "z"=z "true"=c proto:O"##,
        r##"num5 ""=a " "=b "z"=z "é😀"=c proto:O"##,
        r##"num6 "4294967294"=b "4294967295"=a "z"=z "-1"=c proto:O"##,
        r##"num7 "10"=a "length"=b "z"=z "constructor"=c proto:O"##,
        r##"num8 "39"=a "40"=b "z"=z "k39"=c proto:O"##,
        r##"proto1 "__proto__"={} "a"=1 proto:O false false"##,
        r##"proto2 "w"=1 "__proto__"=7 proto:O"##,
        r##"proto3 "w"=1 proto:other true"##,
        r##"proto4 "w"=1 proto:null | "__proto__"=1 proto:null | "w"=1 proto:O"##,
        r##"sym1 true "n"=3 Symbol(a)=1 Symbol(a)=2 proto:O"##,
        r##"sym2 "n"=3 Symbol(reg)=1 Symbol(Symbol.iterator)=2 proto:O | "n"=3 Symbol(reg)=1 Symbol(Symbol.toStringTag)=2 proto:O"##,
        r##"sym3 [object Object] "n"=3 Symbol()=1 Symbol()=2 proto:O"##,
        r##"at1 "@@iterator"=1 "@@a"=2 "n"=3 proto:O | "@@sym:1"=1 "@@"=2 "n"=3 proto:O"##,
        r##"at2 true 1 @@iterator,x,n"##,
        r##"at3 "@@k"=1 "x"=2 "n"=3 proto:O | "x"=2 "n"=3 Symbol(a)=1 proto:O"##,
        r##"grow1 1:0 2:1 3:2 4:3 5:4 6:5 7:6 8:7 9:8 10:9 11:10 12:11 13:12 14:13 15:14 16:15 17:16 18:17 19:18 20:19 21:20 22:21 23:22 24:23 25:24 26:25 27:26 28:27 29:28 30:29 31:30 32:31 33:32 34:33 35:34 36:35 37:36 38:37 39:38 40:39"##,
        r##"grow2 0/0! 0123456789/0123456789! 012345678901234567890123456789/012345678901234567890123456789!"##,
        r##"rope "left-side-of-the-key-right-side-0"=1 "right-side-0left-side-of-the-key-"=2 "k"=3 proto:O | "xx"=2 "k"=3 proto:O"##,
        r##"poly 1100 0 "tag"=1 "n"=null proto:O | "n"=null "tag"=1 proto:O"##,
        r##"mega 0 "after"=5 "tag"=1 "n"=null proto:O | "section"=7 "tag"=1 "n"=null proto:O"##,
        r##"thr1 "a"=1 "f1"=2 "z"=f0 proto:O 80"##,
        r##"thr2 threw boom81 | threw ts | threw boom82 82"##,
        r##"thr3 "f1"=2 "z"=f0 Symbol(a)=1 proto:O | "3"=1 "f1"=2 "z"=f0 proto:O"##,
        r##"thr4 true"##,
        r##"fn1 "kk"=fn:kk "plain"=fn:plain "kk2"=fn:kk2 "named"=fn:own "arrow"=fn:arrow Symbol(a)=fn:[a] proto:O"##,
        r##"fn2 "2"=fn:2 ""=fn: "plain"=fn:plain "named"=fn:own "arrow"=fn:arrow Symbol()=fn: proto:O | "5"=fn:5 "52"=fn:52 "plain"=fn:plain "named"=fn:own "arrow"=fn:arrow Symbol(reg)=fn:[reg] proto:O"##,
        r##"life1 "b"=9! "c"=3 Symbol(a)=99 Symbol(b)=null Symbol(a)=4 proto:O {"c":3}"##,
        r##"life2 true "z"=2! Symbol(a)=1! proto:O"##,
        r##"life3 1,2,section,b"##,
        r##"life4 {"x":[1,{"y":2,"z":[]}],"w":{"v":null}}"##,
        r##"gc 0:1:v0:0 400:401:v400:600 800:801:v800:1200 1200:1201:v1200:1800 1600:1601:v1600:2400 2000:2001:v2000:3000 2400:2401:v2400:3600 2800:2801:v2800:4200 3200:3201:v3200:4800 3600:3601:v3600:5400"##,
        r##"class "kind"=-1 "doc"=d1 "parent"=null Symbol(a)=null Symbol(b)={doc} Symbol(a)={doc} proto:O true true d1"##,
        r##"gen 1,2,3,4 "gk"=a "key2"=c "z"=d proto:O"##,
        r##"nest 59 "y"=2 Symbol(b)={x} proto:O "q1"=59 "r"=0 proto:O"##,
        r##"wide abcdefghijklmnop abcdefghijklmnopq hbcdefgijklmnop 16"##,
        r##"top 89700 "ul"=1 "t"=299 Symbol(a)=299 proto:O"##,
        r##"arrow "ak"={ak,d} "e"=3 proto:O "ak"=1 "d"=2 proto:O"##,
        r##"eval 435 "g"=2 Symbol(b)=1 proto:O"##,
        r##"two "m"=1 "n"=2 proto:O | "n"=1 "m"=2 proto:O"##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with the JIT compiling at once, with no native code, with
/// the literal made a member at a time, with the optimizing tier leaving its
/// code at every third guard, and with a collection at every safe point.
#[test]
fn keyed_literal_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("general", "ZIPP_NO_KEYED_FINALIZE", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("keyed_literal_answers")
            .arg("--nocapture")
            .env(key, value)
            .output()
            .expect("spawn mode child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{name} mode failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !stdout.contains("running 0 tests"),
            "the filter matched nothing in {name} mode"
        );
    }
}
