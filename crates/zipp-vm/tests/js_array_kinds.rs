//! Loops whose arrays change kind: each element access is compiled for the
//! kind it has met, and one that meets another kind gives up that much and no
//! more. The script checks itself and prints `ok`, in every mode of the engine;
//! the engine's log shows which tier serves the loops.

const SRC: &str = include_str!("js_array_kinds.js");
const CHILD: &str = "ZIPP_JS_ARRAY_KINDS_CHILD";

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

/// The engine's log of a run of `src`, printing what it prints.
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
fn logged(src: &str) -> String {
    let exe = std::env::current_exe().expect("test binary path");
    let out = std::process::Command::new(exe)
        .args(["log_child", "--exact", "--nocapture"])
        .env(CHILD, src)
        .env("ZIPP_JITLOG", "1")
        .env("ZIPP_NO_OPT_THREAD", "1")
        .output()
        .expect("child runs");
    let log = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{}\n{log}", String::from_utf8_lossy(&out.stdout));
    log
}

#[cfg(all(feature = "jit", target_arch = "x86_64"))]
#[test]
fn log_child() {
    let Some(src) = std::env::var_os(CHILD).filter(|s| s != "1") else {
        return;
    };
    let out = run(src.to_str().expect("a script"));
    assert!(out.error.is_none(), "{:?}", out.error);
}

#[cfg(all(feature = "jit", target_arch = "x86_64"))]
const LOOPS: &str = "
    const affine = (w, bias, input, from, out) => {
      const rows = out.length, cols = w.cols, values = w.data;
      let base = 0;
      for (let row = 0; row < rows; row++) {
        let sum = bias === undefined ? 0 : bias[row];
        for (let col = 0; col < cols; col++) sum += values[base + col] * input[from + col];
        out[row] = sum;
        base += cols;
      }
    };
    const go = (A, n) => {
      const w = { cols: 64, data: new A(64 * 64) }, b = new A(64), x = new A(128), out = new A(64);
      for (let i = 0; i < n; i++) affine(w, b, x, 64, out);
    };";

/// A matrix product over `Float32Array`s runs as vectors, which only a region
/// has: no other tier may take its loop first, or the function later.
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
#[test]
fn a_matrix_product_keeps_its_vectors() {
    if std::env::var_os(CHILD).is_some() {
        return;
    }
    // In calls enough for every tier.
    let log = logged(&format!("{LOOPS} for (let i = 0; i < 40; i++) go(Float32Array, 400);"));
    assert!(log.contains("ta-gemv prefix") || log.contains("ta-mac prefix"), "{log}");
    assert!(log.contains("Tier C fn1 compiled"), "`affine` is not fn1:\n{log}");
    assert!(!log.contains("Tier O fn1 compiled"), "{log}");
}

/// Arrays of another kind cost a body only the accesses that met them: it is
/// made again, and not as one that has learned to assume nothing.
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
#[test]
fn another_kind_uses_up_no_round() {
    if std::env::var_os(CHILD).is_some() {
        return;
    }
    let plain = "
        const total = (a, b, n) => { let s = 0; for (let i = 0; i < n; i++) s += a[i] - b[i]; return s; };
        const kinds = [Float64Array, Int32Array, Float32Array, Uint8Array, Array];
        for (const A of kinds) for (const B of kinds) {
          const a = new A(200).fill(1), b = new B(200).fill(2);
          for (let i = 0; i < 300; i++) if (total(a, b, 200) !== -200) throw new Error('wrong');
        }";
    let log = logged(plain);
    let evicted: Vec<&str> = log.lines().filter(|l| l.contains("Tier O") && l.contains("EVICTED")).collect();
    assert!(!evicted.is_empty(), "nothing met another kind:\n{log}");
    assert!(evicted.iter().all(|l| !l.contains("round 2") && !l.contains("round 3") && !l.contains("round 4")), "{log}");
}
