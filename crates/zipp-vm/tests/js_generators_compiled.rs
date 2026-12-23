//! JavaScript generators run as compiled code (`GEN_YIELD_BIT`, the multi-entry
//! bodies of codegen/proto_mem.rs, `Vm::gen_native_step`): every way in and
//! out of a suspended body, `yield*` chains stepped at their innermost
//! generator, throws and `return` through `finally`, generators that outlive
//! their consumers, and a generator whose `next` is replaced, which an
//! optimized `for…of` used to ignore.
//!
//! The script runs in every mode of the engine and must print what Node 24
//! prints (js_generators_compiled.expected). Each case repeats until its functions compile.

const SRC: &str = include_str!("js_generators_compiled.js");
const EXPECTED: &str = include_str!("js_generators_compiled.expected");
const CHILD: &str = "ZIPP_JS_GENERATORS_COMPILED_CHILD";

#[test]
fn child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let out = zipp_vm::run(SRC).expect("source compiles");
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
    let modes: [&[(&str, &str)]; 6] = [
        &[],
        &[("ZIPP_NO_JS_GEN_JIT", "1"), ("ZIPP_NO_ASYNC_JIT", "1")],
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
