//! `map.get(key)` and `set.has(key)` written as plain method calls in
//! compiled code, on the tables an HTML parser asks about every tag (void
//! elements, the elements an opening tag closes, foreign contexts).
//!
//! Tier O proves such a call inline for a pristine Map or Set
//! (`emit_coll_lookup_proved`: no second realm, the receiver's mirror tag is
//! its kind's, it has no prototype of its own, its prototype's layout
//! version is the compile's, the method's slot there still holds the boot
//! intrinsic) and calls the lookup with no proof in Rust; anything else
//! takes the helper that proves by name, as every call did before. And a
//! flat string asked of a collection that has its index is found by a probe
//! that knows the key's kind (`CollIndex::find_flat_str`).
//!
//! What can go wrong is a receiver the inline proof takes that is not a
//! pristine Map or Set, a method that is no longer the built-in, or a key
//! the probe finds or misses wrongly. Asked here, with Node 24's answers:
//! the parser's own loop; keys of every kind (strings, a rope, numbers
//! with -0 and NaN, objects, a function, symbols, a BigInt, booleans, null,
//! undefined) asked of a Set and a Map, small and with five hundred
//! entries; at one site, receivers that are a subclass with and without the
//! method, an instance with an own property of the name or of another name,
//! a replaced or null prototype, frozen and sealed ones, a WeakMap and a
//! WeakSet, a look-alike object, a string, a number, null, undefined, an
//! array and a function; the prototype's method replaced, restored,
//! wrapped, deleted, turned into a getter, redefined, swapped for another
//! kind's, the prototype given other properties and another prototype, and
//! grown until its storage has moved before the method is replaced; one
//! instance changing between calls; a collection that changes while it is
//! asked; object keys; calls with no argument, more than one, a spread, a
//! computed key, and a key that would have a `toString` (never called);
//! results kept while thousands more lookups are made; and a lookup that
//! throws inside `try`.
//!
//! With the inline proof leaving out the method's bits, the `prototype`
//! line differs; leaving out the receiver's own prototype, both `receivers`
//! lines; leaving out the prototype's version, the `grown prototype` line;
//! with the probe hashing to another tag, five lines.
const PROGRAM: &str = r##"
// `m.get(k)` and `c.has(k)` written as plain method calls, in compiled code. One line per check; compared with Node.
function log(s) { console.log(s); }
function show(v) {
  if (typeof v === 'symbol') return v.toString();
  if (Array.isArray(v)) return '[' + v.map(show).join(',') + ']';
  if (typeof v === 'string') return JSON.stringify(v);
  if (typeof v === 'number' && v === 0 && 1 / v < 0) return '-0';
  if (typeof v === 'function') return 'fn:' + v.name;
  if (v instanceof Set) return 'Set(' + v.size + ')';
  if (v instanceof Map) return 'Map(' + v.size + ')';
  if (v && typeof v === 'object') return '{' + Object.keys(v).map(function (k) { return k + ':' + show(v[k]); }).join(',') + '}';
  return String(v);
}
function attempt(f) { try { return show(f()); } catch (e) { return 'throws ' + (e && e.constructor ? e.constructor.name : typeof e); } }
var N = 600, H = 300;

