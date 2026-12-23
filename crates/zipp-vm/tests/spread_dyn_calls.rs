//! Spread calls (`f(...list)`) that compiled code makes itself, and functions
//! with a rest parameter entered natively, whose Array the shared call stub
//! builds (`<stub:spread_dyn>`, `CROSS_DYN_REST_ARRAY`). Lists of every length,
//! with holes, or with an iterator of their own; callees with a rest parameter
//! that is kept, changed, captured or replaced by a small int; `arguments`,
//! `this`, constructors, callees that throw or change the list, and recursion.
//! `EXPECTED` is Node 24's output, and every mode must print it.

const PROGRAM: &str = r##"// Spread calls and rest parameters, each site made hot, compared with Node.
const out = [];
const put = (n, v) => out.push(n + ': ' + v);
const N = 3000;
function hot(name, f) {
  let last;
  const seen = new Map();
  for (let i = 0; i < N; i++) {
    let r;
    try { r = String(f(i)); } catch (e) { r = 'throws ' + e.name + (e instanceof RangeError ? ': ' + e.message : ''); }
    seen.set(r, (seen.get(r) || 0) + 1);
    last = r;
  }
  put(name, last + ' #' + [...seen].slice(0, 6).map(([k, n]) => k + 'x' + n).join('|') + ' of ' + seen.size);
}
// plain callees
function sum3(a, b, c) { return a + b + c; }
hot('plain', (i) => { const x = [i & 3, 2, 3]; return sum3(...x); });
hot('lead', (i) => { const x = [2, i & 3]; return sum3(1, ...x); });
hot('short', (i) => { const x = [1]; return sum3(...x); });
hot('long', (i) => { const x = [1, 2, 3, 4, 5, 6, 7]; return sum3(...x); });
hot('empty', () => { const x = []; return sum3(...x); });
hot('nine', (i) => { const x = [1, 2, 3, 4, 5, 6, 7, 8, 9]; return rest0(...x).length; });
hot('holes', () => { const x = [1, , 3]; return sum3(...x); });
hot('string', () => sum3(...'abc'));
hot('set', () => sum3(...new Set([1, 2, 3])));
hot('two', (i) => { const x = [1], y = [2, i & 1]; return sum3(...x, ...y); });
// rest parameters
function rest0(...r) { return r; }
function rest1(a, ...r) { return a + ':' + r.length + ':' + r.join(); }
function rest2(a, b, ...r) { return [a, b, r.length, Array.isArray(r)].join(); }
hot('rest0', (i) => rest0(1, 2, i & 1).join());
hot('rest0none', () => rest0().length);
hot('rest1', (i) => rest1(1, 2, 3));
hot('rest1few', () => rest1(1));
hot('rest1none', () => rest1());
hot('rest2', (i) => rest2(...[1, 2, 3, 4].slice(0, i % 5)));
const keep = [];
hot('fresh', (i) => { const r = rest0(i, 2); r.push(9); keep[i & 7] = r; return keep[(i + 1) & 7] === r || r.length; });
put('kept', keep.map((k) => k.join('.')).join());
function restSet(...r) { if (r.length === 2) r = 5; return typeof r === 'number' ? r : r.length; }
hot('assign', (i) => restSet(...(i & 1 ? [1, 2] : [1])));
function restInt(...r) { r = r.length; for (let i = 0; i < 3; i++) r += i; return r; }
hot('assignint', (i) => restInt(1, i));
function restClosure(...r) { return () => r.length + r[0]; }
hot('captured', (i) => restClosure(i & 1, 2, 3)());
function restLoop(...r) { let t = 0; for (const x of r) t += x; for (let i = 0; i < r.length; i++) t += r[i]; return t; }
hot('loop', (i) => restLoop(1, 2, i & 3));
function restDef(a = 4, ...r) { return a + r.length; }
hot('default', (i) => restDef(undefined, 1, 2));
function restPat(...[a, b]) { return a + '/' + b; }
hot('pattern', (i) => restPat(i & 1));
function restMut(...r) { r[0] = 'x'; r.length = 1; return r.join() + r.length; }
hot('mutate', (i) => { const x = [1, 2, 3]; return restMut(...x) + x.join(); });
// forwarding
const g3 = (a, b, c) => a + '-' + b + '-' + c;
const fwd = (...a) => g3(...a);
hot('forward', (i) => fwd(i & 1, 2, 3));
hot('forwardfew', (i) => fwd(1));
function fwdApply(...a) { return g3.apply(null, a); }
hot('fwdapply', (i) => fwdApply(1, i & 1, 3));
function fwdApplyThis(...a) { return this.go.apply(this, a); }
hot('fwdapplythis', (i) => fwdApplyThis.call({ go(a, b) { return this.k + a + b; }, k: 7 }, 1, i & 1));
function deco(f) { return function (...a) { return f.call(this, ...a); }; }
const od = { k: 3, m: deco(function (a, b) { return this.k + a + b; }) };
hot('decorate', (i) => od.m(1, i & 1));
// this
function sloppyThis(a) { return typeof this + a; }
function strictThis(a) { 'use strict'; return typeof this + a; }
hot('sloppy', () => sloppyThis(...[1]));
hot('strict', () => strictThis(...[1]));
const om = { k: 5, m(a, b) { return this.k + a + b; }, r(...a) { return this.k + a.length; } };
hot('method', (i) => om.m(...[1, i & 1]));
hot('methodrest', (i) => om.r(...[1, i & 1]));
hot('methodprim', (i) => (5).toFixed(...[i & 1]));
Number.prototype.kind = function (...a) { return typeof this + a.length; };
hot('boxed', (i) => (5).kind(...[1, 2]));
// arguments
function args(a) { return arguments.length + ':' + arguments[1] + ':' + a; }
hot('arguments', (i) => args(...[1, i & 1, 3]));
function argsCount() { return arguments.length; }
hot('argscount', (i) => argsCount(...[1, 2, 3].slice(i & 1)));
function argsRest(...r) { return arguments.length + r.length; }
hot('argsrest', (i) => argsRest(...[1, 2, 3].slice(i & 1)));
// constructors
class A { constructor(...a) { this.n = a.length; this.f = a[0]; } add(...a) { for (const x of a) this.n += x; return this; } get v() { return this.n; } }
class B extends A { constructor(...a) { super(...a, 1); } add(...a) { return super.add(...a); } }
class C extends A { }
hot('ctor', (i) => new A(1, i & 1).v);
hot('ctorspread', (i) => new A(...[4, 5, 6]).add(...[1, i & 1]).v);
hot('derived', (i) => new B(i & 1).add(1, 2).v);
hot('implicit', (i) => new C(1, 2, i).add(1).v);
// throwing, not callable, changing under the call
function thrower(a, ...r) { if (a === 3) throw new RangeError('r' + r.length); return r.length; }
hot('throws', (i) => thrower(...[i & 3, 1, 2]));
hot('notfn', () => { const q = 5; return q(...[1]); });
hot('notiter', () => sum3(...5));
function changes(list, ...r) { list.push(1); return r.length + list.length; }
hot('mutlist', () => { const x = [[], 2, 3]; x[0] = x; return changes(...x) + ':' + x.length; });
let which = sum3;
hot('swap', (i) => { if (i === 2000) which = rest1; if (i === 2400) which = Math.max; if (i === 2700) which = (a, b) => b; return which(...[1, 2, 3]); });
hot('builtin', (i) => Math.max(...[1, 5, i & 7]));
hot('push', () => { const t = []; t.push(...[1, 2, 3]); return t.join(); });
hot('concat', () => 'a'.concat(...['b', 'c']));
hot('bound', (i) => sum3.bind(null, 10)(...[1, 2]));
hot('proxy', (i) => new Proxy(sum3, {})(...[1, 2, 3]));
hot('async', () => typeof (async (...a) => a)(...[1]).then);
hot('gen', () => [...(function* (...a) { yield* a; })(...[1, 2])].join());
// overridden iteration
{
  const own = [1, 2, 3];
  own[Symbol.iterator] = function* () { yield 7; yield 8; yield 9; };
  hot('owniter', () => sum3(...own));
  const sub = new (class extends Array { *[Symbol.iterator]() { yield 4; yield 4; yield 4; } })(1, 2, 3);
  hot('subiter', () => sum3(...sub));
}
// many arguments, wide windows, recursion
const wide = (...a) => a.length ? a[0] + wide(...a.slice(1)) : 0;
hot('recurse', (i) => wide(1, 2, 3, 4, 5, i & 1));
function deep(n, ...r) { return n === 0 ? r.length : deep(n - 1, ...r, n); }
hot('deep', () => deep(12));
hot('many', () => { const x = Array.from({ length: 300 }, (_, i) => i); return rest0(...x).length + rest1(...x).length; });
function overflow(...r) { return overflow(...r); }
{ let r = 0; for (let i = 0; i < 3; i++) { try { overflow(1, 2); } catch (e) { r += e instanceof RangeError; } } put('overflow', r); }
hot('afteroverflow', (i) => rest1(1, i & 1));
// allocation under pressure: rest arrays and what they hold stay alive
function hold(...r) { const t = []; for (let i = 0; i < 20; i++) t.push({ i, s: 'k' + i }); return r[0].v + r[1].v + t.length; }
hot('gc', (i) => hold({ v: 'a' + (i & 1) }, { v: 'b' }));
const chain = (f, ...a) => (...b) => f(...a, ...b);
hot('curry', (i) => chain(g3, 1)(2, i & 1));
Array.prototype[Symbol.iterator] = (function (orig) { return function () { let n = 0; const it = orig.call(this); return { next() { n++; return it.next(); }, [Symbol.iterator]() { return this; } }; }; })(Array.prototype[Symbol.iterator]);
hot('patched', (i) => { const x = [1, 2, i & 1]; return sum3(...x) + rest0(...x).length; });
for (const l of out) console.log(l);
"##;

