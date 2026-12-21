//! Optimized line splitting must keep the last piece, RegExp statics and
//! live interpreter registers correct when a later operation deoptimizes.

#[test]
fn split_count_and_tail_survive_captured_writes_and_deopts() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function tracker() {
            let line = 1, column = 1, shift = 2;
            function move(input) {
                const text = input || "";
                const parts = text.split(/\r?\n|\r/g);
                const tail = parts[parts.length - 1];
                line += parts.length - 1;
                column = parts.length === 1 ? column + tail.length : 1 + tail.length + shift;
                return text;
            }
            return {
                move,
                reset(l, c, s) { line = l; column = c; shift = s; },
                report() { console.log(line, column); }
            };
        }
        const t = tracker();
        const inputs = ["a", "", "b\r\nc", "\n", "\r\n\r\nabc", "a\rb\nc\r\nd", "\n".repeat(40)];
        for (let i = 0; i < 1400; i++) {
            const s = inputs[i % inputs.length];
            if (t.move(s) !== s) throw i;
        }
        t.report();
        t.move("before\r\nend");
        t.move("!");
        console.log(RegExp.lastMatch === "\r\n", RegExp.rightContext);
        t.report();
        // Overflow at the first addition while the split array is still live.
        t.reset(2147483647, 1, 4);
        t.move("x\n".repeat(42) + "tail");
        t.report();
        // Overflow after the line assignment must not repeat that write.
        t.reset(12, 1, 2147483647);
        t.move("q\r\nxy");
        t.report();
        let reads = 0;
        t.reset({valueOf() { reads++; /second/.exec("second"); return 7; }}, 4, 0);
        t.move("a\nb\rcde");
        t.report();
        console.log(reads, RegExp.lastMatch);
        t.move("a\n😀\ud800");
        t.report();
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            "9401 3",
            "true end",
            "9402 7",
            "2147483689 9",
            "13 2147483650",
            "9 4",
            "1 second",
            "10 4",
        ]
    );
}

#[test]
fn split_guard_declines_before_observable_methods() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function last(text) {
            const parts = text.split(/\r\n|\n|\r/g);
            const tail = parts[parts.length - 1];
            return parts.length + tail.length;
        }
        let sum = 0;
        for (let i = 0; i < 1000; i++) sum += last("one\r\ntwo");
        const old = RegExp.prototype[Symbol.split];
        let calls = 0;
        RegExp.prototype[Symbol.split] = function(text) {
            calls++;
            if (this.lastIndex !== 0) throw "reused";
            this.lastIndex = 123;
            return [text, "end", "tail"];
        };
        const a = last("x"), b = last("y");
        RegExp.prototype[Symbol.split] = old;
        console.log(sum, a, b, calls, last("z"));
        let gets = 0;
        const custom = { get split() {
            gets++;
            return function(re) { calls++; return [re.global ? "ok" : "bad"]; };
        }};
        console.log(last(custom), gets, calls);
        try { last({split: 0}); } catch (e) { console.log(e instanceof TypeError); }
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["5000 7 7 2 2", "3 1 3", "true"]);
}

#[test]
fn escaped_parts_and_captured_separators_keep_real_arrays() {
    let out = zipp_vm::run(
        r#"
        function consume(text) {
            const a = text.split(/\r?\n|\r/g);
            const tail = a[a.length - 1];
            return [a.length, tail, a];
        }
        function captures(s) {
            const a = s.split(/(\r?\n|\r)/);
            const tail = a[a.length - 1];
            return a.length + tail.length;
        }
        let sum = 0;
        for (let i = 0; i < 600; i++) {
            const a = consume("a\nb");
            sum += a[0] + a[1].length + captures("a\nb");
            a[2][1] = "changed";
        }
        const a = consume("a\nb"), b = consume("a\nb");
        console.log(sum, a[1], b[2][1], a[2] !== b[2]);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["4200 b b true"]);
}

#[test]
fn resume_between_count_and_tail_reads() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function make() {
            let line = 1;
            function position(input) {
                const parts = input.split(/\r?\n|\r/g);
                const next = line + (parts.length - 1);
                const tail = parts[parts.length - 1];
                return next + "|" + tail;
            }
            return function step(s, n) { line = n; return position(s); };
        }
        const position = make();
        for (let i = 0; i < 1500; i++) {
            const v = position(i % 2 ? "abc\r\ndef\nc" : "abc", i);
            if (v !== (i % 2 ? (i + 2) + "|c" : i + "|abc")) throw i;
        }
        // Conversion exits the integer path while the tail read is pending.
        // Replaying split or exposing the packed value would be observable.
        let calls = 0;
        const original = RegExp.prototype[Symbol.split];
        const key = {valueOf() {
            calls++;
            console.log(RegExp.lastMatch === "\r", RegExp.rightContext);
            RegExp.prototype[Symbol.split] = function() { throw "split replayed"; };
            return 20;
        }};
        console.log(position("ab\r\nx\nz\rlast", key));
        RegExp.prototype[Symbol.split] = original;
        console.log(calls, position("x\r\ny", 2147483647));
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["true last", "23|last", "1 2147483648|y"]);
}

