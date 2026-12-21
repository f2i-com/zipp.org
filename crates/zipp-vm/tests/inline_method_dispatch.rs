//! Node's answers for tokenizer-style calls after a field write and nested
//! returns. A failed method guard must not replay the preceding write.

#[test]
fn write_before_tail_call() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function scan(reader, n) {
            let sum = 0;
            for (let i = 0; i < n; i++) sum += reader.read();
            return sum;
        }
        class Cursor {
            constructor() { this.pos = 0; }
            advance() { return this.pos++ & 7; }
        }
        class Reader {
            constructor() { this.count = 0; this.cursor = new Cursor(); }
            read() { this.count++; return this.cursor.advance(); }
        }

        const reader = new Reader();
        let total = 0;
        for (let i = 0; i < 80; i++) total += scan(reader, 8);
        console.log(total, reader.count, reader.cursor.pos);

        let calls = 0;
        Cursor.prototype.advance = function() {
            this.pos += 2;
            if (++calls === 3) throw { cursor: this, seen: reader.count };
            return 11;
        };
        try { scan(reader, 5); }
        catch (e) { console.log(e.cursor === reader.cursor, e.seen, calls, reader.count, reader.cursor.pos); }

        reader.cursor.advance = function() { return this.pos++ & 3; };
        console.log(scan(reader, 4), reader.count, reader.cursor.pos);
        reader.read = function() { return ++this.count; };
        console.log(scan(reader, 2), reader.count, reader.cursor.pos);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            "2240 640 640",
            "true 643 3 643 646",
            "6 647 650",
            "1297 649 650",
        ]
    );
}

#[test]
fn nested_dispatch_runs_cold_effects_once() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function scan(t, bytes) {
            for (let i = 0; i < bytes.length; i++) t.dispatch(bytes[i]);
        }
        class Tokenizer {
            constructor() { this.ready = true; this.x = 0; this.calls = 0; this.last = null; }
            dispatch(cp) {
                switch (cp) {
                    case 13: this.x++; this.other(); break;
                    default: this.emit(cp);
                }
            }
            emit(cp) {
                if (cp === 0) return;
                this.append(cp + 1);
            }
            append(cp) {
                if (!this.ready) { this.other(); this.x += cp; return; }
                this.x += cp;
            }
            other() { this.calls++; this.last = { x: this.x }; }
        }

        const t = new Tokenizer();
        const bytes = [1, 2, 0, 3, 4, 5, 6, 7];
        for (let i = 0; i < 80; i++) scan(t, bytes);
        console.log(t.x, t.calls);

        t.ready = false;
        scan(t, [3, 0, 13, 5]);
        const saved = t.last;
        console.log(t.x, t.calls, saved.x);

        // CallWithThis reads append before cp + 1 coerces the argument.
        // The replacement must affect the next call, even after a bailout.
        t.ready = true;
        let conversions = 0;
        const change = {
            valueOf() {
                conversions++;
                Tokenizer.prototype.append = function(cp) { this.x -= cp; this.other(); };
                return 1;
            }
        };
        scan(t, [change]);
        console.log(t.x, t.calls, conversions);
        scan(t, [2, 0, 6]);
        console.log(t.x, t.calls, saved.x, t.last.x);

        t.other = function() { this.calls++; throw { x: this.x, prev: this.last }; };
        try { scan(t, [13, 2]); }
        catch (e) { console.log(e.x, e.prev === t.last, t.x, t.calls); }
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            "2800 0",
            "2811 3 2805",
            "2813 3 1",
            "2803 5 2805 2803",
            "2804 true 2804 6",
        ]
    );
}

#[test]
fn truthy_shape_uses_the_current_receiver() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function feed(writer, kind, ch) { writer.append(kind, ch); }
        class Writer {
            constructor() { this.part = null; this.starts = 0; }
            start(kind, ch) {
                this.starts++;
                this.part = { kind, text: ch };
            }
            append(kind, ch) {
                if (this.part && this.part.kind === kind) {
                    this.part.text += ch;
                    return;
                }
                this.start(kind, ch);
            }
        }
        const a = new Writer(), b = new Writer();
        for (let i = 0; i < 400; i++) {
            feed(a, 1, "a");
            feed(b, 2, "b");
        }
        const left = a.part, right = b.part;
        a.part = right;
        b.part = left;
        feed(a, 2, "X");
        feed(b, 1, "Y");
        console.log(left.text.length, left.text[400], right.text.length, right.text[400]);

        // A different slot order and a getter must take the original method.
        a.part = { text: "other", kind: 2 };
        feed(a, 2, "!");
        let reads = 0;
        b.part = { get kind() { reads++; return 1; }, text: "seen" };
        feed(b, 1, "?");
        console.log(a.part.text, b.part.text, reads);
        a.part = null;
        feed(a, 2, "z");
        feed(a, 3, "q");
        console.log(a.starts, b.starts, a.part.text);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["401 Y 401 X", "other! seen? 1", "3 1 q"]);
}

