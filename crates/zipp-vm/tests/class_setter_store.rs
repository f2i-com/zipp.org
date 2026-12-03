//! `obj.name = v` in compiled code where a class up the receiver's chain
//! declares `name`: a setter, a getter alone, a method.
//!
//! Such a store is the general store's: it runs the setter, or adds an own
//! property that shadows the method. The store miss helper found that out
//! last, after the site's add way, two shape memos, the own-key lookup and
//! a walk of every class level's member table, on every call. A memo of
//! (shape, class, key) stamped with the class's version and the epoch every
//! change to a class prototype advances now answers first. It is a hint in
//! the safe direction: a hit only sends the store to the general path
//! sooner. `ZIPP_NO_CLASS_SET_MEMO=1` turns it off.
//!
//! Asked here, with Node 24's answers: a DOM library's attribute and
//! element, setters several classes up; what a setter is given and what the
//! assignment evaluates to; accessors of every kind at one site (a getter
//! alone, a setter alone, both, a method, a field, a static setter, derived
//! classes that inherit, override or call `super`, an object literal's
//! setter, an instance behind another prototype, frozen and non-extensible
//! instances), sloppy and strict; the class changing under compiled code
//! (the setter replaced, deleted, restored, turned into data, read-only
//! data and a getter; a setter that appears on a parent class or on
//! `Object.prototype` after the stores have been plain adds); one instance
//! changing (an own property of the name, more keys, other prototypes); a
//! method shadowed by an instance property; the name on unrelated objects
//! at one site; setters that throw, replace themselves or re-enter; and
//! results kept while more are made.
const PROGRAM: &str = r##"
// `obj.name = v` in compiled code where a class up the receiver's chain declares `name`: a setter, a getter alone, a method. One line per check; compared with Node.
function log(s) { console.log(s); }
function show(v) {
  if (typeof v === 'symbol') return v.toString();
  if (Array.isArray(v)) return '[' + v.map(show).join(',') + ']';
  if (typeof v === 'string') return JSON.stringify(v);
  if (typeof v === 'function') return 'fn:' + v.name;
  if (v && typeof v === 'object') return '{' + Object.keys(v).map(function (k) { return k + ':' + show(v[k]); }).join(',') + '}';
  return String(v);
}
function attempt(f) { try { return show(f()); } catch (e) { return 'throws ' + (e && e.constructor ? e.constructor.name : typeof e); } }
var H = 400, last = '';

// 1. a DOM library's attribute and element: setters several classes up
var VALUE = Symbol('value'), CHANGED = Symbol('changed');
var calls = 0;
class Target { constructor() { this.listeners = null; } }
class Node extends Target { constructor(doc, name) { super(); this.ownerDocument = doc; this.localName = name; this.parentNode = null; } }
class Attr extends Node {
  constructor(doc, name, value) { super(doc, name); this[VALUE] = value; this[CHANGED] = false; this.ownerElement = null; }
  get value() { return this[VALUE]; }
  set value(v) { calls++; var old = this[VALUE]; this[VALUE] = String(v); this[CHANGED] = old !== this[VALUE]; }
}
class Parent extends Node { constructor(doc, name) { super(doc, name); this.first = null; } }
class Element extends Parent {
  constructor(doc, name) { super(doc, name); this.attr = null; this.names = ''; }
  get className() { return this.names; }
  set className(v) { calls++; this.names = String(v).trim(); if (this.attr) this.attr.value = this.names; }
  set id(v) { calls++; this.ident = 'id:' + v; }
  get id() { return this.ident; }
}
class HTMLElement extends Element { constructor(doc, name) { super(doc, name); } }
class Anchor extends HTMLElement { constructor(doc) { super(doc, 'a'); } set href(v) { calls++; this.url = '/' + v; } get href() { return this.url; } }
var doc = {};
function build(i) {
  var e = (i & 1) ? new Anchor(doc) : new HTMLElement(doc, 'section');
  e.attr = new Attr(doc, 'class', 'x');
  e.className = (i & 3) ? ' exp ' : 'note-link wide';
  e.id = i;
  if (i & 1) e.href = 'notes/' + (i & 7);
  return e;
}
var total = 0;
for (var i = 0; i < 6000; i++) { var e = build(i); total += e.className.length + e.attr.value.length + e.id.length + (e.href ? e.href.length : 0) + (e.attr[CHANGED] ? 1 : 0); }
log('dom ' + total + ' ' + calls);

