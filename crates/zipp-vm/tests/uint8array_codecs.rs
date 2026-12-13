//! Hex and Base64 share output buffers but have different rules for partial
//! input. These cases also cover the points where option getters can run.

fn check(source: &str, expected: &[&str]) {
    let result = zipp_vm::run(source).expect("compiles");
    assert_eq!(result.error, None);
    assert_eq!(result.output, expected);
}

#[test]
fn options_run_before_length_and_byte_reads() {
    check(
        r#"
        const buf = new ArrayBuffer(3, {maxByteLength: 8});
        const bytes = new Uint8Array(buf);
        bytes.set([255, 238, 221]);
        const log = [];
        console.log(bytes.toBase64({
            get alphabet() { log.push("a"); buf.resize(2); return "base64url"; },
            get omitPadding() { log.push("p"); bytes[1] = 255; return true; }
        }));
        const result = bytes.setFromBase64("Zm9v", {
            get alphabet() { log.push("a"); buf.resize(4); return "base64"; },
            get lastChunkHandling() { log.push("l"); buf.resize(3); return "strict"; }
        });
        console.log(log.join(""), result.read, result.written, bytes.toHex());
        const fixed = new Uint8Array(buf, 1, 2);
        try {
            fixed.setFromBase64("", { get lastChunkHandling() { buf.resize(1); } });
        } catch (e) { console.log(e.name); }
        console.log(bytes.toHex());
        "#,
        &["__8", "apal 4 3 666f6f", "TypeError", "66"],
    );
}

#[test]
fn validation_order_and_detachment_are_observable() {
    check(
        r#"
        const calls = [];
        function attempt(f) { try { f(); return "ok"; } catch (e) { return e.name || e; } }
        const src = new Uint8Array(4);
        const dst = new Uint8Array(4);
        const opts = {
            get alphabet() { calls.push("a"); return "base64"; },
            get omitPadding() { calls.push("p"); src.buffer.transfer(); },
            get lastChunkHandling() { calls.push("l"); dst.buffer.transfer(); }
        };
        const imm = new Uint8Array(new ArrayBuffer(1).transferToImmutable());
        console.log(attempt(() => imm.setFromBase64("", opts)),
                    attempt(() => src.setFromBase64(7, opts)),
                    attempt(() => Uint8Array.prototype.toBase64.call(new Int8Array(1), opts)),
                    calls.length);
        console.log(attempt(() => src.toBase64(opts)), attempt(() => dst.setFromBase64("?", opts)),
                    calls.join(""));
        console.log(attempt(() => src.toBase64({ get alphabet() { throw "getter"; } })),
                    attempt(() => dst.setFromBase64("", { get lastChunkHandling() { throw "last"; } })));
        "#,
        &[
            "TypeError TypeError TypeError 0",
            "TypeError TypeError apal",
            "getter last",
        ],
    );
}

#[test]
fn decoding_commits_complete_chunks_before_errors() {
    check(
        r#"
        const all = new Uint8Array(8);
        const dst = all.subarray(1, 7);
        function decode(s, opts) {
            try {
                const r = dst.setFromBase64(s, opts);
                console.log(r.read, r.written, all.toHex());
            } catch (e) { console.log(e.name, all.toHex()); }
        }
        decode(" Zm9v YQ= = \n");
        decode("YmFyZh==", {lastChunkHandling: "strict"});
        decode("Zm9vYQ=", {lastChunkHandling: "stop-before-partial"});
        decode("Zm9vYQ=!", {lastChunkHandling: "stop-before-partial"});
        decode("AAAABBBB#");
        const one = new Uint8Array(1);
        const short = one.setFromBase64("AAA!");
        console.log(short.read, short.written);
        try { one.setFromBase64("AA!"); } catch (e) { console.log(e.name); }
        const empty = new Uint8Array(0).setFromBase64("!");
        console.log(empty.read, empty.written);
        console.log(Uint8Array.fromBase64("-_8", {alphabet: "base64url"}).toHex());
        "#,
        &[
            "13 4 00666f6f61000000",
            "SyntaxError 0062617261000000",
            "4 3 00666f6f61000000",
            "SyntaxError 00666f6f61000000",
            "8 6 0000000004104100",
            "0 0",
            "SyntaxError",
            "0 0",
            "fbff",
        ],
    );
}

#[test]
fn hex_checks_utf16_parity_before_writing_even_for_an_empty_target() {
    check(
        r#"
        const bytes = new Uint8Array(2);
        function write(dst, s) {
            try { const r = dst.setFromHex(s); console.log(r.read, r.written, dst.toHex()); }
            catch (e) { console.log(e.name, bytes.toHex()); }
        }
        write(bytes, "11f");
        write(bytes, "22\u{1f600}");
        write(bytes, "330g");
        write(bytes, "1122??");
        write(new Uint8Array(0), "f");
        console.log(Uint8Array.fromHex("00aAfF").toBase64());
        "#,
        &[
            "SyntaxError 0000",
            "SyntaxError 2200",
            "SyntaxError 3300",
            "4 2 1122",
            "SyntaxError 1122",
            "AKr/",
        ],
    );
}

#[cfg(feature = "safe-sandbox")]
#[test]
fn encoded_strings_and_decoded_buffers_obey_the_heap_ceiling() {
    for expression in [
        "bytes.toHex()",
        "bytes.toBase64()",
        "Uint8Array.fromHex(text)",
    ] {
        let script = format!(
            "var bytes = new Uint8Array(262144); var text = 'aa'.repeat(524288);
             function convert() {{ return {expression}.length; }}"
        );
        let mut vm = zipp_vm::embed::compile_script(&script).expect("compiles");
        vm.run_init().expect("initializes");
        vm.set_limits(10_000_000, None);
        let ceiling = vm.heap_bytes() + 65536;
        vm.set_heap_limit(ceiling);
        let _ = vm.call_global("convert", &[]);
        let error = vm
            .resource_limit_error()
            .expect("must exhaust the heap budget");
        assert!(error.contains("memory budget"), "{expression}: {error}");
    }
}
