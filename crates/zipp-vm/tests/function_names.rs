//! An anonymous function takes the name of the identifier it is assigned to,
//! and none through a parenthesized one, in every kind of assignment.

#[test]
fn a_parenthesized_target_does_not_name_a_function() {
    let out = zipp_vm::run(
        r#"
let a, names = [];
const note = () => { names.push(a.name); a = undefined; };
a = function () {}; note(); (a) = function () {}; note();
a ??= () => 1; note(); (a) ??= () => 1; note();
[a = () => 1] = []; note(); [(a) = () => 1] = []; note();
({ a = () => 1 } = {}); note(); ({ x: (a) = () => 1 } = {}); note();
for ([a = class {}] of [[]]) note(); for ([(a) = class {}] of [[]]) note();
console.log(names.join("|"));
"#,
    )
    .expect("compiles");
    assert_eq!(out.error, None);
    assert_eq!(out.output, ["a||a||a||a||a|"]);
}
