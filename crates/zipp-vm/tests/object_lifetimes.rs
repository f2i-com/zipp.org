//! What a program no longer reaches is collected, whatever put it out of
//! reach: a native calling back into the program, a side table keyed by the
//! object, a register no longer read, an activation nothing can resume. And
//! Map and Set give the room of deleted entries back, while every iterator
//! that is on its way keeps its place.
//!
//! The peak of the heap is a process-wide figure, so each program runs alone
//! in a process of its own.

use std::process::Command;

const CHILD_ENV: &str = "ZIPP_OBJECT_LIFETIMES_CHILD";

/// A program, what it prints, and the heap slots it must stay under. Each
/// makes several times that many objects.
const PROGRAMS: &[(&str, &str, &str)] = &[
    (
        "symbols",
        "let s = 0; for (let i = 0; i < 600000; i++) { const k = Symbol(); s += typeof k === 'symbol' ? 1 : 0; } console.log(s);",
        "600000",
    ),
    (
        "assigned prototypes",
        "let s = 0; for (let i = 0; i < 100000; i++) { function F() {} F.prototype = { a: i }; s += new F().a & 1; } console.log(s);",
        "50000",
    ),
    (
        "async generators never started",
        "async function* g() { yield 1; } let s = 0; for (let i = 0; i < 300000; i++) s += typeof g() === 'object' ? 1 : 0; console.log(s);",
        "300000",
    ),
    (
        "async functions never resumed",
        "async function f(i) { const held = { i }; await new Promise(() => {}); return held; }\n\
         let s = 0; for (let i = 0; i < 100000; i++) { f(i); s++; } console.log(s);",
        "100000",
    ),
    (
        "rejections handled late",
        "let s = 0; (async () => { for (let i = 0; i < 100000; i++) { const p = Promise.reject({ i }); p.catch(() => {}); s++; if (i % 50 === 0) await 0; } console.log(s); })();",
        "100000",
    ),
    (
        "a queue built in the function that drains it",
        "function run() { const q = { h: null, t: null }; q.h = q.t = { v: 0, n: null }; let s = 0;\n\
         for (let i = 0; i < 600000; i++) { q.t.n = { v: i, n: null }; q.t = q.t.n; s += q.h.v & 1; q.h = q.h.n; } return s; }\n\
         console.log(run());",
        "299999",
    ),
    (
        "a queue whose tail is written after the next node",
        "function run() { let h = { v: 0, n: null }, t = h, s = 0;\n\
         for (let i = 0; i < 250000; i++) { const p = t; const o = { v: i, n: null }; p.n = o; t = o; s += h.v & 1; h = h.n; } return s; }\n\
         console.log(run());",
        "124999",
    ),
    (
        "a queue in a script's own loop",
        "var h = { v: 0, n: null }, t = h, s = 0;\n\
         for (var i = 0; i < 250000; i++) { t.n = { v: i, n: null }; t = t.n; s += h.v & 1; h = h.n; }\n\
         console.log(s);",
        "124999",
    ),
    (
        "a list walked by a second loop",
        "function run() { let s = 0; for (let k = 0; k < 6; k++) { let h = null; for (let i = 0; i < 20000; i++) h = { v: i, n: h };\n\
         let g; for (let p = h; p; p = p.n) { g = { p: p.v }; s += g.p & 1; } } return s; }\n\
         console.log(run());",
        "60000",
    ),
    (
        "sort",
        "function work() { let g = null; for (let i = 0; i < 300000; i++) g = { a: i, p: [i, i] }; return g; }\n\
         console.log([2, 1].sort((a, b) => { work(); return a - b; }).join());",
        "1,2",
    ),
    (
        "array callbacks",
        "const a = Array.from({ length: 20000 }, (_, i) => i); let g;\n\
         const churn = (x) => { for (let j = 0; j < 20; j++) g = { x, j }; return x; };\n\
         console.log(a.map(churn).length, a.filter(churn).length, a.flatMap(churn).length, a.reduce((s, x) => s + (churn(x) & 1), 0), a.findLast((x) => churn(x) < 0));",
        "20000 19999 20000 10000 undefined",
    ),
    (
        "a spread generator",
        "function* g() { for (let i = 0; i < 400000; i++) { const t = { i, p: [i, i] }; if (t.p[0] % 100000 === 0) yield i; } } console.log([...g()].join());",
        "0,100000,200000,300000",
    ),
    (
        "a reviver and a replacer",
        "let g; const src = JSON.stringify(Array.from({ length: 20000 }, (_, i) => i));\n\
         const v = JSON.parse(src, (k, x) => { for (let j = 0; j < 20; j++) g = [k, x]; return x; });\n\
         const s = JSON.stringify(v, (k, x) => { for (let j = 0; j < 20; j++) g = [k, x]; return x; });\n\
         console.log(v.length, s === src);",
        "20000 true",
    ),
    (
        "replace and join",
        "let g; const work = () => { for (let j = 0; j < 600000; j++) g = { j }; return 'c'; };\n\
         console.log('ab'.replace(/a/y, work), [{ toString: work }, 'x'].join());",
        "cb c,x",
    ),
];

