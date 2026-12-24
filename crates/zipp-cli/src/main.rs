//! `zipp` — ultra-lean, modular, plugin-extensible polyglot VM CLI.
//!
//! Core binary ships ONLY the ECMAScript ES2025 VM + native JIT + C-ABI plugin
//! loader. Additional languages (`ts`, `py`, `php`, `rs`, `lua`, or any custom
//! language) and runtime capabilities (`node`, `wasm`, `gpu`) load dynamically
//! on demand from `plugins/`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod plugins;
#[path = "../../zipp-sandbox/src/sandbox.rs"]
mod sandbox;

/// mimalloc global allocator with plain-entry fast path for <=8-byte alignment
/// and large-block reporting to the GC.
struct ReportingAlloc;

#[global_allocator]
static GLOBAL: ReportingAlloc = ReportingAlloc;

const PLAIN_ALIGN: usize = 8;

unsafe impl std::alloc::GlobalAlloc for ReportingAlloc {
    #[inline]
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        let p = if layout.align() <= PLAIN_ALIGN {
            unsafe { libmimalloc_sys::mi_malloc(layout.size()) as *mut u8 }
        } else {
            unsafe { mimalloc::MiMalloc.alloc(layout) }
        };
        if layout.size() >= zipp_vm::LARGE_BLOCK_BYTES && !p.is_null() {
            zipp_vm::note_large_block(0, layout.size());
        }
        p
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
        let p = if layout.align() <= PLAIN_ALIGN {
            unsafe { libmimalloc_sys::mi_zalloc(layout.size()) as *mut u8 }
        } else {
            unsafe { mimalloc::MiMalloc.alloc_zeroed(layout) }
        };
        if layout.size() >= zipp_vm::LARGE_BLOCK_BYTES && !p.is_null() {
            zipp_vm::note_large_block(0, layout.size());
        }
        p
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        if layout.size() >= zipp_vm::LARGE_BLOCK_BYTES {
            zipp_vm::note_large_block(layout.size(), 0);
        }
        unsafe { mimalloc::MiMalloc.dealloc(ptr, layout) }
    }

    #[inline]
    unsafe fn realloc(
        &self,
        ptr: *mut u8,
        layout: std::alloc::Layout,
        new_size: usize,
    ) -> *mut u8 {
        let p = if layout.align() <= PLAIN_ALIGN {
            unsafe { libmimalloc_sys::mi_realloc(ptr.cast(), new_size) as *mut u8 }
        } else {
            unsafe { mimalloc::MiMalloc.realloc(ptr, layout, new_size) }
        };
        if (layout.size() >= zipp_vm::LARGE_BLOCK_BYTES || new_size >= zipp_vm::LARGE_BLOCK_BYTES)
            && !p.is_null()
        {
            zipp_vm::note_large_block(layout.size(), new_size);
        }
        p
    }
}

static REQUESTED_EXIT: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
static NODE_RUNTIME_SET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn request_exit(status: u8) {
    let _ = REQUESTED_EXIT.set(status);
}

