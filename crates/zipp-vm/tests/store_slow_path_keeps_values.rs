//! `o.name = v` in Tier O code that leaves its fast path, and every value
//! the function still holds afterwards.
//!
//! A store compiled against the shapes its site has seen writes the slot
//! with no call. Any other receiver goes out of line: a memo stub first,
//! and when that declines (the name is a setter's, the object is frozen,
//! the key is new on a class instance, the receiver is not an object), the
//! general store, which may run a setter. The store op is not one of the
//! ops the register allocator counts as calls, so a value that lives across
//! it may sit in one of the two registers (and two float registers) a
//! native call is free to change; the out-of-line code saved and restored
//! them round the stub but not round the general store. From 0.0.44 to
//! 0.0.47
//!
//! ```js
//! function store(o, x) { o.p = x; return o; }
//! store({ p: 1 }, 7);                // the site learns a shape
//! store(Object.freeze({}), 7);       // returned a stray number
//! ```
//!
//! returned whatever the general store left in the register: a number, or
//! bits that crashed the process when read as an object. A setter on the
//! receiver's class did the same, which is every builder that ends in
//! `return this`.
//!
//! Asked here, with Node 24's answers: the receiver returned after a store
//! that alternates an own property with a class setter; an object, a
//! string, integers, doubles and a boolean held across a store on sixteen
//! kinds of receiver (a setter, frozen, sealed, non-extensible, a getter
//! alone, an inherited setter, an array, a function, a Map, a null
//! prototype, three primitives, a Proxy, a RegExp), sloppy and strict;
//! values carried round a loop whose store goes one way for most receivers;
//! a site of several shapes; a setter that stores through the same function
//! again, allocates, or throws; a store in a function compiled into its
//! caller; and results kept while more are made. Before the fix four of
//! the nine lines differ and the program ends in a TypeError.
const PROGRAM: &str = r##"
// `o.name = v` in compiled code that leaves its fast path (a setter, a frozen object, a new key), and every value the function still holds afterwards. One line per check; compared with Node.
function log(s) { console.log(s); }
function show(v) {
  if (typeof v === 'symbol') return v.toString();
  if (Array.isArray(v)) return '[' + v.map(show).join(',') + ']';
  if (typeof v === 'string') return JSON.stringify(v);
  if (typeof v === 'number' && v === 0 && 1 / v < 0) return '-0';
  if (typeof v === 'function') return 'fn:' + v.name;
  if (v && typeof v === 'object') return '{' + Object.keys(v).map(function (k) { return k + ':' + show(v[k]); }).join(',') + '}';
  return String(v);
}
function attempt(f) { try { return show(f()); } catch (e) { return 'throws ' + (e && e.constructor ? e.constructor.name : typeof e); } }
var N = 3000, last = '';

// 1. the receiver is returned after the store: a builder's `return this`
var ran = 0;
class Tracked { set p(x) { ran++; this.q = x * 2; } }
function store(o, x) { o.p = x; return o; }
var wrong = 0, firstWrong = -1, sum = 0;
for (var i = 0; i < N; i++) {
  var own = { p: 1 }, inst = new Tracked();
  var a = store(own, i), b = store(inst, i);
  if (a !== own || b !== inst) { wrong++; if (firstWrong < 0) firstWrong = i; }
  sum += own.p + inst.q;
}
log('receiver returned ' + wrong + ' wrong, first ' + firstWrong + ', setter ran ' + ran + ', sum ' + sum);

// 2. what else the function holds across the store: an object, a string, integers, doubles, a boolean
function held(o, x, a, b, c, d) {
  var s = a + '/' + b, t = c * 1.5, u = d + 0.25, n = (c | 0) + 7, k = o, flag = c > d, w = t - u;
  o.p = x;
  return (k === o) + ' ' + s + ' ' + t + ' ' + u + ' ' + n + ' ' + flag + ' ' + w + ' ' + a + ' ' + b + ' ' + c + ' ' + d + ' ' + x;
}
function Shaped() { this.p = 0; }
var frozen = Object.freeze({ z: 1 }), sealed = Object.seal({ z: 1 }), closed = Object.preventExtensions({ z: 1 });
var getterOnly = { get p() { return 'g'; } }, inherits = Object.create({ set p(x) { this.got = x; } });
var targets = [function () { return new Shaped(); }, function () { return new Tracked(); }, function () { return frozen; }, function () { return sealed; }, function () { return closed; },
  function () { return getterOnly; }, function () { return inherits; }, function () { return []; }, function () { return function () {}; }, function () { return new Map(); },
  function () { return Object.create(null); }, function () { return 5; }, function () { return 'text'; }, function () { return true; }, function () { return new Proxy({}, {}); }, function () { return /re/; }];
