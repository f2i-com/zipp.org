use std::{fs, process::Command};

#[test]
fn module_exit_preserves_jobs_errors_harness_and_diagnostics() {
    let dir = std::env::temp_dir().join(format!("zipp-module-exit-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let run = |args: &[&str], stats: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_zipp"));
        cmd.current_dir(&dir).args(args).env("ZIPP_NO_NODE", "1");
        if stats {
            cmd.env("ZIPP_GCSTATS", "1");
        }
        cmd.output().unwrap()
    };

    fs::write(
        dir.join("dep.mjs"),
        "export const n = await Promise.resolve(7);",
    )
    .unwrap();
    fs::write(
        dir.join("main.mjs"),
        "import {n} from './dep.mjs'; console.log(n); Promise.resolve().then(() => console.log('done'));",
    )
    .unwrap();
    for args in [&["run", "main.mjs"], &["mjs", "main.mjs"]] {
        let out = run(args, false);
        assert!(out.status.success(), "{:?}", out.stderr);
        assert_eq!(out.stdout, b"7\ndone\n");
    }
    let out = run(&["run", "main.mjs"], true);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("[objpool]"));

    fs::write(dir.join("pre.js"), "var marker = 42;").unwrap();
    fs::write(
        dir.join("main.mjs"),
        "console.log(marker); throw Error('stopped');",
    )
    .unwrap();
    let out = run(&["mjs", "main.mjs", "pre.js"], false);
    assert!(!out.status.success());
    assert_eq!(out.stdout, b"42\n");
    assert!(String::from_utf8_lossy(&out.stderr).contains("stopped"));

    fs::write(dir.join("main.mjs"), "throw Error('entry failure');").unwrap();
    let out = run(&["run", "main.mjs"], false);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("entry failure"));
    for name in ["main.mjs", "dep.mjs", "pre.js"] {
        fs::remove_file(dir.join(name)).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}