/// Enable Node.js globals + npm ESM/CJS resolution for file runs (disabled
/// automatically when `ZIPP_NO_NODE=1` or when a Test262 harness is supplied).
pub(crate) fn enable_node_runtime(path: &str, program_args: &[String]) {
    if NODE_RUNTIME_SET.swap(true, std::sync::atomic::Ordering::Relaxed)
        || std::env::var_os("ZIPP_NO_NODE").is_some_and(|v| v != "0")
    {
        return;
    }
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "zipp".into());
    let script = std::path::absolute(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string());
    let mut argv = vec![exe, script];
    argv.extend(program_args.iter().cloned());
    zipp_vm::set_node_runtime(true, argv);
    zipp_vm::set_node_live_output(true);
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    zipp_vm::set_unhandled_rejections_fatal(true);
    zipp_vm::frontend::set_dialect_compiler(plugins::compile_dialect);

    let stats = std::env::var_os("ZIPP_SHAPESTATS").is_some();
    let bstats = std::env::var_os("ZIPP_BUILTINSTATS").is_some();
    let istats = std::env::var_os("ZIPP_INTERPSTATS").is_some();

    #[cfg(windows)]
    let (r, shape) = {
        zipp_vm::set_native_stack_bytes(256 * 1024 * 1024);
        (run(&args), stats.then(zipp_vm::shape_stats))
    };

    #[cfg(not(windows))]
    let (r, shape) = std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(move || {
            zipp_vm::set_native_stack_bytes(256 * 1024 * 1024);
            (run(&args), stats.then(zipp_vm::shape_stats))
        })
        .expect("spawn zipp worker thread")
        .join()
        .expect("zipp worker thread panicked");

    if let Some((n, mx, tot)) = shape {
        eprintln!("[shape] nodes={n} max_fanout={mx} edges={tot}");
    }
    if let Some(line) = zipp_vm::a64_jit_stats() {
        eprintln!("{line}");
    }
    if std::env::var_os("ZIPP_PROF").is_some() {
        let (rows, total) = zipp_vm::prof_stats();
        eprintln!("[prof] {total} samples @200us");
        for (name, n, pct) in &rows {
            eprintln!("[prof] {n:>8}  {pct:>5.1}%  {name}");
        }
    }
    if std::env::var_os("ZIPP_PROF_PC").is_some() {
        let (rows, total) = zipp_vm::prof_pc_stats();
        eprintln!("[profpc] {total} instruction-pointer samples");
        let shown = std::env::var("ZIPP_PROF_PC_ROWS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(25);
        for (name, n, pct) in rows.iter().take(shown) {
            eprintln!("[profpc] {n:>8}  {pct:>5.1}%  {name}");
        }
    }
    if std::env::var_os("ZIPP_GCSTATS").is_some() {
        let (c, r, t, sw, re, slots, live, swept) = zipp_vm::gc_stats();
        eprintln!(
            "[gc] {c} collections  roots {r:.1}ms  trace {t:.1}ms  sweep {sw:.1}ms  retain {re:.1}ms  (total {:.1}ms)",
            r + t + sw + re
        );
        eprintln!("[gc] avg slots/collection {slots}  avg live {live}  total swept {swept}");
        let (minors, majors, mn_ms, mj_ms, swept_young, floated_swept, dirty_peak, peak) =
            zipp_vm::gc_nursery_stats();
        let (budget_last, budget_peak) = zipp_vm::gc_young_budget_stats();
        eprintln!(
            "[gc-nursery] minors {minors} ({mn_ms:.1}ms)  majors {majors} ({mj_ms:.1}ms)  swept-young {swept_young}  dirty peak {dirty_peak} swept-at-major {floated_swept}  peak slots {peak}  budget {budget_last} (peak {budget_peak})"
        );
    }
    if std::env::var_os("ZIPP_RXSTATS").is_some() {
        let (att, pushes, retries, elided, skips) = zipp_vm::rx_stats();
        eprintln!(
            "[rx-bt] attempts={att} pushes={pushes} retries={retries} elided={elided} skips={skips}"
        );
        let (comp, dec_unsup, dec_lim, nat_att, interp_att, bails) = zipp_vm::rx_jit_stats();
        eprintln!(
            "[rx-jit] compiled={comp} dec_unsup={dec_unsup} dec_lim={dec_lim} native_att={nat_att} interp_att={interp_att} bails={bails}"
        );
        let (shits, scands, scaps) = zipp_vm::rx_suffix_start_stats();
        eprintln!("[rx-suffix] lit_hits={shits} cand_starts={scands} cap_fallbacks={scaps}");
        let (compact, mat, mfused, mfall) = zipp_vm::regexp_result_stats();
        eprintln!(
            "[rx-res] compact={compact} materialized={mat} matchall_fused={mfused} matchall_fallback={mfall}"
        );
        let (it, ie, jt, je, gd) = zipp_vm::regexp_call_direct_stats();
        eprintln!("[rx-direct] interp_test={it} interp_exec={ie} jit_test={jt} jit_exec={je} declines={gd}");
        let (im, ir, jm, jr, sgd) = zipp_vm::regexp_string_call_direct_stats();
        eprintln!("[rx-strdirect] interp_ma={im} interp_rep={ir} jit_ma={jm} jit_rep={jr} declines={sgd}");
    }
    if bstats {
        let rows = zipp_vm::builtin_stats();
        let total: u64 = rows.iter().map(|(_, _, c)| *c).sum();
        eprintln!("[builtin] {} distinct pairs, {total} calls", rows.len());
        for (kind, name, calls) in rows.iter().take(30) {
            let pct = if total == 0 {
                0.0
            } else {
                *calls as f64 * 100.0 / total as f64
            };
            eprintln!("[builtin] {calls:>10}  {pct:>5.1}%  {kind}.{name}");
        }
    }
    if istats {
        let rows = zipp_vm::interp_stats();
        let (entries, resumes) = rows
            .iter()
            .fold((0u64, 0u64), |(e, r), row| (e + row.2, r + row.3));
        eprintln!(
            "[interp] {} functions: {entries} entries, {resumes} resumes",
            rows.len()
        );
        for (id, name, e, r) in rows.iter().take(25) {
            let shown = if name.is_empty() {
                "<anonymous>"
            } else {
                name.as_str()
            };
            eprintln!("[interp] {e:>10} entries {r:>10} resumes  fn{id} {shown}");
        }
        for (id, start, resume, runs) in zipp_vm::interp_region_stats().into_iter().take(25) {
            if start == u32::MAX {
                eprintln!("[interp-exit] {runs:>10} whole function exits  fn{id} @ {resume}");
            } else {
                eprintln!("[interp-exit] {runs:>10} region exits  fn{id} @ {start} -> {resume}");
            }
        }
    }

    match r {
        Ok(()) => REQUESTED_EXIT.get().map_or_else(
            || match zipp_vm::node_exit_code() {
                0 => ExitCode::SUCCESS,
                code => ExitCode::from(code as u8),
            },
            |&status| ExitCode::from(status),
        ),
        Err(e) => {
            eprintln!("zipp: {e}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn emit(outcome: zipp_vm::Outcome) -> Result<(), String> {
    for line in &outcome.output {
        println!("{line}");
    }
    for line in &outcome.errput {
        eprintln!("{line}");
    }
    match outcome.error {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

pub(crate) fn code_cache_dir() -> Option<PathBuf> {
    if let Ok(v) = std::env::var("ZIPP_CACHE_DIR") {
        return if v.is_empty() {
            None
        } else {
            Some(PathBuf::from(v))
        };
    }
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(|d| PathBuf::from(d).join("zipp").join("cache"))
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(".cache").join("zipp"))
        })
}

fn run_js_file(path: &str, harness: Option<&str>, pgo_training: bool) -> Result<(), String> {
    if harness.is_none() && !pgo_training {
        // A script or an ES module, as its name, its package or its text says.
        enable_node_runtime(path, &[]);
        zipp_vm::set_code_cache(code_cache_dir());
        return emit(zipp_vm::run_file_as_node(Path::new(path))?);
    }
    let src = std::fs::read_to_string(path).map_err(|e| format!("cannot read '{path}': {e}"))?;
    let base_dir = Path::new(path).parent().map(|p| {
        if p.as_os_str().is_empty() {
            Path::new(".").to_path_buf()
        } else {
            p.to_path_buf()
        }
    });
    match harness {
        None => emit(zipp_vm::run_for_pgo_training(&src, base_dir)?),
        Some(_) if pgo_training => Err("--pgo-training does not accept a harness prelude".into()),
        Some(h) => {
            let hsrc =
                std::fs::read_to_string(h).map_err(|e| format!("cannot read harness '{h}': {e}"))?;
            emit(zipp_vm::run_with_harness(&src, &hsrc, base_dir)?)
        }
    }
}

fn parse_global_plugin_flags(args: &[String]) -> Result<(zipp_plugin_api::PluginPolicy, usize), String> {
    let mut policy = zipp_plugin_api::PluginPolicy::from_env();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--no-plugins" {
            policy.disabled = true;
            i += 1;
        } else if a == "--strict-plugins" {
            policy.set_strict(true);
            i += 1;
        } else if a == "--allow-cwd-plugins" {
            policy.allow_cwd = true;
            i += 1;
        } else if let Some(csv) = a.strip_prefix("--allow-plugins=") {
            policy.allowlist = Some(zipp_plugin_api::loader::parse_allowlist_csv(csv));
            i += 1;
        } else if a == "--allow-plugins" {
            let csv = args
                .get(i + 1)
                .ok_or("usage: --allow-plugins=<id1,id2,...>")?;
            policy.allowlist = Some(zipp_plugin_api::loader::parse_allowlist_csv(csv));
            i += 2;
        } else if let Some(dir) = a.strip_prefix("--plugin-dir=") {
            policy.extra_dirs.push(PathBuf::from(dir));
            i += 1;
        } else if a == "--plugin-dir" {
            let dir = args
                .get(i + 1)
                .ok_or("usage: --plugin-dir=<directory>")?;
            policy.extra_dirs.push(PathBuf::from(dir));
            i += 2;
        } else {
            break;
        }
    }
    Ok((policy, i))
}

