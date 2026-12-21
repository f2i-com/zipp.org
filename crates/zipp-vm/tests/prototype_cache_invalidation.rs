//! Prototype cache entries must stay valid for the operation using them.

#[test]
fn has_property_cache_does_not_supply_a_slot_for_computed_access() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function check(key) {
            const obj = Object.create({ inherited: 42 });
            obj.first = 10;
            console.log(key in obj, obj[key]);
            obj[key] = 8;
            console.log(obj.first, obj[key], Object.hasOwn(obj, key));
        }
        check("inherited");
        check("missing");
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        ["true 42", "10 8 true", "false undefined", "10 8 true"]
    );
}

#[test]
fn has_property_tracks_inherited_accessors_and_prototype_changes() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        const proto = {};
        const obj = Object.create(proto);
        obj.first = 10;
        const key = "answer";
        let gets = 0, sets = 0;
        console.log(key in obj, obj[key]);
        Object.defineProperty(proto, key, {
            configurable: true,
            get() { gets++; return this.first + 1; },
            set(v) { sets++; this.saved = v; }
        });
        if (key in obj) obj[key] = 42;
        console.log(gets, sets, obj.first, obj.saved, Object.hasOwn(obj, key));
        console.log(key in obj, obj[key], gets);
        delete proto[key];
        console.log(key in obj, obj[key]);
        Object.setPrototypeOf(obj, { answer: 7 });
        console.log(key in obj, obj[key]);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            "false undefined",
            "0 1 10 42 false",
            "true 11 1",
            "false undefined",
            "true 7"
        ]
    );
}

#[test]
fn spread_rechecks_the_iterator_after_prototype_mutation() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        class List extends Array {}
        const a = new List(1, 2, 3);
        console.log([...a].join(","));
        List.prototype[Symbol.iterator] = function* () { yield 42; };
        console.log([...a].join(","));

        const proto = Object.create(Array.prototype);
        const b = Object.setPrototypeOf([1, 2, 3], proto);
        function spread(values) { return [0, ...values].join(","); }
        for (let i = 0; i < 512; i++) {
            if (spread(b) !== "0,1,2,3") throw i;
        }
        let gets = 0;
        Object.defineProperty(proto, Symbol.iterator, {
            configurable: true,
            get() {
                gets++;
                return function* () { yield 7; };
            }
        });
        console.log(spread(b), gets);
        delete proto[Symbol.iterator];
        console.log(spread(b), gets);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["1,2,3", "42", "0,7 1", "0,1,2,3 1"]);
}