// 2. what a setter is given, and what the assignment evaluates to
class Box { constructor() { this.seen = []; } set v(x) { this.seen.push(typeof x + ':' + show(x) + ':' + (this instanceof Box) + arguments.length); return 'ignored'; } }
function assign(b, x) { return (b.v = x); }
var b2 = new Box(), results = [];
var values = [1, 'two', null, undefined, 2.5, true, { k: 1 }, [3], -0, NaN, Symbol.iterator, 10n];
for (var r = 0; r < 40; r++) { b2.seen.length = 0; results.length = 0; for (var i = 0; i < values.length; i++) results.push(show(assign(b2, values[i]))); }
log('given ' + b2.seen.join(' ') + ' | ' + results.join(' '));

// 3. accessors of every kind at one site
class OnlyGet { get p() { return 'got'; } }
class OnlySet { set p(x) { this.got = 'set ' + x; } }
class Both { get p() { return this.q; } set p(x) { this.q = x * 2; } }
class Method { p() { return 'method'; } }
class Field { p = 'field'; }
class Static { static set p(x) { Static.s = x; } }
class Derived extends Both { }
class Override extends Both { set p(x) { this.q = 'over ' + x; } }
class OverGet extends Both { get p() { return 'only a getter here'; } }
class SuperSet extends Both { set p(x) { super.p = x + 1; } get p() { return super.p; } }
class Plain { }
function store(o, x) { o.p = x; return o; }
function strictStore(o, x) { 'use strict'; o.p = x; return o; }
function kinds(f) {
  var mk = [function () { return new OnlyGet(); }, function () { return new OnlySet(); }, function () { return new Both(); }, function () { return new Method(); }, function () { return new Field(); },
    function () { return new Static(); }, function () { return new Derived(); }, function () { return new Override(); }, function () { return new OverGet(); }, function () { return new SuperSet(); }, function () { return new Plain(); },
    function () { return { set p(x) { this.lit = x; } }; }, function () { return Object.create(new Both()); }, function () { return Object.freeze(new Both()); }, function () { return Object.freeze(new Plain()); },
    function () { return Object.preventExtensions(new Method()); }];
  return mk.map(function (m, i) { return attempt(function () { var o = f(m(), 7); return [typeof o.p === 'function' ? 'fn' : o.p, Object.keys(o).join('+'), Object.prototype.hasOwnProperty.call(o, 'p')]; }); }).join(' ');
}
for (var r = 0; r < 60; r++) { last = kinds(store); var lastStrict = kinds(strictStore); }
log('kinds ' + last);
log('strict ' + lastStrict);