fn run(args: &[String]) -> Result<(), String> {
    let (policy, start_idx) = parse_global_plugin_flags(args)?;
    let args = &args[start_idx..];
    plugins::set_dialect_policy(&policy);
    let Some(first) = args.first().map(String::as_str) else {
        print_help();
        return Ok(());
    };
    let rest = &args[1..];

    if let Some(lang) = first.strip_prefix("--lang=") {
        let file = rest
            .first()
            .ok_or("usage: zipp --lang=<name> <file|-> [args...]")?;
        return dispatch_file(Some(lang), file, &rest[1..], &policy);
    }
    if first == "--lang" {
        let lang = rest
            .first()
            .ok_or("usage: zipp --lang <name> <file|-> [args...]")?;
        let file = rest
            .get(1)
            .ok_or("usage: zipp --lang <name> <file|-> [args...]")?;
        return dispatch_file(Some(lang.as_str()), file, &rest[2..], &policy);
    }

    match first {
        "-h" | "--help" | "help" => {
            print_help();
            Ok(())
        }
        "-V" | "--version" => {
            print_version(rest.first().map(String::as_str) == Some("--json"));
            Ok(())
        }
        "plugin" | "plugins" => plugins::handle_plugin_cmd(rest, &policy),
        "sandbox" => sandbox::run(rest),
        "__sandbox-child" => sandbox::run_child(rest),
        "js" | "js-vm" => {
            if rest.first().map(String::as_str) == Some("--sandbox") {
                return sandbox::run(&rest[1..]);
            }
            let mut path = None;
            let mut pgo_training = false;
            let mut idx = 0;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--script-goal" => zipp_vm::set_pure_script_goal(true),
                    "--pgo-training" => pgo_training = true,
                    other => {
                        path = Some(other);
                        idx += 1;
                        break;
                    }
                }
                idx += 1;
            }
            let path = path.ok_or("usage: zipp js [--script-goal] <file.js> [harness.js]")?;
            let harness = rest.get(idx).map(String::as_str);
            run_js_file(path, harness, pgo_training)
        }
        "mjs" => {
            if rest.first().map(String::as_str) == Some("--sandbox") {
                return Err(
                    "sandboxed ES-module entry is not supported; sandbox currently accepts classic scripts only"
                        .into(),
                );
            }
            let path = rest.first().ok_or("usage: zipp mjs <file.mjs> [harness.js]")?;
            let harness = rest.get(1).map(String::as_str);
            if harness.is_some() {
                return emit(zipp_vm::run_module_file(Path::new(path), harness)?);
            }
            run_module(path, &[])
        }
        "bc" => {
            let mut path = None;
            let mut module = false;
            for a in rest {
                match a.as_str() {
                    "--module" => module = true,
                    other => path = Some(other),
                }
            }
            let path = path.ok_or("usage: zipp bc <file.js> [--module]")?;
            let src =
                std::fs::read_to_string(path).map_err(|e| format!("cannot read '{path}': {e}"))?;
            println!("{}", zipp_vm::compile_to_text(&src, module)?);
            Ok(())
        }
        "ast" => {
            let mut path = None;
            let mut module = false;
            for a in rest {
                match a.as_str() {
                    "--module" => module = true,
                    other => path = Some(other),
                }
            }
            let path = path.ok_or("usage: zipp ast <file.js> [--module]")?;
            let src =
                std::fs::read_to_string(path).map_err(|e| format!("cannot read '{path}': {e}"))?;
            println!("{}", zipp_vm::parse_to_text(&src, module)?);
            Ok(())
        }
        "run" => {
            let mut lang: Option<String> = None;
            let mut idx = 0;
            while idx < rest.len() {
                let a = rest[idx].as_str();
                if let Some(v) = a.strip_prefix("--lang=") {
                    lang = Some(v.to_owned());
                    idx += 1;
                } else if a == "--lang" {
                    let v = rest
                        .get(idx + 1)
                        .ok_or("usage: zipp run [--lang=<name>] <file> [args...]")?;
                    lang = Some(v.clone());
                    idx += 2;
                } else {
                    break;
                }
            }
            let file = rest
                .get(idx)
                .ok_or("usage: zipp run [--lang=<name>] <file> [args...]")?;
            let extra = &rest[idx + 1..];
            dispatch_file(lang.as_deref(), file, extra, &policy)
        }
        // `zipp node FILE` is `zipp FILE`: the core runs files as Node does.
        "node" | "nodejs" if rest.first().is_some_and(|a| !a.starts_with('-')) => {
            dispatch_file(None, &rest[0], &rest[1..], &policy)
        }
        // Known language/runtime/accelerator plugin commands — lazily load ONLY the requested plugin!
        "ts" | "typescript" | "py" | "python" | "php" | "rs" | "rust" | "lua" | "node" | "nodejs"
        | "gpu" | "webgpu" => plugins::run_plugin_by_name(first, rest, &policy),
        other => {
            // If `other` is an existing file path, auto-dispatch by extension/shebang.
            let p = Path::new(other);
            if p.is_file() {
                return dispatch_file(None, other, rest, &policy);
            }
            // Otherwise check if an installed third-party language plugin matches `other`!
            if !policy.disabled {
                if let Ok(()) = plugins::run_plugin_by_name(other, rest, &policy) {
                    return Ok(());
                }
            }
            Err(format!(
                "unknown command or file `{other}` (run `zipp --help` or `zipp plugin list`)"
            ))
        }
    }
}

