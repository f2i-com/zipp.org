//! `zipp py` project runs (15 September 2026 review, track P-driver).
//!
//! - A write-back never replaces a file the program could not see: one in a
//!   skipped folder (`dist`, `target`, dot-folders), over the size limits or
//!   unreadable. Such a change is refused and reported, the rest still apply,
//!   and the run fails (R231).
//! - A Python file run by name is the entry of its project whatever its name:
//!   an extensionless shebang script (R236), `my-script.py`, `2024_report.py`,
//!   a script under a non-identifier, dot or skipped folder (R238).
//! - The script's folder is the project: a same-named module above it is
//!   neither imported nor opened, and does not stop the run (R239).
//! - Every change is checked before anything is written, a refused change
//!   does not stop the others, and the program's own error and traceback
//!   stay the run's result (R240).
//! - An unreadable folder beside the script's does not stop the run, and a
//!   script run from the home folder is rooted at its own folder (R241).
//! - `--bc DIR` is refused rather than running the project, and so is `--bc`
//!   for a language with no bytecode listing (R242).
//! - On a case-insensitive disk two spellings of one name are one file: a
//!   case-only rename keeps the file (R243).
//! - Console output streams while the program runs, with the two streams in
//!   production order.
#![cfg(feature = "plugin-tests")]
use std::io::{BufRead, BufReader};
use std::process::{Command, Output, Stdio};
use std::{fs, path::PathBuf};

struct Fixture(PathBuf);
/// Windows' clock granularity is coarse enough that two tests starting in the
/// same tick produced the SAME directory, so one run saw the other's files.
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
impl Fixture {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "zipp-py-driver-{tag}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn write(&self, relative: &str, contents: impl AsRef<[u8]>) {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.0.join(relative)).unwrap_or_else(|e| panic!("{relative}: {e}"))
    }
    fn zipp(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_zipp"))
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}
fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n")
}

#[test]
fn r231_files_the_program_never_loaded_are_not_overwritten() {
    let f = Fixture::new("r231");
    f.write("big.log", vec![b'L'; 8 * 1024 * 1024 + 1]);
    f.write("dist/report.txt", "keep-me\n");
    f.write(".cache/state.txt", "secret-cache\n");
    f.write("target/out.txt", "tgt\n");
    f.write(
        "main.py",
        "import os\n\
         with open('big.log', 'a') as fh: fh.write('appended\\n')\n\
         with open('dist/report.txt', 'a') as fh: fh.write('new line\\n')\n\
         for p in ['.cache/state.txt', 'target/out.txt']:\n\
         \x20   if not os.path.exists(p):\n\
         \x20       with open(p, 'w') as fh: fh.write('default\\n')\n\
         with open('dist/fresh.txt', 'w') as fh: fh.write('fresh\\n')\n\
         with open('ok.txt', 'w') as fh: fh.write('ok\\n')\n\
         print('done')\n",
    );
    let output = f.zipp(&["py", "main.py"]);
    let err = stderr(&output);
    assert!(!output.status.success(), "refused changes must fail the run");
    assert_eq!(stdout(&output), "done\n");
    for path in ["big.log", "dist/report.txt", ".cache/state.txt", "target/out.txt"] {
        assert!(
            err.contains(&format!("not written back: {path}:")),
            "{path} should be reported: {err}"
        );
    }
    assert!(err.contains("big.log"), "{err}");
    assert_eq!(fs::metadata(f.0.join("big.log")).unwrap().len(), 8 * 1024 * 1024 + 1);
    assert_eq!(f.read("dist/report.txt"), "keep-me\n");
    assert_eq!(f.read(".cache/state.txt"), "secret-cache\n");
    assert_eq!(f.read("target/out.txt"), "tgt\n");
    // New files, even in a skipped folder, and loaded files still go back.
    assert_eq!(f.read("dist/fresh.txt"), "fresh\n");
    assert_eq!(f.read("ok.txt"), "ok\n");
}

