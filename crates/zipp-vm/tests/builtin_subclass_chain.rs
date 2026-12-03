//! Reads and calls on instances of classes that extend a built-in.
//!
//! `class DOMTokenList extends Set` makes instances that are the built-in's
//! own kind of heap object with their prototype recorded aside. They have no
//! shape, so no property cache held them: every `tokens.has(x)`,
//! `tokens.size`, `tokens.value` and `nodes.item(i)` walked the prototype
//! chain from the top and called through the general path. The walk is now
//! remembered (`Vm::chain_cached`): an entry holds each level it read with
//! that level's version, and the slot the key was found in. Compiled code's
//! property miss, its method call, the slow read's getter call and the
//! Map/Set lanes (`has`, `get`, `set`, `add`, `delete`) all ask it.
//!
//! What can go wrong is an answer that outlives what it was read from. So
//! every read and call here is made from hot code, before and after each
//! change to what it should find: an own property of the instance shadowing
//! a method or a getter, the subclass prototype overriding the intrinsic
//! (added, overwritten in place, removed), the intrinsic itself overwritten,
//! deleted, defined again and made an accessor, a method made an accessor and
//! a getter made data or setter-only, a name absent from the whole chain
//! appearing at each level, a getter that redefines itself, one that throws,
//! the instance's own [[Prototype]] replaced (another class, the intrinsic,
//! `null`), and the chain above it replaced (another kind's prototype, a
//! Proxy, a class instance, a plain object that then changes, `null`).
//! Subclasses of Set (one, two and four levels deep), Map, Array, Date,
//! WeakMap, WeakSet and Promise are asked.
//!
//! The expected lines are Node 24's.
const PROGRAM: &str = r##"
"use strict";
// Instances of classes that extend a built-in: every way a read or a call on
// one can be answered, asked from hot code before and after each change to
// what the answer should be.
var out = [];
function show(f) { try { return f(); } catch (e) { return "throws " + e.constructor.name; } }

class Tokens extends Set {
  constructor(owner) { super(); this.owner = owner; }
  contains(t) { return this.has(t); }
  get value() { return [...this].join(" "); }
  get length() { return this.size; }
  item(i) { return [...this][i]; }
  aMethodWithANameLongerThanTwentyFourBytes() { return this.size + 100; }
}
class Deep extends Tokens { extra() { return this.size * 2; } }
class Deeper extends Deep {}
class Deepest extends Deeper {}
class Dict extends Map {
  getOr(k, d) { return this.has(k) ? this.get(k) : d; }
  get count() { return this.size; }
}
class List extends Array {
  item(i) { return i < this.length ? this[i] : null; }
  get last() { return this[this.length - 1]; }
}
class Stamp extends Date {
  get year() { return this.getUTCFullYear(); }
  iso() { return this.toISOString(); }
}
class Weak extends WeakMap { peek(k) { return this.get(k); } }
class WeakS extends WeakSet { seen(k) { return this.has(k); } }
class Later extends Promise { tag() { return "later"; } get kind() { return "L"; } }
class Plain {
  has() { return true; }
  get size() { return 5; }
  get missing() { return "plain-get"; }
}

var words = ["a", "b", "c", "d", "e", "f", "g", "h"];
var SYM = Symbol("sym");
Tokens.prototype[SYM] = function () { return "sym:" + this.size; };
function mk(C) { var t = new C("o"); t.add("a"); t.add("c"); t.add("e"); return t; }
var toks = mk(Tokens), deep = mk(Deep), deepest = mk(Deepest);
var dict = new Dict([["a", 1], ["c", 3]]);
var list = List.from([10, 20, 30]);
var stamp = new Stamp(Date.UTC(2020, 5, 6));
var k1 = {}, k2 = {};
var weak = new Weak([[k1, "one"]]), weakS = new WeakS([k1]);
var later = new Later(function (r) { r(1); });

