//! Functional `String.prototype.replace(re, fn)` native callback dispatch
//! (`d3_cb_target` + `open_cb_window`/`run_cb_elem`, zero-copy subject, and
//! 0-capture `ascii_plan`/`pure_literal_finder` span collection) and direct
//! `NativeFn.call(recv, ...args)` dispatch for boot `Array.prototype.*` and
//! `String.prototype.*` methods in `jit_call_with_this_cross`.
//!
//! Expected outputs are Node 24's exact lines, verified across default, eager
//! JIT, no-JIT, no-Tier-O, deopt-every-3, GC-stress, and both off-switches.

const PROGRAM: &str = r##"
function log(s) { console.log(s); }
function attempt(f) { try { return JSON.stringify(f()); } catch (e) { return 'throws ' + (e && e.constructor ? e.constructor.name : typeof e); } }

// 1. html-escaper exact pattern: replace.call(es, ca, pe)
const ca = /[&<>'"]/g;
const esMap = {'&':'&amp;','<':'&lt;','>':'&gt;',"'":'&#39;','"':'&quot;'};
const pe = m => esMap[m];
const { replace } = '';
const escapeHtml = s => replace.call(s, ca, pe);
let hSum = 0;
const hInputs = ['plain-text', 'a & b < c > d', '"hi" & \'bye\'', 'no-special-chars-here', '<<<&&&>>>'];
for (let i = 0; i < 600; i++) hSum += escapeHtml(hInputs[i % 5]).length;
log('escapeHtml ' + hSum + ' ' + hInputs.map(escapeHtml).join('|'));

// 2. camelCaseAttribute pattern (1 capture, D3 callback returning interned 1-char)
const camel = k => k.replace(/[-:]([a-z])/g, (_, c) => c.toUpperCase());
const cInputs = ['data-foo-bar', 'aria-label', 'xml:lang', 'plain', 'a-b-c-d-e-f'];
let cSum = 0;
for (let i = 0; i < 600; i++) cSum += camel(cInputs[i % 5]).length;
log('camel ' + cSum + ' ' + cInputs.map(camel).join('|'));

// 3. Pure literal 0-capture functional replace (global and non-global)
const litG = s => s.replace(/foo/g, (m, off, str) => '[' + m + '@' + off + '/' + str.length + ']');
const lit1 = s => s.replace(/foo/, (m, off) => '(' + m + '@' + off + ')');
let lOut = '';
for (let i = 0; i < 600; i++) lOut = litG('xfooyfooz') + '|' + lit1('xfooyfooz') + '|' + litG('nomatch');
log('literal ' + lOut);

// 4. Multi-capture with optional undefined capture, offset, subject, arguments.length, ...rest
const multi = s => s.replace(/(a)(b)?(c)/g, function(m, g1, g2, g3, off, subj) {
  return g1 + ':' + (g2 === undefined ? 'U' : g2) + ':' + g3 + '@' + off + ':' + (subj === s) + ':' + arguments.length;
});
const multiRest = s => s.replace(/(x)(y)/g, (...a) => a.length + '=' + a.slice(0, 4).join(','));
let mOut = '';
for (let i = 0; i < 600; i++) mOut = multi('ac_abc') + '|' + multiRest('xy_xy');
log('multi ' + mOut);

// 5. Sloppy this, strict this, arrow lexical this
function sloppyCb(m) { return (this === globalThis ? 'G' : 'X') + m; }
function strictCb(m) { 'use strict'; return (this === undefined ? 'U' : 'X') + m; }
const arrowHolder = { tag: 'L', run(s) { return s.replace(/[ab]/g, m => this.tag + m); } };
let tOut = '';
for (let i = 0; i < 600; i++) tOut = 'ab'.replace(/[ab]/g, sloppyCb) + '|' + 'ab'.replace(/[ab]/g, strictCb) + '|' + arrowHolder.run('ab');
log('this ' + tOut);

// 6. Non-string returns, stateful toString, mid-loop D3 deopt (no double invocation!), Symbol throw, non-ASCII output, Cons output
let callLog = [];
function morphCb(m, off) {
  callLog.push(m + '@' + off);
  if (off === 0) return 'S';
  if (off === 2) return 42;
  if (off === 4) return { toString() { callLog.push('ts'); return '\u00e9\u{1F600}'; } };
  return 'A' + m + 'B' + off;
}
let nOut = '';
for (let i = 0; i < 600; i++) {
  callLog = [];
  nOut = 'a_b_c_d'.replace(/[a-d]/g, morphCb);
}
log('nonStr ' + nOut + ' log=' + callLog.join(','));
log('symThrow ' + attempt(() => 'abc'.replace(/b/g, () => Symbol('s'))));

// 7. Callback throwing mid-loop
let thCalls = 0;
function throwOn2(m, off) {
  thCalls++;
  if (off >= 2) throw new RangeError('boom');
  return m.toUpperCase();
}
for (let i = 0; i < 350; i++) {
  try { 'a_b_c'.replace(/[a-c]/g, throwOn2); } catch (e) {}
}
log('throwMid ' + thCalls + ' ' + attempt(() => 'a_b_c'.replace(/[a-c]/g, throwOn2)));

// 8. Nested re-entrant replace inside callback
function outerRep(s) {
  return s.replace(/\[([^\]]+)\]/g, (_, inner) => '<' + inner.replace(/[a-z]/g, c => c.toUpperCase()) + '>');
}
let rOut = '';
for (let i = 0; i < 600; i++) rOut = outerRep('p[ab]q[cd]r');
log('nested ' + rOut);

