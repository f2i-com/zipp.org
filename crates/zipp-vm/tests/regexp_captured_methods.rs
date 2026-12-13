//! A named read can escape as a value before the RegExp is called.

#[test]
fn null_prototype_ends_method_lookup_after_own_properties() {
    let result = zipp_vm::run(
        r#"
        const r = /x/g;
        function methods() { return [typeof r.exec, typeof r.test, r.lastIndex].join(" "); }
        for (let i = 0; i < 500; i++) methods();
        r.lastIndex = 3;
        Object.setPrototypeOf(r, null);
        console.log(methods());
        r.exec = () => null;
        console.log(methods());
        Object.setPrototypeOf(r, RegExp.prototype);
        console.log(methods());
        "#,
    )
    .unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(
        result.output,
        [
            "undefined undefined 3",
            "function undefined 3",
            "function function 3"
        ]
    );
}

#[test]
fn named_reads_revalidate_the_prototype_and_receiver_after_warmup() {
    let result = zipp_vm::run(
        r#"
        const re = /x/, proto = RegExp.prototype;
        const exec = proto.exec, test = proto.test;
        function read(r) { return [r.exec, r.test]; }
        function check(r, a, b) {
            const [e, t] = read(r);
            if (e !== a || t !== b) throw Error("stale method");
        }
        for (let i = 0; i < 1000; ++i) check(re, exec, test);

        proto.exec = test;
        proto.test = exec;
        check(re, test, exec);
        let gets = 0;
        Object.defineProperty(proto, "exec", {
            configurable: true,
            get() {
                if (this !== re) throw Error("wrong receiver");
                ++gets;
                return test;
            }
        });
        check(re, test, exec);
        delete proto.exec;
        check(re, undefined, exec);
        proto.exec = exec;
        proto.test = test;
        check(re, exec, test);
        re.test = 17;
        check(re, exec, 17);
        delete re.test;
        Object.setPrototypeOf(re, {exec: null, test: 42});
        check(re, null, 42);
        Object.setPrototypeOf(re, proto);
        check(re, exec, test);
        console.log(gets);
        "#,
    )
    .expect("source compiles");
    assert_eq!(result.error, None, "{:?}", result.errput);
    assert_eq!(result.output, ["1"]);
}

#[test]
fn argument_mutation_affects_only_the_second_exec_lookup_in_test() {
    let result = zipp_vm::run(
        r#"
        const re = /x/, proto = RegExp.prototype, orig = proto.exec;
        let calls = 0;
        function patch() {
            proto.exec = function() { ++calls; return null; };
            return "x";
        }
        function scan(change) { return re.exec(change ? patch() : "no"); }
        function probe(change) { return re.test(change ? patch() : "no"); }
        for (let i = 0; i < 1000; ++i) {
            if (scan(false) !== null || probe(false)) throw Error("unexpected match");
        }
        console.log(scan(true)[0], calls);
        proto.exec = orig;
        console.log(probe(true), calls);
        "#,
    )
    .expect("source compiles");
    assert_eq!(result.error, None, "{:?}", result.errput);
    assert_eq!(result.output, ["x 0", "false 1"]);
}