fn run_module(file: &str, extra: &[String]) -> Result<(), String> {
    enable_node_runtime(file, extra);
    emit(zipp_vm::run_module_file_then_exit(Path::new(file))?)
}

fn dispatch_file(
    explicit_lang: Option<&str>,
    file: &str,
    extra: &[String],
    policy: &zipp_plugin_api::PluginPolicy,
) -> Result<(), String> {
    if let Some(lang) = explicit_lang {
        match lang.trim().to_ascii_lowercase().as_str() {
            "js" | "javascript" | "cjs" => {
                enable_node_runtime(file, extra);
                return run_js_file(file, None, false);
            }
            "mjs" | "esm" => return run_module(file, extra),
            _ => return plugins::run_file_with_plugin(Some(lang), Path::new(file), extra, policy),
        }
    }
    let p = Path::new(file);
    match p
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("js" | "cjs") => {
            enable_node_runtime(file, extra);
            run_js_file(file, None, false)
        }
        Some("mjs") => run_module(file, extra),
        _ => plugins::run_file_with_plugin(None, p, extra, policy),
    }
}

/// What a canonical benchmark build (`tools/pgo.sh`) records of its flags, its
/// training and its tools, which that script then checks in the finished
/// binary; empty in any other build.
const PGO_RECORD: [(&str, &str); 19] = [
    ("features", env!("ZIPP_BUILD_FEATURES")),
    ("rustflags_source", env!("ZIPP_BUILD_RUSTFLAGS_SOURCE")),
    ("rustflags", env!("ZIPP_BUILD_RUSTFLAGS")),
    ("pgo_training_recipe_sha256", env!("ZIPP_BUILD_PGO_TRAINING_RECIPE_SHA256")),
    ("pgo_build_recipe_sha256", env!("ZIPP_BUILD_PGO_BUILD_RECIPE_SHA256")),
    ("pgo_build_contract", env!("ZIPP_BUILD_PGO_BUILD_CONTRACT")),
    ("pgo_build_environment_policy", env!("ZIPP_BUILD_PGO_BUILD_ENV_POLICY")),
    ("pgo_build_environment_sha256", env!("ZIPP_BUILD_PGO_BUILD_ENV_SHA256")),
    ("pgo_source_snapshot_sha256", env!("ZIPP_BUILD_PGO_SOURCE_SNAPSHOT_SHA256")),
    ("pgo_cargo_identity", env!("ZIPP_BUILD_PGO_CARGO_IDENTITY")),
    ("pgo_cargo_sha256", env!("ZIPP_BUILD_PGO_CARGO_SHA256")),
    ("pgo_rustc_sha256", env!("ZIPP_BUILD_PGO_RUSTC_SHA256")),
    ("pgo_linker_identity", env!("ZIPP_BUILD_PGO_LINKER_IDENTITY")),
    ("pgo_linker_sha256", env!("ZIPP_BUILD_PGO_LINKER_SHA256")),
    ("pgo_msvc_cl_identity", env!("ZIPP_BUILD_PGO_MSVC_CL_IDENTITY")),
    ("pgo_msvc_cl_sha256", env!("ZIPP_BUILD_PGO_MSVC_CL_SHA256")),
    ("pgo_msvc_lib_identity", env!("ZIPP_BUILD_PGO_MSVC_LIB_IDENTITY")),
    ("pgo_msvc_lib_sha256", env!("ZIPP_BUILD_PGO_MSVC_LIB_SHA256")),
    ("rustc", env!("ZIPP_BUILD_RUSTC")),
];

