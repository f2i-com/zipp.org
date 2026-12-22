//! Zero-dependency dynamic shared library loader (`LoadLibraryW`/`dlopen`),
//! security policy enforcement, and plugin manager for ZIPP.
//!
//! Security & lifetime invariants:
//! - Native plugins are trusted native machine code, NOT sandboxed guest apps.
//! - Core `zipp` NEVER scans or loads plugins when running plain JavaScript
//!   (`zipp js file.js`), keeping JS startup overhead strictly 0.0 ms.
//! - Auto-discovery from the current working directory (`./plugins`) and raw
//!   `<exe_dir>` is **disabled by default** to prevent CWD DLL hijacking.
//! - `--no-plugins` / `ZIPP_NO_PLUGINS=1` (and `zipp sandbox`) blocks all
//!   dynamic library loading unconditionally.
//! - `--strict-plugins` / `ZIPP_PLUGIN_STRICT=1` enforces production mode:
//!   ignores env/user-home paths, restricts discovery to explicit trusted
//!   directories, and requires SHA-256 verification against `plugins.sha256`
//!   before `LoadLibraryW`/`dlopen`.
//! - Even outside strict mode, whenever a `plugins.sha256` manifest exists
//!   in a plugin directory, every plugin loaded from that directory MUST match
//!   its recorded SHA-256 digest before `os_dlopen`.
//! - Once any executable hook on a [`LoadedPlugin`] is invoked, callers MUST
//!   call [`LoadedPlugin::pin_for_process`] so `Drop` never unmaps code pages
//!   referenced by VM callbacks, destructors, or GC tracers.

use crate::abi::{
    ZippPluginEntryFn, ZippPluginKind, ZippPluginV1, ZIPP_PLUGIN_ABI_VERSION,
    ZIPP_PLUGIN_ENTRY_SYMBOL,
};
use crate::sha256;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Platform shared library file extension (`dll` / `so` / `dylib`).
pub const PLUGIN_EXT: &str = if cfg!(windows) {
    "dll"
} else if cfg!(target_os = "macos") {
    "dylib"
} else {
    "so"
};

/// Canonical SHA-256 manifest filename checked inside each plugin directory.
pub const PLUGIN_MANIFEST_FILE: &str = "plugins.sha256";

/// Security and discovery policy governing dynamic native plugin loading.
#[derive(Debug, Clone)]
pub struct PluginPolicy {
    /// Disable ALL native plugin loading (`--no-plugins` / `ZIPP_NO_PLUGINS=1`).
    pub disabled: bool,
    /// Production strict mode (`--strict-plugins` / `ZIPP_PLUGIN_STRICT=1`):
    /// disables env/home/CWD search paths, requires SHA-256 manifest verification,
    /// and disables wildcard `discover_all()` unless plugins are manifest-verified
    /// and allowlisted.
    pub strict: bool,
    /// Allow loading from `./plugins` in the current working directory (default `false`).
    pub allow_cwd: bool,
    /// Allow loading directly from `<exe_dir>` alongside `zipp.exe` (default `false`).
    pub allow_exe_dir_root: bool,
    /// Allow directories from `ZIPP_PLUGIN_DIR` (default `!strict`).
    pub allow_env_dirs: bool,
    /// Allow `~/.zipp/plugins` (default `!strict`).
    pub allow_user_home: bool,
    /// Require a valid `plugins.sha256` manifest entry for every loaded plugin (default `strict`).
    pub require_manifest: bool,
    /// Additional explicitly trusted directories (`--plugin-dir=<dir>`).
    pub extra_dirs: Vec<PathBuf>,
    /// Optional explicit allowlist of plugin IDs or stems (`--allow-plugins=ts,lua`).
    pub allowlist: Option<Vec<String>>,
}

impl Default for PluginPolicy {
    fn default() -> Self {
        Self {
            disabled: false,
            strict: false,
            allow_cwd: false,
            allow_exe_dir_root: false,
            allow_env_dirs: true,
            allow_user_home: true,
            require_manifest: false,
            extra_dirs: Vec::new(),
            allowlist: None,
        }
    }
}

