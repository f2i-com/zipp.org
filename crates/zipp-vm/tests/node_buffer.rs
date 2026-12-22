//! `Buffer`, `atob` and `btoa` as Node has them (`fixtures/node_buffer.js`,
//! whose expected lines are Node 24's), and the Node layer's use of its own
//! built-ins when a program has replaced the global ones
//! (`fixtures/node_patched_globals.js`).
#![cfg(feature = "node")]

fn check(name: &str, source: &str, expected: &str) {
    zipp_vm::set_node_runtime(true, vec!["zipp".into(), name.into()]);
    let outcome = zipp_vm::run(source).expect("compiles");
    assert_eq!(outcome.error, None);
    let lines: Vec<&str> = outcome.output.iter().flat_map(|l| l.lines()).collect();
    for (line, want) in lines.iter().zip(expected.lines()) {
        assert_eq!(*line, want);
    }
    assert_eq!(lines.len(), expected.lines().count());
}

#[test]
fn buffer_encodings_methods_and_errors() {
    check("node_buffer.js", include_str!("fixtures/node_buffer.js"), include_str!("fixtures/node_buffer.txt"));
}

#[test]
fn replaced_globals_do_not_reach_the_node_layer() {
    check(
        "node_patched_globals.js",
        include_str!("fixtures/node_patched_globals.js"),
        include_str!("fixtures/node_patched_globals.txt"),
    );
}
