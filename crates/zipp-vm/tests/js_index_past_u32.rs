//! An index a loop computes as a double names an element only when it is one
//! of the 32-bit indices: `a[2**32]` is no element, not `a[0]`. The optimizing
//! tier read (and wrote) the element at the index's low half.
//!
//! The script checks itself and prints `ok`, in every mode of the engine.

const SRC: &str = include_str!("js_index_past_u32.js");
const CHILD: &str = "ZIPP_JS_INDEX_PAST_U32_CHILD";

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
    assert_eq!(out.output.join("\n").trim_end(), "ok");
}

#[test]
fn holds_in_every_mode() {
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
