//! `console.log`'s format specifiers (`%s %d %i %f %j %o %O %c %%`): what each
//! prints for every kind of value, which conversions run the program's code,
//! and what is left alone. The expected output is Node 24's.

#[test]
fn console_format_specifiers_print_as_node() {
    let out = zipp_vm::run(include_str!("fixtures/console_format.js")).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let got: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    let expected = include_str!("fixtures/console_format.txt");
    for (i, want) in expected.lines().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(want), "line {i}");
    }
    assert_eq!(got.len(), expected.lines().count());
}
