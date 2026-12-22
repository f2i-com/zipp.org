//! `zipp-sandbox` — hardened native runner for untrusted classic scripts.

#![forbid(unsafe_code)]

use std::process::ExitCode;

// The native JIT CLI and this no-JIT executable deliberately share one audited
// supervisor/worker implementation. The separate Cargo workspaces, rather
// than separate source copies, provide the dependency-feature boundary.
#[allow(dead_code)]
mod sandbox;

/// The engine's heap ceiling and collector hear of every large block as it is
/// allocated, as they do in the `zipp` CLI and the WebAssembly modules.
struct EngineReport;

impl zipp_sandbox_alloc::Report for EngineReport {
    #[inline]
    fn note(old_size: usize, new_size: usize) {
        zipp_vm::note_large_block(old_size, new_size);
    }
}

#[global_allocator]
static GLOBAL: zipp_sandbox_alloc::Reporting<mimalloc::MiMalloc, EngineReport> =
    zipp_sandbox_alloc::Reporting::new(mimalloc::MiMalloc);

/// The engine thread's stack. Native builtins can re-enter the VM on the Rust
/// stack, so it is large (and lazily committed), and declared to the engine,
/// which stops recursion before its end.
const ENGINE_STACK_BYTES: usize = 256 * 1024 * 1024;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = std::thread::Builder::new()
        .name("zipp-sandbox-engine".into())
        .stack_size(ENGINE_STACK_BYTES)
        .spawn(move || {
            zipp_vm::set_native_stack_bytes(ENGINE_STACK_BYTES);
            dispatch(&args)
        })
        .expect("spawn zipp-sandbox engine thread")
        .join()
        .expect("zipp-sandbox engine thread panicked");

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("zipp-sandbox: {error}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(args: &[String]) -> Result<(), String> {
    match args.split_first() {
        Some((command, rest)) if command == "__sandbox-child" => sandbox::run_child(rest),
        _ => sandbox::run_standalone(args),
    }
}
