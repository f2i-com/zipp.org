//! Coalescing adjacent `Promise.all` fulfillment jobs must preserve every
//! observable reaction order, even when the queue already contains work.
//!
//! Node v24.12.0 supplied the expected tag sequence for unrelated jobs,
//! late attachment, pending inputs, nested combinators and rejection.

const SRC: &str = include_str!("combinator_job_order.js");

const EXPECTED: &str = "A:g1|g2|g3|all,B:g1|all,C:g|all,G:empty|g1|one,\
D:g1|release|all,E:g1|g2|all,F:g1|g2|outer,H:thenCalled|g1|all,\
I:g1|g2|caught,J:g1|settled|race|any";

#[test]
fn eager_combinator_preserves_every_observable_job_order() {
    let out = zipp_vm::run(SRC).expect("source compiles");
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, vec![EXPECTED.to_string()]);
}