#[test]
fn unicode_split_preserves_statics_and_rebuilds_at_deopt() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function make() {
            let line = 1;
            function position(input) {
                const parts = input.split(/\r?\n|\r/gu);
                const next = line + (parts.length - 1);
                const tail = parts[parts.length - 1];
                return next + "|" + tail;
            }
            return function step(s, n) { line = n; return position(s); };
        }
        const position = make();
        for (let i = 0; i < 1200; i++) {
            if (position("a\r\nb\nc", i) !== (i + 2) + "|c") throw i;
        }
        // Each last delimiter is surrounded by strings whose UTF-16
        // lengths can differ from both their byte and code point counts.
        const cases = [
            ["😀é", "\n", "尾😀", 1],
            ["a\r\nπ", "\r", "e\u0301\u2028\u2029", 2],
            ["\ud800", "\r\n", "\udc00", 1],
            ["\n\udfff😀\r", "\r\n", "", 3],
            ["a".repeat(200) + "ß", "\n", "12", 1],
            ["\r\n", "\r", "α\ud800", 2]
        ];
        for (let i = 0; i < 360; i++) {
            const [left, separator, tail, count] = cases[i % cases.length];
            const text = left + separator + tail;
            if (position(text, i) !== (i + count) + "|" + tail) throw i;
            if (RegExp.input !== text || RegExp.lastMatch !== separator ||
                RegExp.leftContext !== left || RegExp.rightContext !== tail) throw "offsets";
            if (position("😀\ud800", i) !== i + "|😀\ud800" ||
                RegExp.input !== text || RegExp.lastMatch !== separator) throw "miss";
        }

        // The addition exits optimized code before the tail read. Spill the
        // range collector and split between two otherwise pairable surrogates.
        const left = "λ😀\n".repeat(40) + "\ud800";
        const tail = "\udc00😀尾";
        const text = left + "\r\n" + tail;
        const original = RegExp.prototype[Symbol.split];
        let calls = 0;
        const key = { valueOf() {
            calls++;
            if (RegExp.lastMatch !== "\r\n" || RegExp.leftContext !== left ||
                RegExp.rightContext !== tail) throw "lost statics";
            RegExp.prototype[Symbol.split] = function() { throw "replayed"; };
            return 7;
        }};
        const result = position(text, key);
        RegExp.prototype[Symbol.split] = original;
        console.log(result === "48|" + tail, result.length, calls);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["true 7 1"]);
}

#[cfg(all(
    feature = "jit",
    target_arch = "x86_64",
    not(feature = "safe-sandbox"),
    any(debug_assertions, feature = "dev-switches")
))]
#[test]
fn tracker_summary_requires_a_non_escaping_result() {
    for (test, enabled, expect) in [
        ("resume_between_count_and_tail_reads", true, true),
        ("resume_between_count_and_tail_reads", false, false),
        (
            "unicode_split_preserves_statics_and_rebuilds_at_deopt",
            true,
            true,
        ),
        (
            "split_count_and_tail_survive_captured_writes_and_deopts",
            true,
            true,
        ),
        (
            "escaped_parts_and_captured_separators_keep_real_arrays",
            true,
            false,
        ),
    ] {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", test, "--nocapture"])
            .env("ZIPP_OPT_IR", "1,2")
            .env_remove("ZIPP_NOJIT")
            .env_remove("ZIPP_NO_OPT")
            .env_remove("ZIPP_JIT_THRESHOLD")
            .env_remove("ZIPP_OPT_DEOPT_EVERY")
            .env_remove("ZIPP_NO_OPT_SPLIT_DIRECT")
            .env_remove("ZIPP_NO_SPLIT_UNICODE_SUMMARY")
            .env_remove("ZIPP_NO_SPLIT_SUMMARY");
        if !enabled {
            cmd.env("ZIPP_NO_SPLIT_SUMMARY", "1");
        }
        let output = cmd.output().unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{test}\n{log}");
        assert!(log.contains("fn1 optimised:"), "{test}\n{log}");
        if enabled && !expect {
            assert!(log.contains("fn2 optimised:"), "{test}\n{log}");
        }
        assert_eq!(log.contains("split summaries"), expect, "{test}\n{log}");
    }
}
