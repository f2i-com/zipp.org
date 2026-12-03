//! `o[k] = v` adding a string key to a small plain object in compiled code:
//! htmlparser2's `this.attribs[this.attribname] = this.attribvalue`, and
//! every record a program fills by name.
//!
//! The helper behind a compiled keyed store appended the key the way the
//! interpreter does: a copy of the key's text into a key list the object
//! owns, a malloc and a free an object. It now asks the literals' memo of
//! the step (the shape before and the key's hash give the shape after) and
//! appends from that shape's shared plan, which spells the key for every
//! object of the shape, as a computed key in a literal is appended. An
//! object of eight or more keys, a dictionary and a key the plan cannot
//! hold keep the old append.
//!
//! What can go wrong is the memo answering for another key (the memo is by
//! hash, and a key string that a loop appends to keeps its place in the
//! heap), and the object differing afterwards from one the interpreter
//! filled. Asked here: attribute maps of a few names in a few orders; one
//! key onto objects that began differently; growth past eight keys and into
//! a dictionary; numeric, empty, wide, `__proto__` and converted keys; a
//! key string that grows in place; setters and read-only names on the
//! chain, frozen, sealed and non-extensible receivers, in strict code too;
//! `Object.prototype` gaining and losing a name; the object afterwards
//! (delete and add again, redefinition, enumeration, JSON, reads by name);
//! objects kept across collections; class instances, arrays, functions and
//! null-prototype objects as receivers; and thousands of names as the
//! first key of a fresh object, where the memo's places are shared.
//!
//! The expected lines are Node 24's. With the memo's comparison of the key
//! left out, the last two differ (4059 of 6000 objects get another's key).
const PROGRAM: &str = r##"
// `o[k] = v` adding a string key to a plain object. One line per check; compared with Node.
function log(s) { console.log(s); }
function desc(o) {
  var keys = Reflect.ownKeys(o), parts = [];
  for (var i = 0; i < keys.length; i++) {
    var k = keys[i], d = Object.getOwnPropertyDescriptor(o, k);
    var v = 'value' in d ? String(d.value) : 'accessor';
    parts.push((typeof k === 'symbol' ? k.toString() : JSON.stringify(k)) + '=' + v + (d.writable && d.enumerable && d.configurable ? '' : '!'));
  }
  return parts.join(' ');
}
var names = ['class', 'href', 'data-id', 'id', 'title', 'rel', 'lang', 'dir', 'role', 'style', 'name', 'type'];
var last = null, junk = null;

// 1. an attribute map: a few names in a few orders, many times
function attribs(i) {
  var o = {};
  o[names[i % 3]] = i;
  o[names[(i + 1) % 3]] = 'v' + i;
  if (i & 1) o[names[3 + (i & 3)]] = null;
  return o;
}
var sum = 0, bad = 0;
for (var i = 0; i < 600; i++) {
  last = attribs(i);
  var ks = Object.keys(last);
  if (ks[0] !== names[i % 3] || ks[1] !== names[(i + 1) % 3] || last[names[i % 3]] !== i) bad++;
  sum += ks.length;
}
log('attribs ' + sum + ' ' + bad + ' ' + desc(last) + ' | ' + desc(attribs(4)) + ' | ' + JSON.stringify(attribs(7)));

// 2. the same key onto objects that began differently
function onto(o, k, v) { o[k] = v; return o; }
for (var i = 0; i < 300; i++) {
  last = onto(i % 3 === 0 ? {} : i % 3 === 1 ? { a: 1 } : { b: 2, a: 1 }, 'tail', i);
}
log('onto ' + desc(last) + ' | ' + desc(onto({}, 'tail', 1)) + ' | ' + desc(onto({ a: 1 }, 'tail', 2)) + ' | ' + desc(onto({ tail: 0 }, 'tail', 3)));

