//! `text.slice(start - offset, end - offset)` and `text.substring(...)` in
//! compiled code: a call whose method is loaded before its arguments are
//! evaluated (an argument could run code), as a tokenizer's `getSlice` is.
//!
//! The loaded callee is compared with the boot `String.prototype.slice`
//! (`.substring`) by the emitted code, and one that is it goes to the helper
//! past the proofs by name (`jit_str_substring_direct`,
//! `jit_d3_str_slice_direct`): that function called on the receiver is the
//! call, whatever the prototype holds by then. The helper still declines a
//! receiver that is not a flat ASCII string and an argument that is not an
//! integral Number, and the general path runs those.
//!
//! Asked here, with Node 24's answers: a tokenizer's loop; thirty kinds of
//! start and end (negative, fractional, NaN, the infinities, -0, undefined,
//! null, booleans, strings, values past every limit) against four texts,
//! with one and two arguments; that the arguments are evaluated once, in
//! order, and after the method is read (an argument that replaces
//! `String.prototype.slice` does not change the call that is under way);
//! an argument with a `valueOf`; ropes, non-ASCII text, astral characters
//! and a lone surrogate, built and repeated strings; the whole string, an
//! empty range and a reversed one; at one site, receivers that are a String
//! object, one with an own `slice`, an array, an array with the string
//! method put on it, look-alikes, typed arrays, a subclass of String,
//! numbers, null, undefined, a Symbol and a BigInt; the prototype's methods
//! replaced, restored, swapped for each other, deleted, turned into a
//! getter, redefined, replaced by Array's; the two methods held in
//! variables and called through `call`; and results kept, used as Set and
//! Map keys and appended to while thousands more are made.
//!
//! With the lane leaving out its comparison of the callee, the `prototype`
//! line differs; with `slice` and `substring` exchanged in the helper, six
//! lines.
const PROGRAM: &str = r##"
// `s.slice(a, b)` and `s.substring(a, b)` whose callee is loaded ahead of the arguments, in compiled code. One line per check; compared with Node.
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
var N = 600, H = 300;
var last = '';

// 1. a tokenizer hands a parser the text between two positions
var page = '<section class="intro"><h2>Title</h2><p>Some <em>text</em> and a <a href="/x">link</a>.</p><img src="a.png"><br></section>';
var tok = {
  buffers: [page], bufferOffset: 0, names: [], attrs: 0,
  getSlice: function (start, end) { return this.buffers[0].slice(start - this.bufferOffset, end - this.bufferOffset); },
  tail: function (start) { return this.buffers[0].slice(start - this.bufferOffset); },
  sub: function (start, end) { return this.buffers[0].substring(start - this.bufferOffset, end - this.bufferOffset); },
  run: function () {
    var text = this.buffers[0], n = 0;
    for (var i = 0; i < text.length; i++) {
      if (text.charCodeAt(i) !== 60) continue;
      var j = i + 1;
      while (j < text.length && text.charCodeAt(j) !== 62 && text.charCodeAt(j) !== 32) j++;
      var name = this.getSlice(i + 1, j);
      n += name.length + this.sub(j, i).length + this.tail(text.length - (i % 7)).length;
      if (this.names.length < 14) this.names.push(name);
    }
    return n;
  },
};
var total = 0; for (var r = 0; r < N; r++) total += tok.run();
log('tokens ' + total + ' ' + tok.names.join());

// 2. every kind of start and end, at one site each, against a short and a long text
var texts = ['', 'a', 'hello world', 'The quick brown fox jumps over the lazy dog, twice over.'];
var points = [0, 1, 4, 11, 12, 60, -1, -4, -60, 2.5, -2.5, 3.0, NaN, Infinity, -Infinity, -0, undefined, null, true, false, '3', '', 'x', 2147483647, -2147483648, 4294967296, 1e21, -1e21, 0.9999, 5e-324];
function cut(s, a, b) { return s.slice(a(), b()); }
function sub(s, a, b) { return s.substring(a(), b()); }
function cut1(s, a) { return s.slice(a()); }
function sub1(s, a) { return s.substring(a()); }
var seen = '';
function give(v) { return function () { return v; }; }
function grid(t) {
  var out = [];
  for (var i = 0; i < points.length; i++) {
    var a = give(points[i]);
    out.push(cut1(t, a) + '|' + sub1(t, a));
    for (var j = 0; j < points.length; j += 3) { var b = give(points[(i + j) % points.length]); out.push(cut(t, a, b) + '|' + sub(t, a, b)); }
  }
  return out.join('·');
}
function sum(s) { var h = 0; for (var i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) | 0; return h; }
for (var r = 0; r < 12; r++) seen = texts.map(grid);
log('grid ' + seen.map(sum).join() + ' ' + seen[2].slice(0, 120));