impl PluginPolicy {
    /// Construct a policy initialized from environment variables:
    /// - `ZIPP_NO_PLUGINS=1` -> `disabled = true`
    /// - `ZIPP_PLUGIN_STRICT=1` -> `strict = true`, `require_manifest = true`,
    ///   `allow_env_dirs = false`, `allow_user_home = false`, `allow_cwd = false`
    /// - `ZIPP_ALLOW_PLUGINS=id1,id2` -> explicit allowlist (an empty one allows nothing)
    pub fn from_env() -> Self {
        let disabled = env_truthy("ZIPP_NO_PLUGINS");
        let strict = env_truthy("ZIPP_PLUGIN_STRICT");
        // Set but empty (or `,`) is a list with nothing on it, as
        // `--allow-plugins=` is: no plugin may load. Only an unset variable
        // leaves plugins unrestricted.
        let allowlist = std::env::var_os("ZIPP_ALLOW_PLUGINS")
            .map(|csv| parse_allowlist_csv(&csv.to_string_lossy()));
        Self {
            disabled,
            strict,
            allow_cwd: false,
            allow_exe_dir_root: false,
            allow_env_dirs: !strict,
            allow_user_home: !strict,
            require_manifest: strict,
            extra_dirs: Vec::new(),
            allowlist,
        }
    }

    /// Policy that blocks all native plugin loading (used by `zipp sandbox` and `--no-plugins`).
    pub fn disabled_policy() -> Self {
        Self {
            disabled: true,
            strict: true,
            allow_cwd: false,
            allow_exe_dir_root: false,
            allow_env_dirs: false,
            allow_user_home: false,
            require_manifest: true,
            extra_dirs: Vec::new(),
            allowlist: Some(Vec::new()),
        }
    }

    /// Strict production policy: only `<exe_dir>/plugins` and explicit `extra_dirs`,
    /// mandatory `plugins.sha256` digest verification before `dlopen`.
    pub fn strict_policy() -> Self {
        Self {
            disabled: false,
            strict: true,
            allow_cwd: false,
            allow_exe_dir_root: false,
            allow_env_dirs: false,
            allow_user_home: false,
            require_manifest: true,
            extra_dirs: Vec::new(),
            allowlist: None,
        }
    }

    /// Enable strict mode on an existing policy, disabling untrusted search paths.
    pub fn set_strict(&mut self, strict: bool) {
        self.strict = strict;
        if strict {
            self.allow_cwd = false;
            self.allow_exe_dir_root = false;
            self.allow_env_dirs = false;
            self.allow_user_home = false;
            self.require_manifest = true;
        }
    }

    /// Compute deduplicated plugin search directories according to this policy.
    pub fn resolve_dirs(&self) -> Vec<PathBuf> {
        if self.disabled {
            return Vec::new();
        }
        let mut dirs = Vec::new();
        for d in &self.extra_dirs {
            dirs.push(d.clone());
        }
        if self.allow_env_dirs && !self.strict {
            if let Ok(env_dirs) = std::env::var("ZIPP_PLUGIN_DIR") {
                let sep = if cfg!(windows) { ';' } else { ':' };
                for part in env_dirs.split(sep) {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        dirs.push(PathBuf::from(trimmed));
                    }
                }
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                dirs.push(exe_dir.join("plugins"));
                if self.allow_exe_dir_root && !self.strict {
                    dirs.push(exe_dir.to_path_buf());
                }
            }
        }
        if self.allow_cwd && !self.strict {
            if let Ok(cwd) = std::env::current_dir() {
                dirs.push(cwd.join("plugins"));
            }
        }
        if self.allow_user_home && !self.strict {
            if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))
            {
                dirs.push(PathBuf::from(home).join(".zipp").join("plugins"));
            }
        }
        let mut unique = Vec::new();
        for d in dirs {
            if !unique.contains(&d) {
                unique.push(d);
            }
        }
        unique
    }

    /// Pre-`dlopen` check: whether a candidate library filename stem (e.g. `"zipp_lang_lua"`)
    /// is permitted by `allowlist`.
    pub fn is_stem_allowed(&self, stem: &str) -> bool {
        if self.disabled {
            return false;
        }
        let Some(ref list) = self.allowlist else {
            return true;
        };
        let norm = stem.strip_prefix("lib").unwrap_or(stem).to_ascii_lowercase();
        let short = norm
            .strip_prefix("zipp_lang_")
            .or_else(|| norm.strip_prefix("zipp_plugin_"))
            .unwrap_or(&norm);
        list.iter().any(|entry| {
            let e = entry.to_ascii_lowercase();
            e == norm
                || e == short
                || canonical_stem_for_alias(&e).is_some_and(|s| s == norm)
        })
    }

    /// Post-`dlopen` check against the plugin's declared `id` and alias `names`.
    pub fn is_plugin_allowed(&self, id: &str, names: &[&str], path: &Path) -> bool {
        if self.disabled {
            return false;
        }
        let Some(ref list) = self.allowlist else {
            return true;
        };
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.strip_prefix("lib").unwrap_or(s).to_ascii_lowercase())
            .unwrap_or_default();
        list.iter().any(|entry| {
            let e = entry.to_ascii_lowercase();
            id.eq_ignore_ascii_case(&e)
                || names.iter().any(|n| n.eq_ignore_ascii_case(&e))
                || (!stem.is_empty() && stem == e)
        })
    }
}

