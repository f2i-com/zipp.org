//! Four parameters keep scan in the windowed entry. The two inlined methods
//! produce a field comparison, a short append and a shared fallback.

const SETUP: &str = r#"
"use strict";
function scan(c, s, start, end) {
    for (let i = start; i < end; i++) {
        c.steps++;
        c.emit(s.charCodeAt(i));
    }
}
class Collector {
    constructor() {
        this.token = {kind: 0, chars: ''};
        this.sent = [];
        this.fail = false;
        this.steps = 0;
    }
    emit(cp) {
        const kind = cp === 32 ? 2 : 0;
        this.append(kind, String.fromCodePoint(cp));
    }
    append(kind, ch) {
        if (this.token) {
            if (this.token.kind === kind) {
                this.token.chars += ch;
                return;
            }
            this.flush();
        }
        this.token = {kind, chars: ch};
    }
    flush() {
        this.sent.push(this.token.chars);
        if (this.fail) throw this.token;
    }
}
const c = new Collector();
for (let i = 0; i < 400; i++) {
    c.token.chars = '';
    scan(c, 'abcdefgh', 0, 8);
}
c.token.chars = 'first';
c.steps = 0;
"#;

fn check(case: &str, expected: &[&str]) {
    let result = zipp_vm::run(&[SETUP, case].concat()).unwrap();
    assert_eq!(result.error, None, "{:?}", result.errput);
    assert_eq!(result.output, expected);
}

#[test]
fn mixed_comparisons_and_alternating_branches() {
    check(
        r#"
        let conversions = 0;
        for (const kind of [-0, 0.5, NaN, '0', false, {valueOf() { conversions++; return 0; }}]) {
            c.token.kind = kind;
            scan(c, 'x', 0, 1);
        }
        scan(c, 'a b c  de', 0, 9);
        console.log(c.steps, conversions, JSON.stringify(c.sent), c.token.chars);
        "#,
        &[r#"15 0 ["firstx","x","x","x","x","xa"," ","b"," ","c","  "] de"#],
    );
}

#[test]
fn a_character_conversion_exit_can_change_the_pending_token() {
    check(
        r#"
        const fromCP = String.fromCodePoint;
        let converted = 0;
        String.fromCodePoint = function(cp) {
            ++converted;
            c.token = {kind: -0, chars: 'new'};
            return fromCP(cp);
        };
        scan(c, 'x', 0, 1);
        console.log(c.token.chars, converted, c.sent.length);
        String.fromCodePoint = fromCP;
        let calls = 0;
        const item = c.token;
        Object.defineProperty(item, 'kind', {get() {
            calls++;
            return 0.5;
        }});
        scan(c, 'y', 0, 1);
        console.log(calls, c.sent.join('|'), c.token.chars);
        "#,
        &["newx 1 0", "1 newx y"],
    );
}

#[test]
fn shared_fallback_and_throw_do_not_repeat_effects() {
    check(
        r#"
        c.token = null;
        scan(c, 'abc', 0, 3);
        c.fail = true;
        const saved = c.token;
        try { scan(c, 'd e', 0, 3); }
        catch (error) { console.log(error === saved, c.steps, c.sent.join('|')); }
        c.fail = false;
        scan(c, 'fg h', 0, 4);
        console.log(c.steps, saved.chars, JSON.stringify(c.sent), c.token.chars);
        "#,
        &["true 5 abcd", r#"9 abcdfg ["abcd","abcdfg"," "] h"#],
    );
}

#[test]
fn inlined_global_check_observes_replaced_constructor() {
    check(
        r#"
        const factory = { fromCodePoint(n) {
            if (this !== factory) throw Error("wrong receiver");
            return "[" + n + "]";
        }};
        const saved = String;
        globalThis.String = factory;
        scan(c, "xy", 0, 2);
        globalThis.String = saved;
        scan(c, "z", 0, 1);
        console.log(c.steps, c.token.chars);
        "#,
        &["3 first[120][121]z"],
    );
}

#[test]
fn inlined_constructor_method_throw_preserves_progress() {
    check(
        r#"
        const original = String.fromCodePoint;
        let hits = 0;
        String.fromCodePoint = function(n) {
            ++hits;
            if (n === 121) throw Error("stop");
            return original(n).toUpperCase();
        };
        try { scan(c, "xyz", 0, 3); }
        catch (err) { console.log(err.message, c.steps, hits, c.token.chars); }
        String.fromCodePoint = original;
        scan(c, "z", 0, 1);
        console.log(c.steps, hits, c.token.chars);
        "#,
        &["stop 2 2 firstX", "3 2 firstXz"],
    );
}

#[test]
fn inlined_global_check_reloads_an_accessor_on_each_use() {
    check(
        r#"
        const saved = String;
        let reads = 0;
        Object.defineProperty(globalThis, "String", {configurable: true, get() {
            ++reads;
            if (reads === 2) return {fromCodePoint() {return "!";}};
            return saved;
        }});
        scan(c, "abc", 0, 3);
        console.log(c.steps, reads, c.token.chars);
        "#,
        &["3 3 firsta!c"],
    );
}

#[test]
fn readonly_receiver_and_arguments_survive_nested_flush_and_gc() {
    check(
        r#"
        const other = new Collector();
        other.token.chars = 'nested';
        Collector.prototype.flush = function () {
            this.sent.push(this.token.chars);
            if (this === c) scan(other, ' z', 0, 2);
            $262.gc();
        };
        scan(c, ' a', 0, 2);
        console.log(c.steps, JSON.stringify(c.sent), c.token.chars);
        console.log(other.steps, JSON.stringify(other.sent), other.token.chars);
        "#,
        &[r#"2 ["first"," "] a"#, r#"4 ["nested"," ","z"," "] z"#],
    );
}

#[test]
fn changing_the_method_during_a_flush_affects_only_the_next_call() {
    check(
        r#"
        const original = c.append;
        let calls = 0;
        c.flush = function () {
            this.sent.push(this.token.chars);
            this.append = function (kind, ch) {
                calls++;
                original.call(this, kind, ch.toUpperCase());
            };
        };
        scan(c, ' x', 0, 2);
        console.log(c.steps, calls, JSON.stringify(c.sent), c.token.chars);
        c.token = null;
        scan(c, 'a', 0, 1);
        console.log(c.steps, calls, c.token.chars);
        c.append = null;
        try { scan(c, 'b', 0, 1); }
        catch (e) { console.log(e instanceof TypeError, c.steps, calls, c.token.chars); }
        "#,
        &["2 1 [\"first\",\" \"] X", "3 2 A", "true 4 2 A"],
    );
}