const SLOTS: u64 = 150_000;

fn run(source: &str) -> Vec<String> {
    let out = zipp_vm::run(source).expect("compiles");
    assert_eq!(out.error, None, "after {:#?}", out.output);
    out.output
}

fn in_a_child(case: &str, vars: &[(&str, &str)]) {
    let output = Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", "unreachable_objects_are_collected_child", "--nocapture"])
        .env(CHILD_ENV, case)
        .env_remove("ZIPP_GC_STRESS")
        .env_remove("ZIPP_NOJIT")
        .envs(vars.iter().copied())
        .output()
        .expect("spawn the child");
    assert!(
        output.status.success(),
        "{case} {vars:?}:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn unreachable_objects_are_collected_child() {
    let Ok(case) = std::env::var(CHILD_ENV) else {
        return;
    };
    if case == "map and set" {
        let got = run(include_str!("fixtures/map_set_compaction.js"));
        let want: Vec<&str> = include_str!("fixtures/map_set_compaction.txt").lines().collect();
        assert_eq!(got.len(), want.len());
        for (i, (got, want)) in got.iter().zip(want).enumerate() {
            assert_eq!(got, want, "line {i}");
        }
        return;
    }
    let (_, source, want) = PROGRAMS.iter().find(|p| p.0 == case).expect("a known program");
    assert_eq!(run(source), [*want]);
    let (minors, majors, _, _, _, _, _, peak) = zipp_vm::gc_nursery_stats();
    println!("{case}: {minors} minors, {majors} majors, peak {peak} slots");
    assert!(peak < SLOTS, "{case}: {minors} minors, {majors} majors, peak {peak} slots");
}

#[test]
fn unreachable_objects_are_collected() {
    for (case, ..) in PROGRAMS {
        in_a_child(case, &[]);
        in_a_child(case, &[("ZIPP_NOJIT", "1")]);
    }
}

#[test]
fn map_and_set_compaction_keeps_every_iterators_place() {
    in_a_child("map and set", &[]);
    in_a_child("map and set", &[("ZIPP_NOJIT", "1")]);
    in_a_child("map and set", &[("ZIPP_NURSERY_VERIFY", "1"), ("ZIPP_JIT_THRESHOLD", "1")]);
}

/// Deleted entries do not add up: a Map and a Set of constant size stay the
/// same size however long they are used.
#[test]
fn deleted_entries_give_their_room_back() {
    use zipp_vm::embed::{compile_script, JsValue};

    let mut state = compile_script(
        "const m = new Map(), s = new Set(); for (let i = 0; i < 100; i++) { m.set(i, i); s.add('k' + i); }\n\
         function run(n) { for (let i = 0; i < n; i++) { const k = (i * 7) % 100, v = m.get(k); m.delete(k); m.set(k, v + 1); s.add(i); s.delete(i); }\n\
         return m.size + s.size; }",
    )
    .expect("compiles");
    state.run_init().expect("runs");
    let mut call = |n: i32| {
        let r = state.call_global("run", &[JsValue::Number(n.into())]).expect("runs");
        assert_eq!(r, JsValue::Number(200.0));
        state.heap_bytes()
    };
    let (few, many) = (call(20_000), call(1_000_000));
    assert!(many < few + (1 << 20), "{few} bytes after 20,000 rounds, {many} after 1,000,000");
}
