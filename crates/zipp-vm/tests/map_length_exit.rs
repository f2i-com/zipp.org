//! A mapped array can be dead on the short-input branch and live on every
//! other exit. Keep the call, and decide only after the callback returns.

fn check(src: &str, expected: &str) {
    let result = zipp_vm::run(src).unwrap();
    assert_eq!(result.error, None, "{:?}", result.errput);
    assert_eq!(result.output, [expected]);
}

#[test]
fn callback_can_grow_the_receiver_or_throw() {
    check(
        r#"
        "use strict";
        let seen = 0;
        function key(x) { return x.n; }
        function visit(xs) {
            const ks = xs.map(key);
            for (let i = 1; i < xs.length; ++i) seen += ks[0] + ks.length;
        }
        for (let i = 0; i < 6000; ++i) visit([{n: i}]);
        let calls = 0;
        const a = [{get n() { ++calls; a.push({n: 25}); return 9; }}];
        visit(a);
        const error = {};
        let caught = false;
        try { visit([{get n() { ++calls; throw error; }}]); }
        catch (e) { caught = e === error; }
        visit([{n: 7}, {n: 8}]);
        console.log(seen, calls, caught);
        "#,
        "19 2 true",
    );
}

#[test]
fn map_lookup_species_and_inherited_elements_remain_observable() {
    check(
        r#"
        "use strict";
        let sum = 0, log = "";
        function key(x) { return x.n; }
        function visit(xs) {
            const ks = xs.map(key);
            for (let i = 1; i < xs.length; ++i) sum += ks[0];
        }
        for (let i = 0; i < 6000; ++i) visit([{n: i}]);
        const a = [{n: 1}];
        let published;
        a.constructor = {get [Symbol.species]() {
            log += "s";
            a[0] = {n: 23};
            return function (n) { published = this; log += n; };
        }};
        visit(a);
        const b = [0];
        b.map = function (fn) { log += "m"; this.push(2); return [fn({n: 17})]; };
        visit(b);
        const sparse = new Array(1);
        Array.prototype[0] = {get n() { log += "h"; return 2; }};
        visit(sparse);
        delete Array.prototype[0];
        console.log(log, published[0], sum);
        "#,
        "s1mh 23 17",
    );
}

#[test]
fn distinct_length_source_and_observed_short_result() {
    check(
        r#"
        "use strict";
        let sum = 0;
        function key(x) { return x.n; }
        function separate(xs, ys) {
            const ks = xs.map(key);
            for (let i = 1; i < ys.length; ++i) sum += ks[0];
        }
        function observe(xs) {
            const ks = xs.map(key);
            for (let i = 1; i < xs.length; ++i) sum += ks[i];
            return ks;
        }
        for (let i = 0; i < 6000; ++i) {
            const a = [{n: i}];
            separate(a, a);
            if (observe(a)[0] !== i) throw i;
        }
        separate([{n: 31}], [1, 2]);
        console.log(sum, observe([{n: 7}])[0]);
        "#,
        "31 7",
    );
}
