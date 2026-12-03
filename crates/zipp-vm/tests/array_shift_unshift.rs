//! `stack.unshift(name)` and `stack.shift()` in compiled code, and what is
//! read from the array straight afterwards: a parser keeps its open
//! elements newest first.
//!
//! `Vm::array_mutate_fast` does the two moves itself for a plain dense
//! Array, where it called `array_method` and that asked a dozen questions of
//! the method's name again; a call whose callee was loaded before its
//! argument reaches the same code; and the array's mirror entry, which
//! compiled element, length and method reads go through and which any
//! change of the store drops, is settled again before returning.
//!
//! What can go wrong is an array taken that the general path would have
//! treated differently, or an entry settled for an array that must not have
//! one. Asked here, with Node 24's answers: a parser's stack; what each
//! call answers and the array after it (one argument, three, a computed
//! one, an empty array); the first and last element, the length, a search,
//! a loop, `for-of`, `map`, `slice`, `concat` and writes by index straight
//! after a change; at the same sites, arrays with a hole first or later,
//! frozen, sealed, non-extensible, with a fixed length, with named
//! properties, with a getter or a read-only element, sparse, seventy
//! thousand long, subclasses with and without the method, an own property
//! of the name, a replaced prototype, an array-like object, a typed array,
//! a string, null and a number; an `arguments` object; an index on
//! `Array.prototype`; the prototype's methods replaced, restored, deleted
//! and turned into a getter; one array changing between calls (frozen,
//! given an own method, shortened, given another prototype, emptied);
//! values of every kind moved through; young objects unshifted into an old
//! array while collections run; arrays drained in a loop; and a call that
//! throws between the two.
//!
//! With an entry settled for every array before the declines, the `shift of
//! each` and `captured on each` lines differ; with several arguments
//! unshifted in reverse, the `answers` line.
const PROGRAM: &str = r##"
// `a.shift()` and `a.unshift(x)` in compiled code, and what is read from the array straight after. One line per check; compared with Node.
function log(s) { console.log(s); }
function show(v) {
  if (typeof v === 'symbol') return v.toString();
  if (Array.isArray(v)) { var o = []; for (var i = 0; i < v.length; i++) o.push(i in v ? show(v[i]) : '<hole>'); return '[' + o.join(',') + ']'; }
  if (typeof v === 'string') return JSON.stringify(v);
  if (typeof v === 'number' && v === 0 && 1 / v < 0) return '-0';
  if (typeof v === 'function') return 'fn:' + v.name;
  if (v && typeof v === 'object') return '{' + Object.keys(v).map(function (k) { return k + ':' + show(v[k]); }).join(',') + '}';
  return String(v);
}
function attempt(f) { try { return show(f()); } catch (e) { return 'throws ' + (e && e.constructor ? e.constructor.name : typeof e); } }
var N = 600, H = 300;
var last = '';
function give(v) { return v; }

// 1. a parser's stack of open elements: the newest first
var names = ['html', 'body', 'section', 'ul', 'li', 'a', 'em', 'p'];
var parser = {
  stack: [], opened: 0, closed: 0, deepest: 0, trail: 0,
  open: function (name) { this.stack.unshift(name); this.opened++; if (this.stack.length > this.deepest) this.deepest = this.stack.length; this.trail += this.stack[0].length + this.stack.length; },
  close: function (name) {
    var pos = this.stack.indexOf(name);
    if (pos !== -1) for (var i = 0; i <= pos; i++) { var el = this.stack.shift(); this.closed++; this.trail += el.length * (this.stack.length + 1) + (this.stack.length ? this.stack[0].length : 0); }
  },
};
for (var i = 0; i < N * 4; i++) { parser.open(names[i % 8]); if (i % 3 === 2) parser.close(names[(i * 5) % 8]); if (i % 16 === 15) parser.close('html'); }
log('parser ' + [parser.opened, parser.closed, parser.deepest, parser.trail, parser.stack.length].join(' '));

