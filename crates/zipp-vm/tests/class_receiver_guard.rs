//! Exercise both halves of the packed class guard and both invalidation
//! checks after a method and getter have been optimized.

#[test]
fn class_reads_follow_the_live_receiver_and_prototype() {
    let src = r#"
        class A {
            constructor(x) { this.x = x; }
            value() { return this.x + 1; }
            get doubled() { return this.x * 2; }
        }
        class B extends A {
            value() { return this.x + 10; }
            get doubled() { return this.x * 3; }
        }
        class C extends A {}
        function read(o) { return o.value() + o.doubled; }
        function load(o) { return o.value; }
        function warm(o) {
            let sum = 0;
            for (let i = 0; i < 3000; ++i) sum += read(o) + load(o).call(o);
            return sum;
        }
        const a = new A(2), b = new B(2), c = new C(2);
        console.log(warm(a), warm(b), warm(c));
        a.value = () => 30;
        Object.defineProperty(a, 'doubled', {value: 40, configurable: true});
        console.log(read(a), read(c), load(a)());
        delete a.value;
        delete a.doubled;
        console.log(warm(c));
        A.prototype.value = function () { return this.x + 20; };
        Object.defineProperty(A.prototype, 'doubled', {get() { return this.x * 4; }});
        console.log(read(a), read(b), read(c), load(c).call(c));
        Object.setPrototypeOf(c, B.prototype);
        console.log(read(c), load(c).call(c));
        let hits = 0;
        const proxy = new Proxy(b, {
            get(o, k) { ++hits; return o[k]; }
        });
        console.log(read(proxy), hits);
    "#;
    let run = zipp_vm::run(src).unwrap();
    assert!(run.error.is_none(), "{:?}", run.error);
    assert_eq!(
        run.output,
        [
            "30000 90000 30000",
            "70 7 30",
            "30000",
            "30 18 30 22",
            "18 12",
            "18 3"
        ]
    );
}

#[test]
fn polymorphic_slots_share_arms_and_cross_the_disp8_boundary() {
    let run = zipp_vm::run(
        r#"
        function make(n) {
            const o = {};
            for (let i = 0; i < n; ++i) o["f" + i] = i;
            o.x = n;
            return o;
        }
        function read(o) { return o.x; }
        function write(o, n) { o.x = n; }
        const rows = [{x: 10}, {x: 20, a: 1}, make(15), make(16), {a: 1, x: 2}];
        for (let i = 0; i < 10000; ++i) {
            const row = rows[i % rows.length];
            write(row, read(row) + 1);
        }
        console.log(...rows.map(read), rows[2].f14, rows[3].f15);
        let count = 0;
        const other = {get x() { return ++count; }, set x(v) { count += v; }};
        write(other, read(other) + 2);
        console.log(count, read({}), read(rows[0]));
        "#,
    )
    .unwrap();
    assert!(run.error.is_none(), "{:?}", run.error);
    assert_eq!(
        run.output,
        ["2010 2020 2015 2016 2002 14 15", "4 undefined 2010"]
    );
}

// The caller sees step directly and through wrapped. Step exceeds the
// nested planning limit, but its direct site can inline the predicate.
#[test]
fn shared_method_rechecks_nested_predicate_without_replaying_effects() {
    let out = zipp_vm::run(
        r#"
        let hits = 0;
        class Scanner {
            accepts(x) { return x < 3; }
            step(x) {
                if (this.accepts(x)) return 10 + x;
                if (x === 5) return 50;
                if (x === 4) return 40;
                return this.onOther(x);
            }
            wrapped(x) { return this.step(x) + 1; }
            onOther(x) { ++hits; return -x; }
        }
        function direct(s, x) { return x & 1 ? s.wrapped(x) : s.step(x); }
        function loop(s) {
            let sum = 0;
            for (let i = 0; i < 12000; ++i) sum += direct(s, i % 6);
            console.log(sum, hits);
        }
        const a = new Scanner();
        loop(a);
        Scanner.prototype.accepts = function (x) { ++hits; return x >= 4; };
        loop(a);
        Object.defineProperty(a, 'accepts', {get() { ++hits; throw 'stop'; }});
        try { direct(a, 2); } catch (e) { console.log(e, hits); }
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["246000 2000", "52000 22000", "stop 22001"]);
}
