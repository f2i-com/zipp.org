//! A scalar-or-array membership loop and its observable fallbacks.

#[test]
fn membership_preserves_first_hit_and_method_lookup_order() {
    let src = r#"
        function overlaps(stack, list, none) {
            if (typeof list === 'string') list = [list];
            if (!list || list.length === 0) return none;
            let i = -1;
            while (++i < list.length) {
                if (stack.includes(list[i])) return true;
            }
            return false;
        }
        const stack = ['green', 'blue'], hit = ['red', 'blue'], miss = ['a', 'b'];
        let count = 0;
        for (let i = 0; i < 3000; i++) {
            if (overlaps(stack, i % 3 === 0 ? 'green' : i % 3 === 1 ? hit : miss, false)) count++;
        }
        console.log(count, overlaps(stack, stack), overlaps(stack, [], 'empty'));
        hit[1] = 'a';
        console.log(overlaps(stack, hit), overlaps(stack, ['red', ['bl', 'ue'].join('')]),
                    overlaps([NaN], [0, NaN]), overlaps([undefined], [1, , 3]));

        let log = '';
        const keys = ['a', 'b'];
        Object.defineProperty(keys, 0, { get() {
            log += 'g';
            stack.includes = function (x) { log += x; return true; };
            return 'absent';
        }});
        // The first includes is captured before the getter runs.
        console.log(overlaps(stack, keys), log);
        delete stack.includes;
        Object.defineProperty(keys, 1, { get() { throw 'late'; } });
        stack[0] = 'absent';
        console.log(overlaps(stack, keys), log);
        delete stack.includes;
        const saved = Array.prototype.includes;
        Array.prototype.includes = function (x) { log += x; return false; };
        const result = overlaps(stack, ['absent', 'blue']);
        Array.prototype.includes = saved;
        console.log(result, log);
    "#;
    let output = zipp_vm::run(src).unwrap().output;
    assert_eq!(
        output,
        [
            "2000 true empty",
            "false true true true",
            "true gb",
            "true gbg",
            "false gbgabsentblue"
        ]
    );
}

#[test]
fn short_receivers_match_at_every_position_and_keep_fallbacks() {
    let src = r#"
        function overlaps(stack, list, none) {
            if (typeof list === 'string') list = [list];
            if (!list || list.length === 0) return none;
            let i = -1;
            while (++i < list.length) {
                if (stack.includes(list[i])) return true;
            }
            return false;
        }
        const words = ['ant', 'bat', 'cat', 'dog', 'elk', 'fox', 'gnu', 'hen', 'ibis'];
        const miss = ['far', 'away'], probe = ['no', 'absent', 'never'];
        let hits = 0;
        for (let i = 0; i < 1600; i++) {
            if (overlaps(words, i % 2 ? 'fox' : miss, false)) hits++;
        }
        for (let n = 1; n <= words.length; n++) {
            const row = words.slice(0, n);
            if (overlaps(row, miss)) throw 'unexpected hit';
            for (let j = 0; j < n; j++) {
                probe[2] = words[j];
                if (overlaps(row, probe)) hits++;
            }
            row[n - 1] = 'replaced';
            if (overlaps(row, probe)) throw 'stale entry';
            if (overlaps(row, ['other', ['re', 'placed'].join('')])) hits++;
        }
        const row = words.slice(0, 6);
        delete row[3];
        console.log(hits, overlaps(row, ['absent', undefined]));
        row[3] = NaN;
        console.log(overlaps(row, ['absent', NaN]));
        const late = ['fox', 'absent'];
        Object.defineProperty(late, 1, {get() { throw 'read past hit'; }});
        console.log(overlaps(row, late));
    "#;
    let out = zipp_vm::run(src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["854 true", "true", "true"]);
}

#[test]
fn singleton_proof_does_not_extend_a_fixed_loop_bound() {
    let src = r#"
        function firstOnly(stack, list) {
            if (typeof list === 'string') list = [list];
            let i = -1;
            while (++i < 1) {
                if (stack.includes(list[i])) return true;
            }
            return false;
        }
        let count = 0;
        const stack = ['yes'], list = ['no', 'yes'];
        for (let i = 0; i < 3000; i++) {
            if (firstOnly(stack, i % 2 ? list : 'yes')) count++;
        }
        console.log(count);
    "#;
    assert_eq!(zipp_vm::run(src).unwrap().output, ["1500"]);
}

#[test]
fn standalone_method_read_can_invoke_a_getter() {
    let src = r#"
        let reads = 0;
        const watch = {get includes() { reads++; return true; }};
        function search(stack, list, observer) {
            if (typeof list === 'string') list = [list];
            if (!list || list.length === 0) return false;
            let i = -1;
            while (++i < list.length) {
                observer.includes;
                const item = list[i];
                if (stack.includes(item)) return true;
            }
            return false;
        }
        const stack = ['yes'], miss = ['no', 'maybe'];
        for (let i = 0; i < 3000; i++) search(stack, i % 2 ? 'yes' : miss, watch);
        console.log(reads);
    "#;
    assert_eq!(zipp_vm::run(src).unwrap().output, ["4500"]);
}
