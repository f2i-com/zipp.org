//! A callee inlined in part (`codegen::opt::build::partial_inline_cold`): its
//! pure hot path runs in the caller's compiled code, and an edge into a block
//! that stores, calls or throws goes to the site's ordinary call, which runs
//! the callee from its first op. With Node 24's answers, one line a scenario:
//!
//!   a step that mostly does nothing   a tokenizer's state method: a store and
//!                    a call for one character in sixteen
//!   a value from either path          the hot path returns an element, the
//!                    cold one counts and calls
//!   a path that throws                caught by the caller of the caller
//!   the receiver changes shape        a property added, another deleted,
//!                    while the loop is compiled
//!   the method is replaced            on the prototype, then on the instance
//!   several receivers                 two classes, then an object literal
//!   a read before the branch, a write after it   the call runs the read again
//!   a helper inside the hot path      a function inlined whole in the part
//!   argument counts                   fewer and more than the parameters
//!   a read that becomes a getter      the getter runs once a call
//!   a plain function                  no receiver; the cold path calls a
//!                    helper that writes a captured variable
//!   the cold path moves the loop      it writes what the caller's loop reads
//!   a captured variable               read on the hot path, written on the
//!                    cold one
//!   a sloppy this                     the global object, and a receiver
//!   a write, then another branch      a captured variable written before a
//!                    further branch to a store: written once, by the call
//!
//! The modes: as compiled, the JIT compiling at once, no native code, no
//! Tier O, leaving compiled code at every third guard, and the switch
//! `ZIPP_NO_OPT_PARTIAL_INLINE`. (A collection at every safe point agrees
//! too, in fifteen seconds: checked by hand, not here.)

const MAIN: &str = r##"
// A callee inlined in part: its pure hot path runs in the caller's compiled
// code, and a path that stores, calls or throws takes the ordinary call.
// One line a scenario. Each loop is in a function called eight times, so
// that the function is compiled whole with its calls inlined.
const lines = [];
const say = (name, ...vals) => lines.push(name + ': ' + vals.join(' | '));
const ROUNDS = 8;
const PER = 15000;

// 1. A tokenizer's step: nothing to do for most characters, a store and a
//    call for one in sixteen, another call for one in sixty-four.
{
  class Tok {
    constructor(cb) { this.cb = cb; this.state = 1; this.i = 0; this.start = 0; this.flag = true; this.ents = 0; }
    text(c) {
      if (c === 60 || (!this.flag && this.skip(60))) {
        if (this.i > this.start) this.cb.ontext(this.start, this.i);
        this.state = 2;
        this.start = this.i;
      } else if (this.flag && c === 38) {
        this.ent();
      }
    }
    tag(c) {
      if (c === 62) { this.state = 1; this.start = this.i + 1; }
    }
    skip() { return false; }
    ent() { this.ents++; }
    run(s) {
      for (; this.i < s.length; this.i++) {
        const c = s.charCodeAt(this.i);
        switch (this.state) {
          case 1: this.text(c); break;
          case 2: this.tag(c); break;
        }
      }
    }
  }
  let doc = '';
  for (let k = 0; k < 400; k++) doc += 'some text here &amp; more <b class="x">bold</b> tail ';
  let texts = 0, span = 0;
  const cb = { ontext(a, b) { texts++; span += b - a; } };
  let ents = 0;
  for (let r = 0; r < 12; r++) {
    const t = new Tok(cb);
    t.run(doc);
    ents += t.ents;
  }
  say('a step that mostly does nothing', texts, span, ents);
}

// 2. The hot path returns a value; the cold one stores and calls.
{
  class Table {
    constructor() { this.arr = [3, 1, 4, 1, 5, 9, 2, 6]; this.misses = 0; }
    slow(k) { return -k; }
    get(k) {
      if (k < 0) { this.misses++; return this.slow(k); }
      return this.arr[k & 7];
    }
  }
  const t = new Table();
  let sum = 0, i = 0;
  function drive() { for (let j = 0; j < PER; j++, i++) sum += t.get(i % 97 === 0 ? -i : i); }
  for (let r = 0; r < ROUNDS; r++) drive();
  say('a value from either path', sum, t.misses);
}

// 3. The cold path throws.
{
  class Lim {
    constructor() { this.limit = 1000; }
    check(x) {
      if (x > this.limit) throw new RangeError('too big ' + x);
      return x * 2;
    }
  }
  const l = new Lim();
  let sum = 0, caught = 0, last = '', i = 0;
  function once(x) { try { return l.check(x); } catch (e) { caught++; last = e.message; return 0; } }
  function drive() { for (let j = 0; j < PER; j++, i++) sum += once(i % 1031); }
  for (let r = 0; r < ROUNDS; r++) drive();
  say('a path that throws', sum, caught, last);
}

