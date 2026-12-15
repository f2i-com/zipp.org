//! Private plugin metadata. The frontend keeps function IDs stable and fills
//! the entry before handing the complete, self-contained ZBC to any ABI v2 host.
use zipp_bytecode::{bytecode::Program, codec};

const LAYOUT: (usize, usize, usize) = include!(concat!(env!("OUT_DIR"), "/runtime_layout.rs"));

pub fn load() -> Result<Program, String> {
    let packed = include_bytes!(concat!(env!("OUT_DIR"), "/runtime.zbc.zlz1"));
    let header = zipp_plugin_api::lz::decompress(packed)?;
    codec::decode(&header, None)
}

pub fn encode(program: &Program, source: &str) -> Option<Vec<u8>> {
    // Runtime variants compiled by the host have a real root function.
    // Only the matching build-time skeleton has an empty root.
    if !program.functions.first()?.code.is_empty() {
        return codec::encode(program, None);
    }
    let (entry, count, split) = LAYOUT;
    let packed = include_bytes!(concat!(env!("OUT_DIR"), "/functions.zlz1"));
    let functions = zipp_plugin_api::lz::decompress(packed).ok()?;
    let (before, after) = functions.split_at_checked(split)?;
    codec::encode_with_runtime(
        program,
        codec::RuntimeFunctions {
            source,
            entry,
            count,
            before,
            after,
        },
    )
}