// 3. past eight keys, and a dictionary of many
function grow(n) { var o = {}; for (var i = 0; i < n; i++) o[names[i % 12] + (i >= 12 ? i : '')] = i; return o; }
for (var i = 0; i < 80; i++) { last = grow(7); junk = grow(8); }
log('grow ' + Object.keys(last).join() + ' | ' + Object.keys(grow(9)).join() + ' | ' + Object.keys(grow(13)).length + ' ' + Object.keys(grow(40)).length);
var dict = {}, words = 'the quick brown fox jumps over the lazy dog the end of the quick tale'.split(' ');
for (var r = 0; r < 60; r++) for (var i = 0; i < words.length; i++) { var w = words[i]; if (dict[w] === undefined) dict[w] = 1; else dict[w]++; }
log('dict ' + JSON.stringify(dict));
var big = {};
for (var i = 0; i < 500; i++) big['k' + (i * 7919 % 500)] = i;
log('big ' + Object.keys(big).length + ' ' + Object.keys(big).slice(0, 4).join() + ' ' + big.k0 + ' ' + big.k499);

// 4. keys that are not plain names
function odd(k, v) { var o = { first: 0 }; o[k] = v; o['after'] = 1; return o; }
for (var i = 0; i < 80; i++) last = odd('k', i);
log('odd1 ' + desc(odd('0', 'zero')) + ' | ' + desc(odd('12', 'n')) + ' | ' + desc(odd('01', 'lead')) + ' | ' + desc(odd('-1', 'neg')));
log('odd2 ' + desc(odd('', 'empty')) + ' | ' + desc(odd(' ', 'space')) + ' | ' + desc(odd('é😀', 'wide')) + ' | ' + desc(odd('@@iterator', 'at')));
var pr = odd('__proto__', Array.prototype);
log('odd3 ' + desc(pr) + ' ' + (pr instanceof Array) + ' | ' + desc(odd('constructor', 1)) + ' | ' + desc(odd('toString', 2)) + ' | ' + desc(odd('first', 9)));
log('odd4 ' + desc(odd(1.5, 'f')) + ' | ' + desc(odd(null, 'n')) + ' | ' + desc(odd(undefined, 'u')) + ' | ' + desc(odd(true, 'b')) + ' | ' + desc(odd(4294967295, 'max')));
var S = Symbol('s');
log('odd5 ' + desc(odd(S, 'sym')) + ' | ' + desc(odd({ toString: function () { return 'conv'; } }, 'obj')));

// 5. a key string that grows in place
function growing() {
  var s = 'a', seen = [];
  for (var i = 0; i < 40; i++) { var o = {}; o[s] = i; o.z = 1; seen.push(Object.keys(o)[0].length + ':' + o[s]); s += 'b'; }
  return seen.join(' ');
}
log('growing ' + growing());

// 6. what stands in the way: setters and read-only names above, frozen and sealed objects
var base = { set guarded(v) { this._g = v; }, get guarded() { return this._g; } };
Object.defineProperty(base, 'fixed', { value: 1, writable: false });
function over(k, v) { var o = Object.create(base); o.own = 1; o[k] = v; return o; }
for (var i = 0; i < 80; i++) last = over('free', i);
log('over ' + desc(last) + ' | ' + desc(over('guarded', 5)) + ' | ' + desc(over('fixed', 6)) + ' ' + over('fixed', 6).fixed);
function strictOver(k) { 'use strict'; var o = Object.create(base); try { o[k] = 1; return desc(o); } catch (e) { return e.constructor.name; } }
log('strict ' + strictOver('free') + ' | ' + strictOver('fixed') + ' | ' + strictOver('guarded'));
function shut(how, k) { 'use strict'; var o = { a: 1 }; how(o); try { o[k] = 2; return desc(o); } catch (e) { return e.constructor.name; } }
for (var i = 0; i < 80; i++) last = shut(function () {}, 'b');
log('shut ' + last + ' | ' + shut(Object.freeze, 'b') + ' | ' + shut(Object.seal, 'b') + ' | ' + shut(Object.preventExtensions, 'b') + ' | ' + shut(Object.seal, 'a'));
Object.prototype.late = 0;
Object.defineProperty(Object.prototype, 'lateSet', { set: function (v) { this._late = v; }, configurable: true });
log('proto ' + desc(odd('late', 1)) + ' | ' + desc(odd('lateSet', 2)));
delete Object.prototype.late; delete Object.prototype.lateSet;
log('proto2 ' + desc(odd('late', 1)) + ' | ' + desc(odd('lateSet', 2)));

