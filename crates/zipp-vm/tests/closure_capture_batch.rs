//! Captures created in a single activation share their mutable cells. Older
//! closures must keep their own cells when later activations refill the pool.

#[test]
fn captured_cells_survive_refills_and_remain_independent() {
    let result = zipp_vm::run(
        r#"
        function make(n) {
            let a = n, b = n + 1, c = n + 2, d = n + 3;
            let e = { value: n + 4 }, f = n + 5, g = n + 6, h = n + 7;
            function lower() { return a + b + c + d; }
            function upper() { return e.value + f + g + h; }
            function sum() { return lower() + upper(); }
            function bump() { a++; e = { value: e.value + 10 }; }
            return [sum, bump];
        }
        const keep = [];
        for (let n = 0; n < 24000; n++) {
            const pair = make(n);
            if (pair[0]() !== n * 8 + 28) throw n;
            if (n % 1000 === 0) keep.push(pair);
        }
        let total = 0;
        for (let k = 0; k < keep.length; k++) {
            const pair = keep[k];
            if (pair[0]() !== k * 8000 + 28) throw k;
            pair[1]();
            if (pair[0]() !== k * 8000 + 39) throw k;
            total += pair[0]();
        }
        console.log(keep.length, total, keep[0][0]());
        "#,
    )
    .unwrap();
    assert_eq!(result.error, None, "{:?}", result.errput);
    assert_eq!(result.output, ["24 2208936 39"]);
}

#[test]
fn captured_cells_reset_tdz_and_undefined_values() {
    let result = zipp_vm::run(
        r#"
        function build(n) {
            function early() { return later; }
            function read() { return slot; }
            function write(v) { slot = v; }
            let slot;
            if (read() !== undefined) throw 'stale cell';
            write(n);
            let caught = false;
            try { early(); } catch (e) { caught = e.name === 'ReferenceError'; }
            if (!caught) throw 'uninitialized binding';
            let later = n + 7;
            return read() + early();
        }
        let s = 0;
        for (let n = 0; n < 3000; n++) s += build(n);
        console.log(s);
        "#,
    )
    .unwrap();
    assert_eq!(result.error, None, "{:?}", result.errput);
    assert_eq!(result.output, ["9018000"]);
}
