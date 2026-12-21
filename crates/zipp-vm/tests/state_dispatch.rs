//! A switch large enough to exceed the ordinary method inline budget. Warm the
//! data arm, then compare state transitions and observable effects with Node.

use std::fmt::Write;

const TOKENIZER: &str = r#"
"use strict";
function scan(t, input) {
    for (let i = 0; i < input.length; i++) {
        const cp = input[i];
        t.dispatch(cp);
    }
}
class Tokenizer {
    constructor() {
        this.state = 0;
        this.hits = [];
        this.token = { kind: 1, chars: "" };
        this.sent = [];
        this.fail = false;
    }
    dispatch(cp) {
        switch (this.state) {
            case 0: this.data(cp); break;
            /*arms*/
            default: throw new Error("unknown state");
        }
    }
    /*handlers*/
    data(cp) {
        switch (cp) {
            case 60: this.state = 31; break;
            default: this.emit(cp);
        }
    }
    emit(cp) {
        const kind = cp === 32 ? 2 : 1;
        this.append(kind, String.fromCodePoint(cp));
    }
    append(kind, ch) {
        if (this.token.kind === kind) {
            this.token.chars += ch;
            return;
        }
        this.flush();
        this.token = { kind, chars: ch };
    }
    flush() {
        this.sent.push(this.token);
        if (this.fail) throw this.token;
    }
}
const t = new Tokenizer();
"#;

const WARM_DATA: &str = r#"
const letters = [97, 98, 99, 100, 101, 102, 103, 104];
for (let i = 0; i < 80; i++) { t.token.chars = ""; scan(t, letters); }
t.token.chars = "";
"#;

fn tokenizer() -> String {
    let mut arms = String::new();
    let mut handlers = String::new();
    for i in 1..32 {
        writeln!(arms, "case {i}: this.s{i}(cp); break;").unwrap();
        writeln!(
            handlers,
            "s{i}(cp) {{ this.hits.push(cp * 100 + {i}); this.state = 0; }}"
        )
        .unwrap();
    }
    TOKENIZER
        .replace("/*arms*/", &arms)
        .replace("/*handlers*/", &handlers)
}

fn check(case: &str, expected: &[&str]) {
    check_with(&(tokenizer() + WARM_DATA), case, expected);
}

