//! Semantics and mode coverage for direct construction of an intrinsic
//! `Promise.resolve(primitive)` result in the Fulfilled state.
//!
//! The lane is deliberately narrower than JavaScript's notion of primitive:
//! it accepts only non-heap `Value`s. Strings, symbols, bigints, promises,
//! thenables, subclasses, foreign-realm promises, and anything with observable
//! constructor/prototype behavior retain the full resolution algorithm.

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(
        out.error.is_none(),
        "unexpected runtime error: {:?}",
        out.error
    );
    out.output
}

#[test]
fn numeric_reactions_keep_fifo_order_and_observable_calls() {
    let log = run_ok(r#"
        const events = ["sync"];
        const log = x => events.push(String(x));
        Promise.resolve(7).then(x => x + 17).then(log);
        Promise.resolve().then(() => log("tick"));
        Promise.reject(10).catch(x => x - 4).then(log);
        Promise.resolve(-0).then(x => x * 2).then(x => log(Object.is(x, -0)));
        Promise.resolve(18).then(x => x % 7 === 4).then(log);
        Promise.resolve(5).then((x, y) => x + y).then(log);
        Promise.resolve("5").then(x => x + 1).then(log);
        Promise.resolve({ valueOf() { throw "coercion"; } }).then(x => x + 1).catch(log);
        const proxied = new Proxy(x => x + 1, {
          apply(target, self, args) { return self === undefined ? args[0] * 3 : -1; }
        });
        Promise.resolve(9).then(proxied).then(log);
        Promise.resolve().then(() => {}).then(() => console.log(events.join("|")));
        events.push("queued");
    "#);
    assert_eq!(log, ["sync|queued|tick|24|6|true|true|NaN|51|coercion|27"]);
}

#[test]
fn numeric_reactions_publish_all_subscribers_in_job_order() {
    let lines = run_ok(r#"
        const events = [];
        const result = Promise.resolve(3).then(x => x * 4);
        result.then(x => x + 1).then(v => events.push("a" + v));
        result.then(v => events.push("b" + v));
        Promise.resolve().then(() => events.push("tick"));
        Promise.reject(6).catch(x => x + 2).then(v => events.push("c" + v));
        Promise.resolve().then(() => {}).then(() => {}).then(() => {
            console.log(events.join(","));
        });
    "#);
    assert_eq!(lines, ["tick,b12,c8,a13"]);
}

#[test]
fn capabilities_preserve_custom_settlers_and_first_resolution() {
    let log = run_ok(r#"
        const events = [];
        function Cap(executor) {
          executor(x => events.push("ok" + x), x => events.push("err" + x));
        }
        const c = Promise.withResolvers();
        c.resolve({ then(resolve, reject) { resolve(4); reject(2); throw 7; } });
        c.reject(5);
        c.promise.then(v => console.log(v));
        Promise.reject.call(Cap, 6);
        Promise.try.call(Cap, (a, b) => { throw a + b; }, 1, 2);
        Promise.try.call(Cap, (a, b) => a + b, 3, 5);
        console.log(events.join("|"));
    "#);
    assert_eq!(log, ["err6|err3|ok8", "4"]);
}

#[cfg(feature = "meter-only")]
#[test]
fn unary_reaction_has_the_same_meter_boundaries_as_coerced_input() {
    // Both scripts execute the same operations. Only the number input
    // qualifies for frame-free evaluation. The Boolean takes the JS frame.
    let run = |input: &str, budget| {
        let program = format!(
            "Promise.resolve({input}).then(x => x + 17).then(v => console.log(v));"
        );
        let mut state = zipp_vm::embed::compile_script(&program).expect("compiles");
        state.set_limits(budget, None);
        let completed = state.run_init().is_ok();
        (completed, state.steps_used(), state.take_output())
    };
    let (completed, steps, output) = run("true", u64::MAX);
    assert!(completed);
    assert_eq!(output, ["18"]);
    for budget in 0..=steps + 1 {
        assert_eq!(run("1", budget), run("true", budget), "budget {budget}");
    }
}

#[test]
fn promise_resolve_direct_child() {
    if std::env::var_os("ZIPP_PROMISE_RESOLVE_DIRECT_CHILD").is_none() {
        return;
    }

    let primitives = run_ok(
        r#"
        "use strict";
        var log = [];
        var a = Promise.resolve(7);
        var b = Promise.resolve(7);
        log.push("sync", String(a === b),
                 String(Object.getPrototypeOf(a) === Promise.prototype),
                 String(a instanceof Promise));
        a.then(function (v) { log.push("int:" + v); });
        Promise.resolve(undefined).then(function (v) { log.push("undef:" + String(v)); });
        Promise.resolve(null).then(function (v) { log.push("null:" + String(v)); });
        Promise.resolve(true).then(function (v) { log.push("bool:" + v); });
        Promise.resolve(-0).then(function (v) { log.push("negzero:" + Object.is(v, -0)); });
        Promise.resolve(NaN).then(function (v) { log.push("nan:" + Number.isNaN(v)); });
        Promise.resolve(1.25).then(function (v) { log.push("double:" + v); });
        // These are primitive in JS but heap-backed in Value; they must remain
        // correct on the conservative full path.
        Promise.resolve("heap-string").then(function (v) { log.push(v); });
        Promise.resolve().then(function () { console.log(log.join("|")); });
        "#,
    );
    assert_eq!(
        primitives,
        ["sync|false|true|true|int:7|undef:undefined|null:null|bool:true|negzero:true|nan:true|double:1.25|heap-string"]
    );

    let promise_adoption = run_ok(
        r#"
        "use strict";
        var log = [];
        var p = Promise.resolve(3);
        var reads = 0;
        Object.defineProperty(p, "constructor", {
          configurable: true,
          get: function () { reads++; return Promise; }
        });
        log.push("identity:" + (Promise.resolve(p) === p) + ":" + reads);

        Object.defineProperty(p, "constructor", {
          configurable: true,
          get: function () { reads++; return function Other() {}; }
        });
        var adopted = Promise.resolve(p);
        log.push("fresh:" + (adopted !== p) + ":" + reads);
        adopted.then(function (v) { log.push("adopted:" + v); });
        Promise.resolve().then(function () {}).then(function () {}).then(function () {
          console.log(log.join("|"));
        });
        "#,
    );
    assert_eq!(promise_adoption, ["identity:true:1|fresh:true:2|adopted:3"]);

    // An intrinsic adoption still takes both FIFO turns, whether the
    // source is already fulfilled or waits for a later rejection.
    let ticks = run_ok(
        r#"
        "use strict";
        const log = [];
        const ready = Promise.resolve(7);
        let release;
        const delayed = new Promise(resolve => { release = resolve; });
        const adopted = new Promise(resolve => resolve(ready));
        adopted.then(v => log.push("value" + v));
        new Promise(resolve => resolve(delayed)).catch(e => log.push("error" + e));
        Promise.resolve().then(() => {
          log.push("one");
          release(Promise.reject(8));
        }).then(() => log.push("two")).then(() => log.push("three"))
          .then(() => log.push("four")).then(() => console.log(log.join("/")));
        "#,
    );
    assert_eq!(ticks, ["one/two/value7/three/four/error8"]);

    // The job calls the captured then and checks species at call time.
    // Both operations differ from reading the current method at job time.
    let overrides = run_ok(
        r#"
        "use strict";
        const p = Promise.resolve(1);
        const q = Promise.resolve(2);
        q.then = function(resolve) { console.log("custom"); resolve(3); };
        new Promise(resolve => resolve(p)).then(
          v => console.log("unexpected", v), e => console.log("error", e));
        new Promise(resolve => resolve(q)).then(v => console.log("captured", v));
        delete q.then;
        Object.defineProperty(p, "constructor", {
          configurable: true,
          get() { console.log("lookup"); throw "poisoned"; }
        });
        console.log("sync");
        "#,
    );
    assert_eq!(overrides, ["sync", "lookup", "custom", "error poisoned", "captured 3"]);

    // A fulfilled value can gain a then getter before it is forwarded.
    let forwarding = run_ok(
        r#"
        "use strict";
        const obj = {tag:1};
        const inner = Promise.resolve(obj);
        const outer = new Promise(resolve => resolve(inner));
        outer.then(v => console.log("adopted", v));
        Object.defineProperty(obj, "then", {
          get() {
            console.log("then getter");
            return function (resolve, reject) {resolve("first"); reject("second");};
          }
        });
        Promise.resolve().then(() => console.log("tick"));
        "#,
    );
    assert_eq!(forwarding, ["tick", "then getter", "adopted first"]);

    let thenable_adoption = run_ok(
        r#"
        "use strict";
        var log = [];
        var gets = 0, calls = 0;
        var thenable = {};
        Object.defineProperty(thenable, "then", {
          get: function () {
            gets++;
            return function (resolve) { calls++; resolve(9); };
          }
        });
        Promise.resolve(thenable).then(function (v) {
          log.push("thenable:" + v + ":" + gets + ":" + calls);
        });
        Promise.resolve().then(function () {}).then(function () {}).then(function () {
          console.log(log.join("|"));
        });
        "#,
    );
    assert_eq!(thenable_adoption, ["thenable:9:1:1"]);

    let subclasses = run_ok(
        r#"
        "use strict";
        class P extends Promise {}
        class Q extends Promise {
          static get [Symbol.species]() { return Promise; }
        }
        var p = P.resolve(5);
        var q = Q.resolve(6);
        var qp = q.then(function (x) { return x + 1; });
        console.log((p instanceof P) + ":" + (p instanceof Promise) + ":" +
                    (q instanceof Q) + ":" + (qp instanceof Q) + ":" +
                    (qp instanceof Promise));
        Promise.all([p, qp]).then(function (v) { console.log(v.join(",")); });
        "#,
    );
    assert_eq!(subclasses, ["true:true:true:false:true", "5,7"]);

    let dynamic_identity = run_ok(
        r#"
        "use strict";
        function parameter(Promise) { return Promise.resolve(2); }
        console.log("param:" + parameter({ resolve: function (v) { return v + 40; } }));

        var original = Promise.resolve;
        Promise.resolve = function (v) { return "patched:" + v; };
        console.log(Promise.resolve(3));
        Promise.resolve = original;

        var IntrinsicPromise = Promise;
        Promise = { resolve: function (v) { return "rebound:" + v; } };
        console.log(Promise.resolve(4));
        Promise = IntrinsicPromise;

        function subclass() {
          class Promise extends globalThis.Promise {}
          var p = Promise.resolve(5);
          return (p instanceof Promise) + ":" +
                 (Object.getPrototypeOf(p) === Promise.prototype);
        }
        console.log("subclass:" + subclass());
        "#,
    );
    assert_eq!(
        dynamic_identity,
        ["param:42", "patched:3", "rebound:4", "subclass:true:true"]
    );

    let realms = run_ok(
        r#"
        "use strict";
        var g = $262.createRealm().global;
        console.log("inside:" + g.eval(
          "Object.getPrototypeOf(Promise.resolve(10)) === Promise.prototype"
        ));
        var childLocal = g.Promise.resolve(12);
        console.log("outside:" +
                    (Object.getPrototypeOf(childLocal) === g.Promise.prototype));
        var foreign = g.Promise.resolve(11);
        var local = Promise.resolve(foreign);
        console.log((local === foreign) + ":" + (local instanceof Promise) + ":" +
                    (foreign instanceof Promise));
        local.then(function (v) { console.log("realm:" + v); });
        "#,
    );
    assert_eq!(
        realms,
        [
            "inside:true",
            "outside:true",
            "false:true:false",
            "realm:11"
        ]
    );
}

#[test]
fn promise_resolve_direct_modes_match() {
    if std::env::var_os("ZIPP_PROMISE_RESOLVE_DIRECT_CHILD").is_some() {
        return;
    }
    let exe = std::env::current_exe().expect("test binary path");
    for mode in ["default", "off", "jit", "nojit", "gc", "gc-off", "nojit-gc"] {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(["--exact", "promise_resolve_direct_child", "--nocapture"])
            .env("ZIPP_PROMISE_RESOLVE_DIRECT_CHILD", "1");
        match mode {
            "off" => {
                cmd.env("ZIPP_NO_PROMISE_RESOLVE_DIRECT", "1");
            }
            "jit" => {
                cmd.env("ZIPP_JIT_THRESHOLD", "1");
            }
            "nojit" => {
                cmd.env("ZIPP_NOJIT", "1");
            }
            "gc" => {
                cmd.env("ZIPP_GC_STRESS", "1");
            }
            "gc-off" => {
                cmd.env("ZIPP_GC_STRESS", "1")
                    .env("ZIPP_NO_PROMISE_RESOLVE_DIRECT", "1");
            }
            "nojit-gc" => {
                cmd.env("ZIPP_NOJIT", "1").env("ZIPP_GC_STRESS", "1");
            }
            _ => {}
        }
        let out = cmd.output().expect("re-run test binary");
        assert!(
            out.status.success(),
            "mode {mode} failed:\n--- stdout ---\n{}\n--- stderr ---\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[cfg(feature = "instrument")]
#[test]
fn promise_resolve_direct_meter_child() {
    use zipp_vm::embed;

    if std::env::var_os("ZIPP_PROMISE_RESOLVE_DIRECT_METER_CHILD").is_none() {
        return;
    }
    let mut state = embed::compile_script(
        r#"
        var sum = 0;
        for (var i = 0; i < 2000; i++) {
          Promise.resolve(i).then(function (v) { sum += v; });
        }
        Promise.resolve().then(function () { console.log(sum); });
        "#,
    )
    .expect("meter source compiles");
    state.set_limits(u64::MAX, None);
    state.run_init().expect("meter source runs");
    assert_eq!(state.take_output(), ["1999000"]);
    println!("PROMISE_RESOLVE_DIRECT_STEPS={}", state.steps_used());
}

#[cfg(feature = "instrument")]
#[test]
fn promise_resolve_direct_keeps_exact_metering() {
    if std::env::var_os("ZIPP_PROMISE_RESOLVE_DIRECT_METER_CHILD").is_some() {
        return;
    }
    let exe = std::env::current_exe().expect("test binary path");
    let run = |off: bool| {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args([
            "--exact",
            "promise_resolve_direct_meter_child",
            "--nocapture",
        ])
        .env("ZIPP_PROMISE_RESOLVE_DIRECT_METER_CHILD", "1");
        if off {
            cmd.env("ZIPP_NO_PROMISE_RESOLVE_DIRECT", "1");
        }
        let output = cmd.output().expect("run meter child");
        assert!(
            output.status.success(),
            "meter child failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("PROMISE_RESOLVE_DIRECT_STEPS="))
            .expect("meter marker")
            .parse::<u64>()
            .expect("numeric meter")
    };
    assert_eq!(run(false), run(true), "direct lane must not change gas");
}