#[test]
fn r236_extensionless_python_scripts_are_project_entries() {
    let f = Fixture::new("r236");
    f.write("input.txt", "in\n");
    f.write(
        "tool",
        "#!/usr/bin/env python3\nimport os, sys\n\
         print('sees input:', os.path.exists('input.txt'), __name__, __file__, sys.argv)\n\
         with open('result.txt', 'w') as fh: fh.write('x')\n",
    );
    for command in [["py", "tool", "a"], ["run", "tool", "a"]] {
        let _ = fs::remove_file(f.0.join("result.txt"));
        let output = f.zipp(&command);
        assert!(output.status.success(), "{command:?}: {}", stderr(&output));
        assert_eq!(
            stdout(&output),
            "sees input: True __main__ tool ['tool', 'a']\n",
            "{command:?}"
        );
        assert_eq!(f.read("result.txt"), "x", "{command:?}");
    }
    // A program on standard input has no folder: its writes are reported as
    // discarded rather than silently dropped.
    let mut child = Command::new(env!("CARGO_BIN_EXE_zipp"))
        .current_dir(&f.0)
        .args(["--lang=python", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"open('stdin.txt', 'w').write('x')\nprint('ran')\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "ran\n");
    assert!(
        stderr(&output).contains("discarded") && stderr(&output).contains("stdin.txt"),
        "{}",
        stderr(&output)
    );
    assert!(!f.0.join("stdin.txt").exists());
}

#[test]
fn r238_any_script_file_name_runs_from_the_project_root() {
    let f = Fixture::new("r238");
    let scripts = [
        "my-script.py",
        "2024_report.py",
        "my-scripts/run.py",
        ".github/scripts/check.py",
        "dist/run.py",
        "pkg/tool.py",
    ];
    for script in scripts {
        f.write(script, "import helper\nprint(__name__, __file__, helper.WHERE)\n");
        let folder = script.rsplit_once('/').map_or("", |(dir, _)| dir);
        let helper = if folder.is_empty() {
            "helper.py".to_owned()
        } else {
            format!("{folder}/helper.py")
        };
        f.write(&helper, format!("WHERE = {folder:?}\n"));
    }
    for script in scripts {
        let output = f.zipp(&["py", script]);
        let folder = script.rsplit_once('/').map_or("", |(dir, _)| dir);
        assert!(output.status.success(), "{script}: {}", stderr(&output));
        assert_eq!(
            stdout(&output),
            format!("__main__ {script} {folder}\n"),
            "{script}"
        );
    }
    // A missing script and a non-UTF-8 one say what is wrong.
    let output = f.zipp(&["py", "missing.py"]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("missing.py"), "{}", stderr(&output));
    f.write("latin1.py", b"print('caf\xe9')\n");
    let output = f.zipp(&["py", "latin1.py"]);
    assert!(
        stderr(&output).contains("latin1.py: not UTF-8 text"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn r239_the_script_folder_shadows_a_same_named_module() {
    let f = Fixture::new("r239");
    f.write("main.py", "print('root main')\n");
    f.write("util.py", "W = 'root'\n");
    f.write(
        "sub/main.py",
        "import util, main_helper\nprint('util is', util.W, main_helper.W)\nprint(open('util.py').read().strip())\n",
    );
    f.write("sub/util.py", "W = 'sub'\n");
    f.write("sub/main_helper.py", "W = 'helper'\n");
    let output = f.zipp(&["py", "sub/main.py"]);
    assert!(output.status.success(), "{}", stderr(&output));
    // Files open from the script's folder too, whatever the working folder.
    assert_eq!(stdout(&output), "util is sub helper\nW = 'sub'\n");
}

#[test]
fn r240_refused_changes_do_not_stop_the_rest_or_hide_the_error() {
    let f = Fixture::new("r240");
    f.write("dist/report.txt", "keep-me\n");
    f.write(
        "main.py",
        "open('a.txt', 'w').close()\n\
         open('dist/report.txt', 'w').write('lost')\n\
         open('z.txt', 'w').close()\n\
         raise ValueError('the program error')\n",
    );
    let output = f.zipp(&["py", "main.py"]);
    let err = stderr(&output);
    assert!(!output.status.success());
    assert!(err.contains("ValueError: the program error"), "{err}");
    assert!(err.contains("Traceback"), "{err}");
    assert!(err.contains("not written back: dist/report.txt"), "{err}");
    assert!(f.0.join("a.txt").exists() && f.0.join("z.txt").exists());
    assert_eq!(f.read("dist/report.txt"), "keep-me\n");
}

/// A program that ends by `sys.exit` chooses its status, but the refused
/// changes are reported all the same: a result is never partial silently.
#[test]
fn r240_refused_changes_are_reported_when_the_program_exits() {
    for (exit, status) in [("sys.exit(3)", 3), ("sys.exit('fatal: bad input')", 1)] {
        let f = Fixture::new("r240x");
        f.write("dist/report.txt", "keep-me
");
        f.write(
            "main.py",
            format!("import sys
open('dist/report.txt', 'w').write('lost')
{exit}
"),
        );
        let output = f.zipp(&["py", "main.py"]);
        let err = stderr(&output);
        assert_eq!(output.status.code(), Some(status), "{exit}: {err}");
        assert!(err.contains("not written back: dist/report.txt"), "{exit}: {err}");
        assert!(err.contains("were not written back"), "{exit}: {err}");
        assert_eq!(f.read("dist/report.txt"), "keep-me
");
    }
}

/// `:` is stream syntax on Windows: the path is refused when the changes are
/// checked, and the files around it are still written.
#[cfg(windows)]
#[test]
fn r240_a_windows_stream_name_is_refused_without_a_partial_write() {
    let f = Fixture::new("r240w");
    f.write(
        "main.py",
        "open('a.txt', 'w').close()\nopen('run 12:30.log', 'w').close()\nopen('z.txt', 'w').close()\nraise ValueError('mine')\n",
    );
    let output = f.zipp(&["py", "main.py"]);
    let err = stderr(&output);
    assert!(!output.status.success());
    assert!(err.contains("ValueError: mine"), "{err}");
    assert!(err.contains("not written back: run 12:30.log"), "{err}");
    assert!(f.0.join("a.txt").exists() && f.0.join("z.txt").exists());
}

#[test]
fn r241_an_unreadable_folder_beside_the_script_does_not_stop_it() {
    let f = Fixture::new("r241");
    f.write("app/main.py", "print('app ran')\n");
    f.write("locked/f.txt", "x");
    let locked = f.0.join("locked");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    }
    #[cfg(windows)]
    let user = std::env::var("USERNAME").unwrap();
    #[cfg(windows)]
    let denied = Command::new("icacls")
        .arg(&locked)
        .args(["/deny", &format!("{user}:(RX)")])
        .output()
        .is_ok_and(|o| o.status.success());
    let output = f.zipp(&["py", "app/main.py"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(windows)]
    if denied {
        let _ = Command::new("icacls")
            .arg(&locked)
            .args(["/remove:d", &user])
            .output();
    }
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "app ran\n");
    // Only the script's own folder is indexed, so there is nothing to note.
    assert_eq!(stderr(&output), "");
}

/// A script below the home folder is rooted at its own folder, so the run
/// does not read the whole home tree first.
#[test]
fn r241_a_script_run_from_home_is_rooted_at_its_folder() {
    let f = Fixture::new("r241h");
    f.write("home-data.txt", "home");
    f.write("sub/sub-data.txt", "sub");
    f.write(
        "sub/hello.py",
        "import os\nprint(os.path.exists('home-data.txt'), os.path.exists('sub-data.txt'))\n",
    );
    let home = fs::canonicalize(&f.0).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_zipp"))
        .current_dir(&f.0)
        .env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }, &home)
        .args(["py", "sub/hello.py"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "False True\n");
}

#[test]
fn r242_bytecode_inspection_of_a_folder_is_refused() {
    let f = Fixture::new("r242");
    f.write(
        "proj/main.py",
        "print('EXECUTED')\nopen('side_effect.txt', 'w').close()\n",
    );
    let output = f.zipp(&["py", "--bc", "proj"]);
    assert!(!output.status.success());
    assert!(!stdout(&output).contains("EXECUTED"));
    assert!(stderr(&output).contains("--bc takes a file"), "{}", stderr(&output));
    assert!(!f.0.join("proj/side_effect.txt").exists());
}

/// `--bc` never runs the program, whichever language it is in.
#[test]
fn r242_bytecode_inspection_of_javascript_does_not_run_it() {
    let f = Fixture::new("r242js");
    f.write("a.js", "console.log('EXECUTED');
");
    f.write("m.mjs", "console.log('EXECUTED');
export {};
");
    let output = f.zipp(&["run", "--bc", "a.js"]);
    assert!(!output.status.success());
    assert!(!stdout(&output).lines().any(|l| l == "EXECUTED"), "{}", stdout(&output));
    assert!(stderr(&output).contains("--bc"), "{}", stderr(&output));
    let output = f.zipp(&["run", "--bc", "m.mjs"]);
    assert!(!output.status.success());
    assert!(!stdout(&output).lines().any(|l| l == "EXECUTED"), "{}", stdout(&output));
    assert!(stderr(&output).contains("--bc"), "{}", stderr(&output));
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn r243_spellings_of_one_name_are_one_file_on_a_case_insensitive_disk() {
    let f = Fixture::new("r243");
    f.write("Data.txt", "ORIGINAL");
    f.write(
        "main.py",
        "with open('data.txt', 'w') as fh: fh.write('lower')\nwith open('DATA.TXT', 'w') as fh: fh.write('upper')\n",
    );
    let output = f.zipp(&["py", "main.py"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let names: Vec<String> = fs::read_dir(&f.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.eq_ignore_ascii_case("data.txt"))
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    assert_eq!(f.read("Data.txt"), "upper");

    // A case-only rename is a write of the new spelling plus a deletion of
    // the old one, and both name the same file: it must survive.
    let f = Fixture::new("r243r");
    f.write("Data.txt", "IMPORTANT");
    f.write("main.py", "import os\nos.rename('Data.txt', 'data.txt')\n");
    let output = f.zipp(&["py", "main.py"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let names: Vec<String> = fs::read_dir(&f.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.eq_ignore_ascii_case("data.txt"))
        .collect();
    assert_eq!(names, ["data.txt"]);
    assert_eq!(f.read("data.txt"), "IMPORTANT");
}

/// The first line reaches the terminal while the program is still running.
#[test]
fn console_output_streams_while_the_program_runs() {
    let f = Fixture::new("stream");
    f.write(
        "main.py",
        "import time\nprint('start')\nt = time.time()\nwhile time.time() - t < 3:\n    pass\nprint('end')\n",
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_zipp"))
        .current_dir(&f.0)
        .args(["py", "main.py"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert_eq!(lines.next().unwrap().unwrap(), "start");
    assert!(
        child.try_wait().unwrap().is_none(),
        "the first line only arrived when the program exited"
    );
    assert_eq!(lines.next().unwrap().unwrap(), "end");
    assert!(child.wait().unwrap().success());
}

/// With both streams on one file, lines appear in the order written.
#[test]
fn stdout_and_stderr_keep_production_order() {
    let f = Fixture::new("order");
    f.write(
        "main.py",
        "import sys\nprint('one')\nprint('two', file=sys.stderr)\nprint('three')\nsys.stderr.write('four\\n')\nprint('five')\n",
    );
    let log = f.0.join("both.log");
    let file = fs::File::create(&log).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_zipp"))
        .current_dir(&f.0)
        .args(["py", "main.py"])
        .stdout(Stdio::from(file.try_clone().unwrap()))
        .stderr(Stdio::from(file))
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        fs::read_to_string(&log).unwrap().replace("\r\n", "\n"),
        "one\ntwo\nthree\nfour\nfive\n"
    );
}

/// Makes `path` unreadable for the test's duration where the platform and
/// the account allow it; `unreadable` says whether a read really fails (an
/// administrator and root read through the denial).
struct Unreadable {
    path: PathBuf,
    unreadable: bool,
}
impl Unreadable {
    fn new(path: PathBuf) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        }
        #[cfg(windows)]
        {
            let user = std::env::var("USERNAME").unwrap();
            let _ = Command::new("icacls")
                .arg(&path)
                .args(["/deny", &format!("{user}:(R)")])
                .output();
        }
        let unreadable = fs::read(&path).is_err();
        Self { path, unreadable }
    }
}
impl Drop for Unreadable {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o644));
        }
        #[cfg(windows)]
        if let Ok(user) = std::env::var("USERNAME") {
            let _ = Command::new("icacls")
                .arg(&self.path)
                .args(["/remove:d", &user])
                .output();
        }
    }
}

/// A data file stays on disk until the program opens it, so one the program
/// never opens is not read at all: an unreadable one costs nothing and is
/// not mentioned.
#[test]
fn a_data_file_the_program_never_opens_is_not_read() {
    let f = Fixture::new("lazy-unopened");
    f.write(
        "main.py",
        "import os\nprint(open('data.txt').read(), os.path.exists('secret.dat'))\n",
    );
    f.write("data.txt", "data");
    f.write("secret.dat", "secret");
    let secret = Unreadable::new(f.0.join("secret.dat"));
    let output = f.zipp(&["py", "main.py"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "data True\n");
    if secret.unreadable {
        assert_eq!(stderr(&output), "");
    }
}

/// A data file that cannot be read when the program opens it reads as
/// missing, is reported when the run ends, and is not replaced by what the
/// program then writes to that name: the program never saw its contents.
#[test]
fn a_data_file_that_cannot_be_read_when_opened_is_missing_and_kept() {
    let f = Fixture::new("lazy-unreadable");
    f.write(
        "main.py",
        "try:\n    open('secret.dat')\nexcept FileNotFoundError:\n    print('missing')\n\
         with open('secret.dat', 'w') as out:\n    out.write('replaced')\n\
         with open('other.txt', 'w') as out:\n    out.write('written')\n",
    );
    f.write("secret.dat", "secret");
    let secret = Unreadable::new(f.0.join("secret.dat"));
    let output = f.zipp(&["py", "main.py"]);
    let unreadable = secret.unreadable;
    drop(secret);
    if !unreadable {
        // The account reads through the denial: the file is an ordinary one.
        assert!(output.status.success(), "{}", stderr(&output));
        assert_eq!(f.read("secret.dat"), "replaced");
        return;
    }
    assert_eq!(stdout(&output), "missing\n");
    let errors = stderr(&output);
    assert!(
        errors.contains("could not be read when the program opened them (it saw them as missing): secret.dat"),
        "{errors}"
    );
    assert!(errors.contains("not written back: secret.dat"), "{errors}");
    assert!(!output.status.success());
    assert_eq!(f.read("secret.dat"), "secret");
    // The refusal does not stop the program's other changes.
    assert_eq!(f.read("other.txt"), "written");
}

/// `args` with `input` on standard input.
fn zipp_with_input(args: &[&str], input: &str) -> Output {
    use std::io::Write;
    let mut child = Command::new(env!("CARGO_BIN_EXE_zipp"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

/// `sys.argv` is the program and its arguments, once each, however it is given.
#[test]
fn sys_argv_is_the_program_and_its_arguments() {
    let f = Fixture::new("argv");
    f.write("app/main.py", "import sys\nprint(sys.argv, __name__)\n");
    let run = f.zipp(&["py", "app/main.py", "a", "--flag", "-c"]);
    assert_eq!(stdout(&run), "['app/main.py', 'a', '--flag', '-c'] __main__\n", "{}", stderr(&run));
    let run = f.zipp(&["py", "app/main.py"]);
    assert_eq!(stdout(&run), "['app/main.py'] __main__\n", "{}", stderr(&run));
    // Whatever follows the code is the program's, options of `zipp py` included.
    let code = "import sys; print(sys.argv)";
    let run = f.zipp(&["py", "-c", code, "x", "--bc", "y"]);
    assert_eq!(stdout(&run), "['-c', 'x', '--bc', 'y']\n", "{}", stderr(&run));
    let run = zipp_with_input(&["py", "-", "z"], code);
    assert_eq!(stdout(&run), "['-', 'z']\n", "{}", stderr(&run));
}

/// Every byte written and the exit status reach the parent, however the
/// program ends.
#[test]
fn a_program_that_ends_early_keeps_its_output_and_status() {
    let f = Fixture::new("exit");
    f.write(
        "main.py",
        "import sys\n\
         for i in range(20000): print('line', i)\n\
         open('log.txt', 'w').write('kept')\n\
         sys.stdout.write('no newline')\n\
         how = sys.argv[1]\n\
         if how == 'code': sys.exit(3)\n\
         if how == 'text': sys.exit('gone')\n\
         if how == 'raise': raise ValueError('boom')\n",
    );
    for (how, code, err) in [("end", 0, ""), ("code", 3, ""), ("text", 1, "gone\n"), ("raise", 1, "ValueError: boom\n")] {
        let _ = fs::remove_file(f.0.join("log.txt"));
        let run = f.zipp(&["py", "main.py", how]);
        assert_eq!(run.status.code(), Some(code), "{how}: {}", stderr(&run));
        assert!(stderr(&run).ends_with(err) && stderr(&run).is_empty() == err.is_empty(), "{how}: {}", stderr(&run));
        let out = stdout(&run);
        assert!(out.ends_with("line 19999\nno newline"), "{how}: {}", &out[out.len().saturating_sub(60)..]);
        assert_eq!(out.lines().count(), 20001, "{how}");
        assert_eq!(f.read("log.txt"), "kept", "{how}");
    }
}

/// A folder and a file that is not text say so, and name what to do.
#[test]
fn what_cannot_be_run_is_named() {
    let f = Fixture::new("named");
    f.write("proj/main.py", "print('ran')\n");
    let run = f.zipp(&["py", "proj"]);
    assert_eq!(run.status.code(), Some(1));
    assert!(stderr(&run).contains("'proj' is a folder"), "{}", stderr(&run));
    f.write("latin1.py", b"# caf\xe9\nprint('ran')\n");
    let run = f.zipp(&["py", "latin1.py"]);
    assert_eq!(run.status.code(), Some(1));
    assert!(stderr(&run).contains("not UTF-8 text (at byte 5)"), "{}", stderr(&run));
    assert_eq!(stdout(&run), "");
}

/// A program with no folder is told when what it wrote is thrown away.
#[test]
fn a_program_with_no_folder_says_its_files_are_discarded() {
    let run = zipp_with_input(&["py", "-"], "open('made.txt', 'w').write('x')\nprint('ok')\n");
    assert_eq!(stdout(&run), "ok\n");
    assert!(stderr(&run).contains("discarded: made.txt"), "{}", stderr(&run));
    let run = zipp_with_input(&["py", "-"], "print('ok')\n");
    assert_eq!((stdout(&run), stderr(&run)), ("ok\n".into(), String::new()));
}

/// `-` is standard input for every language.
#[test]
fn php_and_rust_programs_are_read_from_standard_input() {
    let run = zipp_with_input(&["php", "-", "a"], "<?php\necho 6 * 7, ' ', $argv[1], PHP_EOL;\nexit(4);\n");
    assert_eq!((stdout(&run).as_str(), run.status.code()), ("42 a\n", Some(4)), "{}", stderr(&run));
    let run = zipp_with_input(&["rs", "-"], "fn main() { println!(\"{}\", 6 * 7); std::process::exit(4); }\n");
    assert_eq!((stdout(&run).as_str(), run.status.code()), ("42\n", Some(4)), "{}", stderr(&run));
}

/// A PHP or Rust program's exit status is the process's, as `php` and a
/// compiled program give it.
#[test]
fn php_and_rust_programs_keep_their_exit_status() {
    let f = Fixture::new("status");
    let php = |body: &str| format!("<?php\necho \"out\\n\";\n{body}\n");
    let rust = |body: &str| format!("fn main() {{\n    println!(\"out\");\n    {body}\n}}\n");
    let result = "fn main() -> Result<(), String> {\n    println!(\"out\");\n    Err(\"bad\".to_string())\n}\n".to_owned();
    for (lang, text, code, err) in [
        ("php", php("exit(3);"), 3, ""),
        ("php", php("exit(0);"), 0, ""),
        ("php", php("exit('');"), 0, ""),
        ("php", php("register_shutdown_function(function () { exit(5); }); exit(3);"), 5, ""),
        ("php", php("throw new Exception('boom');"), 255, "Uncaught Exception: boom"),
        ("rs", rust("std::process::exit(3);"), 3, ""),
        ("rs", rust(""), 0, ""),
        ("rs", rust("let v: Vec<i32> = vec![]; println!(\"{}\", v[0]);"), 101, "index out of bounds"),
        ("rs", result, 1, "Error: \"bad\"\n"),
    ] {
        let file = format!("main.{lang}");
        f.write(&file, &text);
        let run = f.zipp(&[lang, &file]);
        assert_eq!(run.status.code(), Some(code), "{text}\n{}", stderr(&run));
        assert_eq!(stdout(&run), "out\n", "{text}");
        // Said once.
        let said = if err.is_empty() { usize::from(stderr(&run).is_empty()) } else { stderr(&run).matches(err).count() };
        assert_eq!(said, 1, "{text}\n{}", stderr(&run));
    }
    f.write("t.rs", "#[test]\nfn good() {}\n#[test]\nfn bad() { assert_eq!(1, 2); }\n");
    let run = f.zipp(&["rs", "--test", "t.rs"]);
    assert_eq!(run.status.code(), Some(101), "{}", stdout(&run));
    f.write("t.rs", "#[test]\nfn good() {}\n");
    assert_eq!(f.zipp(&["rs", "--test", "t.rs"]).status.code(), Some(0));
}
