//! What a native is building, or has read and still needs, survives the
//! collections that user code it calls may run: a typed array filled through
//! `valueOf`, a species or iterator result, an argument kept across an
//! earlier argument's coercion, a comparator's or callback's operands, a
//! spread's half-built list. Each section of the program hands one native a
//! callback that allocates and compares the answer with the plain one; the
//! collector's modes latch per process, so each mode runs in its own.
//!
//! The typed array copies and sorts that no longer convert or call through
//! the general path are checked here too.

use std::process::Command;

const CHILD_ENV: &str = "ZIPP_NATIVE_RESULT_ROOTS_CHILD";

fn run(source: &str) -> Vec<String> {
    let out = zipp_vm::run(source).expect("compiles");
    assert_eq!(out.error, None, "after {:#?}", out.output);
    out.output
}

#[test]
fn natives_keep_what_they_hold_child() {
    let Ok(sizes) = std::env::var(CHILD_ENV) else {
        return;
    };
    let source = format!("{sizes}\n{}", include_str!("fixtures/native_result_roots.js"));
    let lines = run(&source);
    let bad: Vec<_> = lines.iter().filter(|l| !l.ends_with(" ok")).collect();
    assert!(bad.is_empty(), "{bad:#?}");
    assert_eq!(lines.len(), 33);
    if sizes.contains("ROUNDS = 12") {
        assert_eq!(run(include_str!("fixtures/spread_young_elements.js")), ["bad 0"]);
    }
}

