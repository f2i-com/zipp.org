//! The programs in `tests/php/`, checked against the output that PHP 8.4 gives for them (`NAME.out`).
//!
//! To add a case, write `NAME.php`, record `php -n NAME.php > NAME.out` and name it below. With PHP 8.4
//! or later on PATH the recorded output is compared with it too.
#![cfg(feature = "php")]

use std::process::{Command, Stdio};
use zipp_vm::frontend::{compile_php_program, PhpProgramConfig};

fn run_zipp_php(source: &str, files: bool) -> Vec<u8> {
    let config = PhpProgramConfig {
        file: "test.php".to_owned(),
        base_dir: ".".to_owned(),
        allow_native_fs: files,
        stream_stdout: false,
        ..Default::default()
    };
    let mut compiled = compile_php_program(source, config).expect("PHP source should compile");
    let res = compiled.state_mut().run_init();
    let out = compiled.state_mut().take_php_output();
    assert!(
        res.is_ok(),
        "PHP runtime error: {:?}\npartial output: {}",
        res.err(),
        String::from_utf8_lossy(&out)
    );
    out
}

/// What the PHP on PATH prints, if it is 8.4 or later.
fn run_system_php(source: &str) -> Option<Vec<u8>> {
    static RECENT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let recent = *RECENT.get_or_init(|| {
        let version = Command::new("php").args(["-n", "-r", "echo PHP_VERSION_ID;"]).output();
        let text = version.ok().and_then(|o| String::from_utf8(o.stdout).ok());
        text.and_then(|t| t.trim().parse::<u32>().ok()).is_some_and(|v| v >= 80400)
    });
    if !recent {
        return None;
    }
    let mut child = Command::new("php")
        .arg("-n")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    use std::io::Write;
    child.stdin.take()?.write_all(source.as_bytes()).ok()?;
    Some(child.wait_with_output().ok()?.stdout)
}

/// Fails at the first line that differs.
fn compare(name: &str, what: &str, got: &[u8], want: &[u8]) {
    let text = |b: &[u8]| String::from_utf8_lossy(b).replace("\r\n", "\n");
    let (got, want) = (text(got), text(want));
    for (n, (g, w)) in got.lines().zip(want.lines()).enumerate() {
        assert_eq!(g, w, "[{name}] {what}: line {} differs", n + 1);
    }
    assert_eq!(got, want, "[{name}] {what}");
}

fn check(name: &str, source: &str, want: &[u8], files: bool) {
    let source = source.replace("\r\n", "\n");
    if let Some(php) = run_system_php(&source) {
        compare(name, "the recorded output is not PHP's", want, &php);
    }
    compare(name, "zipp's output is not PHP's", &run_zipp_php(&source, files), want);
}

macro_rules! cases {
    (files = $files:literal: $($name:ident),* $(,)?) => {$(
        #[test]
        fn $name() {
            check(
                stringify!($name),
                include_str!(concat!("php/", stringify!($name), ".php")),
                include_bytes!(concat!("php/", stringify!($name), ".out")),
                $files,
            );
        }
    )*};
}

cases!(files = true: files);

cases!(
    files = false:
    array_access,
    array_args,
    builtin_objects,
    callbacks,
    closures,
    constants,
    conversions,
    dates,
    error_handlers,
    exceptions,
    float_text,
    generators,
    intervals,
    json,
    preg,
    props,
    quiet_reads,
    references,
    rounding,
    sorting,
    streams,
    throwing,
    types,
    var_export,
);
