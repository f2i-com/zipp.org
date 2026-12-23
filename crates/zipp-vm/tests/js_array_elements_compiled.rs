//! Elements of plain Arrays as the optimizing tier compiles them for a site
//! whose arrays the compile sampled (`Op::ArrBase`, `Op::ArrGet`, `Op::ArrSet`),
//! and the property reads of such loops, guarded in place
//! (`hoist::guard_loop_reads`).
//!
//! The script checks itself and prints `ok`, in every mode of the engine.

const SRC: &str = include_str!("js_array_elements_compiled.js");
const CHILD: &str = "ZIPP_JS_ARRAY_ELEMENTS_COMPILED_CHILD";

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
    let short = std::env::var_os("ZIPP_GC_STRESS").is_some();
    let src = if short { format!("'use strict'; var SHORT = 1;\n{SRC}") } else { SRC.to_string() };
    let out = run(&src);
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output.join("\n").trim_end(), "ok");
}

#[test]
fn holds_in_every_mode() {
    if std::env::var_os(CHILD).is_some() {
        return;
    }
    let exe = std::env::current_exe().expect("test binary path");
    let modes: [&[(&str, &str)]; 9] = [
        &[],
        &[("ZIPP_NO_OPT_OSR", "1")],
        &[("ZIPP_NO_OPT_THREAD", "1")],
        &[("ZIPP_JIT_THRESHOLD", "1"), ("ZIPP_NO_OPT_THREAD", "1")],
        &[("ZIPP_NO_OPT_TA_LANE", "1")],
        &[("ZIPP_OPT_DEOPT_EVERY", "7"), ("ZIPP_NO_OPT_THREAD", "1")],
        &[("ZIPP_NO_OPT", "1")],
        &[("ZIPP_NOJIT", "1")],
        &[("ZIPP_GC_STRESS", "1"), ("ZIPP_JIT_THRESHOLD", "1")],
    ];
    // One process each, side by side.
    let children: Vec<_> = modes
        .iter()
        .map(|mode| {
            let child = std::process::Command::new(&exe)
                .args(["child", "--exact", "--nocapture"])
                .env(CHILD, "1")
                .envs(mode.iter().copied())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("child starts");
            (mode, child)
        })
        .collect();
    for (mode, child) in children {
        let out = child.wait_with_output().expect("child runs");
        assert!(
            out.status.success(),
            "{mode:?}\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
