//! A getter on a built-in subclass may route subsequent misses straight
//! to the slow Get. Its result, receiver and descriptor must stay live.

fn check(js: &str, expected: &[&str]) {
    let out = zipp_vm::run(js).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn subclass_getter_follows_own_shadowing_and_prototype_edits() {
    check(
        r#"
        let calls = 0;
        class Tokens extends Set {
            get value() { ++calls; return this.tag; }
        }
        function read(x) { return x.value; }
        const a = new Tokens(), b = new Tokens();
        a.tag = "first";
        b.tag = "second";
        for (let i = 0; i < 4000; ++i) {
            if (read(a) !== "first") throw i;
        }
        Object.defineProperty(a, "value", {value: "own", configurable: true});
        $262.gc();
        console.log(read(a), read(b), calls);
        delete a.value;
        console.log(read(a), calls);
        Object.defineProperty(Tokens.prototype, "value", {value: "data", configurable: true});
        console.log(read(a), calls);
        delete Tokens.prototype.value;
        console.log(read(a), calls);
        const signal = {};
        Object.defineProperty(Tokens.prototype, "value", {get() { ++calls; throw signal; }});
        $262.gc();
        try { read(b); } catch (e) { console.log(e === signal, calls); }
        "#,
        &[
            "own second 4001",
            "first 4002",
            "data 4002",
            "undefined 4002",
            "true 4003",
        ],
    );
}

#[test]
fn subclass_getter_site_accepts_unrelated_builtin_receivers() {
    check(
        r#"
        class Wrapped extends Map {
            get size() { return 10; }
        }
        function size(x) { return x.size; }
        const wrapped = new Wrapped();
        for (let i = 0; i < 4000; ++i) {
            if (size(wrapped) !== 10) throw i;
        }
        const map = new Map(), set = new Set();
        set.add(1);
        console.log(size(map), size(set), size(wrapped));
        map.set(1, 2);
        set.add(2);
        $262.gc();
        console.log(size(map), size(set), size(new Date()), size({size: 7}), size(wrapped));
        "#,
        &["0 1 10", "1 2 undefined 7 10"],
    );
}