function probe(t) {
  var has = 0, con = 0, size = 0, len = "", val = 0, miss = "", own = 0, flip = "";
  for (var i = 0; i < 300; i++) {
    var w = words[i & 7];
    if (t.has(w)) has++;
    if (t.contains(w)) con++;
    size += t.size;
    len = String(t.length);
    val += t.value.length;
    miss = String(t.missing);
    if (t.owner === "o") own++;
  }
  flip = String(t.flip) + "," + String(t.flip);
  return [has, con, size, len, val, miss, own, flip, String(t.item(1)), typeof t.extra, t[SYM](),
    t.aMethodWithANameLongerThanTwentyFourBytes(), Object.prototype.toString.call(t)].join(":");
}
function mutate(t) {
  var n = 0;
  for (var i = 0; i < 300; i++) {
    var w = words[i & 7] + (i & 1);
    t.add(w);
    if (t.has(w)) n++;
    if (t.delete(w)) n += 2;
    if (t.has(w)) n += 100000;
  }
  return n + "/" + t.size;
}
function probeDict(d) {
  var n = 0, s = 0, c = 0;
  for (var i = 0; i < 300; i++) {
    var w = words[i & 7];
    var v = d.get(w);
    if (v !== undefined) n += v;
    if (d.has(w)) n += 10;
    n += d.getOr(w, 1000);
    d.set("t", i);
    s += d.size;
    c += d.count;
    if (d.delete("t")) n += 1;
  }
  return [n, s, c, String(d.missing), d.get("c")].join(":");
}
function probeList(l) {
  var n = 0, s = "";
  for (var i = 0; i < 300; i++) {
    n += l.item(i & 3) === null ? 1 : l.item(i & 3);
    n += l.last;
    n += l.length;
    l.push(i);
    n += l.pop();
    n += l[1];
    if (l.note !== undefined) n += 7;
  }
  s = String(l.missing) + "," + String(l.index) + "," + String(l.input) + "," + String(l.raw) + "," + l["0"];
  var m = l.map(function (x) { return x + 1; });
  return [n, s, m.item(0), m instanceof List, m.last, l.join("-")].join(":");
}
function probeOther() {
  var n = 0;
  for (var i = 0; i < 300; i++) {
    n += stamp.year;
    n += stamp.getTime() / 1e9 | 0;
    if (weak.peek(k1) === "one") n += 1;
    if (weak.get(k2) === undefined) n += 2;
    if (weak.has(k1)) n += 4;
    if (weakS.seen(k1)) n += 8;
    if (weakS.has(k2)) n += 1000;
    if (later.kind === "L") n += 16;
    if (later.tag() === "later") n += 32;
    if (typeof later.then === "function") n += 64;
  }
  return [n, stamp.iso(), String(stamp.missing), String(weak.missing), String(later.missing)].join(":");
}
function all(label) {
  out.push(label + " T " + show(function () { return probe(toks); }));
  out.push(label + " D " + show(function () { return probe(deep); }));
  out.push(label + " X " + show(function () { return probe(deepest); }));
  out.push(label + " M " + show(function () { return mutate(toks) + " " + mutate(deepest); }));
  out.push(label + " d " + show(function () { return probeDict(dict); }));
  out.push(label + " l " + show(function () { return probeList(list); }));
  out.push(label + " o " + show(probeOther));
}
function def(o, k, d) { d.configurable = true; Object.defineProperty(o, k, d); }

all("warm0"); out.length = 0; all("warm1"); out.length = 0;
all("base");

// An own property of the instance shadows the inherited method, then a getter.
toks.has = function () { return false; }; all("own-method"); delete toks.has;
def(toks, "size", { value: 99 }); all("own-data-over-getter"); delete toks.size;
def(toks, "missing", { get: function () { return "own-get:" + this.size; } }); all("own-getter"); delete toks.missing;
list.note = "n"; list.item = function () { return 1; }; all("list-own"); delete list.note; delete list.item;

// The subclass prototype overrides the intrinsic: added, overwritten in place, removed.
Tokens.prototype.has = function (x) { return x === "b"; }; all("sub-override");
Tokens.prototype.has = function (x) { return x === "c" || x === "d"; }; all("sub-override-overwrite");
delete Tokens.prototype.has; all("sub-override-removed");
Tokens.prototype.add = function (x) { return Set.prototype.add.call(this, x + "!"); }; all("sub-add-override");
delete Tokens.prototype.add; toks = mk(Tokens); deepest = mk(Deepest); all("sub-add-restored");
Dict.prototype.get = function (k) { return 7; }; all("dict-get-override");
delete Dict.prototype.get;
Dict.prototype.set = function (k, v) { return this; }; all("dict-set-override");
delete Dict.prototype.set;
Dict.prototype.has = Set.prototype.has; all("dict-has-wrong-kind");
delete Dict.prototype.has;
List.prototype.push = function () { return 0; }; all("list-push-override");
delete List.prototype.push;
Weak.prototype.get = function () { return "one"; }; WeakS.prototype.has = function () { return true; }; all("weak-override");
delete Weak.prototype.get; delete WeakS.prototype.has;