const EXPECTED: &str = r##"plain: 8 #5x750|6x750|7x750|8x750 of 4
lead: 6 #3x750|4x750|5x750|6x750 of 4
short: NaN #NaNx3000 of 1
long: 6 #6x3000 of 1
empty: NaN #NaNx3000 of 1
nine: 9 #9x3000 of 1
holes: NaN #NaNx3000 of 1
string: abc #abcx3000 of 1
set: 6 #6x3000 of 1
two: 4 #3x1500|4x1500 of 2
rest0: 1,2,1 #1,2,0x1500|1,2,1x1500 of 2
rest0none: 0 #0x3000 of 1
rest1: 1:2:2,3 #1:2:2,3x3000 of 1
rest1few: 1:0: #1:0:x3000 of 1
rest1none: undefined:0: #undefined:0:x3000 of 1
rest2: 1,2,2,true #,,0,truex600|1,,0,truex600|1,2,0,truex600|1,2,1,truex600|1,2,2,truex600 of 5
fresh: 3 #3x3000 of 1
kept: 2992.2.9,2993.2.9,2994.2.9,2995.2.9,2996.2.9,2997.2.9,2998.2.9,2999.2.9
assign: 5 #1x1500|5x1500 of 2
assignint: 5 #5x3000 of 1
captured: 4 #3x1500|4x1500 of 2
loop: 12 #6x750|8x750|10x750|12x750 of 4
default: 6 #6x3000 of 1
pattern: 1/undefined #0/undefinedx1500|1/undefinedx1500 of 2
mutate: x11,2,3 #x11,2,3x3000 of 1
forward: 1-2-3 #0-2-3x1500|1-2-3x1500 of 2
forwardfew: 1-undefined-undefined #1-undefined-undefinedx3000 of 1
fwdapply: 1-1-3 #1-0-3x1500|1-1-3x1500 of 2
fwdapplythis: 9 #8x1500|9x1500 of 2
decorate: 5 #4x1500|5x1500 of 2
sloppy: object1 #object1x3000 of 1
strict: undefined1 #undefined1x3000 of 1
method: 7 #6x1500|7x1500 of 2
methodrest: 7 #7x3000 of 1
methodprim: 5.0 #5x1500|5.0x1500 of 2
boxed: object2 #object2x3000 of 1
arguments: 3:1:1 #3:0:1x1500|3:1:1x1500 of 2
argscount: 2 #3x1500|2x1500 of 2
argsrest: 4 #6x1500|4x1500 of 2
ctor: 2 #2x3000 of 1
ctorspread: 5 #4x1500|5x1500 of 2
derived: 5 #5x3000 of 1
implicit: 4 #4x3000 of 1
throws: throws RangeError: r2 #2x2250|throws RangeError: r2x750 of 2
notfn: throws TypeError #throws TypeErrorx3000 of 1
notiter: throws TypeError #throws TypeErrorx3000 of 1
mutlist: 6:4 #6:4x3000 of 1
swap: 2 #6x2000|1:2:2,3x400|3x300|2x300 of 4
builtin: 7 #5x2250|6x375|7x375 of 3
push: 1,2,3 #1,2,3x3000 of 1
concat: abc #abcx3000 of 1
bound: 13 #13x3000 of 1
proxy: 6 #6x3000 of 1
async: function #functionx3000 of 1
gen: 1,2 #1,2x3000 of 1
owniter: 24 #24x3000 of 1
subiter: 12 #12x3000 of 1
recurse: 16 #15x1500|16x1500 of 2
deep: 12 #12x3000 of 1
many: 1393 #1393x3000 of 1
overflow: 3
afteroverflow: 1:1:1 #1:1:0x1500|1:1:1x1500 of 2
gc: a1b20 #a0b20x1500|a1b20x1500 of 2
curry: 1-2-1 #1-2-0x1500|1-2-1x1500 of 2
patched: 7 #6x1500|7x1500 of 2"##;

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
fn spread_calls_and_rest_arrays_answer_as_node() {
    let out = run(PROGRAM);
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let got: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    for (i, want) in EXPECTED.lines().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(want), "line {i}");
    }
    assert_eq!(got.len(), EXPECTED.lines().count());
}

#[test]
fn spread_calls_and_rest_arrays_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    std::thread::scope(|s| {
        for (name, key, value) in [
            ("eager", "ZIPP_JIT_THRESHOLD", "1"),
            ("nojit", "ZIPP_NOJIT", "1"),
            ("no helper thread", "ZIPP_NO_OPT_THREAD", "1"),
            ("no spread lane", "ZIPP_NO_SPREAD_DYN", "1"),
            ("no rest entry", "ZIPP_NO_REST_ARRAY_ENTRY", "1"),
            ("verify barriers", "ZIPP_NURSERY_VERIFY", "1"),
        ] {
            let exe = &exe;
            s.spawn(move || {
                let out = std::process::Command::new(exe)
                    .args(["spread_calls_and_rest_arrays_answer_as_node", "--exact", "--nocapture"])
                    .env(key, value)
                    .output()
                    .expect("spawn child");
                assert!(
                    out.status.success(),
                    "{name}: {}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
            });
        }
    });
}