/// Parse a comma-separated allowlist string (`"ts,lua,php"`).
pub fn parse_allowlist_csv(csv: &str) -> Vec<String> {
    csv.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect()
}

fn env_truthy(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

fn canonical_stem_for_alias(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "ts" | "typescript" | "tsx" | "jsx" => Some("zipp_lang_ts"),
        "php" | "phtml" => Some("zipp_lang_php"),
        "rs" | "rust" => Some("zipp_lang_rust"),
        "py" | "python" | "pyw" => Some("zipp_lang_python"),
        "lua" | "lua5.4" => Some("zipp_lang_lua"),
        "node" | "nodejs" => Some("zipp_plugin_node"),
        "wasm" | "webassembly" => Some("zipp_plugin_wasm"),
        "gpu" => Some("zipp_plugin_gpu"),
        _ => None,
    }
}

/// Verify `path` against `<parent>/plugins.sha256` (if present, or mandatory when `require_manifest`).
/// Returns the computed lowercase hex SHA-256 digest of `path`.
pub fn verify_plugin_integrity(path: &Path, require_manifest: bool) -> Result<String, String> {
    HeldFile::open(path)?.verify(require_manifest)
}

/// A plugin library held open from its integrity check until the operating
/// system has mapped it, so that what is loaded is what was hashed.
///
/// On Windows the handle denies writing, deleting and renaming, to the file
/// and to the directories above it, and the library is loaded by the name the
/// system gives for the handle. On Linux it is loaded through the descriptor,
/// so a file put in its place is not the one that runs; the owner of the file
/// can still write into it, as they can after it is mapped. Other systems have
/// no such name and load the absolute path.
struct HeldFile {
    file: std::fs::File,
    /// Absolute, as the caller's path resolved when this was made: a relative
    /// one means another file to `LoadLibraryW`, which starts at the
    /// executable's directory.
    path: PathBuf,
}

impl HeldFile {
    fn open(path: &Path) -> Result<Self, String> {
        let path = std::path::absolute(path)
            .map_err(|e| format!("invalid plugin path {}: {e}", path.display()))?;
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            options.share_mode(FILE_SHARE_READ);
        }
        let file = options.open(&path).map_err(|e| {
            format!("failed to open {} for SHA-256 verification: {e}", path.display())
        })?;
        Ok(Self { file, path })
    }

    /// Check the file against the manifest beside it. Returns its digest.
    fn verify(&self, require_manifest: bool) -> Result<String, String> {
        let digest = sha256::sha256_open_file_hex(&self.file, &self.path)?;
        check_manifest(&self.path, digest, require_manifest)
    }

    /// The name to load this very file by, whatever its path leads to by now.
    #[cfg(windows)]
    fn load_path(&self) -> Result<PathBuf, String> {
        use std::os::windows::ffi::OsStringExt;
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetFinalPathNameByHandleW(
                hFile: *mut c_void,
                lpszFilePath: *mut u16,
                cchFilePath: u32,
                dwFlags: u32,
            ) -> u32;
        }
        let handle = self.file.as_raw_handle().cast::<c_void>();
        let mut buf = vec![0u16; 512];
        loop {
            // SAFETY: the handle is open, and `buf` has the length passed.
            let n = unsafe {
                GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), buf.len() as u32, 0)
            } as usize;
            if n == 0 {
                // A file system without final names (some network and RAM
                // drives). The open handle still pins the file.
                return Ok(self.path.clone());
            }
            if n < buf.len() {
                buf.truncate(n);
                break;
            }
            buf.resize(n + 1, 0);
        }
        // `\\?\C:\dir\x.dll` as a module's name would reach plugins that ask
        // for their own path, so a short drive path drops the prefix.
        let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
        let short = buf.len() < 260
            && buf.starts_with(&prefix)
            && buf.get(prefix.len() + 1) == Some(&u16::from(b':'));
        let name = if short { &buf[prefix.len()..] } else { &buf[..] };
        Ok(PathBuf::from(std::ffi::OsString::from_wide(name)))
    }

    #[cfg(target_os = "linux")]
    fn load_path(&self) -> Result<PathBuf, String> {
        use std::os::fd::AsRawFd;
        let name = PathBuf::from(format!("/proc/self/fd/{}", self.file.as_raw_fd()));
        // No /proc in some containers.
        Ok(if name.exists() { name } else { self.path.clone() })
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    fn load_path(&self) -> Result<PathBuf, String> {
        Ok(self.path.clone())
    }
}

