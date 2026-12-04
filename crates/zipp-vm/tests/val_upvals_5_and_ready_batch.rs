//! 5-slot inline immutable value captures (`Upvals::Vals`, `ZIPP_NO_VAL_UPVALS_5`),
//! batched prefetched ready-pool refills (`ZIPP_NO_READY_BATCH_FAST`), and
//! live-heap-scaled nursery floor (`ZIPP_NO_NURSERY_LIVE_SCALE`).
//!
//! Expected outputs are Node 24's exact lines, verified across default, eager
//! JIT, no-JIT, no-Tier-O, deopt-every-3, nursery-verify, GC-stress, and every
//! individual off-switch.

const PROGRAM_CORE: &str = r##"
function log(s) { console.log(s); }

// 1. 4-capture and 5-capture regular closures (css-select style) with young heap captures + GC
function makeAttr5(adapter, name, value, re, next) {
  return function elem(node) {
    const a = adapter.get(node, name);
    return a !== null && a.length >= value.length && re.test(a) && next(node);
  };
}
function makeAttr4(adapter, name, value, next) {
  return function eq(node) {
    return adapter.get(node, name) === value && next(node);
  };
}
const adapter = { get(n, k) { return n[k] ?? null; } };
let sum1 = 0;
for (let i = 0; i < 600; i++) {
  const f5 = makeAttr5(adapter, "cls", "foo", /\bfoo\b/, (n) => n.ok === 1);
  const f4 = makeAttr4(adapter, "id", "x" + (i & 3), (n) => n.ok === 1);
  const node = { cls: i % 2 === 0 ? "bar foo baz" : "bar", id: "x" + (i & 3), ok: 1 };
  if (f5(node)) sum1 += 1;
  if (f4(node)) sum1 += 10;
}
log("c45 " + sum1);

// 2. 5-capture arrow capturing lexical `this` + f64 + heap object + strings (tests [rsp+40] staging)
const box = {
  scale: 2.5,
  make(a, b, c, d, e) {
    return (x) => (this.scale * x) + a + b + c.v + d.length + e;
  }
};
let sum2 = 0;
for (let i = 0; i < 600; i++) {
  const fn = box.make(1.5, i & 7, { v: i & 3 }, "abcd", 10.25);
  sum2 += fn(2);
}
log("arrow5 " + sum2);

// 3. Multi-level ParentUpvalVal forwarding of 5 captures + 6-capture cell fallback
function outer5(a, b, c, d, e, f) {
  function mid() {
    const g5 = () => a + b + c + d + e;
    const g6 = () => a + b + c + d + e + f;
    return g5() * 100 + g6();
  }
  return mid();
}
let sum3 = 0;
for (let i = 0; i < 600; i++) sum3 += outer5(1, 2, 3, 4, 5, 6);
log("nest56 " + sum3);

// 4. 4 immutable + 1 mutable capture (must use cell fallback, not Upvals::Vals)
function mixed5(a, b, c, d) {
  let m = 0;
  const inc = () => { m += a + b + c + d; return m; };
  return [inc(), inc(), m];
}
let r4 = "";
for (let i = 0; i < 500; i++) {
  const res = mixed5(1, 2, 3, 4);
  if (i === 499) r4 = res.join(",");
}
log("mix5 " + r4);
"##;

const PROGRAM_BATCH: &str = r##"
function log(s) { console.log(s); }
function makeAttr4(adapter, name, value, next) {
  return function eq(node) {
    return adapter.get(node, name) === value && next(node);
  };
}
const adapter = { get(n, k) { return n[k] ?? null; } };

// 5. Heavy ready_refill (objects), ready_closures_refill, ready_arrays_refill (with cap-8 array churn)
let retained = [];
let arrSum = 0;
for (let round = 0; round < 20; round++) {
  let tmp = [];
  for (let i = 0; i < 1200; i++) {
    const o = { a: i, b: i + 1, c: i + 2, d: i + 3 };
    const a8 = [i, i + 1, i + 2, i + 3, i + 4, i + 5, i + 6, i + 7];
    const a2 = [i, i + 1];
    const cl = makeAttr4(adapter, "k", "v", () => true);
    arrSum += o.a + a8[7] + a2[1] + (cl({ k: "v" }) ? 1 : 0);
    if (i < 150) tmp.push(o);
  }
  retained.push(tmp);
  if (retained.length > 6) retained.shift();
}
log("batch " + arrSum + " " + retained.length + " " + retained[0].length);

// 6. Live heap >45k objects + churn exercising live-scaled nursery floor
const live = [];
for (let i = 0; i < 46000; i++) live.push({ x: i });
let s = 0;
for (let i = 0; i < 20000; i++) {
  const o = { a: i, b: i + 1 };
  s += o.a + live[i % 46000].x;
}
log("liveScale " + s + " " + live.length);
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
fn val_upvals_5_answers_as_node() {
    let expected: &[&str] = &[
        "c45 6300",
        "arrow5 15450",
        "nest56 912600",
        "mix5 10,20,20",
    ];
    let got = run_ok(PROGRAM_CORE);
    assert_eq!(got, expected);
}

#[test]
fn ready_batch_and_live_scale_answers_as_node() {
    let expected: &[&str] = &[
        "batch 43380000 6 150",
        "liveScale 399980000 46000",
    ];
    let got = run_ok(PROGRAM_BATCH);
    assert_eq!(got, expected);
}

#[test]
fn val_upvals_5_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("nursery_verify", "ZIPP_NURSERY_VERIFY", "1"),
        ("gc_stress", "ZIPP_GC_STRESS", "1"),
        ("no_val5", "ZIPP_NO_VAL_UPVALS_5", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("val_upvals_5_answers_as_node")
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

#[test]
fn ready_batch_and_live_scale_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("nursery_verify", "ZIPP_NURSERY_VERIFY", "1"),
        ("no_batch", "ZIPP_NO_READY_BATCH_FAST", "1"),
        ("no_scale", "ZIPP_NO_NURSERY_LIVE_SCALE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("ready_batch_and_live_scale_answers_as_node")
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
