//! Builtins that compiled code calls through `call`, `apply` or a bound `call`
//! or `apply` (`engine/native_quick.rs`), and functions bound with no
//! arguments. The rules around them: lists of every kind and length, codes
//! that are not ASCII, receivers of every kind, frozen and exotic arrays, a
//! setter on `Array.prototype`, builtins that call back, throw or see the list
//! change, replaced `call`, `apply` and `add`. `EXPECTED` is Node 24's output,
//! and every mode must print it.

const PROGRAM: &str = r##"// Builtins called through call, apply, a bound call or apply, and bound
// functions, many times from one place.
const N = 2500;
const say = (k, v) => console.log(k + ': ' + v);
const uncurry = Function.prototype.bind.bind(Function.prototype.call);
const pushAll = Function.prototype.apply.bind(Array.prototype.push), push1 = Function.prototype.call.bind(Array.prototype.push), fcc = Function.prototype.apply.bind(String.fromCharCode);
const has = uncurry(Object.prototype.hasOwnProperty), slice = uncurry(Array.prototype.slice), tag = uncurry(Object.prototype.toString);
const tryIt = (f) => { try { return String(f()); } catch (e) { return e.name; } };
const { add, has: shas } = Set.prototype, { get, set, has: mhas } = Map.prototype, { push } = Array.prototype, { fromCharCode } = String;
{ // codes: how many, which, and what they are
  let s = '', n = 0; const u8 = new Uint8Array([104, 105, 33]), u16 = new Uint16Array([0xd83d, 0xde00, 65]), f64 = new Float64Array([65.9, 66]), big = new BigInt64Array([1n]);
  const lists = [[], [65], [104, 101, 108, 108, 111], [200, 65], [0xd83d, 0xde00], [0xd83d], [65.7, '66', true, null], [65, , 67], [-1, 65536 + 65], Array.from({ length: 23 }, (_, i) => 65 + i), Array.from({ length: 24 }, (_, i) => 65 + i), Array.from({ length: 3000 }, (_, i) => 97 + i % 26), { length: 2, 0: 72, 1: 73 }, u8, u16, f64, null, undefined];
  for (let i = 0; i < N; i++) { const l = lists[i % lists.length], a = String.fromCharCode.apply(String, l), b = fcc(null, l), c = fromCharCode.apply(null, l); if (a !== b || a !== c) throw new Error('codes ' + i); n += a.length; if (i < lists.length) s += JSON.stringify(a.slice(0, 40)) + ' '; }
  say('codes', n + ' ' + s); const bad = [1, 'x', big, [Symbol()], [1n], { get length() { throw new RangeError('l'); } }, [{ valueOf() { throw new SyntaxError('v'); } }]]; let t = ''; for (let i = 0; i < 300; i++) { const r = tryIt(() => fromCharCode.apply(null, bad[i % bad.length])); if (i >= 293) t += r + ' '; } say('bad lists', t);
}
{ // push onto arrays of every kind
  let n = 0; const keep = []; for (let i = 0; i < N; i++) { const a = [i]; n += pushAll(a, [1, 2, 3]) + push1(a, i) + push.call(a, i, i) + a.push.apply(a, a) + push.apply(a, null) + push.call(a); n += a.length + a[a.length - 1]; keep.push(a); if (keep.length > 40) keep.length = 0; } say('push', n);
  class Sub extends Array { } const frozen = Object.freeze([1]), fixed = Object.defineProperty([1], 'length', { writable: false }), sealed = Object.seal([1]), sub = new Sub(), odd = Object.assign([1], { x: 1 }), like = { length: 1, 0: 'a' }, sparse = []; sparse[5e6] = 1; const args = (function () { return arguments; })(1, 2);
  const kinds = { frozen, fixed, sealed, sub, odd, like, sparse, args, str: 'ab', num: 5, nul: null, und: undefined, proxy: new Proxy([1], {}) }; for (const k in kinds) { let t = ''; for (let i = 0; i < 40; i++) t = tryIt(() => push.apply(kinds[k], [7, 8])) + tryIt(() => push1(kinds[k], 9)); say(k, t + ' ' + (kinds[k] == null ? '' : kinds[k].length)); }
  let seen = 0; Object.defineProperty(Array.prototype, '3', { set(v) { seen++; }, get() { return 'p'; }, configurable: true }); for (let i = 0; i < 60; i++) { const a = [1, 2]; pushAll(a, [3, 4]); n += a.length; } delete Array.prototype[3]; say('setter on the prototype', seen + ' ' + n); }
{ // sets and maps, theirs and others'
  let n = 0; const st = new Set(), mp = new Map(), ws = new WeakSet(); class Tokens extends Set { constructor(t) { super(); for (const x of t) add.call(this, x); } add(x) { n += 1000; return super.add(x); } toString() { return [...this].join(' '); } }
  for (let i = 0; i < N; i++) { n += add.call(st, 'k' + (i % 50)).size + (shas.call(st, 'k7') ? 1 : 0) + (shas.call(st, i) ? 1 : 0) + set.call(mp, i % 40, i).size + (get.call(mp, i % 60) | 0) + (mhas.call(mp, 3) ? 1 : 0); const t = new Tokens(['a', 'b', 'a']); t.add('c'); n += String(t).length + t.size; add.call(st, -0); add.call(st); set.call(mp); }
  say('collections', n + ' ' + st.size + ' ' + mp.size + ' ' + Object.is([...st].find((x) => x === 0), 0) + ' ' + st.has(undefined)); let t = ''; const others = [mp, ws, {}, null, 1, 'x', [], new Proxy(st, {})]; for (let i = 0; i < 400; i++) { const r = tryIt(() => add.call(others[i % 8], ws)) + tryIt(() => get.call(others[i % 8] === mp ? st : others[i % 8], 1)); if (i >= 392) t += r + ' '; } say('wrong receivers', t); }
{ // builtins that call back, throw, or see the list change
  let n = 0; const map = uncurry(Array.prototype.map), join = Function.prototype.apply.bind(Array.prototype.concat); for (let i = 0; i < N; i++) { n += map([1, 2, 3], (x) => x * i).length + join([], [[1], [2, 3], 4]).length + slice([1, 2, 3], 1).length + (has({ a: 1 }, i & 1 ? 'a' : 'b') ? 1 : 0) + tag([]).length + Math.max.apply(null, [i, 5, 9]) + Math.max.call(null, 1, 2) + (Math.min.apply(Math, []) === Infinity ? 1 : 0); } say('others', n);
  const l = [1, 2, 3, 4]; const cb = Function.prototype.apply.bind(Array.prototype.splice); for (let i = 0; i < 500; i++) { cb(l, [0, 2, i, { valueOf() { return 1; } }]); n += l.length; } say('splice', n + ' ' + l.length); let e = ''; for (let i = 0; i < 90; i++) e = tryIt(() => pushAll(null, [1])) + tryIt(() => slice(undefined)) + tryIt(() => map([1], null)) + tryIt(() => uncurry(5)); say('throws', e); }
{ // functions of the program, bound
  const o = { k: 3, f(a, b) { return this.k + a + (b === undefined ? 100 : b); } }; const f = o.f.bind(o), g = o.f.bind(o, 1), h = f.bind({ k: 50 }), st = function () { 'use strict'; return typeof this; }, sl = function () { return typeof this; }, arrow = ((x) => x + o.k).bind({ k: 9 }), arr = function () { return this.length; }.bind([1, 2, 3]); const ctor = function (x) { this.x = x; }.bind({ q: 1 }), gen = function* (x) { yield this.k; yield x; }.bind(o), asy = async function (x) { return this.k + x; }.bind(o), thrower = function () { throw new TypeError(this.k); }.bind(o), nargs = function () { return arguments.length * 10 + this.k; }.bind(o); class C { constructor() { this.v = 1; this.m = this.m.bind(this); } m(x) { return this.v + x; } } const c = new C(), m = c.m, BC = C.bind(null);
  let n = 0; for (let i = 0; i < N; i++) { n += f(i) + f(i, 1) + g(i) + h(1, 2) + arrow(i) + arr() + new ctor(i).x + m(i) + nargs() + nargs(1, 2, 3); for (const x of gen(2)) n += x; n += st.bind(5)().length + st.bind('s')().length + sl.bind(5)().length + sl.bind(undefined)().length + st.bind(null)().length; } say('bound', n + ' ' + tryIt(() => thrower()) + ' ' + tryIt(() => BC()) + ' ' + tryIt(() => new BC().v)); const deep = function d(k) { return k ? this.d(k - 1) + 1 : 0; }, od = {}; od.d = deep.bind(od); const od_ = od.d; for (let i = 0; i < 200; i++) n += od_(i); say('deep', n + ' ' + tryIt(() => od_(1e6))); Promise.resolve(asy(4)).then((v) => say('async', v)); }
{ // replaced while hot
  const o = { p: push }; let n = 0; const real = Function.prototype.apply; for (let i = 0; i < 900; i++) { if (i === 600) Function.prototype.apply = function (t, l) { return -l.length; }; const a = [1]; n += o.p.apply(a, [1, 2]) + pushAll(a, [5]); } Function.prototype.apply = real; say('replaced apply', n); o.p.call = () => 7; n = 0; for (let i = 0; i < 300; i++) n += o.p.call([], 1); delete o.p.call; say('own call', n); const orig = Set.prototype.add; for (let i = 0; i < 400; i++) { if (i === 200) Set.prototype.add = function () { return { size: 0 }; }; n += add.call(new Set(), i).size + new Set().add(1).size; } Set.prototype.add = orig; say('replaced add', n); }
