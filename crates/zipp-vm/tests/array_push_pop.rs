//! `push` and `pop`, which compiled code does in place where they are the
//! Arrays' own: every kind of value and receiver, arrays read again after,
//! small methods compiled into their callers, and the built-in functions
//! changed and changed back. Expected output from Node.

const SRC: &str = include_str!("array_push_pop.js");
const EXPECTED: &str = include_str!("array_push_pop.expected");
const CHILD: &str = "ZIPP_ARRAY_PUSH_POP_CHILD";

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

/// Compiled before any Array had a prototype of its own, then run once one
/// has: a new Array still grows (it asked for room for ever).
#[test]
fn grows_after_another_array_got_a_prototype() {
    let out = run(r#"
        const copyOf = from => { const a = []; let i = -1; while (++i < from.length) a[i] = from[i]; return a; };
        const pairs = from => { const a = []; for (let i = 0; i < from.length; i++) a.push(i, from[i]); return a; };
        const some = ['a', 'b', 'c', 'd', 'e', 'f'];
        for (let i = 0; i < 3000; i++) { copyOf(some); pairs(some); }
        const own = Object.setPrototypeOf(['x', 'y'], Object.create(Array.prototype, { 2: { value: 'z' } }));
        console.log(copyOf(own).join(), pairs(own).join(), copyOf(some).join(), pairs(some).join());
        own.length = 3;
        console.log(copyOf(own).join(), pairs(own).join());
    "#);
    assert_eq!(
        out.output,
        ["x,y 0,x,1,y a,b,c,d,e,f 0,a,1,b,2,c,3,d,4,e,5,f", "x,y,z 0,x,1,y,2,z"]
    );
}
