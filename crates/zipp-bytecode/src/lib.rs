#![cfg_attr(feature = "safe-sandbox", forbid(unsafe_code))]

//! Shared register bytecode IR (`Instr`, `FuncProto`, `Program`), NaN-boxed
//! `Value`, structural validator, and `ZBC` binary wire codec shared by
//! `zipp-vm` and zero-duplication dynamic language plugins (`zipp-lang-rust`,
//! `zipp-lang-php`, `zipp-lang-python`).

pub mod bytecode;
#[cfg(any(feature = "zbc-codec", not(any(target_arch = "wasm32", feature = "wasm-lite"))))]
pub mod codec;
pub mod validate;
pub mod value;

/// High-bit tag in `FuncProto::constants` marking an index into `string_constants`.
pub const STRING_CONST_BIT: u32 = 0x8000_0000;

/// Maximum inline value upvalues stored directly in `Upvals::Vals` without a `Cell`.
pub const INLINE_VAL_UPVALS_CAP: usize = 3;
