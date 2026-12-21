//! The short and full x64 capture sequences must publish identical cells.

fn check(js: &str, expected: &[&str]) {
    let out = zipp_vm::run(js).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn mutable_one_and_two_cell_siblings_keep_identity() {
    check(
        r#"
        "use strict";
        function make(n, step) {
            function bump() { return ++n; }
            function add() { return n += ++step; }
            function read() { return step * 10 + n; }
            return [bump, add, read];
        }
        const keep = make(4, 3);
        for (let i = 0; i < 7000; i++) {
            const next = make(i, 2);
            if (next[0] === keep[0] || next[0]() !== i+1 || next[1]() !== i+4 ||
                next[2]() !== i+34) throw i;
        }
        console.log(keep[0](), keep[1](), keep[2]());
        "#,
        &["5 9 49"],
    );
}

#[test]
fn first_wide_local_slot_and_last_short_slot_do_not_alias() {
    check(
        r#"
        "use strict";
        function make(a,b,c,d,e,f,g,h,i,j,k,l,m,n,o,p) {
            function short() { return ++o + ++a; }
            function wide() { return ++p + ++o; }
            function all() { return a + o + p; }
            return [short, wide, all];
        }
        let saved;
        for (let i = 0; i < 7000; i++) {
            const next = make(i,2,3,4,5,6,7,8,9,10,11,12,13,14,15,100);
            if (next[0]() !== i+17 || next[1]() !== 118 || next[2]() !== i+119) throw i;
            if (i === 3) saved = next;
        }
        console.log(saved[0](), saved[1](), saved[2]());
        "#,
        &["23 121 126"],
    );
}

#[test]
fn arrows_keep_lexical_receivers_and_forwarded_cells() {
    check(
        r#"
        "use strict";
        function make(x, y) {
            const first = () => this.base + ++x;
            const second = () => this.base + x + ++y;
            function outer(z) { return () => ++z + ++x; }
            return [first, second, outer];
        }
        const a = {base:100, make};
        const old = a.make(3, 8);
        const inner = old[2](7);
        for (let i = 0; i < 7000; ++i) {
            const b = {base:i, make};
            const fs = b.make(1, 2);
            if (fs[0]() !== i+2 || fs[1]() !== i+5 || fs[2](4)() !== 8) throw i;
        }
        a.base = 10;
        console.log(old[0].call(null), old[1].call({base:0}), inner(), old[0]());
        "#,
        &["14 23 13 16"],
    );
}
