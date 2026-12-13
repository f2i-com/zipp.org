//! A for-of or try/finally wrapping a region-owned loop can defer the handler
//! push. A failed guard must restore it before unwinding or resuming.

const SOURCE: &str = r#"
function accumulate(rows, data, out, width) {
    for (const row of rows) {
        const base = row * width;
        for (let i = 0; i < width; i++) {
            out[i] += data[base + i] * 0.5;
        }
    }
}
const data = new Float32Array(64);
for (let i = 0; i < data.length; i++) data[i] = i;
const rows = [0, 1, 2, 3];
const out = new Float32Array(16);
for (let n = 0; n < 500; n++) accumulate(rows, data, out, 16);
accumulate(rows, data, out, 0);
console.log(out[0], out[15]);

let closed = 0, reads = 0;
const custom = {
    [Symbol.iterator]() {
        let i = 0;
        return {
            next() { return {value: i, done: i++ >= 4}; },
            return() { closed++; return {done: true}; }
        };
    }
};
const bad = Array.from(data);
Object.defineProperty(bad, 19, { get() { reads++; throw new Error("stop"); } });
try {
    accumulate(custom, bad, out, 16);
} catch (e) {
    console.log(e.message, closed, reads, out[2], out[3]);
}
accumulate(custom, data, out, 16);
console.log(closed, reads, out[0], out[15]);

let finalizers = 0;
function guarded(data, out, width) {
    try {
        for (let i = 0; i < width; i++) out[i] += data[i] * 0.5;
    } finally {
        finalizers++;
    }
}
const result = new Float32Array(32);
for (let n = 0; n < 300; n++) guarded(data, result, 32);
guarded(data, result, 0);
try {
    guarded(bad, result, 32);
} catch (e) {
    console.log(e.message, finalizers, reads, result[18], result[19]);
}
guarded(data, result, 32);
console.log(finalizers, result[18], result[19]);

// With a pristine iterator, deopt happens inside the indexed loop.
const partial = new Float32Array(16);
reads = 0;
try {
    accumulate(rows, bad, partial, 16);
} catch (e) {
    console.log(e.message, reads, partial[2], partial[3]);
}
accumulate(rows, data, partial, 16);
console.log(reads, partial[2], partial[3]);
"#;

#[test]
fn iterator_close_and_finally_after_region_exit() {
    let run = zipp_vm::run(SOURCE).expect("compile");
    assert!(run.error.is_none(), "{:?}", run.error);
    // Node 24. The getter interrupts the write at index 19. Check both
    // sides of that boundary and ensure cleanup ran exactly once.
    assert_eq!(
        run.output.join("\n"),
        [
            "24000 39000",
            "stop 1 1 26010 27001.5",
            "1 1 24056 39085.5",
            "stop 302 2 2709 2850",
            "303 2718 2859.5",
            "stop 1 10 1.5",
            "1 62 55.5",
        ]
        .join("\n")
    );
}

#[test]
fn iterator_close_and_finally_across_tiers() {
    for flag in [
        "ZIPP_NO_LAZY_TRY",
        "ZIPP_NO_DIRECT_YIELD_ENTRY",
        "ZIPP_NO_TIERC_YIELD_ENTRY",
        "ZIPP_JIT_THRESHOLD",
        "ZIPP_NOJIT",
    ] {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "iterator_close_and_finally_after_region_exit"])
            .env(flag, "1")
            .output()
            .expect("run test child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{flag}\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
