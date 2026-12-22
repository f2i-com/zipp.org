//! Dynamic plugin discovery, security policy enforcement, inspection, and
//! dispatch for `zipp-cli`.
//!
//! Never touched when running plain JavaScript (`zipp js file.js`), keeping JS
//! startup overhead strictly 0.0 ms. Loaded lazily on demand for any plugin
//! language (`ts`, `php`, `rs`, `py`, `lua`, or third-party plugins), for a
//! TypeScript file a JavaScript program imports ([`compile_dialect`]), or via
//! `zipp plugin list/info/policy/manifest`.

use std::path::{Path, PathBuf};
use zipp_plugin_api::abi::{ZippOwnedBuf, ZippPluginKind, ZippSlice, ZippStatus};
use zipp_plugin_api::loader::{generate_manifest_for_dir, PLUGIN_MANIFEST_FILE};
use zipp_plugin_api::{LoadedPlugin, PluginManager, PluginPolicy};

/// Handle `zipp plugin [list|info <name>|dirs|policy|manifest [dir]]`.
pub fn handle_plugin_cmd(args: &[String], policy: &PluginPolicy) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    let mut mgr = PluginManager::with_policy(policy.clone());
    match sub {
        "list" | "ls" => {
            if policy.disabled {
                println!("Native plugins are DISABLED by security policy (--no-plugins / ZIPP_NO_PLUGINS=1).");
                return Ok(());
            }
            let warnings = mgr.discover_all();
            let plugins = mgr.loaded();
            if plugins.is_empty() {
                println!("No ZIPP plugins found.");
                println!("Search directories:");
                for d in mgr.search_dirs() {
                    println!("  {}", d.display());
                }
            } else {
                println!(
                    "{:<14} {:<11} {:<8} {:<20} {:>9}  {}",
                    "ID", "KIND", "VERSION", "EXTENSIONS", "SIZE", "DESCRIPTION"
                );
                println!("{}", "-".repeat(92));
                for p in plugins {
                    let kind = match p.kind() {
                        ZippPluginKind::Language => "language",
                        ZippPluginKind::Runtime => "runtime",
                        ZippPluginKind::Accelerator => "accel",
                    };
                    let exts = p.extensions().join(",");
                    let size_kb = format!("{:.0} KB", p.file_size() as f64 / 1024.0);
                    println!(
                        "{:<14} {:<11} {:<8} {:<20} {:>9}  {}",
                        p.id(),
                        kind,
                        p.version(),
                        if exts.is_empty() { "-" } else { &exts },
                        size_kb,
                        p.description()
                    );
                }
                println!("\n{} plugin(s) discovered.", plugins.len());
            }
            for w in warnings {
                eprintln!("zipp plugin warning: {w}");
            }
            Ok(())
        }
        "info" => {
            let name = args
                .get(1)
                .ok_or("usage: zipp plugin info <id|name>")?;
            let p = mgr.find_by_name(name)?;
            let d = p.descriptor();
            println!("id:          {}", p.id());
            println!("name:        {}", p.display_name());
            println!("version:     {}", p.version());
            println!("abi:         v{} ({}B descriptor)", d.abi_version, d.struct_size);
            println!("kind:        {:?}", p.kind());
            println!("names:       {}", p.names().join(", "));
            println!("extensions:  {}", p.extensions().join(", "));
            println!("description: {}", p.description());
            println!("path:        {}", p.path().display());
            println!("sha256:      {}", p.sha256());
            println!(
                "size:        {} bytes ({:.1} KB)",
                p.file_size(),
                p.file_size() as f64 / 1024.0
            );
            let mut caps = Vec::new();
            if d.compile_to_zbc.is_some() {
                caps.push("compile_to_zbc");
            }
            if d.compile_to_js.is_some() {
                caps.push("compile_to_js");
            }
            if d.attach_vm.is_some() {
                caps.push("attach_vm");
            }
            if d.run_source.is_some() {
                caps.push("run_source");
            }
            if d.run_cli.is_some() {
                caps.push("run_cli");
            }
            println!("hooks:       {}", caps.join(", "));
            Ok(())
        }
        "dirs" => {
            if policy.disabled {
                println!("(plugins disabled)");
                return Ok(());
            }
            for d in mgr.search_dirs() {
                let exists = if d.is_dir() { "exists" } else { "absent" };
                let manifest = if d.join(PLUGIN_MANIFEST_FILE).is_file() {
                    " [sha256 manifest]"
                } else {
                    ""
                };
                println!("{:<8} {}{}", exists, d.display(), manifest);
            }
            Ok(())
        }
        "policy" => {
            println!("disabled:         {}", policy.disabled);
            println!("strict:           {}", policy.strict);
            println!("require_manifest: {}", policy.require_manifest);
            println!("allow_cwd:        {}", policy.allow_cwd);
            println!("allow_env_dirs:   {}", policy.allow_env_dirs);
            println!("allow_user_home:  {}", policy.allow_user_home);
            println!(
                "allowlist:        {}",
                match &policy.allowlist {
                    Some(v) if v.is_empty() => "(deny all)".to_owned(),
                    Some(v) => v.join(", "),
                    None => "(unrestricted)".to_owned(),
                }
            );
            println!("search_dirs:");
            for d in mgr.search_dirs() {
                let has_manifest = d.join(PLUGIN_MANIFEST_FILE).is_file();
                println!(
                    "  {} ({}{})",
                    d.display(),
                    if d.is_dir() { "exists" } else { "absent" },
                    if has_manifest { ", plugins.sha256 present" } else { "" }
                );
            }
            Ok(())
        }
        "manifest" => {
            let dir = if let Some(d) = args.get(1) {
                PathBuf::from(d)
            } else {
                mgr.search_dirs()
                    .iter()
                    .find(|d| d.is_dir())
                    .cloned()
                    .ok_or("no existing plugin directory found; specify `zipp plugin manifest <dir>`")?
            };
            let text = generate_manifest_for_dir(&dir)?;
            print!("{text}");
            Ok(())
        }
        other => Err(format!(
            "unknown plugin subcommand `{other}`; expected `list`, `info <name>`, `dirs`, `policy`, or `manifest`"
        )),
    }
}

