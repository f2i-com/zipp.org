//! Inlining send resolves the nested method to a constant. Its lookup still
//! precedes argument evaluation, even when the conversion exits compiled code.

const WARM: &str = r#"
"use strict";
class Receiver {
    constructor() { this.id = "r"; }
    accept(kind, text) { return text; }
    send(cp) {
        const kind = cp === 32 ? 2 : 1;
        return this.accept(kind, String.fromCodePoint(cp));
    }
}
function send(w, cp) { return w.send(cp); }
const r = new Receiver();
for (let i = 0; i < 1500; ++i) {
    if (send(r, 65) !== "A") throw i;
}
"#;

fn check(body: &str, expected: &[&str]) {
    let out = zipp_vm::run(&[WARM, body].concat()).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn replacement_and_shadowing_survive_collection() {
    check(
        r#"
        $262.gc();
        console.log(send(r, 66));
        Receiver.prototype.accept = function(kind, text) {
            return this.id + kind + text;
        };
        $262.gc();
        console.log(send(r, 67));
        r.accept = function(kind) { return "own" + kind; };
        console.log(send(r, 32));
        delete r.accept;
        console.log(send(r, 68));
        Receiver.prototype.accept = null;
        try { send(r, 69); } catch (e) { console.log(e instanceof TypeError); }
        "#,
        &["B", "r1C", "own2", "r1D", "true"],
    );
}

#[test]
fn argument_exit_keeps_the_captured_method_and_never_replays_conversion() {
    check(
        r#"
        let conversions = 0, calls = 0;
        const cp = {valueOf() {
            ++conversions;
            Receiver.prototype.accept = function(kind, text) {
                ++calls;
                return this.id + text;
            };
            $262.gc();
            return 0x1f642;
        }};
        console.log(send(r, cp).codePointAt(0), conversions, calls);
        console.log(send(r, 70), calls);
        const signal = {};
        try {
            send(r, {valueOf() { ++conversions; throw signal; }});
        } catch (e) { console.log(e === signal, conversions, calls); }
        "#,
        &["128578 1 0", "rF 1", "true 2 1"],
    );
}

#[test]
fn live_prototype_reads_follow_new_names_and_ancestor_replacements() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        class Parent {}
        class Child extends Parent {}
        const r = new Child();
        function read(x) { return x.name; }
        for (let i = 0; i < 1500; ++i) {
            if (read(r) !== undefined) throw i;
        }
        Parent.prototype.name = "one";
        console.log(read(r));
        Parent.prototype.name = "two";
        console.log(read(r));
        Child.prototype.name = "three";
        console.log(read(r));
        Child.prototype.name = "four";
        console.log(read(r));
        delete Child.prototype.name;
        console.log(read(r));
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["one", "two", "three", "four", "two"]);
}

#[test]
fn inherited_method_reads_follow_changes_between_data_and_accessors() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        class Parent {
            decode(n) { return n; }
        }
        class Child extends Parent {
            constructor() { super(); this.offset = 10; }
        }
        function call(r, n) {
            const fn = r.decode;
            return fn.call(r, n);
        }
        const r = new Child();
        for (let i = 0; i < 1500; ++i) {
            if (call(r, i) !== i) throw i;
        }
        const p = Parent.prototype;
        p.decode = function(n) { return this.offset + n; };
        console.log(call(r, 2));
        p.decode = function(n) { return this.offset - n; };
        $262.gc();
        console.log(call(r, 3));
        let reads = 0;
        Object.defineProperty(p, "decode", {
            configurable: true,
            get() {
                ++reads;
                return function(n) { return this.offset * n; };
            }
        });
        console.log(call(r, 4), call(r, 5), reads);
        Object.defineProperty(p, "decode", {value: undefined, configurable: true, writable: true});
        try { call(r, 0); } catch (e) { console.log(e instanceof TypeError); }
        p.decode = function(n) { return n * n; };
        console.log(call(r, 6), reads);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["12", "7", "40 50 2", "true", "36 2"]);
}

#[test]
fn cached_defaults_follow_computed_writes_and_reflect_receivers() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        class Options {}
        class Child extends Options {}
        const p = Options.prototype, q = Child.prototype;
        p.enabled = false;
        q.defined = true;
        const a = new Child(), b = new Child();
        function read(o) { return o.enabled; }
        for (let i = 0; i < 1500; ++i) {
            if (read(a) !== false) throw i;
        }
        const key = ["en", "abled"].join("");
        p[key] = true;
        console.log(read(a), read(b));
        console.log(Reflect.set(p, key, "parent"), read(a));
        console.log(Reflect.set(p, key, "own", a), read(a), read(b));
        q[key] = "child";
        console.log(read(a), read(b));
        delete a[key];
        console.log(Reflect.set(q, key, "updated"), read(a), read(b));
        p[key] = "hidden";
        console.log(read(a));
        delete q[key];
        console.log(read(a), read(b));
        Object.assign(p, {enabled: 99});
        console.log(read(a));
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            "true true",
            "true parent",
            "true own parent",
            "own child",
            "true updated updated",
            "updated",
            "hidden hidden",
            "99"
        ]
    );
}

#[test]
fn already_modified_class_method_can_change_again_under_a_shadow() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        class Base {
            accept(n) { return n; }
        }
        class Derived extends Base {}
        const base = Base.prototype, child = Derived.prototype;
        child.marker = 1;
        const r = new Derived();
        function run(o) { const fn = o.accept; return fn.call(o, 4); }
        for (let i = 0; i < 1500; ++i) {
            if (run(r) !== 4) throw i;
        }
        base.accept = n => n + 1;
        console.log(run(r));
        const key = "acc" + "ept";
        base[key] = n => n + 2;
        console.log(run(r));
        Reflect.set(base, key, n => n + 3);
        console.log(run(r));
        child[key] = n => n + 4;
        console.log(run(r));
        base[key] = n => n + 5;
        console.log(run(r));
        delete child[key];
        $262.gc();
        console.log(run(r));
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["5", "6", "7", "8", "8", "9"]);
}

#[test]
fn lazily_materialized_child_prototype_shadows_a_cached_ancestor() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        class Parent {}
        class Child extends Parent {}
        Object.defineProperty(Parent.prototype, "hidden", {
            value: "base", writable: false, configurable: true
        });
        const child = new Child();
        function read(x) { return x.hidden; }
        for (let i = 0; i < 1500; ++i) {
            if (read(child) !== "base") throw i;
        }
        Object.defineProperty(Child.prototype, "hidden", {
            value: "child", writable: true, configurable: true
        });
        console.log(read(child), child.hidden);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["child child"]);
}
