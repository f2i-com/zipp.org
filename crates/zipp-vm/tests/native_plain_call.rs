//! A compiled plain call `f(args)` whose callee is a built-in kept in a
//! variable: `const {keys} = Object`, `const $String = String`, as a library
//! keeps the built-ins it uses (linkedom's `keys(attributes)` for every
//! element it parses, `String(data)` for every text node and attribute).
//!
//! Such a call asked the native-to-native route, which declines every
//! native, and then entered the general call helper. It is now completed
//! before both (`Vm::jit_plain_native_call`), in the general helper's order:
//! the depth cap, a safe point, the site's miss count, `String` / `Boolean`
//! / `Number` answered directly, `keys` of an object or an array through
//! the enumeration itself, any other native through the dispatcher with
//! `this` undefined.
//!
//! What can go wrong is a call that the general helper would have made
//! differently. Asked here: `keys` of a few shapes in the loop linkedom
//! runs; of arrays with holes and names, hidden, symbol and index keys, a
//! dictionary, a getter (not run), a class instance, a Proxy (its traps,
//! in order), a function, primitives, null-prototype objects, typed
//! arrays, `arguments`, and of nothing (a TypeError); that each result is
//! a fresh array; the three converters over every kind of value, with no
//! argument and with two, and a conversion that throws; sixteen other
//! built-ins through a variable; built-ins that read `this`, called with
//! none, from cold and from hot code; one site calling built-ins, closures, bound functions, classes
//! and values that cannot be called, in turn and in phases; a built-in
//! that throws inside the loop that catches it, and one that calls back
//! into the program; a binding that outlives a change of the global it
//! was read from; and results kept while thousands more are made.
//!
//! The expected lines are Node 24's. With `keys` answered by the values
//! instead, four lines differ; with `this` passed as null, the
//! `no this hot` line does.
const PROGRAM: &str = r##"
// A plain call `f(args)` whose callee is a built-in kept in a variable. One line per check; compared with Node.
function log(s) { console.log(s); }
function show(v) {
  if (typeof v === 'symbol') return v.toString();
  if (Array.isArray(v)) return '[' + v.map(show).join(',') + ']';
  if (typeof v === 'string') return JSON.stringify(v);
  if (typeof v === 'number' && v === 0 && 1 / v < 0) return '-0';
  if (typeof v === 'bigint') return v + 'n';
  if (typeof v === 'function') return 'fn:' + v.name;
  if (v && typeof v === 'object') return '{' + Object.keys(v).map(function (k) { return k + ':' + show(v[k]); }).join(',') + '}';
  return String(v);
}
function attempt(f) { try { return show(f()); } catch (e) { return 'throws ' + (e && e.constructor ? e.constructor.name : typeof e); } }
var N = 600;

// 1. `keys` as libraries keep it: a binding of their own
var lib = (function () {
  const { keys, assign, create, getPrototypeOf, entries, values, freeze } = Object;
  const $String = String, $Number = Number, $Boolean = Boolean;
  const { isArray, from } = Array;
  const { fromCharCode } = String;
  const { max, min, floor } = Math;
  const { stringify } = JSON;
  const { ownKeys, apply } = Reflect;
  const pI = parseInt, pF = parseFloat, enc = encodeURIComponent, isInt = Number.isInteger, symFor = Symbol.for;
  return { keys, assign, create, getPrototypeOf, entries, values, freeze, $String, $Number, $Boolean, isArray, from, fromCharCode, max, min, floor, stringify, ownKeys, apply, pI, pF, enc, isInt, symFor };
})();
var keys = lib.keys;
var shapes = [{ class: 'exp', 'data-id': '1' }, { href: '/x' }, {}, { class: 'a', id: 'b', title: 'c' }];
function attrNames(o) { var out = ''; for (var name of keys(o)) out += name + '=' + o[name] + ';'; return out; }
var total = 0, last = '';
for (var i = 0; i < N; i++) { last = attrNames(shapes[i & 3]); total += last.length; }
log('keys loop ' + total + ' ' + last + ' ' + attrNames(shapes[0]) + ' ' + attrNames(shapes[2]).length);

