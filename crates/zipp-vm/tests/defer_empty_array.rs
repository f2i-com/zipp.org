//! A scratch array should be allocated on its first observable use only.

const SCAN: &str = r#"
    "use strict";
    function scan(input) {
        const stack = [];
        let score = 0;
        for (let i = 0; i < input.length; i++) {
            if (input[i] === 1) stack.push(i);
            else if (stack.length > 0) score += stack.pop();
        }
        return score + stack.length;
    }
"#;

#[test]
fn scratch_array_is_created_after_the_branch() {
    let text = zipp_vm::compile_to_text(SCAN, false).unwrap();
    let first = text.find("NewArray {").unwrap();
    assert!(text[..first].contains("JumpIfTrue {"), "{text}");
    let captured = SCAN.replace("let score = 0;", "const read = () => stack; let score = 0;");
    let text = zipp_vm::compile_to_text(&captured, false).unwrap();
    let first = text.find("NewArray {").unwrap();
    assert!(!text[..first].contains("JumpIfTrue {"), "{text}");
}

#[test]
fn indexed_tables_do_not_pay_a_first_use_guard_on_every_read() {
    let src = r#"
        "use strict";
        function lookup(n) {
            const table = [];
            for (let i = 0; i < 16; i++) table.push(i);
            let total = 0;
            for (let i = 0; i < n; i++) total += table[i & 15];
            return total + table.length;
        }
        console.log(lookup(1024));
    "#;
    let code = zipp_vm::compile_to_text(src, false).unwrap();
    assert!(code.contains("GetIndex {"), "{code}");
    assert_eq!(code.matches("NewArray {").count(), 1, "{code}");
    let out = zipp_vm::run(src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["7696"]);
}

#[test]
fn scratch_stack_keeps_its_identity_across_backedges_and_method_calls() {
    let out = zipp_vm::run(&format!(
        "{SCAN}{}",
        r#"
        let hits = 0;
        const empty = [0,0,0], nested = [0,1,1,0,0,1];
        for (let i = 0; i < 3000; i++) hits += scan(i % 2 ? empty : nested);
        console.log(hits);
        const push = Array.prototype.push;
        let first, last, calls = 0;
        Array.prototype.push = function (v) {
            if (calls++ === 0) first = this;
            last = this;
            return push.call(this, v + 10);
        };
        const score = scan(nested), same = first === last;
        const next = scan([1]);
        Array.prototype.push = push;
        console.log(score, same, first === last, calls, first[0], last[0], next);
    "#
    ))
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["6000", "24 true false 4 15 10 1"]);
}
