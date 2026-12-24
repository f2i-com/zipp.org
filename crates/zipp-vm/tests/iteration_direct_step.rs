//! A step of a program's own iterator in compiled code: its `next` gets an
//! entry that hands the value and the end over in registers, with no result
//! object made (`hoist::iter_results`, `Jit::iter_entry`). What a program can
//! see of the protocol must not change: getters in a result, odd results,
//! errors, `return`, `next` read once, writes of a step that has to be taken
//! back when the entry backs out, and collections while iterating.
//!
//! The script runs in every mode of the engine and must print what Node 24
//! prints (iteration_direct_step.expected).

const SRC: &str = include_str!("iteration_direct_step.js");
const EXPECTED: &str = include_str!("iteration_direct_step.expected");
const CHILD: &str = "ZIPP_ITERATION_DIRECT_STEP_CHILD";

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
    // Under stress each allocation collects: fewer rounds print the same.
    let few = std::env::var_os("ZIPP_GC_STRESS").is_some();
    let src = if few { SRC.replace("const N = 60, R = 400;", "const N = 20, R = 3;") } else { SRC.to_string() };
    let out = run(&src);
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
    let modes: [&[(&str, &str)]; 9] = [
        &[],
        &[("ZIPP_NO_OPT_ITER_DIRECT", "1")],
        &[("ZIPP_NO_OPT_D3_UNDO_HEAP", "1")],
        &[("ZIPP_JIT_THRESHOLD", "1"), ("ZIPP_NO_OPT_THREAD", "1")],
        &[("ZIPP_OPT_DEOPT_EVERY", "3"), ("ZIPP_NO_OPT_THREAD", "1")],
        &[("ZIPP_OPT_DEOPT_EVERY", "53"), ("ZIPP_JIT_THRESHOLD", "2")],
        &[("ZIPP_NO_OPT", "1")],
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