// 9. Zero-width matches (^, $, \b, a*, (?=x))
let zwOut = '';
for (let i = 0; i < 600; i++) {
  zwOut = [
    'abc'.replace(/^/g, () => '^'),
    'abc'.replace(/$/g, () => '$'),
    'ab cd'.replace(/\b/g, (m, o) => '|' + o),
    'aba'.replace(/a*/g, (m, o) => '(' + m + '@' + o + ')'),
    'axbx'.replace(/(?=x)/g, () => '!'),
  ].join(' ; ');
}
log('zerowidth ' + zwOut);

// 10. RegExp statics ($1, $&, $`, $') and rope subject
let stOut = '';
for (let i = 0; i < 600; i++) {
  const rope = 'pre-' + 'a1' + '-mid-' + 'b2' + '-post';
  const res = rope.replace(/([a-z])(\d)/g, (_, a, b) => a.toUpperCase() + b);
  stOut = res + '|' + RegExp.$1 + '|' + RegExp.$2 + '|' + RegExp.lastMatch + '|' + RegExp.leftContext + '|' + RegExp.rightContext;
}
log('statics ' + stOut);

// 11. Native.call fast paths: String.prototype.*.call & Symbol.replace & non-string receivers
const customRep = { [Symbol.replace](s, r) { return 'SYM:' + s + ':' + r; } };
const split = String.prototype.split;
const sliceStr = String.prototype.slice;
let scOut = '';
for (let i = 0; i < 600; i++) {
  scOut = replace.call('hello', customRep, 'world')
    + '|' + replace.call('a' + 'b' + 'c' + 'd', /b/, () => 'B')
    + '|' + replace.call(12345, /23/, () => 'X')
    + '|' + split.call('a,b,c', ',').join('/')
    + '|' + sliceStr.call('abcdef', 1, 4);
}
log('strCall ' + scOut + '|' + attempt(() => replace.call(null, /a/, 'b')));

