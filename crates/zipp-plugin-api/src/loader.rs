//! Zero-dependency dynamic shared library loader (`LoadLibraryW`/`dlopen`)
//! and plugin manager for ZIPP.
//!
//! Core `zipp` NEVER scans or loads plugins when running plain JavaScript
//! (`zipp js file.js`), keeping JS startup overhead strictly 0.0 ms. Plugins
//! are discovered and loaded lazily only when a non-JS language or capability
//! is requested, or when `zipp plugin list/info` is invoked.

use crate::abi::{
    ZippPluginEntryFn, ZippPluginKind, ZippPluginV1, ZIPP_PLUGIN_ABI_VERSION,
    ZIPP_PLUGIN_ENTRY_SYMBOL,
};
use std::ffi::c_void;
use std::path::{Path, PathBuf};

/// Platform shared library file extension (`dll` / `so` / `dylib`).
pub const PLUGIN_EXT: &str = if cfg!(windows) {
    "dll"
} else if cfg!(target_os = "macos") {
    "dylib"
} else {
    "so"
};

/// A dynamically loaded plugin shared library kept alive for the host's lifetime.
pub struct LoadedPlugin {
    handle: *mut c_void,
    descriptor: *const ZippPluginV1,
    path: PathBuf,
    file_size: u64,
}

unsafe impl Send for LoadedPlugin {}
unsafe impl Sync for LoadedPlugin {}