/// Check `digest`, of the file at `path`, against the manifest beside it.
fn check_manifest(path: &Path, digest: String, require_manifest: bool) -> Result<String, String> {
    let Some(dir) = path.parent() else {
        if require_manifest {
            return Err(format!(
                "strict plugin policy requires {PLUGIN_MANIFEST_FILE} next to {}",
                path.display()
            ));
        }
        return Ok(digest);
    };
    let manifest_path = dir.join(PLUGIN_MANIFEST_FILE);
    if !manifest_path.is_file() {
        if require_manifest {
            return Err(format!(
                "strict plugin policy rejected {}: missing integrity manifest {}",
                path.display(),
                manifest_path.display()
            ));
        }
        return Ok(digest);
    }
    let text = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
    let map = sha256::parse_manifest(&text)?;
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("invalid plugin filename: {}", path.display()))?;
    let key = if cfg!(windows) {
        fname.to_ascii_lowercase()
    } else {
        fname.to_owned()
    };
    let Some(expected) = map.get(&key) else {
        return Err(format!(
            "plugin integrity check failed: `{fname}` is not listed in {}",
            manifest_path.display()
        ));
    };
    if !sha256::digest_eq(&digest, expected) {
        return Err(format!(
            "plugin integrity check failed for `{fname}`: SHA-256 mismatch (expected {expected}, got {digest})"
        ));
    }
    Ok(digest)
}

/// Generate a `plugins.sha256` manifest string for every plugin file in `dir`.
pub fn generate_manifest_for_dir(dir: &Path) -> Result<String, String> {
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("cannot read plugin directory {}: {e}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_plugin_filename(p))
        .collect();
    paths.sort();
    let mut out = String::from("# ZIPP native plugin SHA-256 integrity manifest\n");
    for p in paths {
        let digest = sha256::sha256_file_hex(&p)?;
        if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
            out.push_str(&format!("{digest}  {fname}\n"));
        }
    }
    Ok(out)
}

/// A dynamically loaded plugin shared library.
///
/// Metadata-only probing may drop and unload the shared library cleanly.
/// Before invoking ANY executable hook (`attach_vm`, `compile_to_*`,
/// `run_source`, `run_cli`), callers MUST call [`Self::pin_for_process`] so
/// `Drop` never unmaps code pages referenced by VM callbacks or destructors.
pub struct LoadedPlugin {
    handle: *mut c_void,
    descriptor: *const ZippPluginV1,
    path: PathBuf,
    file_size: u64,
    sha256: String,
    pinned: AtomicBool,
    /// The file the library was mapped from. Kept open where its descriptor
    /// number is the name it was loaded by: the dynamic linker answers a name
    /// it knows with the library it has, so the number must not be reused.
    _file: Option<std::fs::File>,
}

unsafe impl Send for LoadedPlugin {}
unsafe impl Sync for LoadedPlugin {}

impl LoadedPlugin {
    /// Load a single plugin shared library from `path` with integrity & ABI v2 verification.
    pub fn load(path: &Path) -> Result<Self, String> {
        Self::load_with_policy(path, &PluginPolicy::default())
    }