// 2. what each call answers with, and the array after it, at one site each
function shift1(a) { return a.shift(); }
function unshift1(a, x) { return a.unshift(x); }
function unshiftCaptured(a, x) { return a.unshift(give(x)); }
function unshift3(a, x, y, z) { return a.unshift(x, y, z); }
function after(a) { return a.length + ':' + show(a[0]) + ':' + show(a[a.length - 1]) + ':' + a.join(''); }
var queue = [];
var steps = [];
for (var r = 0; r < H; r++) {
  queue = ['a', 'b', 'c'];
  steps = [shift1(queue), after(queue), unshift1(queue, 'x'), after(queue), unshift3(queue, 1, 2, 3), after(queue), unshiftCaptured(queue, null), after(queue),
    shift1(queue), shift1(queue), after(queue), shift1([]), shift1([undefined]), unshift1([], 'only'), unshift3([], 'x', 'y', 'z'), shift1(['one']), after(queue)];
}
log('answers ' + show(steps));
var empty = [];
for (var r = 0; r < H; r++) { last = show([shift1(empty), empty.length, unshift1(empty, r), empty.length, empty[0], shift1(empty), empty.length, empty[0]]); }
log('emptied ' + last);

// 3. reads straight after a change: the element, the length, a method, a loop over it
var ring = [1, 2, 3, 4, 5, 6, 7, 8];
function rotate(a) { var v = a.shift(); a.push(v); return a[0] * 100 + a[a.length - 1] * 10 + a.length; }
function rotateBack(a) { var v = a.pop(); a.unshift(v); return a[0] * 100 + a[1] * 10 + a.indexOf(v); }
function sumOf(a) { var s = 0; for (var i = 0; i < a.length; i++) s += a[i] * (i + 1); return s; }
var acc = 0;
for (var i = 0; i < N * 3; i++) { acc += rotate(ring) + sumOf(ring); if (i % 5 === 0) acc += rotateBack(ring); if (i % 11 === 0) { ring.unshift(i); acc += ring[0] + ring.length; ring.shift(); } }
log('ring ' + acc + ' ' + ring.join());
var written = ['w0', 'w1', 'w2'];
function writeAfter(a, i) { a.unshift('n' + i); a[0] = a[0] + '!'; a[a.length - 1] = 'end' + i; var first = a.shift(); a[1] = first; return a.join(); }
for (var i = 0; i < H; i++) last = writeAfter(written, i);
log('written ' + last);
var growing = [];
function grow(i) { growing.unshift(i); if (growing.length > 40) { growing.length = 10; } return growing[0] + growing[growing.length - 1] + growing.length; }
var gsum = 0; for (var i = 0; i < 2000; i++) gsum += grow(i);
log('growing ' + gsum + ' ' + growing.join());
var each = ['x', 'y', 'z'];
function walk(a) { a.unshift('w'); var s = ''; for (var v of a) s += v; a.shift(); s += a.map(function (v) { return v.toUpperCase(); }).join('') + a.slice(1).join('') + a.concat(['!']).length + a.includes('z') + a.lastIndexOf('y'); return s; }
for (var i = 0; i < H; i++) last = walk(each);
log('walk ' + last);