// 4. the class changes under compiled code
class Live { constructor() { this.log = ''; } set m(x) { this.log += 's' + x; } }
function poke(o, x) { o.m = x; return o; }
function round() { var o = new Live(); for (var i = 0; i < H; i++) poke(o, i & 1); return [o.log.length, Object.keys(o).join('+'), typeof o.m, o.hasOwnProperty('m')].join(); }
var steps = [round()];
var desc = Object.getOwnPropertyDescriptor(Live.prototype, 'm');
Object.defineProperty(Live.prototype, 'm', { set: function (x) { this.log += 'R' + x + x; }, configurable: true }); steps.push(round());
delete Live.prototype.m; steps.push(round());
Object.defineProperty(Live.prototype, 'm', desc); steps.push(round());
Object.defineProperty(Live.prototype, 'm', { value: 'data', writable: true, configurable: true }); steps.push(round());
Object.defineProperty(Live.prototype, 'm', { value: 'frozen', writable: false, configurable: true }); steps.push(round());
Object.defineProperty(Live.prototype, 'm', { get: function () { return 'g'; }, configurable: true }); steps.push(round());
Object.defineProperty(Live.prototype, 'm', desc); steps.push(round());
Live.prototype.other = 1; steps.push(round()); delete Live.prototype.other; steps.push(round());
log('class changes ' + steps.join(' | '));
// a setter that appears on a parent after the stores have been plain adds
class Base4 { } class Leaf4 extends Base4 { constructor() { super(); this.a = 1; } }
function tag(o, x) { o.t = x; return o; }
function round4() { var n = 0, o; for (var i = 0; i < H; i++) { o = tag(new Leaf4(), i); n += o.hasOwnProperty('t') ? 1 : 0; } return n + ':' + show(o.t) + ':' + show(o.seen); }
var s4 = [round4()];
Object.defineProperty(Base4.prototype, 't', { set: function (x) { this.seen = 'via setter ' + x; }, get: function () { return 'getter'; }, configurable: true }); s4.push(round4());
delete Base4.prototype.t; s4.push(round4());
Object.defineProperty(Object.prototype, 't', { set: function (x) { this.seen = 'object setter ' + x; }, configurable: true }); s4.push(round4());
delete Object.prototype.t; s4.push(round4());
log('late setter ' + s4.join(' | '));

// 5. one instance changes: an own property of the name, another prototype, more keys
class Acc { constructor() { this.n = 0; } set w(x) { this.n += x; } get w() { return 'acc' + this.n; } }
function bump(o) { o.w = 2; return o.w; }
var inst = [];
var a5 = new Acc(); for (var i = 0; i < H; i++) last = bump(a5); inst.push(show(last));
Object.defineProperty(a5, 'w', { value: 'own', writable: true, configurable: true, enumerable: true }); for (var i = 0; i < H; i++) last = bump(a5); inst.push(show(last) + a5.n);
delete a5.w; for (var i = 0; i < H; i++) last = bump(a5); inst.push(show(last));
a5.extra = 1; for (var i = 0; i < H; i++) last = bump(a5); inst.push(show(last));
Object.setPrototypeOf(a5, { set w(x) { this.proto = 'other ' + x; }, get w() { return 'other'; } }); for (var i = 0; i < H; i++) last = bump(a5); inst.push(show(last) + show(a5.proto) + a5.n);
Object.setPrototypeOf(a5, Acc.prototype); for (var i = 0; i < H; i++) last = bump(a5); inst.push(show(last));
Object.setPrototypeOf(a5, null); for (var i = 0; i < H; i++) last = bump(a5); inst.push(show(last) + Object.keys(a5).join('+'));
log('instance ' + inst.join(' | '));

// 6. a method shadowed by an instance property, and the same name on other objects at the site
class Widget { render() { return 'proto render'; } constructor(own) { if (own) this.render = function () { return 'own render'; }; } }
function rebind(o, f) { o.render = f; return o.render(); }
var shadow = [];
for (var i = 0; i < H; i++) { var w6 = new Widget(i & 1); shadow[i & 3] = rebind(w6, function () { return 'bound ' + (i & 3); }) + '/' + w6.hasOwnProperty('render') + '/' + new Widget(0).render(); }
log('shadow ' + shadow.join(' '));
var mixed = [new Acc(), { w: 1 }, new Widget(0), new Both(), [], function () {}, new Map(), Object.create(null)];
function setw(o) { o.w = 5; return typeof o.w === 'string' || typeof o.w === 'number' ? o.w : typeof o.w; }
for (var r = 0; r < 80; r++) last = mixed.map(function (o) { return attempt(function () { return setw(o); }); }).join(' ');
log('mixed ' + last);