// 2. what `keys` is asked about
function k(o) { return keys(o); }
var holes = [1, , 3]; holes.extra = 1;
var hidden = { a: 1 }; Object.defineProperty(hidden, 'h', { value: 2, enumerable: false }); hidden[Symbol('s')] = 3; hidden[2] = 'two'; hidden[1] = 'one'; hidden.z = 0;
var dict = { a: 1, b: 2, c: 3 }; delete dict.b; dict.d = 4;
var getters = 0, withGetter = { get g() { getters++; return 1; }, plain: 2 };
class Rec { constructor() { this.x = 1; this.y = 2; } method() {} }
var trapLog = [];
var proxy = new Proxy({ p: 1, q: 2 }, { ownKeys: function (t) { trapLog.push('ownKeys'); return ['q', 'p']; }, getOwnPropertyDescriptor: function (t, key) { trapLog.push('gopd:' + key); return Object.getOwnPropertyDescriptor(t, key); } });
function fnWithProps() {} fnWithProps.a = 1; fnWithProps.b = 2;
var cases = [holes, hidden, dict, withGetter, new Rec(), proxy, fnWithProps, 'abc', 7, true, [], Object.create(null), Object.create({ inherited: 1 }), new Uint8Array(3), new Map([[1, 2]]), /re/g, new String('hi')];
for (var r = 0; r < 40; r++) for (var c = 0; c < cases.length; c++) last = k(cases[c]);
log('keys of ' + cases.map(function (o) { return show(k(o)); }).join(' ') + ' getters ' + getters + ' traps ' + trapLog.length + ' ' + trapLog.slice(0, 3).join());
log('keys throws ' + attempt(function () { return k(null); }) + ' ' + attempt(function () { return k(undefined); }) + ' ' + attempt(function () { return k(); }));
(function () { log('keys arguments ' + show(k(arguments))); })(5, 6);
var fresh = k(shapes[0]); fresh.push('more'); fresh[0] = 'changed';
log('keys fresh ' + show(k(shapes[0])) + ' ' + show(fresh) + ' ' + (k(shapes[0]) === k(shapes[0])));
function grown(n) { var o = {}; for (var i = 0; i < n; i++) o['k' + i] = i; return keys(o).length; }
var gsum = 0; for (var i = 0; i < 200; i++) gsum += grown(i % 12);
log('keys grown ' + gsum);

// 3. `String`, `Number` and `Boolean` kept the same way, as linkedom's text and attribute nodes call them
var S = lib.$String, Num = lib.$Number, Bool = lib.$Boolean;
var VALUE = Symbol('value');
class Text0 { constructor(data) { this[VALUE] = S(data); } }
var tsum = 0; for (var i = 0; i < N; i++) tsum += new Text0(i & 1 ? 'text' + (i & 7) : i)[VALUE].length;
log('String ctor ' + tsum);
var prim = { [Symbol.toPrimitive]: function (hint) { return 'hint:' + hint; } };
var objs = ['s', 0, -0, 1.5, NaN, -Infinity, 1e21, true, null, undefined, Symbol('d'), Symbol(), [1, [2, 3]], {}, { toString: function () { return 'ts'; } }, { toString: null, valueOf: function () { return 42; } }, prim, 10n, function f() {}, new String('boxed')];
function str1(v) { return S(v); }
function num1(v) { return Num(v); }
function bool1(v) { return Bool(v); }
for (var r = 0; r < 40; r++) for (var c = 0; c < objs.length; c++) { try { str1(objs[c]); num1(objs[c]); bool1(objs[c]); } catch (e) {} }
log('String of ' + objs.map(function (v) { return attempt(function () { return str1(v); }); }).join(' '));
log('Number of ' + objs.map(function (v) { return attempt(function () { return num1(v); }); }).join(' '));
log('Boolean of ' + objs.map(function (v) { return attempt(function () { return bool1(v); }); }).join(' '));
function noArgs() { return show(S()) + ' ' + show(Num()) + ' ' + show(Bool()) + ' ' + show(S('a', 'b')) + ' ' + show(Num('12', 3)); }
for (var i = 0; i < 300; i++) last = noArgs();
log('no args ' + last);
var bad = { toString: function () { throw new RangeError('no'); } };
log('String throws ' + attempt(function () { return str1(bad); }) + ' ' + attempt(function () { return str1({ toString: function () { return {}; }, valueOf: function () { return {}; } }); }));

