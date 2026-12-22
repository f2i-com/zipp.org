//! Ephemerons through minor collections: the value of a `WeakMap` entry is
//! alive only while its key is, and a key may become reachable after the
//! entry was looked at.
//!
//! A collection looks at each entry once. When the key is not marked yet the
//! value waits (`PendingEphemerons` in `vm/gc.rs`), and is marked when the
//! key is, if it ever is. The waiting values are a plain queue, searched for
//! keys marked since. One that needs more than two searches (a chain of
//! entries) is filed in a table of keys, with the edges of a key chained by
//! index. The minor collector keeps both between runs.
//!
//! Each part below is arranged so that values really do wait in a MINOR
//! collection: the entries and their keys are made, then enough is allocated
//! for a collection to run while they are all still young.
//!
//!   * `reverse`: a chain `k0 -> k1 -> ...` held by `k0` alone, with each
//!     entry recorded before the one that makes its key reachable, so every
//!     value waits for its key;
//!   * `fan`: seven values in seven maps waiting on one key, the entry that
//!     reaches the key recorded last (one key, a chain of edges);
//!   * `nested`: a weak map reachable only as a value, whose own entries are
//!     queued when it is marked;
//!   * `large`: 19,999 keys waiting at once, which is more than the kept
//!     table holds on to, and a small collection after it;
//!   * `dying`: keys that are dropped, whose values go with them;
//!   * `leaf keys`: keys with no references of their own, which the tracer
//!     marks without visiting. As a weak key such an object has to be
//!     visited, or a filed value waiting on it is lost;
//!   * `leaf chain`: the same keys in chains longer than the searches of the
//!     queue, so that the later links are filed ones.
//!
//! A value that should have been marked and was not is freed, its slot is
//! given to the next allocation, and the walk reads something else or stops
//! short. `ZIPP_NURSERY_VERIFY=1`, one of the modes below, runs a full mark
//! beside every minor and stops at the first live object the minor missed.
//! With the marking of waiting values switched off (an early return in
//! `Vm::mark_values_waiting_on`) both tests here fail.
//!
//! The expected lines are Node 24's.

const PROGRAM: &str = r#"
const out = [];
const log = (...a) => out.push(a.join(" "));
let junk;
// Enough allocation for at least one minor collection.
function churn(n) { for (let i = 0; i < n; i++) junk = { i, pad: [i, i + 1], f: () => i }; }
function walk(wm, head) { let n = 0, s = 0, k = head; while (k !== undefined) { n++; s += k.id; k = wm.get(k); } return n + ":" + s; }

// A chain whose every entry is recorded BEFORE the entry that makes its key
// reachable: each value waits for its key.
for (let round = 0; round < 4; round++) {
  const wm = new WeakMap();
  let nodes = [];
  const N = 300 + round * 50;
  for (let i = 0; i < N; i++) nodes.push({ id: i + round });
  for (let i = N - 1; i > 0; i--) wm.set(nodes[i - 1], nodes[i]);
  const head = nodes[0];
  nodes = null;
  churn(40000);
  log("reverse", round, walk(wm, head));
}

// Several values waiting on one key, in several maps; the entry that reaches
// the key is recorded last.
for (let round = 0; round < 4; round++) {
  const maps = [];
  for (let m = 0; m < 7; m++) maps.push(new WeakMap());
  const gate = new WeakMap(), roots = [];
  for (let r = 0; r < 60; r++) {
    const root = { id: r }, k = { id: 1000 + r };
    for (let m = 0; m < 7; m++) maps[m].set(k, { m, r, tag: "t" + m * r + round });
    gate.set(root, k);
    roots.push(root);
  }
  churn(40000);
  let s = 0;
  for (const root of roots) { const k = gate.get(root); for (let m = 0; m < 7; m++) { const v = maps[m].get(k); s += v.m + v.r + v.tag.length + k.id; } }
  log("fan", round, s);
}

// A weak map that is itself reachable only as a value, with entries of its own.
for (let round = 0; round < 4; round++) {
  const outer = new WeakMap(), roots = [];
  for (let r = 0; r < 80; r++) {
    const k = { id: r }, inner = new WeakMap(), ik = { id: -r - round };
    inner.set(ik, { deep: "d" + r });
    inner.set(k, ik);
    outer.set(k, inner);
    if (r % 2 === 0) roots.push(k);
  }
  churn(40000);
  let s = 0;
  for (const k of roots) { const inner = outer.get(k), ik = inner.get(k); s += inner.get(ik).deep.length + ik.id; }
  log("nested", round, roots.length, s);
}

