//! Runs `cases/*.lua` on the engine. What a program must print is in its
//! comments: the text after `--> ` is one line of output, and a line that ends
//! in `-->` an empty one. Expected values come from the Lua 5.4 reference
//! manual, whose sections the cases name.

use std::fmt::Write as _;
use std::path::PathBuf;

use zipp_plugin_api::abi::{ZippOwnedBuf, ZippSlice, ZippStatus, ZIPP_PLUGIN_ABI_VERSION};

/// Status, output and error message of a program. A test has a small stack, so
/// it gets the CLI's.
fn run(src: &[u8], name: &str, args: &[&str]) -> (i32, String, String) {
    let work = || {
        let plugin = unsafe { &*zipp_lang_lua::zipp_plugin_entry(ZIPP_PLUGIN_ABI_VERSION) };
        let args = args.iter().map(|a| ZippSlice { ptr: a.as_ptr(), len: a.len() }).collect::<Vec<_>>();
        let (mut out, mut err) = (ZippOwnedBuf::empty(), ZippOwnedBuf::empty());
        let status = plugin.run_source.unwrap()(
            zipp_vm::plugin_host::host_vtable_ptr(),
            src.as_ptr(),
            src.len(),
            name.as_ptr(),
            name.len(),
            args.len() as u32,
            args.as_ptr(),
            0,
            &mut out,
            &mut err,
        );
        (status, out.to_string_and_free(), err.to_string_and_free())
    };
    std::thread::scope(|s| {
        std::thread::Builder::new().stack_size(256 << 20).spawn_scoped(s, work).unwrap().join().unwrap()
    })
}

fn case(name: &str) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/cases");
    // The cases open each other by name.
    std::env::set_current_dir(&dir).unwrap();
    let src = std::fs::read(dir.join(name)).unwrap();
    let text = String::from_utf8_lossy(&src).replace("\r\n", "\n");
    let mut want = Vec::new();
    for line in text.lines() {
        if let Some((_, expected)) = line.split_once("--> ") {
            want.push(expected);
        } else if line.trim_end().ends_with("-->") {
            want.push("");
        }
    }
    let (status, out, err) = run(&src, name, &[]);
    let mut got = out.split('\n').map(|l| l.trim_end_matches('\r')).collect::<Vec<_>>();
    assert_eq!(got.pop(), Some(""), "the last line has an end");
    let mut wrong = String::new();
    for i in 0..want.len().max(got.len()) {
        let (w, g) = (want.get(i), got.get(i));
        if w != g {
            let _ = writeln!(wrong, "output line {}: expected {w:?}, got {g:?}", i + 1);
            if wrong.len() > 2000 {
                break;
            }
        }
    }
    assert!(wrong.is_empty(), "{name}:\n{wrong}");
    assert_eq!((status, err.as_str()), (ZippStatus::Ok as i32, ""));
}

macro_rules! cases {
    ($($name:ident)*) => {$(
        #[test]
        fn $name() {
            case(concat!(stringify!($name), ".lua"));
        }
    )*};
}
cases!(lexical numbers tables control functions metatables errors coroutines strings library);

#[test]
fn every_case_is_run() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/cases");
    let here = include_str!("language.rs");
    let list = here.split("cases!(").nth(1).unwrap().split(')').next().unwrap().split(' ').collect::<Vec<_>>();
    for file in std::fs::read_dir(dir).unwrap() {
        let name = file.unwrap().file_name().into_string().unwrap();
        assert!(list.contains(&name.trim_end_matches(".lua")), "{name} is not in the list of cases");
    }
}

#[test]
fn a_script_gets_its_arguments() {
    let src = b"print(arg[0], arg[1], arg[2], arg[3], #arg) print(select('#', ...), ...)";
    let (status, out, err) = run(src, "dir/script.lua", &["one", "two words"]);
    assert_eq!((status, err.as_str()), (0, ""));
    assert_eq!(out, "dir/script.lua\tone\ttwo words\tnil\t2\n2\tone\ttwo words\n");
}

#[test]
fn an_error_ends_a_program() {
    let failed = ZippStatus::RuntimeError as i32;
    let run = |src: &str| run(src.as_bytes(), "x.lua", &[]);
    let error = |message: &str| (failed, "a\n".to_owned(), message.to_owned());
    assert_eq!(run("print('a')\nlocal t\nprint(t.x)"), error("x.lua:3: attempt to index a nil value (local 't')"));
    assert_eq!(run("print('a') error('no position', 0)"), error("no position"));
    assert_eq!(run("print('a') error({code = 1})"), error("(error object is a table value)"));
    assert_eq!(run("print('a') os.exit(3)"), error("exit status 3"));
    assert_eq!(run("print('a') os.exit(true) print('b')"), (0, "a\n".to_owned(), String::new()));
}

#[test]
fn a_program_with_a_syntax_error_does_not_start() {
    let (status, out, err) = run(b"print('a')\nlocal x = = 1", "x.lua", &[]);
    assert_eq!((status, out.as_str()), (ZippStatus::CompileError as i32, ""));
    assert_eq!(err, "x.lua:2: unexpected symbol near '='");
}