// 4. other built-ins called through a variable
var isArray = lib.isArray, from = lib.from, fromCharCode = lib.fromCharCode, max = lib.max, min = lib.min, floor = lib.floor, stringify = lib.stringify;
var assign = lib.assign, create = lib.create, getPrototypeOf = lib.getPrototypeOf, entries = lib.entries, values = lib.values, ownKeys = lib.ownKeys, apply = lib.apply;
var pI = lib.pI, pF = lib.pF, enc = lib.enc, isInt = lib.isInt, symFor = lib.symFor;
function mix(i) {
  var o = assign({ i: i }, shapes[i & 3], i & 1 ? null : { extra: true });
  var a = from({ length: 3 }, function (_, j) { return i + j; });
  return stringify([isArray(a), isArray(o), max(i, 3, -1), min(), floor(i / 3), fromCharCode(97 + (i % 26), 65), keys(o).length, values(o).length, entries(o).length,
    getPrototypeOf(create(o)) === o, ownKeys(o).length, pI('0x1f') + pI('12px', 10), pF('1.5e1z'), enc('a b&' + i), isInt(i / 2), symFor('k') === symFor('k'), apply(max, null, a)]);
}
var msum = 0; for (var i = 0; i < N; i++) { last = mix(i); msum += last.length; }
log('mix ' + msum + ' ' + last + ' ' + mix(4));

// 5. built-ins that read `this`, called with none
var has = Object.prototype.hasOwnProperty, toStr = Object.prototype.toString, push = Array.prototype.push, slice = String.prototype.slice, mapGet = Map.prototype.get, call = Function.prototype.call, bind = Function.prototype.bind;
function noThis(i) {
  return [attempt(function () { return has('x'); }), attempt(function () { return toStr(); }), attempt(function () { return push(i); }), attempt(function () { return slice(1); }),
    attempt(function () { return mapGet(1); }), attempt(function () { return call(); }), attempt(function () { return bind(); })].join(' ');
}
for (var i = 0; i < 200; i++) last = noThis(i);
log('no this ' + last);
function tag() { return toStr(); }
function tags(n) { var s = 0, t = ''; for (var i = 0; i < n; i++) { t = tag(); s += t.length; } return s + ' ' + t; }
function refuse(f, v) { try { f(v); return 1000; } catch (e) { return e instanceof TypeError ? 1 : 100; } }
function refuseHas(v) { try { has(v); return 1000; } catch (e) { return e instanceof TypeError ? 1 : 100; } }
function refusePush(v) { try { push(v); return 1000; } catch (e) { return e instanceof TypeError ? 1 : 100; } }
function refusals(n) { var c = 0; for (var i = 0; i < n; i++) c += refuseHas('x') + refusePush(i) + refuse(slice, 1) + refuse(mapGet, i); return c; }
log('no this hot ' + tags(3000) + ' ' + refusals(1500));

// 6. one site, many callees: built-ins, closures, bound functions, classes, values that cannot be called
function site(f, v) { return f(v); }
function double(v) { return v + v; }
var boundKeys = keys.bind(null), boundAdd = function (a, b) { return a + b; }.bind(null, 'pre');
class Klass { constructor() { this.made = 1; } }
var callees = [keys, double, S, boundKeys, isArray, boundAdd, function (v) { return typeof v; }, Num, floor];
var ssum = ''; for (var i = 0; i < N * 2; i++) { var r1 = site(callees[i % callees.length], i & 1 ? 'ab' : [i]); if (i >= N * 2 - 9) ssum += show(r1) + ' '; }
log('site ' + ssum);
log('site throws ' + attempt(function () { return site(Klass, 1); }) + ' ' + attempt(function () { return site(null, 1); }) + ' ' + attempt(function () { return site({}, 1); }) + ' ' + attempt(function () { return site(Symbol, 'd'); }) + ' ' + attempt(function () { return site(Map, 1); }) + ' ' + attempt(function () { return site(Date, 0).length > 10; }));
function phases(f) { var n = 0; for (var i = 0; i < 500; i++) n += f('ab' + (i & 3)).length; return n; }
log('phases ' + phases(keys) + ' ' + phases(double) + ' ' + phases(keys) + ' ' + phases(S) + ' ' + phases(function (v) { return [v]; }) + ' ' + phases(S));

