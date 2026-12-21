//! Each function has four arguments to exercise windowed Tier O. A caller
//! can skip a call entirely or take it with heap and numeric values live.

fn check(source: &str, expected: &[&str]) {
    let out = zipp_vm::run(source).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn sibling_dispatch_arms_and_getter_fallback() {
    check(
        r#"
        "use strict";
        function dispatch(s, word, space, start) {
            const token = s.current;
            const kind = token.kind;
            if (kind === word) s.handler.word(token);
            else if (kind === 1) s.handler.other(s.current);
            else if (kind === space) s.handler.space(token);
            s.current = null;
            return start + 1;
        }
        const tokens = [{kind:0}, {kind:1}, {kind:2}];
        let total = 0;
        const s = {
            current: null,
            handler: {
                word(t) { total += t.kind + 1; },
                other(t) { total += t.kind + 10; },
                space(t) { total += t.kind + 100; }
            }
        };
        for (let i = 0; i < 300; i++) {
            s.current = tokens[i % 3];
            dispatch(s, 0, 2, i);
        }
        console.log(total, s.current === null);
        const fresh = {kind: 8};
        let trace = '';
        Object.defineProperty(s.handler, "other", {
            get() {
                trace += 'G';
                s.current = fresh;
                return function(t) { trace += this === s.handler ? 'C' : 'X'; throw t; };
            }
        });
        s.current = tokens[1];
        try { dispatch(s, 0, 2, 3); }
        catch (e) { console.log(trace, e === fresh, s.current === fresh); }
        s.current = tokens[2];
        console.log(dispatch(s, 0, 2, 9), total, s.current === null);
        "#,
        &["11400 true", "GC true true", "10 11502 true"],
    );
}

#[test]
fn selected_object_and_scale_survive_calls_and_phi_moves() {
    check(
        r#"
        "use strict";
        function choose(s, n, mode, handler) {
            const old = s.current;
            const scale = n * 0.5 + 1.25;
            let selected;
            if (mode === 0) {
                handler.touch();
                selected = old;
            } else if (mode === 1) {
                selected = handler.make(old);
            } else {
                selected = s.other;
            }
            return selected.value + scale;
        }
        const s = { current: {value: 10}, other: {value: 20} };
        const h = { touch() {}, make(obj) { return {value: obj.value + 5}; } };
        let total = 0;
        for (let i = 0; i < 300; i++) total += choose(s, 3, i % 3, h);
        console.log(total);
        let calls = 0;
        h.touch = function() {
            calls++;
            s.current = {value: 50};
            for (let i = 0; i < 60; i++) s.other = {value:i};
        };
        console.log(choose(s, 4, 0, h), calls);
        console.log(choose(s, 7, 1, h), choose(s, 9, 2, h));
        Object.defineProperty(s.other, "value", { get() { calls++; throw this; } });
        try { choose(s, 6, 2, h); }
        catch (e) { console.log(e === s.other, calls); }
        "#,
        &["5325", "13.25 1", "59.75 64.75", "true 2"],
    );
}

#[test]
fn live_edges_under_gc_and_forced_exits() {
    for (case, flag, value) in [
        (
            "selected_object_and_scale_survive_calls_and_phi_moves",
            "ZIPP_GC_STRESS",
            "1",
        ),
        (
            "sibling_dispatch_arms_and_getter_fallback",
            "ZIPP_OPT_DEOPT_EVERY",
            "11",
        ),
    ] {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", case, "--nocapture"])
            .env(flag, value)
            .env("ZIPP_NURSERY_VERIFY", "1")
            .env_remove("ZIPP_NOJIT")
            .env_remove("ZIPP_NO_OPT")
            .env_remove("ZIPP_NO_OPT_BRANCH_CALL_LIVENESS")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{case}\n{stdout}\n{stderr}"
        );
    }
}