fn gpu_disabled_by_env() -> bool {
    std::env::var("ZIPP_GPU")
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no" | "cpu"
            )
        })
        .unwrap_or(false)
}

/// If running Python with GPU enabled, arm the optional `zipp_plugin_gpu`
/// accelerator: a program's first GPU call finds it under `policy`, checks it
/// like any plugin and attaches it. Never errors when the GPU plugin is absent
/// or refused (Python falls back to CPU kernels); `ZIPP_GPU_LOG` says why.
fn maybe_arm_gpu_accelerator(plugin_id: &str, args: &[String], policy: &PluginPolicy) {
    if plugin_id != "python"
        || policy.disabled
        || gpu_disabled_by_env()
        || args.iter().any(|a| a == "--no-gpu")
    {
        disarm_gpu_accelerator();
        return;
    }
    let policy = policy.clone();
    zipp_vm::plugin_host::set_lazy_gpu_attach(Some(Box::new(move || {
        let mut gm = PluginManager::with_policy(policy);
        match gm.load_by_stem("zipp_plugin_gpu") {
            Ok(gpu) => {
                let attach = gpu.descriptor().attach_vm?;
                gpu.pin_for_process();
                Some(attach)
            }
            Err(e) => {
                if std::env::var_os("ZIPP_GPU_LOG").is_some() {
                    eprintln!("zipp gpu: running on the CPU: {e}");
                }
                None
            }
        }
    })));
}

fn disarm_gpu_accelerator() {
    zipp_vm::plugin_host::set_auto_gpu_attach(None);
    zipp_vm::plugin_host::set_lazy_gpu_attach(None);
}

/// Dispatch an explicit language command (`zipp ts ...`, `zipp php ...`,
/// `zipp rs ...`, `zipp py ...`, `zipp lua ...`, `zipp gpu ...`, or any installed plugin name).
pub fn run_plugin_by_name(
    lang_name: &str,
    args: &[String],
    policy: &PluginPolicy,
) -> Result<(), String> {
    let mut mgr = PluginManager::with_policy(policy.clone());
    let plugin = mgr.find_by_name(lang_name)?;
    maybe_arm_gpu_accelerator(plugin.id(), args, policy);
    let res = invoke_plugin_cli_or_file(plugin, args);
    disarm_gpu_accelerator();
    res
}

fn dispatch_plugin_file(
    plugin: &LoadedPlugin,
    file: &Path,
    extra_args: &[String],
    policy: &PluginPolicy,
) -> Result<(), String> {
    maybe_arm_gpu_accelerator(plugin.id(), extra_args, policy);
    let file_str = file.to_string_lossy();
    let res = if plugin.descriptor().run_cli.is_some()
        && (file_str == "-" || !file_str.starts_with('-'))
    {
        let mut cli_args = Vec::with_capacity(1 + extra_args.len());
        cli_args.push(file_str.into_owned());
        cli_args.extend(extra_args.iter().cloned());
        invoke_plugin_cli_or_file(plugin, &cli_args)
    } else {
        run_plugin_file(plugin, file, extra_args)
    };
    disarm_gpu_accelerator();
    res
}