// 7. a built-in that throws, caught in the loop that calls it, and one that calls back
function guarded(i) { try { return keys(i % 50 === 49 ? null : shapes[i & 3]).length; } catch (e) { return -100; } }
var gs = 0; for (var i = 0; i < N; i++) gs += guarded(i);
log('guarded ' + gs);
var depth = 0;
function back(i) { return from([i, i + 1], function (v) { depth++; if (v === 777) throw new Error('stop'); return keys({ a: v, b: v }).length + S(v).length; }); }
var bs = 0; for (var i = 0; i < N; i++) bs += back(i)[1];
log('back ' + bs + ' ' + depth + ' ' + attempt(function () { return back(776); }) + ' ' + attempt(function () { return back(1); }));

// 8. the binding outlives a change of the global it was read from
var realKeys = Object.keys, realString = String;
Object.keys = function () { return ['replaced']; };
String = function () { return 'replaced'; };
function after(o) { return show(keys(o)) + ' ' + show(Object.keys(o)) + ' ' + show(S(5)) + ' ' + show(String(5)); }
for (var i = 0; i < 300; i++) last = after(shapes[1]);
log('after ' + last);
Object.keys = realKeys; String = realString;
for (var i = 0; i < 300; i++) last = after(shapes[1]);
log('restored ' + last);

// 9. results kept while many more are made
var kept = [];
for (var i = 0; i < 4000; i++) { var ks = keys(shapes[i & 3]); var st = S(i * 1.5); if (i % 500 === 0) kept.push(ks, st); }
log('kept ' + show(kept));
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn native_plain_call_answers_as_node() {
    let expected: &[&str] = &[
        r##"keys loop 7350 class=a;id=b;title=c; class=exp;data-id=1; 0"##,
        r##"keys of ["0","2","extra"] ["1","2","a","z"] ["a","c","d"] ["g","plain"] ["x","y"] ["q","p"] ["a","b"] ["0","1","2"] [] [] [] [] [] ["0","1","2"] [] [] ["0","1"] getters 0 traps 123 ownKeys,gopd:q,gopd:p"##,
        r##"keys throws throws TypeError throws TypeError throws TypeError"##,
        r##"keys arguments ["0","1"]"##,
        r##"keys fresh ["class","data-id"] ["changed","data-id","more"] false"##,
        r##"keys grown 1084"##,
        r##"String ctor 2345"##,
        r##"String of "s" "0" "0" "1.5" "NaN" "-Infinity" "1e+21" "true" "null" "undefined" "Symbol(d)" "Symbol()" "1,2,3" "[object Object]" "ts" "42" "hint:string" "10" "function f() {}" "boxed""##,
        r##"Number of NaN 0 -0 1.5 NaN -Infinity 1e+21 1 0 NaN throws TypeError throws TypeError NaN NaN NaN 42 NaN 10 NaN NaN"##,
        r##"Boolean of true false false true false true true true false false true true true true true true true true true true"##,
        r##"no args "" 0 false "a" 12"##,
        r##"String throws throws RangeError throws TypeError"##,
        r##"mix 45844 [true,false,599,null,199,"bA",4,4,4,true,4,43,15,"a%20b%26599",false,true,601] [true,false,4,null,1,"eA",4,4,4,true,4,43,15,"a%20b%264",true,true,6]"##,
        r##"no this throws TypeError "[object Undefined]" throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError"##,
        r##"no this hot 54000 [object Undefined] 6000"##,
        r##"site ["0","1"] true "preab" "object" NaN 1196 ["0","1"] "11981198" "ab" "##,
        r##"site throws throws TypeError throws TypeError throws TypeError Symbol(d) throws TypeError true"##,
        r##"phases 1500 3000 1500 1500 500 1500"##,
        r##"guarded -324"##,
        r##"back 2892 1200 throws Error [3,3]"##,
        r##"after ["href"] ["replaced"] "5" "replaced""##,
        r##"restored ["href"] ["href"] "5" "5""##,
        r##"kept [["class","data-id"],"0",["class","data-id"],"750",["class","data-id"],"1500",["class","data-id"],"2250",["class","data-id"],"3000",["class","data-id"],"3750",["class","data-id"],"4500",["class","data-id"],"5250"]"##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with the JIT compiling at once, with no native code, with
/// Tier O leaving its code at every third guard, with a collection at every
/// safe point and with the general call helper.
#[test]
fn native_plain_call_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("general", "ZIPP_NO_NATIVE_PLAIN_LANE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("native_plain_call_answers")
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
