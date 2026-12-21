//! Alternate resolved and caller-retained callees. A nested call detaches the
//! running method, then changes a hot data read to a getter after warmup.

#[test]
fn resume_after_detachment_does_not_repeat_effects() {
    let src = r#"
"use strict";
function dispatch(sink, token, retain) {
    if (!retain) return sink.step(token);
    const saved = sink.step;
    return saved(token);
}
function make(n) {
    const delta = n & 3;
    return {
        calls: 0,
        step: n & 2 ? function add(t) {
            t.sink.calls++;
            t.sink.detach(t);
            return t.value + 1;
        } : function sub(t) {
            t.sink.calls++;
            t.sink.detach(t);
            return t.value - 1;
        },
        detach(t) {
            this.step = function next(token) { return token.n + delta; };
            const batch = [{ n: t.n }, { n: t.n + 3 }];
            if (t.n >= 1200 && t.n % 7 < 2) {
                Object.defineProperty(t, "value", { get() {
                    this.sink.calls++;
                    if (this.n % 3 === 0) throw this;
                    return batch[1].n;
                }});
            }
        }
    };
}
let sum = 0, calls = 0, caught = 0;
for (let i = 0; i < 2048; i++) {
    const sink = make(i);
    const token = { n: i, value: i, sink };
    try { sum += dispatch(sink, token, i & 1); }
    catch (e) { if (e !== token) throw e; caught++; }
    sum += dispatch(sink, token, i & 1);
    calls += sink.calls;
}
console.log(sum, calls, caught);
"#;
    let out = zipp_vm::run(src).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["4065854 2290 80"]);
}
