//! `Reflect.get`/`set`/`has` and `Object.hasOwn` called by name are one
//! instruction with a direct path in compiled code (`static_property_fn_quick`),
//! and the rules a Proxy trap's answer must keep read a target that is itself
//! a Proxy through its own traps (`target_own_descriptor`): which traps run,
//! in what order, and what throws. The expected output is Node 24's, and
//! every mode must print it.

/// `program`'s outcome on a thread that declares its stack, as a host whose
/// programs may recurse without end must (`set_native_stack_bytes`).
fn run(program: &'static str) -> zipp_vm::Outcome {
    const STACK: usize = 64 << 20;
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            zipp_vm::set_native_stack_bytes(STACK);
            zipp_vm::run(program).expect("source compiles")
        })
        .expect("thread")
        .join()
        .expect("no panic")
}

fn check(program: &'static str, expected: &str) {
    let out = run(program);
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let got: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    for (i, want) in expected.lines().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(want), "line {i}");
    }
    assert_eq!(got.len(), expected.lines().count());
}

#[test]
fn reflect_statics_answer_as_node() {
    check(include_str!("fixtures/reflect_statics.js"), include_str!("fixtures/reflect_statics.txt"));
}

#[test]
fn nested_proxies_run_the_traps_node_runs() {
    check(include_str!("fixtures/nested_proxy_traps.js"), include_str!("fixtures/nested_proxy_traps.txt"));
}

#[test]
fn reflect_and_proxies_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for test in ["reflect_statics_answer_as_node", "nested_proxies_run_the_traps_node_runs"] {
        for (key, value) in [
            ("ZIPP_JIT_THRESHOLD", "1"),
            ("ZIPP_NOJIT", "1"),
            ("ZIPP_NO_OPT", "1"),
            ("ZIPP_GC_STRESS", "1"),
            ("ZIPP_NURSERY_VERIFY", "1"),
            ("ZIPP_OPT_DEOPT_EVERY", "3"),
        ] {
            let out = std::process::Command::new(&exe)
                .args([test, "--exact", "--nocapture"])
                .env(key, value)
                .output()
                .expect("spawn child");
            assert!(
                out.status.success(),
                "{test} {key}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