// 7. the object afterwards
function life(i) {
  var o = {};
  o[names[0]] = i; o[names[1]] = i + 1; o.c = 3;
  delete o[names[0]]; o[names[0]] = 'back'; o[names[2]] = 5;
  Object.defineProperty(o, names[1], { enumerable: false });
  o[names[3]] = 6;
  return o;
}
for (var i = 0; i < 120; i++) last = life(i);
var seen = []; for (var k in last) seen.push(k);
log('life ' + desc(last) + ' | ' + seen.join() + ' | ' + JSON.stringify(last));
function reads(i) { var o = {}; o[names[i & 1]] = i; o[names[1 - (i & 1)]] = -i; return o.class + o.href + (o.missing === undefined ? 1 : 0); }
var rs = 0; for (var i = 0; i < 400; i++) rs += reads(i);
log('reads ' + rs);
function mixed(i) { var o = { x: i }; o.y = 1; o[names[i & 3]] = 2; o.z = 3; o[names[4 + (i & 3)]] = 4; return o; }
for (var i = 0; i < 200; i++) last = mixed(i);
log('mixed ' + desc(last) + ' | ' + desc(mixed(1)));

// 8. kept across collections, and class instances, arrays and functions as receivers
var kept = [];
for (var i = 0; i < 6000; i++) { var o = {}; o[names[i % 5]] = { i: i }; o[names[5 + i % 3]] = 'v' + i; if (i % 750 === 0) kept.push(o); junk = [o, junk && junk[0]]; }
log('gc ' + kept.map(function (o) { var ks = Object.keys(o); return ks.join('/') + ':' + o[ks[0]].i + ':' + o[ks[1]]; }).join(' '));
class Rec { constructor() { this.a = 1; } }
function others(k) { var r = new Rec(); r[k] = 2; var a = [1]; a[k] = 3; var f = function () {}; f[k] = 4; return desc(r) + ' / ' + desc(a) + ' / ' + f[k] + ' ' + Object.keys(f).join(); }
for (var i = 0; i < 80; i++) last = others('extra');
log('others ' + last + ' | ' + others('length'));
var nul = Object.create(null); nul['a'] = 1; nul[names[0]] = 2;
log('null ' + desc(nul) + ' ' + Object.getPrototypeOf(nul));

