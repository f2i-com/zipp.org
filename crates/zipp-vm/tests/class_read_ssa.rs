//! Split class method reads capture both the receiver and the method before
//! evaluating arguments, even when evaluation exits optimized code.

#[test]
fn class_read_captures_method_before_argument_getter() {
    let out = zipp_vm::run(
        r#"
        class Base {
            constructor(x) { this.x = x; }
            plus(y) { return this.x + y; }
        }
        class Child extends Base {}
        class Alt extends Base {
            plus(y) { return this.x - y; }
        }
        const items = [new Child(4), new Child(5)], args = [3, 8];
        function callAt(i) { return items[i].plus(args[i]); }
        for (let i = 0; i < 6000; ++i) {
            if (callAt(i & 1) !== ((i & 1) ? 13 : 7)) throw i;
        }
        let reads = 0;
        Object.defineProperty(args, 1, { get() {
            ++reads;
            Base.prototype.plus = function(y) { return this.x * y; };
            return 9;
        } });
        console.log(callAt(1), reads, callAt(0));
        items[0] = new Alt(18);
        console.log(callAt(0), reads);
        items[0].plus = function(v) { return this.x * 100 + v; };
        console.log(callAt(0));
        Object.defineProperty(items[1], 'plus', { get() { throw 'stop'; } });
        try { callAt(1); } catch (e) { console.log(e, reads); }
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["14 1 12", "15 1", "1803", "stop 1"]);
}

#[test]
fn class_read_miss_publishes_the_live_receiver() {
    let out = zipp_vm::run(
        r#"
        class Item {
            constructor(x) { this.x = x; }
            add(y) { return this.x + y; }
        }
        const items = [new Item(1), new Item(10)], args = [2, 20];
        function callAt(i) { return items[i].add(args[i]); }
        for (let i = 0; i < 6000; ++i) {
            if (callAt(i & 1) !== ((i & 1) ? 30 : 3)) throw i;
        }
        let reads = 0;
        Object.defineProperty(items[1], 'add', { get() {
            ++reads;
            const self = this;
            return function (v) { return this === self ? this.x * v : -1; };
        } });
        console.log(callAt(1), callAt(0), callAt(1), reads);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["200 3 200 2"]);
}