#[test]
fn natives_keep_what_they_hold_in_every_mode() {
    let long = "const CHURN = 1500, ROUNDS = 12;";
    let short = "const CHURN = 40, ROUNDS = 2;";
    for (mode, sizes, vars) in [
        ("default", long, &[][..]),
        ("interpreter", long, &[("ZIPP_NOJIT", "1")][..]),
        ("verified", long, &[("ZIPP_NURSERY_VERIFY", "1")][..]),
        ("stress", short, &[("ZIPP_GC_STRESS", "1")][..]),
        ("stress, interpreter", short, &[("ZIPP_GC_STRESS", "1"), ("ZIPP_NOJIT", "1")][..]),
        ("stress, majors", short, &[("ZIPP_GC_STRESS", "1"), ("ZIPP_NO_NURSERY", "1")][..]),
    ] {
        let output = Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "natives_keep_what_they_hold_child", "--nocapture"])
            .env(CHILD_ENV, sizes)
            .env_remove("ZIPP_GC_STRESS")
            .env_remove("ZIPP_NOJIT")
            .env_remove("ZIPP_NO_NURSERY")
            .env_remove("ZIPP_NURSERY_VERIFY")
            .envs(vars.iter().copied())
            .output()
            .expect("spawn the child");
        assert!(
            output.status.success(),
            "{mode}:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// A typed array made from one of the same element type is a copy of its
/// bytes: a NaN keeps its payload. Between types each element is converted.
#[test]
fn a_same_type_copy_keeps_the_bits() {
    let lines = run(
        r#"
        const show = (ta) => Array.from(new Uint32Array(ta.buffer), (x) => x.toString(16)).join();
        const f32 = new Float32Array(new Uint32Array([0x7fa00001, 0xffc12345, 0x80000000, 0x3f800000]).buffer);
        const f64 = new Float64Array(new Uint32Array([1, 0x7ff00000, 0x12345678, 0xfff80000]).buffer);
        console.log(show(new Float32Array(f32)), show(new Float64Array(f64)));
        console.log(show(new Float32Array(f32.subarray(1, 3))), new Float64Array(f32.subarray(2)).join());
        console.log(new Uint8ClampedArray(new Uint8Array([1, 255])).join(), new Uint8Array(new Int8Array([-1, 5])).join(),
          new Int16Array(new Uint32Array([65535, 70000])).join(), new Uint8ClampedArray(new Float64Array([1.5, 2.5, 300, -1, NaN])).join());
        const big = new BigInt64Array([-1n, 5n]);
        console.log(new BigUint64Array(big).join(), new BigInt64Array(big).join());
        try { new Float64Array(big); } catch (e) { console.log(e.name); }
        const src = new Float64Array([1, 2, 3]), copy = new Float64Array(src);
        copy[0] = 9;
        console.log(src.join(), copy.join(), copy.buffer.byteLength, new Float64Array(0).length);
        "#,
    );
    assert_eq!(
        lines,
        [
            "7fa00001,ffc12345,80000000,3f800000 1,7ff00000,12345678,fff80000",
            "ffc12345,80000000 0,1",
            "1,255 255,5 -1,4464 2,2,255,0,0",
            "18446744073709551615,5 -1,5",
            "TypeError",
            "1,2,3 9,2,3 24 0",
        ]
    );
}

/// `sort` with a comparator on a typed array: stable, any comparator result
/// accepted, and as many calls as a merge sort makes.
#[test]
fn typed_array_sort_with_a_comparator() {
    let lines = run(
        r#"
        const a = Uint32Array.from({ length: 20000 }, (_, i) => (i * 7919) % 20011);
        let calls = 0;
        a.sort((x, y) => { calls++; return x - y; });
        let sorted = true;
        for (let i = 1; i < a.length; i++) if (a[i - 1] > a[i]) sorted = false;
        console.log(sorted, calls < 400000);
        console.log(Uint8Array.from([31, 12, 11, 32, 22, 21]).sort((x, y) => (x % 10) - (y % 10)).join());
        console.log(Float64Array.from([3, 1, 2]).sort(() => NaN).join(), Int8Array.from([3, 1, 2]).sort((x, y) => ({ valueOf: () => y - x })).join());
        const t = Int8Array.from([3, 1, 2]);
        try { t.sort(() => { throw new RangeError("stop"); }); } catch (e) { console.log(e.message, t.join()); }
        const own = Int8Array.from([5, 4, 3, 2, 1]);
        own.sort((x, y) => { own.fill(0); return x - y; });
        console.log(own.join(), Int8Array.from([2, 1]).toSorted((x, y) => x - y).join());
        "#,
    );
    assert_eq!(
        lines,
        ["true true", "31,11,21,12,32,22", "3,1,2 3,2,1", "stop 3,1,2", "1,2,3,4,5 1,2"]
    );
}

/// Spread, `from` and the typed array constructor read a built-in iterable at
/// once where nobody can tell; a getter in an element's or a hole's place can,
/// and what it does to the array shows from the next element on.
#[test]
fn lists_are_read_as_the_iterator_reads_them() {
    let lines = run(
        r#"
        const seven = (array, change) => Object.defineProperty(Array.prototype, 1, {
          configurable: true, get() { if (this === array) change(array); return 7; },
        });
        for (const [name, read] of [["spread", (x) => [...x]], ["rest", (x) => { const [...r] = x; return r; }],
          ["arguments", (x) => ((...r) => r)(...x)], ["constructor", (x) => new Uint8Array(x)], ["from", (x) => Uint8Array.from(x)],
          ["array from", (x) => Array.from(x)]]) {
          const shrunk = [1, , 3, 4], grown = [1, , 3], own = [1, 2, 3];
          seven(shrunk, (a) => { a.length = 2; });
          const first = read(shrunk);
          seven(grown, (a) => { a[2] = 8; if (a.length < 4) a.push(9); });
          const second = read(grown);
          delete Array.prototype[1];
          Object.defineProperty(own, 0, { get() { own[1] = 5; return 4; } });
          console.log(name, Array.from(first).join(), Array.from(second).join(), Array.from(read(own)).join());
        }
        const show = (ta) => ta.constructor.name + " " + ta.join();
        console.log(show(Uint8ClampedArray.from([1.5, 300, -1, NaN])), show(Int16Array.from(new Set([70000, 1.9]))), show(Float32Array.from("12 3")));
        console.log(show(Uint8Array.from([1, "2", { valueOf: () => 3 }, null, , true])), show(Uint8Array.from([5, 6], (x, i) => x * 10 + i)),
          show(BigInt64Array.from([1n, -1n])), show(Uint8Array.from.call(Float64Array, [0.5])), show((class Mine extends Uint8Array {}).from([1, 2])));
        for (const f of [() => BigInt64Array.from([1]), () => Uint8Array.from([1n]), () => Uint8Array.from(null)]) {
          try { f(); console.log("no error"); } catch (e) { console.log(e.name); }
        }
        const steps = Object.getPrototypeOf([][Symbol.iterator]()), next = steps.next;
        let count = 0;
        steps.next = function () { count++; return next.call(this); };
        const made = Uint8Array.from([1, 2]);
        steps.next = next;
        console.log(show(made), count);
        "#,
    );
    assert_eq!(
        lines,
        [
            "spread 1,7 1,7,8,9 4,5,3",
            "rest 1,7 1,7,8,9 4,5,3",
            "arguments 1,7 1,7,8,9 4,5,3",
            "constructor 1,7 1,7,8,9 4,5,3",
            "from 1,7 1,7,8,9 4,5,3",
            "array from 1,7 1,7,8,9 4,5,3",
            "Uint8ClampedArray 2,255,0,0 Int16Array 4464,1 Float32Array 1,2,0,3",
            "Uint8Array 1,2,3,0,0,1 Uint8Array 50,61 BigInt64Array 1,-1 Float64Array 0.5 Mine 1,2",
            "TypeError",
            "TypeError",
            "TypeError",
            "Uint8Array 1,2 3",
        ]
    );
}