    /// Load a single plugin shared library from `path` enforcing `policy` BEFORE `os_dlopen`.
    pub fn load_with_policy(path: &Path, policy: &PluginPolicy) -> Result<Self, String> {
        if policy.disabled {
            return Err(
                "native plugins are disabled by policy (--no-plugins / ZIPP_NO_PLUGINS=1)".into(),
            );
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if !policy.is_stem_allowed(stem) {
            return Err(format!(
                "plugin `{}` is blocked by allowlist policy",
                path.display()
            ));
        }
        // Verify SHA-256 BEFORE mapping/executing DllMain or ELF constructors!
        let held = HeldFile::open(path)?;
        let digest = held.verify(policy.require_manifest)?;

        let file_size = held.file.metadata().map(|m| m.len()).unwrap_or(0);
        let load_path = held.load_path()?;
        let handle = unsafe { os_dlopen(&load_path, path, policy.strict)? };
        let by_descriptor = cfg!(target_os = "linux") && load_path != held.path;
        let HeldFile { file, path: full_path } = held;
        let file = by_descriptor.then_some(file);
        let sym = unsafe { os_dlsym(handle, ZIPP_PLUGIN_ENTRY_SYMBOL) };
        let Some(sym_ptr) = sym else {
            unsafe { os_dlclose(handle) };
            return Err(format!(
                "plugin {} does not export `zipp_plugin_entry`",
                path.display()
            ));
        };
        let entry: ZippPluginEntryFn = unsafe { std::mem::transmute(sym_ptr) };
        let desc = entry(ZIPP_PLUGIN_ABI_VERSION);
        if desc.is_null() {
            unsafe { os_dlclose(handle) };
            return Err(format!(
                "plugin {} rejected ABI v{ZIPP_PLUGIN_ABI_VERSION}",
                path.display()
            ));
        }
        let (abi, struct_size) = unsafe { ((*desc).abi_version, (*desc).struct_size) };
        if abi != ZIPP_PLUGIN_ABI_VERSION {
            unsafe { os_dlclose(handle) };
            return Err(format!(
                "plugin {} has ABI v{abi}, expected v{ZIPP_PLUGIN_ABI_VERSION}",
                path.display()
            ));
        }
        if struct_size != ZippPluginV1::STRUCT_SIZE {
            unsafe { os_dlclose(handle) };
            return Err(format!(
                "plugin {} has ZippPluginV1 size {struct_size}B, expected {}B",
                path.display(),
                ZippPluginV1::STRUCT_SIZE
            ));
        }
        let loaded = Self {
            handle,
            descriptor: desc,
            path: full_path,
            file_size,
            sha256: digest,
            pinned: AtomicBool::new(false),
            _file: file,
        };
        let names = loaded.names();
        if !policy.is_plugin_allowed(loaded.id(), &names, path) {
            return Err(format!(
                "plugin `{}` ({}) is blocked by allowlist policy",
                loaded.id(),
                path.display()
            ));
        }
        Ok(loaded)
    }

    /// Permanently pin this shared library in the host process address space so
    /// [`Drop`] will never call `FreeLibrary`/`dlclose`. MUST be called before
    /// invoking any executable plugin hook (`attach_vm`, `compile_to_*`,
    /// `run_source`, `run_cli`).
    #[inline]
    pub fn pin_for_process(&self) {
        self.pinned.store(true, Ordering::Release);
    }

    #[inline]
    pub fn is_pinned(&self) -> bool {
        self.pinned.load(Ordering::Acquire)
    }

    #[inline]
    pub fn descriptor(&self) -> &ZippPluginV1 {
        unsafe { &*self.descriptor }
    }

    #[inline]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[inline]
    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    #[inline]
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    pub fn id(&self) -> &str {
        unsafe { self.descriptor().id.as_str() }
    }

    pub fn display_name(&self) -> &str {
        unsafe { self.descriptor().display_name.as_str() }
    }

    pub fn version(&self) -> &str {
        unsafe { self.descriptor().version.as_str() }
    }

    pub fn description(&self) -> &str {
        unsafe { self.descriptor().description.as_str() }
    }

    pub fn kind(&self) -> ZippPluginKind {
        self.descriptor().kind
    }

    pub fn names(&self) -> Vec<&str> {
        let csv = unsafe { self.descriptor().names_csv.as_str() };
        csv.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    }

    pub fn extensions(&self) -> Vec<&str> {
        let csv = unsafe { self.descriptor().extensions_csv.as_str() };
        csv.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    }

    pub fn matches_name(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        self.id().eq_ignore_ascii_case(&q)
            || self.names().iter().any(|n| n.eq_ignore_ascii_case(&q))
    }

    pub fn matches_extension(&self, ext: &str) -> bool {
        let e = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        self.extensions()
            .iter()
            .any(|x| x.eq_ignore_ascii_case(&e))
    }

    pub fn matches_shebang(&self, cmd: &str) -> bool {
        match self.descriptor().shebang_match {
            Some(f) => f(cmd.as_ptr(), cmd.len()) != 0,
            None => false,
        }
    }
}

impl Drop for LoadedPlugin {
    fn drop(&mut self) {
        if !self.handle.is_null() && !self.pinned.load(Ordering::Acquire) {
            unsafe { os_dlclose(self.handle) };
        }
        self.handle = std::ptr::null_mut();
    }
}

/// Discovers and caches dynamic ZIPP plugins under an explicit [`PluginPolicy`].
pub struct PluginManager {
    policy: PluginPolicy,
    search_dirs: Vec<PathBuf>,
    loaded: Vec<LoadedPlugin>,
}

impl Default for PluginManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginManager {
    pub fn new() -> Self {
        Self::with_policy(PluginPolicy::from_env())
    }

    pub fn with_policy(policy: PluginPolicy) -> Self {
        let search_dirs = policy.resolve_dirs();
        Self {
            policy,
            search_dirs,
            loaded: Vec::new(),
        }
    }

    pub fn policy(&self) -> &PluginPolicy {
        &self.policy
    }

    pub fn search_dirs(&self) -> &[PathBuf] {
        &self.search_dirs
    }