// The intrinsic itself: overwritten in place, removed, put back, made an accessor.
var setHas = Set.prototype.has, mapGet = Map.prototype.get;
Set.prototype.has = function (x) { return setHas.call(this, x) || x === "h"; }; all("intrinsic-overwrite");
Set.prototype.has = setHas; all("intrinsic-restored");
delete Set.prototype.has; all("intrinsic-deleted");
def(Set.prototype, "has", { value: setHas, writable: true }); all("intrinsic-redefined");
def(Set.prototype, "has", { get: function () { return function () { return true; }; } }); all("intrinsic-accessor");
def(Set.prototype, "has", { value: setHas, writable: true });
Map.prototype.get = function (k) { return mapGet.call(this, k) === undefined ? undefined : 50; }; all("map-get-overwrite");
Map.prototype.get = mapGet;

// A subclass method and a subclass getter: made an accessor, replaced, setter-only, data.
var contains = Tokens.prototype.contains, lengthGet = Object.getOwnPropertyDescriptor(Tokens.prototype, "length").get;
def(Tokens.prototype, "contains", { get: function () { return function () { return true; }; } }); all("method-as-accessor");
def(Tokens.prototype, "contains", { value: contains, writable: true });
def(Tokens.prototype, "length", { get: function () { return 1000 + this.size; } }); all("getter-replaced");
def(Tokens.prototype, "length", { set: function (v) {} }); all("setter-only");
def(Tokens.prototype, "length", { value: "data", writable: true }); all("getter-as-data");
Tokens.prototype.length = "data2"; all("data-overwrite");
def(Tokens.prototype, "length", { get: lengthGet });

// A name absent from the whole chain: added at each level, overwritten, removed.
Tokens.prototype.missing = 7; all("absent-on-sub");
Tokens.prototype.missing = 8; all("absent-on-sub-overwrite");
delete Tokens.prototype.missing;
Set.prototype.missing = "set"; Map.prototype.missing = "map"; Array.prototype.missing = "arr"; all("absent-on-intrinsic");
delete Set.prototype.missing; delete Map.prototype.missing; delete Array.prototype.missing;
Object.prototype.missing = "obj"; all("absent-on-object-proto");
delete Object.prototype.missing; all("absent-again");

// A getter that replaces itself, and one that throws.
def(Tokens.prototype, "flip", { get: function () { def(Tokens.prototype, "flip", { value: "data" }); return "getter"; } }); all("flip");
delete Tokens.prototype.flip;
def(Tokens.prototype, "missing", { get: function () { throw new RangeError("no"); } }); all("getter-throws");
delete Tokens.prototype.missing;