"##;

const EXPECTED: &str = r##"codes: 427703 "" "A" "hello" "ÈA" "😀" "\ud83d" "AB\u0001\u0000" "A\u0000C" "￿A" "ABCDEFGHIJKLMNOPQRSTUVW" "ABCDEFGHIJKLMNOPQRSTUVWX" "abcdefghijklmnopqrstuvwxyzabcdefghijklmn" "HI" "hi!" "😀A" "AB" "" "" 
bad lists: SyntaxError TypeError TypeError TypeError TypeError TypeError RangeError 
push: 3303750
frozen: TypeErrorTypeError 1
fixed: TypeErrorTypeError 1
sealed: TypeErrorTypeError 1
sub: 119120 120
odd: 120121 121
like: 120121 121
sparse: 50001205000121 5000121
args: 121122 122
str: TypeErrorTypeError 2
num: 21 undefined
nul: TypeErrorTypeError 
und: TypeErrorTypeError 
proxy: 120121 121
setter on the prototype: 60 3303990
collections: 4837842 52 41 true true
wrong receivers: TypeErrorTypeError TypeErrorTypeError TypeErrorTypeError TypeErrorTypeError TypeErrorTypeError TypeErrorTypeError TypeErrorTypeError TypeErrorTypeError 
others: 3190045
splice: 3192045 4
throws: TypeErrorTypeErrorTypeErrorfunction () { [native code] }
bound: 19230000 TypeError TypeError 1
deep: 19249900 RangeError
replaced apply: 4200
own call: 2100
replaced add: 2700
async: 7"##;

/// `program`'s outcome on a thread that declares its stack, as a host whose
/// programs may recurse without end must (`set_native_stack_bytes`).
fn run(program: &'static str) -> zipp_vm::Outcome {
    const STACK: usize = 64 << 20;
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            zipp_vm::set_native_stack_bytes(STACK);
            zipp_vm::run(program).expect("source compiles")
        })
        .expect("thread")
        .join()
        .expect("no panic")
}

#[test]
fn native_quick_calls_answer_as_node() {
    let out = run(PROGRAM);
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let got: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    for (i, want) in EXPECTED.lines().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(want), "line {i}");
    }
    assert_eq!(got.len(), EXPECTED.lines().count());
}

#[test]
fn native_quick_calls_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no helper thread", "ZIPP_NO_OPT_THREAD", "1"),
        ("general", "ZIPP_NO_NATIVE_QUICK", "1"),
        ("verify barriers", "ZIPP_NURSERY_VERIFY", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["native_quick_calls_answer_as_node", "--exact", "--nocapture"])
            .env(key, value)
            .output()
            .expect("spawn child");
        assert!(
            out.status.success(),
            "{name}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