    /// Fast direct lookup by canonical plugin library stem without scanning unrelated DLLs.
    pub fn load_by_stem(&mut self, stem: &str) -> Result<&LoadedPlugin, String> {
        if self.policy.disabled {
            return Err(
                "native plugins are disabled by policy (--no-plugins / ZIPP_NO_PLUGINS=1)".into(),
            );
        }
        if !self.policy.is_stem_allowed(stem) {
            return Err(format!("plugin `{stem}` is blocked by allowlist policy"));
        }
        if let Some(idx) = self.loaded.iter().position(|p| {
            p.path()
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s == stem || s == format!("lib{stem}"))
        }) {
            return Ok(&self.loaded[idx]);
        }

        let candidates: Vec<String> = if cfg!(windows) {
            vec![format!("{stem}.{PLUGIN_EXT}")]
        } else {
            vec![
                format!("lib{stem}.{PLUGIN_EXT}"),
                format!("{stem}.{PLUGIN_EXT}"),
            ]
        };

        for dir in &self.search_dirs {
            for fname in &candidates {
                let p = dir.join(fname);
                if p.is_file() {
                    let plugin = LoadedPlugin::load_with_policy(&p, &self.policy)?;
                    self.loaded.push(plugin);
                    return Ok(self.loaded.last().unwrap());
                }
            }
        }

        let dirs_str: Vec<String> = self
            .search_dirs
            .iter()
            .map(|d| d.display().to_string())
            .collect();
        Err(format!(
            "plugin `{stem}` not found (searched: {})",
            dirs_str.join(", ")
        ))
    }

    /// Discover and load `zipp_lang_*` and `zipp_plugin_*` shared libraries
    /// permitted by `self.policy`.
    pub fn discover_all(&mut self) -> Vec<String> {
        if self.policy.disabled {
            return vec![
                "native plugins are disabled by policy (--no-plugins / ZIPP_NO_PLUGINS=1)".into(),
            ];
        }
        let mut warnings = Vec::new();
        let dirs = self.search_dirs.clone();
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            paths.sort();
            for path in paths {
                if !is_plugin_filename(&path) {
                    continue;
                }
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default();
                if !self.policy.is_stem_allowed(stem) {
                    continue;
                }
                let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if self.loaded.iter().any(|p| {
                    std::fs::canonicalize(p.path()).unwrap_or_else(|_| p.path().to_path_buf())
                        == canonical
                }) {
                    continue;
                }
                match LoadedPlugin::load_with_policy(&path, &self.policy) {
                    Ok(plugin) => {
                        if !self.loaded.iter().any(|p| p.id() == plugin.id()) {
                            self.loaded.push(plugin);
                        }
                    }
                    Err(e) => warnings.push(e),
                }
            }
        }
        warnings
    }

    pub fn loaded(&self) -> &[LoadedPlugin] {
        &self.loaded
    }

    /// Resolve a language plugin by `--lang` name (`"ts"`, `"php"`, `"rust"`, `"py"`, `"lua"`, ...).
    pub fn find_by_name(&mut self, name: &str) -> Result<&LoadedPlugin, String> {
        if self.policy.disabled {
            return Err(
                "native plugins are disabled by policy (--no-plugins / ZIPP_NO_PLUGINS=1)".into(),
            );
        }
        if let Some(stem) = canonical_stem_for_alias(name) {
            match self.load_by_stem_idx(stem) {
                Ok(idx) => return Ok(&self.loaded[idx]),
                Err(e)
                    if e.contains("blocked by allowlist")
                        || e.contains("integrity check failed")
                        || e.contains("strict plugin policy") =>
                {
                    return Err(e);
                }
                Err(_) => {}
            }
        }
        // In strict mode, refuse wildcard directory scanning unless an explicit allowlist is set.
        if self.policy.strict && self.policy.allowlist.is_none() {
            return Err(format!(
                "strict plugin policy blocked wildcard discovery for `{name}`; place its verified library in `<zipp>/plugins/` with `{PLUGIN_MANIFEST_FILE}` or pass `--allow-plugins`"
            ));
        }
        let _ = self.discover_all();
        if let Some(idx) = self.loaded.iter().position(|p| p.matches_name(name)) {
            return Ok(&self.loaded[idx]);
        }
        Err(format!(
            "no ZIPP plugin found for language `{name}`. Place its plugin library in `<zipp>/plugins/` or pass `--plugin-dir`."
        ))
    }

    /// Resolve a language plugin by file extension (e.g. `"php"`, `"rs"`, `"py"`, `"ts"`, `"lua"`).
    pub fn find_by_extension(&mut self, ext: &str) -> Result<Option<&LoadedPlugin>, String> {
        if self.policy.disabled {
            return Err(
                "native plugins are disabled by policy (--no-plugins / ZIPP_NO_PLUGINS=1)".into(),
            );
        }
        let e = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        if let Some(stem) = canonical_stem_for_alias(&e) {
            match self.load_by_stem_idx(stem) {
                Ok(idx) => return Ok(Some(&self.loaded[idx])),
                Err(err)
                    if err.contains("blocked by allowlist")
                        || err.contains("integrity check failed")
                        || err.contains("strict plugin policy") =>
                {
                    return Err(err);
                }
                Err(_) => {}
            }
        }
        if self.policy.strict && self.policy.allowlist.is_none() {
            return Ok(None);
        }
        let _ = self.discover_all();
        Ok(self
            .loaded
            .iter()
            .position(|p| p.matches_extension(&e))
            .map(|i| &self.loaded[i]))
    }

    /// Resolve a language plugin by shebang command basename.
    pub fn find_by_shebang(&mut self, cmd: &str) -> Result<Option<&LoadedPlugin>, String> {
        if self.policy.disabled {
            return Err(
                "native plugins are disabled by policy (--no-plugins / ZIPP_NO_PLUGINS=1)".into(),
            );
        }
        if self.policy.strict && self.policy.allowlist.is_none() {
            return Ok(None);
        }
        let _ = self.discover_all();
        Ok(self
            .loaded
            .iter()
            .position(|p| p.matches_shebang(cmd))
            .map(|i| &self.loaded[i]))
    }

    fn load_by_stem_idx(&mut self, stem: &str) -> Result<usize, String> {
        if let Some(idx) = self.loaded.iter().position(|p| {
            p.path()
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s == stem || s == format!("lib{stem}"))
        }) {
            return Ok(idx);
        }
        let _ = self.load_by_stem(stem)?;
        Ok(self.loaded.len() - 1)
    }
}