// 4. The receiver takes another shape while the loop is hot.
{
  class P { constructor() { this.a = 1; this.b = 2; this.n = 0; } f(x) { if (x === 7) { this.n++; return this.a || 0; } return this.b + x; } }
  const p = new P();
  let sum = 0, i = 0;
  function drive() {
    for (let j = 0; j < PER; j++, i++) {
      if (i === 70000) p.extra = 5;
      if (i === 90000) delete p.a;
      sum += p.f(i & 15);
    }
  }
  for (let r = 0; r < ROUNDS; r++) drive();
  say('the receiver changes shape', sum, p.n);
}

// 5. The method is replaced while the loop is hot.
{
  class Q { constructor() { this.k = 3; this.n = 0; } g(x) { if (x > 250) { this.n++; return 0; } return x + this.k; } }
  const q = new Q();
  let sum = 0, i = 0;
  function drive() {
    for (let j = 0; j < PER; j++, i++) {
      if (i === 60000) Q.prototype.g = function (x) { return x - this.k; };
      if (i === 80000) q.g = function (x) { this.n += 2; return 1; };
      sum += q.g(i & 255);
    }
  }
  for (let r = 0; r < ROUNDS; r++) drive();
  say('the method is replaced', sum, q.n);
}

// 6. Two classes through one call site, then a third kind of receiver.
{
  class A { constructor() { this.v = 1; this.n = 0; } h(x) { if (x === 3) { this.n++; return -1; } return this.v + x; } }
  class B { constructor() { this.w = 10; this.v = 2; this.n = 0; } h(x) { if (x === 4) { this.n += 2; return -2; } return this.v * x; } }
  const a = new A(), b = new B();
  const odd = { v: 100, n: 0, h(x) { return this.v - x; } };
  let sum = 0, i = 0;
  function drive() {
    for (let j = 0; j < PER; j++, i++) {
      const o = i > 100000 && i % 3 === 0 ? odd : i & 1 ? a : b;
      sum += o.h(i & 7);
    }
  }
  for (let r = 0; r < ROUNDS; r++) drive();
  say('several receivers', sum, a.n, b.n);
}

// 7. The cold path writes what the hot path read before the branch.
{
  const o = { v: 0, writes: 0 };
  function f(o, x) {
    const a = o.v;
    if (x & 1023) return a + x;
    o.v = a + 1;
    o.writes++;
    return o.v;
  }
  let sum = 0, i = 0;
  function drive() { for (let j = 0; j < PER; j++, i++) sum += f(o, i); }
  for (let r = 0; r < ROUNDS; r++) drive();
  say('a read before the branch, a write after it', sum, o.v, o.writes);
}

// 8. A helper inlined whole inside the hot path.
{
  function isWs(c) { return c === 32 || c === 10 || c === 9 || c === 12 || c === 13; }
  class S {
    constructor() { this.words = 0; this.inWord = false; this.len = 0; }
    step(c) {
      if (isWs(c)) {
        if (this.inWord) { this.words++; this.inWord = false; }
      } else if (!this.inWord) {
        this.inWord = true;
      }
    }
  }
  const s = new S();
  const text = 'the quick brown fox\tjumps over\nthe lazy dog ';
  function drive() { for (let r = 0; r < 500; r++) for (let i = 0; i < text.length; i++) s.step(text.charCodeAt(i)); }
  for (let r = 0; r < ROUNDS; r++) drive();
  say('a helper inside the hot path', s.words, s.inWord);
}

// 9. Fewer and more arguments than parameters.
{
  class R { constructor() { this.n = 0; } m(a, b) { if (b === undefined) { this.n++; return a; } return a + b; } }
  const r = new R();
  let sum = 0, i = 0;
  function drive() {
    for (let j = 0; j < PER; j++, i++) sum += i % 50 === 0 ? r.m(i) : i % 7 === 0 ? r.m(i, 1, 2, 3) : r.m(i, 2);
  }
  for (let k = 0; k < ROUNDS; k++) drive();
  say('argument counts', sum, r.n);
}

// 10. A property the hot path reads becomes an accessor: it runs once a call.
{
  class G { constructor() { this.x = 1; this.n = 0; } m(k) { if (k === 9) { this.n++; return 0; } return this.x + k; } }
  const g = new G();
  let sum = 0, gets = 0, i = 0;
  function drive() {
    for (let j = 0; j < PER; j++, i++) {
      if (i === 100000) Object.defineProperty(g, 'x', { get() { gets++; return 5; }, configurable: true });
      sum += g.m(i % 10);
    }
  }
  for (let r = 0; r < ROUNDS; r++) drive();
  say('a read that becomes a getter', sum, g.n, gets);
}

// 11. A plain function whose cold path calls a helper that stores.
{
  let seen = 0;
  function note(v) { seen += v; }
  function pick(a, b) {
    if (a > b) { note(a - b); return b; }
    return a;
  }
  let sum = 0, i = 0;
  function drive() { for (let j = 0; j < PER; j++, i++) sum += pick(i & 31, 28); }
  for (let r = 0; r < ROUNDS; r++) drive();
  say('a plain function', sum, seen);
}

