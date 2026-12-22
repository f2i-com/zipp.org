//! A persistent zipp VM for browser hosts, over wasm-bindgen.
//!
//! The engine keeps one script alive across many re-entries: the host compiles
//! it once, then reads and writes its top-level bindings by slot, calls its
//! functions, and delivers events — the shape a UI runtime needs, as opposed to
//! `zipp js file.js`'s run-once-and-exit.
//!
//! Everything the script can reach outside itself is defined in `preamble.js`
//! as ordinary JavaScript, and reaches the host through exactly two channels:
//!
//! - `__zippHostCall(kind, ...args)` — SYNCHRONOUS, strings in and one string
//!   out. `db` and `localStorage` use it, because scripts call
//!   `db.query(...)` mid-expression and cannot await. So does
//!   `host.callSync(kind, ...args)`: application-defined operations answered
//!   by the host's app bridge ([`Engine::set_app_bridge`]), each granted by
//!   name as `app.<kind>`.
//! - a queue drained by [`Engine::drainPendingHostCalls`] — ASYNCHRONOUS, for
//!   `host.call(kind, args, cb)`, whose callback the host resolves later.
//!
//! The split is not stylistic: a synchronous bridge cannot await (although its
//! trusted host adapter can still perform arbitrary synchronous host work), and
//! an asynchronous one cannot be read inline.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use wasm_bindgen::prelude::*;

/// The platform allocator, reporting what it has outstanding to the engine
/// (`zipp_vm::note_every_block`).
///
/// An array pushed to a megabyte, an object with twenty thousand keys and a
/// filling Map grow in place: no object is allocated, so the collector's
/// schedule saw nothing, the heap ceiling ended scripts whose live set was a
/// megabyte, and growth fast enough reached the end of the linear memory
/// before any poll and trapped the instance. What is outstanding is the one
/// figure that covers every such route.
struct ReportingAlloc;

#[global_allocator]
static GLOBAL_ALLOCATOR: ReportingAlloc = ReportingAlloc;

// SAFETY: every method forwards its arguments unchanged to the platform
// allocator, whose `GlobalAlloc` implementation carries the contract; the
// reports only add to and subtract from a counter.
//
// Kept out of line: inlined, the release's report went into every drop in the
// module (10 KB), for a call the allocator behind it dwarfs.
unsafe impl std::alloc::GlobalAlloc for ReportingAlloc {
    #[inline(never)]
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        let p = unsafe { std::alloc::System.alloc(layout) };
        if !p.is_null() {
            zipp_vm::note_every_block(0, layout.size());
        }
        growth::check();
        p
    }

    #[inline(never)]
    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
        let p = unsafe { std::alloc::System.alloc_zeroed(layout) };
        if !p.is_null() {
            zipp_vm::note_every_block(0, layout.size());
        }
        growth::check();
        p
    }

    #[inline(never)]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        zipp_vm::note_every_block(layout.size(), 0);
        unsafe { std::alloc::System.dealloc(ptr, layout) }
    }

    #[inline(never)]
    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, new_size: usize) -> *mut u8 {
        let p = unsafe { std::alloc::System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            zipp_vm::note_every_block(layout.size(), new_size);
        }
        growth::check();
        p
    }
}

/// Linear memory grows in steps of half its size (at most 64 MiB), not by
/// what each allocation lacks.
///
/// The platform allocator (dlmalloc) asks `memory.grow` for just what the
/// request it cannot serve needs, rounded to 64 KiB, so a program that comes
/// to hold 170 MB grew the memory up to 2,700 times: the first `import
/// torch` does (41 to 211 MB). A grow is not cheap. In Node and Chromium
/// those grows (and the JavaScript collections the growing memory set off)
/// were 600 of the import's 900 ms; in WebKit, which appears to copy the
/// whole memory into a new buffer on a grow, they were nearly all of its
/// 37 s, and 1.5 of the 1.75 s that compiling the Python runtime takes.
///
/// So when a call into the allocator has grown the memory, a block of half
/// the new size is allocated and freed at once: dlmalloc takes it from fresh
/// pages adjacent to the top of its heap, and freed it merges back into the
/// top, where the next allocations are carved from without a grow (the
/// WebAssembly allocator never returns memory). Growing is then two grows
/// per step, and a step is half the memory: the memory after compiling the
/// Python runtime is 43 MB (41.5 before), after the first `import torch` 213
/// MB (211). Untouched, the extra pages cost no resident memory, and what is
/// outstanding (`note_every_block`) does not include them. A step the 1 GiB
/// maximum cannot fit is halved until it fits, or skipped.
mod growth {
    #[cfg(target_arch = "wasm32")]
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    #[cfg(target_arch = "wasm32")]
    const PAGE: usize = 65536;
    /// The smallest and largest step.
    #[cfg(target_arch = "wasm32")]
    const MIN_STEP: usize = 1 << 20;
    #[cfg(target_arch = "wasm32")]
    const MAX_STEP: usize = 64 << 20;
    /// The memory's size in pages after the last call into the allocator.
    #[cfg(target_arch = "wasm32")]
    static SEEN: AtomicUsize = AtomicUsize::new(0);

    /// After a call into the allocator that may have grown the memory.
    #[inline]
    pub(super) fn check() {
        #[cfg(target_arch = "wasm32")]
        {
            let pages = core::arch::wasm32::memory_size(0);
            if pages != SEEN.load(Relaxed) {
                grew(pages);
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    #[cold]
    #[inline(never)]
    fn grew(pages: usize) {
        use std::alloc::{GlobalAlloc, Layout, System};
        let mut step = (pages * PAGE / 2).clamp(MIN_STEP, MAX_STEP);
        while step >= MIN_STEP {
            if let Ok(layout) = Layout::from_size_align(step, 16) {
                // SAFETY: a fresh block of a valid layout, freed with it.
                unsafe {
                    let block = System.alloc(layout);
                    if !block.is_null() {
                        System.dealloc(block, layout);
                        break;
                    }
                }
            }
            step /= 2;
        }
        SEEN.store(core::arch::wasm32::memory_size(0), Relaxed);
    }
}

// `parse_f64` is the engine's decimal parser. Use it for every number read
// here: one `str::parse::<f64>()` in this crate links core's 10 KB
// power-of-five table back into every module.
use zipp_vm::embed::{
    compile_script_with_preamble_and_origin, parse_f64, CompileOptions, ConsoleStream,
    FingerprintBudget, HostCallError, HostCtx, HostValue, HostValueBudget, ScriptGoal,
    ScriptOrigin, ScriptState, Symbol, SymbolScope,
    DEFAULT_HOST_VALUE_MAX_NODES, DEFAULT_HOST_VALUE_MAX_STRING_BYTES,
    DEFAULT_HOST_VALUE_WORK_PER_NODE,
};

// js-sys's stable Array::is_array/Object::keys/Array indexing bindings do not
// catch JavaScript exceptions. A revoked Proxy, or an ownKeys/length/index trap,
// can therefore unwind through WebAssembly while wasm-bindgen is holding the
// exported Engine's mutable WasmRefCell borrow. Rust destructors do not run on
// that path, leaving the Engine permanently "recursively borrowed". Host values
// are hostile boundary data, so use catch-enabled bindings for every operation
// that can invoke a Proxy trap.
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = Array, js_name = isArray, catch)]
    fn try_array_is_array(value: &JsValue) -> Result<bool, JsValue>;

    #[wasm_bindgen(js_namespace = Object, js_name = keys, catch)]
    fn try_object_keys(value: &JsValue) -> Result<js_sys::Array, JsValue>;

    /// `new Float32Array(view)`: an owned copy of a host Float32Array.
    #[wasm_bindgen(js_name = Float32Array)]
    type Float32ArrayCopy;
    #[wasm_bindgen(constructor, js_class = Float32Array, catch)]
    fn new(source: &JsValue) -> Result<Float32ArrayCopy, JsValue>;
}

#[cfg(feature = "python")]
mod packages;

/// `src/preamble.js` as `build.rs` writes it: without comment lines.
const PREAMBLE: &str = include_str!(concat!(env!("OUT_DIR"), "/preamble.js"));
const EVAL_PREFIX: &str = "JSON.stringify((function () { return (";
const EVAL_SUFFIX: &str = "); })())";
// `evalInContextRich` marshals the value itself; only the expression wrapper
// remains. It shares `evalInContext`'s per-expression ceiling, which is
// derived from the longer JSON wrapper, so the rich form is never the more
// permissive one.
const RICH_EVAL_PREFIX: &str = "(function () { return (";
const RICH_EVAL_SUFFIX: &str = "); })()";

// Sized for applications, not for snippets. Every one of these was small
// enough that ordinary media work hit it as a wall rather than as a guard:
// a Game Boy cartridge would not fit in a buffer, an 8-second audio frame
// would not fit in a string, base64 of either would not run in one call.
//
// The bound that matters is MAX_APPROX_HEAP_BYTES, which is charged against
// everything and stops a runaway bundle no matter which shape it allocates.
// The individual ceilings only ever refused ONE absurd request; they are now
// set where an absurd request actually begins.
//
// These are lifetime limits for one Engine. They are deliberately fixed at
// the embedding boundary: a guest must not be able to raise its own ceiling,
// and every browser host gets the same fail-closed defaults.
const MAX_INITIAL_SOURCE_BYTES: usize = 16 * 1024 * 1024;
// A script's name is repeated in every frame of every stack it reports.
const MAX_SCRIPT_NAME_BYTES: usize = 4096;
const MAX_DYNAMIC_CODE_SOURCE_BYTES: usize = 64 * 1024;
// `evalInContext` adds a fixed host-controlled wrapper before it enters the
// same VM-wide dynamic compiler gate as guest `eval`/`Function`/ShadowRealm.
const MAX_EVAL_SOURCE_BYTES: usize =
    MAX_DYNAMIC_CODE_SOURCE_BYTES - EVAL_PREFIX.len() - EVAL_SUFFIX.len();
const MAX_EVAL_RETAINED_SOURCE_BYTES: usize = 1024 * 1024;
const MAX_EVAL_CALLS: u32 = 256;
// Sized for a guest that generates code, not for one that calls `eval` a
// handful of times. The previous ceilings -- 256 compiles and 1 MB of source
// for the life of the engine -- were the snippet-shaped bounds the comment
// above warns about. An emulator that compiles its hot paths into JavaScript,
// which is a real workload and one of the few ways a guest gets fast, hit them
// after 158 compiled traces and stopped dead: a spent dynamic-code allowance is
// terminal, not an exception the guest can catch and back off from.
//
// Retained source is the bound that matters here, because dynamic functions are
// leaked deliberately to keep stable addresses and are never reclaimed. 16 MB is
// where an absurd request begins: it is fixed for the life of one Engine, a
// guest still cannot raise it, and it stays far below MAX_APPROX_HEAP_BYTES,
// which remains the bound that catches a runaway bundle whatever shape it
// allocates.
const MAX_DYNAMIC_CODE_RETAINED_SOURCE_BYTES: usize = 16 * 1024 * 1024;
const MAX_DYNAMIC_CODE_CALLS: usize = 16384;
const MAX_DYNAMIC_CODE_FUNCTIONS: usize = 16384;
const MAX_DYNAMIC_CODE_CLASSES: usize = 1024;
const MAX_LIFETIME_STEPS: u64 = 50_000_000;
// The most a host may ask for through `setInstructionBudget`: forty times the
// default, which is the same order as the native embedders' budgets. A host
// can align with a sibling runtime; it cannot switch the fuse off.
const MAX_INSTRUCTION_BUDGET_STEPS: u64 = 2_000_000_000;
const MAX_APPROX_HEAP_BYTES: usize = 512 * 1024 * 1024;
// Whatever a script prints has to fit in one bounded `takeOutput()` — an array
// root plus one node per line — or the host is left holding buffered output it
// can never retrieve. That is a bound on the number of LINES, and this constant
// only bounds bytes, so the two are tied together by charging every line the
// cost of its own entry (see OUTPUT_LINE_OVERHEAD_BYTES in vm/instrument.rs).
// At 8 bytes a line this admits at most 1,048,576 of them, comfortably inside
// DEFAULT_HOST_VALUE_MAX_NODES.
//
// Before that charge existed an empty line cost a single byte, so a stream of
// them reached neither guard and grew until the instance trapped.
const MAX_LIFETIME_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_SYNC_BRIDGE_KIND_BYTES: usize = 64;
const MAX_SYNC_BRIDGE_ARGS: usize = 16;
const MAX_SYNC_BRIDGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_SYNC_CAPABILITY_ENTRIES: u32 = 32;
// The asynchronous queue, on the engine's side of the boundary (the preamble
// keeps guest-visible copies of the queue and pending counts, which are
// bookkeeping, not authority). One drain hands over at most
// MAX_HOST_CALL_DRAIN_REQUESTS requests and MAX_HOST_CALL_DRAIN_STRING_BYTES
// of string payload; what does not fit stays queued for the next drain. A
// single request that does not fit that allowance even on its own can never
// cross and is rejected with explicit settlement instead. The drain moves in
// chunks of MAX_HOST_CALL_DRAIN_CHUNK, halving on a conversion failure, so a
// bad request costs a bounded number of retries rather than a fresh walk of
// the whole queue.
const MAX_HOST_CALL_DRAIN_REQUESTS: u32 = 4096;
/// The preamble's guest-side queue bounds, repeated here so the profile can
/// report them; a unit test holds them to `preamble.js`.
const PREAMBLE_HOST_CALL_QUEUE_MAX: u32 = 4096;
const PREAMBLE_HOST_CALL_PENDING_MAX: u32 = 65536;
const PREAMBLE_HOST_CALL_REQUEST_MAX_UNITS: u32 = 4_194_304;
const MAX_HOST_CALL_DRAIN_CHUNK: u32 = 256;
const MAX_HOST_CALL_DRAIN_STRING_BYTES: usize = 32 * 1024 * 1024;
/// Peeks, retries and rejections one drain may ATTEMPT, whatever it
/// delivers: a rejection settles a request without delivering it, and a
/// failed attempt's work is spent even though its representation budget is
/// rolled back, so neither the request ceiling nor the two representation
/// allowances bounded a drain's work by themselves (the 11 September 2026
/// close audit's ZA-08). The rest of the queue waits for the next drain.
const MAX_HOST_CALL_DRAIN_ATTEMPTS: u32 = 64;
/// Nodes and inspected entries one drain may attempt across every peek,
/// including the failed ones: four times what a single delivered
/// representation may hold.
const MAX_HOST_CALL_DRAIN_WORK_NODES: usize = 4 * DEFAULT_HOST_VALUE_MAX_NODES;
/// String bytes one drain may attempt, on the same terms.
const MAX_HOST_CALL_DRAIN_WORK_BYTES: usize = 4 * MAX_HOST_CALL_DRAIN_STRING_BYTES;
/// The largest request id the guest's counter can hand over exactly (the
/// largest safe integer). Ids are
/// JavaScript Numbers on both sides now; they used to cross as `u32`, so the
/// 2^32nd request could never be completed (the 11 September 2026 audit's
/// ZIPP-13).
const MAX_HOST_CALL_ID: f64 = 9_007_199_254_740_991.0;
// The `accel.make` binding spec is guest text: bound its size, its entry
// count and its identifier lengths before any of it is parsed or resolved.
const MAX_ACCEL_SPEC_BYTES: usize = 8 * 1024;
const MAX_ACCEL_SPEC_ENTRIES: usize = 64;
const MAX_ACCEL_SPEC_NAME_BYTES: usize = 64;
/// Compiled-function and trace-slot identifiers the accelerator exchanges
/// are non-negative safe integers; a parse that merely yields some `f64` is
/// not an identifier.
const MAX_ACCEL_ID: f64 = 9_007_199_254_740_991.0;

/// The grammar every guest is compiled under. Stated here rather than
/// inherited from the process (the 11 September 2026 audit's ZIPP-24): a
/// guest is a CommonJS-shaped script — sloppy unless its own prologue says
/// otherwise, top-level `return` legal — and `zippProfile()` reports exactly
/// that.
const GUEST_COMPILE_OPTIONS: CompileOptions = CompileOptions {
    goal: ScriptGoal::Compat,
};

/// Preamble bindings the host may address by slot even though it did not
/// declare them. `window` in particular is a two-way channel: hosts stash keys
/// on it and read them back, so it needs a stable index.
const EXPOSED_PREAMBLE: &[&str] = &["window", "navigator", "host"];

/// Top-level bindings declared by `preamble.js`. Keeping this manifest beside
/// the embedded source lets initialization filter plumbing names without a
/// second `compile_script(PREAMBLE)` probe. Under `safe-sandbox` compiled
/// Programs have stable addresses for the WASM instance lifetime, so avoiding
/// that redundant probe also avoids one permanent compiler allocation per
/// Engine. A unit test below compiles the preamble and keeps this list exact.
const PREAMBLE_BINDINGS: &[&str] = &[
    "__zEvents",
    "__zHostQueue",
    "__zHostCbs",
    "__zHostPending",
    "__zHostId",
    "__zHostQueueMax",
    "__zHostPendingMax",
    "__zHostRequestMaxUnits",
    "window",
    "navigator",
    "localStorage",
    "db",
    "host",
    "accel",
    "__zListenerTypes",
    "__zDispatchEvent",
    "__zPeekHostCalls",
    "__zCommitHostCalls",
    "__zRejectHostCall",
    "__zResolveHostCall",
    "__zCancelHostCall",
];

/// Route Rust panics to `console.error` with a message instead of a bare
/// `unreachable` trap — without this a panic in wasm is undiagnosable.
#[wasm_bindgen]
pub fn zipp_install_panic_hook() {
    console_error_panic_hook::set_once();
}

/// Runs when the module is instantiated, before the host can call anything
/// else. The clock install is not optional: wasm32 has no clock, and `Vm::new`
/// reads one, so a VM constructed before this ran would trap.
#[wasm_bindgen(start)]
pub fn zipp_start() {
    console_error_panic_hook::set_once();
    zipp_vm::install_clock(js_sys::Date::now, mono_now);
    #[cfg(target_arch = "wasm32")]
    zipp_vm::set_native_stack_bytes(stack_left());
}

/// What is left of the module's linked stack below the caller, which every VM
/// made afterwards must stay above. A guest that ran past it wrote over the
/// end of the linear memory and trapped, and since a trap does not restore the
/// stack pointer, every other engine of the instance trapped from then on.
#[cfg(target_arch = "wasm32")]
fn stack_left() -> usize {
    extern "C" {
        /// The lowest address of the stack, defined by the linker.
        static __stack_low: u8;
    }
    let here = 0u8;
    let here = std::hint::black_box(&raw const here) as usize;
    here.saturating_sub(&raw const __stack_low as usize)
}

/// `performance.now()` where the host has one, else the wall clock — coarser
/// and not strictly monotonic, but never absent.
///
/// The method is invoked WITH the Performance object as its receiver. It used
/// to be called with an undefined receiver, which a receiver-strict host
/// (Node, and browsers' `Performance.prototype.now`) rejects with "Illegal
/// invocation"; the error was swallowed and every reading silently came from
/// `Date.now()` instead, on hosts that had a perfectly good monotonic clock
/// (the 6 September 2026 audit's Z07).
fn mono_now() -> f64 {
    js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("performance"))
        .ok()
        .filter(|p| !p.is_undefined() && !p.is_null())
        .and_then(|performance| {
            js_sys::Reflect::get(&performance, &JsValue::from_str("now"))
                .ok()
                .filter(JsValue::is_function)
                .map(JsValue::unchecked_into::<js_sys::Function>)
                .and_then(|now| now.call0(&performance).ok())
        })
        .and_then(|v| v.as_f64())
        .unwrap_or_else(js_sys::Date::now)
}

/// The JS objects the host installs for the synchronous bridges. Shared with
/// the host-call closure, which outlives any single method call.
#[derive(Default)]
struct Bridges {
    db: Option<js_sys::Object>,
    local_storage: Option<js_sys::Object>,
    clipboard: Option<js_sys::Object>,
    /// The accelerator: compiles guest-generated numeric functions with the
    /// host's own engine and runs them over views of the guest's typed
    /// arrays. See `accel` in the preamble and [`Engine::set_accel_bridge`].
    accel: Option<js_sys::Object>,
    /// The application bridge: `call(kind, args)` answers `app.<kind>`
    /// operations the host defines. See [`Engine::set_app_bridge`].
    app: Option<js_sys::Object>,
    /// Per-namespace application bridges registered through
    /// [`Engine::add_app_bridge`]: `app.<ns>.<rest>` (and `app.<ns>`) routes to
    /// `app_namespaces[ns]` first and falls back to `app`.
    app_namespaces: HashMap<String, js_sys::Object>,
    /// Exact synchronous operations this Engine was explicitly granted. A
    /// bridge handle and authority are deliberately separate: merely
    /// installing a host object must not expose all of its methods to a guest.
    allowed_sync_operations: HashSet<String>,
}

/// Compile-time-known preamble helpers, resolved to slots once after init so
/// the hot paths never look a name up.
#[derive(Default)]
struct Helpers {
    listener_types: Option<u32>,
    dispatch_event: Option<u32>,
    peek_host_calls: Option<u32>,
    commit_host_calls: Option<u32>,
    reject_host_call: Option<u32>,
    resolve_host_call: Option<u32>,
    cancel_host_call: Option<u32>,
}

/// The dotted module name of a root-relative `.py` path, or None for any
/// other path: `legacy/fast_memory.py` → `legacy.fast_memory`,
/// `pkg/__init__.py` → `pkg`, `main.py` → `main`.
#[cfg(feature = "python")]
fn is_py_identifier(segment: &str) -> bool {
    let mut chars = segment.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(feature = "python")]
fn module_name_of_path(path: &str) -> Option<String> {
    let stem = path.strip_suffix(".py")?;
    let stem = stem.strip_suffix("/__init__").unwrap_or(stem);
    if stem.is_empty() || stem.starts_with('/') || stem.contains("..") {
        return None;
    }
    let name = stem.replace('/', ".");
    let valid = name.split('.').all(is_py_identifier);
    valid.then_some(name)
}

/// Resolve an `initPythonProject` entry and build its module map from bare
/// module entries plus VFS files. Any valid explicit script path in `vfs`
/// (even beneath a non-identifier directory such as `fixtures/with-hyphen/verify.py`
/// or with a non-identifier filename such as `my-script.py`) executes directly,
/// with its parent directory's sibling `.py` files importable like `sys.path[0]`.
#[cfg(feature = "python")]
fn resolve_python_project_entry(
    entry: &str,
    bare_modules: Vec<(String, String)>,
    vfs: &[(String, Vec<u8>)],
) -> Result<(String, Option<String>, Vec<(String, String)>), String> {
    let entry_norm = entry.trim_start_matches("./");
    let valid_entry_path = !entry_norm.is_empty()
        && !entry_norm.starts_with('/')
        && !entry_norm.split('/').any(|s| s == "..");
    let matched_vfs = if valid_entry_path {
        vfs.iter()
            .position(|(p, _)| p == entry)
            .or_else(|| vfs.iter().position(|(p, _)| p.trim_start_matches("./") == entry_norm))
    } else {
        None
    };

    let mut modules: Vec<(String, String)> = Vec::with_capacity(bare_modules.len() + vfs.len());
    let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();

    // Bare module entries (`{ main: "..." }`) keep their exact names.
    for (name, src) in bare_modules {
        if taken.insert(name.clone()) {
            modules.push((name, src));
        }
    }

    let (entry_mod, entry_file) = if let Some(entry_idx) = matched_vfs {
        let (entry_path, entry_bytes) = &vfs[entry_idx];
        let entry_source = std::str::from_utf8(entry_bytes)
            .map_err(|_| format!("Python project: entry file {entry_path:?} is not UTF-8 text"))?
            .to_owned();
        let entry_file_norm = entry_path.trim_start_matches("./").to_owned();
        let mod_name = match module_name_of_path(&entry_file_norm) {
            Some(name) if !taken.contains(&name) => name,
            _ => {
                let mut candidate = "__main__".to_owned();
                while taken.contains(&candidate) {
                    candidate.push('_');
                }
                candidate
            }
        };
        taken.insert(mod_name.clone());
        modules.push((mod_name.clone(), entry_source));

        // Sibling `.py` modules in the entry script's folder (`sys.path[0]`).
        if let Some((dir, _)) = entry_file_norm.rsplit_once('/') {
            let prefix = format!("{dir}/");
            for (idx, (path, bytes)) in vfs.iter().enumerate() {
                if idx == entry_idx {
                    continue;
                }
                let norm = path.trim_start_matches("./");
                if let Some(rest) = norm.strip_prefix(&prefix) {
                    if let Some(sib_mod) = module_name_of_path(rest) {
                        if !taken.contains(&sib_mod) {
                            if let Ok(src) = std::str::from_utf8(bytes) {
                                taken.insert(sib_mod.clone());
                                modules.push((sib_mod, src.to_owned()));
                            }
                        }
                    }
                }
            }
        }
        (mod_name, Some(entry_file_norm))
    } else {
        (
            module_name_of_path(entry_norm).unwrap_or_else(|| entry.to_owned()),
            None,
        )
    };

    // Root-relative importable `.py` modules across the project.
    for (idx, (path, bytes)) in vfs.iter().enumerate() {
        if matched_vfs == Some(idx) {
            continue;
        }
        let norm = path.trim_start_matches("./");
        if let Some(mod_name) = module_name_of_path(norm) {
            if !taken.contains(&mod_name) {
                if let Ok(src) = std::str::from_utf8(bytes) {
                    taken.insert(mod_name.clone());
                    modules.push((mod_name, src.to_owned()));
                }
            }
        }
    }

    Ok((entry_mod, entry_file, modules))
}

/// A host value rendered as an argument string.
#[cfg(any(feature = "python", feature = "php", feature = "rust"))]
fn host_value_text(value: &HostValue) -> String {
    match value {
        HostValue::String(s) => s.clone(),
        HostValue::Number(n) => {
            if n.fract() == 0.0 && n.abs() < 1e15 {
                format!("{}", *n as i64)
            } else {
                format!("{n}")
            }
        }
        HostValue::Bool(b) => format!("{b}"),
        _ => String::new(),
    }
}

