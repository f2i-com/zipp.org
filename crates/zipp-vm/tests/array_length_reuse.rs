//! Reusing a guarded field and its length across a branch must preserve
//! each observable read when the receiver or its contents change.

#[test]
fn field_getter_misses_before_the_first_read() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function last(p) {
            if (p.items.length > 0) return p.items[p.items.length - 1];
            return -1;
        }
        const p = { items: [1, 2] };
        let sum = 0;
        for (let i = 0; i < 800; i++) sum += last(p);
        p.items.push(3);
        console.log(sum, last(p), last({ items: [] }));

        // The receiver of the index operation comes from read two, its
        // index from read three. A repeated first read would also be wrong.
        let reads = 0;
        const parts = [[0], [7, 8, 9], [1, 2]];
        const getter = { get items() { return parts[reads++]; } };
        console.log(last(getter), reads);
        const changing = {
            get items() {
                reads++;
                Object.defineProperty(this, "items", { value: [4, 5, 6] });
                return [42];
            }
        };
        console.log(last(changing), reads);
        try {
            last({ get items() { if (++reads === 6) throw "stop"; return [1]; } });
        } catch (e) { console.log(e, reads); }
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["1600 3 -1", "8 3", "6 4", "stop 6"]);
}

#[test]
fn length_miss_and_intervening_writes_observe_new_values() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function last(p) {
            if (p.items.length > 0) return p.items[p.items.length - 1];
            return -1;
        }
        function append(p, x) {
            if (p.items.length > 0) {
                p.items.push(x);
                return p.items[p.items.length - 1];
            }
            return -1;
        }
        const p = { items: [0] };
        let sum = 0;
        for (let i = 1; i <= 600; i++) sum += append(p, i) + last(p);
        console.log(sum, p.items.length);
        let lengths = 0;
        p.items = { get length() { lengths++; p.items = [5, 6, 7]; return 1; } };
        console.log(last(p), lengths);
        p.items = { 0: 20, 1: 21, get length() { return lengths++; } };
        console.log(last(p), lengths);
        p.items = { get length() { lengths++; return 0; } };
        console.log(last(p), lengths);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["360600 601", "7 1", "21 3", "-1 4"]);
}
