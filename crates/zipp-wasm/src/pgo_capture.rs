//! The counters of an instrumented build, handed to the host.
//!
//! `pgo-build.sh` compiles this into the throwaway module it trains ZIPP Lite
//! in, with `--cfg zipp_pgo_capture`; no other build sets that. It is a `cfg`
//! and not a Cargo feature because Cargo hashes a crate's features and its
//! dependencies into every symbol name, and a profile finds its functions by
//! name: with either, this crate's would have gone unmatched.
//!
//! LLVM's own profile runtime is C, which rustc does not ship for wasm32. The
//! part of it a single-threaded module without value profiling needs is this:
//! a header, then three linker sections as they lie in memory.

use wasm_bindgen::prelude::*;

extern "C" {
    // Where wasm-ld puts the bounds of the sections the instrumentation adds.
    static __start___llvm_prf_data: u8;
    static __stop___llvm_prf_data: u8;
    static __start___llvm_prf_cnts: u8;
    static __stop___llvm_prf_cnts: u8;
    static __start___llvm_prf_names: u8;
    static __stop___llvm_prf_names: u8;
}

/// Every instrumented crate refers to this symbol, to link LLVM's runtime in.
#[no_mangle]
static __llvm_profile_runtime: i32 = 0;

/// `"\xfflprofR\x81"`, the raw format's magic number for 32-bit pointers.
const MAGIC: u64 = u64::from_be_bytes(*b"\xfflprofR\x81");
/// The raw format written here, LLVM 19 to 21's, and its flag for profiles of
/// LLVM IR (`-Cprofile-generate`'s). The `llvm-profdata` of a toolchain whose
/// instrumentation writes another format refuses this one.
const VERSION: u64 = 10 | 1 << 56;
/// The size of one function's record in `__llvm_prf_data`.
const RECORD: usize = 48;
/// The last kind of value the format can profile (virtual table addresses).
const LAST_VALUE_KIND: u64 = 2;

/// What LLVM's runtime would have written to a `.profraw` file: everything
/// counted since the module was instantiated, for `llvm-profdata merge`.
#[wasm_bindgen(js_name = pgoCapture)]
pub fn pgo_capture() -> Vec<u8> {
    // SAFETY: each pair bounds one section of this module's linear memory,
    // and nothing else runs while the bytes are copied.
    let section = |start: *const u8, stop: *const u8| unsafe {
        std::slice::from_raw_parts(start, stop as usize - start as usize)
    };
    let data = section(&raw const __start___llvm_prf_data, &raw const __stop___llvm_prf_data);
    let counters = section(&raw const __start___llvm_prf_cnts, &raw const __stop___llvm_prf_cnts);
    let names = section(&raw const __start___llvm_prf_names, &raw const __stop___llvm_prf_names);
    assert_eq!(data.len() % RECORD, 0, "this LLVM writes other function records");

    let address = |s: &[u8]| s.as_ptr() as usize as u32;
    let header: [u64; 16] = [
        MAGIC,
        VERSION,
        0, // binary IDs
        (data.len() / RECORD) as u64,
        0, // padding before the counters
        (counters.len() / 8) as u64,
        0, // padding after the counters
        0, // coverage bitmap bytes
        0, // padding after the bitmap
        names.len() as u64,
        address(counters).wrapping_sub(address(data)) as u64,
        0, // the bitmap's distance from the records
        address(names) as u64,
        0, // virtual tables
        0, // virtual table names
        LAST_VALUE_KIND,
    ];
    let mut out: Vec<u8> = header.iter().flat_map(|field| field.to_le_bytes()).collect();
    out.extend_from_slice(data);
    out.extend_from_slice(counters);
    out.extend_from_slice(names);
    out.resize(out.len().next_multiple_of(8), 0);
    out
}