pub fn is_plugin_filename(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let ext_ok = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(PLUGIN_EXT));
    if !ext_ok {
        return false;
    }
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let s = stem.strip_prefix("lib").unwrap_or(stem);
    s.starts_with("zipp_lang_") || s.starts_with("zipp_plugin_")
}

#[allow(dead_code)]
fn _unused_manifest_map(_: HashMap<String, String>) {}

// ---- Platform OS dynamic library bindings (zero external dependencies) ----

/// Map the library at `path`, an absolute one; `shown` names it in errors.
/// Under a strict policy the libraries it needs in turn come from its own
/// directory, the executable's or the system's, never from the current
/// directory or `PATH`.
#[cfg(windows)]
unsafe fn os_dlopen(path: &Path, shown: &Path, strict: bool) -> Result<*mut c_void, String> {
    use std::os::windows::ffi::OsStrExt;
    const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: u32 = 0x100;
    const LOAD_LIBRARY_SEARCH_DEFAULT_DIRS: u32 = 0x1000;
    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryExW(lpLibFileName: *const u16, hFile: *mut c_void, dwFlags: u32) -> *mut c_void;
        fn GetLastError() -> u32;
    }
    let flags = if strict {
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS
    } else {
        0
    };
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let h = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), flags) };
    if h.is_null() {
        let err = unsafe { GetLastError() };
        Err(format!(
            "LoadLibraryW failed for {} (Win32 error {err})",
            shown.display()
        ))
    } else {
        Ok(h)
    }
}

#[cfg(windows)]
unsafe fn os_dlsym(handle: *mut c_void, symbol_nul: &[u8]) -> Option<*const c_void> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetProcAddress(hModule: *mut c_void, lpProcName: *const u8) -> *const c_void;
    }
    let p = unsafe { GetProcAddress(handle, symbol_nul.as_ptr()) };
    if p.is_null() {
        None
    } else {
        Some(p)
    }
}

#[cfg(windows)]
unsafe fn os_dlclose(handle: *mut c_void) {
    #[link(name = "kernel32")]
    extern "system" {
        fn FreeLibrary(hLibModule: *mut c_void) -> i32;
    }
    unsafe {
        let _ = FreeLibrary(handle);
    }
}

#[cfg(unix)]
unsafe fn os_dlopen(path: &Path, shown: &Path, _strict: bool) -> Result<*mut c_void, String> {
    use std::ffi::{c_char, c_int, CString};
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }
    const RTLD_NOW: c_int = 2;
    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("invalid plugin path: {}", path.display()))?;
    let h = unsafe { dlopen(cpath.as_ptr(), RTLD_NOW) };
    if h.is_null() {
        let err = unsafe {
            let p = dlerror();
            if p.is_null() {
                "unknown dlopen error".to_string()
            } else {
                std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        Err(format!("dlopen failed for {}: {err}", shown.display()))
    } else {
        Ok(h)
    }
}

#[cfg(unix)]
unsafe fn os_dlsym(handle: *mut c_void, symbol_nul: &[u8]) -> Option<*const c_void> {
    use std::ffi::c_char;
    extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *const c_void;
    }
    let p = unsafe { dlsym(handle, symbol_nul.as_ptr().cast()) };
    if p.is_null() {
        None
    } else {
        Some(p)
    }
}

