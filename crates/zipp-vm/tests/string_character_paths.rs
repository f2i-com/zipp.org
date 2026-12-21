//! String length, indexed character reads, and ASCII construction after warmup.

#[test]
fn scan_packed_and_pinned_strings_with_mixed_indices() {
    let out = zipp_vm::run(
        r#"
        function scan(s, i) {
            const n = s.length;
            if (i >= n) return n;
            return s.charCodeAt(i) | 0;
        }
        const text = 'abcdefghijklmnopqrstuvwx';
        let sum = 0;
        for (let i = 0; i < 20000; i++) sum += scan(i & 1 ? text : 'abcd', i & 3);
        console.log(sum, scan('', 0), scan([], 0), scan([1, 2], 2));
        console.log(scan('abc', 1.8), scan(text, '2'), scan('abc', -1), scan(text, NaN));
        console.log(scan('A\uD83D\uDE00', 1), scan('A\uD83D\uDE00', 2));
        let calls = 0;
        console.log(scan(text, { valueOf() { calls++; return 4; } }), calls);
        String.prototype.charCodeAt = () => 505;
        console.log(scan(text, 1));
        "#,
    )
    .unwrap();
    assert_eq!(
        out.output,
        ["1970000 0 0 2", "98 99 0 97", "55357 56832", "101 2", "505"]
    );
}

#[test]
fn ascii_construction_preserves_coercions_and_range_errors() {
    let out = zipp_vm::run(
        r#"
        function point(x) { return String.fromCodePoint(x); }
        function unit(x) { return String.fromCharCode(x); }
        let sum = 0;
        for (let i = 0; i < 20000; i++) {
            sum += point(i & 127).charCodeAt(0) + unit(i & 127).charCodeAt(0);
        }
        console.log(sum, point('65'), point(128).charCodeAt(0), point(0x1F600).length);
        console.log(unit(-1).charCodeAt(0), unit(65.9), unit(65536).charCodeAt(0));
        let calls = 0;
        console.log(point({ valueOf() { calls++; return 66; } }), calls);
        let errors = 0;
        for (const x of [-1, 1.5, 0x110000, Infinity, NaN]) {
            try { point(x); } catch (e) { if (e instanceof RangeError) errors++; }
        }
        String.fromCodePoint = () => 'patched';
        console.log(errors, point(65));
        "#,
    )
    .unwrap();
    assert_eq!(
        out.output,
        ["2536928 A 128 2", "65535 A 0", "B 1", "5 patched"]
    );
}