// The instance's own [[Prototype]], and the chain above it.
Object.setPrototypeOf(toks, Deep.prototype); all("inst-proto-deep");
Object.setPrototypeOf(toks, Set.prototype); all("inst-proto-intrinsic");
Object.setPrototypeOf(toks, null); all("inst-proto-null");
Object.setPrototypeOf(toks, Tokens.prototype); all("inst-proto-back");
Object.setPrototypeOf(dict, Set.prototype); all("dict-proto-wrong-kind");
Object.setPrototypeOf(dict, Dict.prototype);
Object.setPrototypeOf(Tokens.prototype, Map.prototype); all("chain-wrong-kind");
Object.setPrototypeOf(Tokens.prototype, new Proxy(Set.prototype, {
  get: function (t, k, r) { return k === "missing" ? "trap" : Reflect.get(t, k, r); },
})); all("chain-proxy");
Object.setPrototypeOf(Tokens.prototype, new Plain()); all("chain-class-instance");
var mid = Object.create(Set.prototype); mid.missing = "mid"; mid.has = function () { return false; };
Object.setPrototypeOf(Tokens.prototype, mid); all("chain-plain-object");
mid.has = function (x) { return x === "g"; }; all("chain-plain-object-overwrite");
delete mid.has; delete mid.missing; all("chain-plain-object-emptied");
Object.setPrototypeOf(Tokens.prototype, null); all("chain-null");
Object.setPrototypeOf(Tokens.prototype, Set.prototype); all("chain-back");
Object.setPrototypeOf(Deeper.prototype, Tokens.prototype); all("chain-shortened");
Object.setPrototypeOf(Deeper.prototype, Deep.prototype); all("final");
console.log(out.join("\n"));
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn subclass_chain_answers_as_node() {
    let expected: &[&str] = &[
        r##"base T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"base D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"base X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"base M 900/3 900/3"##,
        r##"base d 225364:900:900:undefined:3"##,
        r##"base l 65325:undefined,undefined,undefined,undefined,10:11:true:31:10-20-30"##,
        r##"base o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"own-method T 0:0:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"own-method D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"own-method X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"own-method M 600/3 900/3"##,
        r##"own-method d 225364:900:900:undefined:3"##,
        r##"own-method l 65325:undefined,undefined,undefined,undefined,10:11:true:31:10-20-30"##,
        r##"own-method o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"own-data-over-getter T 113:113:29700:99:1500:undefined:300:undefined,undefined:c:undefined:sym:99:199:[object Set]"##,
        r##"own-data-over-getter D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"own-data-over-getter X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"own-data-over-getter M 900/99 900/3"##,
        r##"own-data-over-getter d 225364:900:900:undefined:3"##,
        r##"own-data-over-getter l 65325:undefined,undefined,undefined,undefined,10:11:true:31:10-20-30"##,
        r##"own-data-over-getter o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"own-getter T 113:113:900:3:1500:own-get:3:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"own-getter D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"own-getter X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"own-getter M 900/3 900/3"##,
        r##"own-getter d 225364:900:900:undefined:3"##,
        r##"own-getter l 65325:undefined,undefined,undefined,undefined,10:11:true:31:10-20-30"##,
        r##"own-getter o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"list-own T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"list-own D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"list-own X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"list-own M 900/3 900/3"##,
        r##"list-own d 225364:900:900:undefined:3"##,
        r##"list-own l 63150:undefined,undefined,undefined,undefined,10:11:true:31:10-20-30"##,
        r##"list-own o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"sub-override T 38:38:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"sub-override D 38:38:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"sub-override X 38:38:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"sub-override M 600/3 600/3"##,
        r##"sub-override d 225364:900:900:undefined:3"##,
        r##"sub-override l 65325:undefined,undefined,undefined,undefined,10:11:true:31:10-20-30"##,
        r##"sub-override o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"sub-override-overwrite T 76:76:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"sub-override-overwrite D 76:76:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"sub-override-overwrite X 76:76:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"sub-override-overwrite M 600/3 600/3"##,
        r##"sub-override-overwrite d 225364:900:900:undefined:3"##,
        r##"sub-override-overwrite l 65325:undefined,undefined,undefined,undefined,10:11:true:31:10-20-30"##,
        r##"sub-override-overwrite o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"sub-override-removed T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"sub-override-removed D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"sub-override-removed X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"sub-override-removed M 900/3 900/3"##,
        r##"sub-override-removed d 225364:900:900:undefined:3"##,
        r##"sub-override-removed l 65325:undefined,undefined,undefined,undefined,10:11:true:31:10-20-30"##,
        r##"sub-override-removed o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"sub-add-override T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"sub-add-override D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"sub-add-override X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"sub-add-override M 0/11 0/11"##,
        r##"sub-add-override d 225364:900:900:undefined:3"##,
        r##"sub-add-override l 65325:undefined,undefined,undefined,undefined,10:11:true:31:10-20-30"##,
        r##"sub-add-override o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"sub-add-restored T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"sub-add-restored D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"sub-add-restored X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"sub-add-restored M 900/3 900/3"##,
        r##"sub-add-restored d 225364:900:900:undefined:3"##,
        r##"sub-add-restored l 65325:undefined,undefined,undefined,undefined,10:11:true:31:10-20-30"##,
        r##"sub-add-restored o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"dict-get-override T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"dict-get-override D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"dict-get-override X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"dict-get-override M 900/3 900/3"##,
        r##"dict-get-override d 227692:900:900:undefined:7"##,
        r##"dict-get-override l 65325:undefined,undefined,undefined,undefined,10:11:true:31:10-20-30"##,
        r##"dict-get-override o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"dict-set-override T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"dict-set-override D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"dict-set-override X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"dict-set-override M 900/3 900/3"##,
        r##"dict-set-override d 225064:600:600:undefined:3"##,
        r##"dict-set-override l 65325:undefined,undefined,undefined,undefined,10:11:true:31:10-20-30"##,
        r##"dict-set-override o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"dict-has-wrong-kind T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"dict-has-wrong-kind D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"dict-has-wrong-kind X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"dict-has-wrong-kind M 900/3 900/3"##,
        r##"dict-has-wrong-kind d throws TypeError"##,
        r##"dict-has-wrong-kind l 65325:undefined,undefined,undefined,undefined,10:11:true:31:10-20-30"##,
        r##"dict-has-wrong-kind o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"list-push-override T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"list-push-override D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"list-push-override X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"list-push-override M 900/3 900/3"##,
        r##"list-push-override d 225364:900:900:undefined:3"##,
        r##"list-push-override l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"list-push-override o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"weak-override T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"weak-override D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"weak-override X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"weak-override M 900/3 900/3"##,
        r##"weak-override d 225364:900:900:undefined:3"##,
        r##"weak-override l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"weak-override o 1420800:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"intrinsic-overwrite T 150:150:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"intrinsic-overwrite D 150:150:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"intrinsic-overwrite X 150:150:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"intrinsic-overwrite M 900/3 900/3"##,
        r##"intrinsic-overwrite d 225364:900:900:undefined:3"##,
        r##"intrinsic-overwrite l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"intrinsic-overwrite o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"intrinsic-restored T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"intrinsic-restored D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"intrinsic-restored X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"intrinsic-restored M 900/3 900/3"##,
        r##"intrinsic-restored d 225364:900:900:undefined:3"##,
        r##"intrinsic-restored l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"intrinsic-restored o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"intrinsic-deleted T throws TypeError"##,
        r##"intrinsic-deleted D throws TypeError"##,
        r##"intrinsic-deleted X throws TypeError"##,
        r##"intrinsic-deleted M throws TypeError"##,
        r##"intrinsic-deleted d 225364:900:900:undefined:3"##,
        r##"intrinsic-deleted l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"intrinsic-deleted o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"intrinsic-redefined T 113:113:1200:4:2400:undefined:300:undefined,undefined:c:undefined:sym:4:104:[object Set]"##,
        r##"intrinsic-redefined D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"intrinsic-redefined X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"intrinsic-redefined M 900/3 900/3"##,
        r##"intrinsic-redefined d 225364:900:900:undefined:3"##,
        r##"intrinsic-redefined l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"intrinsic-redefined o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"intrinsic-accessor T 300:300:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"intrinsic-accessor D 300:300:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"intrinsic-accessor X 300:300:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"intrinsic-accessor M 30000900/3 30000900/3"##,
        r##"intrinsic-accessor d 225364:900:900:undefined:3"##,
        r##"intrinsic-accessor l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"intrinsic-accessor o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"map-get-overwrite T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"map-get-overwrite D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"map-get-overwrite X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"map-get-overwrite M 900/3 900/3"##,
        r##"map-get-overwrite d 232660:900:900:undefined:50"##,
        r##"map-get-overwrite l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"map-get-overwrite o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"method-as-accessor T 113:300:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"method-as-accessor D 113:300:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"method-as-accessor X 113:300:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"method-as-accessor M 900/3 900/3"##,
        r##"method-as-accessor d 225364:900:900:undefined:3"##,
        r##"method-as-accessor l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"method-as-accessor o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"getter-replaced T 113:113:900:1003:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"getter-replaced D 113:113:900:1003:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"getter-replaced X 113:113:900:1003:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"getter-replaced M 900/3 900/3"##,
        r##"getter-replaced d 225364:900:900:undefined:3"##,
        r##"getter-replaced l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"getter-replaced o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"setter-only T 113:113:900:1003:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"setter-only D 113:113:900:1003:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"setter-only X 113:113:900:1003:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"setter-only M 900/3 900/3"##,
        r##"setter-only d 225364:900:900:undefined:3"##,
        r##"setter-only l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"setter-only o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"getter-as-data T 113:113:900:data:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"getter-as-data D 113:113:900:data:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"getter-as-data X 113:113:900:data:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"getter-as-data M 900/3 900/3"##,
        r##"getter-as-data d 225364:900:900:undefined:3"##,
        r##"getter-as-data l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"getter-as-data o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"data-overwrite T 113:113:900:data2:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"data-overwrite D 113:113:900:data2:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"data-overwrite X 113:113:900:data2:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"data-overwrite M 900/3 900/3"##,
        r##"data-overwrite d 225364:900:900:undefined:3"##,
        r##"data-overwrite l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"data-overwrite o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"absent-on-sub T 113:113:900:3:1500:7:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"absent-on-sub D 113:113:900:3:1500:7:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"absent-on-sub X 113:113:900:3:1500:7:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"absent-on-sub M 900/3 900/3"##,
        r##"absent-on-sub d 225364:900:900:undefined:3"##,
        r##"absent-on-sub l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"absent-on-sub o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"absent-on-sub-overwrite T 113:113:900:3:1500:8:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"absent-on-sub-overwrite D 113:113:900:3:1500:8:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"absent-on-sub-overwrite X 113:113:900:3:1500:8:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"absent-on-sub-overwrite M 900/3 900/3"##,
        r##"absent-on-sub-overwrite d 225364:900:900:undefined:3"##,
        r##"absent-on-sub-overwrite l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"absent-on-sub-overwrite o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"absent-on-intrinsic T 113:113:900:3:1500:set:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"absent-on-intrinsic D 113:113:900:3:1500:set:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"absent-on-intrinsic X 113:113:900:3:1500:set:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"absent-on-intrinsic M 900/3 900/3"##,
        r##"absent-on-intrinsic d 225364:900:900:map:3"##,
        r##"absent-on-intrinsic l NaN:arr,undefined,undefined,undefined,undefined::true::"##,
        r##"absent-on-intrinsic o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"absent-on-object-proto T 113:113:900:3:1500:obj:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"absent-on-object-proto D 113:113:900:3:1500:obj:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"absent-on-object-proto X 113:113:900:3:1500:obj:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"absent-on-object-proto M 900/3 900/3"##,
        r##"absent-on-object-proto d 225364:900:900:obj:3"##,
        r##"absent-on-object-proto l NaN:obj,undefined,undefined,undefined,undefined::true::"##,
        r##"absent-on-object-proto o 1121400:2020-06-06T00:00:00.000Z:obj:obj:obj"##,
        r##"absent-again T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"absent-again D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"absent-again X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"absent-again M 900/3 900/3"##,
        r##"absent-again d 225364:900:900:undefined:3"##,
        r##"absent-again l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"absent-again o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"flip T 113:113:900:3:1500:undefined:300:getter,data:c:undefined:sym:3:103:[object Set]"##,
        r##"flip D 113:113:900:3:1500:undefined:300:data,data:c:function:sym:3:103:[object Set]"##,
        r##"flip X 113:113:900:3:1500:undefined:300:data,data:c:function:sym:3:103:[object Set]"##,
        r##"flip M 900/3 900/3"##,
        r##"flip d 225364:900:900:undefined:3"##,
        r##"flip l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"flip o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"getter-throws T throws RangeError"##,
        r##"getter-throws D throws RangeError"##,
        r##"getter-throws X throws RangeError"##,
        r##"getter-throws M 900/3 900/3"##,
        r##"getter-throws d 225364:900:900:undefined:3"##,
        r##"getter-throws l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"getter-throws o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"inst-proto-deep T 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"inst-proto-deep D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"inst-proto-deep X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"inst-proto-deep M 900/3 900/3"##,
        r##"inst-proto-deep d 225364:900:900:undefined:3"##,
        r##"inst-proto-deep l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"inst-proto-deep o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"inst-proto-intrinsic T throws TypeError"##,
        r##"inst-proto-intrinsic D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"inst-proto-intrinsic X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"inst-proto-intrinsic M 900/3 900/3"##,
        r##"inst-proto-intrinsic d 225364:900:900:undefined:3"##,
        r##"inst-proto-intrinsic l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"inst-proto-intrinsic o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"inst-proto-null T throws TypeError"##,
        r##"inst-proto-null D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"inst-proto-null X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"inst-proto-null M throws TypeError"##,
        r##"inst-proto-null d 225364:900:900:undefined:3"##,
        r##"inst-proto-null l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"inst-proto-null o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"inst-proto-back T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"inst-proto-back D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"inst-proto-back X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"inst-proto-back M 900/3 900/3"##,
        r##"inst-proto-back d 225364:900:900:undefined:3"##,
        r##"inst-proto-back l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"inst-proto-back o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"dict-proto-wrong-kind T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"dict-proto-wrong-kind D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"dict-proto-wrong-kind X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"dict-proto-wrong-kind M 900/3 900/3"##,
        r##"dict-proto-wrong-kind d throws TypeError"##,
        r##"dict-proto-wrong-kind l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"dict-proto-wrong-kind o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"chain-wrong-kind T throws TypeError"##,
        r##"chain-wrong-kind D throws TypeError"##,
        r##"chain-wrong-kind X throws TypeError"##,
        r##"chain-wrong-kind M throws TypeError"##,
        r##"chain-wrong-kind d 225364:900:900:undefined:3"##,
        r##"chain-wrong-kind l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"chain-wrong-kind o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"chain-proxy T 113:113:900:3:1500:trap:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"chain-proxy D 113:113:900:3:1500:trap:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"chain-proxy X 113:113:900:3:1500:trap:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"chain-proxy M 900/3 900/3"##,
        r##"chain-proxy d 225364:900:900:undefined:3"##,
        r##"chain-proxy l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"chain-proxy o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"chain-class-instance T throws TypeError"##,
        r##"chain-class-instance D throws TypeError"##,
        r##"chain-class-instance X throws TypeError"##,
        r##"chain-class-instance M throws TypeError"##,
        r##"chain-class-instance d 225364:900:900:undefined:3"##,
        r##"chain-class-instance l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"chain-class-instance o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"chain-plain-object T 0:0:900:3:1500:mid:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"chain-plain-object D 0:0:900:3:1500:mid:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"chain-plain-object X 0:0:900:3:1500:mid:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"chain-plain-object M 600/3 600/3"##,
        r##"chain-plain-object d 225364:900:900:undefined:3"##,
        r##"chain-plain-object l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"chain-plain-object o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"chain-plain-object-overwrite T 37:37:900:3:1500:mid:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"chain-plain-object-overwrite D 37:37:900:3:1500:mid:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"chain-plain-object-overwrite X 37:37:900:3:1500:mid:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"chain-plain-object-overwrite M 600/3 600/3"##,
        r##"chain-plain-object-overwrite d 225364:900:900:undefined:3"##,
        r##"chain-plain-object-overwrite l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"chain-plain-object-overwrite o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"chain-plain-object-emptied T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"chain-plain-object-emptied D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"chain-plain-object-emptied X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"chain-plain-object-emptied M 900/3 900/3"##,
        r##"chain-plain-object-emptied d 225364:900:900:undefined:3"##,
        r##"chain-plain-object-emptied l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"chain-plain-object-emptied o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"chain-null T throws TypeError"##,
        r##"chain-null D throws TypeError"##,
        r##"chain-null X throws TypeError"##,
        r##"chain-null M throws TypeError"##,
        r##"chain-null d 225364:900:900:undefined:3"##,
        r##"chain-null l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"chain-null o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"chain-back T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"chain-back D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"chain-back X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"chain-back M 900/3 900/3"##,
        r##"chain-back d 225364:900:900:undefined:3"##,
        r##"chain-back l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"chain-back o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"chain-shortened T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"chain-shortened D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"chain-shortened X 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"chain-shortened M 900/3 900/3"##,
        r##"chain-shortened d 225364:900:900:undefined:3"##,
        r##"chain-shortened l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"chain-shortened o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
        r##"final T 113:113:900:3:1500:undefined:300:undefined,undefined:c:undefined:sym:3:103:[object Set]"##,
        r##"final D 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"final X 113:113:900:3:1500:undefined:300:undefined,undefined:c:function:sym:3:103:[object Set]"##,
        r##"final M 900/3 900/3"##,
        r##"final d 225364:900:900:undefined:3"##,
        r##"final l NaN:undefined,undefined,undefined,undefined,undefined::true::"##,
        r##"final o 1121400:2020-06-06T00:00:00.000Z:undefined:undefined:undefined"##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with the JIT compiling at once and with no native code.
#[test]
fn subclass_chain_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [("eager", "ZIPP_JIT_THRESHOLD", "1"), ("nojit", "ZIPP_NOJIT", "1")] {
        let out = std::process::Command::new(&exe)
            .arg("subclass_chain_answers")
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
