//! `%TypedArray%.from` and construction from another typed array
//! (`fixtures/typed_array_from.js`): sources read without their iterator only
//! where that cannot be seen, mapping functions that resize, detach or throw,
//! patched iterators, subclasses. The expected lines are Node 24's.

#[test]
fn from_and_copies_match_the_specification() {
    let outcome = zipp_vm::run(include_str!("fixtures/typed_array_from.js")).expect("compiles");
    assert_eq!(outcome.error, None);
    let expected: Vec<&str> = include_str!("fixtures/typed_array_from.txt").lines().collect();
    assert_eq!(outcome.output, expected);
}
