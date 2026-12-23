//! Functions that use `arguments` for its length alone are entered natively
//! by callers that store the count (`Jit::cross_areg`), and the optimizing
//! tier compiles them. The rules around it: every number of arguments, every
//! way of calling, recursion, closures, parameters written, functions that
//! use the object as well, deopts and collections. `EXPECTED` is Node 24's
//! output, and every mode must print it.

const PROGRAM: &str = r##"// Functions that use `arguments` for its length, called in every way and with
// every number of arguments, many times from one place.
const N = 3000;
const say = (k, v) => console.log(k + ': ' + v);
const add = (a, b) => (a | 0) + (b | 0);
function cnt(a, b) { let s = 0; for (let i = 0; i < 2; i++) s += arguments.length; return s * 10 + add(a, b); }
function strict(a) { 'use strict'; if (arguments.length < 1) throw new TypeError('Not enough arguments'); return add(a, arguments.length); }
function none() { return arguments.length; }
function writes(a, b) { a = 7; b = arguments.length; return a * 100 + b; }
function dflt(a, b = arguments.length) { return add(a, b) + arguments.length * 100; }
function big(a) { let s = arguments.length; const v = [a, s, a, s, a, s, a, s]; let [p, q, r, t, u, w, x, y] = v; for (let i = 0; i < 3; i++) { s += add(p, q) + add(r, t) + add(u, w) + add(x, y); p = q; q = r; } return s; }
{ let s = 0; const log = [];
  for (let i = 0; i < N; i++) { s += cnt() + cnt(i) + cnt(i, 1) + cnt(i, 1, 2) + cnt(i, 1, 2, 3) + cnt(i, 1, 2, 3, 4, 5, 6, 7, 8, 9); s += none() + none(1) * 10 + none(1, 2, 3, 4, 5) * 100; s += writes() + writes(1) + writes(1, 2, 3); s += dflt() + dflt(1) + dflt(1, 2) + dflt(1, undefined, 3); s += big(i) + big(i, 1, 2, 3, 4); try { s += strict(i) + strict(); } catch (e) { s += e.message.length; if (i === 0) log.push(e.name + e.message); } }
  say('plain', s + ' ' + log); }
{ class Node_ { constructor(v) { this.v = v; this.n = arguments.length; } data(d) { if (arguments.length < 1) throw new TypeError('no'); this.v += String(d).length; return this; } static make() { return arguments.length; } get size() { return arguments.length + this.v; } set size(x) { this.v = arguments.length + x; } *gen(a) { yield arguments.length; yield a; } async wait(a) { await 0; return arguments.length; } }
  class Kid extends Node_ { constructor(...a) { super(...a); this.k = arguments.length; } data(d) { return arguments.length > 1 ? super.data(d) : super.data(); } }
  let s = 0, e = 0; const waits = [];
  for (let i = 0; i < N; i++) { const o = i & 1 ? new Node_(i, 1, 2) : new Kid(i); s += o.v + o.n + (o.k | 0); try { o.data('ab').data('c', 1); } catch (x) { e++; } s += o.size; o.size = 5; s += o.v + Node_.make() + Node_.make(1, 2); for (const g of o.gen(3, 4, 5)) s += g; if (i % 500 === 0) waits.push(o.wait(1, 2)); }
  Promise.all(waits).then((w) => say('async', w)); say('class', s + ' ' + e); }
{ const o = { f: cnt, g: strict }; const b = cnt.bind(null, 1), b3 = cnt.bind(o, 1, 2, 3); const wide = Array.from({ length: 300 }, (_, i) => i); let s = 0;
  for (let i = 0; i < N; i++) { s += cnt.call(o, i) + cnt.call() + cnt.apply(o, [1, 2, 3]) + cnt.apply(null) + b() + b(2, 3) + b3(4); s += cnt(...[1, 2, 3, 4]) + cnt(i, ...[1]) + o.f() + o.f(1, 2, 3) + o['f'](1); s += Reflect.apply(cnt, null, [1, 2]) + Reflect.construct(function () { this.n = arguments.length; }, [1, 2, 3]).n; if (i % 50 === 0) s += none(...wide) + none.apply(null, wide) + cnt(...wide); }
  s += [1, 2, 3].map(cnt).join('').length + [3, 1, 2].sort(function (a, b) { return arguments.length === 2 ? a - b : 0; })[0] + 'aXbX'.replace(/X/g, none).length; [5, 6].forEach(function () { s += arguments.length; }); s += [1, 2].reduce(cnt) + Array.from({ length: 2 }, none).join('').length + JSON.stringify({ a: 1 }, function (k, v) { s += arguments.length; return v; }).length; say('ways', s); }
{ // recursion, with another count each time; mutual; deep; through a frame that throws
  function rec(n) { return n <= 0 ? arguments.length : arguments.length + (n & 1 ? rec(n - 1) : rec(n - 1, 1, 2)); } function even(n) { return n === 0 ? arguments.length === 1 : odd(n - 1, 1); } function odd(n) { return n === 0 ? arguments.length === 3 : even(n - 1); }
  function deep(n) { return n ? deep(n - 1, n) + arguments.length : 0; } let s = 0; for (let i = 0; i < N; i++) s += rec(i % 20) + (even(i % 9) ? 1 : 0); let e = ''; try { deep(1e6); } catch (x) { e = x.name; } say('recursion', s + ' ' + e + ' ' + deep(500)); }
{ // closures over the count, arrows, nested functions, sloppy `this`, a new callee each time
  function outer(a) { const g = () => arguments.length + add(a, 0); function inner() { return arguments.length; } return g() + inner(1, 2) + (this === undefined ? 1 : 0); }
  const mk = (k) => function (x) { return arguments.length * k + add(x, 0); }; let s = 0; for (let i = 0; i < N; i++) { s += outer(i) + outer() + outer(1, 2, 3); const f = mk(i & 3); s += f(1) + f(1, 2) + f(); } say('closures', s); }
{ // the object itself, once in a while, in functions that also count
  function both(a, b) { if (a === 5) return arguments; if (a === 6) { a = 9; return arguments[0]; } if (a === 7) { arguments.length = 1; return arguments.length; } return arguments.length; } let s = 0, t = ''; for (let i = 0; i < N; i++) { const r = both(i & 7, i, 1); if (typeof r === 'object') { s += r.length + r[1]; t = Object.prototype.toString.call(r) + r.callee.name; } else s += r; } say('object', s + ' ' + t); }
{ // loops long enough to enter compiled code in the middle, deopts, collections
  function loop(a, b) { let s = 0; for (let i = 0; i < 4000; i++) { s += arguments.length; if (i === 3999 && b === 'x') s += b; } return s; } function junk(n) { const keep = []; for (let i = 0; i < n; i++) keep.push([i, arguments.length]); return keep.length + keep[n - 1][1]; }
  let s = ''; for (let i = 0; i < 12; i++) s += loop(1) + ',' + loop(1, 2, 3) + ',' + loop(1, 'x') + ';'; let t = 0; for (let i = 0; i < 60; i++) t += junk(500) + junk(400, 1, 2) + (i % 20 === 19 ? add('3', 4) : 0); say('loops', s + ' ' + t); }
"##;

const EXPECTED: &str = r##"plain: 150610500 TypeErrorNot enough arguments
class: 9051000 1500
ways: 10905169
recursion: 60167 RangeError 999
closures: 4551000
object: 573375 [object Arguments]both
loops: 4000,12000,8000x;4000,12000,8000x;4000,12000,8000x;4000,12000,8000x;4000,12000,8000x;4000,12000,8000x;4000,12000,8000x;4000,12000,8000x;4000,12000,8000x;4000,12000,8000x;4000,12000,8000x;4000,12000,8000x; 54261
async: 2,2,2,2,2,2"##;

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
fn args_count_entry_answer_as_node() {
    let out = run(PROGRAM);
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let got: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    for (i, want) in EXPECTED.lines().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(want), "line {i}");
    }
    assert_eq!(got.len(), EXPECTED.lines().count());
}

#[test]
fn args_count_entry_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no helper thread", "ZIPP_NO_OPT_THREAD", "1"),
        ("frame", "ZIPP_NO_ARGS_COUNT_ENTRY", "1"),
        ("verify barriers", "ZIPP_NURSERY_VERIFY", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["args_count_entry_answer_as_node", "--exact", "--nocapture"])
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