/// Try to resolve a file via its extension, shebang, or `zipp:language=` directive
/// and run it through its matching language plugin.
pub fn run_file_with_plugin(
    explicit_lang: Option<&str>,
    file: &Path,
    extra_args: &[String],
    policy: &PluginPolicy,
) -> Result<(), String> {
    let mut mgr = PluginManager::with_policy(policy.clone());
    if let Some(lang) = explicit_lang {
        let plugin = mgr.find_by_name(lang)?;
        return dispatch_plugin_file(plugin, file, extra_args, policy);
    }
    if let Some(ext) = file.extension().and_then(|e| e.to_str()) {
        if let Some(plugin) = mgr.find_by_extension(ext)? {
            return dispatch_plugin_file(plugin, file, extra_args, policy);
        }
    }
    // Check shebang / leading `zipp:language=<name>` directive.
    if let Ok(src) = std::fs::read_to_string(file) {
        let clean = src.strip_prefix('\u{feff}').unwrap_or(&src);
        if let Some(line) = clean.lines().next().and_then(|l| l.strip_prefix("#!")) {
            let words: Vec<&str> = line.split_ascii_whitespace().collect();
            let base = |s: &str| -> String { s.rsplit('/').next().unwrap_or("").to_owned() };
            let cmd = match words.first() {
                Some(first) if base(first) == "env" => {
                    let idx = if words.get(1) == Some(&"-S") { 2 } else { 1 };
                    words.get(idx).map(|s| base(s))
                }
                Some(first) => Some(base(first)),
                None => None,
            };
            if let Some(cmd) = cmd {
                if let Some(plugin) = mgr.find_by_shebang(&cmd)? {
                    return dispatch_plugin_file(plugin, file, extra_args, policy);
                }
            }
        }
        for line in clean.lines().take(8) {
            let t = line.trim();
            if t.is_empty() || t.starts_with("#!") {
                continue;
            }
            let comment = t
                .strip_prefix('#')
                .or_else(|| t.strip_prefix("//"))
                .or_else(|| t.strip_prefix("--"));
            let Some(comment) = comment else { break };
            if let Some(lang) = comment.trim().strip_prefix("zipp:language=") {
                let plugin = mgr.find_by_name(lang.trim())?;
                return dispatch_plugin_file(plugin, file, extra_args, policy);
            }
        }
    }
    Err(format!(
        "no ZIPP language plugin matched `{}` (run `zipp plugin list` to inspect installed plugins)",
        file.display()
    ))
}

fn invoke_plugin_cli_or_file(plugin: &LoadedPlugin, args: &[String]) -> Result<(), String> {
    let host = zipp_vm::plugin_host::host_vtable_ptr();
    // The process ends with the program.
    zipp_vm::plugin_host::leave_next_heap();
    let desc = plugin.descriptor();

    // Prefer plugin's full CLI entrypoint if provided (supports language-specific flags).
    if let Some(run_cli) = desc.run_cli {
        // ABI contract: pin code pages for process lifetime before executing plugin code.
        plugin.pin_for_process();
        let slices: Vec<ZippSlice> = args
            .iter()
            .map(|a| ZippSlice::from_borrowed(a.as_bytes()))
            .collect();
        let code = run_cli(host, slices.len() as u32, slices.as_ptr());
        if code == 0 {
            return Ok(());
        } else {
            crate::request_exit((code & 0xFF) as u8);
            return Ok(());
        }
    }

    let file = args
        .first()
        .ok_or_else(|| format!("usage: zipp {} <file> [args...]", plugin.id()))?;
    run_plugin_file(plugin, Path::new(file), &args[1..])
}

/// A plugin's `compile_to_js`, its code pinned for the process.
type CompileToJs = extern "C" fn(
    *const zipp_plugin_api::abi::ZippHostVtable,
    *const u8,
    usize,
    *const u8,
    usize,
    *mut ZippOwnedBuf,
    *mut ZippOwnedBuf,
) -> i32;

/// The plugin policy of this command line, for the files a program imports.
static DIALECT_POLICY: std::sync::OnceLock<PluginPolicy> = std::sync::OnceLock::new();

pub fn set_dialect_policy(policy: &PluginPolicy) {
    let _ = DIALECT_POLICY.set(policy.clone());
}

/// The JavaScript of the TypeScript or `.jsx` file at `path`, whose text is
/// `src`, by the plugin of its extension: what the core's module loader calls
/// (`zipp_vm::frontend::set_dialect_compiler`).
pub fn compile_dialect(path: &Path, src: &str) -> Result<String, String> {
    static LOADED: std::sync::Mutex<Vec<(String, CompileToJs)>> = std::sync::Mutex::new(Vec::new());
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    let compile = match loaded.iter().find(|(e, _)| *e == ext) {
        Some((_, compile)) => *compile,
        None => {
            let policy = DIALECT_POLICY.get().cloned().unwrap_or_default();
            let mut mgr = PluginManager::with_policy(policy);
            let missing = || format!("no ZIPP language plugin reads `.{ext}` files (run `zipp plugin list` to inspect installed plugins)");
            let plugin = mgr
                .find_by_extension(&ext)
                .map_err(|e| format!("cannot load `{}`: {e}", path.display()))?
                .ok_or_else(missing)?;
            let compile = plugin.descriptor().compile_to_js.ok_or_else(missing)?;
            plugin.pin_for_process();
            loaded.push((ext, compile));
            compile
        }
    };
    drop(loaded);
    compile_to_js(compile, path, src)
}