// 1. the lookups an HTML parser makes for every tag
var voidElements = new Set(['area', 'base', 'basefont', 'br', 'col', 'command', 'embed', 'frame', 'hr', 'img', 'input', 'isindex', 'keygen', 'link', 'meta', 'param', 'source', 'track', 'wbr']);
var foreign = new Set(['math', 'svg']);
var integration = new Set(['mi', 'mo', 'mn', 'ms', 'mtext', 'annotation-xml', 'foreignobject', 'desc', 'title']);
var pTag = new Set(['p']);
var formTags = new Set(['input', 'option', 'optgroup', 'select', 'button', 'datalist', 'textarea']);
var implies = new Map([['tr', new Set(['tr', 'th', 'td'])], ['li', new Set(['li'])], ['p', pTag], ['h1', pTag], ['h2', pTag], ['select', formTags], ['input', formTags], ['button', formTags], ['option', new Set(['option'])], ['dd', new Set(['dt', 'dd'])], ['div', pTag], ['ul', pTag], ['table', pTag], ['section', pTag]]);
var page = '<section><h2><p><ul><li><a><img><code><div><span><br><em><svg><title><input><TR>';
var cuts = [[1, 8], [10, 12], [14, 15], [17, 19], [21, 23], [25, 26], [28, 31], [33, 37], [39, 42], [44, 48], [50, 52], [54, 56], [58, 61], [63, 68], [70, 75], [77, 79]];
var parser = {
  htmlMode: true, stack: ['li', 'ul', 'p'], opened: 0, closed: 0, voids: 0, foreignDepth: 0,
  isVoidElement: function (name) { return this.htmlMode && voidElements.has(name); },
  open: function (name) {
    var impliesClose = this.htmlMode && implies.get(name);
    if (impliesClose) { while (this.stack.length > 0 && impliesClose.has(this.stack[0])) { this.stack.shift(); this.closed++; } }
    if (!this.isVoidElement(name)) {
      this.stack.unshift(name);
      if (foreign.has(name)) this.foreignDepth++; else if (integration.has(name)) this.foreignDepth--;
    } else this.voids++;
    this.opened++;
  },
  close: function (name) {
    if (foreign.has(name) || integration.has(name)) this.foreignDepth += 10;
    if (!this.isVoidElement(name)) { var pos = this.stack.indexOf(name); if (pos !== -1) for (var i = 0; i <= pos; i++) { this.stack.shift(); this.closed++; } }
  },
};
for (var i = 0; i < N; i++) { var c = cuts[i % 16]; var name = page.slice(c[0], c[1]).toLowerCase(); parser.open(name); if (i % 3 === 0) parser.close(name); if (parser.stack.length > 12) parser.stack.length = 3; }
log('parser ' + parser.opened + ' ' + parser.closed + ' ' + parser.voids + ' ' + parser.foreignDepth + ' ' + parser.stack.join());

// 2. keys of every kind, asked of a Set and of a Map
var objKey = { k: 1 }, fnKey = function () {}, symKey = Symbol('s');
var kinds = ['a', '', 'long key with spaces', 0, -0, 1, 1.5, NaN, Infinity, true, false, null, undefined, objKey, fnKey, symKey, 10n, 'a' + 'b'];
var kset = new Set(kinds), kmap = new Map(kinds.map(function (k, i) { return [k, i]; }));
function setHas(s, k) { return s.has(k); }
function mapHas(m, k) { return m.has(k); }
function mapGet(m, k) { return m.get(k); }
var probes = ['a', 'ab', 'b', '', 0, -0, +0, 1, 1.0, 1.5, NaN, 0 / 0, Infinity, -Infinity, true, false, null, undefined, objKey, { k: 1 }, fnKey, symKey, Symbol('s'), 10n, 10, '10', ['a'], 'long key ' + 'with spaces'];
var last = '';
for (var r = 0; r < 30; r++) last = probes.map(function (k) { return (setHas(kset, k) ? 'T' : 'f') + (mapHas(kmap, k) ? 'T' : 'f') + show(mapGet(kmap, k)); }).join(' ');
log('kinds ' + last);
var rope = ''; for (var i = 0; i < 6; i++) rope += 'seg' + i;
var bigSet = new Set(), bigMap = new Map();
for (var i = 0; i < 500; i++) { bigSet.add('key' + i); bigMap.set('key' + i, i); bigSet.add(i * 1.5); bigMap.set(i * 1.5, -i); }
bigSet.add(rope); bigMap.set(rope, 'rope');
function bigProbe(i) { var k = 'key' + (i % 700); var built = 'seg0seg1seg2' + 'seg3seg4seg5'; return (setHas(bigSet, k) ? 1 : 0) + (mapHas(bigMap, k) ? 2 : 0) + (mapGet(bigMap, k) | 0) + (setHas(bigSet, i * 0.5) ? 4 : 0) + (mapGet(bigMap, i * 0.75) | 0) + (setHas(bigSet, built) ? 8 : 0) + (mapGet(bigMap, built) === 'rope' ? 16 : 0); }
var bsum = 0; for (var i = 0; i < 2000; i++) bsum += bigProbe(i);
log('big ' + bsum);

