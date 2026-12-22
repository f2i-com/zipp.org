//! Compile the fixed runtime on the build host. Only the replaceable entry,
//! global metadata and empty function slots are decoded by the frontend.
use std::path::Path;
use zipp_vm::bytecode_ir::codec;

pub fn write(out: &Path, source: &str, entry_name: &str) {
    let bytes = zipp_vm::zbc::encode_js_source(source, false).expect("compile bundled runtime");
    let mut program = codec::decode(&bytes, None).expect("decode compiled runtime");
    // A program never sees the runtime's functions as JavaScript text, which
    // is two thirds of the bytecode: `toString` gives their native form.
    program.functions.iter_mut().for_each(|f| f.source = Default::default());
    program.classes.iter_mut().for_each(|c| c.source = Default::default());
    let bytes = codec::encode(&program, None).expect("encode compiled runtime");
    let entry = program
        .functions
        .iter()
        .position(|f| f.name == entry_name)
        .expect("runtime has an entry");
    assert_ne!(entry, 0, "runtime root must remain distinct from the entry");
    let count = program.functions.len();
    let (mut functions, after) = codec::split_runtime(&mut program, entry, "");
    // Verify every compiled runtime against the compiler's output. A codec
    // change must fail the build rather than silently corrupt references to
    // immutable functions.
    let restored = codec::encode_with_runtime(
        &program,
        codec::RuntimeFunctions {
            source: "",
            entry,
            count,
            before: &functions,
            after: &after,
        },
    )
    .expect("reassemble runtime");
    assert!(
        restored == bytes,
        "precompiled runtime failed the ZBC round trip"
    );
    let split = functions.len();
    functions.extend_from_slice(&after);
    let header = codec::encode(&program, None).expect("encode runtime metadata");
    for (name, data) in [("runtime.zbc.zlz1", header), ("functions.zlz1", functions)] {
        let path = out.join(name);
        let packed = zipp_plugin_api::lz::compress(&data);
        if std::fs::read(&path).as_deref().ok() != Some(packed.as_slice()) {
            std::fs::write(path, packed).expect("write runtime bytecode");
        }
    }
    std::fs::write(
        out.join("runtime_layout.rs"),
        format!("({entry}, {count}, {split})"),
    )
    .expect("write runtime layout");
}