fn print_version(json: bool) {
    let ver = env!("CARGO_PKG_VERSION");
    let commit = option_env!("ZIPP_BUILD_COMMIT").unwrap_or("unknown");
    let dirty = option_env!("ZIPP_BUILD_DIRTY") == Some("true");
    let diff_digest = option_env!("ZIPP_BUILD_DIFF_DIGEST").unwrap_or("");
    let target = option_env!("ZIPP_BUILD_TARGET").unwrap_or("unknown");
    let profile = option_env!("ZIPP_BUILD_PROFILE").unwrap_or("release");
    let opt = option_env!("ZIPP_BUILD_OPT_LEVEL").unwrap_or("3");
    let rustc = option_env!("ZIPP_BUILD_RUSTC").unwrap_or("unknown");
    let pgo_sha = option_env!("ZIPP_BUILD_PGO_PROFILE_SHA256").unwrap_or("");
    let jit = if cfg!(target_arch = "x86_64") {
        "x86-64 native"
    } else if cfg!(target_arch = "aarch64") && zipp_vm::jit_enabled() {
        "aarch64 native"
    } else {
        "interpreter"
    };
    if json {
        let mut s = format!(
            "{{\"name\":\"zipp\",\"version\":\"{ver}\",\"commit\":\"{commit}\",\"source\":\"{commit}\",\"dirty\":{dirty},\"target\":\"{target}\",\"profile\":\"{profile}\",\"opt_level\":\"{opt}\",\"jit\":\"{jit}\",\"architecture\":\"modular-plugin-vm\""
        );
        if !diff_digest.is_empty() {
            s.push_str(&format!(",\"diff_digest\":\"{diff_digest}\""));
        }
        if !pgo_sha.is_empty() {
            s.push_str(&format!(",\"pgo_profile_sha256\":\"{pgo_sha}\""));
        }
        if !env!("ZIPP_BUILD_PGO_BUILD_CONTRACT").is_empty() {
            for (key, value) in PGO_RECORD {
                let value = value.replace('\\', "\\\\").replace('"', "\\\"");
                s.push_str(&format!(",\"{key}\":\"{value}\""));
            }
        }
        s.push('}');
        println!("{s}");
    } else {
        println!("zipp {ver} (modular plugin VM)");
        println!("commit:    {commit}{}", if dirty { " (dirty)" } else { "" });
        println!("rustc:     {rustc}");
        println!("target:    {target}");
        println!("profile:   {profile} (opt-level {opt})");
        println!("jit:       {jit}");
        println!("plugins:   dynamic C-ABI v{}", zipp_plugin_api::ZIPP_PLUGIN_ABI_VERSION);
        if !pgo_sha.is_empty() {
            println!("pgo profile sha256: {pgo_sha}");
        }
    }
}

