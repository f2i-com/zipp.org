//! Node's answers for nested cursor reads and token emission. Every
//! observer must see the writes in order, including on a throw.

const READER: &str = r#"
"use strict";
class Reader {
    constructor(cursor) { this.count = 0; this.cursor = cursor; }
    read() { this.count++; return this.cursor.advance(); }
}
function scan(r, n) {
    let sum = 0;
    for (let i = 0; i < n; i++) {
        const cp = r.read();
        if (cp === -1) break;
        sum += cp;
    }
    return sum;
}
"#;

const WARM_CURSOR: &str = r#"
class Cursor {
    constructor(html) {
        this.html = html; this.pos = -1; this.done = false; this.skip = false; this.lines = 0;
    }
    advance() {
        this.pos++;
        if (this.done) { this.done = false; this.lines++; }
        if (this.pos >= this.html.length) return -1;
        const v = this.html.charCodeAt(this.pos);
        if (v === 13) { this.done = true; this.skip = true; return 10; }
        this.skip = false;
        return v;
    }
}
const c = new Cursor("abcdefgh");
const r = new Reader(c);
for (let i = 0; i < 80; i++) { c.pos = -1; scan(r, 8); }
c.pos = -1;
r.count = 0;
"#;

fn check(setup: &[&str], case: &str, expected: &[&str]) {
    let out = zipp_vm::run(&(setup.concat() + case)).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn shared_cursor_branches_shape_changes_and_frozen_writes() {
    check(
        &[READER, WARM_CURSOR],
        r#"
        c.html = "A\rB\r";
        const alias = new Reader(c);
        console.log(scan(r, 2), r.count, c.pos, c.done, c.skip);
        c.extra = 7;
        console.log(scan(alias, 8), alias.count, c.pos, c.lines, c.done, c.skip);
        console.log(scan(r, 1), r.count, c.pos, alias.cursor.pos);

        Object.freeze(c);
        try { scan(r, 1); }
        catch (e) { console.log(e instanceof TypeError, r.count, c.pos); }
        r.cursor = new Cursor("X");
        Object.freeze(r);
        try { scan(r, 1); }
        catch (e) { console.log(e instanceof TypeError, r.count, r.cursor.pos); }
        "#,
        &[
            "75 2 1 true true",
            "76 3 4 2 false true",
            "0 3 5 5",
            "true 4 5",
            "true 4 -1",
        ],
    );
}

#[test]
fn getter_observes_both_increments_before_throwing() {
    check(
        &[READER, WARM_CURSOR],
        r#"
        const seen = [];
        Object.defineProperty(c, "done", {
            get() {
                seen.push(r.count + "/" + this.pos);
                if (this.pos === 2) throw this;
                return false;
            }
        });
        try { scan(r, 5); }
        catch (e) { console.log(e === c, seen.join(","), r.count, c.pos); }
        "#,
        &["true 1/0,2/1,3/2 3 2"],
    );
}

#[test]
fn method_replacement_and_aliased_receivers() {
    check(
        &[READER, WARM_CURSOR],
        r#"
        Cursor.prototype.advance = function() { this.pos += 2; return this.pos; };
        console.log(scan(r, 3), r.count, c.pos);
        c.advance = function() { return ++this.pos; };
        console.log(scan(r, 2), r.count, c.pos);
        r.cursor = r;
        r.advance = function() { return ++this.count; };
        console.log(scan(r, 2), r.count, c.pos);
        r.read = function() { return ++this.count; };
        console.log(scan(r, 2), r.count, c.pos);
        "#,
        &["9 3 5", "13 5 7", "16 9 7", "21 11 7"],
    );
}

#[test]
fn an_indirect_getter_sees_the_committed_position() {
    check(
        &[READER],
        r#"
        class Cursor {
            constructor() { this.pos = 0; this.handler = { current: 1 }; this.stop = false; }
            advance() {
                this.pos++;
                if (this.stop) return -1;
                return this.handler.current;
            }
        }
        class Handler {
            constructor(cursor) { this.cursor = cursor; }
            get current() { return this.cursor.pos; }
        }
        const c = new Cursor();
        const r = new Reader(c);
        const live = new Handler(c);
        for (let i = 0; i < 80; i++) {
            scan(r, 8);
            if (live.current !== c.pos) throw new Error("stale position");
        }
        c.handler = live;
        console.log(scan(r, 3), c.pos, r.count);
        "#,
        &["1926 643 643"],
    );
}

#[test]
fn nested_read_follows_the_outer_counter_through_a_back_reference() {
    check(
        &[READER],
        r#"
        class Observer {
            constructor(owner) { this.owner = owner; this.pos = 0; }
            advance() { this.pos++; return this.owner.count; }
        }
        const r = new Reader(null);
        const c = new Observer(r);
        r.cursor = c;
        let sum = 0;
        for (let i = 0; i < 80; i++) sum += scan(r, 8);
        console.log(sum, c.pos, r.count);
        c.owner = { count: 7 };
        console.log(scan(r, 2), c.pos, r.count);
        "#,
        &["205120 640 640", "14 642 642"],
    );
}

const WARM_TOKENIZER: &str = r#"
"use strict";
function write(t, input) {
    for (let i = 0; i < input.length; i++) t.stateData(input[i]);
}
class Tokenizer {
    constructor() {
        this.token = { kind: 1, chars: "" };
        this.sent = [];
        this.fail = false;
    }
    stateData(cp) {
        switch (cp) {
            case 0: this.emit(65533); break;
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
const letters = [97, 98, 99, 100, 101, 102, 103, 104];
for (let i = 0; i < 80; i++) { t.token.chars = ""; write(t, letters); }
"#;

#[test]
fn token_kind_changes_keep_the_complete_character_stream() {
    check(
        &[WARM_TOKENIZER],
        r#"
        const first = t.token;
        write(t, [32, 32, 65, 0, 0x1f600, 32, 66]);
        const word = t.sent[2].chars;
        console.log(t.sent.length, first === t.sent[0], first.chars, t.sent[1].kind, t.sent[1].chars.length);
        console.log(word.length, word.codePointAt(1), word.codePointAt(2), t.token.chars);
        try { write(t, [67, 0x110000, 68]); }
        catch (e) { console.log(e instanceof RangeError, t.token.chars, t.sent.length); }
        "#,
        &["4 true abcdefgh 2 2", "4 65533 128512 B", "true BC 4"],
    );
}

#[test]
fn token_argument_coercion_preserves_the_captured_method() {
    check(
        &[WARM_TOKENIZER],
        r#"
        let conversions = 0;
        const swap = {
            valueOf() {
                conversions++;
                Tokenizer.prototype.append = function(kind, ch) { this.token.chars += kind + ch; };
                return 74;
            }
        };
        write(t, [swap, 75]);
        console.log(t.token.chars, conversions);
        t.emit = function(cp) { this.append(7, String.fromCodePoint(cp + 1)); };
        write(t, [76]);
        console.log(t.token.chars);
        "#,
        &["abcdefghJ1K 1", "abcdefghJ1K7M"],
    );
}

#[test]
fn throwing_flush_keeps_the_pending_token_and_runs_once() {
    check(
        &[WARM_TOKENIZER],
        r#"
        const first = t.token;
        t.fail = true;
        try { write(t, [90, 32, 88]); }
        catch (e) {
            console.log(e === first, t.sent.length, t.sent[0] === first, t.token.chars);
        }
        t.fail = false;
        write(t, [33]);
        console.log(first.chars, t.sent.length);
        "#,
        &["true 1 true abcdefghZ", "abcdefghZ! 1"],
    );
}

#[test]
fn cold_append_preserves_mixed_argument_types() {
    check(
        &[],
        r#"
        "use strict";
        class Sink {
            constructor() { this.kind = 1; this.count = 0; this.seen = []; }
            emit(cp) { this.append(cp, cp + 0.5, cp > 4); }
            append(kind, position, flag) {
                if (kind === this.kind) { this.count++; return; }
                this.seen.push([kind, position, flag]);
                this.kind = kind;
            }
        }
        function feed(s, cp) {
            for (let i = 0; i < 8; i++) s.emit(cp);
        }
        const s = new Sink();
        for (let i = 0; i < 80; i++) feed(s, 1);
        feed(s, 5);
        feed(s, 2);
        console.log(s.count, JSON.stringify(s.seen));
        "#,
        &["654 [[5,5.5,true],[2,2.5,false]]"],
    );
}

#[test]
fn token_references_survive_gc_at_call_boundaries() {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "token_kind_changes_keep_the_complete_character_stream",
            "throwing_flush_keeps_the_pending_token_and_runs_once",
        ])
        .env("ZIPP_GC_STRESS", "1")
        .env("ZIPP_NURSERY_VERIFY", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("2 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
