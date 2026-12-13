//! Hot calls retain the captured callee and evaluate each operand once.

#[test]
fn shared_capture_cells_do_not_imply_function_identity() {
    let out = zipp_vm::run(
        r#"
        function equal(a, b) { return a === b; }
        function test() {
            let n = 0;
            const a = () => ++n, b = () => ++n;
            let matches = 0;
            for (let i = 0; i < 3000; i++) {
                matches += equal(a, b);
                matches += equal(a, a);
            }
            console.log(a === b, a === a, matches, a(), b());
            // Search through both inline captures and an out-of-line capture list.
            let i = 0, j = 0, k = 0;
            const wide = () => ++n + ++i + ++j + ++k;
            const items = [a, b, wide, "packed", "a longer string"];
            for (let t = 0; t < 1000; t++) {
                const key = (t & 1) ? "PACKED".toLowerCase() : "a longer string";
                if (items.indexOf(key) !== ((t & 1) ? 3 : 4) || items.includes("missing")) {
                    throw "string search";
                }
            }
            console.log(items.indexOf(b), items.includes(() => ++n), wide());
        }
        test();
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["false true 3000 1 2", "1 false 6"]);
}

#[test]
fn builtin_name_misses_preserve_callee_receiver_and_throws() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        class Writer {
            constructor() { this.calls = 0; }
            push(x) {
                this.calls++;
                if (x < 0) throw this;
                return x + 1;
            }
            get(x) { return this.calls + x; }
        }
        function argument(w, x) {
            if (x === 7) w.push = () => 100;
            return x;
        }
        function write(w, x, n) {
            let sum = 0;
            for (let i = 0; i < n; i++) sum += w.push(argument(w, x));
            return sum;
        }
        function read(w, x) { return w.get(argument(w, x)); }
        const w = new Writer();
        for (let i = 0; i < 200; i++) {
            if (write(w, 2, 40) !== 120 || read(w, 1) !== w.calls + 1) throw "warmup";
        }
        console.log(w.calls, write([], 2, 3), read(new Map([[1, 42]]), 1));
        try { write(w, -1, 4); } catch (e) { console.log(e === w, w.calls); }
        console.log(write(w, 7, 2), w.calls);
        let gets = 0;
        const other = { bias: 10, get push() {
            const tag = ++gets;
            return function(x) { return this.bias + x + tag; };
        }};
        console.log(write(other, 2, 2), gets);
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["8000 6 42", "true 8001", "108 8002", "27 2"]);
}

#[test]
fn typed_nan_payloads_and_finite_values_cannot_redirect_call_exits() {
    let out = zipp_vm::run(
        r#"
        const data = new ArrayBuffer(8), words = new DataView(data);
        const floats = new Float64Array(data);
        function get(arr) { return arr[0]; }
        function read(f, arr) { return f(arr); }
        function asNum(arr) { return +arr[0]; }
        function writeAndRead(lo, hi, n) {
            words.setUint32(0, lo, true);
            words.setUint32(4, hi, true);
            let total = 0;
            for (let i=0;i<n;++i) {
                if (Number.isNaN(read(get, floats))) ++total;
                if (Number.isNaN(read(asNum, floats))) ++total;
            }
            return total;
        }
        for (const lo of [0xfffffffa,0xfffffffb,0xfffffffd,0xfffffffe,0xffffffff]) {
            console.log(writeAndRead(lo, 0xffffffff, 1200),writeAndRead(lo,0xbff00000,400));
        }
        let calls=0, clean=0;
        function route(n) {
            try {
                calls++;
                if (n<0) throw n;
                return n+1;
            } finally { ++clean; }
        }
        function run() {
            let sum = 0;
            for (let i=0; i<2400; ++i) {
                try { sum += route(i%16 ? i : -1); }
                catch (e) { sum += e; }
            }
            return sum;
        }
        console.log(run(),calls,clean);
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(
        out.output,
        ["2400 0", "2400 0", "2400 0", "2400 0", "2400 0", "2702100 2400 2400"]
    );
}

#[test]
fn hot_character_reads_preserve_receiver_lookup_and_argument_order() {
    let out = zipp_vm::run(
        r#"
        function read(s, i, delta) { return s.charCodeAt(i - delta); }
        let text = "";
        for (let i = 0; i < 4000; ++i) {
            if (read("abcdef", 2, 1) !== 98) throw i;
            if (i < 50) text += "aπ";
        }
        console.log(read(text, 100, 1), read("", 0, 0), read("🚀", 1, 0));
        let log = "";
        const obj = {
            get charCodeAt() {
                log += "get ";
                return function(i) { log += "call"; return this === obj && i; };
            }
        };
        const index = {valueOf() { log += "arg "; return 5; }};
        console.log(read(obj, index, 1), log);
        const saved = String.prototype.charCodeAt;
        String.prototype.charCodeAt = i => i + 100;
        const result = read("x", 2, 1);
        String.prototype.charCodeAt = saved;
        console.log(result, read("x", 1, 1));
        "#,
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output, ["960 NaN 56960", "4 get arg call", "101 120"]);
}