// 4. arrays the dense move must not be used for, at the same sites
var holeFirst = [, 'b', 'c'], holeLater = ['a', , 'c'], frozen = Object.freeze(['f', 'g']), sealed = Object.seal(['s', 't']), fixed = Object.preventExtensions(['p', 'q']);
var lenFixed = ['l', 'm']; Object.defineProperty(lenFixed, 'length', { writable: false });
var named = ['n', 'o']; named.note = 'kept';
var getter = ['g1', 'g2']; Object.defineProperty(getter, 0, { get: function () { return 'got'; }, configurable: true });
var readonly = ['r1', 'r2']; Object.defineProperty(readonly, 1, { value: 'fixed', writable: false, configurable: true });
var sparse = []; sparse[5] = 'far'; sparse[1] = 'near';
var huge = ['h']; huge.length = 70000; huge[69990] = 'tail';
class Stack extends Array { shift() { return 'own:' + super.shift(); } }
class Plain extends Array {}
var sub = Stack.from(['s1', 's2']), plainSub = Plain.from(['p1', 'p2']);
var ownMethod = ['o1', 'o2']; ownMethod.shift = function () { return 'instance'; }; ownMethod.unshift = function (x) { return 'instance ' + x; };
var reproto = ['r1', 'r2']; Object.setPrototypeOf(reproto, { shift: function () { return 'proto'; }, unshift: function () { return 'proto too'; } });
var args = (function () { return arguments; })('a1', 'a2');
var like = { 0: 'k0', 1: 'k1', length: 2, shift: Array.prototype.shift, unshift: Array.prototype.unshift };
var typed = new Uint8Array([1, 2, 3]);
function describe(a) { return Array.isArray(a) ? (a.length > 100 ? 'long ' + a.length + ' ' + show(a[0]) + show(a[1]) + show(a[69989]) + show(a[69990]) + show(a[69991]) : show(a)) + (a.note ? ' note' : '') : typeof a === 'object' && a && typeof a.length === 'number' ? '{' + Array.prototype.join.call(a) + '}' : show(a); }
function make() { return [['d1', 'd2', 'd3'], holeFirst, holeLater, frozen, sealed, fixed, lenFixed, named, getter, readonly, sparse, huge, sub, plainSub, ownMethod, reproto, like, typed, 'text', null, 5]; }
var targets = make();
for (var r = 0; r < 30; r++) { var warmed = [['d1', 'd2', 'd3'], ['e'], [], ['q', 'r']]; for (var i = 0; i < warmed.length; i++) { shift1(warmed[i]); unshift1(warmed[i], 'u'); unshiftCaptured(warmed[i], 'c'); } }
log('shift of each ' + targets.map(function (t) { return attempt(function () { return shift1(t); }) + '=' + attempt(function () { return describe(t); }); }).join(' '));
log('unshift on each ' + targets.map(function (t) { return attempt(function () { return unshift1(t, 'U'); }) + '=' + attempt(function () { return describe(t); }); }).join(' '));
log('captured on each ' + targets.map(function (t) { return attempt(function () { return unshiftCaptured(t, 'C'); }) + '=' + attempt(function () { return describe(t); }); }).join(' '));
log('arguments ' + attempt(function () { return Array.prototype.shift.call(args) + Array.prototype.unshift.call(args, 'z') + Array.prototype.join.call(args); }));
Array.prototype[1] = 'inherited';
var gap = ['g0', , 'g2'], dense = ['x0', 'x1'];
var withIndex = [shift1(gap), show(gap), unshift1(gap, 'new'), show(gap), shift1(dense), unshift1(dense, 'y'), show(dense), shift1([]), show([].concat(dense))];
delete Array.prototype[1];
log('prototype index ' + show(withIndex) + ' ' + show([shift1(dense), unshift1(dense, 'z'), dense]));

// 5. Array.prototype's methods change under compiled code
var q5 = ['a', 'b', 'c'];
function cycle() { var v = q5.shift(); var n = q5.unshift(v); return v + n + q5.join(''); }
function warm() { for (var i = 0; i < H; i++) last = cycle(); return last; }
var out5 = [warm()];
var realShift = Array.prototype.shift, realUnshift = Array.prototype.unshift;
Array.prototype.shift = function () { return 'patched'; }; out5.push(warm().slice(0, 26) + q5.length); q5 = ['a', 'b', 'c'];
Array.prototype.shift = realShift; out5.push(warm());
Array.prototype.unshift = function (x) { return realUnshift.call(this, x, x); }; out5.push(attempt(function () { for (var i = 0; i < 3; i++) last = cycle(); return last; })); q5 = ['a', 'b', 'c'];
Array.prototype.unshift = realUnshift; out5.push(warm());
delete Array.prototype.shift; out5.push(attempt(warm)); Array.prototype.shift = realShift; out5.push(warm());
Object.defineProperty(Array.prototype, 'shift', { get: function () { return function () { return 'getter'; }; }, configurable: true }); out5.push(warm()); q5 = ['a', 'b', 'c'];
Object.defineProperty(Array.prototype, 'shift', { value: realShift, writable: true, configurable: true, enumerable: false }); out5.push(warm());
log('prototype ' + out5.join(' | '));
var s5 = ['k', 'l', 'm'];
function cycle5() { return show(s5.shift()) + show(s5.unshift('n')) + s5.length; }
var inst = [];
for (var i = 0; i < H; i++) cycle5(); inst.push(cycle5());
Object.freeze(s5); inst.push(attempt(cycle5));
s5 = ['k', 'l', 'm']; s5.shift = function () { return 'own'; }; for (var i = 0; i < 9; i++) cycle5(); inst.push(cycle5() + s5.length);
delete s5.shift; s5.length = 2; for (var i = 0; i < H; i++) cycle5(); inst.push(cycle5());
Object.setPrototypeOf(s5, Stack.prototype); inst.push(attempt(cycle5)); Object.setPrototypeOf(s5, Array.prototype); inst.push(cycle5());
s5.length = 0; inst.push(cycle5() + show(s5)); s5 = like; inst.push(attempt(cycle5)); s5 = ['z']; inst.push(cycle5());
log('instance ' + inst.join(' | '));