// 3. a receiver that is not a pristine Set or Map, at the same sites
class Tokens extends Set { has(k) { return 'own:' + super.has(k); } }
class Plain extends Set {}
class Registry extends Map { get(k) { return 'own:' + super.get(k); } }
class PlainMap extends Map {}
var withOwn = new Set(['x']); withOwn.has = function (k) { return 'instance:' + k; };
var mapOwn = new Map([['x', 1]]); mapOwn.get = function (k) { return 'instance:' + k; }; mapOwn.has = 5;
var reproto = new Set(['x']); Object.setPrototypeOf(reproto, { has: function (k) { return 'proto:' + k; } });
var reprotoMap = new Map([['x', 1]]); Object.setPrototypeOf(reprotoMap, { get: function () { return 'proto get'; }, has: function () { return 'proto has'; } });
var nullProto = new Set(['x']); Object.setPrototypeOf(nullProto, null);
var frozen = Object.freeze(new Set(['x'])), sealedMap = Object.seal(new Map([['x', 1]]));
var extra = new Set(['x']); extra.other = 1;
var weakKey = {}, wm = new WeakMap([[weakKey, 'weak']]), ws = new WeakSet([weakKey]);
var like = { has: function (k) { return 'like:' + k; }, get: function (k) { return 'like get:' + k; } };
var receivers = [new Set(['x']), new Tokens(['x']), new Plain(['x']), withOwn, reproto, frozen, extra, ws, like, new Set(), new Map([['x', 1]]), new Registry([['x', 1]]), new PlainMap([['x', 1]]), mapOwn, reprotoMap, sealedMap, wm, nullProto, 'string', 5, null, undefined, [1], function () {}];
function hasX(r) { return r.has('x'); }
function getX(r) { return r.get('x'); }
function hasW(r) { return r.has(weakKey); }
function getW(r) { return r.get(weakKey); }
for (var r = 0; r < 40; r++) for (var i = 0; i < receivers.length; i++) { try { hasX(receivers[i]); } catch (e) {} try { getX(receivers[i]); } catch (e) {} try { hasW(receivers[i]); } catch (e) {} try { getW(receivers[i]); } catch (e) {} }
log('receivers has ' + receivers.map(function (r) { return attempt(function () { return hasX(r); }); }).join(' '));
log('receivers get ' + receivers.map(function (r) { return attempt(function () { return getX(r); }); }).join(' '));
log('receivers weak ' + receivers.map(function (r) { return attempt(function () { return hasW(r); }) + '/' + attempt(function () { return getW(r); }); }).join(' '));
function phases(r) { var n = 0; for (var i = 0; i < 400; i++) { var a = r.has('x'); n += a === true ? 1 : a === false ? 0 : 100; } return n; }
log('phases ' + phases(receivers[0]) + ' ' + phases(receivers[1]) + ' ' + phases(receivers[0]) + ' ' + phases(like) + ' ' + phases(receivers[10]) + ' ' + phases(receivers[9]) + ' ' + phases(receivers[0]));

// 4. the prototype's method changes under compiled code
var s4 = new Set(['x', 'y']), m4 = new Map([['x', 1], ['y', 2]]);
function ask() { return show(s4.has('x')) + show(s4.has('z')) + show(m4.has('y')) + show(m4.get('y')) + show(m4.get('z')); }
function warm() { for (var i = 0; i < H; i++) last = ask(); return last; }
var steps = [warm()];
var realHas = Set.prototype.has, realGet = Map.prototype.get, realMapHas = Map.prototype.has;
Set.prototype.has = function (k) { return 'patched ' + k; }; steps.push(warm());
Set.prototype.has = realHas; steps.push(warm());
Map.prototype.get = function (k) { return realGet.call(this, k) + 100; }; steps.push(warm());
Map.prototype.get = realGet; Map.prototype.has = function () { return 'mh'; }; steps.push(warm());
Map.prototype.has = realMapHas; steps.push(warm());
delete Set.prototype.has; steps.push(attempt(warm));
Set.prototype.has = realHas; steps.push(warm());
Object.defineProperty(Set.prototype, 'has', { get: function () { return function () { return 'getter'; }; }, configurable: true }); steps.push(warm());
Object.defineProperty(Set.prototype, 'has', { value: realHas, writable: true, configurable: true, enumerable: false }); steps.push(warm());
Set.prototype.extra = 1; Map.prototype.extra = 2; steps.push(warm());
delete Set.prototype.extra; delete Map.prototype.extra; steps.push(warm());
Set.prototype.has = Map.prototype.has; steps.push(attempt(warm));
Set.prototype.has = realHas; steps.push(warm());
var parent = Object.getPrototypeOf(Set.prototype);
Object.setPrototypeOf(Set.prototype, { has: function () { return 'never'; } }); steps.push(warm());
Object.setPrototypeOf(Set.prototype, parent); steps.push(warm());
log('prototype ' + steps.join(' | '));
// the prototype grows until its storage has moved, and only then is the method replaced
var grownSteps = [];
for (var i = 0; i < 90; i++) { Set.prototype['extra' + i] = i; Map.prototype['extra' + i] = i; }
grownSteps.push(warm());
Set.prototype.has = function (k) { return 'after growth ' + k; }; Map.prototype.get = function (k) { return 'grown get ' + k; }; grownSteps.push(warm());
Set.prototype.has = realHas; Map.prototype.get = realGet; grownSteps.push(warm());
for (var i = 0; i < 90; i++) { delete Set.prototype['extra' + i]; delete Map.prototype['extra' + i]; }
grownSteps.push(warm());
Map.prototype.has = function () { return 'shrunk'; }; grownSteps.push(warm()); Map.prototype.has = realMapHas; grownSteps.push(warm());
log('grown prototype ' + grownSteps.join(' | '));

