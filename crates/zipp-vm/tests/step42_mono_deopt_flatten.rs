//! Step 42 (`42D` `ZIPP_NO_OPT_FAST_MONO_DEOPT`, `42E` `ZIPP_NO_FLATTEN_WTF8_FAST`):
//!
//! - `42D`: Evict round-0 single-site Tier O chronic deopters at 16 deopts
//!   instead of `DEOPT_LIMIT` (64). Exercises monomorphic warm-up followed by
//!   >16 polymorphic callback and `SpecI32` double deopts across rounds.
//! - `42E`: Uninitialized 512-slot inline right-child stack (zero per-call
//!   2 KB stack `memset`), ASCII leaf fast copy, and zero-rescan
//!   `JsStr::from_ascii` rope flattening in `Heap::write_wtf8` /
//!   `flatten_cold`. Exercises left-leaning ASCII ropes across 23/64/512/spill
//!   boundaries, right-leaning >512 ropes, mixed ASCII + multi-byte UTF-8,
//!   surrogate-pair seam canonicalization, lone high/low surrogates next to
//!   ASCII leaves, reversed/separated surrogates, and `ZIPP_NO_FLATTEN_BYTE_POOL=1`.
//!
//! Expected output matches Node 24.19.0 across 14 execution modes.

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// 1. 42D: OPT_FAST_MONO_DEOPT
function monoCb(fn, x) { return fn(x) + 1; }
const cb0 = (v) => v + 1;
const cbAlt = [(v) => v * 2, (v) => v - 3, (v) => v ^ 7];
let dSum = 0;
for (let i = 0; i < 320; i++) dSum += monoCb(cb0, i % 19);
for (let i = 0; i < 40; i++) dSum += monoCb(cbAlt[i % 3], i % 13);
for (let i = 0; i < 320; i++) dSum += monoCb(cb0, i % 11);

function monoNum(a, b) { return a + b; }
let nSum = 0;
for (let i = 0; i < 320; i++) nSum += monoNum(i, 5);
for (let i = 0; i < 24; i++) nSum += monoNum(i, 1.5);
for (let i = 0; i < 320; i++) nSum += monoNum(i, 3);
const sRes = monoNum("x", 42) + ":" + monoNum(1.25, 2.75);
log("42D:", dSum, nSum, sRes);

// 2. 42E: FLATTEN_WTF8_FAST
function buildLeftAscii(n) {
  let s = "";
  for (let i = 0; i < n; i++) s += String.fromCharCode(97 + (i % 26));
  return s;
}
function hashStr(s) {
  let h = 2166136261 >>> 0;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619) >>> 0;
  }
  return h;
}
const lens = [0, 1, 23, 24, 30, 64, 65, 80, 300, 511, 512, 513, 650];
const eHashes = lens.map((n) => {
  const s = buildLeftAscii(n);
  return s.length + ":" + hashStr(s);
});
// Right-leaning rope crossing 512
let rRope = "";
for (let i = 0; i < 540; i++) rRope = String.fromCharCode(65 + (i % 26)) + rRope;
// Mixed ASCII + multi-byte UTF-8 across >64 and >520 nodes
let m70 = buildLeftAscii(70) + "é" + buildLeftAscii(20) + "中" + "😀" + "z";
let m540 = buildLeftAscii(525) + "é" + "中" + "😀" + buildLeftAscii(12);
// Surrogate pair seams inside >70 and >520 left-leaning ropes
let pair70 = buildLeftAscii(70) + "\uD83D" + "\uDE00" + "!";
let pair530 = buildLeftAscii(525) + "\uD83D" + "\uDE00" + buildLeftAscii(5);
// Lone high surrogate followed by ASCII leaf (must NOT merge or drop!)
let loneHi = buildLeftAscii(70) + "\uD800" + "abc";
// ASCII leaf followed by lone low surrogate
let loneLo = buildLeftAscii(70) + "abc" + "\uDC00";
// Reversed surrogates & separated surrogates
let revSur = buildLeftAscii(70) + "\uDC00" + "\uD800" + "q";
let sepSur = buildLeftAscii(70) + "\uD83D" + "x" + "\uDE00";
log("42E:", eHashes.join(","), rRope.length, hashStr(rRope),
    m70.length, hashStr(m70), m540.length, hashStr(m540),
    pair70.length, pair70.codePointAt(70), pair530.length, pair530.codePointAt(525),
    loneHi.charCodeAt(70), loneHi.charCodeAt(71), loneHi.charCodeAt(73),
    loneLo.charCodeAt(72), loneLo.charCodeAt(73),
    revSur.charCodeAt(70), revSur.charCodeAt(71),
    sepSur.charCodeAt(70), sepSur.charCodeAt(71), sepSur.charCodeAt(72));
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step42_answers_as_node() {
    let expected: &[&str] = &[
        "42D: 6059 104952 x42:4",
        "42E: 0:2166136261,1:3826002220,23:2270388311,24:926968317,30:3434640486,64:3950371497,65:1855191692,80:2441131261,300:402678385,511:855338061,512:2160813869,513:506706170,650:2995723954 540 2967616413 95 863582005 541 1807313879 73 128512 532 128512 55296 97 99 99 56320 56320 55296 55357 120 56832",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn step42_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    let modes: &[(&str, &[(&str, &str)])] = &[
        ("eager", &[("ZIPP_JIT_THRESHOLD", "1")]),
        ("opt_tier_up1", &[("ZIPP_OPT_TIER_UP", "1")]),
        ("nojit", &[("ZIPP_NOJIT", "1")]),
        ("no_opt", &[("ZIPP_NO_OPT", "1")]),
        ("no_d3", &[("ZIPP_NO_OPT_D3", "1")]),
        ("deopt1", &[("ZIPP_OPT_DEOPT_EVERY", "1")]),
        ("deopt3", &[("ZIPP_OPT_DEOPT_EVERY", "3")]),
        (
            "nursery_shape_verify",
            &[("ZIPP_NURSERY_VERIFY", "1"), ("ZIPP_SHAPE_VERIFY", "1")],
        ),
        ("gc_stress", &[("ZIPP_GC_STRESS", "1")]),
        ("no_flatten_byte_pool", &[("ZIPP_NO_FLATTEN_BYTE_POOL", "1")]),
        ("no_42d", &[("ZIPP_NO_OPT_FAST_MONO_DEOPT", "1")]),
        ("no_42e", &[("ZIPP_NO_FLATTEN_WTF8_FAST", "1")]),
        (
            "all_off",
            &[
                ("ZIPP_NO_OPT_FAST_MONO_DEOPT", "1"),
                ("ZIPP_NO_FLATTEN_WTF8_FAST", "1"),
            ],
        ),
    ];
    for &(name, envs) in modes {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("step42_answers_as_node").arg("--nocapture");
        for &(k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("spawn mode child");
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