fn print_help() {
    println!(
        "zipp {} — lightweight, modular polyglot VM (ES2025 core + dynamic language plugins)\n\
\n\
usage:\n\
  zipp [flags] js  <file.js> [harness]    run a JavaScript script (zero plugin overhead)\n\
  zipp [flags] mjs <file.mjs> [harness]   run an ES module\n\
  zipp [flags] <lang> <file> [args...]    run via language plugin (ts, py, php, rs, lua, ...)\n\
  zipp [flags] gpu [info|probe]           probe native WebGPU accelerator plugin (wgpu)\n\
  zipp [flags] run [--lang=L] <file>      auto-detect language by extension, shebang, or directive\n\
  zipp plugin list                        list discovered language & runtime plugins\n\
  zipp plugin info <name>                 inspect plugin ABI, SHA-256, capabilities, and size\n\
  zipp plugin dirs                        show active plugin search paths\n\
  zipp plugin policy                      inspect active plugin security & discovery policy\n\
  zipp plugin manifest [dir]              generate plugins.sha256 integrity manifest\n\
  zipp sandbox [limits] <file.js>         run untrusted classic JS with resource limits (no JIT, no plugins)\n\
  zipp bc  <file.js> [--module]           compile to register bytecode and print\n\
  zipp ast <file.js> [--module]           parse and print AST\n\
  zipp --version [--json]                 build identity\n\
\n\
plugin security flags:\n\
  --no-plugins                            disable all native plugin discovery & loading\n\
  --strict-plugins                        require verified plugins.sha256 manifest; exe/plugins only\n\
  --allow-plugins=<id1,id2>               only allow listed plugin IDs to load\n\
  --plugin-dir=<dir>                      add an explicit trusted plugin directory\n\
  --allow-cwd-plugins                     opt-in to searching ./plugins in CWD (off by default)\n\
\n\
environment:\n\
  ZIPP_NO_PLUGINS=1                       disable native plugins completely (hard-set in sandbox)\n\
  ZIPP_PLUGIN_STRICT=1                    require plugins.sha256 manifest verification\n\
  ZIPP_ALLOW_PLUGINS=<id1,id2>            comma-separated plugin ID allowlist (empty: none may load)\n\
  ZIPP_PLUGIN_DIR=<dirs>                  extra plugin search directories\n\
  ZIPP_GPU=0                              disable native WebGPU acceleration (force CPU fallback)\n\
  ZIPP_NOJIT=1                            disable native JIT (interpreter only)\n\
  ZIPP_GC_STRESS=1                        collect on every allocation\n\
  ZIPP_CACHE_DIR=<dir>                    bytecode cache directory (empty: disabled)",
        env!("CARGO_PKG_VERSION")
    );
}