// 5. the instance changes between calls at one site
var s5 = new Set(['x']);
function has5() { return s5.has('x'); }
var out5 = [];
for (var i = 0; i < H; i++) has5(); out5.push(has5());
s5.has = function () { return 'own'; }; for (var i = 0; i < H; i++) has5(); out5.push(has5());
delete s5.has; for (var i = 0; i < H; i++) has5(); out5.push(has5());
s5.note = 1; for (var i = 0; i < H; i++) has5(); out5.push(has5());
Object.setPrototypeOf(s5, Tokens.prototype); for (var i = 0; i < H; i++) has5(); out5.push(has5());
Object.setPrototypeOf(s5, Set.prototype); for (var i = 0; i < H; i++) has5(); out5.push(has5());
s5.delete('x'); out5.push(has5()); s5.add('x'); out5.push(has5()); s5.clear(); out5.push(has5());
s5 = new Map([['x', 0]]); for (var i = 0; i < H; i++) has5(); out5.push(has5());
s5 = like; out5.push(has5()); s5 = new Set(['x']); out5.push(has5());
log('instance ' + out5.map(show).join());

// 6. the collection changes while it is asked, and grows past its first index
var grow = new Set(), growMap = new Map();
function churn(i) {
  var k = 'k' + (i % 40);
  var before = grow.has(k);
  if (before) { grow.delete(k); growMap.delete(k); } else { grow.add(k); growMap.set(k, i); }
  return (before ? 1 : 0) + (grow.has(k) ? 2 : 0) + (growMap.has(k) ? 4 : 0) + (growMap.get(k) === i ? 8 : 0) + (grow.has('k' + ((i * 7) % 40)) ? 16 : 0);
}
var csum = 0; for (var i = 0; i < 3000; i++) csum += churn(i) * (i % 5 + 1);
log('churn ' + csum + ' ' + grow.size + ' ' + growMap.size);
var keysKept = []; for (var i = 0; i < 300; i++) keysKept.push({ id: i });
var om = new Map(keysKept.map(function (o) { return [o, o.id]; })), os = new Set(keysKept.filter(function (o) { return o.id % 3 === 0; }));
var osum = 0; for (var i = 0; i < 3000; i++) { var o = keysKept[i % 300]; osum += om.get(o) + (os.has(o) ? 1000 : 0) + (om.has({ id: 1 }) ? 1e6 : 0); }
log('objects ' + osum);

// 7. arguments: none, more than one, a key that is computed, a call that is spread
var s7 = new Set([undefined, 'a']), m7 = new Map([[undefined, 'u'], ['a', 1]]);
function odd() { return [s7.has(), m7.get(), m7.has(), s7.has('a', 'b'), m7.get('a', 'b'), s7.has(...['a']), m7.get(...['a', 'z']), s7.has(String.fromCharCode(97)), m7.get(['a'].join(''))]; }
for (var i = 0; i < H; i++) last = show(odd());
log('arguments ' + last);
var calls7 = 0, trap = { toString: function () { calls7++; return 'a'; } };
function coerce() { return [s7.has(trap), m7.get(trap), m7.has(trap)]; }
for (var i = 0; i < H; i++) last = show(coerce());
log('no coercion ' + last + ' ' + calls7);