// 7. a setter that throws, one that changes its own class, one that re-enters, and results kept
class Thrower { set x(v) { if (v > 2) throw new RangeError('too big'); this.ok = v; } }
function tryset(o, v) { try { o.x = v; return 'ok' + o.ok; } catch (e) { return e.constructor.name + (o.ok === undefined ? '' : o.ok); } }
var t7 = new Thrower(); for (var i = 0; i < H; i++) last = tryset(t7, i & 3) + tryset(new Thrower(), 3);
log('thrower ' + last);
class Morph { set x(v) { if (v === 100) Object.defineProperty(Morph.prototype, 'x', { set: function (u) { this.after = u; }, configurable: true }); this.before = v; } }
var m7 = new Morph(); for (var i = 0; i < 300; i++) m7.x = i;
log('morph ' + m7.before + ' ' + m7.after);
class Re { constructor() { this.depth = 0; this.trace = ''; } set x(v) { this.trace += v; if (v > 0) this.x = v - 1; } }
var r7 = new Re(); for (var i = 0; i < H; i++) { r7.trace = ''; r7.x = 4; }
log('re-entrant ' + r7.trace);
var kept = [];
for (var i = 0; i < 3000; i++) { var e7 = build(i); if (i % 500 === 0) kept.push(e7); }
log('kept ' + kept.map(function (e) { return e.className + ':' + e.attr.value + ':' + e.id + ':' + Object.keys(e).length; }).join(' '));
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn class_setter_store_answers_as_node() {
    let expected: &[&str] = &[
        r##"dom 139890 21000"##,
        r##"given number:1:true1 string:"two":true1 object:null:true1 undefined:undefined:true1 number:2.5:true1 boolean:true:true1 object:{k:1}:true1 object:[3]:true1 number:0:true1 number:NaN:true1 symbol:Symbol(Symbol.iterator):true1 bigint:10:true1 | 1 "two" null undefined 2.5 true {k:1} [3] 0 NaN Symbol(Symbol.iterator) 10"##,
        r##"kinds ["got","",false] [undefined,"got",false] [14,"q",false] [7,"p",true] [7,"p",true] [7,"p",true] [14,"q",false] [undefined,"q",false] ["only a getter here","",false] [16,"q",false] [7,"p",true] [undefined,"p+lit",true] [14,"q",false] throws TypeError [undefined,"",false] ["fn","",false]"##,
        r##"strict throws TypeError [undefined,"got",false] [14,"q",false] [7,"p",true] [7,"p",true] [7,"p",true] [14,"q",false] [undefined,"q",false] throws TypeError [16,"q",false] [7,"p",true] [undefined,"p+lit",true] [14,"q",false] throws TypeError throws TypeError throws TypeError"##,
        r##"class changes 800,log,undefined,false | 1200,log,undefined,false | 0,log+m,number,true | 800,log,undefined,false | 0,log+m,number,true | 0,log,string,false | 0,log,string,false | 800,log,undefined,false | 800,log,undefined,false | 800,log,undefined,false"##,
        r##"late setter 400:399:undefined | 0:"getter":"via setter 399" | 400:399:undefined | 0:undefined:"object setter 399" | 400:399:undefined"##,
        r##"instance "acc800" | 2800 | "acc1600" | "acc2400" | "other""other 2"2400 | "acc3200" | 2n+extra+proto+w"##,
        r##"shadow bound 0/true/proto render bound 1/true/proto render bound 2/true/proto render bound 3/true/proto render"##,
        r##"mixed "acc400" 5 5 5 5 5 5 5"##,
        r##"thrower RangeError2RangeError"##,
        r##"morph 100 299"##,
        r##"re-entrant 43210"##,
        r##"kept note-link wide:note-link wide:id:0:8 note-link wide:note-link wide:id:500:8 note-link wide:note-link wide:id:1000:8 note-link wide:note-link wide:id:1500:8 note-link wide:note-link wide:id:2000:8 note-link wide:note-link wide:id:2500:8"##,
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
fn class_setter_store_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("no memo", "ZIPP_NO_CLASS_SET_MEMO", "1"),
        ("no opt", "ZIPP_NO_OPT", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("class_setter_store_answers")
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
