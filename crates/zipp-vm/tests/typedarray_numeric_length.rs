//! Numeric lengths, intrinsic identity and observable constructor fallbacks.

#[test]
fn typed_array_lengths_preserve_conversion_and_new_target() {
    let result = zipp_vm::run(
        r#"
        let checked = 0;
        for (const C of [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array,
                         Uint16Array, Int32Array, Uint32Array, Float32Array,
                         Float64Array, BigInt64Array, BigUint64Array, Float16Array]) {
            const a = new C(3);
            if (a.length === 3 && a.byteLength === 3 * C.BYTES_PER_ELEMENT &&
                Object.getPrototypeOf(a) === C.prototype) checked++;
        }
        console.log(checked);
        const C = Uint8Array;
        console.log(new C().length, new C(undefined).length, new C(NaN).length,
                    new C(-0.9).length, new C(2.99, Symbol()).length);
        let first;
        for (const arg of [-1, -1.5, Infinity, -Infinity, 2 ** 53, 2 ** 32, 1n, Symbol()]) {
            try { new C(arg); }
            catch (e) { console.log(e.name, e !== first); if (!first) first = e; }
        }
        let reads = 0;
        const nt = new Proxy(function () {}, {
            get(t, k) { if (k === "prototype") reads++; return t[k]; }
        });
        const derived = Reflect.construct(C, [1], nt);
        console.log(reads, Object.getPrototypeOf(derived) === nt.prototype);
        const P = new Proxy(C, { construct(t, args) { return { length: args[0] }; } });
        console.log(new P(-1).length, new C([4, 5]).join(","));
        "#,
    )
    .expect("source compiles");
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(
        result.output,
        [
            "12",
            "0 0 0 0 2",
            "RangeError true",
            "RangeError true",
            "RangeError true",
            "RangeError true",
            "RangeError true",
            "RangeError true",
            "TypeError true",
            "TypeError true",
            "1 true",
            "-1 4,5",
        ]
    );
}
