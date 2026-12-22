//! Builtins calling builtins, with no interpreted frame between them: each is a
//! level of Rust recursion the guest chooses the depth of, and running out has
//! to be the RangeError Node throws, not the end of the process.

const SHAPES: &[(&str, &str)] = &[
    ("toString is a String method", "String({ toString: String.prototype.trim })"),
    ("a method call that converts its receiver", "({ toString: String.prototype.trim, trim: String.prototype.trim }).trim()"),
    ("toString is Array.prototype.join over itself through Reflect.apply",
     "const o = { toString() {} }; o.toString = Function.prototype.call.bind(String.prototype.trim, o); String(o)"),
    ("then is Promise.prototype.catch",
     "const p = Promise.resolve(); p.then = Promise.prototype.catch; p.catch()"),
    ("a proxy handler that inherits its proxy",
     "const h = {}, p = new Proxy({}, h); Object.setPrototypeOf(h, p); 'x' in p"),
    ("a proxy that is its handler's trap",
     "const h = {}, p = new Proxy(function () {}, h); h.apply = p; p()"),
    ("a deep chain of proxies trapped by Reflect",
     "let p = () => 1; for (let i = 0; i < 100000; i++) p = new Proxy(p, Reflect); p()"),
    ("iterator helpers over iterator helpers",
     "let i = [1, 2, 3].values(); for (let k = 0; k < 100000; k++) i = i.map(x => x); i.next()"),
    ("closing iterator helpers over iterator helpers",
     "let i = [1, 2, 3].values(); for (let k = 0; k < 100000; k++) i = i.filter(x => x); i.return()"),
    ("a bound function of a bound function",
     "let f = () => 1; for (let i = 0; i < 100000; i++) f = f.bind(null); f()"),
];

fn program() -> String {
    let mut out = String::new();
    for (name, body) in SHAPES {
        // Node runs some of these to the end on a larger stack; what matters is
        // an answer or a RangeError, and an engine that goes on working.
        out.push_str(&format!(
            "try {{ {body}; console.log('ran'); }} catch (e) {{ console.log(e instanceof RangeError ? 'range' : 'other ' + e, {name:?}); }}\n"
        ));
    }
    out.push_str(
        "{ let i = [1, 2, 3].values(); for (let k = 0; k < 100; k++) i = i.map(x => x + 1); console.log([...i].join()); }\n\
         { let b = []; for (let i = 0; i < 60; i++) b = [b]; console.log(JSON.stringify(b.flat(Infinity))); }\n",
    );
    out
}

/// What the program prints, on a thread that declares its stack or does not.
fn run_here(stack: usize, declare: bool) {
    let out = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            if declare {
                zipp_vm::set_native_stack_bytes(stack);
            }
            zipp_vm::run(&program()).expect("compiles")
        })
        .expect("thread")
        .join()
        .expect("no panic");
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output.len(), SHAPES.len() + 2, "{:?}", out.output);
    for line in &out.output[..SHAPES.len()] {
        assert!(line == "ran" || line.starts_with("range"), "{:#?}", out.output);
    }
    assert_eq!(out.output[SHAPES.len()..], ["101,102,103", "[]"]);
}

#[test]
fn builtin_call_depth_child() {
    match std::env::var("ZIPP_BUILTIN_DEPTH_CHILD").as_deref() {
        Ok("declared") => run_here(64 << 20, true),
        Ok("undeclared") => run_here(64 << 20, false),
        _ => {}
    }
}

/// In a process of its own: what this guards against ends the process.
fn run_child(kind: &str, env: &[(&str, &str)]) {
    let mut cmd = std::process::Command::new(std::env::current_exe().expect("test binary"));
    cmd.args(["--exact", "builtin_call_depth_child", "--nocapture"])
        .env("ZIPP_BUILTIN_DEPTH_CHILD", kind)
        .env_remove("ZIPP_NOJIT");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("re-run test binary");
    assert!(
        out.status.success(),
        "{kind} {env:?}: {}\n{}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn runaway_builtin_recursion_is_a_range_error() {
    if std::env::var_os("ZIPP_BUILTIN_DEPTH_CHILD").is_some() {
        return;
    }
    for kind in ["declared", "undeclared"] {
        run_child(kind, &[]);
        run_child(kind, &[("ZIPP_NOJIT", "1")]);
    }
}

/// `flat` holds its place in every array it is inside of, so what it flattens
/// can contain one array many times over, or nest deeper than any stack.
#[test]
fn flat_infinity_takes_shared_and_deep_arrays() {
    let out = zipp_vm::run(
        "let b = []; for (let i = 0; i < 16; i++) b = [b, b]; console.log(b.flat(Infinity).length);\n\
         let c = [1]; for (let i = 0; i < 12; i++) c = [c, c]; console.log(c.flat(Infinity).length);\n\
         b.length = 0; console.log(b.flat(Infinity).length);",
    )
    .expect("compiles");
    assert_eq!(out.error, None);
    assert_eq!(out.output, ["0", "4096", "0"]);
}
