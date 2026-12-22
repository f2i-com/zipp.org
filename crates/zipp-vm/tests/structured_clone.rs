//! `structuredClone`: every kind it copies with what is kept and what is
//! dropped, every kind it refuses, transfer lists (a buffer moved, listed
//! twice, detached, or left alone when the copy fails), getters that change
//! the value being copied, shared references and cycles, and errors. The
//! expected lines are Node 24's.
#![cfg(feature = "node")]

#[test]
fn structured_clone_copies_and_refuses_as_node_does() {
    zipp_vm::set_node_runtime(true, vec!["zipp".into(), "clone.js".into()]);
    let out = zipp_vm::run(include_str!("fixtures/structured_clone.js")).expect("compiles");
    assert_eq!(out.error, None, "after {:#?}", out.output);
    let got = out.output.join("\n");
    let (mut got, mut want) = (got.lines(), include_str!("fixtures/structured_clone.txt").lines());
    loop {
        match (got.next(), want.next()) {
            (None, None) => break,
            (got, want) => assert_eq!(got, want),
        }
    }
}