// 8. results kept while many more lookups are made, and a lookup that throws
var kept = [];
for (var i = 0; i < 4000; i++) { var k8 = 'key' + (i % 600); var v8 = bigMap.get(k8); if (i % 500 === 0) kept.push(v8, bigSet.has(k8), implies.get('p') === pTag); }
log('kept ' + show(kept));
function guarded(r) { try { return r.has('x'); } catch (e) { return e instanceof TypeError ? 'TypeError' : 'other'; } }
var g8 = []; for (var i = 0; i < H; i++) g8 = [guarded(null), guarded(5), guarded(receivers[0]), guarded(ws), guarded(wm)];
log('guarded ' + show(g8));
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn collection_lookup_sites_answers_as_node() {
    let expected: &[&str] = &[
        r##"parser 600 188 112 250 code,li,ul"##,
        r##"kinds TT0 TT17 ffundefined TT1 TT4 TT4 TT4 TT5 TT5 TT6 TT7 TT7 TT8 ffundefined TT9 TT10 TT11 TT12 TT13 ffundefined TT14 TT15 ffundefined TT16 ffundefined ffundefined ffundefined TT2"##,
        r##"big 304000"##,
        r##"receivers has true "own:true" true "instance:x" "proto:x" true true false "like:x" false true true true throws TypeError "proto has" true false throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError"##,
        r##"receivers get throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError "like get:x" throws TypeError 1 "own:1" 1 "instance:x" "proto get" 1 undefined throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError"##,
        r##"receivers weak false/throws TypeError "own:false"/throws TypeError false/throws TypeError "instance:[object Object]"/throws TypeError "proto:[object Object]"/throws TypeError false/throws TypeError false/throws TypeError true/throws TypeError "like:[object Object]"/"like get:[object Object]" false/throws TypeError false/undefined false/"own:undefined" false/undefined throws TypeError/"instance:[object Object]" "proto has"/"proto get" false/undefined true/"weak" throws TypeError/throws TypeError throws TypeError/throws TypeError throws TypeError/throws TypeError throws TypeError/throws TypeError throws TypeError/throws TypeError throws TypeError/throws TypeError throws TypeError/throws TypeError"##,
        r##"phases 400 40000 400 40000 400 0 400"##,
        r##"prototype truefalsetrue2undefined | "patched x""patched z"true2undefined | truefalsetrue2undefined | truefalsetrue102NaN | truefalse"mh"2undefined | truefalsetrue2undefined | throws TypeError | truefalsetrue2undefined | "getter""getter"true2undefined | truefalsetrue2undefined | truefalsetrue2undefined | truefalsetrue2undefined | throws TypeError | truefalsetrue2undefined | truefalsetrue2undefined | truefalsetrue2undefined"##,
        r##"grown prototype truefalsetrue2undefined | "after growth x""after growth z"true"grown get y""grown get z" | truefalsetrue2undefined | truefalsetrue2undefined | truefalse"shrunk"2undefined | truefalsetrue2undefined"##,
        r##"instance true,"own",true,true,"own:true",true,false,true,false,true,"like:x",true"##,
        r##"churn 140312 40 40"##,
        r##"objects 1448500"##,
        r##"arguments [true,"u",true,true,1,true,1,true,1]"##,
        r##"no coercion [false,undefined,false] 0"##,
        r##"kept [0,true,true,undefined,false,true,400,true,true,300,true,true,200,true,true,100,true,true,0,true,true,undefined,false,true]"##,
        r##"guarded ["TypeError","TypeError",true,false,false]"##,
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
fn collection_lookup_sites_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("proved by name", "ZIPP_NO_COLL_SITE_PROOF", "1"),
        ("no direct lane", "ZIPP_NO_COLL_DIRECT_LANE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("collection_lookup_sites_answers")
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

/// A lookup with no argument asks for `undefined` whatever the argument's
/// register holds, in each compiler's code: here a string left by the line
/// before it.
#[test]
fn a_lookup_without_an_argument_asks_for_undefined() {
    let source = r##"
var s = new Set([undefined, 'a']), m = new Map([[undefined, 'u'], ['a', 1]]), ws = new WeakSet(), wm = new WeakMap();
function asks(i) { var left = 'left' + i, more = left.length + i; return s.has() + ' ' + m.get() + ' ' + m.has() + ' ' + ws.has() + ' ' + wm.get() + ' ' + (more > 0); }
var seen = [];
for (var i = 0; i < 3000; i++) { var a = asks(i); if (seen.indexOf(a) < 0) seen.push(a); }
console.log(seen.join(' | '));
"##;
    assert_eq!(run_ok(source), ["true u true false undefined true"]);
}
