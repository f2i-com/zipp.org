//! `o[k]` and `o[k] = v` whose receiver or key runs program code (a Proxy's
//! traps, getters and setters, a key object's `toString`): Tier C compiles
//! such a site again with the whole operation after it has bailed there a few
//! times (`Jit::note_index_bail`), where the loop used to be interpreted for
//! good. The expected output is Node 24's, and every mode must print it.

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

const PROGRAM: &str = include_str!("fixtures/index_runs_code.js");
const EXPECTED: &str = include_str!("fixtures/index_runs_code.txt");

#[test]
fn indexing_that_runs_code_answers_as_node() {
    let out = run(PROGRAM);
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let got: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    for (i, want) in EXPECTED.lines().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(want), "line {i}");
    }
    assert_eq!(got.len(), EXPECTED.lines().count());
}

#[test]
fn indexing_that_runs_code_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (key, value) in [
        ("ZIPP_JIT_THRESHOLD", "1"),
        ("ZIPP_NO_TIERC_INDEX_FULL", "1"),
        ("ZIPP_NOJIT", "1"),
        ("ZIPP_NO_OPT", "1"),
        ("ZIPP_GC_STRESS", "1"),
        ("ZIPP_NURSERY_VERIFY", "1"),
        ("ZIPP_OPT_DEOPT_EVERY", "3"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["indexing_that_runs_code_answers_as_node", "--exact", "--nocapture"])
            .env(key, value)
            .output()
            .expect("spawn child");
        assert!(
            out.status.success(),
            "{key}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