// 12. Array.prototype.*.call on plain Array, subclass overriding method, holes, getter, array-like, species
const reduce = Array.prototype.reduce;
const map = Array.prototype.map;
const sliceArr = Array.prototype.slice;
class SubArr extends Array {
  reduce() { return 'SUB_REDUCE'; }
  map() { return 'SUB_MAP'; }
}
class SpecArr extends Array {
  static get [Symbol.species]() { return Array; }
}
const plainA = [1, 2, 3, 4];
const subA = new SubArr(10, 20, 30);
const specA = new SpecArr(2, 3);
const holeA = [1, , 3];
const getA = [1, 2, 3];
Object.defineProperty(getA, 1, { get() { return 20; }, enumerable: true, configurable: true });
const arrLike = { 0: 'x', 1: 'y', length: 2 };
let acOut = '';
for (let i = 0; i < 600; i++) {
  const r1 = reduce.call(plainA, (a, b) => a + b, 0);
  const r2 = reduce.call(subA, (a, b) => a + b, 0);
  const m1 = map.call(subA, x => x + 1);
  const m2 = map.call(specA, x => x * 2);
  const r3 = reduce.call(holeA, (a, b) => a + b, 0);
  const r4 = reduce.call(getA, (a, b) => a + b, 0);
  const r5 = reduce.call(arrLike, (a, b) => a + b, '');
  const sl = sliceArr.call(subA, 1);
  acOut = [r1, r2, m1 instanceof SubArr, m1.join(','), m2 instanceof SpecArr, m2.join(','), r3, r4, r5, sl instanceof SubArr, sl.join(',')].join('|');
}
log('arrCall ' + acOut);

// 13. Patched RegExp.prototype[Symbol.replace] and patched Function.prototype.call
const origSymRep = RegExp.prototype[Symbol.replace];
RegExp.prototype[Symbol.replace] = function(s, r) { return 'PATCHED:' + s; };
const p1 = escapeHtml('a&b');
RegExp.prototype[Symbol.replace] = origSymRep;
const p2 = escapeHtml('a&b');

const origFnCall = Function.prototype.call;
let callPatchedHits = 0;
Function.prototype.call = function(...args) { callPatchedHits++; return origFnCall.apply(this, args); };
const p3 = escapeHtml('a&b');
Function.prototype.call = origFnCall;
log('patched ' + p1 + '|' + p2 + '|' + p3 + '|' + callPatchedHits);
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output
        .iter()
        .flat_map(|l| l.lines().map(str::to_string))
        .collect()
}

#[test]
fn regex_replace_cb_and_native_call_answers_as_node() {
    let expected: &[&str] = &[
        r##"escapeHtml 15240 plain-text|a &amp; b &lt; c &gt; d|&quot;hi&quot; &amp; &#39;bye&#39;|no-special-chars-here|&lt;&lt;&lt;&amp;&amp;&amp;&gt;&gt;&gt;"##,
        r##"camel 4440 dataFooBar|ariaLabel|xmlLang|plain|aBCDEF"##,
        r##"literal x[foo@1/9]y[foo@5/9]z|x(foo@1)yfooz|nomatch"##,
        r##"multi a:U:c@0:true:6_a:b:c@3:true:6|5=xy,x,y,0_5=xy,x,y,3"##,
        r##"this GaGb|UaUb|LaLb"##,
        "nonStr S_42_\u{00e9}\u{1f600}_AdB6 log=a@0,b@2,c@4,ts,d@6",
        r##"symThrow throws TypeError"##,
        r##"throwMid 700 throws RangeError"##,
        r##"nested p<AB>q<CD>r"##,
        r##"zerowidth ^abc ; abc$ ; |0ab|2 |3cd|5 ; (a@0)(@1)b(a@2)(@3) ; a!xb!x"##,
        r##"statics pre-A1-mid-B2-post|b|2|b2|pre-a1-mid-|-post"##,
        r##"strCall SYM:hello:world|aBcd|1X45|a/b/c|bcd|throws TypeError"##,
        r##"arrCall 10|60|true|11,21,31|false|4,6|4|24|xy|true|20,30"##,
        r##"patched PATCHED:a&b|a&amp;b|a&amp;b|1"##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

#[test]
fn regex_replace_cb_and_native_call_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("no_cb_fast", "ZIPP_NO_REGEX_REPLACE_CB_FAST", "1"),
        ("no_call_own", "ZIPP_NO_NATIVE_CALL_OWN_FAST", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("regex_replace_cb_and_native_call_answers_as_node")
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
