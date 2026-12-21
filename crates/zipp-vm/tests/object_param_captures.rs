//! Capture unwritten destructured parameters only after the parameter
//! prologue has extracted them, including proxy traps or getters.

#[test]
fn fixed_key_param_avoids_an_entry_cell() {
    let source = "function test(list, {adapter: lookup}) { return list?.every(x => lookup(x)); }";
    let code = zipp_vm::compile_to_text(source, false).unwrap();
    assert!(!code.contains("MakeCell {"), "{code}");
    for pattern in [
        "{[key]: lookup}",
        "{adapter: lookup = fn}",
        "{adapter: lookup}, x = () => lookup",
    ] {
        let code =
            zipp_vm::compile_to_text(&source.replace("{adapter: lookup}", pattern), false).unwrap();
        assert!(code.contains("MakeCell"), "{code}");
    }
}

#[test]
fn callbacks_observe_extraction_order_captures_and_writes() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        let trace = "";
        function check(list, {adapter: test, flag}) {
            return list?.every(x => test(x) && flag);
        }
        const opts = {
            get adapter() { trace += "a"; return x => x > 0; },
            get flag() { trace += "f"; return true; }
        };
        console.log(check(null, opts), trace, check([1], opts), trace);
        const args = {adapter: x => x > 0, flag: true};
        let hits = 0;
        for (let i = 0; i < 3000; ++i) hits += !!check(i & 1 ? [1,2] : null, args);
        console.log(hits);
        function change({v}) { const get = () => v; v++; return [get, x => v = x]; }
        const [get, set] = change({v: 1});
        console.log(get(), set(7), get());
        function later({x}, saved = () => x) { x = 5; return saved(); }
        function direct({x}) { const get = () => x; eval("x = 6"); return get(); }
        function save({x}) { const a = () => () => x; return a(); }
        const obj = {x: 42};
        const read = save(obj);
        obj.x = 0;
        console.log(later(obj), direct(obj), read());
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        ["undefined af true afaf", "1500", "2 7 7", "5 6 42"]
    );
}
