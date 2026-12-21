//! A warmed WeakMap.set site must still observe live overrides and invalid keys.

#[test]
fn guarded_set_checks_keys_and_method_before_mutating() {
    let out = zipp_vm::run(
        r#"
        class Cache {
            #map = new WeakMap();
            put(k, v) { return this.#map.set(k, v); }
            get(k) { return this.#map.get(k); }
        }
        const cache = new Cache();
        const keys = [];
        for (let i = 0; i < 2000; i++) {
            const k = {i};
            keys.push(k);
            cache.put(k, { i });
        }
        const map = cache.put(keys[0], { i: 77 });
        console.log(cache.get(keys[0]).i, cache.get(keys[1999]).i, map === cache.put(keys[1], 5));
        for (const k of [Symbol("local"), [], function f() {}, Object.freeze({})]) {
            console.log(cache.put(k, 42) === map, cache.get(k));
        }
        let errors = 0;
        for (const k of [null, 1, "text", 1n, 1n << 90n, Symbol.for("global")]) {
            try { cache.put(k, 3); }
            catch (e) { if (e instanceof TypeError) errors++; }
        }
        console.log(errors);
        let calls = 0;
        const original = WeakMap.prototype.set;
        WeakMap.prototype.set = function(k, v) { calls++; return v; };
        console.log(cache.put(keys[1], 8), cache.get(keys[1]));
        WeakMap.prototype.set = original;
        Object.defineProperty(map, "set", {
            configurable: true,
            get() { calls++; return function(k, v) { calls++; return this === map; }; }
        });
        console.log(cache.put("invalid", 11), cache.get(keys[1]), calls);
        delete map.set;
        console.log(cache.put(keys[1], 12) === map, cache.get(keys[1]));
        "#,
    )
    .expect("source compiles");
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(
        out.output,
        [
            "77 1999 true",
            "true 42",
            "true 42",
            "true 42",
            "true 42",
            "6",
            "8 5",
            "true 5 3",
            "true 12",
        ]
    );
}
