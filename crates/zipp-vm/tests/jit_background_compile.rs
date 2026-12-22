//! Compiled code is made on helper threads while the program runs on: what
//! happens meanwhile must not reach the program through a body planned
//! before it, and a state may be dropped with compiles under way.
#![cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]

use std::fmt::Write;

fn run_ok(source: &str) -> Vec<String> {
    let out = zipp_vm::run(source).expect("program compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output
}

/// A global becomes a getter at every call around the ones that plan the
/// first body (from call 8) and the optimized one (from call 264) of the
/// function that reads it, and of one that inlines that function. The
/// optimized caller kept adding the old value.
#[test]
fn a_global_becomes_a_getter_while_its_reader_compiles() {
    let changes: Vec<usize> = (6..36).chain(260..300).collect();
    let (mut source, mut expected) = (String::new(), Vec::new());
    for (n, &at) in changes.iter().enumerate() {
        write!(
            source,
            r#"
            globalThis.G{n} = 10;
            function read{n}(x) {{ return x + G{n}; }}
            function call{n}(x) {{ return read{n}(x) * 2; }}
            {{
                let sum = 0;
                for (let i = 0; i < 700; i++) {{
                    if (i === {at}) {{
                        Object.defineProperty(globalThis, "G{n}", {{ get() {{ return 100; }}, configurable: true }});
                    }}
                    sum += call{n}(i & 7);
                }}
                delete globalThis.G{n};
                console.log({at}, sum);
            }}
            "#
        )
        .unwrap();
        let sum: usize = (0..700).map(|i| ((i & 7) + if i < at { 10 } else { 100 }) * 2).sum();
        expected.push(format!("{at} {sum}"));
    }
    assert_eq!(run_ok(&source), expected);
}

/// States end while their functions are still being compiled, on several
/// threads at once.
#[test]
fn states_end_with_compiles_under_way() {
    let mut source = String::from("let total = 0;\n");
    for n in 0..40 {
        write!(
            source,
            "function f{n}(o, i) {{ let s = 0; for (let k = 0; k < 3; k++) s += o.a * k + (i ^ {n}); return s + o.b; }}\n\
             for (let i = 0; i < {}; i++) total = (total + f{n}({{ a: i, b: {n} }}, i)) | 0;\n",
            270 + n
        )
        .unwrap();
    }
    source.push_str("console.log(total);");
    let expected = run_ok(&source);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..12 {
                    assert_eq!(run_ok(&source), expected);
                }
            });
        }
    });
}