fn check_with(setup: &str, case: &str, expected: &[&str]) {
    let out = zipp_vm::run(&[setup, case].concat()).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn cold_arms_forward_arguments_and_state_comparisons_are_strict() {
    check(
        r#"
        scan(t, [65, 60, 7, 66, 32, 67]);
        for (const state of [1, 17, 31, -0]) { t.state = state; scan(t, [68]); }
        console.log(t.hits.join(","), t.sent.length, t.sent[0].chars, t.token.chars);
        let misses = 0, conversions = 0;
        const obj = { valueOf() { conversions++; return 0; } };
        for (const state of [32, -1, 0.5, NaN, 4294967296, "0", true, null, undefined, obj]) {
            t.state = state;
            try { scan(t, [69]); }
            catch (e) { if (e.message === "unknown state") misses++; }
        }
        console.log(misses, conversions, t.hits.length, t.token.chars);
        "#,
        &["731,6801,6817,6831 2 AB CD", "10 0 4 CD"],
    );
}

#[test]
fn changing_an_enum_invalidates_the_inlined_first_case() {
    // Use the two-way enum emitted by TypeScript, as in parse5.
    let mut init = String::from(
        r#"var Mode;
        (function (Mode) {
            Mode[Mode["DATA"] = 0] = "DATA";
        "#,
    );
    let mut source = tokenizer().replace("case 0:", "case Mode.DATA:");
    for i in 1..32 {
        writeln!(init, r#"Mode[Mode["K{i}"] = {i}] = "K{i}";"#).unwrap();
        source = source.replace(
            &format!("case {i}: this.s"),
            &format!("case Mode.K{i}: this.s"),
        );
    }
    init.push_str("})(Mode || (Mode = {}));\nfunction scan");
    source = source.replace("function scan", &init);
    check_with(
        &(source + WARM_DATA),
        r#"
        scan(t, [65]);
        Mode.DATA = 8;
        try { scan(t, [66]); } catch (e) { console.log(e.message); }
        t.state = 8;
        scan(t, [67]);
        console.log(t.token.chars, t.hits.length);
        let reads = 0;
        Object.defineProperty(Mode, "DATA", {
            get() { if (++reads === 3) throw Mode; return 8; }
        });
        try { scan(t, [68, 69, 70, 71]); }
        catch (e) { console.log(reads, e === Mode, t.token.chars); }
        "#,
        &["unknown state", "AC 0", "3 true ACDE"],
    );
}

#[test]
fn default_arm_throws_a_fresh_error_and_stops_the_scan() {
    check(
        r#"
        scan(t, [65]);
        t.state = 32;
        let first;
        try { scan(t, [66, 67]); }
        catch (e) { first = e; console.log(e instanceof Error, e.message); }
        try { scan(t, [68]); }
        catch (e) { console.log(e !== first, e.message, t.token.chars); }
        t.state = 0;
        scan(t, [69]);
        console.log(t.token.chars);
        "#,
        &["true unknown state", "true unknown state A", "AE"],
    );
}

#[test]
fn default_arm_propagates_a_replacement_constructor_throw_once() {
    check(
        r#"
        const original = Error;
        const signal = {};
        let calls = 0;
        globalThis.Error = function(message) {
            calls++;
            signal.message = message;
            t.state = 0;
            throw signal;
        };
        t.state = -1;
        try { scan(t, [65, 66]); }
        catch (e) { console.log(e === signal, signal.message, calls, t.state); }
        finally { globalThis.Error = original; }
        scan(t, [67]);
        console.log(t.token.chars, calls);
        "#,
        &["true unknown state 1 0", "C 1"],
    );
}

#[test]
fn throwing_flush_does_not_replay_dispatch() {
    check(
        r#"
        const first = t.token;
        t.fail = true;
        try { scan(t, [65, 32, 66]); }
        catch (e) { console.log(e === first, t.sent.length, t.sent[0] === first, t.token.chars); }
        t.fail = false;
        scan(t, [67, 32, 68]);
        console.log(t.sent.length, first.chars, t.sent[1] === first, t.token.chars);
        "#,
        &["true 1 true A", "3 AC true D"],
    );
}

#[test]
fn alternating_kinds_take_the_flush_branch_from_the_first_dispatch() {
    check_with(
        &tokenizer(),
        r#"
        const points = [32, 65, 32, 66, 32, 67, 32, 68];
        for (let i = 0; i < 80; i++) {
            t.sent.length = 0;
            scan(t, points);
        }
        console.log(t.sent.length, t.sent.map(x => x.chars).join("") + t.token.chars);
        const last = t.token;
        t.fail = true;
        try { scan(t, points); }
        catch (e) { console.log(e === last, t.sent.length, t.sent[8] === last, t.token === last); }
        "#,
        &["8 D A B C D", "true 9 true true"],
    );
}

#[test]
fn short_appends_keep_exact_lengths_and_prefixes_across_collection() {
    check(
        r#"
        // Trailing zeroes share the same packed bytes, but not the same length.
        const cases = [
            [[65, 0], "A\0"], [[65, 0, 0], "A\0\0"],
            [[48, 48], "00"], [[57, 57, 48], "990"],
            [[1, 9, 127, 0], "\x01\t\x7f\0"],
            [[97, 98, 99, 100, 101, 102, 103, 104], "abcdefgh"],
            [[97, 98, 99, 100, 101, 102, 103, 104, 105], "abcdefghi"],
            [[233, 0x1f600, 0xd800, 65], "\u00e9\ud83d\ude00\ud800A"]
        ];
        const saved = [];
        for (let round = 0; round < 12; round++) {
            for (const [points, expected] of cases) {
                t.token.chars = "";
                scan(t, points);
                const prefix = t.token.chars;
                if (round === 0) saved.push(prefix);
                scan(t, [90, 90]);
                if (prefix !== expected || t.token.chars !== expected + "ZZ") throw "bad append";
            }
            if (round === 5) $262.gc();
        }
        console.log(saved.map(s => s.length).join(","), saved.every((s, i) => s === cases[i][1]));
        "#,
        &["2,3,2,3,4,8,9,5 true"],
    );
}

#[test]
fn callback_lookup_precedes_argument_read_and_exceptions_do_not_replay() {
    check_with(
        "",
        r#"
        "use strict";
        class Handler {
            constructor() { this.total = 0; }
            receive(token) { this.total += token.value; }
        }
        class Sender {
            constructor() {
                this.handler = new Handler();
                this.current = { value: 1 };
            }
            send() { this.handler.receive(this.current); }
        }
        const s = new Sender(), h = s.handler;
        for (let i = 0; i < 1000; i++) s.send();
        console.log(h.total);
        let events = "";
        Object.defineProperty(h, "receive", {
            get() {
                events += "M";
                s.current = { value: 7 };
                return function(token) {
                    events += this === h ? "C" : "X";
                    this.total += token.value;
                    throw token;
                };
            }
        });
        try { s.send(); } catch (e) { console.log(events, e === s.current, h.total); }
        s.handler = new Handler();
        Object.defineProperty(s, "current", {
            get() {
                events += "A";
                Handler.prototype.receive = function() { events += "R"; };
                return { value: 11 };
            }
        });
        s.send();
        s.send();
        console.log(events, s.handler.total);
        "#,
        &["1000", "MC true 1007", "MCAAR 11"],
    );
}

#[test]
fn reentrant_flush_mutates_the_inner_token_and_replaces_the_next_method() {
    check(
        r#"
        const outer = t.token, inner = { kind: 1, chars: "inner" };
        let calls = 0;
        t.sent.push = function(token) {
            calls++;
            if (token !== outer) throw "wrong token";
            t.token = inner;
            scan(t, [88]);
            t.append = function(kind, ch) { this.token.chars += kind + ch; };
        };
        scan(t, [65, 32, 66, 67]);
        console.log(calls, outer.chars, inner.chars, t.token.kind, JSON.stringify(t.token.chars));
        "#,
        &[r#"1 A innerX 2 " 1B1C""#],
    );
}

#[test]
fn token_shape_misses_retry_the_method_with_the_original_receiver() {
    let setup = tokenizer()
        .replace(
            "if (this.token.kind === kind)",
            "if (this.token) { if (this.token.kind === kind)",
        )
        .replace("this.flush();", "this.flush(); }");
    check_with(
        &(setup + WARM_DATA),
        r#"
        const other = { extra: true, chars: "x", kind: 1 };
        t.token = other;
        scan(t, [65, 66]);
        console.log(t.token === other, other.chars, t.sent.length);
        let reads = 0, writes = 0, text = "";
        const signal = {};
        t.token = {
            get kind() { if (++reads === 3) throw signal; return 1; },
            get chars() { return text; },
            set chars(value) { writes++; text = value; }
        };
        try { scan(t, [67, 68, 69, 70]); }
        catch (e) { console.log(e === signal, reads, writes, text); }
        t.token = { kind: 2, chars: " " };
        scan(t, [71]);
        console.log(t.sent.length, t.sent[0].kind, t.token.chars);
        for (const missing of [null, undefined, false, 0, ""]) {
            t.token = missing;
            scan(t, [72, 73]);
            console.log(t.token.chars, t.sent.length);
        }
        "#,
        &[
            "true xAB 0",
            "true 3 2 CD",
            "1 2 G",
            "HI 1",
            "HI 1",
            "HI 1",
            "HI 1",
            "HI 1",
        ],
    );
}

#[test]
fn character_update_retries_coercion_once_and_writes_to_the_original_token() {
    let setup = tokenizer().replace("if (this.token.kind", "if (this.token && this.token.kind");
    let setup = setup + WARM_DATA;
    check_with(
        &setup,
        r#"
        t.token.chars = 42;
        scan(t, letters);
        console.log(t.token.chars);
        "#,
        &["42abcdefgh"],
    );
    check_with(
        &setup,
        r#"
        const original = t.token;
        let conversions = 0;
        original.chars = {
            valueOf() {
                conversions++;
                original.extra = true;
                t.token = { kind: 1, chars: "new" };
                return "old";
            }
        };
        scan(t, letters);
        console.log(conversions, original.chars, original.extra, t.token.chars);
        "#,
        &["1 olda true newbcdefgh"],
    );
}

#[test]
fn computed_kind_comparisons_preserve_numeric_and_non_numeric_cases() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function compare(arr, n) {
            let equal = 0, different = 0;
            for (let i = 0; i < arr.length; i++) {
                const kind = (n + i) | 0;
                if (arr[i] === kind) equal++;
                if (kind !== arr[i]) different++;
            }
            return equal + "/" + different;
        }
        const nums = [0, 1, 2, 3, 4, 5, 6, 7];
        for (let j = 0; j < 100; j++) compare(nums, 0);
        let conversions = 0;
        const obj = { valueOf() { conversions++; return 6; } };
        console.log(compare([-0, 1.5, 2, "3", NaN, 5, obj, 7], 0), conversions);
        console.log(compare([2147483647, -2147483648, 2147483649, -2147483645], 2147483647));
        console.log(compare([false, true, null, undefined, Infinity, -Infinity, {}, 7n], 0));
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["4/4 0", "2/2", "0/8"]);
}

#[test]
fn prototype_and_instance_replacements_take_effect_on_the_next_call() {
    check(
        r#"
        Tokenizer.prototype.append = function(kind, ch) {
            this.token.chars += kind + ch;
            this.data = function(cp) { this.hits.push(cp); return 99; };
        };
        scan(t, [65, 66, 67]);
        console.log(t.dispatch(68) === undefined, t.token.chars, t.hits.join(","));
        delete t.data;
        Tokenizer.prototype.data = function(cp) { this.hits.push(-cp); };
        scan(t, [69]);
        console.log(t.hits.join(","));
        "#,
        &["true 1A 66,67,68", "66,67,68,-69"],
    );
}

#[test]
fn state_getter_runs_once_and_before_the_method_lookup() {
    check(
        r#"
        let reads = 0, lookups = 0;
        const data = Tokenizer.prototype.data;
        Object.defineProperty(t, "state", {
            get() { if (++reads === 3) throw this; return 0; }
        });
        Object.defineProperty(Tokenizer.prototype, "data", {
            get() { lookups++; return data; }
        });
        try { scan(t, [65, 66, 67, 68]); }
        catch (e) { console.log(e === t, reads, lookups, t.token.chars); }
        "#,
        &["true 3 2 AB"],
    );
}

const WARM_REPLACE: &str = r#"
"use strict";
class Writer {
    constructor() { this.loc = { line: 1 }; this.token = null; }
    replace(kind, ch) { this.token = { kind, ch, loc: this.loc }; }
}
const saved = [];
function write(w, kind, ch) {
    for (let i = 0; i < 8; i++) {
        w.replace(kind, ch);
        saved[i] = w.token;
    }
}
const w = new Writer();
for (let i = 0; i < 80; i++) write(w, 1, "a");
"#;

#[test]
fn token_literals_preserve_identity_aliases_and_frozen_writes() {
    check_with(
        WARM_REPLACE,
        r#"
        const first = w.token;
        Object.freeze(first);
        write(w, 1, "a");
        const next = w.token;
        console.log(first !== next, saved[0] !== saved[1], saved[7] === next, next.loc === first.loc);
        w.loc = first;
        write(w, 2, next);
        const last = w.token;
        console.log(last.kind, last.ch === next, last.loc === first, last.ch.loc.line);
        Object.freeze(w);
        try { write(w, 3, "b"); }
        catch (e) { console.log(e instanceof TypeError, w.token === last, saved[7] === last); }
        "#,
        &["true true true true", "2 true true 1", "true true true"],
    );
}

#[test]
fn throwing_token_accessors_observe_each_completed_literal_once() {
    check_with(
        WARM_REPLACE,
        r#"
        const before = w.token, signal = {};
        let reads = 0, writes = 0, captured;
        Object.defineProperty(w, "loc", {
            get() { if (++reads === 3) throw signal; return this.token; }
        });
        try { write(w, 2, "b"); }
        catch (e) {
            console.log(e === signal, reads, w.token === saved[1],
                        w.token.loc === saved[0], saved[0].loc === before);
        }
        Object.defineProperty(w, "token", {
            get() { return before; },
            set(value) { writes++; captured = value; throw signal; }
        });
        try { write(w, 3, "c"); }
        catch (e) {
            console.log(e === signal, reads, writes, captured.kind, captured.ch, captured.loc === before);
        }
        "#,
        &["true 3 true true true", "true 4 1 3 c true"],
    );
}

#[test]
fn token_literal_references_survive_gc() {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "token_literals_preserve_identity_aliases_and_frozen_writes",
            "throwing_token_accessors_observe_each_completed_literal_once",
            "alternating_kinds_take_the_flush_branch_from_the_first_dispatch",
        ])
        .env("ZIPP_GC_STRESS", "1")
        .env("ZIPP_NURSERY_VERIFY", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("3 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn empty_list_fast_return_preserves_later_loop_writes_and_throws() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        class Parser {
            constructor() {
                this.active = { entries: [] };
                this.order = "";
                this.steps = 0;
            }
            rebuild() {
                const n = this.active.entries.length;
                if (n) {
                    for (let i = n - 1; i >= 0; i--) {
                        const entry = this.active.entries[i];
                        this.order += entry.name;
                        if (entry.fail) throw entry;
                        entry.position = this.order.length;
                    }
                }
            }
        }
        function processEntries(p, n) {
            for (let i = 0; i < n; i++) { p.rebuild(); p.steps++; }
        }
        const p = new Parser();
        for (let i = 0; i < 80; i++) processEntries(p, 8);
        console.log(p.steps, p.order.length);
        const a = { name: "A", fail: false, position: 0 };
        const b = { name: "B", fail: true, position: 0 };
        const c = { name: "C", fail: false, position: 0 };
        p.active.entries.push(a, b, c);
        try { processEntries(p, 3); }
        catch (e) { console.log(e === b, p.steps, p.order, a.position, b.position, c.position); }
        b.fail = false;
        processEntries(p, 1);
        console.log(p.steps, p.order, a.position, b.position, c.position);
        p.active = { entries: [] };
        processEntries(p, 2);
        p.active.entries.push(a);
        processEntries(p, 1);
        console.log(p.steps, p.order, a.position);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            "640 0",
            "true 640 CB 0 0 1",
            "641 CBCBA 5 4 3",
            "644 CBCBAA 6"
        ]
    );
}