// 9. thousands of names, each the first key of a fresh object, twice over
function single(k, v) { var o = {}; o[k] = v; return o; }
var wrong = 0, total = 0;
for (var round = 0; round < 2; round++) {
  for (var i = 0; i < 3000; i++) {
    var k = 'name' + (i * 31 % 3000), o = single(k, i);
    if (Object.keys(o)[0] !== k || o[k] !== i) wrong++;
    total += Object.keys(o).length;
  }
}
log('single ' + wrong + ' ' + total + ' ' + desc(single('name7', 1)) + ' | ' + desc(single('class', 2)));
function pair(a, b) { var o = {}; o[a] = 1; o[b] = 2; return o; }
wrong = 0;
for (var i = 0; i < 4000; i++) {
  var a = 'p' + (i % 70), b = 'q' + (i * 13 % 90), o = pair(a, b), ks = Object.keys(o);
  if (ks.length !== 2 || ks[0] !== a || ks[1] !== b || o[a] !== 1 || o[b] !== 2) wrong++;
}
log('pair ' + wrong + ' ' + desc(pair('p1', 'q1')) + ' | ' + desc(pair('same', 'same')));
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn keyed_add_plan_answers_as_node() {
    let expected: &[&str] = &[
        r##"attribs 1500 0 "data-id"=599 "class"=v599 "lang"=null | "href"=4 "data-id"=v4 | {"href":7,"data-id":"v7","lang":null}"##,
        r##"onto "b"=2 "a"=1 "tail"=299 | "tail"=1 | "a"=1 "tail"=2 | "tail"=3"##,
        r##"grow class,href,data-id,id,title,rel,lang | class,href,data-id,id,title,rel,lang,dir,role | 13 40"##,
        r##"dict {"the":240,"quick":120,"brown":60,"fox":60,"jumps":60,"over":60,"lazy":60,"dog":60,"end":60,"of":60,"tale":60}"##,
        r##"big 500 k0,k419,k338,k257 0 321"##,
        r##"odd1 "0"=zero "first"=0 "after"=1 | "12"=n "first"=0 "after"=1 | "first"=0 "01"=lead "after"=1 | "first"=0 "-1"=neg "after"=1"##,
        r##"odd2 "first"=0 ""=empty "after"=1 | "first"=0 " "=space "after"=1 | "first"=0 "é😀"=wide "after"=1 | "first"=0 "@@iterator"=at "after"=1"##,
        r##"odd3 "first"=0 "after"=1 true | "first"=0 "constructor"=1 "after"=1 | "first"=0 "toString"=2 "after"=1 | "first"=9 "after"=1"##,
        r##"odd4 "first"=0 "1.5"=f "after"=1 | "first"=0 "null"=n "after"=1 | "first"=0 "undefined"=u "after"=1 | "first"=0 "true"=b "after"=1 | "first"=0 "4294967295"=max "after"=1"##,
        r##"odd5 "first"=0 "after"=1 Symbol(s)=sym | "first"=0 "conv"=obj "after"=1"##,
        r##"growing 1:0 2:1 3:2 4:3 5:4 6:5 7:6 8:7 9:8 10:9 11:10 12:11 13:12 14:13 15:14 16:15 17:16 18:17 19:18 20:19 21:20 22:21 23:22 24:23 25:24 26:25 27:26 28:27 29:28 30:29 31:30 32:31 33:32 34:33 35:34 36:35 37:36 38:37 39:38 40:39"##,
        r##"over "own"=1 "free"=79 | "own"=1 "_g"=5 | "own"=1 1"##,
        r##"strict "free"=1 | TypeError | "_g"=1"##,
        r##"shut "a"=1 "b"=2 | TypeError | TypeError | TypeError | "a"=2!"##,
        r##"proto "first"=0 "late"=1 "after"=1 | "first"=0 "_late"=2 "after"=1"##,
        r##"proto2 "first"=0 "late"=1 "after"=1 | "first"=0 "lateSet"=2 "after"=1"##,
        r##"life "href"=120! "c"=3 "class"=back "data-id"=5 "id"=6 | c,class,data-id,id | {"c":3,"class":"back","data-id":5,"id":6}"##,
        r##"reads 400"##,
        r##"mixed "x"=199 "y"=1 "id"=2 "z"=3 "dir"=4 | "x"=1 "y"=1 "href"=2 "z"=3 "rel"=4"##,
        r##"gc class/rel:0:v0 class/rel:750:v750 class/rel:1500:v1500 class/rel:2250:v2250 class/rel:3000:v3000 class/rel:3750:v3750 class/rel:4500:v4500 class/rel:5250:v5250"##,
        r##"others "a"=1 "extra"=2 / "0"=1 "length"=1! "extra"=3 / 4 extra | "a"=1 "length"=2 / "0"=1 "length"=3! / 0 "##,
        r##"null "a"=1 "class"=2 null"##,
        r##"single 0 6000 "name7"=1 | "class"=2"##,
        r##"pair 0 "p1"=1 "q1"=2 | "same"=2"##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with the JIT compiling at once, with no native code, with
/// the optimizing tier leaving its code at every third guard, and with a
/// collection at every safe point.
#[test]
fn keyed_add_plan_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("keyed_add_plan_answers")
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