// 3. the arguments are evaluated once, in order, and after the method is read
var order = [];
var s3 = 'abcdefgh';
function first() { order.push('a'); return 2; }
function second() { order.push('b'); return 5; }
function watched() { return s3.slice(first(), second()) + s3.substring(second(), first()); }
for (var i = 0; i < H; i++) { order.length = 0; last = watched(); }
log('order ' + last + ' ' + order.join(''));
var conv = 0, obj = { valueOf: function () { conv++; return 3; } };
function coerced() { return s3.slice(obj, give(6)()) + s3.substring(give(1)(), obj); }
for (var i = 0; i < H; i++) last = coerced();
log('coerced ' + last + ' ' + conv);
var swapped = 'unchanged';
function swapper() { String.prototype.slice = function () { return 'late'; }; return 1; }
function reads_first(s) { return s.slice(swapper(), give(3)()); }
var realSlice = String.prototype.slice;
for (var i = 0; i < H; i++) { String.prototype.slice = realSlice; swapped = reads_first('abcdef'); }
String.prototype.slice = realSlice;
log('read before arguments ' + swapped + ' ' + 'abcdef'.slice(1, 3));

// 4. texts that are not flat ASCII, at the same sites
var rope = ''; for (var i = 0; i < 9; i++) rope += 'part' + i + '-';
var wide = 'naïve café ☃ snow', astral = 'a😀b😀c', lone = 'x\ud83dy';
var built = ['left', 'right'].join(' and '), repeated = 'ab'.repeat(40), upper = 'MiXed Case'.toUpperCase();
var kinds = [rope, wide, astral, lone, built, repeated, upper, String(12345.678), 'tail'.padStart(12, '.'), page.slice(9, 40)];
function window4(s, a, b) { return s.slice(give(a)(), give(b)()) + '/' + s.substring(give(b)(), give(a)()) + '/' + s.slice(give(-a - 1)()); }
for (var r = 0; r < 40; r++) last = kinds.map(function (s, i) { return window4(s, i % 4, 3 + i); }).join('·');
log('kinds ' + last);
function whole(s) { return [s.slice(give(0)(), give(s.length)()) === s, s.substring(give(0)()) === s, s.slice(give(0)()).length, s.slice(give(5)(), give(5)()), s.slice(give(7)(), give(2)()), s.substring(give(7)(), give(2)())]; }
for (var r = 0; r < H; r++) last = show(kinds.concat(texts).map(whole));
log('whole ' + sum(last) + ' ' + last.slice(0, 96));

// 5. a receiver that is not a primitive string, or a method that is not the built-in, at one site
function at5(r) { return r.slice(give(1)(), give(3)()); }
function sub5(r) { return r.substring(give(1)(), give(3)()); }
var boxed = new String('boxed'), ownSlice = new String('own'); ownSlice.slice = function (a, b) { return 'own:' + a + b; };
var arr5 = ['p', 'q', 'r', 's'], borrowed = ['p', 'q', 'r']; borrowed.slice = String.prototype.slice; borrowed.substring = String.prototype.substring;
var like = { slice: String.prototype.slice, substring: String.prototype.substring, toString: function () { return 'likeness'; } };
var mine = { slice: function (a, b) { return 'mine' + (a + b); }, substring: function () { return 'mine too'; } };
var typed = new Uint8Array([1, 2, 3, 4]), buf = new ArrayBuffer(8);
class Text extends String { slice(a, b) { return '<' + super.slice(a, b) + '>'; } }
var receivers = ['plain', boxed, ownSlice, arr5, borrowed, like, mine, typed, buf, new Text('subclass'), 12345, null, undefined, true, Symbol('s'), 10n, {}, function f(a, b) {}];
for (var r = 0; r < 40; r++) for (var i = 0; i < receivers.length; i++) { try { at5(receivers[i]); } catch (e) {} try { sub5(receivers[i]); } catch (e) {} }
log('receivers slice ' + receivers.map(function (r) { return attempt(function () { var v = at5(r); return v instanceof ArrayBuffer ? 'buffer ' + v.byteLength : v instanceof Uint8Array ? 'bytes ' + Array.from(v) : v; }); }).join(' '));
log('receivers substring ' + receivers.map(function (r) { return attempt(function () { return sub5(r); }); }).join(' '));
function phases(r) { var n = 0; for (var i = 0; i < 400; i++) { var v = r.slice(give(1)(), give(3)()); n += typeof v === 'string' ? v.length : 100; } return n; }
log('phases ' + [phases('plain'), phases(arr5), phases('plain'), phases(mine), phases(boxed), phases(rope), phases('plain')].join());

