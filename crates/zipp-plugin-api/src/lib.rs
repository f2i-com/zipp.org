//! Stable plugin ABI, zero-dependency dynamic library loader, and compact LZ
//! asset compression for ZIPP's modular plugin architecture.
//!
//! Every language plugin (`zipp_lang_ts`, `zipp_lang_php`, `zipp_lang_rust`,
//! `zipp_lang_python`, `zipp_lang_lua`, or any third-party language) and every
//! runtime capability plugin (`zipp_plugin_node`, `zipp_plugin_wasm`,
//! `zipp_plugin_gpu`) exports a single C symbol:
//!
//! ```c
//! const ZippPluginV1* zipp_plugin_entry(uint32_t abi_version);
//! ```
//!
//! Core `zipp` stays tiny (pure ECMAScript ES2025 VM + native JIT + loader) and
//! loads plugins dynamically on demand, exposing the live VM through
//! [`abi::ZippHostVtable`] and shared register bytecode (`ZBC`).

pub mod abi;
pub mod loader;
pub mod lz;
pub mod sha256;

pub use abi::{
    ZippGcMarkFn, ZippGcTraceFn, ZippHostVtable, ZippNativeDecl, ZippNativeFn, ZippOwnedBuf,
    ZippPluginKind, ZippPluginV1, ZippSlice, ZippStatus, ZippVal, ZIPP_PLUGIN_ABI_VERSION,
};
pub use loader::{LoadedPlugin, PluginManager, PluginPolicy};