#[cfg(unix)]
unsafe fn os_dlclose(handle: *mut c_void) {
    use std::ffi::c_int;
    extern "C" {
        fn dlclose(handle: *mut c_void) -> c_int;
    }
    unsafe {
        let _ = dlclose(handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_excludes_cwd_and_exe_root() {
        let p = PluginPolicy::default();
        assert!(!p.allow_cwd);
        assert!(!p.allow_exe_dir_root);
        let cwd_plugins = std::env::current_dir().unwrap().join("plugins");
        let dirs = p.resolve_dirs();
        assert!(
            !dirs.contains(&cwd_plugins),
            "default policy must never auto-discover ./plugins from CWD"
        );
    }

    #[test]
    fn disabled_policy_blocks_everything() {
        let mut mgr = PluginManager::with_policy(PluginPolicy::disabled_policy());
        assert!(mgr.search_dirs().is_empty());
        assert!(mgr.load_by_stem("zipp_lang_lua").is_err());
        assert!(mgr.find_by_name("lua").is_err());
        assert!(mgr.find_by_extension("lua").is_err());
        assert!(!mgr.discover_all().is_empty());
    }

    #[test]
    fn allowlist_filters_stems_before_dlopen() {
        let mut p = PluginPolicy::default();
        p.allowlist = Some(vec!["lua".into(), "ts".into()]);
        assert!(p.is_stem_allowed("zipp_lang_lua"));
        assert!(p.is_stem_allowed("zipp_lang_ts"));
        assert!(!p.is_stem_allowed("zipp_lang_php"));
        assert!(!p.is_stem_allowed("zipp_lang_python"));
        assert!(!p.is_stem_allowed("zipp_plugin_evil"));
    }

    #[test]
    fn sha256_manifest_verifies_and_rejects_tampering() {
        let tmp = std::env::temp_dir().join(format!(
            "zipp_plugin_sec_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let plugin_file = tmp.join(format!("zipp_lang_fake.{PLUGIN_EXT}"));
        std::fs::write(&plugin_file, b"trusted-plugin-bytes-v1").unwrap();

        // Strict mode without manifest must reject.
        assert!(verify_plugin_integrity(&plugin_file, true).is_err());

        // Generate valid manifest -> must pass in both strict and default modes.
        let manifest = generate_manifest_for_dir(&tmp).unwrap();
        std::fs::write(tmp.join(PLUGIN_MANIFEST_FILE), &manifest).unwrap();
        assert!(verify_plugin_integrity(&plugin_file, true).is_ok());
        assert!(verify_plugin_integrity(&plugin_file, false).is_ok());

        // Tamper with plugin bytes -> must reject even in non-strict mode!
        std::fs::write(&plugin_file, b"tampered-plugin-bytes!!").unwrap();
        let err = verify_plugin_integrity(&plugin_file, false).unwrap_err();
        assert!(err.contains("SHA-256 mismatch"), "unexpected err: {err}");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The file that was hashed cannot become another one before it is mapped.
    #[test]
    #[cfg(any(windows, target_os = "linux"))]
    fn a_verified_file_stays_the_one_that_loads() {
        let tmp = std::env::temp_dir().join(format!("zipp_plugin_held_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let plugin = tmp.join(format!("zipp_lang_fake.{PLUGIN_EXT}"));
        let other = tmp.join("other.bin");
        std::fs::write(&plugin, b"trusted").unwrap();
        std::fs::write(&other, b"swapped").unwrap();
        let held = HeldFile::open(&plugin).unwrap();
        let replaced = std::fs::rename(&other, &plugin);
        if cfg!(windows) {
            assert!(replaced.is_err(), "the held file was replaced");
            assert!(std::fs::write(&plugin, b"swapped").is_err(), "the held file was written");
            assert!(std::fs::remove_file(&plugin).is_err(), "the held file was deleted");
            assert!(
                std::fs::rename(&tmp, tmp.with_extension("moved")).is_err(),
                "the held file's directory was moved"
            );
        } else {
            replaced.unwrap();
        }
        assert_eq!(std::fs::read(held.load_path().unwrap()).unwrap(), b"trusted");
        drop(held);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