// 12. The callee's cold path changes the caller's loop state through `this`.
{
  class W {
    constructor() { this.i = 0; this.out = 0; this.skips = 0; }
    eat(c) {
      if (c === 35) { this.i += 2; this.skips++; }
    }
    run(s) {
      for (; this.i < s.length; this.i++) {
        const c = s.charCodeAt(this.i);
        this.eat(c);
        this.out += c;
      }
    }
  }
  let doc = '';
  for (let k = 0; k < 3000; k++) doc += 'abc#xyzdef';
  let out = 0, skips = 0;
  for (let r = 0; r < 6; r++) { const w = new W(); w.run(doc); out += w.out; skips += w.skips; }
  say('the cold path moves the loop', out, skips);
}

// 13. The hot path reads a captured variable the cold path writes.
{
  let level = 0, bumps = 0;
  function gate(x) {
    if (x > level + 40) { level += 8; bumps++; return -1; }
    return x - level;
  }
  let sum = 0, i = 0;
  function drive() { for (let j = 0; j < PER; j++, i++) sum += gate(i % 4096 >> 4); }
  for (let r = 0; r < ROUNDS; r++) drive();
  say('a captured variable', sum, level, bumps);
}

// 14. A sloppy function that reads `this` on its hot path, called with no
//     receiver (the global object) and with one.
{
  globalThis.base = 5;
  let hits = 0;
  function sl(x) {
    if (x === 3) { hits++; return 0; }
    return this.base + x;
  }
  const holder = { base: 100, sl };
  let sum = 0, i = 0;
  function drive() { for (let j = 0; j < PER; j++, i++) sum += i % 11 === 0 ? holder.sl(i & 7) : sl(i & 7); }
  for (let r = 0; r < ROUNDS; r++) drive();
  say('a sloppy this', sum, hits);
}

// 15. A write to a captured variable, then a further branch to a store: the
//     write is done once, by the call.
{
  let count = 0;
  const other = { v: 0 };
  function g(x) {
    if (x > 20) {
      count++;
      if (x > 28) other.v++;
      return -1;
    }
    return x;
  }
  let sum = 0, i = 0;
  function drive() { for (let j = 0; j < PER; j++, i++) sum += g(i & 31); }
  for (let r = 0; r < ROUNDS; r++) drive();
  say('a write, then another branch', sum, count, other.v);
}

// A class check proves method identity only until a possible mutation.
{
  class Reader {
    get active() { return this.i >= 0; }
    value(n) { if (n < 0) throw n; return n + this.i; }
    read(change) {
      if (!this.active) return -1;
      if (change) change(this);
      return this.value(10);
    }
  }
  const reader = new Reader();
  reader.i = 1;
  function noop() {}
  for (let i = 0; i < 1500; i++) {
    if (reader.read(i & 1 ? noop : null) !== 11) throw Error("warm read");
  }
  const own = reader.read(o => { o.value = () => 21; });
  delete reader.value;
  const proto = reader.read(() => { Reader.prototype.value = () => 31; });
  say('class dispatch', own, proto, reader.read(null));
}
console.log(lines.join('\n'));
"##;

fn run_lines() -> Vec<String> {
    let out = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || zipp_vm::run(MAIN))
        .expect("spawn")
        .join()
        .expect("join")
        .expect("the script compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn partial_inline_answers() {
    let expected: &[&str] = &[
        r##"a step that mostly does nothing: 9600 | 172728 | 4800"##,
        r##"a value from either path: 74733397 | 1237"##,
        r##"a path that throws: 116278812 | 3480 | too big 1030"##,
        r##"the receiver changes shape: 1078125 | 7500"##,
        r##"the method is replaced: 10052288 | 81170"##,
        r##"several receivers: 1054102 | 14167 | 28334"##,
        r##"a read before the branch, a write after it: 7199962656 | 118 | 118"##,
        r##"a helper inside the hot path: 36000 | false"##,
        r##"argument counts: 7200158400 | 2400"##,
        r##"a read that becomes a getter: 612000 | 12000 | 18000"##,
        r##"a plain function: 1837500 | 22500"##,
        r##"the cold path moves the loop: 13572000 | 18000"##,
        r##"a captured variable: -10229238 | 216 | 27"##,
        r##"a sloppy this: 1806870 | 15000"##,
        r##"a write, then another branch: 746250 | 41250 | 11250"##,
        r##"class dispatch: 21 | 31 | 31"##,
    ];
    let got = run_lines();
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

// The inlined addition returns a tagged string. Its value is still live
// after the branch, where both predecessors must feed a tagged phi.
#[test]
fn inline_string_result_survives_a_branch() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function append(a, b) { return a + b; }
        function check(i) {
            const value = append("a", "z");
            if ((i & 1) === 0) i++;
            if (value !== "az") throw Error(i);
            return i;
        }
        let n = 0;
        for (let i = 0; i < 10000; ++i) n += check(i);
        console.log(n);
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.errput);
    assert_eq!(out.output.join("\n").trim(), "50000000");
}

#[test]
fn partial_inline_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no opt", "ZIPP_NO_OPT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("switch off", "ZIPP_NO_OPT_PARTIAL_INLINE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("partial_inline_answers")
            .arg("--exact")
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
