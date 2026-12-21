//! A one-element map may warm its result slot, but neither the callback
//! nor an observable species lookup can be reordered with the live read.

#[test]
fn one_element_maps_keep_fresh_outputs_and_live_arguments() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function score(v) { return v.score; }
        function run(a) { return a.map(score); }
        const old = run([{score: 42}]);
        for (let i = 0; i < 7000; ++i) {
            const a = [{score: i}];
            const first = run(a);
            a[0] = {score: -1};
            const second = run(a);
            if (first === second || first === old || first[0] !== i || second[0] !== -1)
                throw i;
        }
        let calls = 0;
        const input = [12];
        const result = input.map(function (v, index, array) {
            ++calls;
            array[0] = 99;
            return [v, this.x, index, array === input];
        }, {x: 3});
        console.log(old[0], calls, input[0], result[0].join());
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["42 1 99 12,3,0,true"]);
}

#[test]
fn species_replacement_updates_the_element_before_mapping() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function score(v) { return v + 1; }
        function run(a) { return a.map(score); }
        for (let i = 0; i < 7000; ++i) {
            if (run([i])[0] !== i + 1) throw i;
        }
        const original = Object.getOwnPropertyDescriptor(Array, Symbol.species);
        const source = [8];
        let reads = 0;
        Object.defineProperty(Array, Symbol.species, {
            configurable: true,
            get() { ++reads; source[0] = 35; return Array; }
        });
        const result = run(source);
        Object.defineProperty(Array, Symbol.species, original);
        const hole = run(new Array(1));
        const a = new Array(1);
        Array.prototype[0] = 20;
        const inherited = run(a);
        delete Array.prototype[0];
        console.log(reads, result[0], hole.length, 0 in hole, inherited[0]);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["1 36 1 false 21"]);
}

#[test]
fn throwing_and_nested_callbacks_do_not_reuse_a_reserved_slot() {
    let out = zipp_vm::run(
        r#"
        let hits = 0;
        function read(v) { return v.x; }
        function run(a) { return a.map(read); }
        for (let i = 0; i < 7000; ++i) run([{x: i}]);
        const marker = {};
        let caught = false;
        try { run([{get x() { ++hits; throw marker; }}]); }
        catch (e) { caught = e === marker; }
        const out = run([{get x() { ++hits; return run([{x: 21}]); }}]);
        console.log(hits, caught, out !== out[0], out[0][0]);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["2 true true 21"]);
}