#[test]
fn user_method_named_like_a_string_builtin_is_not_replayed() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function scan(t, cp) { t.run(cp); }
        class T {
            constructor() { this.count = 0; this.hits = 0; this.last = null; }
            run(cp) { this.forward(cp); }
            forward(cp) { this.toLowerCase(); if (cp) this.cold(cp); }
            toLowerCase() { this.count++; }
            cold(cp) { this.hits++; this.last = [cp]; }
        }
        const t = new T;
        for (let i = 0; i < 500; i++) scan(t, i % 10 === 1);
        console.log(t.count, t.hits, t.last[0]);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["500 50 true"]);
}

#[test]
fn nested_class_guards_follow_prototype_changes() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function call(r, x) { return r.read(x); }
        function inherited(r, x) { return r.step(x); }
        class Reader {
            constructor() { this.bias = 5; }
            read(x) { return this.step(x); }
            step(x) { return this.bias + x; }
        }
        class Other { step(x) { return x; } }
        class Parent { step(x) { return 10 + x; } }
        class Child extends Parent {}
        const a = new Reader(), b = new Reader(), c = new Child();
        let sum = 0;
        for (let i = 0; i < 600; i++) sum += call(i & 1 ? a : b, 2) + inherited(c, 3);

        const key = ["st", "ep"].join("");
        Other.prototype[key] = () => 99;
        console.log(sum, call(a, 2), new Other().step(2));
        Parent.prototype[key] = x => 20 + x;
        console.log(inherited(c, 3), call(a, 2));

        Object.setPrototypeOf(b, { read: Reader.prototype.read, step(x) { return this.bias - x; } });
        console.log(call(b, 2), call(a, 2));
        Reader.prototype[key] = function(x) { return this.bias * x; };
        console.log(call(a, 2));
        delete Reader.prototype[key];
        try { call(a, 2); } catch (e) { console.log(e instanceof TypeError); }

        let gets = 0;
        Object.defineProperty(Reader.prototype, key, {
            get() { gets++; return function(x) { return this.bias + x * 3; }; }
        });
        console.log(call(a, 2), call(a, 3), gets);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        ["12000 7 99", "23 7", "3 7", "10", "true", "11 14 2"]
    );
}

#[test]
fn dispatch_under_gc_stress() {
    let nested = "nested_dispatch_runs_cold_effects_once";
    for case in ["write_before_tail_call", nested] {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", case, "--nocapture"])
            .env("ZIPP_GC_STRESS", "1")
            .env("ZIPP_NURSERY_VERIFY", "1")
            .env("ZIPP_JITLOG", "1")
            .env_remove("ZIPP_NOJIT")
            .env_remove("ZIPP_JIT_THRESHOLD")
            .env_remove("ZIPP_NO_OPT")
            .env_remove("ZIPP_NO_OPT_PARTIAL_INLINE")
            .env_remove("ZIPP_NO_OPT_NESTED_PARTIAL_INLINE")
            .env_remove("ZIPP_NO_OPT_PARTIAL_INLINE_SETPROP")
            .env_remove("ZIPP_OPT_DEOPT_EVERY")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let log = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{case}\n{stdout}\n{log}"
        );

        // scan is fn1 and has just one call site. Its hot path must
        // include dispatch, emit and append, including under GC stress.
        #[cfg(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox")))]
        if case == nested {
            assert!(
                log.lines().any(|line| {
                    line.starts_with("[jit] Tier O fn1 compiled ")
                        && line
                            .split_once(" inlined")
                            .and_then(|(prefix, _)| prefix.split_whitespace().last())
                            .and_then(|n| n.parse::<usize>().ok())
                            .is_some_and(|n| n >= 3)
                }),
                "missing nested inline in scan\n{log}"
            );
        }
    }
}
