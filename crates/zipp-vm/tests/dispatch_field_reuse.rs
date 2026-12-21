//! A dispatch guard can share a data property across a branch, but on
//! a miss the original getter must run at each observable access.

#[test]
fn truthy_receiver_checks_observe_each_getter_in_order() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function read(p) {
            if (p.item) return p.item.kind;
            return -1;
        }
        const p = {item: {kind: 7}};
        let sum = 0;
        for (let i = 0; i < 1500; ++i) sum += read(p);
        p.item = null;
        console.log(sum, read(p));
        p.item = {kind: 8};
        console.log(read(p));
        let reads = 0;
        const receiver = {get item() {
            ++reads;
            if (reads === 3) return null;
            if (reads === 5) throw "second";
            return {kind: reads};
        }};
        console.log(read(receiver), reads, read(receiver), reads);
        try { read(receiver); } catch (e) { console.log(e, reads); }
        const changing = {get item() {
            Object.defineProperty(this, "item", {value: {kind: 19}});
            return {kind: 11};
        }};
        console.log(read(changing));
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["10500 -1", "8", "2 2 -1 3", "second 5", "19"]);
}

#[test]
fn kind_getter_can_replace_the_callback_argument() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function dispatch(p) {
            if (p.item.kind === 1) return p.handler.accept(p.item);
            return "skip";
        }
        class Sink {
            accept(item) { return item.name; }
        }
        const handler = new Sink();
        const p = {item: {kind: 1, name: "a"}, handler};
        for (let i = 0; i < 1500; ++i) {
            if (dispatch(p) !== "a") throw i;
        }
        let hits = 0;
        p.item = {get kind() {
            ++hits;
            p.item = {kind: 0, name: "replacement"};
            return 1;
        }, name: "old"};
        console.log(dispatch(p), dispatch(p), hits);
        p.item = {kind: 1, name: "before"};
        Object.defineProperty(p, "handler", {get() {
            ++hits;
            p.item = {kind: 1, name: "changed"};
            return handler;
        }});
        console.log(dispatch(p), hits);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["replacement skip 1", "changed 2"]);
}

#[test]
fn calls_and_writes_end_the_proof() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function consume(p, write) {
            if (p.item) {
                write(p);
                return p.item.kind;
            }
        }
        function alias(p, q) {
            if (p.item) {
                q.item = {kind: 9};
                return p.item.kind;
            }
        }
        const p = {item: {kind: 1}};
        function replace(q) { q.item = {kind: 2}; }
        for (let i = 0; i < 1200; ++i) {
            if (consume(p, replace) !== 2 || alias(p, p) !== 9) throw i;
        }
        console.log(consume(p, q => { q.item.kind = 42; }), alias(p, p));
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["42 9"]);
}

#[test]
fn inline_literals_survive_refills_and_receiver_changes() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        class Writer {
            constructor() { this.source = {id: 7}; this.current = null; }
            put(index, data) { this.current = {index, data, source: this.source}; }
        }
        function fill(w, n) {
            for (let i = 0; i < n; ++i) w.put(i, {value: i + 1});
        }
        const w = new Writer();
        for (let i = 0; i < 100; ++i) fill(w, 8);
        $262.gc();
        // Exceed a full ready batch. Only the old writer keeps the final
        // record and its payload reachable when the call has returned.
        fill(w, 513);
        $262.gc();
        const first = w.current;
        fill(w, 257);
        $262.gc();
        console.log(first.index, first.data.value, w.current.index,
                    w.current.data.value, first.source === w.current.source);

        // A miss on the read can replace the destination before the store.
        let reads = 0, writes = 0, saved;
        Object.defineProperty(w, "source", {get() {
            ++reads;
            Object.defineProperty(this, "current", {set(v) { ++writes; saved = v; }});
            return first;
        }});
        fill(w, 1);
        console.log(reads, writes, saved.index, saved.data.value, saved.source === first);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["512 513 256 257 true", "1 1 0 1 true"]);
}
