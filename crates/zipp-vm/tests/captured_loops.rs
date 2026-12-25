//! Loops that read captured variables. The optimizing tier reads one ahead of
//! a loop in which nothing can change it, so what may change one is tried in
//! the middle of the loop: the loop itself, a closure it calls, getters,
//! setters, `valueOf` and `toString`, callbacks, generators, a proxy, a `catch`.
//! Also a variable read before it is initialized, one whose type changes, a
//! loop that runs no round, and an arrow's `this`.
//!
//! The script runs in every mode of the engine and must print what Node 24
//! prints (captured_loops.expected).

const SRC: &str = include_str!("captured_loops.js");
const EXPECTED: &str = include_str!("captured_loops.expected");
const CHILD: &str = "ZIPP_CAPTURED_LOOPS_CHILD";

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
