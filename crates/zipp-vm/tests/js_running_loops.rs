//! Loops that move to a body of the optimizing tier while they run
//! (`codegen::opt::osr`): small ints, doubles, strings and objects live at the
//! move, open `for-of` iterators and `try` brackets, every way out of a loop,
//! what changes its mind afterwards; holes filled and elements deleted in
//! place, on arrays where that has to go the long way too.
//!
//! The script runs in every mode of the engine and must print what Node 24
//! prints of it as a script (js_running_loops.expected).

const SRC: &str = include_str!("js_running_loops.js");
const EXPECTED: &str = include_str!("js_running_loops.expected");
const CHILD: &str = "ZIPP_JS_RUNNING_LOOPS_CHILD";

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
    let modes: [&[(&str, &str)]; 7] = [
        &[],
        &[("ZIPP_NO_OPT_OSR", "1")],
        &[("ZIPP_NO_OPT_THREAD", "1")],
        &[("ZIPP_JIT_THRESHOLD", "1"), ("ZIPP_NO_OPT_THREAD", "1")],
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

/// A function that names a global compiled code may not touch, here one with a
/// getter (a program's `process` is another), had none of its loops compiled,
/// not only the ones that read it.
#[test]
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
fn a_global_with_a_getter_does_not_hold_up_loops_that_do_not_read_it() {
    const LOG: &str = "ZIPP_JS_RUNNING_LOOPS_LOG";
    const PROGRAM: &str = r#"
        Object.defineProperty(globalThis, "lazy", { get() { return 7; }, configurable: true });
        function fill(n) {
          if (n < 0) return typeof lazy;
          const a = new Array(n);
          for (let i = 0; i < n; i++) a[i] = i;
          return a.length;
        }
        console.log(fill(-1), fill(400000), fill(400000), fill(400000));
    "#;
    if std::env::var_os(LOG).is_some() {
        let out = zipp_vm::run(PROGRAM).expect("source compiles");
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.output.join("\n"), "number 400000 400000 400000");
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().expect("test binary path"))
        .args(["a_global_with_a_getter_does_not_hold_up_loops_that_do_not_read_it", "--exact", "--nocapture"])
        .env(LOG, "1")
        .env("ZIPP_JITLOG", "1")
        .output()
        .expect("child runs");
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{log}");
    // Asked for by the loop's memory region, so that ran.
    assert!(log.lines().any(|l| l.contains("Tier O") && l.contains(" loop [") && l.contains("compiled")), "{log}");
}
