//! A single long invocation reaches the loop tier before whole-function
//! compilation. Coercion can replace an array and throw during a literal test.

#[test]
fn regexp_loop_refreshes_pins_and_does_not_replay_a_throw() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        let values = new Uint8Array([1, 2]);
        let calls = 0, sum = 0, last;
        const text = {
            toString() {
                ++calls;
                if (calls === 2001) values = new Uint8Array([7, 8]);
                if (calls === 4001) throw "stop";
                return "x";
            }
        };
        function scan(arg) {
            for (let i = 0; i < 5000; i++) {
                const re = /x/g;
                if (re === last || re.lastIndex !== 0) return;
                last = re;
                if (/x/.test(arg)) sum += values[i & 1];
                re.lastIndex = 1;
            }
        }
        try { scan(text); }
        catch (e) { console.log(e, calls, sum, last.lastIndex); }
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["stop 4001 18000 0"]);
}