fn compile_to_js(compile: CompileToJs, path: &Path, src: &str) -> Result<String, String> {
    let file = path.to_string_lossy();
    let mut out_js = ZippOwnedBuf::empty();
    let mut out_err = ZippOwnedBuf::empty();
    let status = compile(
        zipp_vm::plugin_host::host_vtable_ptr(),
        src.as_ptr(),
        src.len(),
        file.as_ptr(),
        file.len(),
        &mut out_js,
        &mut out_err,
    );
    if status == ZippStatus::Ok as i32 {
        return Ok(out_js.to_string_and_free());
    }
    let err = out_err.to_string_and_free();
    Err(if err.is_empty() { format!("cannot compile `{file}` to JavaScript") } else { err })
}

fn run_plugin_file(
    plugin: &LoadedPlugin,
    file: &Path,
    extra_args: &[String],
) -> Result<(), String> {
    let host = zipp_vm::plugin_host::host_vtable_ptr();
    let desc = plugin.descriptor();
    let file_str = file.to_string_lossy();
    let src = std::fs::read_to_string(file)
        .map_err(|e| format!("cannot read '{}': {e}", file.display()))?;

    // Path 0: a plugin that compiles to JavaScript and does not run it itself.
    // The core runs that text as the file, Node's globals and module loader
    // included.
    if let (None, Some(compile)) = (desc.run_source, desc.compile_to_js) {
        plugin.pin_for_process();
        let path = std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf());
        let js = compile_to_js(compile, &path, &src)?;
        crate::enable_node_runtime(&file_str, extra_args);
        zipp_vm::set_code_cache(crate::code_cache_dir());
        return crate::emit(zipp_vm::run_compiled_file(file, js)?);
    }

    // Path 1: Plugin has `run_source` (executes on host VM via ZBC/natives).
    if let Some(run_source) = desc.run_source {
        plugin.pin_for_process();
        let slices: Vec<ZippSlice> = extra_args
            .iter()
            .map(|a| ZippSlice::from_borrowed(a.as_bytes()))
            .collect();
        let mut out_stdout = ZippOwnedBuf::empty();
        let mut out_err = ZippOwnedBuf::empty();
        let status = run_source(
            host,
            src.as_ptr(),
            src.len(),
            file_str.as_ptr(),
            file_str.len(),
            slices.len() as u32,
            slices.as_ptr(),
            1, // stream_stdout = true
            &mut out_stdout,
            &mut out_err,
        );
        let text = out_stdout.to_string_and_free();
        if !text.is_empty() {
            print!("{text}");
        }
        if status == ZippStatus::Ok as i32 {
            return Ok(());
        }
        let err = out_err.to_string_and_free();
        return Err(if err.is_empty() {
            format!("{} plugin failed with status {status}", plugin.display_name())
        } else {
            err
        });
    }

    // Path 2: Plugin compiles directly to ZIPP register bytecode (ZBC) and runs on core VM + JIT!
    if let Some(compile_to_zbc) = desc.compile_to_zbc {
        plugin.pin_for_process();
        let mut out_zbc = ZippOwnedBuf::empty();
        let mut out_err = ZippOwnedBuf::empty();
        let status = compile_to_zbc(
            host,
            src.as_ptr(),
            src.len(),
            file_str.as_ptr(),
            file_str.len(),
            &mut out_zbc,
            &mut out_err,
        );
        if status != ZippStatus::Ok as i32 {
            let err = out_err.to_string_and_free();
            return Err(if err.is_empty() {
                format!("{} compilation failed", plugin.display_name())
            } else {
                err
            });
        }
        let zbc = out_zbc.to_vec_and_free();
        let mut run_out = ZippOwnedBuf::empty();
        let mut run_err = ZippOwnedBuf::empty();
        let r = (zipp_vm::plugin_host::host_vtable().run_zbc_program)(
            zbc.as_ptr(),
            zbc.len(),
            std::ptr::null(),
            0,
            1,
            &mut run_out,
            &mut run_err,
        );
        if r == ZippStatus::Ok as i32 {
            return Ok(());
        }
        return Err(run_err.to_string_and_free());
    }

    Err(format!(
        "plugin `{}` exposes no executable entrypoint",
        plugin.id()
    ))
}