// 6. String.prototype's methods change under compiled code
function ask(s) { return s.slice(give(1)(), give(4)()) + ',' + s.substring(give(4)(), give(1)()) + ',' + s.slice(give(-2)()); }
function warm() { for (var i = 0; i < H; i++) last = ask('abcdefg'); return last; }
var steps = [warm()];
var realSub = String.prototype.substring;
String.prototype.slice = function (a, b) { return 'patched' + a + b; }; steps.push(warm());
String.prototype.slice = realSlice; steps.push(warm());
String.prototype.substring = function () { return realSub.apply(this, arguments).toUpperCase(); }; steps.push(warm());
String.prototype.substring = realSub; String.prototype.slice = realSub; steps.push(warm());
String.prototype.slice = realSlice; String.prototype.substring = realSlice; steps.push(warm());
String.prototype.substring = realSub; steps.push(warm());
delete String.prototype.slice; steps.push(attempt(warm));
String.prototype.slice = realSlice; steps.push(warm());
Object.defineProperty(String.prototype, 'slice', { get: function () { return function () { return 'getter'; }; }, configurable: true }); steps.push(warm());
Object.defineProperty(String.prototype, 'slice', { value: realSlice, writable: true, configurable: true, enumerable: false }); steps.push(warm());
String.prototype.slice = Array.prototype.slice; steps.push(attempt(function () { for (var i = 0; i < H; i++) last = show('abcdefg'.slice(give(1)(), give(4)())); return last; }));
String.prototype.slice = realSlice; steps.push(warm());
String.prototype.extra = 1; steps.push(warm()); delete String.prototype.extra; steps.push(warm());
log('prototype ' + steps.join(' | '));
var held = String.prototype.slice, heldSub = String.prototype.substring;
function through(f, s) { return f.call(s, give(2)(), give(5)()); }
for (var i = 0; i < H; i++) last = through(held, 'abcdefg') + through(heldSub, 'abcdefg') + through(held, arr5) + through(Array.prototype.slice, 'abcdefg').join('');
log('held ' + last);

// 7. many results kept while many more are made, and results used as keys
var kept = [], seenNames = new Set(), counts = new Map();
var words = 'alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon';
for (var i = 0; i < 6000; i++) {
  var a7 = (i * 7) % words.length, b7 = a7 + 1 + (i % 9);
  var w = words.slice(give(a7)(), give(b7)());
  if (i % 400 === 0) kept.push(w);
  seenNames.add(w); counts.set(w, (counts.get(w) || 0) + 1);
}
log('kept ' + show(kept) + ' ' + seenNames.size + ' ' + counts.get('a') + ' ' + counts.get(words.slice(give(0)(), give(5)())));
var grown = '';
for (var i = 0; i < 400; i++) { grown += words.slice(give(i % 50)(), give(i % 50 + 3)()); if (grown.length > 90) grown = grown.substring(give(30)()); }
log('grown ' + grown);
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn captured_string_slice_answers_as_node() {
    let expected: &[&str] = &[
        r##"tokens 67200 section,h2,/h2,p,em,/em,a,/a,/p,img,br,/section,section,h2"##,
        r##"grid 1320365705,-71674978,1293032260,-529224276 hello world|hello world·|·hello world|hello world·hello worl|·he|he·|·|·h|h·|·|·|·ello world|ello world·|·ello world|ell"##,
        r##"order cdecde abba"##,
        r##"coerced defbc 600"##,
        r##"read before arguments bc bc"##,
        r##"kinds par/par/-·aïv/aïv/ow·�b�/�b�/😀c·//x�y·left an/left an/t·bababab/bababab/ab·XED CAS/XED CAS/ASE·45.678/45.678/.678·........tai/........tai/l·lass="intro/lass="intro/p>"##,
        r##"whole -1596019358 [[true,true,54,"","","rt0-p"],[true,true,17,"","","ïve c"],[true,true,7,"","","\ude00b😀c"],[tru"##,
        r##"receivers slice "la" "ox" "own:13" ["q","r"] ",q" "ik" "mine4" "bytes 2,3" "buffer 2" "<ub>" throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError"##,
        r##"receivers substring "la" "ox" "wn" throws TypeError ",q" "ik" "mine too" throws TypeError throws TypeError "ub" throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError throws TypeError"##,
        r##"phases 800,40000,800,2000,800,800,800"##,
        r##"prototype bcd,bcd,fg | patched14,bcd,patched-2undefined | bcd,bcd,fg | bcd,BCD,fg | bcd,bcd,abcdefg | bcd,,fg | bcd,bcd,fg | throws TypeError | bcd,bcd,fg | getter,bcd,getter | bcd,bcd,fg | "[\"b\",\"c\",\"d\"]" | bcd,bcd,fg | bcd,bcd,fg | bcd,bcd,fg"##,
        r##"held cdecdeq,rcde"##,
        r##"kept ["a","xi om"," eta thet","alph","xi omicr"," et","alpha b","xi"," eta t","a","xi om"," eta thet","alph","xi omicr"," et"] 44 267 undefined"##,
        r##"grown ta a e epepspsisililolonon n z zezetetata a e etetata a t ththehetetata a i ioiototata a k"##,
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
fn captured_string_slice_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("proved by name", "ZIPP_NO_STR_SLICE_DIRECT", "1"),
        ("no captured lane", "ZIPP_NO_CAPTURED_METHOD_LANE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("captured_string_slice_answers")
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
