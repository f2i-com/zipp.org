//! Spreads after named initializers must preserve existing slots and append new keys in order.

#[test]
fn append_keeps_order_aliases_and_following_initializers() {
    let out = zipp_vm::run(
        r#"
        function build(p) { return {a: 1, b: 2, ...p}; }
        function finish(p) { return {a: 1, ...p, d: 4}; }
        const source = {c: {n: 3}, d: 4};
        const keep = [];
        for (let i = 0; i < 3000; ++i) {
            const out = build(source);
            if (out.c !== source.c || out.d !== 4) throw i;
            if (!(i % 1000)) keep.push(out);
            if (finish({b: i, c: 3}).b !== i) throw i;
        }
        source.c.n = 8;
        source.c = null;
        keep[0].d = 9;
        $262.gc();
        console.log(Object.keys(keep[0]).join(), keep[1].c.n, keep[2].d, source.d);
        console.log(JSON.stringify(finish({b: 2, c: 3})));
        console.log(JSON.stringify(build({c: 3, a: 5})));
        console.log(JSON.stringify(build({c: 3, d: 4, e: 5})));
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            "a,b,c,d 8 4 4",
            r#"{"a":1,"b":2,"c":3,"d":4}"#,
            r#"{"a":5,"b":2,"c":3}"#,
            r#"{"a":1,"b":2,"c":3,"d":4,"e":5}"#,
        ]
    );
}

#[test]
fn mixed_spread_preserves_key_order_and_retained_values() {
    let out = zipp_vm::run(
        r#"
        function merge(p) { return {a: 1, b: 2, ...p}; }
        function suffix(p) { return {a: 1, b: 2, ...p, d: 4}; }
        const source = {b: {id: 20}, c: 30, a: 10, d: {id: 40}};
        const keep = [];
        for (let i = 0; i < 3000; ++i) {
            const out = merge(source);
            if (out.a !== 10 || out.b !== source.b || out.c !== 30 || out.d !== source.d) throw i;
            if (i % 1000 === 0) keep.push(out);
            if (suffix({b: i, c: 3}).b !== i) throw i;
        }
        source.b.id = 21;
        source.b = source.d = null;
        keep[0].b = 7;
        $262.gc();
        console.log(Object.keys(keep[0]).join(), keep[0].b, keep[1].b.id, keep[2].d.id);
        console.log(JSON.stringify(merge({b: 5, a: 6})));
        console.log(JSON.stringify(suffix({c: 3, b: 7})));
        console.log(JSON.stringify(merge({a: 5, c: 6, d: 7, e: 8})));
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            "a,b,c,d 7 21 40",
            r#"{"a":6,"b":5}"#,
            r#"{"a":1,"b":7,"c":3,"d":4}"#,
            r#"{"a":5,"b":2,"c":6,"d":7,"e":8}"#,
        ]
    );
}

#[test]
fn spread_respects_observable_reads_after_warmup() {
    let out = zipp_vm::run(
        r#"
        function build(p) { return {a: 1, b: 2, ...p}; }
        for (let i = 0; i < 3000; ++i) build({c: i, d: 4});
        let reads = 0;
        const accessor = {get c() { ++reads; delete this.d; $262.gc(); return 3; }, d: 4};
        console.log(JSON.stringify(build(accessor)), reads);
        const sym = Symbol();
        const source = {c: 3, d: 4};
        Object.defineProperty(source, "c", {enumerable: false});
        source[sym] = 5;
        const mixed = build(source);
        console.log(Object.keys(mixed).join(), mixed[sym]);
        const proxy = new Proxy({c: 3, d: 4}, {
            ownKeys() { return ["d", "c"]; },
            get(t, k) { ++reads; return 2 * t[k]; }
        });
        console.log(JSON.stringify(build(proxy)), reads);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            r#"{"a":1,"b":2,"c":3} 1"#,
            "a,b,d 5",
            r#"{"a":1,"b":2,"d":8,"c":6} 3"#,
        ]
    );
}