var seen = [];
for (var r = 0; r < 220; r++) for (var j = 0; j < targets.length; j++) { last = held(targets[j](), r, 'left' + (r & 3), 'right', r + 0.5, 3.25 + j); if (r === 219) seen.push(last); }
log('held ' + seen.join(' | '));

// 3. the same in strict code, where some of those stores throw
function heldStrict(o, x, a, b, c, d) {
  'use strict';
  var s = a + '/' + b, t = c * 1.5, u = d + 0.25, k = o, out = '';
  try { o.p = x; out = 'stored'; } catch (e) { out = e.constructor.name; }
  return out + ' ' + (k === o) + ' ' + s + ' ' + t + ' ' + u + ' ' + x;
}
seen = [];
for (var r = 0; r < 220; r++) for (var j = 0; j < targets.length; j++) { last = heldStrict(targets[j](), r, 'l', 'r', r + 0.5, 3.25 + j); if (r === 219) seen.push(last); }
log('held strict ' + seen.join(' | '));

// 4. values carried round a loop, with a store in its body that goes one way for most receivers
function loop(list, rounds) {
  var acc = 0.5, count = 0, text = '', prev = null, same = 0;
  for (var r = 0; r < rounds; r++) {
    for (var i = 0; i < list.length; i++) {
      var o = list[i], step = i * 0.125 + r;
      o.p = step;
      acc = acc * 1.0000001 + step; count += i & 3; if (i === 2 && r < 3) text += typeof o.p;
      if (prev === o) same++; prev = o;
    }
  }
  return acc.toFixed(3) + ' ' + count + ' ' + text + ' ' + same;
}
var mostly = []; for (var i = 0; i < 12; i++) mostly.push(i === 7 ? new Tracked() : i === 10 ? frozen : new Shaped());
log('loop ' + loop(mostly, 600) + ' ' + mostly[7].q + ' ' + mostly[0].p);

// 5. several shapes with the property, then receivers without it, at one site
function A1() { this.p = 0; } function A2() { this.a = 1; this.p = 0; } function A3() { this.a = 1; this.b = 2; this.p = 0; } function A4() { this.z = 9; }
function poly(o, x, y) { var m = x + y, d = x / 4; o.p = m; return (typeof o) + m + ':' + d + ':' + (o.p === m); }
var makers = [function () { return new A1(); }, function () { return new A2(); }, function () { return new A3(); }, function () { return new A4(); }, function () { return new Tracked(); }, function () { return frozen; }];
seen = [];
for (var r = 0; r < 500; r++) { var line = makers.map(function (m, j) { return poly(m(), r, j); }).join(' '); if (r === 499) seen.push(line); }
log('several shapes ' + seen.join());

// 6. a setter that itself stores through the same function, that allocates a lot, and that throws
var depth = 0;
class Nested { constructor(next) { this.next = next; this.own = 0; } set p(x) { this.own = x; if (this.next) store(this.next, x + 1); var junk = []; for (var i = 0; i < 40; i++) junk.push({ i: i, s: 'x' + i }); this.len = junk.length; } }
function chain(x, tag, f) { var head = new Nested(new Nested(new Nested({ p: 0 }))), t = tag + ':' + x, g = f * 2.5; var back = store(head, x); return (back === head) + ' ' + t + ' ' + g + ' ' + head.own + head.next.own + head.next.next.own + head.next.next.next.p + ' ' + head.len; }
for (var i = 0; i < N; i++) last = chain(i & 7, 'tag', 1.5);
log('nested ' + last);
class Explodes { set p(x) { if (x & 1) throw new RangeError('odd'); this.ok = x; } }
function guarded(o, x, a, f) { var s = a + x, g = f + 0.5, k = o; try { o.p = x; return 'ok ' + (k === o) + s + g; } catch (e) { return e.constructor.name + (k === o) + s + g; } }
var ex = new Explodes(), plain = { p: 0 };
for (var i = 0; i < N; i++) last = guarded(plain, i, 'a', 1.25) + ' ' + guarded(ex, i, 'b', 2.25) + ' ' + guarded(ex, i + 1, 'c', 3.25);
log('throwing setter ' + last + ' ' + ex.ok);