// More waiting keys in one collection than the kept table holds on to, then a
// small one again.
{
  const wm = new WeakMap();
  let nodes = [];
  const N = 20000;
  for (let i = 0; i < N; i++) nodes.push({ id: i });
  for (let i = N - 1; i > 0; i--) wm.set(nodes[i - 1], nodes[i]);
  const head = nodes[0];
  nodes = null;
  churn(40000);
  log("large", walk(wm, head));
  const wm2 = new WeakMap();
  let few = [];
  for (let i = 0; i < 50; i++) few.push({ id: i });
  for (let i = 49; i > 0; i--) wm2.set(few[i - 1], few[i]);
  const head2 = few[0];
  few = null;
  churn(40000);
  log("small after large", walk(wm2, head2), walk(wm, head));
}

// Keys that die: their values go with them, and the maps answer for the rest.
{
  const wm = new WeakMap(), ws = new WeakSet(), keep = [];
  for (let r = 0; r < 3000; r++) {
    const k = { id: r };
    wm.set(k, { v: r, big: [r, r, r] });
    ws.add(k);
    if (r % 9 === 0) keep.push(k);
  }
  churn(40000);
  let s = 0;
  for (const k of keep) s += wm.get(k).v + wm.get(k).big.length + (ws.has(k) ? 1 : 0);
  churn(40000);
  for (const k of keep) s += wm.get(k).big[2];
  log("dying", keep.length, s);
}
// Keys that refer to nothing themselves (functions that capture nothing),
// reached only through another weak value: held in its property, or being it.
for (let round = 0; round < 3; round++) {
  const via = new WeakMap(), payload = new WeakMap(), roots = [];
  for (let r = 0; r < 90; r++) {
    const root = { id: r };
    const k = r % 3 === 0 ? function () { return 7; } : r % 3 === 1 ? () => 8 : new Date(r);
    if (r % 2 === 0) { payload.set(k, { r, deep: ["p" + r + round] }); via.set(root, r % 4 === 0 ? k : { k }); }
    else { via.set(root, r % 4 === 1 ? k : { k }); payload.set(k, { r, deep: ["p" + r + round] }); }
    roots.push(root);
  }
  churn(40000);
  let s = 0, lost = 0;
  for (const root of roots) {
    const v = via.get(root), p = payload.get(typeof v === "object" && !(v instanceof Date) ? v.k : v);
    if (p === undefined || p.r !== root.id || p.deep[0] !== "p" + root.id + round) lost++;
    else s += p.r + p.deep[0].length;
  }
  log("leaf keys", round, lost, s);
}
// Chains of such keys, each reached only through the value of the one before
// it and recorded before that one.
for (let round = 0; round < 3; round++) {
  const wm = new WeakMap(), heads = [];
  for (let c = 0; c < 40; c++) {
    let next;
    for (let i = 11; i >= 0; i--) { const k = function () {}; wm.set(k, { next, id: i }); next = k; }
    heads.push(next);
  }
  churn(40000);
  let s = 0, lost = 0;
  for (let k of heads) {
    while (k !== undefined) { const v = wm.get(k); if (v === undefined) { lost++; break; } s += v.id; k = v.next; }
  }
  log("leaf chain", round, lost, s);
}
console.log(out.join("\n"));
"#;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn ephemeron_minor_answers_as_node() {
    assert_eq!(
        run_ok(PROGRAM),
        [
            "reverse 0 300:44850",
            "reverse 1 350:61425",
            "reverse 2 400:80600",
            "reverse 3 450:102375",
            "fan 0 447788",
            "fan 1 447788",
            "fan 2 447788",
            "fan 3 447788",
            "nested 0 40 -1445",
            "nested 1 40 -1485",
            "nested 2 40 -1525",
            "nested 3 40 -1565",
            "large 20000:199990000",
            "small after large 50:1225 20000:199990000",
            "dying 334 1002334",
            "leaf keys 0 0 4355",
            "leaf keys 1 0 4355",
            "leaf keys 2 0 4355",
            "leaf chain 0 0 2640",
            "leaf chain 1 0 2640",
            "leaf chain 2 0 2640",
        ]
    );
}

/// The same answers with the JIT compiling at once, with no native code, and
/// under the collector's full-mark check. (Not with a collection at every
/// safe point: those are major collections, whose table is built per
/// collection and which `audit_20260912_weak_gc` covers; this program takes
/// two minutes that way.)
#[test]
fn ephemeron_minor_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("verify", "ZIPP_NURSERY_VERIFY", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("ephemeron_minor_answers")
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
