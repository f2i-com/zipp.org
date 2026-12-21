//! A speculative keyed read is valid only on the own-data edge that skips
//! the callback. An observable lookup must still happen at its original site.

fn check(js: &str, expected: &[&str]) {
    let out = zipp_vm::run(js).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn traversal_reloads_after_mutating_callbacks_and_getters() {
    check(
        r#"
        'use strict';
        const next = Symbol('next'), jump = Symbol('jump');
        const end = {};
        function walk(n, visit) {
            let sum = 0;
            while (n !== end) {
                if (n.kind === 1 && visit(n)) sum++;
                n = n.kind === 1 && n.skip ? n[jump] : n[next];
            }
            return sum;
        }
        function visit(n) { return n.live; }
        const tail = {kind:1, [next]:end, live:true, skip:false, [jump]:end};
        const text = {[next]:tail, kind:3};
        const head = {kind:1, [next]:text, live:true, skip:false, [jump]:end};
        let sum = 0;
        for (let i = 0; i < 8000; ++i) sum += walk(head, visit);
        console.log(sum);
        console.log(walk(head, n => { n[next] = end; return true; }));
        head[next] = text;
        console.log(walk(head, n => { n.skip = true; return false; }));
        head.skip = false;
        let reads = 0;
        Object.defineProperty(text, next, {get() { reads++; return tail; }});
        console.log(walk(head, visit), reads);
        let log = '';
        const probe = new Proxy(text, {get(n,k) {
            log += k === next ? 'N' : 'K';
            return n[k];
        }});
        console.log(walk(probe, visit), log, reads);
        "#,
        &["16000", "1", "0", "2 1", "1 KKN 2"],
    );
}

#[test]
fn shared_first_slot_does_not_imply_a_shared_link_slot() {
    check(
        r#"
        'use strict';
        const key = Symbol('key'), alt = Symbol('alt');
        function read(obj, fn) {
            let x = 0;
            if (obj.kind === 1 && fn(obj)) x++;
            const out = obj.kind === 1 && obj.skip ? obj[alt] : obj[key];
            return x + out;
        }
        function yes() { return true; }
        const nodes = [
            {kind:0, [key]:10},
            {kind:2, poison:900, [key]:20},
            {kind:3, poison:800, extra:700, [key]:30},
            {kind:1, [key]:40, skip:false, [alt]:50}
        ];
        let sum = 0;
        for (let i = 0; i < 12000; ++i) sum += read(nodes[i&3], yes);
        console.log(sum);
        console.log(read(nodes[3], n => { n.kind = 2; n[key] = 88; return true; }));
        let reads = 0;
        const late = { get kind() { return ++reads === 1 ? 0 : 1; },
                       skip:true, [alt]:60, get [key]() { throw 42; } };
        console.log(read(late, yes), reads);
        "#,
        &["303000", "89", "60 2"],
    );
}