// 7. the store is in a function compiled into its caller
function Point(x, y) { this.x = x; this.y = y; }
function setX(pt, v) { pt.x = v; return pt; }
function caller(pts, k) { var total = 0.25, names = ''; for (var i = 0; i < pts.length; i++) { var pt = pts[i], scale = (i + 1) * 0.5; var back = setX(pt, k + i); total += scale * (typeof back.x === 'number' ? back.x : 100); if (back !== pt) names += 'X'; } return total + names; }
var watched = { set x(v) { this.hidden = v; }, get x() { return 'watched'; } };
var pts = [new Point(1, 2), new Point(3, 4), watched, new Point(5, 6), Object.freeze(new Point(7, 8)), new Point(9, 10)];
for (var i = 0; i < N; i++) last = caller(pts, i & 15);
log('inlined ' + last + ' ' + watched.hidden + ' ' + pts[4].x);

// 8. many results kept while more are made
var kept = [];
for (var i = 0; i < 6000; i++) { var t8 = new Tracked(), back8 = store(i % 3 ? t8 : { p: 0, i: i }, i); if (i % 1000 === 0) kept.push(back8); }
log('kept ' + kept.map(function (o) { return show(o); }).join(' '));
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn store_slow_path_keeps_values_answers_as_node() {
    let expected: &[&str] = &[
        r##"receiver returned 0 wrong, first -1, setter ran 3000, sum 13495500"##,
        r##"held true left3/right 329.25 3.5 226 true 325.75 left3 right 219.5 3.25 219 | true left3/right 329.25 4.5 226 true 324.75 left3 right 219.5 4.25 219 | true left3/right 329.25 5.5 226 true 323.75 left3 right 219.5 5.25 219 | true left3/right 329.25 6.5 226 true 322.75 left3 right 219.5 6.25 219 | true left3/right 329.25 7.5 226 true 321.75 left3 right 219.5 7.25 219 | true left3/right 329.25 8.5 226 true 320.75 left3 right 219.5 8.25 219 | true left3/right 329.25 9.5 226 true 319.75 left3 right 219.5 9.25 219 | true left3/right 329.25 10.5 226 true 318.75 left3 right 219.5 10.25 219 | true left3/right 329.25 11.5 226 true 317.75 left3 right 219.5 11.25 219 | true left3/right 329.25 12.5 226 true 316.75 left3 right 219.5 12.25 219 | true left3/right 329.25 13.5 226 true 315.75 left3 right 219.5 13.25 219 | true left3/right 329.25 14.5 226 true 314.75 left3 right 219.5 14.25 219 | true left3/right 329.25 15.5 226 true 313.75 left3 right 219.5 15.25 219 | true left3/right 329.25 16.5 226 true 312.75 left3 right 219.5 16.25 219 | true left3/right 329.25 17.5 226 true 311.75 left3 right 219.5 17.25 219 | true left3/right 329.25 18.5 226 true 310.75 left3 right 219.5 18.25 219"##,
        r##"held strict stored true l/r 329.25 3.5 219 | stored true l/r 329.25 4.5 219 | TypeError true l/r 329.25 5.5 219 | TypeError true l/r 329.25 6.5 219 | TypeError true l/r 329.25 7.5 219 | TypeError true l/r 329.25 8.5 219 | stored true l/r 329.25 9.5 219 | stored true l/r 329.25 10.5 219 | stored true l/r 329.25 11.5 219 | stored true l/r 329.25 12.5 219 | stored true l/r 329.25 13.5 219 | TypeError true l/r 329.25 14.5 219 | TypeError true l/r 329.25 15.5 219 | TypeError true l/r 329.25 16.5 219 | stored true l/r 329.25 17.5 219 | stored true l/r 329.25 18.5 219"##,
        r##"loop 2161869.371 10800 numbernumbernumber 0 1199.75 599"##,
        r##"several shapes object499:124.75:true object500:124.75:true object501:124.75:true object502:124.75:true object503:124.75:false object504:124.75:false"##,
        r##"nested true tag:7 3.75 78910 40"##,
        r##"throwing setter ok truea29991.75 RangeErrortrueb29992.75 ok truec30003.75 3000"##,
        r##"inlined 235.25 9 7"##,
        r##"kept {p:0,i:0} {q:2000} {q:4000} {p:3000,i:3000} {q:8000} {q:10000}"##,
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
fn store_slow_path_keeps_values_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("no opt", "ZIPP_NO_OPT", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("store_slow_path_keeps_values_answers")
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
