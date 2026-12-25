//! `const [a, b] = text.match(re)`, `re.exec(text)` and `matchAll` results that
//! are only taken apart: the optimizing tier makes no match array for them.
//! Captures that took no part, more names than captures, defaults, a rest,
//! `index`, `input` and `length` read besides, a result that is kept after all,
//! `/g` and `/y`, another match or a call in between, and a changed
//! `Array.prototype[Symbol.iterator]`, array iterator `next`, `RegExp.prototype.exec`
//! or element on a prototype.
//!
//! The script runs in every mode of the engine and must print what Node 24
//! prints (match_destructure.expected).

const SRC: &str = include_str!("match_destructure.js");
const EXPECTED: &str = include_str!("match_destructure.expected");
const CHILD: &str = "ZIPP_MATCH_DESTRUCTURE_CHILD";

/// `src` on a thread that declares its stack: a debug build's frames are large.
fn run(src: &str) -> zipp_vm::Outcome {
    const STACK: usize = 256 << 20;
    let src = src.to_string();
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            zipp_vm::set_native_stack_bytes(STACK);
            zipp_vm::run(&src).expect("source compiles")
        })
        .expect("thread")
        .join()
        .expect("no panic")
}

#[test]
fn child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let out = run(SRC);
    assert!(out.error.is_none(), "{:?}", out.error);
    let got = out.output.join("\n");
    for (got, want) in got.lines().zip(EXPECTED.lines()) {
        assert_eq!(got, want);
    }
    assert_eq!(got.trim_end(), EXPECTED.trim_end().replace("\r\n", "\n"));
}

#[test]
fn every_mode_prints_what_node_prints() {
    if std::env::var_os(CHILD).is_some() {
        return;
    }
    let exe = std::env::current_exe().expect("test binary path");
    let modes: [&[(&str, &str)]; 8] = [
        &[],
        &[("ZIPP_JIT_THRESHOLD", "1"), ("ZIPP_NO_OPT_THREAD", "1")],
        &[("ZIPP_OPT_DEOPT_EVERY", "3"), ("ZIPP_NO_OPT_THREAD", "1")],
        &[("ZIPP_OPT_DEOPT_EVERY", "17"), ("ZIPP_JIT_THRESHOLD", "2")],
        &[("ZIPP_NO_OPT", "1")],
        &[("ZIPP_NO_LOOP_RUNNER", "1"), ("ZIPP_NOJIT", "1")],
        &[("ZIPP_NOJIT", "1")],
        &[("ZIPP_GC_STRESS", "1"), ("ZIPP_JIT_THRESHOLD", "1")],
    ];
    for mode in modes {
        // A debug build takes minutes over this one.
        if cfg!(debug_assertions) && mode.iter().any(|v| v.0 == "ZIPP_GC_STRESS") {
            continue;
        }
        let out = std::process::Command::new(&exe)
            .args(["child", "--exact", "--nocapture"])
            .env(CHILD, "1")
            .envs(mode.iter().copied())
            .output()
            .expect("child runs");
        assert!(
            out.status.success(),
            "{mode:?}\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
