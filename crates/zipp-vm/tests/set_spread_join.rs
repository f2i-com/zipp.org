//! A spread of a Set subclass must observe iterator mutations. A short
//! array join must still convert the separator before reading an element.

#[test]
fn set_spread_keeps_order_and_skips_deleted_entries() {
    let out = zipp_vm::run(
        r#"
        class Tags extends Set {
            get text() { return [...this].join('|'); }
        }
        const t = new Tags();
        t[Symbol('owner')] = {};
        t.add('red');
        function middle(s) { return ['a', ...s, 'z'].join('/'); }
        for (let i = 0; i < 4000; i++) {
            if (t.text !== 'red' || middle(t) !== 'a/red/z') throw i;
        }
        t.add('green').add('blue').add('pink');
        t.delete('red');
        t.delete('blue');
        t.add('red');
        console.log(t.text, middle(t));
        t.clear();
        console.log(t.text.length, middle(t));
        t.add('\uD800');
        console.log(t.text.length, t.text.charCodeAt(0));
        t.clear();
        t.add(null).add(undefined);
        console.log(t.text, middle(t));
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            "green|pink|red a/green/pink/red/z",
            "0 a/z",
            "1 55296",
            "| a///z"
        ]
    );
}

#[test]
fn set_spread_observes_iterator_getters_and_replaced_next() {
    let out = zipp_vm::run(
        r#"
        class Tags extends Set {}
        const tags = new Tags(['x']);
        function read(s) { return [...s].join('/'); }
        for (let i = 0; i < 4000; i++) if (read(tags) !== 'x') throw i;
        let gets = 0, calls = 0;
        const proto = Object.getPrototypeOf(tags.values()), saved = proto.next;
        proto.next = function() {
            ++calls;
            const r = saved.call(this);
            if (!r.done) r.value = 'patched';
            return r;
        };
        const result = read(tags);
        proto.next = saved;
        console.log(result, calls, read(tags));
        Object.defineProperty(Tags.prototype, Symbol.iterator, {
            get() {
                ++gets;
                return function() { ++calls; return ['a','b'].values(); };
            }
        });
        console.log(read(tags), gets, calls);
        Object.defineProperty(tags, Symbol.iterator, {
            get() { ++gets; throw 'stop'; }
        });
        try { read(tags); } catch (e) { console.log(e, gets, calls); }
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["patched 2 x", "a/b 1 3", "stop 2 3"]);
}

#[test]
fn short_join_observes_separator_conversion_and_method_replacement() {
    let out = zipp_vm::run(
        r#"
        function join(a, sep) { return a.join(sep); }
        const a = ['x'];
        for (let i = 0; i < 4000; i++) if (join(a, '/') !== 'x') throw i;
        let events = '';
        const sep = { toString() { events += 's'; a[0] = 'changed'; return ':'; } };
        console.log(join(a, sep), events, join([], sep).length, events);
        try { join([], Symbol()); } catch (e) { console.log(e.name); }
        try { join([Symbol()], '/'); } catch (e) { console.log(e.name); }
        const b = [1];
        Object.defineProperty(b, 0, { get() {
            events += 'g';
            return { toString() { events += 'v'; return 'ok'; } };
        } });
        console.log(join(b, sep), events, join([null], '/').length, join([,], '/').length);
        const saved = Array.prototype.join;
        Array.prototype.join = function() { return 'patched'; };
        const result = join(a, '/');
        Array.prototype.join = saved;
        console.log(result, join(a, '/'));
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            "changed s 0 ss",
            "TypeError",
            "TypeError",
            "ok sssgv 0 0",
            "patched changed"
        ]
    );
}