impl LoadedPlugin {
    /// Load a single plugin shared library from `path` and verify its ABI version.
    pub fn load(path: &Path) -> Result<Self, String> {
        let file_size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let handle = unsafe { os_dlopen(path)? };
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
        let abi = unsafe { (*desc).abi_version };
        if abi != ZIPP_PLUGIN_ABI_VERSION {
            unsafe { os_dlclose(handle) };
            return Err(format!(
                "plugin {} has ABI v{abi}, expected v{ZIPP_PLUGIN_ABI_VERSION}",
                path.display()
            ));
        }
        Ok(Self {
            handle,
            descriptor: desc,
            path: path.to_path_buf(),
            file_size,
        })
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
        self.id().eq_ignore_ascii_case(&q) || self.names().iter().any(|n| n.eq_ignore_ascii_case(&q))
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
        if !self.handle.is_null() {
            unsafe { os_dlclose(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

/// Discovers and caches dynamic ZIPP plugins from standard plugin directories.
pub struct PluginManager {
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
        Self {
            search_dirs: default_plugin_dirs(),
            loaded: Vec::new(),
        }
    }

    pub fn search_dirs(&self) -> &[PathBuf] {
        &self.search_dirs
    }

    /// Fast direct lookup by canonical plugin library stem without scanning all DLLs.
    /// E.g. `try_load_stem("zipp_lang_php")` tries `<dir>/zipp_lang_php.dll` (and `lib...so`).
    pub fn load_by_stem(&mut self, stem: &str) -> Result<&LoadedPlugin, String> {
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

        let mut tried = Vec::new();
        for dir in &self.search_dirs {
            for fname in &candidates {
                let p = dir.join(fname);
                if p.is_file() {
                    let plugin = LoadedPlugin::load(&p)?;
                    self.loaded.push(plugin);
                    return Ok(self.loaded.last().unwrap());
                }
                tried.push(p);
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

    /// Discover and load every `zipp_lang_*` and `zipp_plugin_*` shared library
    /// across all configured plugin search directories.
    pub fn discover_all(&mut self) -> Vec<String> {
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
                let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if self.loaded.iter().any(|p| {
                    std::fs::canonicalize(p.path()).unwrap_or_else(|_| p.path().to_path_buf())
                        == canonical
                }) {
                    continue;
                }
                match LoadedPlugin::load(&path) {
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
        // Fast path: map well-known short names directly to stem to avoid scanning unrelated DLLs.
        let fast_stem = match name.trim().to_ascii_lowercase().as_str() {
            "ts" | "typescript" | "tsx" | "jsx" => Some("zipp_lang_ts"),
            "php" => Some("zipp_lang_php"),
            "rs" | "rust" => Some("zipp_lang_rust"),
            "py" | "python" => Some("zipp_lang_python"),
            "lua" => Some("zipp_lang_lua"),
            "node" => Some("zipp_plugin_node"),
            "wasm" | "webassembly" => Some("zipp_plugin_wasm"),
            "gpu" => Some("zipp_plugin_gpu"),
            _ => None,
        };
        if let Some(stem) = fast_stem {
            if let Ok(idx) = self.load_by_stem_idx(stem) {
                return Ok(&self.loaded[idx]);
            }
        }
        // Fallback: discover all installed plugins (supports any 3rd-party plugin!).
        let _ = self.discover_all();
        if let Some(idx) = self.loaded.iter().position(|p| p.matches_name(name)) {
            return Ok(&self.loaded[idx]);
        }
        Err(format!(
            "no ZIPP plugin found for language `{name}`. Place its plugin library in `<zipp>/plugins/` or set `ZIPP_PLUGIN_DIR`."
        ))
    }

    /// Resolve a language plugin by file extension (e.g. `"php"`, `"rs"`, `"py"`, `"ts"`, `"lua"`).
    pub fn find_by_extension(&mut self, ext: &str) -> Option<&LoadedPlugin> {
        let e = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        let fast_stem = match e.as_str() {
            "ts" | "mts" | "cts" | "tsx" | "jsx" => Some("zipp_lang_ts"),
            "php" | "phtml" => Some("zipp_lang_php"),
            "rs" => Some("zipp_lang_rust"),
            "py" | "pyw" => Some("zipp_lang_python"),
            "lua" => Some("zipp_lang_lua"),
            _ => None,
        };
        if let Some(stem) = fast_stem {
            if let Ok(idx) = self.load_by_stem_idx(stem) {
                return Some(&self.loaded[idx]);
            }
        }
        let _ = self.discover_all();
        self.loaded
            .iter()
            .position(|p| p.matches_extension(&e))
            .map(|i| &self.loaded[i])
    }

    /// Resolve a language plugin by shebang command basename.
    pub fn find_by_shebang(&mut self, cmd: &str) -> Option<&LoadedPlugin> {
        let _ = self.discover_all();
        self.loaded
            .iter()
            .position(|p| p.matches_shebang(cmd))
            .map(|i| &self.loaded[i])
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

fn is_plugin_filename(path: &Path) -> bool {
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

fn default_plugin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(env_dirs) = std::env::var("ZIPP_PLUGIN_DIR") {
        let sep = if cfg!(windows) { ';' } else { ':' };
        for part in env_dirs.split(sep) {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                dirs.push(PathBuf::from(trimmed));
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            dirs.push(exe_dir.join("plugins"));
            dirs.push(exe_dir.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("plugins"));
    }
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        dirs.push(PathBuf::from(home).join(".zipp").join("plugins"));
    }
    // Deduplicate preserving priority order.
    let mut unique = Vec::new();
    for d in dirs {
        if !unique.contains(&d) {
            unique.push(d);
        }
    }
    unique
}

// ---- Platform OS dynamic library bindings (zero external dependencies) ----

#[cfg(windows)]
unsafe fn os_dlopen(path: &Path) -> Result<*mut c_void, String> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(lpLibFileName: *const u16) -> *mut c_void;
        fn GetLastError() -> u32;
    }
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let h = unsafe { LoadLibraryW(wide.as_ptr()) };
    if h.is_null() {
        let err = unsafe { GetLastError() };
        Err(format!(
            "LoadLibraryW failed for {} (Win32 error {err})",
            path.display()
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
unsafe fn os_dlopen(path: &Path) -> Result<*mut c_void, String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn dlopen(filename: *const i8, flags: i32) -> *mut c_void;
        fn dlerror() -> *const i8;
    }
    const RTLD_NOW: i32 = 2;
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
        Err(format!("dlopen failed for {}: {err}", path.display()))
    } else {
        Ok(h)
    }
}

#[cfg(unix)]
unsafe fn os_dlsym(handle: *mut c_void, symbol_nul: &[u8]) -> Option<*const c_void> {
    extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const i8) -> *const c_void;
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
    extern "C" {
        fn dlclose(handle: *mut c_void) -> i32;
    }
    unsafe {
        let _ = dlclose(handle);
    }
}
