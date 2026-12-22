//! Compiled tail calls run without a frame, a bounded number in a row. The
//! bound is one chain's: calls nested in it have their own, and an endless
//! chain still ends in a RangeError wherever it starts.

fn run_ok(src: &str) -> Vec<String> {
    let src = format!("var log = (...a) => console.log(...a.map(String));\n{src}");
    zipp_vm::run(&src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn trees_of_tail_calls_compute() {
    let src = r##"
"use strict";
function make() {
  function ack(m, n) { if (m === 0) return n + 1; if (n === 0) return ack(m - 1, 1); return ack(m - 1, ack(m, n - 1)); }
  return ack;
}
const ack = make();
let h = 0; for (let i = 0; i < 1000; i++) h ^= ack(2, 8);
log(h + " " + ack(2, 60) + " " + ack(2, 200) + " " + ack(3, 5));
function even(n) { return n === 0 ? true : odd(n - 1); }
function odd(n) { return n === 0 ? false : even(n - 1); }
function both(n) { return n === 0 ? 0 : (even(n), both(n - 1)); }
for (let i = 0; i < 1000; i++) both(4);
log(both(300) + " " + even(1500) + " " + odd(1500));
const and = (p, q) => x => p(x) && q(x), or = (p, q) => x => p(x) || q(x);
const small = x => x < 10, never = x => false;
let chain = small; for (let i = 0; i < 40; i++) chain = i & 1 ? and(chain, small) : or(never, chain);
let yes = 0; for (let i = 0; i < 20000; i++) if (chain(i % 20)) yes++;
log(yes);
"##;
    assert_eq!(run_ok(src), ["0 123 403 253", "0 true false", "10000"]);
}

#[test]
fn an_endless_chain_throws_from_anywhere() {
    let src = r##"
"use strict";
function caught(f) { try { f(); return "returned"; } catch (e) { return e.name; } }
function plain(a) { if (a > 60) return a; return plain(a - 1); }
function helped(a) { if (a > 60) return a; step(a); return helped(a - 1); }
function step(a) { return a > 3 ? step(a - 1) : a; }
function nested(a) { if (a > 60) return a; return 1 + plain(a); }
function ping(a) { if (a > 60) return a; return pong(a - 1); }
function pong(a) { if (a > 60) return a; return ping(a - 1); }
const and = (p, q) => x => p(x) && q(x);
const yes = x => x < 100;
const cyclic = x => and(yes, cyclic)(x);
for (let i = 0; i < 1500; i++) { const a = 61 + (i & 3); plain(a); helped(a); nested(a); ping(a); pong(a); step(20); cyclic(100 + (i & 3)); }
log([plain, helped, nested, ping].map(f => caught(() => f(5))).join());
log(caught(() => cyclic(5)));
log(plain(61) + helped(62) + nested(63) + ping(64) + " " + cyclic(100));
"##;
    assert_eq!(
        run_ok(src),
        ["RangeError,RangeError,RangeError,RangeError", "RangeError", "250 false"]
    );
}

/// Each used to start over from every frame once it was a few thousand calls
/// deep, and took minutes here.
#[test]
fn a_long_chain_costs_by_its_length() {
    let src = r##"
function sum(n, acc) { if (n === 0) return acc; return sum(n - 1, (acc + n) | 0); }
function half(n, acc) { if (n < 1) return acc; return half(n - 1, acc + 0.5); }
function even(n) { return n === 0 ? true : odd(n - 1); }
function odd(n) { return n === 0 ? false : even(n - 1); }
function same(v) { return v; }
function runaway(a, b) { if (a > 60) return b; if (a === 4) return same(b); return runaway(a - 1, a % 7); }
for (let i = 0; i < 300; i++) { sum(50, 0); half(50, 0); even(50); runaway(20, 3); }
let s = 0, h = 0, e = 0, thrown = 0;
for (let i = 0; i < 60; i++) { s = (s + sum(30000 + i, i)) | 0; h += half(20000 + i, 0); e += even(25000 + i); }
for (let i = 0; i < 30; i++) { try { runaway(i + 0.5, 3); } catch (err) { thrown += err instanceof RangeError; } }
log(s + " " + h + " " + e + " " + thrown + " " + runaway(20, 3) + runaway(60, 1) + runaway(61, 2));
"##;
    assert_eq!(run_ok(src), ["1284233984 600885 30 30 552"]);
}

/// As above, for recursion that keeps its frames.
#[test]
fn deep_recursion_costs_by_its_depth() {
    let src = r##"
function count(n) { if (n < 1) return 0.5; return 1 + count(n - 1); }
function same(v) { return v; }
function leafy(n, a) { if (n === 0) return same(a); return leafy(n - 1, same(a)) + 1.5; }
function up(n) { return n === 0 ? 0 : 1 + down(n - 1); }
function down(n) { return n === 0 ? 0 : 1.5 + up(n - 1); }
const tree = { size(node) { return node === null ? 0 : 1 + this.size(node.next); } };
let list = null; for (let i = 0; i < 6000; i++) list = { next: list };
let short = null; for (let i = 0; i < 50; i++) short = { next: short };
for (let i = 0; i < 300; i++) { count(50); leafy(50, 1); up(50); tree.size(short); }
let a = 0, b = 0, c = 0, d = 0, thrown = 0;
for (let i = 0; i < 400; i++) { a += count(3000 + i); b += leafy(4000 + i, 1); c += up(5000 + i); d += tree.size(list); }
for (let i = 0; i < 3; i++) { try { count(1 / 0); } catch (e) { thrown += e instanceof RangeError; } }
log(a + " " + b + " " + c + " " + d + " " + thrown + " " + count(5) + leafy(3, 1) + up(4) + tree.size(short));
"##;
    assert_eq!(run_ok(src), ["1280000 2520100 2599700 2400000 3 5.55.5550"]);
}

/// As above, through closures made for each level.
#[test]
fn deep_recursion_through_new_closures_computes() {
    let src = r##"
const nest = n => () => n < 1 ? 0.5 : 1 + nest(n - 1)();
function level(n) { const next = m => level(m); return n < 1 ? 0 : 1 + next(n - 1); }
const and = (p, q) => x => p(x) && q(x);
let seen = 0;
const yes = x => { seen++; return x < 100; };
const left = n => x => n < 1 ? true : and(left(n - 1), yes)(x);
const right = n => x => n < 1 ? true : and(yes, right(n - 1))(x);
for (let i = 0; i < 1500; i++) { nest(20)(); level(20); left(5)(i & 63); right(5)(i & 63); }
const any = x => x < 1e9, down = x => x < 1 ? true : and(any, down)(x - 1);
for (let i = 0; i < 1500; i++) down(i & 7);
let a = 0, b = 0, c = 0, d = 0; seen = 0;
for (let i = 0; i < 20; i++) { a += nest(3000 + i)(); b += level(3000 + i); c += left(1500 + i)(5) + right(5000 + i)(6); }
for (let i = 0; i < 20; i++) d += down(9000 + i);
log(a + " " + b + " " + c + " " + d + " " + seen);
"##;
    assert_eq!(run_ok(src), ["60200 60190 40 20 130380"]);
}

#[test]
fn returns_and_jumps_through_finally_agree_when_hot() {
    let src = r##"
let fin = 0;
function ret(x) { try { if (x & 1) return x * 3; if (x & 2) return x + 7; } finally { fin++; } return x; }
function nested(x) { let s = x; try { try { s = (s + 1) | 0; if (s & 4) return s; } finally { s ^= 0x55; fin++; } s = (s + 2) | 0; } finally { s = (s * 3) | 0; fin++; } return s; }
function override(x) { try { return x; } finally { fin++; if ((x & 7) === 0) return -x; } }
function loops(n) { let acc = 0; for (let i = 0; i < n; i++) for (let j = 0; j < 16; j++) { try { if (j === (i & 15)) continue; if (j > 12) break; acc = (acc + i * j) | 0; } finally { acc ^= j; fin++; } } return acc; }
function heavy(n) { let t = 0; try { for (let i = 0; i < n; i++) t = (t + i * i) | 0; return t; } finally { fin++; } }
let h = 0;
for (let i = 0; i < 6000; i++) h = (Math.imul(h, 31) + ret(i) + nested(i) + override(i)) | 0;
for (let i = 0; i < 200; i++) h = (Math.imul(h, 31) + loops(20) + heavy(500)) | 0;
log(h + " " + fin);
"##;
    assert_eq!(run_ok(src), ["1103138756 80400"]);
}

#[test]
fn every_mode_agrees() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, var, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("no_jit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("no_register_calls", "ZIPP_NO_OPT_D3", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "7"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["--skip", "every_mode_agrees"])
            .env(var, value)
            .output()
            .expect("spawn mode child");
        assert!(out.status.success(), "{name} mode failed:\n{}", String::from_utf8_lossy(&out.stdout));
    }
}