/// Standard base64 (with or without padding) to bytes.
#[cfg(any(feature = "python", feature = "php", feature = "rust"))]
fn base64_decode(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return Err("invalid base64".into()),
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

/// Standard base64 encoder (pure safe Rust, zero JS imports).
#[cfg(any(feature = "php", feature = "rust"))]
fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8) | (bytes[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = bytes.len() - i;
    if rem == 1 {
        let n = (bytes[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

#[cfg(any(feature = "php", feature = "rust"))]
const MAX_PROJECT_VFS_BYTES: usize = 64 * 1024 * 1024;

#[cfg(any(feature = "php", feature = "rust"))]
fn normalize_vfs_key(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

#[cfg(any(feature = "php", feature = "rust"))]
fn parse_vfs_files_map(
    files: &JsValue,
    dest: &mut HashMap<String, Vec<u8>>,
    running_bytes: &mut usize,
) -> Result<(), String> {
    let mut budget = HostValueBudget::new(262_144, MAX_PROJECT_VFS_BYTES.saturating_mul(2));
    let mut seen = None;
    let entries = match from_js_bounded(files, &mut seen, &mut budget)? {
        HostValue::Object(entries) => entries,
        _ => return Err("TypeError: files must be a plain object mapping paths to string or {base64}".into()),
    };
    for (name, contents) in entries {
        let key = normalize_vfs_key(&name);
        if key.is_empty() {
            continue;
        }
        let bytes: Vec<u8> = match contents {
            HostValue::String(s) => s.into_bytes(),
            HostValue::Object(fields) => {
                let mut decoded = None;
                for (k, v) in fields {
                    if k == "base64" {
                        if let HostValue::String(b64) = v {
                            decoded = Some(
                                base64_decode(&b64)
                                    .map_err(|e| format!("TypeError: file {name:?}: {e}"))?,
                            );
                        }
                    }
                }
                decoded.ok_or_else(|| {
                    format!("TypeError: file {name:?} must be a string or {{base64: ...}}")
                })?
            }
            _ => {
                return Err(format!(
                    "TypeError: file {name:?} must be a string or {{base64: ...}}"
                ))
            }
        };
        let prev = dest.get(&key).map(|v| v.len()).unwrap_or(0);
        let next_total = running_bytes
            .saturating_sub(prev)
            .saturating_add(bytes.len());
        if next_total > MAX_PROJECT_VFS_BYTES {
            return Err(format!(
                "RangeError: project VFS exceeds the {MAX_PROJECT_VFS_BYTES}-byte limit"
            ));
        }
        *running_bytes = next_total;
        dest.insert(key, bytes);
    }
    Ok(())
}

#[cfg(any(feature = "php", feature = "rust"))]
fn parse_env_pairs(val: &HostValue) -> Result<Vec<(String, String)>, String> {
    match val {
        HostValue::Undefined | HostValue::Null => Ok(Vec::new()),
        HostValue::Object(entries) => Ok(entries
            .iter()
            .map(|(k, v)| (k.clone(), host_value_text(v)))
            .collect()),
        _ => Err("TypeError: env must be a plain object mapping variable names to strings".into()),
    }
}

#[cfg(any(feature = "php", feature = "rust"))]
fn parse_string_list(val: &HostValue, label: &str) -> Result<Vec<String>, String> {
    match val {
        HostValue::Undefined | HostValue::Null => Ok(Vec::new()),
        HostValue::Array(items) => Ok(items.iter().map(host_value_text).collect()),
        _ => Err(format!("TypeError: {label} must be an array of strings")),
    }
}

#[cfg(feature = "rust")]
#[derive(Clone, Copy)]
struct RustHooks {
    worker_request: Option<u32>,
}

#[cfg(feature = "php")]
#[derive(Clone, Copy)]
struct PhpHooks {
    worker_request: Option<u32>,
    take_response: Option<u32>,
}

/// Global slots of the Python runtime's host hooks (see `runtime.js`).
#[cfg(feature = "python")]
#[derive(Clone, Copy)]
struct PythonHooks {
    has: Option<u32>,
    call: Option<u32>,
    take_ui: Option<u32>,
    take_host: Option<u32>,
    set_input: Option<u32>,
}

/// An input snapshot is a few coordinates and a key map; anything larger is
/// a host bug, not a frame.
#[cfg(feature = "python")]
const MAX_PYTHON_INPUT_BYTES: usize = 64 * 1024;

/// A compiled script plus the live VM running it.
#[wasm_bindgen]
pub struct Engine {
    state: Option<ScriptState>,
    /// Which frontend compiled `state`. JS-only ABI methods (global slots,
    /// callFunction, evalInContext) reject Python states.
    source_language: zipp_vm::frontend::LanguageId,
    /// The Python runtime's host hooks, by global slot; `None` for a
    /// JavaScript state or before initialization.
    #[cfg(feature = "python")]
    python_hooks: Option<PythonHooks>,
    #[cfg(feature = "rust")]
    rust_hooks: Option<RustHooks>,
    #[cfg(feature = "php")]
    php_hooks: Option<PhpHooks>,
    /// Script symbol name → global slot. Preamble names are excluded.
    slots: HashMap<String, u32>,
    helpers: Helpers,
    bridges: Rc<RefCell<Bridges>>,
    /// What a failed initialization printed before its error, kept for
    /// `takeFailedConsole` after the engine is disposed.
    failed_init_console: Vec<(ConsoleStream, String)>,
    /// The name and position offsets the host gave its script
    /// (`setScriptOrigin`), applied when it is compiled.
    script_origin: ScriptOrigin,
    /// `evalInContext` installs stable-address definitions that are not broadly
    /// reclaimed on Engine disposal. Track both calls and exact wrapper-source
    /// bytes so one Engine has a strict contribution bound; hosts recycle the
    /// Worker/WASM instance to reclaim those definitions between tenants.
    eval_calls: u32,
    eval_retained_source_bytes: usize,
    /// A recoverable failure that ended a drain AFTER it had committed
    /// requests off the guest queue: the committed requests were returned to
    /// the host (they had left the queue, so nothing else can deliver them)
    /// and the failure is reported by the next `drainPendingHostCalls`,
    /// once. See that method (ZA-06).
    deferred_drain_error: Option<String>,
    /// Disposal is terminal: a disposed engine cannot acquire new bridges or
    /// be initialized with another tenant's script.
    disposed: bool,
    /// Set before compilation/top-level execution starts. `state` is populated
    /// only after successful initialization, so it cannot itself freeze bridge
    /// handles and grants against a callback during top-level execution.
    host_configuration_frozen: bool,
    /// The instruction allowance this engine runs under: the default, or what
    /// the host last asked for through `setInstructionBudget`. Held here as
    /// well as in the recorder so a request made BEFORE `initScript` governs
    /// top-level execution, and so a renewal restores the size the host chose
    /// rather than the default.
    instruction_budget: u64,
    /// The fingerprint key the host asked for, kept here so a request made
    /// BEFORE `initScript` — the natural place, next to the other host
    /// configuration — is applied when the state exists rather than silently
    /// dropped (the 11 September 2026 audit's ZIPP-07).
    fingerprint_seed: Option<u64>,
    /// Classification of the most recent error thrown by this engine. Kept
    /// on the instance so another Engine on the same WASM thread cannot
    /// overwrite it.
    last_error_kind: std::cell::Cell<&'static str>,
}

#[wasm_bindgen]
impl Engine {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Engine {
        INSTANCE_USAGE.with(|c| {
            let mut u = c.get();
            u.engines_created += 1;
            c.set(u);
        });
        Engine {
            state: None,
            source_language: zipp_vm::frontend::LanguageId::JavaScript,
            #[cfg(feature = "python")]
            python_hooks: None,
            #[cfg(feature = "rust")]
            rust_hooks: None,
            #[cfg(feature = "php")]
            php_hooks: None,
            failed_init_console: Vec::new(),
            slots: HashMap::new(),
            helpers: Helpers::default(),
            bridges: Rc::new(RefCell::new(Bridges::default())),
            script_origin: ScriptOrigin::default(),
            eval_calls: 0,
            eval_retained_source_bytes: 0,
            disposed: false,
            deferred_drain_error: None,
            host_configuration_frozen: false,
            instruction_budget: MAX_LIFETIME_STEPS,
            fingerprint_seed: None,
            last_error_kind: std::cell::Cell::new("usage"),
        }
    }

    /// Lines a host still has to subtract from the positions this engine
    /// reports: 0. An error's `stack` and a syntax error from `initScript`
    /// count lines and columns from the host's own source (shifted by
    /// `setScriptOrigin`'s offsets, if it set any), and name a frame of the
    /// engine's preamble `zipp:preamble`. Up to 0.0.28 positions were those
    /// of the preamble and the source together, and this was the preamble's
    /// line count, one short of the true shift; it is 0 now so that a host
    /// that subtracts it stays right.
    #[wasm_bindgen(getter, js_name = preambleLines)]
    pub fn preamble_lines(&self) -> u32 {
        0
    }

    /// Name the script `initScript` compiles, and offset the positions its
    /// errors report, as Node's `vm.Script` options `filename`, `lineOffset`
    /// and `columnOffset` do. Frames then read `at f (name:line:col)`, and a
    /// syntax error `SyntaxError: ...\n    at name:line:col`; without a name
    /// they say `<anonymous>`. `lineOffset` is added to every line and
    /// `columnOffset` to the columns of the first line, so a host that put
    /// lines of its own ahead of the code it was given passes minus their
    /// count; a position the offsets move before line 1 or column 1 is
    /// reported without one. Call it before `initScript`.
    #[wasm_bindgen(js_name = setScriptOrigin)]
    pub fn set_script_origin(
        &mut self,
        name: Option<String>,
        line_offset: Option<f64>,
        column_offset: Option<f64>,
    ) -> Result<(), JsValue> {
        self.ensure_host_configuration_open()?;
        if name.as_ref().is_some_and(|name| name.len() > MAX_SCRIPT_NAME_BYTES) {
            return Err(self.usage_error(&format!(
                "RangeError: a script name may be at most {MAX_SCRIPT_NAME_BYTES} bytes"
            )));
        }
        let offset = |value: Option<f64>, what: &str| match value {
            None => Ok(0),
            Some(v) if v.fract() == 0.0 && v.abs() <= i32::MAX as f64 => Ok(v as i32),
            Some(_) => Err(self.usage_error(&format!("RangeError: {what} must be an integer"))),
        };
        let line_offset = offset(line_offset, "lineOffset")?;
        let column_offset = offset(column_offset, "columnOffset")?;
        self.script_origin = ScriptOrigin { name, line_offset, column_offset };
        Ok(())
    }

    /// Install the object backing `db.*`. Its methods are called synchronously
    /// from inside VM execution, so they must not await. Installing a bridge
    /// does not grant any operation; call `setSyncHostCapabilities` separately.
    #[wasm_bindgen(js_name = setDbBridge)]
    pub fn set_db_bridge(&mut self, bridge: JsValue) -> Result<(), JsValue> {
        self.install_bridge(bridge, "db", |b| &mut b.db)
    }

    /// Install the object backing `localStorage.*`. This never provides the
    /// clipboard bridge, even when the object happens to have clipboard-like
    /// methods.
    #[wasm_bindgen(js_name = setLocalStorageBridge)]
    pub fn set_local_storage_bridge(&mut self, bridge: JsValue) -> Result<(), JsValue> {
        self.install_bridge(bridge, "localStorage", |b| &mut b.local_storage)
    }

    /// Install the object backing `navigator.clipboard.*`. Clipboard authority
    /// is intentionally separate from local storage authority.
    #[wasm_bindgen(js_name = setClipboardBridge)]
    pub fn set_clipboard_bridge(&mut self, bridge: JsValue) -> Result<(), JsValue> {
        self.install_bridge(bridge, "clipboard", |b| &mut b.clipboard)
    }

    /// Install the object backing `host.callSync(kind, ...args)`: operations
    /// the application defines, answered synchronously while the guest waits
    /// (a Worker host may block on shared memory to serve them from the page).
    /// Its `call(kind, args)` receives the kind without the `app.` prefix and
    /// the arguments as an array of strings; whatever it returns reaches the
    /// guest as JSON, like every other bridge reply, and a throw reaches it as
    /// an opaque failure (return errors as data to pass them on).
    ///
    /// Installing the bridge grants nothing: each operation is granted by
    /// name, `app.<kind>`, through `setSyncHostCapabilities`. Kinds are
    /// lowercase dotted names (`app.fs.read`); the host adapter decides their
    /// arguments, within the same argument-count and byte ceilings as every
    /// synchronous call. Treat kinds and arguments as guest-controlled: never
    /// turn a kind into a property name, a URL or a command.
    #[wasm_bindgen(js_name = setAppBridge)]
    pub fn set_app_bridge(&mut self, bridge: JsValue) -> Result<(), JsValue> {
        self.install_bridge(bridge, "app", |b| &mut b.app)
    }

    /// Register a namespaced application bridge for `app.<namespace>.*` calls
    /// (and `app.<namespace>`), so independent plugins (for example `"sql"`,
    /// `"fs"`, `"kv"`) can coexist without replacing one another.
    ///
    /// `namespace` must be a single lowercase identifier segment matching the
    /// first segment of `app.<namespace>.*` (`[a-z][a-z0-9_-]*`). Like
    /// [`Self::set_app_bridge`], `bridge.call(kind, args)` receives the kind
    /// without the `app.` prefix (e.g. `"sql.query"`) and an array of string
    /// arguments, so the same plugin adapter works with both `setAppBridge` and
    /// `addAppBridge`. Registering a bridge grants no capabilities on its own;
    /// allow each operation explicitly through `setSyncHostCapabilities`.
    /// While `bridge.call` runs, the plugin may inspect and deduct from the
    /// VM's unified instruction budget via `hostStepsRemaining()` and
    /// `hostChargeSteps(n)`.
    #[wasm_bindgen(js_name = addAppBridge)]
    pub fn add_app_bridge(&mut self, namespace: &str, bridge: JsValue) -> Result<(), JsValue> {
        self.ensure_host_configuration_open()?;
        if !is_app_namespace(namespace) {
            return Err(self.usage_error(&format!(
                "TypeError: invalid app bridge namespace '{namespace}'"
            )));
        }
        let obj = require_bridge(bridge, "app")?;
        self.bridges
            .borrow_mut()
            .app_namespaces
            .insert(namespace.to_owned(), obj);
        Ok(())
    }

    /// Install the object backing `accel.*`: a host that compiles guest-
    /// generated functions with its own engine. Its methods receive what
    /// the guest passed, except that `make` sees every `g:NAME` entry of the
    /// spec resolved to `r:address:length:kind` -- the region of engine
    /// memory holding that global's typed array, pinned for the VM's
    /// lifetime -- and `state` receives the region of the named array as
    /// three numbers. During `run` the host may call [`accelGuestCall`] to
    /// run a guest function by name with numbers.
    #[wasm_bindgen(js_name = setAccelBridge)]
    pub fn set_accel_bridge(&mut self, bridge: JsValue) -> Result<(), JsValue> {
        self.install_bridge(bridge, "accel", |b| &mut b.accel)
    }

    /// Replace the exact allowlist for synchronous guest-to-host operations.
    /// The list is fixed before initialization so guest execution cannot race
    /// or influence a later authority upgrade. Unknown operation names reject
    /// the complete update rather than being silently ignored.
    #[wasm_bindgen(js_name = setSyncHostCapabilities)]
    pub fn set_sync_host_capabilities(&mut self, operations: JsValue) -> Result<(), JsValue> {
        self.ensure_host_configuration_open()?;
        if !checked_is_array(&operations, "synchronous host capabilities")
            .map_err(|error| self.to_js_error(error))?
        {
            return Err(
                self.usage_error("TypeError: synchronous host capabilities must be an array")
            );
        }
        let len = checked_array_length(&operations, "synchronous host capabilities")
            .map_err(|error| self.to_js_error(error))?;
        if len > MAX_SYNC_CAPABILITY_ENTRIES {
            return Err(
                self.usage_error("RangeError: too many synchronous host capability entries")
            );
        }
        let mut allowed = HashSet::with_capacity(len as usize);
        for index in 0..len {
            let operation = checked_array_get(&operations, index, "synchronous host capabilities")
                .map_err(|error| self.to_js_error(error))?;
            let Some(operation) = operation.as_string() else {
                return Err(self
                    .usage_error("TypeError: synchronous host capability names must be strings"));
            };
            if !is_allowed_sync_host_call(&operation) {
                return Err(self.usage_error(&format!(
                    "TypeError: unknown synchronous host capability '{operation}'"
                )));
            }
            allowed.insert(operation);
        }
        self.bridges.borrow_mut().allowed_sync_operations = allowed;
        Ok(())
    }

    /// Compile `source` behind the preamble, run its top level, and return the
    /// symbol map as `{ name: { index, scope } }`.
    ///
    /// Bridges should be installed first — a script's top level (and its
    /// `_init`) commonly reads `localStorage` or queries `db`.
    #[wasm_bindgen(js_name = initScript)]
    pub fn init_script(&mut self, source: &str) -> Result<JsValue, JsValue> {
        self.init_source(source, "javascript")
    }

    /// [`Self::init_script`] with an explicit source language: `"javascript"`
    /// (identical to `initScript`), `"typescript"` (a script whose types are
    /// dropped as it is read; requires the `typescript` Cargo feature, the
    /// `javascript-typescript` module) or `"python"` (the experimental subset
    /// frontend; requires the `python` Cargo feature). A Python state has no
    /// preamble, exposes no global slots, and rejects the JS-only
    /// global/call/eval methods.
    #[wasm_bindgen(js_name = initSource)]
    pub fn init_source(&mut self, source: &str, language: &str) -> Result<JsValue, JsValue> {
        let language: zipp_vm::frontend::LanguageId = language
            .parse()
            .map_err(|error: String| self.usage_error(&error))?;
        let origin = self.script_origin.clone();
        self.initialize(language, source.len(), || match language {
            zipp_vm::frontend::LanguageId::JavaScript => compile_script_with_preamble_and_origin(
                PREAMBLE,
                source,
                &GUEST_COMPILE_OPTIONS,
                &origin,
            ),
            zipp_vm::frontend::LanguageId::Python => zipp_vm::frontend::compile_source(
                source,
                zipp_vm::frontend::Frontend::Python {
                    mode: zipp_vm::frontend::PythonMode::Module,
                },
            )
            .map(|compiled| compiled.into_state()),
            // A TypeScript script runs as its JavaScript would, preamble and all.
            #[cfg(feature = "typescript")]
            zipp_vm::frontend::LanguageId::TypeScript => {
                zipp_vm::embed::compile_typescript_with_preamble_and_origin(
                    PREAMBLE,
                    source,
                    &GUEST_COMPILE_OPTIONS,
                    &origin,
                )
            }
            #[cfg(not(feature = "typescript"))]
            zipp_vm::frontend::LanguageId::TypeScript => Err(
                "TypeScript is not in this module: load the javascript-typescript module \
                 (zipp-<version>-javascript-typescript.wasm)"
                    .into(),
            ),
            zipp_vm::frontend::LanguageId::Php => zipp_vm::frontend::compile_source(
                source,
                zipp_vm::frontend::Frontend::Php {
                    mode: zipp_vm::frontend::PhpMode::Script,
                },
            )
            .map(|compiled| compiled.into_state()),
            zipp_vm::frontend::LanguageId::Rust => zipp_vm::frontend::compile_source(
                source,
                zipp_vm::frontend::Frontend::Rust {
                    mode: zipp_vm::frontend::RustMode::Script,
                },
            )
            .map(|compiled| compiled.into_state()),
        })
    }

    /// Initialize a multi-file Python project. `files` is a plain object
    /// mapping module names (the `.py` file stems) to their source; `entry`
    /// names the module whose top level runs. Modules import one another by
    /// name, and the built-in `ui` module; nothing else can be imported. The
    /// same limits and lifecycle as `initSource(..., "python")` apply, with the
    /// initial-source ceiling charged against the total of every file.
    #[cfg(feature = "python")]
    #[wasm_bindgen(js_name = initPythonProject)]
    pub fn init_python_project(
        &mut self,
        files: JsValue,
        entry: &str,
        argv: JsValue,
    ) -> Result<JsValue, JsValue> {
        // `files` maps either module names to source (the original form:
        // `{main: "..."}`) or root-relative paths to contents: a `.py` path
        // is a module (`legacy/fast_memory.py` → `legacy.fast_memory`,
        // `pkg/__init__.py` → `pkg`) and every path is also a file of the
        // program's virtual filesystem; a text file is a string, a binary
        // one `{base64: "..."}`. `entry` is a module name or a `.py` path.
        let files = match from_js(&files).map_err(|error| self.to_js_error(error))? {
            HostValue::Object(entries) => entries,
            _ => {
                self.note_error_kind("usage");
                return Err(JsValue::from_str(
                    "TypeError: files must be a plain object of path (or module name) to contents",
                ));
            }
        };
        let argv = match from_js(&argv).map_err(|error| self.to_js_error(error))? {
            HostValue::Undefined | HostValue::Null => Vec::new(),
            HostValue::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        HostValue::String(s) => out.push(s),
                        other => out.push(host_value_text(&other)),
                    }
                }
                out
            }
            _ => {
                self.note_error_kind("usage");
                return Err(JsValue::from_str(
                    "TypeError: argv must be an array of strings",
                ));
            }
        };
        let mut bare_modules: Vec<(String, String)> = Vec::new();
        let mut vfs: Vec<(String, Vec<u8>)> = Vec::with_capacity(files.len());
        let mut total = 0usize;
        for (name, contents) in files {
            let bytes: Vec<u8> = match contents {
                HostValue::String(source) => {
                    total = total.saturating_add(source.len());
                    if is_py_identifier(&name) {
                        // The original form: a bare module name (`{ main: "..." }`).
                        bare_modules.push((name, source));
                        continue;
                    }
                    source.into_bytes()
                }
                HostValue::Object(fields) => {
                    let mut decoded = None;
                    for (key, value) in fields {
                        if key == "base64" {
                            if let HostValue::String(text) = value {
                                decoded = Some(base64_decode(&text).map_err(|e| {
                                    self.note_error_kind("usage");
                                    JsValue::from_str(&format!("TypeError: file {name:?}: {e}"))
                                })?);
                            }
                        }
                    }
                    match decoded {
                        Some(bytes) => {
                            total = total.saturating_add(bytes.len());
                            bytes
                        }
                        None => {
                            self.note_error_kind("usage");
                            return Err(JsValue::from_str(&format!(
                                "TypeError: file {name:?} must be a string or {{base64: ...}}"
                            )));
                        }
                    }
                }
                _ => {
                    self.note_error_kind("usage");
                    return Err(JsValue::from_str(&format!(
                        "TypeError: file {name:?} must be a string or {{base64: ...}}"
                    )));
                }
            };
            vfs.push((name, bytes));
        }
        let (entry_mod, entry_file, modules) = resolve_python_project_entry(entry, bare_modules, &vfs)
            .map_err(|e| {
                self.note_error_kind("usage");
                JsValue::from_str(&e)
            })?;
        self.initialize(zipp_vm::frontend::LanguageId::Python, total, move || {
            // Hosted: the embedder drains `takeHostRequests` and answers
            // through `pythonCall("__zipp_py_deliver", ...)`.
            let compiled = match entry_file.as_deref() {
                Some(file) => {
                    let refs: Vec<(String, &str)> = modules
                        .iter()
                        .map(|(n, s)| (n.clone(), s.as_str()))
                        .collect();
                    zipp_vm::frontend::compile_python_script(
                        &entry_mod, file, &refs, &vfs, &argv, true,
                    )
                }
                None => {
                    zipp_vm::frontend::compile_python_program(&entry_mod, &modules, &vfs, &argv, true)
                }
            };
            compiled.map(|compiled| compiled.into_state())
        })
    }

    /// Initialize a multi-file Rust project (e.g. an Axum + SQLx backend) on a
    /// sandboxed virtual filesystem. `files` maps project-relative paths to
    /// UTF-8 strings or `{ base64: "..." }` binary payloads; `entry` is the
    /// entry `.rs` path (e.g. `"src/main.rs"`). `options` is an optional plain
    /// object: `{ mode?: "run" | "test" | "worker_boot", baseDir?: string,
    /// argv?: string[], env?: Record<string, string>, writableVfs?: boolean }`.
    #[cfg(feature = "rust")]
    #[wasm_bindgen(js_name = initRustProject)]
    pub fn init_rust_project(
        &mut self,
        files: JsValue,
        entry: &str,
        options: JsValue,
    ) -> Result<JsValue, JsValue> {
        let mut vfs: HashMap<String, Vec<u8>> = HashMap::new();
        let mut vfs_bytes: usize = 0;
        parse_vfs_files_map(&files, &mut vfs, &mut vfs_bytes)
            .map_err(|e| self.to_js_error(e))?;
        let entry_key = normalize_vfs_key(entry);
        let entry_source = vfs
            .get(&entry_key)
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .ok_or_else(|| {
                self.usage_error(&format!(
                    "Error: Rust entry file '{entry_key}' not found in project files"
                ))
            })?;

        let mut mode = String::from("run");
        let mut base_dir = String::new();
        let mut argv: Vec<String> = Vec::new();
        let mut env: Vec<(String, String)> = Vec::new();
        let mut writable_vfs = false;

        if !options.is_undefined() && !options.is_null() {
            let parsed = from_js(&options).map_err(|e| self.to_js_error(e))?;
            let HostValue::Object(entries) = parsed else {
                return Err(self.usage_error("TypeError: options must be a plain object"));
            };
            for (k, v) in entries {
                match k.as_str() {
                    "mode" => {
                        let s = host_value_text(&v);
                        if !s.is_empty() {
                            mode = s;
                        }
                    }
                    "baseDir" => base_dir = host_value_text(&v),
                    "argv" => argv = parse_string_list(&v, "argv").map_err(|e| self.usage_error(&e))?,
                    "env" => env = parse_env_pairs(&v).map_err(|e| self.usage_error(&e))?,
                    "writableVfs" => {
                        writable_vfs = matches!(v, HostValue::Bool(true));
                    }
                    _ => {}
                }
            }
        }
        if base_dir.is_empty() {
            base_dir = match entry_key.rsplit_once('/') {
                Some((parent, _)) if !parent.is_empty() => parent.to_owned(),
                _ => ".".to_owned(),
            };
        }
        let source_len = entry_source.len();
        let config = zipp_vm::frontend::RustProgramConfig {
            file: entry_key,
            base_dir,
            argv,
            env,
            vfs: Some(vfs),
            allow_vfs_write: writable_vfs,
            allow_native_fs: false,
            allow_net: false,
            stream_stdout: false,
            mode,
        };
        self.initialize(zipp_vm::frontend::LanguageId::Rust, source_len, move || {
            zipp_vm::frontend::compile_rust_program(&entry_source, config)
                .map(|compiled| compiled.into_state())
        })
    }

    /// Dispatch a single HTTP request JSON (`{ method, uri, headers, body }`) to
    /// a Rust Axum backend booted with `{ mode: "worker_boot" }`. Returns the
    /// response JSON (`{ status, headers, body }`).
    #[cfg(feature = "rust")]
    #[wasm_bindgen(js_name = rustDispatchRequest)]
    pub fn rust_dispatch_request(&mut self, req_json: &str) -> Result<String, JsValue> {
        self.ensure_live()?;
        if self.source_language != zipp_vm::frontend::LanguageId::Rust {
            return Err(self.usage_error("zipp: engine was not initialized as Rust"));
        }
        let Some(slot) = self.rust_hooks.and_then(|h| h.worker_request) else {
            return Err(self.usage_error("zipp: Rust worker dispatch hook is unavailable"));
        };
        let Some(st) = self.state.as_mut() else {
            return Err(self.usage_error("zipp: not initialized"));
        };
        let mut budget = HostValueBudget::new(65_536, 32 * 1024 * 1024);
        let (result, kind) = classify_host_call_result(st.call_slot_bounded(
            slot,
            &[HostValue::String(req_json.to_owned())],
            &mut budget,
        ));
        let value = self.finish_classified_execution(result, kind)?;
        match value {
            HostValue::String(s) => Ok(s),
            _ => Err(self.usage_error("zipp: Rust worker returned non-string response")),
        }
    }

    /// Drain buffered stdout produced by a Rust program (`println!`, `print!`).
    #[cfg(feature = "rust")]
    #[wasm_bindgen(js_name = takeRustOutput)]
    pub fn take_rust_output(&mut self) -> Result<String, JsValue> {
        self.ensure_live()?;
        let bytes = self
            .state
            .as_mut()
            .map(ScriptState::take_rust_output)
            .unwrap_or_default();
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Drain buffered stderr produced by a Rust program (`eprintln!`, panics).
    #[cfg(feature = "rust")]
    #[wasm_bindgen(js_name = takeRustStderr)]
    pub fn take_rust_stderr(&mut self) -> Result<String, JsValue> {
        self.ensure_live()?;
        let bytes = self
            .state
            .as_mut()
            .map(ScriptState::take_rust_stderr)
            .unwrap_or_default();
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Export the mutable Rust VFS overlay (writes, deleted, dirs) as JSON so
    /// hosts can persist runtime-generated files (such as `.pit.secret`) across reloads.
    #[cfg(feature = "rust")]
    #[wasm_bindgen(js_name = exportRustOverlayJson)]
    pub fn export_rust_overlay_json(&mut self) -> Result<String, JsValue> {
        self.ensure_live()?;
        let (writes, deleted, dirs) = self
            .state
            .as_mut()
            .map(ScriptState::snapshot_rust_vfs_overlay)
            .unwrap_or_default();
        let mut out = String::from("{\"writes\":{");
        for (i, (k, bytes)) in writes.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_json_string(k, &mut out);
            out.push(':');
            write_json_string(&base64_encode(bytes), &mut out);
        }
        out.push_str("},\"deleted\":[");
        for (i, k) in deleted.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_json_string(k, &mut out);
        }
        out.push_str("],\"dirs\":[");
        for (i, k) in dirs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_json_string(k, &mut out);
        }
        out.push_str("]}");
        Ok(out)
    }

    /// Initialize a multi-file PHP project (script or Worker Mode via
    /// `zipp_handle_requests(...)`) on a sandboxed VFS. For standard
    /// shared-nothing multi-request PHP apps, prefer [`PhpApp`].
    #[cfg(feature = "php")]
    #[wasm_bindgen(js_name = initPhpProject)]
    pub fn init_php_project(
        &mut self,
        files: JsValue,
        entry: &str,
        options: JsValue,
    ) -> Result<JsValue, JsValue> {
        let mut vfs: HashMap<String, Vec<u8>> = HashMap::new();
        let mut vfs_bytes: usize = 0;
        parse_vfs_files_map(&files, &mut vfs, &mut vfs_bytes)
            .map_err(|e| self.to_js_error(e))?;
        let entry_key = normalize_vfs_key(entry);
        let entry_source = vfs
            .get(&entry_key)
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .ok_or_else(|| {
                self.usage_error(&format!(
                    "Error: PHP entry file '{entry_key}' not found in project files"
                ))
            })?;

        let mut base_dir = String::new();
        let mut argv: Vec<String> = Vec::new();
        let mut env: Vec<(String, String)> = Vec::new();
        let mut sapi_request_json: Option<String> = None;

        if !options.is_undefined() && !options.is_null() {
            let parsed = from_js(&options).map_err(|e| self.to_js_error(e))?;
            let HostValue::Object(entries) = parsed else {
                return Err(self.usage_error("TypeError: options must be a plain object"));
            };
            for (k, v) in entries {
                match k.as_str() {
                    "baseDir" => base_dir = host_value_text(&v),
                    "argv" => argv = parse_string_list(&v, "argv").map_err(|e| self.usage_error(&e))?,
                    "env" => env = parse_env_pairs(&v).map_err(|e| self.usage_error(&e))?,
                    "sapiRequestJson" => {
                        let s = host_value_text(&v);
                        if !s.is_empty() {
                            sapi_request_json = Some(s);
                        }
                    }
                    _ => {}
                }
            }
        }
        if base_dir.is_empty() {
            base_dir = match entry_key.rsplit_once('/') {
                Some((parent, _)) if !parent.is_empty() => format!("/{parent}"),
                _ => "/".to_owned(),
            };
        }
        let source_len = entry_source.len();
        let overlay = std::sync::Arc::new(std::sync::Mutex::new(
            zipp_vm::frontend::PhpVfsOverlay::default(),
        ));
        let config = zipp_vm::frontend::PhpProgramConfig {
            file: format!("/{entry_key}"),
            base_dir,
            argv,
            env,
            sapi_request_json,
            vfs: Some(vfs),
            vfs_arc: None,
            vfs_overlay: Some(overlay),
            allow_native_fs: false,
            stream_stdout: false,
        };
        self.initialize(zipp_vm::frontend::LanguageId::Php, source_len, move || {
            zipp_vm::frontend::compile_php_program(&entry_source, config)
                .map(|compiled| compiled.into_state())
        })
    }

    /// Dispatch a single HTTP SAPI request JSON to a warm PHP Worker Mode script
    /// (`zipp_handle_requests(...)`). Returns `{ metaJson, bodyBase64 }`.
    #[cfg(feature = "php")]
    #[wasm_bindgen(js_name = phpDispatchRequest)]
    pub fn php_dispatch_request(&mut self, req_json: &str) -> Result<JsValue, JsValue> {
        self.ensure_live()?;
        if self.source_language != zipp_vm::frontend::LanguageId::Php {
            return Err(self.usage_error("zipp: engine was not initialized as PHP"));
        }
        let Some(slot) = self.php_hooks.and_then(|h| h.worker_request) else {
            return Err(self.usage_error("zipp: PHP worker dispatch hook is unavailable"));
        };
        let Some(st) = self.state.as_mut() else {
            return Err(self.usage_error("zipp: not initialized"));
        };
        let mut budget = HostValueBudget::new(65_536, 32 * 1024 * 1024);
        let (result, kind) = classify_host_call_result(st.call_slot_bounded(
            slot,
            &[HostValue::String(req_json.to_owned())],
            &mut budget,
        ));
        let value = self.finish_classified_execution(result, kind)?;
        let meta_json = match value {
            HostValue::String(s) => s,
            _ => "{\"status\":200,\"headers\":[],\"body\":\"\"}".to_owned(),
        };
        let raw_bytes = self
            .state
            .as_mut()
            .map(ScriptState::take_php_output)
            .unwrap_or_default();
        let body_b64 = base64_encode(&raw_bytes);
        let mut out_budget = HostValueBudget::new(64, body_b64.len() + meta_json.len() + 1024);
        to_js_bounded(
            &HostValue::Object(vec![
                ("metaJson".into(), HostValue::String(meta_json)),
                ("bodyBase64".into(), HostValue::String(body_b64)),
            ]),
            &mut out_budget,
        )
        .map_err(|e| self.to_js_error(e))
    }

    /// Read the SAPI response metadata JSON (`{ status, headers, body }`) from a
    /// PHP engine after initialization.
    #[cfg(feature = "php")]
    #[wasm_bindgen(js_name = phpTakeResponse)]
    pub fn php_take_response(&mut self) -> Result<String, JsValue> {
        self.ensure_live()?;
        let Some(slot) = self.php_hooks.and_then(|h| h.take_response) else {
            return Ok("{\"status\":200,\"headers\":[],\"body\":\"\"}".to_owned());
        };
        let Some(st) = self.state.as_mut() else {
            return Err(self.usage_error("zipp: not initialized"));
        };
        let mut budget = HostValueBudget::new(65_536, 32 * 1024 * 1024);
        let (result, kind) = classify_host_call_result(st.call_slot_bounded(slot, &[], &mut budget));
        match self.finish_classified_execution(result, kind)? {
            HostValue::String(s) => Ok(s),
            _ => Ok("{\"status\":200,\"headers\":[],\"body\":\"\"}".to_owned()),
        }
    }

    /// Drain raw PHP byte output (`echo`, `print`, inline HTML) as UTF-8 text.
    #[cfg(feature = "php")]
    #[wasm_bindgen(js_name = takePhpOutput)]
    pub fn take_php_output(&mut self) -> Result<String, JsValue> {
        self.ensure_live()?;
        let bytes = self
            .state
            .as_mut()
            .map(ScriptState::take_php_output)
            .unwrap_or_default();
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Drain raw PHP byte output (`echo`, `print`, binary responses) as base64.
    #[cfg(feature = "php")]
    #[wasm_bindgen(js_name = takePhpOutputBase64)]
    pub fn take_php_output_base64(&mut self) -> Result<String, JsValue> {
        self.ensure_live()?;
        let bytes = self
            .state
            .as_mut()
            .map(ScriptState::take_php_output)
            .unwrap_or_default();
        Ok(base64_encode(&bytes))
    }

    /// The shared initialization path: one program, whichever frontend
    /// compiled it. `source_len` is what the initial-source ceiling is charged
    /// against; `compile` runs only after the checks that precede compilation.
    fn initialize(
        &mut self,
        language: zipp_vm::frontend::LanguageId,
        source_len: usize,
        compile: impl FnOnce() -> Result<ScriptState, String>,
    ) -> Result<JsValue, JsValue> {
        self.ensure_live()?;
        if self.state.is_some() {
            self.terminate();
            return Err(self.usage_error("zipp: repeated initialization disposed this engine"));
        }
        // Freeze authority before compilation and before any guest top-level
        // code can invoke a synchronous host bridge.
        self.host_configuration_frozen = true;
        self.source_language = language;
        // Reject before allocating the combined preamble+guest buffer or
        // entering the parser. Source size is a compile-time resource, so the
        // VM's execution/heap recorder cannot protect this path for us.
        if source_len > MAX_INITIAL_SOURCE_BYTES {
            self.note_error_kind("usage");
            self.terminate();
            return Err(JsValue::from_str(&format!(
                "RangeError: initial script source exceeds the {MAX_INITIAL_SOURCE_BYTES}-byte limit"
            )));
        }
        // A failed first initialization must not leave partial symbol/helper
        // state that a later tenant can observe.
        self.slots.clear();
        self.helpers = Helpers::default();

        let result: Result<JsValue, JsValue> = (|| {
            // One program, two sources: the preamble's bindings are globals
            // the guest reaches by name, and the guest's OWN directive
            // prologue stays in force even though preamble statements now
            // precede it (the 11 September 2026 audit's ZIPP-01).
            let mut st = compile().map_err(|e| {
                self.note_error_kind("source");
                JsValue::from_str(&e)
            })?;
            if let Some(seed) = self.fingerprint_seed {
                st.set_fingerprint_seed(seed);
            }

            // Attach all execution limits before the first guest instruction.
            // The Cargo dependency disables native JIT features; the explicit
            // runtime switch also keeps this true in native workspace builds
            // where Cargo feature unification may enable zipp-vm's JIT.
            // Top-level execution runs under the allowance the host chose
            // before initialization, or the default; see setInstructionBudget.
            st.set_limits(self.instruction_budget, None);
            st.set_dynamic_code_limits(
                MAX_DYNAMIC_CODE_SOURCE_BYTES,
                MAX_DYNAMIC_CODE_RETAINED_SOURCE_BYTES,
                MAX_DYNAMIC_CODE_CALLS,
                MAX_DYNAMIC_CODE_FUNCTIONS,
                MAX_DYNAMIC_CODE_CLASSES,
            );
            st.set_heap_limit(MAX_APPROX_HEAP_BYTES);
            st.set_output_limit(MAX_LIFETIME_OUTPUT_BYTES);
            st.disable_vm_jit();

            let bridges = Rc::clone(&self.bridges);
            st.set_host_call_ctx(Box::new(move |ctx, kind, args| {
                host_dispatch_ctx(&bridges, ctx, kind, args)
            }));

            let init = st.run_init();
            // A failed init never becomes `self.state`, so `terminate` cannot
            // add what its top level compiled (`eval`, `new Function`) to the
            // instance totals; it is added here, before the state is dropped.
            if let Some(error) = st.resource_limit_error() {
                self.note_error_kind("resource");
                self.failed_init_console = st.console_snapshot();
                account_disposed(&st);
                return Err(JsValue::from_str(error));
            }
            if let Err(e) = init {
                self.note_error_kind("source");
                self.failed_init_console = st.console_snapshot();
                account_disposed(&st);
                return Err(JsValue::from_str(&e));
            }

            let mut syms = st.symbols();
            let find = |n: &str| {
                syms.iter()
                    .find(|s| s.name == n)
                    .map(|s| s.index)
            };
            let helpers = Helpers {
                listener_types: find("__zListenerTypes"),
                dispatch_event: find("__zDispatchEvent"),
                peek_host_calls: find("__zPeekHostCalls"),
                commit_host_calls: find("__zCommitHostCalls"),
                reject_host_call: find("__zRejectHostCall"),
                resolve_host_call: find("__zResolveHostCall"),
                cancel_host_call: find("__zCancelHostCall"),
            };
            #[cfg(feature = "python")]
            {
                self.python_hooks = if language == zipp_vm::frontend::LanguageId::Python {
                    Some(PythonHooks {
                        has: find("__zipp_py_has"),
                        call: find("__zipp_py_call"),
                        take_ui: find("__zipp_py_take_ui"),
                        take_host: find("__zipp_py_take_host"),
                        set_input: find("__zipp_py_set_input"),
                    })
                } else {
                    None
                };
            }
            #[cfg(feature = "rust")]
            {
                self.rust_hooks = if language == zipp_vm::frontend::LanguageId::Rust {
                    Some(RustHooks {
                        worker_request: find("__zipp_rs_worker_request"),
                    })
                } else {
                    None
                };
            }
            #[cfg(feature = "php")]
            {
                self.php_hooks = if language == zipp_vm::frontend::LanguageId::Php {
                    Some(PhpHooks {
                        worker_request: find("__zipp_php_worker_request"),
                        take_response: find("__zipp_php_take_response"),
                    })
                } else {
                    None
                };
            }
            // Resolve internal helpers before filtering the names returned
            // to the host. Only bridge objects need a public preamble slot.
            if matches!(
                language,
                zipp_vm::frontend::LanguageId::Python
                    | zipp_vm::frontend::LanguageId::Php
                    | zipp_vm::frontend::LanguageId::Rust
            ) {
                syms.clear();
            } else {
                syms.retain(|s| {
                    !PREAMBLE_BINDINGS.contains(&s.name.as_str())
                        || EXPOSED_PREAMBLE.contains(&s.name.as_str())
                });
            }
            let out = match symbol_slots_to_js(&syms) {
                Ok(out) => out,
                Err(error) => {
                    account_disposed(&st);
                    return Err(self.to_js_error(error));
                }
            };
            self.slots.reserve(syms.len());
            for s in syms {
                self.slots.insert(s.name, s.index);
            }
            self.helpers = helpers;
            self.state = Some(st);
            Ok(out)
        })();
        if result.is_err() {
            self.terminate();
        }
        result
    }

    /// Read the global in `index`. Values that cannot cross as data (functions,
    /// classes, `Map`, `Date`, …) read as `null`.
    #[wasm_bindgen(js_name = getGlobalByIndex)]
    pub fn get_global_by_index(&mut self, index: u32) -> Result<JsValue, JsValue> {
        if self.source_language == zipp_vm::frontend::LanguageId::Python {
            return Err(self.usage_error(
                "get_global_by_index is unavailable for the experimental Python frontend",
            ));
        }
        self.ensure_live()?;
        let Some(st) = self.state.as_mut() else {
            return Ok(JsValue::UNDEFINED);
        };
        let value = st.try_get_slot(index).map_err(|error| self.to_js_error(error))?;
        to_js(&value).map_err(|error| self.to_js_error(error))
    }

    /// Write the global in `index`. A slot currently holding a function or
    /// class is left alone, so a host that reads all globals and writes them
    /// back cannot destroy the script's own functions.
    #[wasm_bindgen(js_name = setGlobalByIndex)]
    pub fn set_global_by_index(&mut self, index: u32, value: JsValue) -> Result<(), JsValue> {
        if self.source_language == zipp_vm::frontend::LanguageId::Python {
            return Err(self.usage_error(
                "set_global_by_index is unavailable for the experimental Python frontend",
            ));
        }
        self.ensure_live()?;
        let value = from_js(&value).map_err(|error| self.to_js_error(error))?;
        if let Some(st) = self.state.as_mut() {
            st.set_slot(index, &value);
        }
        // Host writes allocate VM objects without executing a bytecode
        // instruction, so the periodic in-loop heap poll cannot see them.
        self.finish_execution(Ok(()))
    }

    /// Read many globals in one boundary crossing.
    #[wasm_bindgen(js_name = getGlobalsBatch)]
    pub fn get_globals_batch(&mut self, indices: JsValue) -> Result<JsValue, JsValue> {
        if self.source_language == zipp_vm::frontend::LanguageId::Python {
            return Err(self.usage_error(
                "get_globals_batch is unavailable for the experimental Python frontend",
            ));
        }
        self.ensure_live()?;
        let mut budget = HostValueBudget::default();
        let indices = index_list(&indices, &mut budget).map_err(|error| self.to_js_error(error))?;
        let out = js_sys::Array::new();
        budget.charge_node().map_err(|error| self.to_js_error(error))?;
        budget.ensure_nodes(indices.len()).map_err(|error| self.to_js_error(error))?;
        let last_error_kind = &self.last_error_kind;
        if let Some(st) = self.state.as_mut() {
            // One VM-side allowance for the whole batch, repeated slots
            // included: nodes, bytes and inspected work (ZA-07), beside the
            // JS-side one the loop below already shared.
            let mut walk = HostValueBudget::default();
            // The batch as one JSON text while JSON can carry it (`write_json`),
            // charged as the conversion charges; from a value it cannot, the
            // values read so far and the rest convert as they always have,
            // against the budget as it was before the text began.
            let before = budget.clone();
            let mut json = Some(String::from("["));
            let mut read: Vec<HostValue> = Vec::new();
            for i in indices {
                let value = st
                    .try_get_slot_bounded(i, &mut walk)
                    .map_err(|error| engine_js_error(last_error_kind, error))?;
                if let Some(text) = json.as_mut() {
                    if !read.is_empty() {
                        text.push(',');
                    }
                    let fits = write_json(&value, text, &mut budget);
                    read.push(value);
                    if fits {
                        continue;
                    }
                    json = None;
                    budget = before.clone();
                    for value in read.drain(..) {
                        out.push(
                            &to_js_bounded(&value, &mut budget)
                                .map_err(|error| engine_js_error(last_error_kind, error))?,
                        );
                    }
                    continue;
                }
                out.push(
                    &to_js_bounded(&value, &mut budget)
                        .map_err(|error| engine_js_error(last_error_kind, error))?,
                );
            }
            if let Some(mut text) = json {
                text.push(']');
                if let Ok(parsed) = js_sys::JSON::parse(&text) {
                    return Ok(parsed);
                }
                budget = before;
                for value in &read {
                    out.push(
                        &to_js_bounded(value, &mut budget)
                            .map_err(|error| engine_js_error(last_error_kind, error))?,
                    );
                }
            }
        }
        Ok(out.into())
    }

    /// Restore this engine's instruction budget.
    ///
    /// The budget is a lifetime total, which bounds a runaway script but also
    /// puts a fuse on every long-running embedder: an interactive application
    /// is tens of thousands of small calls, and 50M instructions is minutes of
    /// ordinary use. Call this BEFORE a re-entry and the bound becomes
    /// per-re-entry instead — no single call can run unbounded, which is the
    /// property a browser host actually needs, while the application lives as
    /// long as its host keeps calling it.
    ///
    /// Host-only, and that is the whole design: this is a method on the Engine
    /// binding, unreachable from guest code, so a guest still cannot raise its
    /// own ceiling. Returns false once a budget has actually been spent —
    /// exhaustion stays sticky and a torn-down engine stays torn down.
    #[wasm_bindgen(js_name = renewInstructionBudget)]
    pub fn renew_instruction_budget(&mut self) -> bool {
        match self.state.as_mut() {
            Some(st) => st.renew_step_budget(self.instruction_budget),
            None => false,
        }
    }

    /// Set this engine's instruction budget to `steps`, clamped to
    /// `[1, MAX_INSTRUCTION_BUDGET_STEPS]`.
    ///
    /// The default lifetime budget is sized for an interactive host. An
    /// embedder that runs the SAME script on more than one runtime — this
    /// module in the browser, the engine natively or under WASI on a server —
    /// needs the budgets to agree, or an expression can complete on one side
    /// and be cut off on the other. This is the host-side knob for that; the
    /// clamp is the fuse it cannot remove.
    ///
    /// Called BEFORE `initScript`, the allowance governs top-level execution
    /// and `_init` as well: it used to need existing script state, so the one
    /// phase a host most wants to bound — a stranger's top level — always ran
    /// under the default (the 6 September 2026 audit's Z06). Called after,
    /// it renews the running budget to the new size, and every later
    /// `renewInstructionBudget` restores that size rather than the default.
    ///
    /// The value's handling is defined, not incidental: a non-finite number
    /// selects the default; a fraction is truncated; zero and negatives clamp
    /// to one step; anything above the maximum clamps to it. Host-only, like
    /// renewal: a method on the Engine binding, unreachable from guest code.
    /// Setting the budget restores nothing else — heap, output and
    /// dynamic-code ceilings stay where setup left them. Returns false once a
    /// budget has actually been spent, exactly as renewal does, and on a
    /// disposed engine.
    #[wasm_bindgen(js_name = setInstructionBudget)]
    pub fn set_instruction_budget(&mut self, steps: f64) -> bool {
        if self.disposed {
            return false;
        }
        let steps = if steps.is_finite() {
            (steps.max(1.0).min(MAX_INSTRUCTION_BUDGET_STEPS as f64)) as u64
        } else {
            MAX_LIFETIME_STEPS
        };
        self.instruction_budget = steps;
        match self.state.as_mut() {
            Some(st) => st.renew_step_budget(steps),
            // Recorded; applied when initScript attaches the limits.
            None => true,
        }
    }

    /// Key this engine's global fingerprints with host randomness.
    ///
    /// Supply two halves of a 64-bit value from a real random source. The
    /// digest mixer is invertible, so an unkeyed digest can be SOLVED for a
    /// collision — a host skipping reads on matching digests would mirror
    /// stale state while the guest moved on. The key is never exposed to guest
    /// code and never needs to be stable, since digests are only compared with
    /// earlier digests from the same engine.
    ///
    /// May be called before or after `initScript`; a seed set before is
    /// applied at initialization, and the same seed gives the same digests
    /// either way. Changing the seed changes every digest, so a host that
    /// caches digests must discard them when it re-keys.
    #[wasm_bindgen(js_name = setFingerprintSeed)]
    pub fn set_fingerprint_seed(&mut self, lo: u32, hi: u32) {
        let seed = ((hi as u64) << 32) | lo as u64;
        self.fingerprint_seed = Some(seed);
        if let Some(st) = self.state.as_mut() {
            st.set_fingerprint_seed(seed);
        }
    }

    /// Fingerprint many globals in one boundary crossing.
    ///
    /// One number per index: equal numbers mean `getGlobalsBatch` would
    /// return an equal value, so a host can skip reading the ones that have not
    /// moved. `NaN` means "unknown, read it", which is what a value too large
    /// to walk reports — the fallback is always the old always-read behaviour.
    /// The whole batch, duplicate indices included, walks under one work
    /// budget with the same node and string-byte ceilings as a batched read,
    /// so the digest never does more work than the read it stands in for
    /// could, and every element, hole, key and string byte counts.
    ///
    /// Digests are 53-bit so they land exactly in a JS number. At that width a
    /// collision across a UI's worth of state is not a practical concern, and the
    /// cost of one would be a skipped update, not corruption.
    ///
    /// Built with the same Array and from_f64 that getGlobalsBatch uses, rather
    /// than the Float64Array this obviously wants to be. A typed array pulls in
    /// `__wbg_new_with_length` and `__wbg_set_index`, and the host import surface
    /// is audited: check-wasm-memory.cjs pins the exact set of functions this
    /// module may call out to. Widening that list to save an allocation on a
    /// path that runs once per frame is a bad trade — the point of pinning it is
    /// that it only moves deliberately.
    #[wasm_bindgen(js_name = getGlobalsFingerprint)]
    pub fn get_globals_fingerprint(&mut self, indices: JsValue) -> Result<JsValue, JsValue> {
        if self.source_language == zipp_vm::frontend::LanguageId::Python {
            return Err(self.usage_error(
                "get_globals_fingerprint is unavailable for the experimental Python frontend",
            ));
        }
        self.ensure_live()?;
        let mut budget = HostValueBudget::default();
        let indices = index_list(&indices, &mut budget).map_err(|error| self.to_js_error(error))?;
        let out = js_sys::Array::new();
        if let Some(st) = self.state.as_mut() {
            let mut work = FingerprintBudget::default();
            for i in indices {
                let cell = match st.fingerprint_slot_bounded(i, &mut work) {
                    Some(h) => (h & ((1u64 << 53) - 1)) as f64,
                    None => f64::NAN,
                };
                out.push(&JsValue::from_f64(cell));
            }
        }
        Ok(out.into())
    }

    /// Write many globals in one boundary crossing.
    ///
    /// Strict arity: `indices` and `values` must have the same length, and an
    /// index may appear only once. Both are checked before any value is
    /// converted or any slot written, so a host-side construction mistake is
    /// a `TypeError` rather than a partial write (a short `values` used to
    /// write `undefined` into the remaining slots, and extra values were
    /// silently ignored — the 11 September 2026 audit's ZIPP-10). A hole in
    /// `values` is an explicit `undefined`. All values are converted before
    /// the first slot is written, as before.
    #[wasm_bindgen(js_name = setGlobalsBatch)]
    pub fn set_globals_batch(&mut self, indices: JsValue, values: JsValue) -> Result<(), JsValue> {
        if self.source_language == zipp_vm::frontend::LanguageId::Python {
            return Err(self.usage_error(
                "set_globals_batch is unavailable for the experimental Python frontend",
            ));
        }
        self.ensure_live()?;
        let mut budget = HostValueBudget::default();
        let idx = index_list(&indices, &mut budget).map_err(|error| self.to_js_error(error))?;
        require_array(&values, "values").map_err(|error| self.to_js_error(error))?;
        let values_len = checked_array_length(&values, "values").map_err(|error| self.to_js_error(error))?;
        if values_len as usize != idx.len() {
            return Err(self.usage_error(&format!(
                "TypeError: setGlobalsBatch: indices and values must have the same length ({} indices, {} values)",
                idx.len(),
                values_len
            )));
        }
        if idx.len() > 1 {
            let mut sorted = idx.clone();
            sorted.sort_unstable();
            if let Some(pair) = sorted.windows(2).find(|w| w[0] == w[1]) {
                let i = pair[0];
                return Err(self.usage_error(&format!(
                    "TypeError: setGlobalsBatch: index {i} appears more than once"
                )));
            }
        }
        budget.charge_node().map_err(|error| self.to_js_error(error))?;
        budget.ensure_nodes(idx.len()).map_err(|error| self.to_js_error(error))?;
        let mut seen: Option<js_sys::WeakSet<js_sys::Object>> = None;
        let mut converted = Vec::with_capacity(idx.len());
        for (n, i) in idx.into_iter().enumerate() {
            let raw = checked_array_get(&values, n as u32, "values").map_err(|error| self.to_js_error(error))?;
            let value = from_js_bounded(&raw, &mut seen, &mut budget).map_err(|error| self.to_js_error(error))?;
            converted.push((i, value));
        }
        if let Some(st) = self.state.as_mut() {
            for (i, value) in converted {
                st.set_slot(i, &value);
            }
        }
        self.finish_execution(Ok(()))
    }

    /// Call the top-level function `name`. Microtasks are drained before this
    /// returns, so promise callbacks the call scheduled have already run.
    #[wasm_bindgen(js_name = callFunction)]
    pub fn call_function(&mut self, name: &str, args: JsValue) -> Result<JsValue, JsValue> {
        if self.source_language == zipp_vm::frontend::LanguageId::Python {
            return Err(self
                .usage_error("call_function is unavailable for the experimental Python frontend"));
        }
        self.ensure_live()?;
        let Some(&slot) = self.slots.get(name) else {
            self.note_error_kind("usage");
            return Err(JsValue::from_str(&format!(
                "zipp: no such function '{name}'"
            )));
        };
        let argv = match from_js(&args).map_err(|error| self.to_js_error(error))? {
            HostValue::Undefined | HostValue::Null => Vec::new(),
            HostValue::Array(items) => items,
            _ => {
                self.note_error_kind("usage");
                return Err(JsValue::from_str(
                    "TypeError: call arguments must be an array",
                ));
            }
        };
        let st = self
            .state
            .as_mut()
            .ok_or_else(|| JsValue::from_str("zipp: not initialized"))?;
        let (result, kind) = classified_call(st, slot, &argv);
        let value = self.finish_classified_execution(result, kind)?;
        to_js(&value).map_err(|error| self.to_js_error(error))
    }

    /// Call a function defined at the top level of a Python project's entry
    /// module, with `args` an array of host values (integers, strings,
    /// booleans, null, arrays), and return its result as host data. This is
    /// the Python state's counterpart of `callFunction`: the playground's
    /// frame loop drives `update`/`draw`/`on_click`/`on_key` through it.
    #[cfg(feature = "python")]
    #[wasm_bindgen(js_name = pythonCall)]
    pub fn python_call(&mut self, name: &str, args: JsValue) -> Result<JsValue, JsValue> {
        self.ensure_live()?;
        let slot = self.python_hook(|hooks| hooks.call)?;
        let args = from_js(&args).map_err(|error| self.to_js_error(error))?;
        let args = match args {
            HostValue::Undefined | HostValue::Null => HostValue::Array(Vec::new()),
            HostValue::Array(items) => HostValue::Array(items),
            _ => {
                self.note_error_kind("usage");
                return Err(JsValue::from_str(
                    "TypeError: call arguments must be an array",
                ));
            }
        };
        let st = self
            .state
            .as_mut()
            .ok_or_else(|| JsValue::from_str("zipp: not initialized"))?;
        let (result, kind) = classified_call(st, slot, &[HostValue::String(name.to_owned()), args]);
        let value = self.finish_classified_execution(result, kind)?;
        to_js(&value).map_err(|error| self.to_js_error(error))
    }

    /// Whether the Python entry module defines a top-level function `name`.
    #[cfg(feature = "python")]
    #[wasm_bindgen(js_name = pythonHas)]
    pub fn python_has(&mut self, name: &str) -> Result<bool, JsValue> {
        self.ensure_live()?;
        let slot = self.python_hook(|hooks| hooks.has)?;
        let st = self
            .state
            .as_mut()
            .ok_or_else(|| JsValue::from_str("zipp: not initialized"))?;
        let (result, kind) = classified_call(st, slot, &[HostValue::String(name.to_owned())]);
        Ok(matches!(
            self.finish_classified_execution(result, kind)?,
            HostValue::Bool(true)
        ))
    }

    /// Drain the `ui` module's command buffer: an array of commands, each an
    /// array whose first element names the operation (`canvas`, `clear`,
    /// `rect`, `circle`, `line`, `text`, `font`, `button`) followed by its
    /// arguments. The buffer is empty afterwards.
    #[cfg(feature = "python")]
    #[wasm_bindgen(js_name = takeUi)]
    pub fn take_ui(&mut self) -> Result<JsValue, JsValue> {
        self.ensure_live()?;
        let slot = self.python_hook(|hooks| hooks.take_ui)?;
        let st = self
            .state
            .as_mut()
            .ok_or_else(|| JsValue::from_str("zipp: not initialized"))?;
        let (result, kind) = classified_call(st, slot, &[]);
        let value = self.finish_classified_execution(result, kind)?;
        to_js(&value).map_err(|error| self.to_js_error(error))
    }

    /// Drain the program's pending host requests: an array of
    /// `{id, kind, payload}` records, each a piece of work the program asked
    /// its embedder to do (`kind` `"gpu.execute"` carries a compute graph as
    /// `payload`; `"gpu.session.create"`, `"gpu.session.run"`,
    /// `"gpu.session.download"` and `"gpu.session.dispose"` drive a prepared
    /// session whose tensors stay on the device; the runtime raises no other
    /// kind). Answer one with
    /// `pythonCall("__zipp_py_deliver", [id, reply])`, where `reply` is
    /// `{ok: true, value}` or `{ok: false, error: {code, message}}`; the
    /// program's callback for that request then runs inside that call. A
    /// request never delivered is simply dropped with the engine. The
    /// queue is empty afterwards.
    #[cfg(feature = "python")]
    #[wasm_bindgen(js_name = takeHostRequests)]
    pub fn take_host_requests(&mut self) -> Result<JsValue, JsValue> {
        self.ensure_live()?;
        let slot = self.python_hook(|hooks| hooks.take_host)?;
        let st = self
            .state
            .as_mut()
            .ok_or_else(|| JsValue::from_str("zipp: not initialized"))?;
        let (result, kind) = classified_call(st, slot, &[]);
        let value = self.finish_classified_execution(result, kind)?;
        to_js(&value).map_err(|error| self.to_js_error(error))
    }

    /// Replace the input snapshot the `ui` module reads (`mouse`, `clicked`,
    /// `key`, `button`, `width`, `height`): a JSON object such as
    /// `{"mx":10,"my":20,"down":false,"clicked":false,"keys":{"ArrowUp":true},"w":640,"h":480}`.
    #[cfg(feature = "python")]
    #[wasm_bindgen(js_name = setPythonInput)]
    pub fn set_python_input(&mut self, json: &str) -> Result<(), JsValue> {
        self.ensure_live()?;
        if json.len() > MAX_PYTHON_INPUT_BYTES {
            self.note_error_kind("usage");
            return Err(JsValue::from_str("RangeError: input snapshot too large"));
        }
        let slot = self.python_hook(|hooks| hooks.set_input)?;
        let st = self
            .state
            .as_mut()
            .ok_or_else(|| JsValue::from_str("zipp: not initialized"))?;
        let (result, kind) = classified_call(st, slot, &[HostValue::String(json.to_owned())]);
        self.finish_classified_execution(result, kind).map(|_| ())
    }

    #[cfg(feature = "python")]
    fn python_hook(&self, pick: impl FnOnce(&PythonHooks) -> Option<u32>) -> Result<u32, JsValue> {
        match self.python_hooks.as_ref().and_then(pick) {
            Some(slot) => Ok(slot),
            None => {
                self.note_error_kind("usage");
                Err(JsValue::from_str(
                    "zipp: this method needs a Python state (initSource with \"python\" or initPythonProject)",
                ))
            }
        }
    }

    /// Evaluate `expr` in the script's global context and return its value
    /// as a JSON PROJECTION: the result is passed through the guest's
    /// `JSON.stringify` and parsed on the host side. That contract differs
    /// from the rich-value one `callFunction` and the slot APIs use, and the
    /// differences are the ones `JSON.stringify` makes — `undefined`, a
    /// function or a symbol result is `undefined`; `NaN` and the infinities
    /// become `null`; `-0` becomes `0`; a BigInt throws; `toJSON` and
    /// getters run; own enumerable data properties cross and accessors are
    /// evaluated; a cycle throws — and a guest that replaced its `JSON`
    /// facilities changes the answer, which is reported as an error rather
    /// than as `undefined`. [`Engine::evalInContextRich`] is the rich-value
    /// form. Polling state should use the slot/batch APIs, which neither
    /// compile nor project.
    ///
    /// Each call compiles fresh and installs stable-address definitions, so this
    /// is for one-off host queries — never a per-frame path. Use
    /// [`Engine::callFunction`] there.
    #[wasm_bindgen(js_name = evalInContext)]
    pub fn eval_in_context(&mut self, expr: &str) -> Result<JsValue, JsValue> {
        if self.source_language == zipp_vm::frontend::LanguageId::Python {
            return Err(self.usage_error(
                "eval_in_context is unavailable for the experimental Python frontend",
            ));
        }
        // Route the result through JSON so structured values survive; the
        // shallow `eval_in_context` marshaller would render them as ToString.
        // An error's stack counts from `expr` and leaves the wrapper out.
        let wrapped = self.account_eval("evalInContext", expr, EVAL_PREFIX, EVAL_SUFFIX)?;
        let guest = EVAL_PREFIX.len()..EVAL_PREFIX.len() + expr.len();
        let result = self
            .state
            .as_mut()
            .expect("initialization checked by account_eval")
            .eval_wrapped_in_context(&wrapped, guest);
        let value = self.finish_execution(result)?;
        match value.as_str() {
            Some(s) => {
                let mut budget = HostValueBudget::default();
                budget.charge_node().map_err(|error| self.to_js_error(error))?;
                budget.charge_string(s).map_err(|error| self.to_js_error(error))?;
                // The projection is the guest's `JSON.stringify` output. Text
                // that does not parse means the guest replaced that facility;
                // report it instead of answering `undefined` as if the
                // expression had produced nothing.
                let parsed = js_sys::JSON::parse(s).map_err(|_| {
                    JsValue::from_str(
                        "SyntaxError: evalInContext result is not valid JSON (has the guest replaced JSON.stringify?)",
                    )
                })?;
                let value = from_js(&parsed).map_err(|error| self.to_js_error(error))?;
                to_js(&value).map_err(|error| self.to_js_error(error))
            }
            // `JSON.stringify` yields undefined for a function or undefined.
            None => Ok(JsValue::UNDEFINED),
        }
    }

    /// Evaluate `expr` in the script's global context and return its value
    /// as STRUCTURED DATA, under the same contract as `callFunction` and the
    /// slot reads: `-0`, `NaN` and the infinities cross as themselves, a
    /// function, class, `Map`, `Date`, typed array or proxy reads as `null`,
    /// a cycle reads as `null`, accessors are not invoked, and the result is
    /// bounded by the host-value conversion budget. Nothing is stringified
    /// and the guest's `JSON` facilities are not involved. Microtasks the
    /// evaluation schedules are drained before this returns, as they are for
    /// `callFunction`.
    ///
    /// Shares `evalInContext`'s lifetime ceilings (per-expression bytes,
    /// retained wrapper source, call count) and its cost: each call compiles
    /// and retains a program. One-off host queries only.
    #[wasm_bindgen(js_name = evalInContextRich)]
    pub fn eval_in_context_rich(&mut self, expr: &str) -> Result<JsValue, JsValue> {
        if self.source_language == zipp_vm::frontend::LanguageId::Python {
            return Err(self.usage_error(
                "eval_in_context_rich is unavailable for the experimental Python frontend",
            ));
        }
        let wrapped = self.account_eval(
            "evalInContextRich",
            expr,
            RICH_EVAL_PREFIX,
            RICH_EVAL_SUFFIX,
        )?;
        let mut budget = HostValueBudget::default();
        let guest = RICH_EVAL_PREFIX.len()..RICH_EVAL_PREFIX.len() + expr.len();
        let result = self
            .state
            .as_mut()
            .expect("initialization checked by account_eval")
            .eval_wrapped_in_context_rich(&wrapped, guest, &mut budget);
        // A resource ceiling is terminal whatever the typed error says.
        let (result, kind) = classify_host_call_result(result);
        let value = self.finish_classified_execution(result, kind)?;
        // The JS-side conversion has its own copy of the same budget shape.
        let mut js_budget = HostValueBudget::default();
        to_js_bounded(&value, &mut js_budget).map_err(|error| self.to_js_error(error))
    }

    /// What this engine currently retains and has spent, as a plain object a
    /// host can read between re-entries (cheap: no walk). The first stage of
    /// the 11 September 2026 audit's ZIPP-06 — measure retained compiled code
    /// before attempting to reclaim it:
    ///
    /// - `heapBytes`: the payload-aware guest heap estimate the heap ceiling
    ///   is enforced against between audits (O(1); the live figure, so it
    ///   falls after a collection);
    /// - `stepsUsed`: bytecode instructions executed under the current budget;
    /// - `instructionBudget`: the allowance the host chose;
    /// - `evalCalls`, `evalRetainedSourceBytes`: this engine's `evalInContext`
    ///   / `evalInContextRich` accounting;
    /// - `dynamicCodeCalls`, `dynamicCodeSourceBytes`: every dynamic
    ///   compilation attempt (`eval`, `Function`, `ShadowRealm`, host eval)
    ///   and the source bytes charged;
    /// - `retainedFunctions`, `retainedClasses`: the stable-address
    ///   definitions this engine's successful dynamic compilations installed,
    ///   which it keeps for its life and `dispose()` frees with it (they
    ///   then count in `zippInstanceUsage`'s `disposedDynamic*` totals);
    /// - `retainedFunctionBytes`, `retainedClassBytes`: the bytes those
    ///   definitions own (the definition, its bytecode, constants, tables
    ///   and retained source) — owned bytes, not the allocator's
    ///   reservation, so a host can put a byte figure beside the counts
    ///   (ZA-10, stage one);
    /// - `programFunctions`, `programBytecodeBytes`, `programSourceBytes`: the
    ///   size of this engine's own compiled program, which IS freed with the
    ///   engine (B306 stage two);
    /// - `consoleLinesBuffered`, `consoleBytesLifetime`, `pinnedBuffers`.
    ///
    /// These are exact counts, not allocator bytes: compare them with the
    /// WASM instance's `memory.buffer.byteLength` (linear-memory high-water)
    /// and the process's own memory, which this module cannot see.
    #[wasm_bindgen(js_name = resourceUsage)]
    pub fn resource_usage(&mut self) -> Result<JsValue, JsValue> {
        self.ensure_live()?;
        let usage = self
            .state
            .as_ref()
            .map(ScriptState::resource_usage)
            .unwrap_or_default();
        let n = |v: usize| HostValue::Number(v as f64);
        to_js(&HostValue::Object(vec![
            ("heapBytes".into(), n(usage.heap_bytes)),
            (
                "stepsUsed".into(),
                HostValue::Number(usage.steps_used as f64),
            ),
            (
                "instructionBudget".into(),
                HostValue::Number(self.instruction_budget as f64),
            ),
            ("evalCalls".into(), n(self.eval_calls as usize)),
            (
                "evalRetainedSourceBytes".into(),
                n(self.eval_retained_source_bytes),
            ),
            ("dynamicCodeCalls".into(), n(usage.dynamic_code_calls)),
            (
                "dynamicCodeSourceBytes".into(),
                n(usage.dynamic_code_source_bytes),
            ),
            ("retainedFunctions".into(), n(usage.retained_functions)),
            ("retainedClasses".into(), n(usage.retained_classes)),
            (
                "retainedFunctionBytes".into(),
                n(usage.retained_function_bytes),
            ),
            ("retainedClassBytes".into(), n(usage.retained_class_bytes)),
            (
                "consoleLinesBuffered".into(),
                n(usage.console_lines_buffered),
            ),
            (
                "consoleBytesLifetime".into(),
                n(usage.console_bytes_lifetime),
            ),
            ("pinnedBuffers".into(), n(usage.pinned_buffers)),
            ("programFunctions".into(), n(usage.program_functions)),
            (
                "programBytecodeBytes".into(),
                n(usage.program_bytecode_bytes),
            ),
            ("programSourceBytes".into(), n(usage.program_source_bytes)),
        ]))
        .map_err(|error| self.to_js_error(error))
    }

    /// Event types the script has registered listeners for, e.g. `["keydown"]`.
    #[wasm_bindgen(js_name = getEventListenerTypes)]
    pub fn get_event_listener_types(&mut self) -> Result<JsValue, JsValue> {
        self.ensure_live()?;
        let (Some(slot), Some(st)) = (self.helpers.listener_types, self.state.as_mut()) else {
            return Ok(js_sys::Array::new().into());
        };
        let (result, kind) = classified_call(st, slot, &[]);
        let value = self.finish_classified_execution(result, kind)?;
        let value = match value {
            HostValue::Array(items) => HostValue::Array(
                items
                    .into_iter()
                    .filter(|it| matches!(it, HostValue::String(_)))
                    .collect(),
            ),
            _ => HostValue::Array(Vec::new()),
        };
        to_js(&value).map_err(|error| self.to_js_error(error))
    }

    /// Deliver `event` to every listener registered for `type`, returning how
    /// many ran. The event object is given a no-op `preventDefault` if the host
    /// did not supply one, since scripts call it unconditionally.
    #[wasm_bindgen(js_name = dispatchEvent)]
    pub fn dispatch_event(&mut self, event_type: &str, event: JsValue) -> Result<u32, JsValue> {
        self.ensure_live()?;
        let mut budget = HostValueBudget::default();
        budget.charge_node().map_err(|error| self.to_js_error(error))?;
        budget.charge_string(event_type).map_err(|error| self.to_js_error(error))?;
        let mut seen: Option<js_sys::WeakSet<js_sys::Object>> = None;
        let event = from_js_bounded(&event, &mut seen, &mut budget).map_err(|error| self.to_js_error(error))?;
        let args = [HostValue::String(event_type.to_string()), event];
        let (Some(slot), Some(st)) = (self.helpers.dispatch_event, self.state.as_mut()) else {
            return Ok(0);
        };
        let (result, kind) = classified_call(st, slot, &args);
        match self.finish_classified_execution(result, kind)? {
            HostValue::Number(n) => Ok(n as u32),
            _ => Ok(0),
        }
    }

    /// Take the `host.call(...)` requests the script has queued, as
    /// `[{ id, kind, args }]`, oldest first.
    ///
    /// The transfer is transactional. A request leaves the guest queue only
    /// once its host representation exists: the engine reads a bounded
    /// prefix, converts it, and commits exactly that prefix, so a conversion
    /// failure leaves the queue intact and is retried with a smaller prefix.
    /// Every accepted request therefore ends in one of three states —
    /// delivered here exactly once, still queued for the next drain (when the
    /// per-drain request or byte allowance is used up), or, for a single
    /// request too large to cross even on its own, rejected: it is removed and its
    /// callback is invoked with a `RangeError`, so no callback is left
    /// pending for a request the host will never see. Use the status-bearing
    /// form below when completion must be distinguished from a bounded pass.
    ///
    /// Until the 11 September 2026 audit's ZIPP-02 the guest helper emptied
    /// the queue before its return value crossed the converter, so a
    /// conversion failure discarded every queued request while their
    /// callbacks stayed registered forever.
    ///
    /// The transfer is transactional across the WHOLE drain, not only per
    /// prefix (the 11 September 2026 close audit's ZA-06):
    ///
    /// - the peek and commit helpers run without a microtask drain, so no
    ///   guest job can touch the queue between a snapshot and its commit,
    ///   and the commit names the prefix by its length and its first and
    ///   last request ids — a queue that is not what was peeked commits
    ///   nothing, and the drain tries again;
    /// - a request that has been committed off the queue is delivered by
    ///   THIS call whatever happens afterwards. A recoverable failure later
    ///   in the same drain (a tampered helper throwing, say) ends the drain
    ///   with what was delivered; its cause is thrown by the NEXT
    ///   `drainPendingHostCalls`, once, before that drain does anything. A
    ///   terminal failure (a resource ceiling) still throws here: the engine
    ///   is disposed, so every callback is gone with it and nothing could
    ///   be completed anyway.
    ///
    /// And bounded in attempted WORK, not only in delivered output (ZA-08):
    /// at most [`MAX_HOST_CALL_DRAIN_ATTEMPTS`] peeks, retries and
    /// rejections, and at most [`MAX_HOST_CALL_DRAIN_WORK_NODES`] nodes and
    /// [`MAX_HOST_CALL_DRAIN_WORK_BYTES`] string bytes attempted across them,
    /// counted monotonically — a failed attempt's work is not rolled back
    /// with its representation budget. Whatever remains waits for the next
    /// drain. This legacy array form cannot signal that distinction;
    /// `drainPendingHostCallsStatus` can.
    #[wasm_bindgen(js_name = drainPendingHostCalls)]
    pub fn drain_pending_host_calls(&mut self) -> Result<JsValue, JsValue> {
        let (calls, _) = self.drain_pending_host_calls_inner()?;
        Ok(calls.into())
    }

    /// Status-bearing form of `drainPendingHostCalls`. `hasMore` is true
    /// when a ceiling or recoverable interruption stopped this pass; callers
    /// can schedule another pass even when no deliverable request crossed.
    #[wasm_bindgen(js_name = drainPendingHostCallsStatus)]
    pub fn drain_pending_host_calls_status(&mut self) -> Result<JsValue, JsValue> {
        let (calls, stop) = self.drain_pending_host_calls_inner()?;
        let status = js_sys::Object::new();
        define_own(&status, "calls", &calls.into()).map_err(|error| self.to_js_error(error))?;
        define_own(
            &status,
            "hasMore",
            &JsValue::from_bool(stop != DrainStop::Empty),
        )
        .map_err(|error| self.to_js_error(error))?;
        define_own(&status, "stopReason", &JsValue::from_str(stop.as_str()))
            .map_err(|error| self.to_js_error(error))?;
        Ok(status.into())
    }

    fn drain_pending_host_calls_inner(&mut self) -> Result<(js_sys::Array, DrainStop), JsValue> {
        self.ensure_live()?;
        if let Some(message) = self.deferred_drain_error.take() {
            self.note_error_kind("guest");
            return Err(JsValue::from_str(&message));
        }
        let out = js_sys::Array::new();
        let (Some(peek), Some(commit), Some(reject)) = (
            self.helpers.peek_host_calls,
            self.helpers.commit_host_calls,
            self.helpers.reject_host_call,
        ) else {
            return Ok((out, DrainStop::Empty));
        };
        if self.state.is_none() {
            return Ok((out, DrainStop::Empty));
        }
        let mut delivered: u32 = 0;
        let outcome = self.drain_loop(peek, commit, reject, &out, &mut delivered);
        match outcome {
            Ok(stop) => Ok((out, stop)),
            Err(error) if delivered == 0 || self.disposed => Err(error),
            Err(error) => {
                // Requests already off the guest queue reach the host now;
                // the cause is reported by the next drain (ZA-06).
                self.deferred_drain_error = Some(
                    error
                        .as_string()
                        .unwrap_or_else(|| "zipp: host call drain failed".to_string()),
                );
                Ok((out, DrainStop::Interrupted))
            }
        }
    }

    /// Invoke the callback the script passed to `host.call` for `call_id`,
    /// returning whether one was pending. `false` means the id is unknown:
    /// never issued, already completed, or cancelled — a late or duplicate
    /// completion is a no-op, not an error.
    ///
    /// The id is the JavaScript Number the guest's counter produced; it is
    /// validated as a finite positive integer up to 2^53 rather than
    /// truncated to 32 bits, so the 2^32nd request can be completed like any
    /// other (the 11 September 2026 audit's ZIPP-13). Guest-issued ids are
    /// bookkeeping, not authorization: a host must still bind each completion
    /// to the Worker/tenant generation that issued the request.
    #[wasm_bindgen(js_name = resolveHostCallback)]
    pub fn resolve_host_callback(
        &mut self,
        call_id: f64,
        result: JsValue,
    ) -> Result<bool, JsValue> {
        self.ensure_live()?;
        let call_id = host_call_id(call_id).map_err(|error| {
            self.note_error_kind("usage");
            error
        })?;
        let mut budget = HostValueBudget::default();
        budget.charge_node().map_err(|error| self.to_js_error(error))?;
        let mut seen: Option<js_sys::WeakSet<js_sys::Object>> = None;
        let result = from_js_bounded(&result, &mut seen, &mut budget).map_err(|error| self.to_js_error(error))?;
        let args = [HostValue::Number(call_id), result];
        let (Some(slot), Some(st)) = (self.helpers.resolve_host_call, self.state.as_mut()) else {
            return Ok(false);
        };
        let (result, kind) = classified_call(st, slot, &args);
        Ok(matches!(
            self.finish_classified_execution(result, kind)?,
            HostValue::Number(n) if n == 1.0
        ))
    }

    /// Release the callback pending for `call_id` WITHOUT invoking it — the
    /// host cancelled or timed the request out. Returns whether one was
    /// pending; a later `resolveHostCallback` for the same id then reports
    /// `false` and runs nothing.
    #[wasm_bindgen(js_name = cancelHostCallback)]
    pub fn cancel_host_callback(&mut self, call_id: f64) -> Result<bool, JsValue> {
        self.ensure_live()?;
        let call_id = host_call_id(call_id).map_err(|error| {
            self.note_error_kind("usage");
            error
        })?;
        let (Some(slot), Some(st)) = (self.helpers.cancel_host_call, self.state.as_mut()) else {
            return Ok(false);
        };
        let (result, kind) = classified_call(st, slot, &[HostValue::Number(call_id)]);
        Ok(matches!(
            self.finish_classified_execution(result, kind)?,
            HostValue::Number(n) if n == 1.0
        ))
    }

    /// Run pending microtasks without calling into the script.
    #[wasm_bindgen]
    pub fn pump(&mut self) -> Result<(), JsValue> {
        self.ensure_live()?;
        if let Some(st) = self.state.as_mut() {
            st.pump();
        }
        self.finish_execution(Ok(()))
    }

    /// Drain a bounded prefix of the console lines produced so far —
    /// `log`/`info`/`debug` and
    /// `warn`/`error` alike — in the order they were written. (The two
    /// streams used to be concatenated, stdout first, so interleaved
    /// messages lost their order: the 11 September 2026 audit's ZIPP-14.)
    /// `takeConsole` returns the same lines tagged with their stream.
    #[wasm_bindgen(js_name = takeOutput)]
    pub fn take_output(&mut self) -> Result<JsValue, JsValue> {
        self.take_console_prefix(false)
    }

    /// Drain a bounded prefix of the console lines produced so far, in order, as
    /// `[{ stream: "stdout" | "stderr", text }]`. Draining here empties the
    /// same buffers `takeOutput` drains.
    #[wasm_bindgen(js_name = takeConsole)]
    pub fn take_console(&mut self) -> Result<JsValue, JsValue> {
        self.take_console_prefix(true)
    }

    /// The console entries a failed initialization produced before its
    /// error (a program's own output ahead of the raise, a test report
    /// ahead of its non-zero exit), in `takeConsole`'s tagged form. The one
    /// method that answers on a disposed engine; it drains, and an engine
    /// that initialized returns an empty array. Like `takeConsole` it pages:
    /// each call drains what fits one conversion, and calls continue until
    /// the array comes back empty.
    #[wasm_bindgen(js_name = takeFailedConsole)]
    pub fn take_failed_console(&mut self) -> Result<JsValue, JsValue> {
        let (value, count) = console_output_prefix(&self.failed_init_console, true)
            .map_err(|error| self.to_js_error(error))?;
        let result = to_js(&value).map_err(|error| self.to_js_error(error))?;
        self.failed_init_console.drain(..count);
        Ok(result)
    }

    /// Tear the VM down. The engine is unusable afterwards.
    #[wasm_bindgen]
    pub fn dispose(&mut self) {
        self.terminate();
    }

    /// Whether this engine has been torn down — by `dispose()`, by a
    /// resource ceiling, or by a failed initialization. The TRUSTED terminal
    /// signal: a host decides "this engine is gone" from this, never from
    /// the text of an error (ZA-01).
    #[wasm_bindgen(getter)]
    pub fn disposed(&self) -> bool {
        self.disposed
    }

    /// The engine's own classification of the last error a method of this
    /// instance threw:
    ///
    /// - `"guest"`: the guest threw (recoverable; the engine is usable);
    /// - `"conversion"`: a value did not fit the host-value budget, or could
    ///   not be inspected safely (recoverable);
    /// - `"usage"`: the host misused the API — a bad argument, a call on a
    ///   disposed engine, a lifetime allowance such as the eval call count
    ///   (recoverable unless `disposed` says otherwise);
    /// - `"source"`: `initScript` failed to compile or its top level threw
    ///   (the engine is disposed);
    /// - `"resource"`: the resource recorder reported a ceiling (the engine
    ///   is disposed).
    ///
    /// Recorded where the error is built, so a guest `throw new
    /// Error("budget exceeded")` is `"guest"` however it reads. Meaningful
    /// only for the most recent throw; a successful call leaves it stale.
    #[wasm_bindgen(js_name = lastErrorKind)]
    pub fn last_error_kind(&self) -> String {
        self.last_error_kind.get().to_string()
    }
}

impl Default for Engine {
    fn default() -> Self {
        Engine::new()
    }
}

impl Engine {
    // Only discard records after the page has crossed the host boundary.
    #[inline(never)]
    fn take_console_prefix(&mut self, tagged: bool) -> Result<JsValue, JsValue> {
        self.ensure_live()?;
        let snapshot = self
            .state
            .as_ref()
            .map(ScriptState::console_snapshot)
            .unwrap_or_default();
        let (value, count) = console_output_prefix(&snapshot, tagged)
            .map_err(|error| self.to_js_error(error))?;
        let result = to_js(&value).map_err(|error| self.to_js_error(error))?;
        if let Some(st) = self.state.as_mut() {
            st.discard_console_prefix(count);
        }
        Ok(result)
    }

    fn ensure_live(&self) -> Result<(), JsValue> {
        if self.disposed {
            self.note_error_kind("usage");
            Err(JsValue::from_str("zipp: engine is disposed"))
        } else {
            Ok(())
        }
    }

    fn note_error_kind(&self, kind: &'static str) {
        self.last_error_kind.set(kind);
    }

    /// A mistake in the host's own call, classified as one: without this the
    /// error keeps whatever kind the previous error had (a guest throw, say).
    fn usage_error(&self, message: &str) -> JsValue {
        self.note_error_kind("usage");
        JsValue::from_str(message)
    }

    fn to_js_error(&self, error: String) -> JsValue {
        engine_js_error(&self.last_error_kind, error)
    }

    // Keep validation outside the RefCell borrow. Only installation is
    // shared here, each bridge retains its own slot and capabilities.
    #[inline(never)]
    fn install_bridge(
        &self,
        bridge: JsValue,
        label: &str,
        slot: fn(&mut Bridges) -> &mut Option<js_sys::Object>,
    ) -> Result<(), JsValue> {
        self.ensure_host_configuration_open()?;
        let object = require_bridge(bridge, label)?;
        *slot(&mut self.bridges.borrow_mut()) = Some(object);
        Ok(())
    }

    fn ensure_host_configuration_open(&self) -> Result<(), JsValue> {
        self.ensure_live()?;
        if self.host_configuration_frozen {
            self.note_error_kind("usage");
            Err(JsValue::from_str(
                "zipp: host bridge configuration is immutable after initialization starts",
            ))
        } else {
            Ok(())
        }
    }

    /// Resource exhaustion is terminal. The status comes from the recorder,
    /// never from exception text a guest can spoof, and is checked even when a
    /// microtask converted the failure into a rejected promise. Ordinary guest
    /// throws remain recoverable and preserve the existing API contract.
    fn finish_execution<T>(&mut self, result: Result<T, String>) -> Result<T, JsValue> {
        self.finish_classified_execution(result, None)
    }

    fn finish_classified_execution<T>(
        &mut self,
        result: Result<T, String>,
        error_kind: Option<&'static str>,
    ) -> Result<T, JsValue> {
        let resource_error = self
            .state
            .as_mut()
            .and_then(ScriptState::resource_limit_error);
        if let Some(error) = resource_error {
            self.note_error_kind("resource");
            let error = JsValue::from_str(error);
            self.terminate();
            return Err(error);
        }
        result.map_err(|error| {
            self.note_error_kind(error_kind.unwrap_or("guest"));
            JsValue::from_str(&error)
        })
    }

    /// The drain's loop: `Ok` when the drain ended on its own terms (queue
    /// empty, a ceiling reached), `Err` when a helper or the engine failed;
    /// `delivered` counts what `out` holds either way.
    fn drain_loop(
        &mut self,
        peek: u32,
        commit: u32,
        reject: u32,
        out: &js_sys::Array,
        delivered: &mut u32,
    ) -> Result<DrainStop, JsValue> {
        // Two aggregate budgets for the whole drain, one per conversion stage
        // (VM graph to host values, host values to JS), each charged only by
        // committed prefixes — and one monotonic account of everything
        // attempted, charged by every peek whether or not it succeeded.
        let mut walk_budget = HostValueBudget::new(
            DEFAULT_HOST_VALUE_MAX_NODES,
            MAX_HOST_CALL_DRAIN_STRING_BYTES,
        );
        let mut js_budget = HostValueBudget::new(
            DEFAULT_HOST_VALUE_MAX_NODES,
            MAX_HOST_CALL_DRAIN_STRING_BYTES,
        );
        let mut work = DrainWork::default();
        let mut chunk = MAX_HOST_CALL_DRAIN_CHUNK;
        let mut attempts: u32 = 0;
        loop {
            if *delivered >= MAX_HOST_CALL_DRAIN_REQUESTS {
                return Ok(DrainStop::RequestLimit);
            }
            if attempts >= MAX_HOST_CALL_DRAIN_ATTEMPTS || work.exhausted() {
                return Ok(DrainStop::WorkLimit);
            }
            attempts += 1;
            let want = chunk.min(MAX_HOST_CALL_DRAIN_REQUESTS - *delivered);
            let mut attempt_walk = walk_budget.clone();
            let mut attempt_js = js_budget.clone();
            let peeked = self.peek_host_calls(peek, want, &mut attempt_walk, &mut attempt_js);
            work.charge(&walk_budget, &attempt_walk);
            work.charge(&js_budget, &attempt_js);
            match peeked? {
                Ok(batch) => {
                    if batch.count == 0 {
                        return Ok(DrainStop::Empty);
                    }
                    // Commit BEFORE appending: the guest queue is the source of
                    // truth until the prefix is off it — and the commit names
                    // the prefix, so a queue that changed commits nothing.
                    let committed = self.call_helper_no_drain(
                        commit,
                        &[
                            HostValue::Number(batch.count as f64),
                            HostValue::Number(batch.first_id),
                            HostValue::Number(batch.last_id),
                        ],
                    )?;
                    if !matches!(committed, HostValue::Number(n) if n == batch.count as f64) {
                        // Not the queue that was peeked: nothing left it, so
                        // nothing is delivered from this attempt. Try again
                        // (the attempt ceiling bounds a queue that keeps
                        // changing).
                        chunk = MAX_HOST_CALL_DRAIN_CHUNK;
                        continue;
                    }
                    for i in 0..batch.count {
                        out.push(
                            &checked_array_get(&batch.items, i, "host call batch")
                                .map_err(|error| self.to_js_error(error))?,
                        );
                    }
                    walk_budget = attempt_walk;
                    js_budget = attempt_js;
                    *delivered += batch.count;
                    if batch.count < want {
                        return Ok(DrainStop::Empty);
                    }
                    chunk = (chunk * 2).min(MAX_HOST_CALL_DRAIN_CHUNK);
                }
                Err(_) if want > 1 => {
                    // Retry with ONE request, not half: a prefix that does
                    // not fit may be failing on its very first request, and
                    // each retry re-walks it under a fresh attempt allowance
                    // (halving used to spend nine such walks before reaching
                    // one; under the work ceiling that never got there).
                    // Growth resumes from a delivered chunk.
                    chunk = 1;
                }
                Err(reason) => {
                    // One request did not fit under the drain's remaining
                    // allowance. Alone, under a fresh full allowance, it
                    // either fits — then the AGGREGATE is what ran out and
                    // the request stays queued for the next drain — or it
                    // does not, and it can never cross: settle it.
                    if *delivered > 0 {
                        let mut solo_walk = HostValueBudget::new(
                            DEFAULT_HOST_VALUE_MAX_NODES,
                            MAX_HOST_CALL_DRAIN_STRING_BYTES,
                        );
                        let mut solo_js = HostValueBudget::new(
                            DEFAULT_HOST_VALUE_MAX_NODES,
                            MAX_HOST_CALL_DRAIN_STRING_BYTES,
                        );
                        let solo = self.peek_host_calls(peek, 1, &mut solo_walk, &mut solo_js);
                        work.charge(&HostValueBudget::new(0, 0), &solo_walk);
                        work.charge(&HostValueBudget::new(0, 0), &solo_js);
                        if solo?.is_ok() {
                            return Ok(DrainStop::WorkLimit);
                        }
                    }
                    let message = format!(
                        "host.call: request exceeds the {MAX_HOST_CALL_DRAIN_STRING_BYTES}-byte transport limit ({reason})"
                    );
                    // The rejection runs the request's callback (guest code),
                    // so this helper drains afterwards as any call would; the
                    // queue's head is unchanged since the failed peek because
                    // nothing ran in between.
                    let removed = self.call_helper(reject, &[HostValue::String(message)])?;
                    if !matches!(removed, HostValue::Number(n) if n == 1.0) {
                        return Ok(DrainStop::WorkLimit);
                    }
                    chunk = MAX_HOST_CALL_DRAIN_CHUNK;
                }
            }
        }
    }

    /// Read the first `want` queued requests through the preamble's peek
    /// helper and convert them to a JS array, charging `walk` and `js`. The
    /// outer `Err` is terminal (a resource ceiling, or a guest throw from a
    /// tampered helper); the inner `Err` is a conversion failure carrying the
    /// limit that was crossed, which the drain answers by trying less. No
    /// microtask runs inside: the snapshot is the queue as the commit will
    /// find it (ZA-06).
    fn peek_host_calls(
        &mut self,
        peek: u32,
        want: u32,
        walk: &mut HostValueBudget,
        js: &mut HostValueBudget,
    ) -> Result<Result<PeekedBatch, String>, JsValue> {
        let st = self
            .state
            .as_mut()
            .ok_or_else(|| JsValue::from_str("zipp: not initialized"))?;
        let peeked = st.call_slot_bounded_no_drain(peek, &[HostValue::Number(want as f64)], walk);
        if let Some(error) = st.resource_limit_error() {
            self.note_error_kind("resource");
            let error = JsValue::from_str(error);
            self.terminate();
            return Err(error);
        }
        let value = match peeked {
            Ok(value) => value,
            Err(HostCallError::Conversion(limit)) => return Ok(Err(limit)),
            Err(HostCallError::Thrown(message)) => {
                self.note_error_kind("guest");
                return Err(JsValue::from_str(&message));
            }
        };
        let HostValue::Array(items) = &value else {
            self.note_error_kind("guest");
            return Err(JsValue::from_str("zipp: host call queue is not an array"));
        };
        // The identities the commit will name. A tampered entry without a
        // numeric id yields NaN, which no queue entry can match: the commit
        // then refuses, and the attempt ceiling ends the drain.
        let id_of = |request: &HostValue| match request {
            HostValue::Object(pairs) => pairs
                .iter()
                .find(|(key, _)| key == "id")
                .and_then(|(_, id)| match id {
                    HostValue::Number(n) => Some(*n),
                    _ => None,
                })
                .unwrap_or(f64::NAN),
            _ => f64::NAN,
        };
        let count = items.len() as u32;
        let first_id = items.first().map(id_of).unwrap_or(f64::NAN);
        let last_id = items.last().map(id_of).unwrap_or(f64::NAN);
        Ok(to_js_bounded(&value, js).map(|items| PeekedBatch {
            items,
            count,
            first_id,
            last_id,
        }))
    }

    /// Call a preamble helper by slot WITHOUT draining microtasks afterwards
    /// — the commit of a peeked prefix, which must see the queue exactly as
    /// the peek left it (ZA-06). Terminal handling as [`Self::call_helper`].
    fn call_helper_no_drain(
        &mut self,
        slot: u32,
        args: &[HostValue],
    ) -> Result<HostValue, JsValue> {
        let st = self
            .state
            .as_mut()
            .ok_or_else(|| JsValue::from_str("zipp: not initialized"))?;
        let mut budget = HostValueBudget::default();
        let (result, kind) =
            classify_host_call_result(st.call_slot_bounded_no_drain(slot, args, &mut budget));
        self.finish_classified_execution(result, kind)
    }

    /// Call a preamble helper by slot, with the usual terminal handling of a
    /// resource ceiling.
    fn call_helper(&mut self, slot: u32, args: &[HostValue]) -> Result<HostValue, JsValue> {
        let st = self
            .state
            .as_mut()
            .ok_or_else(|| JsValue::from_str("zipp: not initialized"))?;
        let (result, kind) = classified_call(st, slot, args);
        self.finish_classified_execution(result, kind)
    }

    /// The lifetime accounting both eval entry points share: the
    /// per-expression source ceiling, the call count and the retained wrapper
    /// source, checked and charged BEFORE anything is compiled. Returns the
    /// wrapped source to evaluate. A ceiling crossed is terminal.
    fn account_eval(
        &mut self,
        api: &str,
        expr: &str,
        prefix: &str,
        suffix: &str,
    ) -> Result<String, JsValue> {
        self.ensure_live()?;
        // Every refusal below is host misuse or a host-side lifetime allowance
        // ("usage"), classified where it is raised: `lastErrorKind()` must not
        // report whatever the previous call left behind for a now-disposed
        // engine.
        if self.state.is_none() {
            self.note_error_kind("usage");
            return Err(JsValue::from_str("zipp: not initialized"));
        }
        if expr.len() > MAX_EVAL_SOURCE_BYTES {
            self.note_error_kind("usage");
            self.terminate();
            return Err(JsValue::from_str(&format!(
                "RangeError: {api} source exceeds the {MAX_EVAL_SOURCE_BYTES}-byte per-call limit"
            )));
        }
        if self.eval_calls >= MAX_EVAL_CALLS {
            self.note_error_kind("usage");
            self.terminate();
            return Err(JsValue::from_str(&format!(
                "RangeError: {api} exceeded its {MAX_EVAL_CALLS}-call lifetime limit"
            )));
        }
        let wrapped_len = prefix
            .len()
            .checked_add(expr.len())
            .and_then(|n| n.checked_add(suffix.len()))
            .ok_or_else(|| {
                self.note_error_kind("usage");
                JsValue::from_str(&format!("RangeError: {api} source size overflow"))
            })?;
        let retained = self
            .eval_retained_source_bytes
            .checked_add(wrapped_len)
            .ok_or_else(|| {
                self.note_error_kind("usage");
                JsValue::from_str(&format!("RangeError: {api} retained source size overflow"))
            })?;
        if retained > MAX_EVAL_RETAINED_SOURCE_BYTES {
            self.note_error_kind("usage");
            self.terminate();
            return Err(JsValue::from_str(&format!(
                "RangeError: {api} exceeded its {MAX_EVAL_RETAINED_SOURCE_BYTES}-byte retained-source lifetime limit"
            )));
        }
        self.eval_calls += 1;
        self.eval_retained_source_bytes = retained;
        let mut wrapped = String::with_capacity(wrapped_len);
        wrapped.push_str(prefix);
        wrapped.push_str(expr);
        wrapped.push_str(suffix);
        Ok(wrapped)
    }

    fn terminate(&mut self) {
        #[cfg(feature = "python")]
        {
            self.python_hooks = None;
        }
        #[cfg(feature = "rust")]
        {
            self.rust_hooks = None;
        }
        #[cfg(feature = "php")]
        {
            self.php_hooks = None;
        }
        // Add this engine's figures to the instance totals before the state
        // that knows them is dropped. Every engine is disposed once, whether
        // or not it ever initialized.
        if !self.disposed {
            INSTANCE_USAGE.with(|c| {
                let mut u = c.get();
                u.engines_disposed += 1;
                c.set(u);
            });
        }
        if let Some(st) = self.state.as_ref() {
            account_disposed(st);
        }
        self.state = None;
        self.slots.clear();
        self.helpers = Helpers::default();
        self.eval_calls = 0;
        self.eval_retained_source_bytes = 0;
        self.deferred_drain_error = None;
        *self.bridges.borrow_mut() = Bridges::default();
        self.disposed = true;
    }
}

/// Persistent multi-file PHP 8.x application runner for sandboxed browser/WASM
/// hosting (shared-nothing SAPI per request, shared read-only VFS + shared
/// mutable VFS overlay for sessions/uploads/compiled templates + OPcache).
#[cfg(feature = "php")]
#[wasm_bindgen]
pub struct PhpApp {
    vfs: HashMap<String, Vec<u8>>,
    vfs_arc_cache: Option<std::sync::Arc<HashMap<String, Vec<u8>>>>,
    vfs_bytes: usize,
    vfs_overlay: std::sync::Arc<std::sync::Mutex<zipp_vm::frontend::PhpVfsOverlay>>,
    base_dir: String,
    env: Vec<(String, String)>,
    bridges: Rc<RefCell<Bridges>>,
    instruction_budget: u64,
    disposed: bool,
}

#[cfg(feature = "php")]
#[wasm_bindgen]
impl PhpApp {
    #[wasm_bindgen(constructor)]
    pub fn new() -> PhpApp {
        PhpApp {
            vfs: HashMap::new(),
            vfs_arc_cache: None,
            vfs_bytes: 0,
            vfs_overlay: std::sync::Arc::new(std::sync::Mutex::new(
                zipp_vm::frontend::PhpVfsOverlay::default(),
            )),
            base_dir: "/".to_owned(),
            env: Vec::new(),
            bridges: Rc::new(RefCell::new(Bridges::default())),
            instruction_budget: MAX_LIFETIME_STEPS,
            disposed: false,
        }
    }

    #[wasm_bindgen(getter)]
    pub fn disposed(&self) -> bool {
        self.disposed
    }

    #[wasm_bindgen(js_name = setBaseDir)]
    pub fn set_base_dir(&mut self, dir: &str) -> Result<(), JsValue> {
        self.ensure_live()?;
        self.base_dir = if dir.is_empty() { "/".to_owned() } else { dir.to_owned() };
        Ok(())
    }

    #[wasm_bindgen(js_name = setEnv)]
    pub fn set_env(&mut self, env_obj: JsValue) -> Result<(), JsValue> {
        self.ensure_live()?;
        let parsed = from_js(&env_obj).map_err(to_js_error)?;
        self.env = parse_env_pairs(&parsed).map_err(to_js_error)?;
        Ok(())
    }

    #[wasm_bindgen(js_name = setInstructionBudget)]
    pub fn set_instruction_budget(&mut self, steps: f64) -> bool {
        if self.disposed {
            return false;
        }
        self.instruction_budget = if steps.is_finite() {
            (steps.max(1.0).min(MAX_INSTRUCTION_BUDGET_STEPS as f64)) as u64
        } else {
            MAX_LIFETIME_STEPS
        };
        true
    }

    #[wasm_bindgen(js_name = setAppBridge)]
    pub fn set_app_bridge(&mut self, bridge: JsValue) -> Result<(), JsValue> {
        self.ensure_live()?;
        self.bridges.borrow_mut().app = Some(require_bridge(bridge, "app")?);
        Ok(())
    }

    #[wasm_bindgen(js_name = addAppBridge)]
    pub fn add_app_bridge(&mut self, namespace: &str, bridge: JsValue) -> Result<(), JsValue> {
        self.ensure_live()?;
        if !is_app_namespace(namespace) {
            return Err(JsValue::from_str(&format!(
                "TypeError: invalid app bridge namespace '{namespace}'"
            )));
        }
        let obj = require_bridge(bridge, "app")?;
        self.bridges
            .borrow_mut()
            .app_namespaces
            .insert(namespace.to_owned(), obj);
        Ok(())
    }

    #[wasm_bindgen(js_name = setSyncHostCapabilities)]
    pub fn set_sync_host_capabilities(&mut self, operations: JsValue) -> Result<(), JsValue> {
        self.ensure_live()?;
        if !checked_is_array(&operations, "synchronous host capabilities").map_err(to_js_error)? {
            return Err(JsValue::from_str(
                "TypeError: synchronous host capabilities must be an array",
            ));
        }
        let len = checked_array_length(&operations, "synchronous host capabilities")
            .map_err(to_js_error)?;
        if len > MAX_SYNC_CAPABILITY_ENTRIES {
            return Err(JsValue::from_str(
                "RangeError: too many synchronous host capability entries",
            ));
        }
        let mut allowed = HashSet::with_capacity(len as usize);
        for index in 0..len {
            let op = checked_array_get(&operations, index, "synchronous host capabilities")
                .map_err(to_js_error)?;
            let Some(op) = op.as_string() else {
                return Err(JsValue::from_str(
                    "TypeError: synchronous host capability names must be strings",
                ));
            };
            if !is_allowed_sync_host_call(&op) {
                return Err(JsValue::from_str(&format!(
                    "TypeError: unknown synchronous host capability '{op}'"
                )));
            }
            allowed.insert(op);
        }
        self.bridges.borrow_mut().allowed_sync_operations = allowed;
        Ok(())
    }

    /// Mount a map of `{ path: string | { base64: string } }` into the app's
    /// virtual filesystem. May be called multiple times (e.g. in chunks).
    #[wasm_bindgen(js_name = mountFiles)]
    pub fn mount_files(&mut self, files: JsValue) -> Result<(), JsValue> {
        self.ensure_live()?;
        parse_vfs_files_map(&files, &mut self.vfs, &mut self.vfs_bytes).map_err(to_js_error)?;
        self.vfs_arc_cache = None;
        Ok(())
    }

    #[wasm_bindgen(js_name = mountFile)]
    pub fn mount_file(&mut self, path: &str, content: &str) -> Result<(), JsValue> {
        self.ensure_live()?;
        self.insert_vfs_bytes(path, content.as_bytes().to_vec())
    }

    #[wasm_bindgen(js_name = mountFileBase64)]
    pub fn mount_file_base64(&mut self, path: &str, base64: &str) -> Result<(), JsValue> {
        self.ensure_live()?;
        let bytes = base64_decode(base64).map_err(to_js_error)?;
        self.insert_vfs_bytes(path, bytes)
    }

    /// Execute one shared-nothing HTTP SAPI request against `scriptPath` (e.g.
    /// `"index.php"` or `"modules/sign.php"`). Returns `{ metaJson, bodyBase64, error }`.
    #[wasm_bindgen(js_name = handleRequest)]
    pub fn handle_request(&mut self, script_path: &str, req_json: &str) -> Result<JsValue, JsValue> {
        self.ensure_live()?;
        let script_key = normalize_vfs_key(script_path);
        let entry_bytes: Option<Vec<u8>> = {
            let ov = self.vfs_overlay.lock().unwrap_or_else(|e| e.into_inner());
            if ov.deleted.contains(&script_key) {
                None
            } else if let Some(b) = ov.writes.get(&script_key) {
                Some(b.clone())
            } else {
                self.vfs.get(&script_key).cloned()
            }
        };
        let Some(entry_bytes) = entry_bytes else {
            return Err(JsValue::from_str(&format!(
                "Error: PHP script '{script_key}' not found in VFS"
            )));
        };
        let entry_source = String::from_utf8_lossy(&entry_bytes).into_owned();
        let vfs_arc = match &self.vfs_arc_cache {
            Some(arc) => std::sync::Arc::clone(arc),
            None => {
                let arc = std::sync::Arc::new(self.vfs.clone());
                self.vfs_arc_cache = Some(std::sync::Arc::clone(&arc));
                arc
            }
        };
        let req_base_dir = match script_key.rsplit_once('/') {
            Some((parent, _)) if !parent.is_empty() => format!("/{parent}"),
            _ => self.base_dir.clone(),
        };
        let config = zipp_vm::frontend::PhpProgramConfig {
            file: format!("/{script_key}"),
            base_dir: req_base_dir,
            argv: Vec::new(),
            env: self.env.clone(),
            sapi_request_json: Some(req_json.to_owned()),
            vfs: None,
            vfs_arc: Some(vfs_arc),
            vfs_overlay: Some(std::sync::Arc::clone(&self.vfs_overlay)),
            allow_native_fs: false,
            stream_stdout: false,
        };
        let mut st = match zipp_vm::frontend::compile_php_program(&entry_source, config) {
            Ok(compiled) => compiled.into_state(),
            Err(err) => {
                let body = err.as_bytes().to_vec();
                return self.build_php_result(
                    "{\"status\":500,\"headers\":[[\"Content-Type\",\"text/plain; charset=UTF-8\"]],\"body\":\"\"}".to_owned(),
                    &body,
                    Some(err),
                );
            }
        };

        st.set_limits(self.instruction_budget, None);
        st.set_dynamic_code_limits(
            MAX_DYNAMIC_CODE_SOURCE_BYTES,
            MAX_DYNAMIC_CODE_RETAINED_SOURCE_BYTES,
            MAX_DYNAMIC_CODE_CALLS,
            MAX_DYNAMIC_CODE_FUNCTIONS,
            MAX_DYNAMIC_CODE_CLASSES,
        );
        st.set_heap_limit(MAX_APPROX_HEAP_BYTES);
        st.set_output_limit(MAX_LIFETIME_OUTPUT_BYTES);
        st.disable_vm_jit();

        let bridges = Rc::clone(&self.bridges);
        st.set_host_call_ctx(Box::new(move |ctx, kind, args| {
            host_dispatch_ctx(&bridges, ctx, kind, args)
        }));

        let init_res = st.run_init();
        let resource_err = st.resource_limit_error().map(|s| s.to_owned());
        let raw_bytes = st.take_php_output();

        let take_resp_slot = st
            .symbols()
            .into_iter()
            .find(|s| s.name == "__zipp_php_take_response")
            .map(|s| s.index);

        let mut meta_json =
            "{\"status\":200,\"headers\":[[\"Content-Type\",\"text/html; charset=UTF-8\"]],\"body\":\"\"}"
                .to_owned();
        if resource_err.is_none() {
            if let Some(slot) = take_resp_slot {
                let mut budget = HostValueBudget::new(65_536, 32 * 1024 * 1024);
                if let Ok(HostValue::String(s)) = st.call_slot_bounded(slot, &[], &mut budget) {
                    meta_json = s;
                }
            }
        }
        account_disposed(&st);

        if let Some(err) = resource_err {
            let body = if raw_bytes.is_empty() { err.as_bytes().to_vec() } else { raw_bytes };
            return self.build_php_result(
                "{\"status\":500,\"headers\":[[\"Content-Type\",\"text/plain; charset=UTF-8\"]],\"body\":\"\"}".to_owned(),
                &body,
                Some(err),
            );
        }
        if let Err(err) = init_res {
            let body = if raw_bytes.is_empty() { err.as_bytes().to_vec() } else { raw_bytes };
            return self.build_php_result(
                "{\"status\":500,\"headers\":[[\"Content-Type\",\"text/plain; charset=UTF-8\"]],\"body\":\"\"}".to_owned(),
                &body,
                Some(err),
            );
        }
        self.build_php_result(meta_json, &raw_bytes, None)
    }

    /// Export the mutable VFS overlay (writes, dirs, deleted) as JSON so the
    /// host can persist PHP sessions, uploads, and compiled templates.
    #[wasm_bindgen(js_name = exportOverlayJson)]
    pub fn export_overlay_json(&self) -> Result<String, JsValue> {
        self.ensure_live()?;
        let ov = self.vfs_overlay.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = String::from("{\"writes\":{");
        for (i, (k, bytes)) in ov.writes.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_json_string(k, &mut out);
            out.push(':');
            write_json_string(&base64_encode(bytes), &mut out);
        }
        out.push_str("},\"deleted\":[");
        for (i, k) in ov.deleted.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_json_string(k, &mut out);
        }
        out.push_str("],\"dirs\":[");
        for (i, k) in ov.dirs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_json_string(k, &mut out);
        }
        out.push_str("]}");
        Ok(out)
    }

    /// Restore a previously exported mutable VFS overlay JSON snapshot.
    #[wasm_bindgen(js_name = importOverlayJson)]
    pub fn import_overlay_json(&mut self, json: &str) -> Result<(), JsValue> {
        self.ensure_live()?;
        let parsed = js_sys::JSON::parse(json)
            .map_err(|_| JsValue::from_str("SyntaxError: invalid overlay JSON"))?;
        let mut budget = HostValueBudget::new(262_144, MAX_PROJECT_VFS_BYTES.saturating_mul(2));
        let mut seen = None;
        let val = from_js_bounded(&parsed, &mut seen, &mut budget).map_err(to_js_error)?;
        let HostValue::Object(entries) = val else {
            return Err(JsValue::from_str("TypeError: overlay JSON must be an object"));
        };
        let mut next = zipp_vm::frontend::PhpVfsOverlay::default();
        for (k, v) in entries {
            match k.as_str() {
                "writes" => {
                    if let HostValue::Object(w_entries) = v {
                        for (path, b64_val) in w_entries {
                            if let HostValue::String(b64) = b64_val {
                                let bytes = base64_decode(&b64).map_err(to_js_error)?;
                                let next_total = next.total_bytes.saturating_add(bytes.len());
                                if next_total > MAX_PROJECT_VFS_BYTES {
                                    return Err(JsValue::from_str(
                                        "RangeError: overlay exceeds 64 MiB limit",
                                    ));
                                }
                                next.total_bytes = next_total;
                                next.writes.insert(normalize_vfs_key(&path), bytes);
                            }
                        }
                    }
                }
                "deleted" => {
                    if let HostValue::Array(items) = v {
                        for item in items {
                            if let HostValue::String(s) = item {
                                next.deleted.insert(normalize_vfs_key(&s));
                            }
                        }
                    }
                }
                "dirs" => {
                    if let HostValue::Array(items) = v {
                        for item in items {
                            if let HostValue::String(s) = item {
                                next.dirs.insert(normalize_vfs_key(&s));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        *self.vfs_overlay.lock().unwrap_or_else(|e| e.into_inner()) = next;
        Ok(())
    }

    #[wasm_bindgen]
    pub fn dispose(&mut self) {
        self.vfs.clear();
        self.vfs_arc_cache = None;
        self.vfs_bytes = 0;
        *self.vfs_overlay.lock().unwrap_or_else(|e| e.into_inner()) =
            zipp_vm::frontend::PhpVfsOverlay::default();
        *self.bridges.borrow_mut() = Bridges::default();
        self.disposed = true;
    }
}

#[cfg(feature = "php")]
impl Default for PhpApp {
    fn default() -> Self {
        PhpApp::new()
    }
}

#[cfg(feature = "php")]
impl PhpApp {
    fn ensure_live(&self) -> Result<(), JsValue> {
        if self.disposed {
            Err(JsValue::from_str("zipp: PhpApp is disposed"))
        } else {
            Ok(())
        }
    }

    fn insert_vfs_bytes(&mut self, path: &str, bytes: Vec<u8>) -> Result<(), JsValue> {
        let key = normalize_vfs_key(path);
        if key.is_empty() {
            return Ok(());
        }
        let prev = self.vfs.get(&key).map(|v| v.len()).unwrap_or(0);
        let next_total = self.vfs_bytes.saturating_sub(prev).saturating_add(bytes.len());
        if next_total > MAX_PROJECT_VFS_BYTES {
            return Err(JsValue::from_str(&format!(
                "RangeError: project VFS exceeds the {MAX_PROJECT_VFS_BYTES}-byte limit"
            )));
        }
        self.vfs_bytes = next_total;
        self.vfs.insert(key, bytes);
        self.vfs_arc_cache = None;
        Ok(())
    }

    fn build_php_result(
        &self,
        meta_json: String,
        body_bytes: &[u8],
        error: Option<String>,
    ) -> Result<JsValue, JsValue> {
        let body_b64 = base64_encode(body_bytes);
        let err_val = match error {
            Some(e) => HostValue::String(e),
            None => HostValue::Null,
        };
        let mut budget = HostValueBudget::new(64, meta_json.len() + body_b64.len() + 4096);
        to_js_bounded(
            &HostValue::Object(vec![
                ("metaJson".into(), HostValue::String(meta_json)),
                ("bodyBase64".into(), HostValue::String(body_b64)),
                ("error".into(), err_val),
            ]),
            &mut budget,
        )
        .map_err(to_js_error)
    }
}

/// Add a state's dynamic-code figures to the instance's running totals
/// (`zippInstanceUsage`), as it is disposed. The code itself goes with the
/// state, which owns it (zipp-vm's eval arena, #53); these are counts of what
/// was compiled, not of anything left behind.
fn account_disposed(st: &ScriptState) {
    let usage = st.resource_usage();
    INSTANCE_USAGE.with(|c| {
        let mut u = c.get();
        u.retained_functions += usage.retained_functions as u64;
        u.retained_classes += usage.retained_classes as u64;
        u.retained_function_bytes += usage.retained_function_bytes as u64;
        u.retained_class_bytes += usage.retained_class_bytes as u64;
        u.dynamic_code_calls += usage.dynamic_code_calls as u64;
        u.dynamic_code_source_bytes += usage.dynamic_code_source_bytes as u64;
        c.set(u);
    });
}

/// One peeked, converted prefix of the host-call queue: the JS array the
/// host receives, its length, and the first and last request ids the commit
/// must find at the head of the queue.
struct PeekedBatch {
    items: JsValue,
    count: u32,
    first_id: f64,
    last_id: f64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DrainStop {
    Empty,
    RequestLimit,
    WorkLimit,
    Interrupted,
}

impl DrainStop {
    fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::RequestLimit => "request-limit",
            Self::WorkLimit => "work-limit",
            Self::Interrupted => "interrupted",
        }
    }
}

/// What one drain has ATTEMPTED so far, across every peek, successful or
/// not: charged from the difference between an attempt's budget and the
/// committed budget it was cloned from, so a failed attempt's partial charge
/// counts exactly once and is never rolled back (ZA-08).
#[derive(Default)]
struct DrainWork {
    nodes: usize,
    bytes: usize,
}

impl DrainWork {
    fn charge(&mut self, before: &HostValueBudget, after: &HostValueBudget) {
        let nodes = after.nodes_used().saturating_sub(before.nodes_used())
            + after.work_used().saturating_sub(before.work_used());
        let bytes = after
            .string_bytes_used()
            .saturating_sub(before.string_bytes_used());
        self.nodes = self.nodes.saturating_add(nodes);
        self.bytes = self.bytes.saturating_add(bytes);
    }

    fn exhausted(&self) -> bool {
        self.nodes > MAX_HOST_CALL_DRAIN_WORK_NODES || self.bytes > MAX_HOST_CALL_DRAIN_WORK_BYTES
    }
}

/// Service one synchronous `__zippHostCall`. Anything structured crosses as
/// JSON; an `Err` becomes a JS throw the script can catch.
fn is_allowed_sync_host_call(kind: &str) -> bool {
    sync_host_call_arity(kind).is_some() || is_app_host_call(kind)
}

/// `app.<kind>`: a lowercase dotted name the host's app bridge defines —
/// `app.fs.read`, `app.net.fetch`. Checked by shape before anything is looked
/// up, so a planted `__proto__` or a whitespace variant never reaches a bridge.
fn is_app_host_call(kind: &str) -> bool {
    let Some(rest) = kind.strip_prefix("app.") else {
        return false;
    };
    let bytes = rest.as_bytes();
    !bytes.is_empty()
        && kind.len() <= MAX_SYNC_BRIDGE_KIND_BYTES
        && bytes[0].is_ascii_lowercase()
        && bytes[bytes.len() - 1] != b'.'
        && !rest.contains("..")
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

/// First dotted segment of an `app.<namespace>.*` operation name, validated
/// for [`Engine::add_app_bridge`].
fn is_app_namespace(ns: &str) -> bool {
    let bytes = ns.as_bytes();
    !bytes.is_empty()
        && "app.".len() + bytes.len() <= MAX_SYNC_BRIDGE_KIND_BYTES
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

/// Exact wire arity for every synchronous operation. Guest code can call
/// `__zippHostCall` directly, so wrapper arity is not a sufficient boundary.
fn sync_host_call_arity(kind: &str) -> Option<usize> {
    Some(match kind {
        "db.query" | "db.get" | "db.create" | "db.update" | "db.hardDelete" | "ls.setItem" => 2,
        "db.delete" | "db.startSync" | "db.stopSync" | "db.getSyncStatus" | "ls.getItem"
        | "ls.removeItem" | "nav.clipboardWrite" => 1,
        "db.getSavedSyncRoom" | "ls.clear" | "nav.clipboardRead" => 0,
        "accel.compile" | "accel.make" | "accel.run" | "accel.install" => 2,
        "accel.state" => 1,
        _ => return None,
    })
}

thread_local! {
    /// Running totals over the engines this WASM instance has disposed: how
    /// many, and the dynamic code they compiled (freed with each engine).
    /// Live engines report their own figures through `resourceUsage()`
    /// (ZIPP-06, stage 1).
    static INSTANCE_USAGE: std::cell::Cell<InstanceUsage> =
        const { std::cell::Cell::new(InstanceUsage::ZERO) };
    /// The context of the `accel.run` call in progress, for
    /// [`accel_guest_call`]. Set for the duration of the bridge call and
    /// cleared after it; a callback outside that window is refused.
    static ACCEL_CTX: std::cell::Cell<Option<*mut (dyn HostCtx + 'static)>> =
        const { std::cell::Cell::new(None) };
    /// The active VM's [`HostCtx`] for the duration of a synchronous plugin /
    /// bridge call (`app.*`, `accel.run`, or a Python package bridge), used by
    /// [`host_steps_remaining`] and [`host_charge_steps`]. Kept separate from
    /// `ACCEL_CTX` so `accelGuestCall` stays confined to `accel.run`.
    static ACTIVE_HOST_CTX: std::cell::Cell<Option<*mut (dyn HostCtx + 'static)>> =
        const { std::cell::Cell::new(None) };
}

struct ActiveHostCtxGuard(Option<*mut (dyn HostCtx + 'static)>);

impl Drop for ActiveHostCtxGuard {
    fn drop(&mut self) {
        ACTIVE_HOST_CTX.with(|c| c.set(self.0));
    }
}

/// Expose `ctx` to [`host_steps_remaining`] and [`host_charge_steps`] for the
/// dynamic extent of `f`, restoring any outer context on return or unwind.
pub(crate) fn with_active_host_ctx<R>(ctx: &mut dyn HostCtx, f: impl FnOnce() -> R) -> R {
    let raw: *mut (dyn HostCtx + '_) = ctx;
    // SAFETY: the lifetime is erased only for thread-local storage across the
    // synchronous callback `f`; `ActiveHostCtxGuard` unconditionally restores
    // the previous pointer before this function returns, and `ctx` is not used
    // directly while `f` runs.
    let raw: *mut (dyn HostCtx + 'static) = unsafe { std::mem::transmute(raw) };
    let previous = ACTIVE_HOST_CTX.with(|c| c.replace(Some(raw)));
    let _guard = ActiveHostCtxGuard(previous);
    f()
}

#[derive(Clone, Copy)]
struct InstanceUsage {
    engines_created: u64,
    engines_disposed: u64,
    retained_functions: u64,
    retained_classes: u64,
    retained_function_bytes: u64,
    retained_class_bytes: u64,
    dynamic_code_calls: u64,
    dynamic_code_source_bytes: u64,
}

impl InstanceUsage {
    const ZERO: InstanceUsage = InstanceUsage {
        engines_created: 0,
        engines_disposed: 0,
        retained_functions: 0,
        retained_classes: 0,
        retained_function_bytes: 0,
        retained_class_bytes: 0,
        dynamic_code_calls: 0,
        dynamic_code_source_bytes: 0,
    };
}

/// Running totals for this WASM instance, as JSON-shaped data:
///
/// - `enginesCreated`, `enginesDisposed`, and `enginesLive` (the difference:
///   engines not yet disposed);
/// - over the disposed engines, the dynamic code they compiled (`eval`,
///   `new Function`, class expressions in either):
///   `disposedDynamicFunctions`, `disposedDynamicClasses`,
///   `disposedDynamicFunctionBytes`, `disposedDynamicClassBytes`, and the
///   compilation work, `dynamicCodeCalls` and `dynamicCodeSourceBytes`.
///
/// Every figure only grows. None of it is memory the instance still holds:
/// an engine's program and its dynamic code are owned by its state and freed
/// by `dispose()` (B306 stage two; the eval arena, #53), and the instance's
/// allocator reuses that memory. A WASM instance's linear memory never
/// shrinks, so its high-water mark (`memory.buffer.byteLength`) is the figure
/// a fresh instance resets; these counters are not a reason to recycle one.
///
/// `retainedFunctions`, `retainedClasses`, `retainedFunctionBytes` and
/// `retainedClassBytes` are deprecated names for the four `disposedDynamic*`
/// totals, with the same values: they were documented as definitions that
/// outlive `dispose()`, which they have not done since #53. Live engines are
/// not included; read each one's `resourceUsage()`.
#[wasm_bindgen(js_name = zippInstanceUsage)]
pub fn zipp_instance_usage() -> Result<JsValue, JsValue> {
    let u = INSTANCE_USAGE.with(|c| c.get());
    let n = |v: u64| HostValue::Number(v as f64);
    to_js(&HostValue::Object(vec![
        ("enginesCreated".into(), n(u.engines_created)),
        ("enginesDisposed".into(), n(u.engines_disposed)),
        (
            "enginesLive".into(),
            n(u.engines_created.saturating_sub(u.engines_disposed)),
        ),
        ("disposedDynamicFunctions".into(), n(u.retained_functions)),
        ("disposedDynamicClasses".into(), n(u.retained_classes)),
        (
            "disposedDynamicFunctionBytes".into(),
            n(u.retained_function_bytes),
        ),
        (
            "disposedDynamicClassBytes".into(),
            n(u.retained_class_bytes),
        ),
        ("dynamicCodeCalls".into(), n(u.dynamic_code_calls)),
        (
            "dynamicCodeSourceBytes".into(),
            n(u.dynamic_code_source_bytes),
        ),
        // Deprecated aliases of the `disposedDynamic*` totals.
        ("retainedFunctions".into(), n(u.retained_functions)),
        ("retainedClasses".into(), n(u.retained_classes)),
        ("retainedFunctionBytes".into(), n(u.retained_function_bytes)),
        ("retainedClassBytes".into(), n(u.retained_class_bytes)),
    ]))
    .map_err(to_js_error)
}

/// Run a guest function by global name with numbers, from inside a host
/// `accel.run` bridge call and only from there: the engine is re-entered
/// through the context of the call in progress. The guest cannot make a
/// nested host call while it runs.
#[wasm_bindgen(js_name = accelGuestCall)]
pub fn accel_guest_call(name: &str, args: &[f64]) -> Result<f64, JsValue> {
    let raw = ACCEL_CTX
        .with(|c| c.get())
        .ok_or_else(|| JsValue::from_str("Error: accelGuestCall outside accel.run"))?;
    // SAFETY: the pointer was taken from the `&mut dyn HostCtx` that
    // `host_dispatch_ctx` holds across the bridge call, is only dereferenced
    // while that call is in progress (the cell is cleared before it
    // returns), and the holder does not touch its own reference meanwhile.
    let ctx = unsafe { &mut *raw };
    ctx.call_global_numbers(name, args)
        .map_err(|e| JsValue::from_str(&e))
}

/// Instructions remaining in the active engine's unified step budget
/// (`Infinity` when unmetered, `0` when exhausted). Callable only while a
/// synchronous host bridge (`app.*`, `accel.run`, or a Python package bridge)
/// is executing.
#[wasm_bindgen(js_name = hostStepsRemaining)]
pub fn host_steps_remaining() -> Result<f64, JsValue> {
    let raw = ACTIVE_HOST_CTX
        .with(|c| c.get())
        .ok_or_else(|| JsValue::from_str("Error: hostStepsRemaining outside a host bridge call"))?;
    // SAFETY: pointer installed by `with_active_host_ctx` for the active call.
    let ctx = unsafe { &*raw };
    let rem = ctx.steps_remaining();
    Ok(if rem == u64::MAX {
        f64::INFINITY
    } else {
        rem as f64
    })
}

/// Deduct `steps` work units from the active engine's unified instruction
/// budget while a synchronous host bridge (`app.*`, `accel.run`, or a Python
/// package bridge) is running. Throws the VM's budget-exhausted `RangeError`
/// (and marks the VM's budget exhausted) if charging `steps` crosses the
/// engine's finite ceiling.
#[wasm_bindgen(js_name = hostChargeSteps)]
pub fn host_charge_steps(steps: f64) -> Result<(), JsValue> {
    if !steps.is_finite() || steps < 0.0 || steps.fract() != 0.0 || steps > MAX_HOST_CALL_ID {
        return Err(JsValue::from_str(
            "TypeError: hostChargeSteps expects a non-negative safe integer",
        ));
    }
    let raw = ACTIVE_HOST_CTX
        .with(|c| c.get())
        .ok_or_else(|| JsValue::from_str("Error: hostChargeSteps outside a host bridge call"))?;
    // SAFETY: pointer installed by `with_active_host_ctx` for the active call.
    let ctx = unsafe { &mut *raw };
    ctx.charge_steps(steps as u64)
        .map_err(|e| JsValue::from_str(&e))
}

/// The spec `accel.make` forwards, held to the PUBLIC binding grammar the
/// preamble documents — `NAME=g:GLOBAL`, `NAME=c:GLOBAL`, `NAME=a:ID`,
/// `NAME=n:NUMBER`, `NAME=t` — with every `g:` entry resolved to
/// `NAME=r:address:length:kind` through the VM. A global that is not a typed
/// array is an error the guest sees.
///
/// `r:` is the engine's own transport form and never one the guest may
/// write. An adapter cannot tell an engine-resolved region from guest text
/// that spells one, so any entry outside the public grammar — an `r:` region
/// above all — is refused here, before the adapter sees the spec, rather than
/// forwarded for the adapter to trust (the 6 September 2026 audit's Z02).
/// Names must be identifiers and unique; a `c:` target is an identifier; an
/// `a:` id is a non-negative safe integer; an `n:` operand is a finite number.
///
/// Two phases, and the order is the point: the WHOLE spec is parsed into a
/// validated form — size, entry count and name lengths bounded, duplicates
/// found through a set — before a single region is resolved, and the regions
/// are then resolved as one transaction. A spec whose later entry is invalid
/// therefore pins nothing and never reaches the adapter; it used to pin the
/// earlier entries' buffers first and check duplicates by scanning a growing
/// list (the 11 September 2026 audit's ZIPP-08).
fn resolve_accel_spec(ctx: &mut dyn HostCtx, spec: &str) -> Result<String, String> {
    fn is_identifier(s: &str) -> bool {
        let mut chars = s.chars();
        s.len() <= MAX_ACCEL_SPEC_NAME_BYTES
            && matches!(chars.next(), Some(c) if c == '_' || c == '$' || c.is_ascii_alphabetic())
            && chars.all(|c| c == '_' || c == '$' || c.is_ascii_alphanumeric())
    }
    fn refuse(entry: &str, why: &str) -> String {
        format!("TypeError: accel.make: {entry:?} {why}")
    }
    enum Binding<'a> {
        /// `g:GLOBAL` — resolved to a region in phase two.
        Region(&'a str),
        /// Forwarded exactly as written.
        Verbatim,
    }
    if spec.is_empty() {
        return Ok(String::new());
    }
    if spec.len() > MAX_ACCEL_SPEC_BYTES {
        return Err(format!(
            "RangeError: accel.make: spec exceeds the {MAX_ACCEL_SPEC_BYTES}-byte limit"
        ));
    }
    // Phase one: parse and validate everything; touch nothing.
    let mut entries: Vec<(&str, Binding)> = Vec::new();
    for entry in spec.split(',') {
        if entries.len() >= MAX_ACCEL_SPEC_ENTRIES {
            return Err(format!(
                "RangeError: accel.make: spec exceeds the {MAX_ACCEL_SPEC_ENTRIES}-entry limit"
            ));
        }
        let Some((name, binding)) = entry.split_once('=') else {
            return Err(refuse(entry, "is not NAME=BINDING"));
        };
        if !is_identifier(name) {
            return Err(refuse(entry, "does not name a binding"));
        }
        if entries
            .iter()
            .any(|&(prev, _)| prev.as_bytes().get(..name.len()) == Some(name.as_bytes()) && prev.as_bytes().get(name.len()) == Some(&b'='))
        {
            return Err(refuse(entry, "binds a name twice"));
        }
        let (tag, value) = match binding.split_once(':') {
            Some((tag, value)) => (tag, Some(value)),
            None => (binding, None),
        };
        let binding = match (tag, value) {
            ("g", Some(global)) if is_identifier(global) => Binding::Region(global),
            ("c", Some(global)) if is_identifier(global) => Binding::Verbatim,
            ("a", Some(id)) if is_accel_id_text(id) => Binding::Verbatim,
            ("n", Some(number)) if parse_f64(number).is_some_and(f64::is_finite) => {
                Binding::Verbatim
            }
            ("t", None) => Binding::Verbatim,
            _ => {
                return Err(refuse(
                    entry,
                    "is not a public binding (NAME=g:GLOBAL, NAME=c:GLOBAL, NAME=a:ID, NAME=n:NUMBER or NAME=t)",
                ))
            }
        };
        entries.push((entry, binding));
    }
    // Phase two: every region at once — all pinned, or none.
    let globals: Vec<&str> = entries
        .iter()
        .filter_map(|(_, binding)| match binding {
            Binding::Region(global) => Some(*global),
            Binding::Verbatim => None,
        })
        .collect();
    let mut regions = ctx.typed_array_regions(&globals)?.into_iter();
    let mut out = String::with_capacity(spec.len() + 64);
    for (i, (entry, binding)) in entries.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match binding {
            Binding::Region(_) => {
                let (ptr, len, kind) = regions
                    .next()
                    .ok_or_else(|| "Error: accel.make: region count mismatch".to_owned())?;
                let name = entry.split_once('=').map(|(n, _)| n).unwrap_or(entry);
                out.push_str(name);
                out.push_str("=r:");
                out.push_str(&ptr.to_string());
                out.push(':');
                out.push_str(&len.to_string());
                out.push(':');
                out.push_str(&kind.to_string());
            }
            Binding::Verbatim => out.push_str(entry),
        }
    }
    Ok(out)
}

/// An `a:ID` operand: decimal digits naming a non-negative safe integer.
fn is_accel_id_text(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 16
        && id.bytes().all(|b| b.is_ascii_digit())
        && parse_f64(id).is_some_and(|n| n <= MAX_ACCEL_ID)
}

/// A function or trace-slot identifier as the guest passes it to the
/// synchronous accelerator bridge: a finite, integral, non-negative number in
/// the safe range. A successful generic `f64` parse is not sufficient for an
/// identifier.
fn accel_identifier(kind: &str, text: &str) -> Result<JsValue, String> {
    parse_accel_identifier(kind, text).map(JsValue::from_f64)
}

fn parse_accel_identifier(kind: &str, text: &str) -> Result<f64, String> {
    parse_f64(text.trim())
        .filter(|n| n.is_finite() && *n >= 0.0 && n.fract() == 0.0 && *n <= MAX_ACCEL_ID)
        .ok_or_else(|| {
            format!(
                "TypeError: host bridge call '{kind}' expects a non-negative integer identifier"
            )
        })
}

/// Linked WebAssembly linear-memory maximum, in bytes. Set by the linker from
/// `.cargo/config.toml` (and repeated in the release workflow's RUSTFLAGS);
/// stated here so the profile can report it, and checked against the built
/// artifact by `tests/node/check-wasm-memory.cjs`.
const LINKED_MEMORY_MAX_BYTES: u64 = 1024 * 1024 * 1024;

/// The source languages this artifact accepts through `initSource`, as JSON
/// string literals: the build variant's identity, so a host can tell the
/// JavaScript-only and the combined module apart.
const LANGUAGES: &[&str] = &[
    "\"javascript\"",
    #[cfg(feature = "typescript")]
    "\"typescript\"",
    #[cfg(feature = "python")]
    "\"python\"",
    #[cfg(feature = "php")]
    "\"php\"",
    #[cfg(feature = "rust")]
    "\"rust\"",
];

/// The limits and semantics this artifact was built with, as JSON.
///
/// A host used to have only the README's table to go by, and at v0.0.14 four
/// of its rows described an older build (the 6 September 2026 audit's Z04).
/// This is read from the same constants the engine enforces, so it cannot
/// drift; `tests/node/profile-matches-readme.cjs` holds the README to it.
///
/// `profileVersion` 2 adds provenance and policy (the 11 September 2026
/// audit's ZIPP-18): the source revision the release pipeline built from
/// (`source.sha`, `null` in an unlabelled local build), the grammar goal and
/// strict-mode policy guests are compiled under, the string-transport
/// contract, the batch-write arity, the host-call id width, and the
/// host-boundary work limits — value nodes and bytes, the asynchronous
/// queue's drain and per-request ceilings, the fingerprint budget and the
/// accelerator spec bounds. Fields are only ever added; a host should read
/// the ones it knows.
#[wasm_bindgen(js_name = zippProfile)]
pub fn zipp_profile() -> String {
    let source_sha = match option_env!("ZIPP_SOURCE_SHA") {
        Some(sha) if !sha.is_empty() && sha.bytes().all(|b| b.is_ascii_hexdigit()) => {
            format!("\"{sha}\"")
        }
        _ => "null".to_owned(),
    };
    format!(
        concat!(
            "{{",
            "\"engine\":\"zipp-wasm\",",
            "\"version\":\"{version}\",",
            "\"profileVersion\":2,",
            "\"source\":{{\"sha\":{source_sha},\"target\":\"wasm32-unknown-unknown\"}},",
            "\"features\":[\"safe-sandbox\",\"meter-only\",\"wasm-no-fs-loader\",\"wasm-single-agent\"],",
            "\"variant\":\"{variant}\",",
            "\"omittedFeatures\":[{omitted}],",
            "\"languages\":[{languages}],",
            "\"semantics\":{{",
            "\"callOrder\":\"strict\",",
            "\"parseGoal\":\"script-compat\",",
            "\"topLevelReturn\":true,",
            "\"guestStrictMode\":\"directive-prologue\",",
            "\"stringTransport\":\"utf16\",",
            "\"batchWriteArity\":\"strict\",",
            "\"hostCallIdBits\":53,",
            "\"consoleOutput\":\"chronological\",",
            "\"hostCallDrain\":\"transactional\"",
            "}},",
            "\"limits\":{{",
            "\"initialSourceBytes\":{initial_source},",
            "\"evalExpressionBytes\":{eval_expression},",
            "\"evalRetainedSourceBytes\":{eval_retained},",
            "\"evalCalls\":{eval_calls},",
            "\"dynamicCodeSourceBytes\":{dynamic_source},",
            "\"dynamicCodeRetainedSourceBytes\":{dynamic_retained},",
            "\"dynamicCodeCalls\":{dynamic_calls},",
            "\"dynamicCodeFunctions\":{dynamic_functions},",
            "\"dynamicCodeClasses\":{dynamic_classes},",
            "\"lifetimeSteps\":{lifetime_steps},",
            "\"maxInstructionBudgetSteps\":{max_budget},",
            "\"approxHeapBytes\":{heap},",
            "\"linkedMemoryMaxBytes\":{linked_memory},",
            "\"guestStringBytes\":{guest_string},",
            "\"concatenatedStringUnits\":{concatenated_string},",
            "\"denseArrayElements\":{dense_array},",
            "\"arrayLikeMapElements\":{array_like_map},",
            "\"arrayBufferBytes\":{array_buffer},",
            "\"nativeIterations\":{native_iterations},",
            "\"builtinCallDepth\":{builtin_depth},",
            "\"lifetimeOutputBytes\":{output},",
            "\"syncBridgeKindBytes\":{bridge_kind},",
            "\"syncBridgeArgs\":{bridge_args},",
            "\"syncBridgeBytes\":{bridge_bytes},",
            "\"syncCapabilityEntries\":{capability_entries},",
            "\"hostValueNodes\":{host_value_nodes},",
            "\"hostValueStringBytes\":{host_value_string_bytes},",
            "\"hostValueWorkPerNode\":{host_value_work_per_node},",
            "\"fingerprintNodes\":{host_value_nodes},",
            "\"fingerprintStringBytes\":{host_value_string_bytes},",
            "\"hostCallQueue\":{host_call_queue},",
            "\"hostCallPending\":{host_call_pending},",
            "\"hostCallRequestUnits\":{host_call_request_units},",
            "\"hostCallDrainRequests\":{host_call_drain_requests},",
            "\"hostCallDrainStringBytes\":{host_call_drain_string_bytes},",
            "\"hostCallDrainAttempts\":{host_call_drain_attempts},",
            "\"hostCallDrainWorkNodes\":{host_call_drain_work_nodes},",
            "\"hostCallDrainWorkBytes\":{host_call_drain_work_bytes},",
            "\"accelSpecBytes\":{accel_spec_bytes},",
            "\"accelSpecEntries\":{accel_spec_entries},",
            "\"accelSpecNameBytes\":{accel_spec_name_bytes}",
            "}}}}"
        ),
        version = env!("CARGO_PKG_VERSION"),
        source_sha = source_sha,
        initial_source = MAX_INITIAL_SOURCE_BYTES,
        eval_expression = MAX_EVAL_SOURCE_BYTES,
        eval_retained = MAX_EVAL_RETAINED_SOURCE_BYTES,
        eval_calls = MAX_EVAL_CALLS,
        dynamic_source = MAX_DYNAMIC_CODE_SOURCE_BYTES,
        dynamic_retained = MAX_DYNAMIC_CODE_RETAINED_SOURCE_BYTES,
        dynamic_calls = MAX_DYNAMIC_CODE_CALLS,
        dynamic_functions = MAX_DYNAMIC_CODE_FUNCTIONS,
        dynamic_classes = MAX_DYNAMIC_CODE_CLASSES,
        lifetime_steps = MAX_LIFETIME_STEPS,
        max_budget = MAX_INSTRUCTION_BUDGET_STEPS,
        heap = MAX_APPROX_HEAP_BYTES,
        linked_memory = LINKED_MEMORY_MAX_BYTES,
        guest_string = zipp_vm::safe_native_limits::MAX_STRING_BYTES,
        concatenated_string = zipp_vm::safe_native_limits::MAX_STRING_UNITS,
        dense_array = zipp_vm::safe_native_limits::MAX_MATERIALIZED_ARRAY_LEN,
        array_like_map = zipp_vm::safe_native_limits::MAX_EAGER_ITER_RESULT,
        array_buffer = zipp_vm::safe_native_limits::MAX_ARRAY_BUFFER_LEN,
        native_iterations = zipp_vm::safe_native_limits::MAX_NATIVE_ITERATION_WORK,
        builtin_depth = zipp_vm::safe_native_limits::MAX_BUILTIN_CALL_DEPTH,
        output = MAX_LIFETIME_OUTPUT_BYTES,
        bridge_kind = MAX_SYNC_BRIDGE_KIND_BYTES,
        bridge_args = MAX_SYNC_BRIDGE_ARGS,
        bridge_bytes = MAX_SYNC_BRIDGE_BYTES,
        capability_entries = MAX_SYNC_CAPABILITY_ENTRIES,
        host_value_nodes = DEFAULT_HOST_VALUE_MAX_NODES,
        host_value_string_bytes = DEFAULT_HOST_VALUE_MAX_STRING_BYTES,
        variant = if cfg!(feature = "lite") { "lite" } else { "full" },
        omitted = if cfg!(feature = "lite") { "\"Intl\",\"Temporal\",\"Python\",\"Torch\"" } else { "" },
        languages = LANGUAGES.join(","),
        host_call_queue = PREAMBLE_HOST_CALL_QUEUE_MAX,
        host_call_pending = PREAMBLE_HOST_CALL_PENDING_MAX,
        host_call_request_units = PREAMBLE_HOST_CALL_REQUEST_MAX_UNITS,
        host_call_drain_requests = MAX_HOST_CALL_DRAIN_REQUESTS,
        host_call_drain_string_bytes = MAX_HOST_CALL_DRAIN_STRING_BYTES,
        host_value_work_per_node = DEFAULT_HOST_VALUE_WORK_PER_NODE,
        host_call_drain_attempts = MAX_HOST_CALL_DRAIN_ATTEMPTS,
        host_call_drain_work_nodes = MAX_HOST_CALL_DRAIN_WORK_NODES,
        host_call_drain_work_bytes = MAX_HOST_CALL_DRAIN_WORK_BYTES,
        accel_spec_bytes = MAX_ACCEL_SPEC_BYTES,
        accel_spec_entries = MAX_ACCEL_SPEC_ENTRIES,
        accel_spec_name_bytes = MAX_ACCEL_SPEC_NAME_BYTES,
    )
}

/// The synchronous dispatch with the VM at hand: `accel.*` is served here,
/// everything else exactly as [`host_dispatch`].
fn host_dispatch_ctx(
    bridges: &Rc<RefCell<Bridges>>,
    ctx: &mut dyn HostCtx,
    kind: &str,
    args: &[String],
) -> Result<String, String> {
    let Some(method) = kind.strip_prefix("accel.") else {
        return host_dispatch_with_ctx(bridges, Some(ctx), kind, args);
    };
    let Some(expected_arity) = sync_host_call_arity(kind) else {
        return Err(format!("TypeError: unknown host call '{kind}'"));
    };
    if args.len() != expected_arity {
        return Err(format!(
            "TypeError: host bridge call '{kind}' requires exactly {expected_arity} arguments"
        ));
    }
    let input_bytes = args.iter().try_fold(kind.len(), |total, arg| {
        total
            .checked_add(arg.len())
            .filter(|n| *n <= MAX_SYNC_BRIDGE_BYTES)
    });
    if input_bytes.is_none() {
        return Err(format!(
            "RangeError: host bridge arguments exceed the {MAX_SYNC_BRIDGE_BYTES}-byte limit"
        ));
    }
    let target = {
        let bridges = bridges.borrow();
        if !bridges.allowed_sync_operations.contains(kind) {
            return Err("SecurityError: synchronous host capability denied".into());
        }
        bridges.accel.clone()
    };
    let Some(target) = target else {
        return Err("Error: authorized host bridge is unavailable".into());
    };
    let f = js_sys::Reflect::get(&target, &JsValue::from_str(method))
        .ok()
        .filter(JsValue::is_function)
        .map(JsValue::unchecked_into::<js_sys::Function>)
        .ok_or_else(|| "Error: authorized host bridge is unavailable".to_owned())?;
    let number = |s: &str| -> Result<JsValue, String> {
        parse_f64(s.trim())
            .map(JsValue::from_f64)
            .ok_or_else(|| format!("TypeError: host bridge call '{kind}' expects a number"))
    };
    let call = match method {
        "compile" => f.call2(
            &target,
            &JsValue::from_str(&args[0]),
            &JsValue::from_str(&args[1]),
        ),
        "make" => {
            // Validate the identifier BEFORE the spec resolves and pins.
            let id = accel_identifier(kind, &args[0])?;
            let spec = resolve_accel_spec(ctx, &args[1])?;
            f.call2(&target, &id, &JsValue::from_str(&spec))
        }
        "state" => {
            let (ptr, len, kind) = ctx.typed_array_region(&args[0])?;
            f.call3(
                &target,
                &JsValue::from_f64(ptr as f64),
                &JsValue::from_f64(len as f64),
                &JsValue::from_f64(kind as f64),
            )
        }
        "install" => f.call2(
            &target,
            &accel_identifier(kind, &args[0])?,
            &accel_identifier(kind, &args[1])?,
        ),
        "run" => {
            let id = accel_identifier(kind, &args[0])?;
            let hops = number(&args[1])?;
            let raw: *mut (dyn HostCtx + '_) = ctx;
            // SAFETY: the lifetime is erased only for storage; the pointer is
            // cleared before this function returns, and `ctx` is not used
            // again until then.
            let raw: *mut (dyn HostCtx + 'static) = unsafe { std::mem::transmute(raw) };
            let previous = ACCEL_CTX.with(|c| c.replace(Some(raw)));
            let r = with_active_host_ctx(ctx, || f.call2(&target, &id, &hops));
            ACCEL_CTX.with(|c| c.set(previous));
            r
        }
        _ => return Err(format!("TypeError: unknown host call '{kind}'")),
    };
    let ret = call.map_err(|_| "Error: host bridge call failed".to_owned())?;
    serialize_host_bridge_reply(&ret, "Error: host bridge reply is not serializable")
}

/// Both synchronous bridge paths use the same reply ceiling. Check the JS
/// string's UTF-16 length before copying it into WASM, then check the exact
/// UTF-8 byte count after conversion (non-ASCII may use several bytes/unit).
pub(crate) fn serialize_host_bridge_reply(
    ret: &JsValue,
    unserializable_error: &'static str,
) -> Result<String, String> {
    let serialized = js_sys::JSON::stringify(ret).map_err(|_| unserializable_error.to_owned())?;
    // JSON.stringify(undefined) yields undefined despite js-sys's JsString
    // return type. Void host methods are represented as JSON null.
    let raw: JsValue = serialized.into();
    let reply = if !raw.is_string() {
        "null".to_owned()
    } else {
        let text: &js_sys::JsString = raw.unchecked_ref();
        if text.length() as usize > MAX_SYNC_BRIDGE_BYTES {
            return Err(format!(
                "RangeError: host bridge reply exceeds the {MAX_SYNC_BRIDGE_BYTES}-byte limit"
            ));
        }
        raw.as_string().unwrap_or_else(|| "null".to_owned())
    };
    if reply.len() > MAX_SYNC_BRIDGE_BYTES {
        return Err(format!(
            "RangeError: host bridge reply exceeds the {MAX_SYNC_BRIDGE_BYTES}-byte limit"
        ));
    }
    Ok(reply)
}

#[cfg_attr(not(test), allow(dead_code))]
fn host_dispatch(
    bridges: &Rc<RefCell<Bridges>>,
    kind: &str,
    args: &[String],
) -> Result<String, String> {
    host_dispatch_with_ctx(bridges, None, kind, args)
}

fn host_dispatch_with_ctx(
    bridges: &Rc<RefCell<Bridges>>,
    ctx: Option<&mut dyn HostCtx>,
    kind: &str,
    args: &[String],
) -> Result<String, String> {
    if kind.len() > MAX_SYNC_BRIDGE_KIND_BYTES {
        return Err(format!(
            "RangeError: host bridge kind exceeds the {MAX_SYNC_BRIDGE_KIND_BYTES}-byte limit"
        ));
    }
    // `kind` is controlled by the guest: it can call `__zippHostCall`
    // directly instead of going through the preamble wrappers. Reject before
    // even selecting a bridge or looking up a property, otherwise a planted
    // getter/method outside the advertised API becomes ambient authority.
    let app_call = is_app_host_call(kind);
    let expected_arity = match sync_host_call_arity(kind) {
        Some(arity) => Some(arity),
        // The app bridge decides its own arguments; the envelope ceilings
        // below still bound them.
        None if app_call => None,
        None => return Err(format!("TypeError: unknown host call '{kind}'")),
    };
    // A host bridge invocation is one VM instruction even when the strings it
    // passes cause megabytes of JSON parsing or allocation on the host side.
    // Bound the complete argument envelope before selecting/calling a bridge.
    if args.len() > MAX_SYNC_BRIDGE_ARGS {
        return Err(format!(
            "RangeError: host bridge call exceeds the {MAX_SYNC_BRIDGE_ARGS}-argument limit"
        ));
    }
    let input_bytes = args.iter().try_fold(kind.len(), |total, arg| {
        total
            .checked_add(arg.len())
            .filter(|n| *n <= MAX_SYNC_BRIDGE_BYTES)
    });
    if input_bytes.is_none() {
        return Err(format!(
            "RangeError: host bridge arguments exceed the {MAX_SYNC_BRIDGE_BYTES}-byte limit"
        ));
    }
    if let Some(expected_arity) = expected_arity {
        if args.len() != expected_arity {
            return Err(format!(
                "TypeError: host bridge call '{kind}' requires exactly {expected_arity} arguments"
            ));
        }
    }

    // Clone the handle out before calling: the bridge method runs arbitrary JS,
    // and holding the RefCell borrow across it would panic if it re-entered.
    let (target, method) = {
        let bridges = bridges.borrow();
        if !bridges.allowed_sync_operations.contains(kind) {
            return Err("SecurityError: synchronous host capability denied".into());
        }
        match kind.split_once('.') {
            Some(("db", m)) => (bridges.db.clone(), m),
            Some(("ls", m)) => (bridges.local_storage.clone(), m),
            // Expose the standard Clipboard method names on the dedicated
            // object rather than requiring a second bespoke nav-shaped API.
            Some(("nav", "clipboardWrite")) => (bridges.clipboard.clone(), "writeText"),
            Some(("nav", "clipboardRead")) => (bridges.clipboard.clone(), "readText"),
            Some(("app", rest)) if app_call => {
                let ns = rest.split('.').next().unwrap_or(rest);
                let bridge = bridges
                    .app_namespaces
                    .get(ns)
                    .cloned()
                    .or_else(|| bridges.app.clone());
                (bridge, "call")
            }
            _ => return Err(format!("TypeError: unknown host call '{kind}'")),
        }
    };
    let Some(target) = target else {
        return Err("Error: authorized host bridge is unavailable".into());
    };

    // Validate structured guest input before even resolving a host property.
    // Reflect::get may invoke a host getter, so malformed JSON must not reach
    // that point. Keep the parsed value for the actual call.
    let structured_argument = match kind {
        "db.query" | "db.create" | "db.update" => Some(parse_bridge_json(&args[1])?),
        _ => None,
    };

    let f = js_sys::Reflect::get(&target, &JsValue::from_str(method))
        .ok()
        .filter(JsValue::is_function)
        .map(JsValue::unchecked_into::<js_sys::Function>)
        .ok_or_else(|| "Error: authorized host bridge is unavailable".to_owned())?;

    // Per-kind argument shapes: which arguments are JSON and which are plain.
    let call = match kind {
        _ if app_call => {
            let list = js_sys::Array::new();
            for arg in args {
                list.push(&JsValue::from_str(arg));
            }
            let sub_kind = JsValue::from_str(&kind["app.".len()..]);
            if let Some(ctx) = ctx {
                with_active_host_ctx(ctx, || f.call2(&target, &sub_kind, &list))
            } else {
                f.call2(&target, &sub_kind, &list)
            }
        }
        "db.query" | "db.create" | "db.update" => f.call2(
            &target,
            &JsValue::from_str(&args[0]),
            structured_argument
                .as_ref()
                .expect("structured bridge argument was validated"),
        ),
        "db.get" | "db.hardDelete" => f.call2(
            &target,
            &JsValue::from_str(&args[0]),
            &JsValue::from_str(&args[1]),
        ),
        "ls.setItem" => f.call2(
            &target,
            &JsValue::from_str(&args[0]),
            &JsValue::from_str(&args[1]),
        ),
        "db.getSavedSyncRoom" | "ls.clear" | "nav.clipboardRead" => f.call0(&target),
        _ => f.call1(&target, &JsValue::from_str(&args[0])),
    };

    // Host exception text may contain credentials, internal paths, tenant IDs,
    // or backend details. It remains available to the trusted host at the call
    // site, but the guest receives only a stable opaque failure.
    let ret = call.map_err(|_| "Error: host bridge call failed".to_owned())?;

    serialize_host_bridge_reply(&ret, "Error: host bridge returned an unserializable value")
}

/// A `host.call` request id as the host hands it back: the exact Number the
/// guest's counter produced, or a TypeError.
fn host_call_id(call_id: f64) -> Result<f64, JsValue> {
    if !call_id.is_finite() || call_id < 0.0 || call_id > MAX_HOST_CALL_ID || call_id.fract() != 0.0
    {
        return Err(JsValue::from_str(
            "TypeError: host call id must be a non-negative safe integer",
        ));
    }
    Ok(call_id)
}

fn require_bridge(bridge: JsValue, label: &str) -> Result<js_sys::Object, JsValue> {
    // `dyn_into::<Object>` uses JavaScript `instanceof Object`. A Proxy's
    // getPrototypeOf trap can throw from that non-catch binding and poison the
    // exported Engine borrow before initialization even starts. `typeof`-style
    // wasm-bindgen predicates cannot invoke guest/host JavaScript.
    if bridge.is_null() || (!bridge.is_object() && !bridge.is_function()) {
        return Err(JsValue::from_str(&format!(
            "TypeError: {label} bridge must be a non-null object"
        )));
    }
    Ok(bridge.unchecked_into())
}

fn parse_bridge_json(text: &str) -> Result<JsValue, String> {
    js_sys::JSON::parse(text)
        .map_err(|_| "TypeError: malformed JSON in host bridge argument".to_owned())
}

/// The engine-authored errors that reach the host through here are of two
/// kinds: a value that did not fit the conversion budget or could not be
/// inspected (recoverable; the engine is untouched), and everything else,
/// which is the host's own misuse of the API. The message is the engine's,
/// so classifying by it is safe here — a guest never writes these strings.
fn to_js_error(error: String) -> JsValue {
    JsValue::from_str(&error)
}

fn engine_js_error(kind: &std::cell::Cell<&'static str>, error: String) -> JsValue {
    kind.set(
        if error.starts_with("RangeError: host value exceeds")
            || error.ends_with("could not be inspected safely")
        {
            "conversion"
        } else {
            "usage"
        },
    );
    JsValue::from_str(&error)
}

/// A slot call under the default result budget whose failure keeps its
/// classification: a result that did not fit is `conversion` (the engine is
/// untouched), a throw is the guest's — `finish_execution` records that.
fn classified_call(
    st: &mut ScriptState,
    slot: u32,
    args: &[HostValue],
) -> (Result<HostValue, String>, Option<&'static str>) {
    let mut budget = HostValueBudget::default();
    classify_host_call_result(st.call_slot_bounded(slot, args, &mut budget))
}

fn classify_host_call_result(
    result: Result<HostValue, HostCallError>,
) -> (Result<HostValue, String>, Option<&'static str>) {
    match result {
        Ok(value) => (Ok(value), None),
        Err(HostCallError::Conversion(message)) => (Err(message), Some("conversion")),
        Err(HostCallError::Thrown(message)) => (Err(message), Some("guest")),
    }
}

fn inspection_error(label: &str) -> String {
    format!("TypeError: {label} could not be inspected safely")
}

fn checked_is_array(v: &JsValue, label: &str) -> Result<bool, String> {
    try_array_is_array(v).map_err(|_| inspection_error(label))
}

fn require_array(v: &JsValue, label: &str) -> Result<(), String> {
    if !checked_is_array(v, label)? {
        return Err(format!("TypeError: {label} must be an array"));
    }
    Ok(())
}

fn checked_array_length(v: &JsValue, label: &str) -> Result<u32, String> {
    let raw = LENGTH_KEY.with(|cell| {
        let key = cell.get_or_init(|| JsValue::from_str("length"));
        js_sys::Reflect::get(v, key)
    })
    .map_err(|_| inspection_error(label))?;
    let Some(length) = raw.as_f64() else {
        return Err(inspection_error(label));
    };
    if !length.is_finite() || length < 0.0 || length > u32::MAX as f64 || length.fract() != 0.0 {
        return Err(inspection_error(label));
    }
    Ok(length as u32)
}

fn checked_array_get(v: &JsValue, index: u32, label: &str) -> Result<JsValue, String> {
    js_sys::Reflect::get_u32(v, index).map_err(|_| inspection_error(label))
}

/// Coerce a JS array of numbers to slot indices.
fn index_list(v: &JsValue, budget: &mut HostValueBudget) -> Result<Vec<u32>, String> {
    if v.is_undefined() || v.is_null() {
        return Ok(Vec::new());
    }
    require_array(v, "indices")?;
    let len = checked_array_length(v, "indices")?;
    budget.charge_node()?;
    budget.ensure_nodes(len as usize)?;
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..len {
        budget.charge_node()?;
        let raw = checked_array_get(v, i, "indices")?;
        let Some(index) = raw.as_f64() else {
            return Err(
                "TypeError: indices must contain only finite unsigned 32-bit integers".into(),
            );
        };
        if !index.is_finite() || index < 0.0 || index > u32::MAX as f64 || index.fract() != 0.0 {
            return Err(
                "TypeError: indices must contain only finite unsigned 32-bit integers".into(),
            );
        }
        out.push(index as u32);
    }
    Ok(out)
}

/// How deep [`from_js`] will follow a host object graph. Matches the engine's
/// own walk limit; a host object deeper than this is not script state.
const MAX_DEPTH: usize = 64;

fn to_js(v: &HostValue) -> Result<JsValue, String> {
    let mut budget = HostValueBudget::default();
    to_js_bounded(v, &mut budget)
}

fn scope_name(scope: SymbolScope) -> &'static str {
    match scope {
        SymbolScope::Function => "function",
        SymbolScope::Variable => "variable",
    }
}

/// Slot metadata has a fixed shape. Encode it from borrowed symbols,
/// charging the same nodes and strings as the general host-value walk.
fn symbol_slots_json(syms: &[Symbol], budget: &mut HostValueBudget) -> Result<String, String> {
    use std::fmt::Write;
    budget.charge_node()?;
    budget.ensure_nodes(syms.len())?;
    let mut out = String::with_capacity(2 + 40 * syms.len());
    out.push('{');
    for (i, s) in syms.iter().enumerate() {
        let scope = scope_name(s.scope);
        budget.charge_string(&s.name)?;
        budget.charge_node()?;
        budget.ensure_nodes(2)?;
        budget.charge_string("index")?;
        budget.charge_node()?;
        budget.charge_string("scope")?;
        budget.charge_node()?;
        budget.charge_string(scope)?;
        if i != 0 {
            out.push(',');
        }
        write_json_string(&s.name, &mut out);
        let _ = write!(out, ":{{\"index\":{},\"scope\":\"{}\"}}", s.index, scope);
    }
    out.push('}');
    Ok(out)
}

fn symbol_slots_to_js(syms: &[Symbol]) -> Result<JsValue, String> {
    let text = symbol_slots_json(syms, &mut HostValueBudget::default())?;
    if syms.len() >= 2 {
        if let Ok(value) = js_sys::JSON::parse(&text) {
            return Ok(value);
        }
    }
    // Match to_js_inner's small-object and failed-parse fallback. The
    // complete conversion has already passed the shared budget above.
    let out = js_sys::Object::new();
    for s in syms {
        let value = to_js(&HostValue::Object(vec![
            ("index".into(), HostValue::Number(s.index as f64)),
            ("scope".into(), HostValue::String(scope_name(s.scope).into())),
        ]))?;
        define_own(&out, &s.name, &value)?;
    }
    if !syms.is_empty() {
        release_data_descriptor();
    }
    Ok(out.into())
}

#[cfg(test)]
#[test]
fn slot_metadata_matches_host_value_encoding_and_limits() {
    let syms = [
        Symbol { name: "__proto__".into(), index: 0, scope: SymbolScope::Function },
        Symbol { name: "x\"\\\nλ".into(), index: u32::MAX, scope: SymbolScope::Variable },
    ];
    let expected = HostValue::Object(syms.iter().map(|s| {
        (s.name.clone(), HostValue::Object(vec![
            ("index".into(), HostValue::Number(s.index as f64)),
            ("scope".into(), HostValue::String(scope_name(s.scope).into())),
        ]))
    }).collect());
    let mut text = String::new();
    let mut budget = HostValueBudget::default();
    assert!(write_json(&expected, &mut text, &mut budget));
    let nodes = budget.nodes_used();
    let bytes = budget.string_bytes_used();
    let mut exact = HostValueBudget::new(nodes, bytes);
    assert_eq!(symbol_slots_json(&syms, &mut exact).unwrap(), text);
    assert_eq!(exact.nodes_used(), nodes);
    assert_eq!(exact.string_bytes_used(), bytes);
    assert!(symbol_slots_json(&syms, &mut HostValueBudget::new(nodes - 1, bytes)).is_err());
    assert!(symbol_slots_json(&syms, &mut HostValueBudget::new(nodes, bytes - 1)).is_err());
}

/// Append `v` to `out` as JSON, charging `budget` exactly as
/// [`to_js_bounded`] would, node for node and byte for byte. `false` -- with
/// `out` and `budget` then part-written -- for a value JSON cannot carry
/// exactly (`undefined`, a number it has no spelling for, a lone surrogate, a
/// `Float32Array`) or one the budget refuses, which the conversion then
/// reports.
///
/// What it can carry crosses the boundary once, for `JSON.parse` to build:
/// the same plain arrays and objects, each property an own data property as
/// `define_own` makes it. Built property by property, a read of an app's
/// state was a few crossings per property (every name and number made on
/// the other side, then each property defined), thousands a read; a host
/// mirroring the state every tick (softn.com's) spent most of its time there.
fn write_json(v: &HostValue, out: &mut String, budget: &mut HostValueBudget) -> bool {
    use std::fmt::Write;
    if budget.charge_node().is_err() {
        return false;
    }
    match v {
        HostValue::Undefined | HostValue::Utf16(_) | HostValue::Float32Array(_) => false,
        HostValue::Null | HostValue::Opaque => {
            out.push_str("null");
            true
        }
        HostValue::Bool(b) => {
            out.push_str(if *b { "true" } else { "false" });
            true
        }
        HostValue::Number(n) => {
            if !n.is_finite() {
                return false;
            }
            // Rust's shortest round-tripping digits; JSON.parse reads them
            // back to the same double, -0 included.
            let a = n.abs();
            if a != 0.0 && !(1e-6..1e21).contains(&a) {
                let _ = write!(out, "{n:e}");
            } else {
                let _ = write!(out, "{n}");
            }
            true
        }
        HostValue::String(s) => {
            if budget.charge_string(s).is_err() {
                return false;
            }
            write_json_string(s, out);
            true
        }
        HostValue::Array(items) => {
            if budget.ensure_nodes(items.len()).is_err() {
                return false;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if !write_json(item, out, budget) {
                    return false;
                }
            }
            out.push(']');
            true
        }
        HostValue::Object(pairs) => {
            if budget.ensure_nodes(pairs.len()).is_err() {
                return false;
            }
            out.push('{');
            for (i, (k, val)) in pairs.iter().enumerate() {
                if budget.charge_string(k).is_err() {
                    return false;
                }
                if i > 0 {
                    out.push(',');
                }
                write_json_string(k, out);
                out.push(':');
                if !write_json(val, out, budget) {
                    return false;
                }
            }
            out.push('}');
            true
        }
    }
}

/// `s` as a JSON string literal.
fn write_json_string(s: &str, out: &mut String) {
    use std::fmt::Write;
    out.push('"');
    let bytes = s.as_bytes();
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b < 0x20 || b == b'"' || b == b'\\' {
            if start < i {
                out.push_str(&s[start..i]);
            }
            match b {
                b'"' => out.push_str("\\\""),
                b'\\' => out.push_str("\\\\"),
                _ => {
                    let _ = write!(out, "\\u{:04x}", b);
                }
            }
            start = i + 1;
        }
    }
    if start < bytes.len() {
        out.push_str(&s[start..]);
    }
    out.push('"');
}

/// Build the largest console prefix that fits one host-value conversion.
/// The returned count is committed only after `to_js` succeeds, so a failed
/// conversion cannot erase output. A large backlog is paginated across calls.
fn console_output_prefix(
    snapshot: &[(ConsoleStream, String)],
    tagged: bool,
) -> Result<(HostValue, usize), String> {
    console_output_prefix_with_budget(snapshot, tagged, HostValueBudget::default())
}

fn console_output_prefix_with_budget(
    snapshot: &[(ConsoleStream, String)],
    tagged: bool,
    mut budget: HostValueBudget,
) -> Result<(HostValue, usize), String> {
    budget.charge_node()?; // outer array
    let mut values = Vec::new();
    for (stream, line) in snapshot {
        let mut next = budget.clone();
        let candidate = (|| -> Result<HostValue, String> {
            if !tagged {
                next.charge_node()?;
                next.charge_string(line)?;
                return Ok(HostValue::String(line.clone()));
            }
            let stream = match stream {
                ConsoleStream::Stdout => "stdout",
                ConsoleStream::Stderr => "stderr",
            };
            next.charge_node()?; // record object
            next.charge_string("stream")?;
            next.charge_node()?;
            next.charge_string(stream)?;
            next.charge_string("text")?;
            next.charge_node()?;
            next.charge_string(line)?;
            Ok(HostValue::Object(vec![
                ("stream".into(), HostValue::String(stream.into())),
                ("text".into(), HostValue::String(line.clone())),
            ]))
        })();
        let value = match candidate {
            Ok(value) => value,
            Err(_) if !values.is_empty() => break,
            Err(error) => return Err(error),
        };
        budget = next;
        values.push(value);
    }
    let count = values.len();
    Ok((HostValue::Array(values), count))
}

#[cfg(test)]
mod console_transport_tests {
    use super::*;

    #[test]
    fn tagged_console_is_split_at_the_conversion_budget() {
        let records = vec![
            (ConsoleStream::Stdout, "one".to_string()),
            (ConsoleStream::Stderr, "two".to_string()),
            (ConsoleStream::Stdout, "three".to_string()),
        ];
        // Outer array + two (object, stream string, text string) records.
        let (_, count) =
            console_output_prefix_with_budget(&records, true, HostValueBudget::new(7, 1024))
                .expect("a bounded prefix fits");
        assert_eq!(count, 2);
    }

    #[test]
    fn a_first_record_that_cannot_cross_is_an_error() {
        let records = vec![(ConsoleStream::Stdout, "one".to_string())];
        assert!(console_output_prefix_with_budget(
            &records,
            true,
            HostValueBudget::new(3, 1024),
        )
        .is_err());
    }
}

fn to_js_bounded(v: &HostValue, budget: &mut HostValueBudget) -> Result<JsValue, String> {
    to_js_inner(v, 0, budget)
}

fn to_js_inner(v: &HostValue, depth: usize, budget: &mut HostValueBudget) -> Result<JsValue, String> {
    if depth <= 1
        && matches!(
            v,
            HostValue::Array(items) if items.len() >= 4
        )
        || (depth <= 1
            && matches!(
                v,
                HostValue::Object(pairs) if pairs.len() >= 2
            ))
    {
        let mut try_budget = budget.clone();
        let mut text = String::new();
        if write_json(v, &mut text, &mut try_budget) {
            if let Ok(parsed) = js_sys::JSON::parse(&text) {
                *budget = try_budget;
                return Ok(parsed);
            }
        }
    }
    budget.charge_node()?;
    match v {
        HostValue::Undefined => Ok(JsValue::UNDEFINED),
        // A function/class/Map/Date reads as null, which the host treats as
        // "not syncable" — matching what it does for its own non-serializables.
        HostValue::Null | HostValue::Opaque => Ok(JsValue::NULL),
        HostValue::Bool(b) => Ok(JsValue::from_bool(*b)),
        HostValue::Number(n) => Ok(JsValue::from_f64(*n)),
        HostValue::String(s) => {
            budget.charge_string(s)?;
            Ok(host_string(s))
        }
        // A guest string holding a lone surrogate: rebuilt from its exact
        // code units, so the host sees the string the guest has (the
        // 11 September 2026 audit's ZIPP-11).
        HostValue::Utf16(units) => {
            budget.charge_string_bytes(units.len().saturating_mul(3))?;
            Ok(utf16_units_to_js_string(units).into())
        }
        // Tensor storage crosses as its bytes, not one JS number per element.
        HostValue::Float32Array(values) => {
            budget.charge_string_bytes(values.len().saturating_mul(4))?;
            Ok(js_sys::Float32Array::from(values.as_slice()).into())
        }
        HostValue::Array(items) => {
            budget.ensure_nodes(items.len())?;
            let a = js_sys::Array::new_with_length(items.len() as u32);
            for (i, it) in items.iter().enumerate() {
                a.set(i as u32, to_js_inner(it, depth + 1, budget)?);
            }
            Ok(a.into())
        }
        HostValue::Object(pairs) => {
            budget.ensure_nodes(pairs.len())?;
            let o = js_sys::Object::new();
            for (k, val) in pairs {
                budget.charge_string(k)?;
                let value = to_js_inner(val, depth + 1, budget)?;
                define_own(&o, k, &value)?;
            }
            if !pairs.is_empty() {
                release_data_descriptor();
            }
            Ok(o.into())
        }
    }
}

/// `String.fromCharCode` takes its code units as ARGUMENTS, and every JS
/// engine caps an argument list (Node refused 200,000; the browsers differ).
/// One call per this many units stays far under all of them; a guest string
/// is bounded at 1,048,576 WTF-8 bytes, so the longest string is a few
/// hundred calls, each a rope concatenation.
const FROM_CHAR_CODE_CHUNK_UNITS: usize = 4096;

/// Rebuild a guest string from its exact UTF-16 code units, lone surrogates
/// included, without one variadic call over the whole string (the
/// 11 September 2026 close audit's ZA-04: the whole-slice call threw the
/// engine's argument-count `RangeError` at 200,000 units, uncaught, well
/// under the transport's byte ceiling). Only `String.fromCharCode` and
/// `String.prototype.concat` are involved: no decoder, so nothing can replace
/// a lone surrogate on the way.
fn utf16_units_to_js_string(units: &[u16]) -> js_sys::JsString {
    let mut chunks = units.chunks(FROM_CHAR_CODE_CHUNK_UNITS);
    let mut out = js_sys::JsString::from_char_code(chunks.next().unwrap_or(&[]));
    for chunk in chunks {
        out = out.concat(&js_sys::JsString::from_char_code(chunk));
    }
    out
}

thread_local! {
    /// `define_own`'s descriptor, `{value, writable: true, enumerable: true,
    /// configurable: true}`, with its `"value"` key: made once, then only its
    /// value changes. Its fields are its own properties from the start, so
    /// setting `value` again never reaches a setter on `Object.prototype`.
    static DATA_DESCRIPTOR: std::cell::OnceCell<(js_sys::Object, JsValue)> =
        const { std::cell::OnceCell::new() };
    /// Short strings already made on the host side (`host_string`).
    static HOST_STRINGS: RefCell<std::collections::HashMap<Box<str>, JsValue>> =
        RefCell::new(std::collections::HashMap::new());
    /// Cached `"length"` property key for [`checked_array_length`].
    static LENGTH_KEY: std::cell::OnceCell<JsValue> = const { std::cell::OnceCell::new() };
}

/// Strings at most this long are kept once made (`host_string`), and at most
/// this many of them: property names and the short values (a kind, a state)
/// a UI's state repeats in every element of every read.
const HOST_STRING_MAX_BYTES: usize = 32;
const HOST_STRING_MAX_COUNT: usize = 4096;

/// `s` as a host string. Each one made is a crossing of the wasm boundary
/// (the bytes decoded on the other side); a short one is made once and given
/// again, which a host cannot tell apart, strings being values.
fn host_string(s: &str) -> JsValue {
    if s.len() > HOST_STRING_MAX_BYTES {
        return JsValue::from_str(s);
    }
    HOST_STRINGS.with(|kept| {
        if let Some(v) = kept.borrow().get(s) {
            return v.clone();
        }
        let v = JsValue::from_str(s);
        let mut kept = kept.borrow_mut();
        if kept.len() < HOST_STRING_MAX_COUNT {
            kept.insert(s.into(), v.clone());
        }
        v
    })
}

fn data_descriptor() -> Result<(js_sys::Object, JsValue), String> {
    let descriptor = js_sys::Object::new();
    for (name, value) in [
        ("value", JsValue::UNDEFINED),
        ("writable", JsValue::TRUE),
        ("enumerable", JsValue::TRUE),
        ("configurable", JsValue::TRUE),
    ] {
        match js_sys::Reflect::set(&descriptor, &JsValue::from_str(name), &value) {
            Ok(true) => {}
            _ => return Err("zipp: failed to construct a host object".into()),
        }
    }
    Ok((descriptor, JsValue::from_str("value")))
}

/// Define an ordinary enumerable data property without invoking the legacy
/// `__proto__` setter inherited from `Object.prototype`.
///
/// Through the one descriptor (`DATA_DESCRIPTOR`) and the kept key strings
/// (`host_string`): a descriptor made for each property was eleven crossings
/// of the wasm boundary per property a read copied out -- the object, each
/// field's name made and set, the key, the definition -- where two do. A
/// host mirroring an app's state (softn.com's, every tick) copies thousands
/// of properties a read.
fn define_own(target: &js_sys::Object, key: &str, value: &JsValue) -> Result<(), String> {
    const FAILED: &str = "zipp: failed to construct a host object";
    DATA_DESCRIPTOR.with(|cell| {
        if cell.get().is_none() {
            let _ = cell.set(data_descriptor()?);
        }
        let (descriptor, value_key) = cell.get().ok_or(FAILED)?;
        match js_sys::Reflect::set(descriptor, value_key, value) {
            Ok(true) => {}
            _ => return Err(FAILED.into()),
        }
        match js_sys::Reflect::define_property(target, &host_string(key), descriptor) {
            Ok(true) => Ok(()),
            _ => Err(FAILED.into()),
        }
    })
}

/// Let `define_own`'s descriptor stop holding the last value it defined, once
/// an object has all its properties: the descriptor lives as long as the
/// module, and would otherwise keep that value alive.
fn release_data_descriptor() {
    DATA_DESCRIPTOR.with(|cell| {
        if let Some((descriptor, value_key)) = cell.get() {
            let _ = js_sys::Reflect::set(descriptor, value_key, &JsValue::UNDEFINED);
        }
    });
}

fn from_js(v: &JsValue) -> Result<HostValue, String> {
    let mut budget = HostValueBudget::default();
    let mut seen: Option<js_sys::WeakSet<js_sys::Object>> = None;
    from_js_bounded(v, &mut seen, &mut budget)
}

// The root is already borrowed for the traversal. Remember it directly
// and allocate a WeakSet only on entry to a nested container. Primitive
// argument lists therefore need no host-side cycle tracker.
fn from_js_bounded(
    v: &JsValue,
    seen: &mut Option<js_sys::WeakSet<js_sys::Object>>,
    budget: &mut HostValueBudget,
) -> Result<HostValue, String> {
    from_js_inner(v, v, 0, seen, budget)
}

fn from_js_inner(
    root: &JsValue,
    v: &JsValue,
    depth: usize,
    seen: &mut Option<js_sys::WeakSet<js_sys::Object>>,
    budget: &mut HostValueBudget,
) -> Result<HostValue, String> {
    budget.charge_node()?;
    if v.is_undefined() {
        return Ok(HostValue::Undefined);
    }
    if v.is_null() {
        return Ok(HostValue::Null);
    }
    if let Some(b) = v.as_bool() {
        return Ok(HostValue::Bool(b));
    }
    if let Some(n) = v.as_f64() {
        return Ok(HostValue::Number(n));
    }
    if v.is_string() {
        let value: &js_sys::JsString = v.unchecked_ref();
        budget.ensure_string_units(value.length() as usize)?;
        let s = v.as_string().unwrap_or_default();
        // wasm-bindgen's text decoding replaces a lone surrogate with U+FFFD.
        // A replacement character in the result is the only sign, so only
        // then re-read the exact code units (a string that genuinely holds
        // U+FFFD costs one extra pass and comes back as itself).
        if s.contains('\u{FFFD}') {
            let units: Vec<u16> = value.iter().collect();
            if String::from_utf16(&units).is_err() {
                budget.charge_string_bytes(units.len().saturating_mul(3))?;
                return Ok(HostValue::Utf16(units));
            }
        }
        budget.charge_string(&s)?;
        return Ok(HostValue::String(s));
    }
    if depth >= MAX_DEPTH {
        return Ok(HostValue::Null);
    }
    // Before the object walk, which would read a Float32Array as an object
    // of index keys. `isView` is an internal-slot test (a Proxy is never a
    // view) and the instanceof shim catches; the copy goes through a
    // catching constructor, because a view over a detached or shrunk buffer
    // throws. The claimed length is charged before the copy exists, and any
    // excess the copy turns out to have after it.
    if js_sys::ArrayBuffer::is_view(v) && v.is_instance_of::<js_sys::Float32Array>() {
        let claimed = checked_array_length(v, "host Float32Array")? as usize;
        budget.charge_string_bytes(claimed.saturating_mul(4))?;
        let copy: js_sys::Float32Array = Float32ArrayCopy::new(v)
            .map_err(|_| inspection_error("host Float32Array"))?
            .unchecked_into();
        let len = copy.length() as usize;
        if len > claimed {
            budget.charge_string_bytes((len - claimed).saturating_mul(4))?;
        }
        return Ok(HostValue::Float32Array(copy.to_vec()));
    }
    let array = checked_is_array(v, "host value")?;
    if !array && (v.is_function() || !v.is_object()) {
        return Ok(HostValue::Opaque);
    }
    let object = v.unchecked_ref::<js_sys::Object>();
    if depth == 0 {
        if let Some(set) = seen.as_ref() {
            set.add(object);
        }
    } else {
        let set = seen.get_or_insert_with(|| {
            let stack = js_sys::WeakSet::<js_sys::Object>::new_typed();
            stack.add(root.unchecked_ref());
            stack
        });
        if set.has(object) {
            return Ok(HostValue::Null);
        }
        set.add(object);
    }
    let result = (|| {
        if array {
            let len = checked_array_length(v, "host array")?;
            budget.ensure_nodes(len as usize)?;
            let mut items = Vec::with_capacity(len as usize);
            for i in 0..len {
                let value = checked_array_get(v, i, "host array")?;
                items.push(from_js_inner(root, &value, depth + 1, seen, budget)?);
            }
            Ok(HostValue::Array(items))
        } else {
            let keys: JsValue = try_object_keys(v)
                .map_err(|_| inspection_error("host object"))?
                .into();
            require_array(&keys, "host object keys")?;
            let key_count = checked_array_length(&keys, "host object keys")?;
            budget.ensure_nodes(key_count as usize)?;
            let mut pairs = Vec::with_capacity(key_count as usize);
            for i in 0..key_count {
                let k = checked_array_get(&keys, i, "host object keys")?;
                if !k.is_string() {
                    return Err(inspection_error("host object keys"));
                }
                let key: &js_sys::JsString = k.unchecked_ref();
                budget.ensure_string_units(key.length() as usize)?;
                let Some(name) = k.as_string() else { continue };
                // Keys cross as Rust strings, which cannot hold a lone
                // surrogate: decoding would turn `"\uD800"` and `"\uDC00"`
                // into one U+FFFD key and silently drop a value. Refuse it.
                if name.contains('\u{FFFD}')
                    && String::from_utf16(&key.iter().collect::<Vec<u16>>()).is_err()
                {
                    return Err(
                        "TypeError: a host object key with a lone surrogate cannot cross".into(),
                    );
                }
                budget.charge_string(&name)?;
                let val = js_sys::Reflect::get(&object, &k)
                    .map_err(|_| inspection_error("host object property"))?;
                // A method on a host-supplied object is not state; drop it
                // rather than storing a placeholder the script would call.
                if val.is_function() {
                    continue;
                }
                pairs.push((name, from_js_inner(root, &val, depth + 1, seen, budget)?));
            }
            Ok(HostValue::Object(pairs))
        }
    })();
    if let Some(set) = seen.as_ref() {
        set.delete(object);
    }
    result
}

#[cfg(test)]
mod tests {
    use zipp_vm::embed::compile_script_with_preamble;
    use super::{
        host_dispatch, is_allowed_sync_host_call,
        parse_accel_identifier, resolve_accel_spec, sync_host_call_arity, Bridges, HostCtx,
        HostValue, GUEST_COMPILE_OPTIONS, MAX_ACCEL_SPEC_BYTES, MAX_ACCEL_SPEC_ENTRIES,
        MAX_ACCEL_SPEC_NAME_BYTES, MAX_SYNC_BRIDGE_ARGS, MAX_SYNC_BRIDGE_BYTES, PREAMBLE,
        PREAMBLE_BINDINGS, PREAMBLE_HOST_CALL_PENDING_MAX, PREAMBLE_HOST_CALL_QUEUE_MAX,
        PREAMBLE_HOST_CALL_REQUEST_MAX_UNITS,
    };
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::rc::Rc;
    use zipp_vm::embed::compile_script;

    #[test]
    fn preamble_binding_manifest_matches_the_compiler() {
        let state = compile_script(PREAMBLE).expect("embedded preamble must compile");
        let actual: HashSet<String> = state
            .symbols()
            .into_iter()
            .map(|symbol| symbol.name)
            .collect();
        let expected: HashSet<String> = PREAMBLE_BINDINGS
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        assert_eq!(
            PREAMBLE_BINDINGS.len(),
            expected.len(),
            "preamble manifest contains a duplicate"
        );
        assert_eq!(
            actual, expected,
            "update PREAMBLE_BINDINGS with preamble.js"
        );
    }

    /// The guest's `"use strict"` must survive being placed after the
    /// preamble, and the preamble must run identically under it.
    #[test]
    fn guest_directive_prologue_survives_the_preamble() {
        let strict_undeclared = compile_script_with_preamble(
            PREAMBLE,
            "\"use strict\"; auditUndeclared = 1;",
            &GUEST_COMPILE_OPTIONS,
        )
        .expect("compiles")
        .run_init()
        .expect_err("strict code may not assign an undeclared name");
        assert!(
            strict_undeclared.contains("ReferenceError"),
            "{strict_undeclared}"
        );

        let mut sloppy =
            compile_script_with_preamble(PREAMBLE, "auditUndeclared = 1;", &GUEST_COMPILE_OPTIONS)
                .expect("compiles");
        sloppy
            .run_init()
            .expect("sloppy code still creates the global");

        let early = match compile_script_with_preamble(
            PREAMBLE,
            "\"use strict\"; function auditDuplicate(a, a) { return a; }",
            &GUEST_COMPILE_OPTIONS,
        ) {
            Err(error) => error,
            Ok(_) => panic!("duplicate parameters are a strict early error"),
        };
        assert!(early.contains("SyntaxError"), "{early}");

        for (source, expected) in [
            (
                "\"use strict\"; function auditThis() { return this === undefined; }",
                true,
            ),
            ("function auditThis() { return this === undefined; }", false),
            // Escaped text is not a Use Strict Directive.
            (
                "\"use\\x20strict\"; function auditThis() { return this === undefined; }",
                false,
            ),
            // A string followed by an operator is an expression, not a directive.
            (
                "\"use strict\" + 1; function auditThis() { return this === undefined; }",
                false,
            ),
            // Comments, a BOM and a hashbang ahead of the prologue are skipped.
            (
                "// leading comment\n/* block */ \"use strict\"; function auditThis() { return this === undefined; }",
                true,
            ),
            (
                "\u{feff}\"use strict\"; function auditThis() { return this === undefined; }",
                true,
            ),
            (
                "#!/usr/bin/env zipp\n\"use strict\"; function auditThis() { return this === undefined; }",
                true,
            ),
        ] {
            let mut st = compile_script_with_preamble(PREAMBLE, source, &GUEST_COMPILE_OPTIONS)
                .expect("compiles");
            st.run_init().expect("initializes");
            let slot = st
                .symbols()
                .into_iter()
                .find(|s| s.name == "auditThis")
                .expect("guest function has a slot")
                .index;
            assert_eq!(
                st.call_slot(slot, &[]),
                Ok(HostValue::Bool(expected)),
                "{source:?}"
            );
            // Preamble helpers keep working under either mode.
            let peek = st
                .symbols()
                .into_iter()
                .find(|s| s.name == "__zPeekHostCalls")
                .expect("preamble helper has a slot")
                .index;
            assert_eq!(
                st.call_slot(peek, &[HostValue::Number(16.0)]),
                Ok(HostValue::Array(Vec::new()))
            );
        }
    }

    #[test]
    fn preamble_queue_bounds_match_the_profile_constants() {
        for (name, value) in [
            ("__zHostQueueMax", PREAMBLE_HOST_CALL_QUEUE_MAX),
            ("__zHostPendingMax", PREAMBLE_HOST_CALL_PENDING_MAX),
            (
                "__zHostRequestMaxUnits",
                PREAMBLE_HOST_CALL_REQUEST_MAX_UNITS,
            ),
        ] {
            let needle = format!("var {name} = {value};");
            assert!(
                PREAMBLE.contains(&needle),
                "preamble.js does not declare `{needle}`"
            );
        }
    }

    /// A mock accelerator context that records every region request. The
    /// engine's own implementation pins as a transaction; what this pins is
    /// what `resolve_accel_spec` asked for, which must be nothing for a spec
    /// with any invalid entry.
    struct MockCtx {
        regions: Vec<String>,
        calls: usize,
        bad: &'static str,
    }
    impl HostCtx for MockCtx {
        fn typed_array_region(&mut self, name: &str) -> Result<(usize, usize, u8), String> {
            self.typed_array_regions(&[name]).map(|r| r[0])
        }
        fn typed_array_regions(
            &mut self,
            names: &[&str],
        ) -> Result<Vec<(usize, usize, u8)>, String> {
            self.calls += 1;
            if names.iter().any(|n| *n == self.bad) {
                return Err(format!("TypeError: {} is not a typed array", self.bad));
            }
            self.regions.extend(names.iter().map(|n| (*n).to_owned()));
            Ok(names
                .iter()
                .enumerate()
                .map(|(i, _)| (4096 + i * 64, 16, 5))
                .collect())
        }
        fn call_global_numbers(&mut self, _name: &str, _args: &[f64]) -> Result<f64, String> {
            unreachable!("not used by spec resolution")
        }
    }
    fn mock() -> MockCtx {
        MockCtx {
            regions: Vec::new(),
            calls: 0,
            bad: "notAnArray",
        }
    }

    #[test]
    fn accel_spec_is_validated_completely_before_any_region_is_resolved() {
        // A valid region ahead of an invalid entry: nothing is resolved.
        for spec in [
            "a=g:buf,b=r:1:2:3",
            "a=g:buf,b=nope",
            "a=g:buf,a=g:buf",
            "a=g:buf,b=a:1.5",
            "a=g:buf,b=a:99999999999999999999",
            "a=g:buf,b=n:NaN",
            "a=g:buf,b=n:Infinity",
            "a=g:buf,1b=t",
            "a=g:buf,b=g:not an identifier",
            "a=g:buf,b",
        ] {
            let mut ctx = mock();
            assert!(
                resolve_accel_spec(&mut ctx, spec).is_err(),
                "{spec} accepted"
            );
            assert_eq!(ctx.calls, 0, "{spec} reached the region resolver");
            assert!(ctx.regions.is_empty(), "{spec} pinned {:?}", ctx.regions);
        }
        // A later region that fails to resolve pins nothing either: the
        // batch is one transaction.
        let mut ctx = mock();
        assert!(resolve_accel_spec(&mut ctx, "a=g:buf,b=g:notAnArray").is_err());
        assert_eq!(ctx.calls, 1);
        assert!(ctx.regions.is_empty());

        // Too many entries, too long a name, too long a spec: refused before
        // parsing gets far, and the duplicate check is a set rather than a
        // scan.
        let many: Vec<String> = (0..=MAX_ACCEL_SPEC_ENTRIES)
            .map(|i| format!("n{i}=t"))
            .collect();
        let mut ctx = mock();
        assert!(resolve_accel_spec(&mut ctx, &many.join(","))
            .unwrap_err()
            .contains("entry limit"));
        let long_name = format!("{}=t", "x".repeat(MAX_ACCEL_SPEC_NAME_BYTES + 1));
        assert!(resolve_accel_spec(&mut ctx, &long_name).is_err());
        let huge = format!("a=n:{}", "1".repeat(MAX_ACCEL_SPEC_BYTES));
        assert!(resolve_accel_spec(&mut ctx, &huge)
            .unwrap_err()
            .contains("byte limit"));
        assert_eq!(ctx.calls, 0);

        // The valid grammar still resolves, every region in one call, in
        // entry order, with the verbatim entries forwarded exactly.
        let mut ctx = mock();
        let out = resolve_accel_spec(&mut ctx, "a=g:buf,f=c:step,k=a:7,x=n:-2.5e3,tr=t,b=g:other")
            .expect("valid spec");
        assert_eq!(
            out,
            "a=r:4096:16:5,f=c:step,k=a:7,x=n:-2.5e3,tr=t,b=r:4160:16:5"
        );
        assert_eq!(ctx.calls, 1);
        assert_eq!(ctx.regions, ["buf", "other"]);
        assert_eq!(resolve_accel_spec(&mut mock(), "").expect("empty"), "");
    }

    #[test]
    fn accel_identifiers_are_integral_and_in_range() {
        for ok in ["0", "7", " 42 ", "9007199254740991"] {
            assert!(parse_accel_identifier("accel.run", ok).is_ok(), "{ok:?}");
        }
        for bad in [
            "1.5",
            "-1",
            "NaN",
            "Infinity",
            "1e400",
            "9007199254740992",
            "9007199254740993",
            "",
            "x",
        ] {
            assert!(parse_accel_identifier("accel.run", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn synchronous_host_call_allowlist_is_exact() {
        for (kind, arity) in [
            ("db.query", 2),
            ("db.get", 2),
            ("db.create", 2),
            ("db.update", 2),
            ("db.delete", 1),
            ("db.hardDelete", 2),
            ("db.startSync", 1),
            ("db.stopSync", 1),
            ("db.getSyncStatus", 1),
            ("db.getSavedSyncRoom", 0),
            ("ls.getItem", 1),
            ("ls.setItem", 2),
            ("ls.removeItem", 1),
            ("ls.clear", 0),
            ("nav.clipboardWrite", 1),
            ("nav.clipboardRead", 0),
            ("accel.compile", 2),
            ("accel.make", 2),
            ("accel.run", 2),
            ("accel.install", 2),
            ("accel.state", 1),
        ] {
            assert!(
                is_allowed_sync_host_call(kind),
                "documented kind rejected: {kind}"
            );
            assert_eq!(sync_host_call_arity(kind), Some(arity), "wrong arity");
        }

        for kind in [
            "app.fs.read",
            "app.net.fetch",
            "app.x",
            "app.v2.do_thing",
            "app.a-b",
        ] {
            assert!(is_allowed_sync_host_call(kind), "app kind rejected: {kind}");
            assert_eq!(sync_host_call_arity(kind), None, "app kinds have no fixed arity");
        }

        for kind in [
            "app.",
            "app",
            "app.Fs.read",
            "app.fs read",
            "app.__proto__",
            "app.fs..read",
            "app.fs.",
            "app.1fs",
            "app.fs/read",
            "APP.fs",
            "app.x\u{0}",
            &format!("app.{}", "a".repeat(64)),
            "db.secret",
            "db.__proto__",
            "db.query.extra",
            "db.query ",
            "DB.query",
            "ls.key",
            "nav.share",
            "nav.clipboard",
            "",
        ] {
            assert!(
                !is_allowed_sync_host_call(kind),
                "unexpected kind admitted: {kind}"
            );
        }
    }

    #[test]
    fn synchronous_host_call_envelope_is_bounded_before_dispatch() {
        let mut configured = Bridges::default();
        configured.allowed_sync_operations.insert("db.query".into());
        let bridges = Rc::new(RefCell::new(configured));
        let too_many = vec![String::new(); MAX_SYNC_BRIDGE_ARGS + 1];
        let err = host_dispatch(&bridges, "db.query", &too_many).unwrap_err();
        assert!(err.contains("argument limit"), "got {err:?}");

        // Each argument is individually below the envelope ceiling; only their
        // aggregate (including the kind) is too large.
        let part = "x".repeat(MAX_SYNC_BRIDGE_BYTES / 2);
        let too_large = vec![part.clone(), part];
        let err = host_dispatch(&bridges, "db.query", &too_large).unwrap_err();
        assert!(err.contains("arguments exceed"), "got {err:?}");

        let wrong_arity = vec!["collection".into()];
        let err = host_dispatch(&bridges, "db.query", &wrong_arity).unwrap_err();
        assert!(err.contains("requires exactly 2 arguments"), "got {err:?}");
    }

    #[test]
    fn app_host_calls_are_bounded_and_need_their_own_grant() {
        let mut configured = Bridges::default();
        configured.allowed_sync_operations.insert("app.fs.read".into());
        let bridges = Rc::new(RefCell::new(configured));
        // Any argument count within the envelope; the ceilings still hold.
        let too_many = vec![String::new(); MAX_SYNC_BRIDGE_ARGS + 1];
        let err = host_dispatch(&bridges, "app.fs.read", &too_many).unwrap_err();
        assert!(err.contains("argument limit"), "got {err:?}");
        // A granted kind with no bridge installed is refused, not a panic.
        let err = host_dispatch(&bridges, "app.fs.read", &["a".into()]).unwrap_err();
        assert_eq!(err, "Error: authorized host bridge is unavailable");
        // Another app kind is not covered by that grant.
        let err = host_dispatch(&bridges, "app.fs.write", &["a".into()]).unwrap_err();
        assert_eq!(err, "SecurityError: synchronous host capability denied");
        let err = host_dispatch(&bridges, "app.Fs", &[]).unwrap_err();
        assert!(err.contains("unknown host call"), "got {err:?}");
    }

    #[test]
    fn synchronous_host_calls_are_denied_without_an_engine_grant() {
        let bridges = Rc::new(RefCell::new(Bridges::default()));
        let args = vec!["collection".into(), "null".into()];
        let err = host_dispatch(&bridges, "db.query", &args).unwrap_err();
        assert_eq!(err, "SecurityError: synchronous host capability denied");
    }

    #[test]
    fn app_bridge_namespace_validation_is_strict() {
        for ok in ["sql", "fs", "kv-2", "my_db", "a", "a0_b-1"] {
            assert!(super::is_app_namespace(ok), "valid namespace rejected: {ok:?}");
        }
        let too_long = "a".repeat(super::MAX_SYNC_BRIDGE_KIND_BYTES);
        for bad in [
            "",
            "SQL",
            "Sql",
            "sql.query",
            "__proto__",
            "_sql",
            "-sql",
            "1db",
            "a b",
            "sql/query",
            too_long.as_str(),
        ] {
            assert!(!super::is_app_namespace(bad), "invalid namespace admitted: {bad:?}");
        }
    }

    #[test]
    fn active_host_ctx_scopes_step_budget_and_clears_on_exit() {
        struct BudgetCtx {
            remaining: u64,
        }
        impl HostCtx for BudgetCtx {
            fn typed_array_region(&mut self, _: &str) -> Result<(usize, usize, u8), String> {
                Err("unused".into())
            }
            fn call_global_numbers(&mut self, _: &str, _: &[f64]) -> Result<f64, String> {
                Err("unused".into())
            }
            fn steps_remaining(&self) -> u64 {
                self.remaining
            }
            fn charge_steps(&mut self, n: u64) -> Result<(), String> {
                if n > self.remaining {
                    self.remaining = 0;
                    return Err("RangeError: script exceeded its instruction budget".into());
                }
                self.remaining -= n;
                Ok(())
            }
        }
        assert!(super::ACTIVE_HOST_CTX.with(|c| c.get()).is_none());
        let mut ctx = BudgetCtx { remaining: 100 };
        super::with_active_host_ctx(&mut ctx, || {
            let raw = super::ACTIVE_HOST_CTX.with(|c| c.get()).expect("active ctx");
            let active = unsafe { &mut *raw };
            assert_eq!(active.steps_remaining(), 100);
            assert_eq!(active.charge_steps(40), Ok(()));
            assert_eq!(active.steps_remaining(), 60);
            assert!(active.charge_steps(61).is_err());
            assert_eq!(active.steps_remaining(), 0);
        });
        assert!(super::ACTIVE_HOST_CTX.with(|c| c.get()).is_none());
        assert_eq!(ctx.remaining, 0);
    }

    #[cfg(feature = "python")]
    #[test]
    fn python_project_executes_entry_under_non_identifier_path() {
        let vfs = vec![
            (
                "fixtures/with-hyphen/verify.py".to_owned(),
                b"import sys, helper\nprint(42, __name__, __file__, sys.argv[0], helper.TAG)\n"
                    .to_vec(),
            ),
            (
                "fixtures/with-hyphen/helper.py".to_owned(),
                b"TAG = 'sib'\n".to_vec(),
            ),
        ];
        let (entry_mod, entry_file, modules) = super::resolve_python_project_entry(
            "fixtures/with-hyphen/verify.py",
            Vec::new(),
            &vfs,
        )
        .expect("resolves non-identifier entry path");
        assert_eq!(entry_mod, "__main__");
        assert_eq!(
            entry_file.as_deref(),
            Some("fixtures/with-hyphen/verify.py")
        );
        let refs: Vec<(String, &str)> = modules
            .iter()
            .map(|(n, s)| (n.clone(), s.as_str()))
            .collect();
        let mut compiled = zipp_vm::frontend::compile_python_script(
            &entry_mod,
            entry_file.as_deref().unwrap(),
            &refs,
            &vfs,
            &[],
            true,
        )
        .expect("compiles non-identifier entry script");
        compiled.state_mut().run_init().expect("runs entry script");
        assert_eq!(
            compiled.state_mut().take_output(),
            vec!["42 __main__ fixtures/with-hyphen/verify.py fixtures/with-hyphen/verify.py sib"]
        );

        // Single-file exact issue #106 reproduction.
        let vfs_min = vec![(
            "fixtures/with-hyphen/verify.py".to_owned(),
            b"print(42)\n".to_vec(),
        )];
        let (m, ef, mods) = super::resolve_python_project_entry(
            "fixtures/with-hyphen/verify.py",
            Vec::new(),
            &vfs_min,
        )
        .expect("resolves minimal repro");
        let refs_min: Vec<(String, &str)> = mods
            .iter()
            .map(|(n, s)| (n.clone(), s.as_str()))
            .collect();
        let mut compiled_min = zipp_vm::frontend::compile_python_script(
            &m,
            ef.as_deref().unwrap(),
            &refs_min,
            &vfs_min,
            &[],
            true,
        )
        .expect("compiles minimal repro");
        compiled_min
            .state_mut()
            .run_init()
            .expect("runs minimal repro");
        assert_eq!(compiled_min.state_mut().take_output(), vec!["42"]);
    }
}

// Last, so that no line number above depends on it.
#[cfg(zipp_pgo_capture)]
mod pgo_capture;