// 6. values of every kind moved through, kept while many more are made
var mixed = [];
var kinds6 = [0, -0, 1.5, NaN, 'str', '', null, undefined, true, { o: 1 }, [1, 2], function f() {}, Symbol('s'), 10n];
for (var i = 0; i < 3000; i++) { mixed.unshift(kinds6[i % kinds6.length]); if (i % 3 === 0) mixed.unshift({ id: i }, 'made' + i); if (mixed.length > 30) { mixed.shift(); mixed.pop(); mixed.shift(); } }
log('mixed ' + mixed.length + ' ' + show(mixed.slice(0, 9)) + ' ' + show(mixed.slice(-4)));
var old = []; for (var i = 0; i < 50; i++) old.push('old' + i);
var keptOut = [];
for (var i = 0; i < 4000; i++) { old.unshift({ young: i, text: 'y' + i }); var gone = old.pop(); if (i % 500 === 0) keptOut.push(old[0].text + old[1 % old.length].young + (typeof gone === 'string' ? gone : gone.text)); if (i % 7 === 0) { var s = old.shift(); old.unshift(s); } }
log('kept ' + keptOut.join() + ' ' + old.length + ' ' + old[0].text + ' ' + old[49].text);
function drain(a) { var s = ''; while (a.length) s += a.shift(); return s; }
var drained = ''; for (var i = 0; i < H; i++) drained = drain(['a', 'b', i, 'c']) + drain([]) + drain([[1, 2], 'x']);
log('drained ' + drained);
function thrower(a) { try { return a.unshift(a.shift().missing.deeper); } catch (e) { return e.constructor.name + a.length; } }
for (var i = 0; i < H; i++) last = thrower([{}, 'kept']) + thrower([{ missing: { deeper: 'd' } }, 'k']);
log('thrown ' + last);
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn array_shift_unshift_answers_as_node() {
    let expected: &[&str] = &[
        r##"parser 2400 2400 12 63500 0"##,
        r##"answers ["a","2:\"b\":\"c\":bc",3,"3:\"x\":\"c\":xbc",6,"6:1:\"c\":123xbc",7,"7:null:\"c\":123xbc",null,1,"5:2:\"c\":23xbc",undefined,undefined,1,3,"one","5:2:\"c\":23xbc"]"##,
        r##"emptied [undefined,0,1,1,299,299,0,undefined]"##,
        r##"ring 1443782 1,2,3,4,5,6,7,8"##,
        r##"written w0,n299!,end299"##,
        r##"growing 4000000 1999,1998,1997,1996,1995,1994,1993,1992,1991,1990,1989,1988,1987,1986,1985,1984"##,
        r##"walk wxyzXYZyz4true1"##,
        r##"shift of each "d1"="[\"d2\",\"d3\"]" undefined="[\"b\",\"c\"]" "a"="[<hole>,\"c\"]" throws TypeError="[\"f\",\"g\"]" throws TypeError="[\"t\",\"t\"]" "p"="[\"q\"]" throws TypeError="[\"m\",<hole>]" "n"="[\"o\"] note" throws TypeError="[\"got\",\"g2\"]" "r1"="[\"fixed\"]" undefined="[\"near\",<hole>,<hole>,<hole>,\"far\"]" "h"="long 69999 undefinedundefined\"tail\"undefinedundefined" "own:s1"="[\"s2\"]" "p1"="[\"p2\"]" "instance"="[\"o1\",\"o2\"]" "proto"="[\"r1\",\"r2\"]" "k0"="{k1}" throws TypeError="{1,2,3}" throws TypeError="\"text\"" throws TypeError="null" throws TypeError="5""##,
        r##"unshift on each 3="[\"U\",\"d2\",\"d3\"]" 3="[\"U\",\"b\",\"c\"]" 3="[\"U\",<hole>,\"c\"]" throws TypeError="[\"f\",\"g\"]" throws TypeError="[\"t\",\"t\"]" throws TypeError="[\"q\"]" throws TypeError="[\"U\",\"m\"]" 2="[\"U\",\"o\"] note" throws TypeError="[\"got\",\"got\",\"g2\"]" 2="[\"U\",\"fixed\"]" 6="[\"U\",\"near\",<hole>,<hole>,<hole>,\"far\"]" 70000="long 70000 \"U\"undefinedundefined\"tail\"undefined" 2="[\"U\",\"s2\"]" 2="[\"U\",\"p2\"]" "instance U"="[\"o1\",\"o2\"]" "proto too"="[\"r1\",\"r2\"]" 2="{U,k1}" throws TypeError="{1,2,3}" throws TypeError="\"text\"" throws TypeError="null" throws TypeError="5""##,
        r##"captured on each 4="[\"C\",\"U\",\"d2\",\"d3\"]" 4="[\"C\",\"U\",\"b\",\"c\"]" 4="[\"C\",\"U\",<hole>,\"c\"]" throws TypeError="[\"f\",\"g\"]" throws TypeError="[\"t\",\"t\"]" throws TypeError="[\"q\"]" throws TypeError="[\"U\",\"m\"]" 3="[\"C\",\"U\",\"o\"] note" throws TypeError="[\"got\",\"got\",\"got\",\"g2\"]" 3="[\"C\",\"U\",\"fixed\"]" 7="[\"C\",\"U\",\"near\",<hole>,<hole>,<hole>,\"far\"]" 70001="long 70001 \"C\"\"U\"undefinedundefined\"tail\"" 3="[\"C\",\"U\",\"s2\"]" 3="[\"C\",\"U\",\"p2\"]" "instance C"="[\"o1\",\"o2\"]" "proto too"="[\"r1\",\"r2\"]" 3="{C,U,k1}" throws TypeError="{1,2,3}" throws TypeError="\"text\"" throws TypeError="null" throws TypeError="5""##,
        r##"arguments "a12z,a2""##,
        r##"prototype index ["g0","[\"inherited\",\"g2\"]",3,"[\"new\",\"inherited\",\"g2\"]","x0",2,"[\"y\",\"x1\"]",undefined,"[\"y\",\"x1\"]"] ["y",2,["z","x1"]]"##,
        r##"prototype a3abc | patched303patchedpatchedpa303 | a3abc | "a6aaaabc" | a3abc | throws TypeError | a3abc | getter303gettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergettergetterabc | a3abc"##,
        r##"instance "n"33 | throws TypeError | "own"131313 | "n"22 | "\"own:n\"22" | "n"22 | undefined11["n"] | "\"C\"33" | "z"11"##,
        r##"mixed 29 [NaN,0,10,Symbol(s),{o:1},true,"","str",NaN] [0,fn:f,[1,2],{o:1}]"##,
        r##"kept y0undefinedold49,y500499y450,y1000999y950,y15001499y1450,y20001999y1950,y25002499y2450,y30002999y2950,y35003499y3450 50 y3999 y3950"##,
        r##"drained ab299c1,2x"##,
        r##"thrown TypeError12"##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with the JIT compiling at once, with no native code, with
/// Tier O leaving its code at every third guard, with a collection at every
/// safe point, and with each switch below.
#[test]
fn array_shift_unshift_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("through the dispatch", "ZIPP_NO_ARR_MUTATE_DIRECT", "1"),
        ("no lane", "ZIPP_NO_ARR_MUTATE_LANE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("array_shift_unshift_answers")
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
