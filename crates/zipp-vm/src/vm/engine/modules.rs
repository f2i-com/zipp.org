// Split out of the former monolithic parent file by tools/split_rs.py.
// Pure code move: `use super::*` keeps the parent module's imports in
// scope, and items are widened to pub(crate) so the pieces still see
// each other. No logic changed.
#![allow(unused_imports)]
use super::*;
use std::io::Read as _;

const MODULE_NOT_FOUND: &str = "TypeError: module not found";

type ResolvedImports<'a> = rustc_hash::FxHashMap<&'a str, std::path::PathBuf>;

// Confined loaders are used for hostile input. Keep the graph independently
// bounded even when every individual source is below `module_max_bytes`.
// These limits deliberately do not affect the unrestricted compatibility
// loader used by the regular CLI and test262.
const CONFINED_MODULE_COUNT_LIMIT: usize = 256;
const CONFINED_MODULE_TOTAL_BYTES_LIMIT: u64 = 64 * 1024 * 1024;
const CONFINED_MODULE_RECURSION_LIMIT: u32 = 64;
const _: () = {
    assert!(CONFINED_MODULE_COUNT_LIMIT == 256);
    assert!(CONFINED_MODULE_TOTAL_BYTES_LIMIT == 67_108_864);
    assert!(CONFINED_MODULE_RECURSION_LIMIT == 64);
};

#[cfg(not(feature = "wasm-no-fs-loader"))]
#[cold]
#[inline(never)]
fn err_module_size_limit(limit: u64) -> Thrown {
    Thrown::join(&[
        "RangeError: module exceeds the sandbox size limit of ",
        &limit.to_string(),
        " bytes",
    ])
}

#[allow(dead_code)]
#[cold]
#[inline(never)]
fn err_resolve_spec(spec: &str) -> Thrown {
    Thrown::join(&["TypeError: Failed to resolve module specifier '", spec, "'"])
}

#[allow(dead_code)]
#[cold]
#[inline(never)]
fn err_no_export(spec: &str, name: &str) -> Thrown {
    Thrown::join(&[
        "SyntaxError: The requested module '",
        spec,
        "' does not provide an export named '",
        name,
        "'",
    ])
}

/// A module file's JavaScript.
pub(crate) struct ModuleText {
    pub(crate) text: crate::lang::dialect::JsText,
    /// Its syntax tree, when finding out that it is a module already had to
    /// parse it as one.
    pub(crate) module: Option<crate::parse::ast::Program>,
}

impl ModuleText {
    /// The syntax tree of the module at `path`, this its text.
    fn parse(&mut self, path: &std::path::Path) -> Result<crate::parse::ast::Program, Thrown> {
        match self.module.take() {
            Some(ast) => Ok(ast),
            None => crate::lang::ts::parse_module_file(path, &self.text.code).map_err(|f| {
                // A JavaScript module's error has been its message alone.
                if !crate::lang::ts::is_dialect_path(path) {
                    return Thrown(f.message);
                }
                let url = file_url(path);
                Thrown(f.located(&self.text.code, Some(&url)))
            }),
        }
    }
}

/// `\\?\C:\x`, what `canonicalize` gives on Windows, as `C:\x`.
pub(crate) fn strip_verbatim(path: &std::path::Path) -> std::path::PathBuf {
    match path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with(r"UNC\") => rest.into(),
        _ => path.to_path_buf(),
    }
}

/// An absolute path as a `file:` URL, as Node's `url.pathToFileURL(path).href`
/// writes it (and so `import.meta.url`): on Windows `\` is a separator and a
/// verbatim `\\?\` prefix is dropped, a UNC server becomes the URL's host, and
/// what a URL path may not hold literally is percent-encoded: `%`, space, `"`,
/// `#`, `<`, `>`, `?`, `` ` ``, `{`, `}` (and `\` off Windows), control
/// characters and every byte of a non-ASCII character.
#[cfg(not(feature = "wasm-no-fs-loader"))]
pub(crate) fn file_url(path: &std::path::Path) -> String {
    #[cfg(windows)]
    let text = {
        let t = path.to_string_lossy().replace('\\', "/");
        if let Some(rest) = t.strip_prefix("//?/UNC/") {
            format!("//{rest}")
        } else if let Some(rest) = t.strip_prefix("//?/") {
            rest.to_string()
        } else {
            t
        }
    };
    #[cfg(not(windows))]
    let text = path.to_string_lossy().into_owned();
    let mut url = String::from("file://");
    let path_part = if let Some(rest) = text.strip_prefix("//") {
        let (server, rest) = rest.split_once('/').unwrap_or((rest, ""));
        url.push_str(server);
        format!("/{rest}")
    } else if text.starts_with('/') {
        text
    } else {
        format!("/{text}")
    };
    for b in path_part.bytes() {
        match b {
            0..=0x1F | 0x7F..=0xFF | b' ' | b'"' | b'#' | b'%' | b'<' | b'>' | b'?' | b'`' | b'{' | b'}' => {
                url.push_str(&format!("%{b:02X}"));
            }
            #[cfg(not(windows))]
            b'\\' => url.push_str("%5C"),
            _ => url.push(b as char),
        }
    }
    url
}

#[cfg(all(test, not(feature = "wasm-no-fs-loader")))]
mod file_url_tests {
    use super::file_url;
    use std::path::Path;

    #[cfg(windows)]
    #[test]
    fn windows_paths_as_node_writes_them() {
        assert_eq!(file_url(Path::new(r"C:\a b\x.mjs")), "file:///C:/a%20b/x.mjs");
        assert_eq!(file_url(Path::new(r"\\?\C:\x\y.mjs")), "file:///C:/x/y.mjs");
        assert_eq!(file_url(Path::new(r"\\server\share\f.mjs")), "file://server/share/f.mjs");
        assert_eq!(file_url(Path::new(r"\\?\UNC\server\share\f.mjs")), "file://server/share/f.mjs");
        assert_eq!(
            file_url(Path::new(r"C:\d #1 %é\{q}?`<>.mjs")),
            "file:///C:/d%20%231%20%25%C3%A9/%7Bq%7D%3F%60%3C%3E.mjs"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn posix_paths_as_node_writes_them() {
        assert_eq!(file_url(Path::new("/tmp/a b/x.mjs")), "file:///tmp/a%20b/x.mjs");
        assert_eq!(file_url(Path::new("/tmp/back\\slash.mjs")), "file:///tmp/back%5Cslash.mjs");
        assert_eq!(
            file_url(Path::new("/d #1 %é/{q}?`<>.mjs")),
            "file:///d%20%231%20%25%C3%A9/%7Bq%7D%3F%60%3C%3E.mjs"
        );
    }
}

fn lexical_module_path(raw_path: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut path = std::path::PathBuf::new();
    for component in raw_path.components() {
        match component {
            std::path::Component::Prefix(prefix) => path.push(prefix.as_os_str()),
            std::path::Component::RootDir => path.push(component.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !path.pop() {
                    return None;
                }
            }
            std::path::Component::Normal(part) => path.push(part),
        }
    }
    Some(path)
}

fn lexically_confined(root: &std::path::Path, raw_path: &std::path::Path) -> bool {
    lexical_module_path(raw_path).is_some_and(|path| path.starts_with(root))
}

#[cfg(test)]
thread_local! {
    /// Loader canonicalize syscalls made on this thread (tests only).
    static CANONICALIZE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A top-level statement whose evaluation is unobservable whenever it runs:
/// a declaration of functions or of literal bindings, which reads no other
/// module and calls nothing (see `ModuleStaticExports::inert`).
fn inert_stmt(s: &crate::parse::ast::Stmt) -> bool {
    use crate::parse::ast::{ExportDecl, ExportDefault, Stmt};
    let decl = |d: &crate::parse::ast::VarDecl| d.decls.iter().all(|x| x.init.as_ref().is_none_or(inert_expr));
    match s {
        Stmt::Empty | Stmt::FnDecl(_) => true,
        Stmt::VarDecl(d) => decl(d),
        Stmt::Export(e) => match &**e {
            ExportDecl::Decl(d) => match &**d {
                Stmt::FnDecl(_) => true,
                Stmt::VarDecl(v) => decl(v),
                _ => false,
            },
            ExportDecl::Named { source: None, .. } => true,
            ExportDecl::Default(ExportDefault::Function(_)) => true,
            ExportDecl::Default(ExportDefault::Expr(x)) => inert_expr(x),
            _ => false,
        },
        _ => false,
    }
}

/// A literal, or a function, which evaluating reads and calls nothing.
fn inert_expr(e: &crate::parse::ast::Expr) -> bool {
    use crate::parse::ast::{ArrayElem, Expr, ObjectMember, PropKey};
    match e {
        Expr::Num(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null | Expr::BigInt(_) => true,
        Expr::Function(_) | Expr::Arrow(_) => true,
        Expr::Template(t) => t.exprs.is_empty(),
        Expr::Array(items, _) => items.iter().flatten().all(|i| matches!(i, ArrayElem::Expr(x) if inert_expr(x))),
        Expr::Object(members, _) => members.iter().all(|m| match m {
            ObjectMember::Prop { key, value, .. } => !matches!(key, PropKey::Computed(_)) && inert_expr(value),
            ObjectMember::Method { key, .. } | ObjectMember::Get { key, .. } | ObjectMember::Set { key, .. } => {
                !matches!(key, PropKey::Computed(_))
            }
            ObjectMember::Spread(_) => false,
        }),
        _ => false,
    }
}

/// What a module's source says about one export name (`Vm::static_export`).
enum StaticExport {
    /// The module binds it itself (a `var` or another declaration).
    Own { is_var: bool },
    /// Through a re-export or `export *`: only loading the module settles it.
    Indirect,
    /// The module does not export it.
    Absent,
}

fn canonical_module_path(
    root: Option<&std::path::Path>,
    raw_path: &std::path::Path,
) -> Result<std::path::PathBuf, Thrown> {
    // Reject lexical escapes before touching the filesystem. Besides avoiding
    // an existence oracle, this prevents a Windows UNC/prefix escape from
    // triggering network resolution during canonicalization.
    if let Some(root) = root {
        if !lexically_confined(root, raw_path) {
            return Err(Thrown(MODULE_NOT_FOUND.into()));
        }
    }
    #[cfg(test)]
    CANONICALIZE_CALLS.with(|c| c.set(c.get() + 1));
    // A missing file may be one TypeScript names another way: `./x` for
    // `./x.ts`, `./x.js` for `./x.ts` (`lang::ts::resolve_candidates`).
    let path = match std::fs::canonicalize(raw_path) {
        Ok(path) => path,
        Err(_) => crate::lang::ts::resolve_candidates(raw_path)
            .into_iter()
            .filter(|p| root.is_none_or(|root| lexically_confined(root, p)))
            .find_map(|p| std::fs::canonicalize(p).ok().filter(|p| p.is_file()))
            .ok_or_else(|| Thrown(MODULE_NOT_FOUND.into()))?,
    };
    if root.is_some_and(|root| !path.starts_with(root)) {
        return Err(Thrown(MODULE_NOT_FOUND.into()));
    }
    Ok(path)
}

#[cfg(all(test, target_os = "windows"))]
mod lexical_tests {
    use super::lexically_confined;

    #[test]
    fn windows_prefixes_and_parent_escapes_are_rejected_without_io() {
        let root = std::path::Path::new(r"C:\sandbox");

        assert!(lexically_confined(
            root,
            std::path::Path::new(r"C:\sandbox\dir\..\ok.mjs")
        ));
        assert!(!lexically_confined(
            root,
            std::path::Path::new(r"C:\sandbox\..\secret.mjs")
        ));
        assert!(!lexically_confined(
            root,
            std::path::Path::new(r"C:\sandbox-other\secret.mjs")
        ));
        assert!(!lexically_confined(
            root,
            std::path::Path::new(r"D:\sandbox\secret.mjs")
        ));
        assert!(!lexically_confined(
            root,
            std::path::Path::new(r"C:relative\secret.mjs")
        ));
        assert!(!lexically_confined(
            root,
            std::path::Path::new(r"\\server\share\secret.mjs")
        ));
    }
}

// The standalone WASM host cannot reach filesystem or deferred-module loading.
// Keep these helpers available to native embedders and direct loader tests.
#[cfg_attr(feature = "wasm-no-fs-loader", allow(dead_code))]
impl<'p> Vm<'p> {
    pub(crate) fn specifier_path_cached(
        &mut self,
        dir: Option<&std::path::Path>,
        spec: &str,
    ) -> std::path::PathBuf {
        // Relative specifiers need only a join. Caching that would allocate
        // an owned directory and specifier even on hits. The result still
        // goes through resolve_module_path for confinement and TS fallback.
        if spec.starts_with("./")
            || spec.starts_with("../")
            || spec.starts_with(".\\")
            || spec.starts_with("..\\")
        {
            return match dir {
                Some(dir) => dir.join(spec),
                None => spec.into(),
            };
        }
        let key = (dir.map(std::path::Path::to_path_buf), spec.to_string());
        if let Some(hit) = self.module_spec_memo.get(&key) {
            return hit.clone();
        }
        let resolved = crate::vm::node::resolve::specifier_path(dir, spec);
        self.module_spec_memo.insert(key, resolved.clone());
        resolved
    }

    fn is_real_non_symlink_dir(&mut self, dir: &std::path::Path) -> bool {
        if let Some(&ok) = self.module_real_dirs.get(dir) {
            return ok;
        }
        let ok = std::fs::symlink_metadata(dir)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir());
        self.module_real_dirs.insert(dir.to_path_buf(), ok);
        ok
    }

    /// Lexically collapse `.` and `..` in `raw_path` ONLY when every popped
    /// directory component is verified not to be a symlink. Returns `None` if
    /// `raw_path` had no `.`/`..` to collapse or any popped directory may be a
    /// symlink.
    fn safe_collapse_relative_path(
        &mut self,
        raw_path: &std::path::Path,
    ) -> Option<std::path::PathBuf> {
        let mut had_dot = false;
        for c in raw_path.components() {
            if matches!(
                c,
                std::path::Component::CurDir | std::path::Component::ParentDir
            ) {
                had_dot = true;
                break;
            }
        }
        if !had_dot {
            return None;
        }
        let mut path = std::path::PathBuf::new();
        for component in raw_path.components() {
            match component {
                std::path::Component::Prefix(prefix) => path.push(prefix.as_os_str()),
                std::path::Component::RootDir => path.push(component.as_os_str()),
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    if !self.is_real_non_symlink_dir(&path) || !path.pop() {
                        return None;
                    }
                }
                std::path::Component::Normal(part) => path.push(part),
            }
        }
        Some(path)
    }

    /// Canonicalize a resolved existing file path using `module_canon_memo`
    /// (and symlink-verified `.`/`..` collapse) so repeated `require()` calls
    /// avoid redundant OS canonicalization syscalls.
    #[cfg(feature = "node")]
    pub(crate) fn canonicalize_cached_node_file(&mut self, p: std::path::PathBuf) -> std::path::PathBuf {
        if let Some(hit) = self.module_canon_memo.get(&p) {
            return hit.clone();
        }
        let collapsed = self.safe_collapse_relative_path(&p);
        if let Some(ref cpath) = collapsed {
            if let Some(hit) = self.module_canon_memo.get(cpath) {
                let hit = hit.clone();
                self.module_canon_memo.insert(p, hit.clone());
                return hit;
            }
        }
        let target = collapsed.as_deref().unwrap_or(p.as_path());
        let canon = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
        self.module_canon_memo.insert(p, canon.clone());
        if let Some(cpath) = collapsed {
            self.module_canon_memo.insert(cpath, canon.clone());
        }
        self.module_canon_memo.insert(canon.clone(), canon.clone());
        canon
    }

    /// On Windows, canonicalizing each sibling opens each file once before
    /// we open it again to read it. A directory listing already contains
    /// the exact long names and attributes of regular files. Only seed the
    /// existing memo for those requests, during this module's resolution.
    #[cfg(all(windows, not(feature = "safe-sandbox")))]
    fn resolve_siblings(&mut self, dir: &std::path::Path, imports: &[crate::bytecode::ImportEntry]) {
        use std::os::windows::fs::MetadataExt;
        use std::path::{Component, Prefix};

        const MIN_FILES: usize = 6;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if imports.len() < MIN_FILES || self.module_root.is_some() || self.module_max_bytes.is_some()
        {
            return;
        }
        // Only ordinary relative paths from a canonical drive path. A named
        // stream, device, URL or wildcard must never become a directory query.
        if !matches!(dir.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::VerbatimDisk(_)))
        {
            return;
        }
        let mut groups = rustc_hash::FxHashMap::default();
        for e in imports {
            let spec = e.specifier.as_str();
            if !(spec.starts_with("./") || spec.starts_with("../"))
                || !spec.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
                || spec.ends_with('/')
                || spec.ends_with('.')
            {
                continue;
            }
            let raw = dir.join(spec);
            if self.module_canon_memo.contains_key(&raw) {
                continue;
            }
            if let (Some(parent), Some(name)) = (raw.parent(), raw.file_name()) {
                groups.entry(parent.to_path_buf())
                    .or_insert_with(rustc_hash::FxHashSet::default)
                    .insert(name.to_os_string());
            }
        }
        for (parent, mut names) in groups {
            if names.len() < MIN_FILES {
                continue;
            }
            // An aliased parent, an absent name, a different case/8.3
            // spelling or a reparse point takes the normal per-file path.
            #[cfg(test)]
            CANONICALIZE_CALLS.with(|c| c.set(c.get() + 1));
            if !std::fs::canonicalize(&parent).is_ok_and(|p| p == parent) {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&parent) else {
                continue;
            };
            for entry in entries.take(names.len().saturating_mul(8).min(512)).flatten() {
                let name = entry.file_name();
                if names.remove(&name) && entry.metadata().is_ok_and(|m| {
                    m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
                }) {
                    let path = parent.join(name);
                    self.module_canon_memo.entry(path.clone()).or_insert(path);
                }
                if names.is_empty() {
                    break;
                }
            }
        }
    }

    pub(crate) fn resolve_module_path(
        &mut self,
        raw_path: &std::path::Path,
    ) -> Result<std::path::PathBuf, Thrown> {
        // Node's builtins (`node:fs`) are no files.
        if raw_path.to_str().is_some_and(|s| s.starts_with("node:")) {
            return Ok(raw_path.to_path_buf());
        }
        // Once per requested path: a module importing fifty names from one
        // specifier resolved it fifty times, each a filesystem call.
        if let Some(c) = self.module_canon_memo.get(raw_path) {
            return Ok(c.clone());
        }
        // Sibling relative imports (`../interface/node.js` from 70 files in
        // `esm/html/`) collapse to the same canonical path once the popped
        // directory is proven non-symlink, avoiding repeated `canonicalize`.
        let collapsed = self.safe_collapse_relative_path(raw_path);
        if let Some(ref lex) = collapsed {
            if let Some(c) = self.module_canon_memo.get(lex).cloned() {
                if self.module_root.as_deref().is_none_or(|r| c.starts_with(r)) {
                    self.module_canon_memo.insert(raw_path.to_path_buf(), c.clone());
                    return Ok(c);
                }
            }
        }
        let c = canonical_module_path(self.module_root.as_deref(), raw_path)?;
        self.module_canon_memo.insert(raw_path.to_path_buf(), c.clone());
        if let Some(lex) = collapsed {
            self.module_canon_memo.entry(lex).or_insert_with(|| c.clone());
        }
        self.module_canon_memo.entry(c.clone()).or_insert_with(|| c.clone());
        Ok(c)
    }

    /// Run one recursive loader operation under the confined graph-depth cap.
    /// The closure shape makes decrementing unconditional on every ordinary
    /// error return; unrestricted loading does not touch the counter.
    fn with_confined_module_depth<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, Thrown>,
    ) -> Result<T, Thrown> {
        if self.module_root.is_none() {
            return f(self);
        }
        if self.module_load_depth >= CONFINED_MODULE_RECURSION_LIMIT {
            return Err(Thrown::from_static(
                "RangeError: sandbox module recursion limit of 64 exceeded",
            ));
        }
        self.module_load_depth += 1;
        let result = f(self);
        self.module_load_depth -= 1;
        result
    }

    fn read_module_bytes(&mut self, path: &std::path::Path) -> Result<Vec<u8>, Thrown> {
        let Some(limit) = self.module_max_bytes else {
            return std::fs::read(path).map_err(|_| Thrown(MODULE_NOT_FOUND.into()));
        };
        let already_seen = self.module_read_bytes.contains_key(path);
        if !already_seen && self.module_read_bytes.len() >= CONFINED_MODULE_COUNT_LIMIT {
            return Err(Thrown::from_static(
                "RangeError: sandbox module count limit of 256 exceeded",
            ));
        }
        let meta = std::fs::metadata(path).map_err(|_| Thrown::from_static(MODULE_NOT_FOUND))?;
        if meta.len() > limit {
            return Err(err_module_size_limit(limit));
        }
        let file = std::fs::File::open(path).map_err(|_| Thrown::from_static(MODULE_NOT_FOUND))?;
        let mut bytes = Vec::new();
        file.take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Thrown::from_static(MODULE_NOT_FOUND))?;
        if bytes.len() as u64 > limit {
            return Err(err_module_size_limit(limit));
        }

        // Charge a canonical path once at its observed high-water mark. This
        // closes both the many-small-files attack and a mutate-between-reads
        // variant without double-charging ordinary repeated/typed reads.
        let observed = bytes.len() as u64;
        let previous = self.module_read_bytes.get(path).copied().unwrap_or(0);
        let growth = observed.saturating_sub(previous);
        let new_total = self
            .module_total_bytes
            .checked_add(growth)
            .filter(|&n| n <= CONFINED_MODULE_TOTAL_BYTES_LIMIT)
            .ok_or_else(|| {
                Thrown::from_static(
                    "RangeError: sandbox aggregate module size limit of 67108864 bytes exceeded",
                )
            })?;
        if !already_seen || observed > previous {
            self.module_read_bytes
                .insert(path.to_path_buf(), observed.max(previous));
            self.module_total_bytes = new_total;
        }
        Ok(bytes)
    }

    fn read_module_text(&mut self, path: &std::path::Path) -> Result<String, Thrown> {
        String::from_utf8(self.read_module_bytes(path)?)
            .map_err(|_| Thrown(MODULE_NOT_FOUND.into()))
    }

    /// The JavaScript of the file `path`: what was read of it ahead of its
    /// load (`module_texts`), else its text, which the host compiles when it
    /// is another language's (`lang::dialect`).
    pub(crate) fn module_text(&mut self, path: &std::path::Path) -> Result<ModuleText, Thrown> {
        if !self.module_texts.is_empty() {
            if let Some(read) = self.module_texts.remove(&strip_verbatim(path)) {
                return Ok(read);
            }
        }
        let code = self.read_module_text(path)?;
        let text = if crate::lang::dialect::wanted(path) {
            crate::lang::dialect::compile(path, &code).map_err(Thrown)?
        } else {
            crate::lang::dialect::JsText::plain(code)
        };
        Ok(ModuleText { text, module: None })
    }

    /// Have the import of `path` that follows load `read`, parsed as an ES
    /// module, whatever its name says and whether or not the file exists.
    pub(crate) fn set_module_entry(&mut self, path: &std::path::Path, read: ModuleText) {
        let canon = match self.resolve_module_path(path) {
            Ok(canon) => canon,
            Err(_) => {
                let canon = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
                self.module_canon_memo.insert(path.to_path_buf(), canon.clone());
                canon
            }
        };
        self.keep_module_text(&canon, read);
    }

    /// Whether the text kept for `path` is already parsed as an ES module.
    #[cfg(feature = "node")]
    pub(crate) fn known_module(&self, path: &std::path::Path) -> bool {
        !self.module_texts.is_empty()
            && self.module_texts.get(&strip_verbatim(path)).is_some_and(|read| read.module.is_some())
    }

    /// Have [`Vm::module_text`] give `read` for `path`.
    pub(crate) fn keep_module_text(&mut self, path: &std::path::Path, read: ModuleText) {
        self.module_texts.insert(strip_verbatim(path), read);
    }

    /// The syntax tree of the module at canonical `path`, for what is asked
    /// of it apart from its load. Its compiled text waits for that load; a
    /// JavaScript file's is read again.
    fn peek_module(&mut self, path: &std::path::Path) -> Result<(crate::lang::dialect::JsText, crate::parse::ast::Program), Thrown> {
        let mut read = self.module_text(path)?;
        let ast = read.parse(path)?;
        if crate::lang::dialect::wanted(path) {
            let text = read.text.clone();
            self.keep_module_text(path, read);
            return Ok((text, ast));
        }
        Ok((read.text, ast))
    }

    /// Allocate a fresh live global slot from the eval pool (UNINITIALIZED),
    /// for module-loader bookkeeping (canonical namespace/source binding slots).
    pub(crate) fn alloc_module_shared_slot(&mut self) -> Result<u32, Thrown> {
        self.alloc_global_pool_slot(Value::UNINITIALIZED, "module bindings")
    }

    /// The CANONICAL live slot of `canon`'s namespace binding, created on
    /// demand (the VALUE fills in when the namespace is registered/imported).
    /// One slot per module ⇒ slot identity == the spec's (module, ~namespace~)
    /// ResolvedBinding identity, which the `export *` ambiguity check compares.
    pub(crate) fn module_ns_slot(&mut self, canon: &std::path::Path) -> Result<u32, Thrown> {
        if let Some(&s) = self.module_ns_slots.get(canon) {
            return Ok(s);
        }
        let s = self.alloc_module_shared_slot()?;
        self.module_ns_slots.insert(canon.to_path_buf(), s);
        Ok(s)
    }

    /// The CANONICAL live slot of `key`'s ModuleSource binding (`import
    /// source`), creating the source object on first request (its prototype
    /// is `module_source_proto`, whose own is %AbstractModuleSource%.prototype).
    /// `key` is the canonical target path, or the
    /// synthetic `<module source>` host-module key (test262: every
    /// `<module source>` request resolves to ONE shared module record).
    pub(crate) fn module_source_slot(&mut self, key: &std::path::Path) -> Result<u32, Thrown> {
        if let Some(&s) = self.module_source_slots.get(key) {
            return Ok(s);
        }
        let s = self.alloc_module_shared_slot()?;
        let idx = self
            .heap
            .alloc(HeapObj::Object(Box::new(crate::heap::ObjMap::new())));
        if self.module_source_proto != 0 {
            self.proto_of
                .insert(idx, Value::heap(self.module_source_proto));
        }
        self.globals[s as usize] = Value::heap(idx);
        self.bump_global_gen(s);
        self.module_source_slots.insert(key.to_path_buf(), s);
        Ok(s)
    }

    /// OWN exports (exported name → live slot) of a PREPARED module program,
    /// in source order; registers the namespace's name→slot map and the
    /// in-flight own-exports map (cycle resolution reads both).
    pub(crate) fn register_module_own(
        &mut self,
        ns_idx: u32,
        path: &std::path::Path,
        exports: &[(String, Option<u32>)],
        gmap: &[u32],
    ) -> Vec<(String, u32)> {
        let mut full: Vec<(String, u32)> = Vec::with_capacity(exports.len());
        let mut own_map = super::super::ExportSlots::default();
        for (exported, slot) in exports {
            if let Some(i) = *slot {
                let live = gmap[i as usize];
                full.push((exported.clone(), live));
                own_map.insert(exported.clone(), live);
            }
        }
        self.register_module_namespace(ns_idx, own_map.clone());
        self.module_own.insert(path.to_path_buf(), own_map);
        full
    }

    /// Recursively load + LINK a MODULE file for a dynamic `import()`, returning its
    /// (fully-linked) Module Namespace exotic. Cached by canonical path so a re-import
    /// (or a cycle) yields the SAME namespace. Steps: (1) cache hit → return; (2) read
    /// + compile as a module (strict); a real `import` decl / `export * as ns` → reject
    /// (unlinkable); (3) run the body in its own per-module env → OWN export live slots;
    /// (4) mark in-progress (module_own) and resolve `export … from` / `export *`
    /// re-exports by recursively loading the dependency and pointing this namespace's
    /// names at the dependency's live slots; (5) build + cache the namespace. A parse/
    /// compile error, a missing dependency, or a throw during evaluation propagates as
    /// `Err`. The given `path` is canonicalized; relative re-export specifiers resolve
    /// against the module's own directory.
    ///
    /// This entry runs the load as a FRESH Evaluate() invocation — a dynamic
    /// `import()`, a deferred-namespace trigger, the entry load. It gets a
    /// DFS stack segment of its own: nothing an outer body left on the
    /// stack counts as EVALUATING for its cycle bookkeeping. A static
    /// request edge of a link in flight goes through `import_module_dep`.
    pub(crate) fn import_module(
        &mut self,
        raw_path: &std::path::Path,
        mtype: Option<&str>,
    ) -> Result<Value, Thrown> {
        self.require_external_code_enabled()?;
        self.with_fresh_dfs_segment(|vm| {
            vm.with_confined_module_depth(|vm| vm.import_module_inner(raw_path, mtype))
        })
    }

    /// The directory a dynamic `import()` / `import.defer()` specifier resolves
    /// against: the REFERRER's, as static imports already do (`dir.join`).
    /// Code of a loader-installed module is found by its function-id range;
    /// main-program code is the entry script (the VM-wide base directory).
    /// Code compiled at run time (`eval`, `new Function`) has neither, so the
    /// nearest activation below it that does decides — the code that is
    /// running it, which is the code that created it in every ordinary shape.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    pub(crate) fn dynamic_import_base_dir(&self, func_id: u32) -> Option<std::path::PathBuf> {
        let owner = |fid: u32| -> Option<Option<u32>> {
            if let Some(&(_, _, ns)) = self
                .module_func_ranges
                .iter()
                .find(|&&(s, e, ns)| fid >= s && fid < e && ns != u32::MAX)
            {
                Some(Some(ns))
            } else if (fid as usize) < self.main_func_count {
                Some(None)
            } else {
                None
            }
        };
        let module = owner(func_id)
            .or_else(|| self.frames.iter().rev().find_map(|f| owner(f.func)))
            .flatten();
        if let Some(ns) = module {
            let ns = Value::heap(ns);
            if let Some((path, _)) = self.module_cache.iter().find(|(_, v)| **v == ns) {
                if let Some(dir) = path.parent() {
                    return Some(dir.to_path_buf());
                }
            }
        }
        self.module_base_dir.clone()
    }

    /// `import.meta.url` of the module whose namespace is `ns`: the `file:`
    /// URL of the path the loader cached it under. `None` for code no file
    /// was loaded for. Under a confined loader the URL is the path below the
    /// root (`file:///lib/util.mjs`), as its errors name no host path either:
    /// untrusted code learns nothing of where the host keeps its files, and
    /// a URL resolved against it still names the files beside it.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    pub(crate) fn module_url(&self, ns: u32) -> Option<String> {
        let ns = Value::heap(ns);
        let (path, _) = self.module_cache.iter().find(|(_, v)| **v == ns)?;
        match &self.module_root {
            Some(root) => {
                let below = path.strip_prefix(root).ok()?;
                Some(file_url(&std::path::Path::new("/").join(below)))
            }
            None => Some(file_url(path)),
        }
    }

    /// `import.meta.resolve(specifier[, parent])`: resolves `specifier` using
    /// the same ESM resolution rules as `import` and returns its URL string
    /// (`node:<name>` for Node builtins, `file://...` for files and packages).
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    pub(crate) fn import_meta_resolve(
        &mut self,
        state: &[Value],
        args: &[Value],
    ) -> Result<Value, Thrown> {
        use crate::vm::node::resolve::{
            file_url_path, resolve_meta_specifier, MetaResolution, MetaResolveError,
        };
        let throw_coded = |vm: &mut Self, msg: String, code: &str| -> Thrown {
            let err = vm.error_from_thrown(&msg);
            if err.is_heap() {
                let code_val = vm.with_host_roots(&[err], |vm| vm.alloc_str(code.to_string()));
                let _ = vm.set_prop(err, "code", code_val, false);
            }
            vm.pending_throw = Some(err);
            Thrown(msg)
        };
        self.require_external_code_enabled()?;
        let a0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        let a1 = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let spec = self.to_js_string(a0)?;

        // Determine the parent directory to resolve against.
        let ns_idx = state.first().map(|v| v.as_f64() as u32).unwrap_or(0);
        let own_path = self
            .module_cache
            .iter()
            .find(|(_, v)| **v == Value::heap(ns_idx))
            .map(|(p, _)| p.clone());
        let base_dir: Option<std::path::PathBuf> = if a1 != Value::UNDEFINED {
            let parent_str = self.to_js_string(a1)?;
            let Some(mut p) = file_url_path(&parent_str) else {
                return Err(throw_coded(
                    self,
                    format!("TypeError: Invalid base URL: {parent_str}"),
                    "ERR_INVALID_URL",
                ));
            };
            if let Some(root) = &self.module_root {
                let rel = p.strip_prefix("/").unwrap_or(&p);
                p = root.join(rel);
                if !lexically_confined(root, &p) {
                    return Err(throw_coded(
                        self,
                        format!("Error: Cannot find module '{spec}'"),
                        "ERR_MODULE_NOT_FOUND",
                    ));
                }
            }
            let before_qh = parent_str.split(['?', '#']).next().unwrap_or("");
            if before_qh.ends_with('/') {
                Some(p)
            } else {
                Some(p.parent().unwrap_or(std::path::Path::new(".")).to_path_buf())
            }
        } else {
            own_path
                .as_deref()
                .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
                .or_else(|| self.module_base_dir.clone())
        };

        let confined = self.module_root.is_some();
        match resolve_meta_specifier(base_dir.as_deref(), &spec, confined) {
            Ok(MetaResolution::Url(url)) => Ok(self.alloc_str(url)),
            Ok(MetaResolution::Path(raw_path, suffix)) => {
                let resolved = if let Some(root) = self.module_root.clone() {
                    if !lexically_confined(&root, &raw_path) {
                        return Err(throw_coded(
                            self,
                            format!("Error: Cannot find module '{spec}'"),
                            "ERR_MODULE_NOT_FOUND",
                        ));
                    }
                    let final_path = match std::fs::canonicalize(&raw_path) {
                        Ok(c) if c.starts_with(&root) => c,
                        Ok(_) => {
                            return Err(throw_coded(
                                self,
                                format!("Error: Cannot find module '{spec}'"),
                                "ERR_MODULE_NOT_FOUND",
                            ));
                        }
                        Err(_) => crate::lang::ts::resolve_candidates(&raw_path)
                            .into_iter()
                            .filter(|p| lexically_confined(&root, p))
                            .find_map(|p| {
                                std::fs::canonicalize(p)
                                    .ok()
                                    .filter(|p| p.is_file() && p.starts_with(&root))
                            })
                            .or_else(|| lexical_module_path(&raw_path))
                            .unwrap_or(raw_path),
                    };
                    let Ok(below) = final_path.strip_prefix(&root) else {
                        return Err(throw_coded(
                            self,
                            format!("Error: Cannot find module '{spec}'"),
                            "ERR_MODULE_NOT_FOUND",
                        ));
                    };
                    file_url(&std::path::Path::new("/").join(below))
                } else {
                    let final_path = match std::fs::canonicalize(&raw_path) {
                        Ok(c) => c,
                        Err(_) => crate::lang::ts::resolve_candidates(&raw_path)
                            .into_iter()
                            .find_map(|p| std::fs::canonicalize(p).ok().filter(|p| p.is_file()))
                            .unwrap_or_else(|| {
                                let abs = std::path::absolute(&raw_path).unwrap_or(raw_path);
                                lexical_module_path(&abs).unwrap_or(abs)
                            }),
                    };
                    file_url(&final_path)
                };
                let url = if suffix.is_empty() {
                    resolved
                } else {
                    format!("{resolved}{suffix}")
                };
                Ok(self.alloc_str(url))
            }
            Err(MetaResolveError::NotFound(msg)) => {
                let from = own_path
                    .as_deref()
                    .filter(|_| !confined)
                    .map(|p| format!(" imported from {}", p.display()))
                    .unwrap_or_default();
                Err(throw_coded(
                    self,
                    format!("Error: {msg}{from}"),
                    "ERR_MODULE_NOT_FOUND",
                ))
            }
            Err(MetaResolveError::UnsupportedScheme(msg)) => Err(throw_coded(
                self,
                format!("Error: {msg}"),
                "ERR_UNSUPPORTED_ESM_URL_SCHEME",
            )),
        }
    }

    /// `import_module` for a static request edge taken by the link in
    /// flight (InnerModuleEvaluation step 11): the same stack segment, so a
    /// dependency that reaches back into an ancestor lowers the requester's
    /// [[DFSAncestorIndex]] (see `module_dfs_edge`).
    pub(crate) fn import_module_dep(
        &mut self,
        raw_path: &std::path::Path,
        mtype: Option<&str>,
    ) -> Result<Value, Thrown> {
        self.require_external_code_enabled()?;
        self.with_confined_module_depth(|vm| vm.import_module_inner(raw_path, mtype))
    }

    /// Run `f` as a fresh Evaluate() invocation: modules pushed on the DFS
    /// stack by an enclosing evaluation are not "on this stack" inside it.
    pub(crate) fn with_fresh_dfs_segment<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let saved = self.module_dfs_seg_base;
        self.module_dfs_seg_base = self.module_dfs_next;
        let r = f(self);
        self.module_dfs_seg_base = saved;
        r
    }

    fn import_module_inner(
        &mut self,
        raw_path: &std::path::Path,
        mtype: Option<&str>,
    ) -> Result<Value, Thrown> {
        let path = self.resolve_module_path(raw_path)?;
        // A typed import is a DISTINCT module record from the same file's JS
        // module (e.g. a module importing ITSELF with { type: "text" }):
        // cached under (path, type), checked before the JS cache.
        if let Some(t) = mtype {
            if let Some(&ns) = self.typed_module_cache.get(&(path.clone(), t.to_string())) {
                return Ok(ns);
            }
        }
        if mtype.is_none() {
            if let Some(&ns) = self.module_cache.get(&path) {
                // EVALUATING-ASYNC / EVALUATED: Evaluate step 2.a redirects
                // the module to its recorded [[CycleRoot]], and
                // InnerModuleEvaluation step 2.b returns that root's
                // [[EvaluationError]] — a member of an errored component
                // re-throws the component's error even when ITS OWN body
                // finished cleanly before a peer rejected. A requester on
                // the evaluation stack fails with it (Evaluate step 9).
                if let Some(e) = self.module_cycle_error(&path) {
                    self.module_dfs_fail(e);
                    let msg = self.throw_message(e);
                    self.pending_throw = Some(e);
                    return Err(Thrown(msg));
                }
                // A cached module that SUSPENDED (top-level await) — or whose
                // component's root did — settles later importers from the
                // ROOT's still-pending promise (InnerModuleEvaluation
                // 11.c.iv/v wait on requiredModule.[[CycleRoot]]), never from
                // the incomplete namespace directly. NOT for a SELF-import
                // from the module's own (still executing) body: chaining its
                // import promise on its own body promise is a deadlock cycle
                // — the spec resolves a self-import against the in-progress
                // record directly.
                if !self.executing_modules.contains(&path) {
                    if let Some(bp) = self.module_pending_promise(&path) {
                        self.pending_module_body = Some(bp);
                    }
                }
                return Ok(ns);
            }
        }
        // A module that already FAILED evaluation re-throws the SAME error on
        // every later import (its abrupt completion is permanent); a
        // requester on the evaluation stack fails with it (Evaluate step 9).
        if let Some(&e) = self.module_errors.get(&path) {
            self.module_dfs_fail(e);
            let msg = self.throw_message(e);
            self.pending_throw = Some(e);
            return Err(Thrown(msg));
        }
        // A typed import ({type:'json'|'text'|'bytes'}) builds a synthetic
        // namespace with a single `default` export; unknown types reject.
        if let Some(t) = mtype {
            let val = match t {
                // CreateBytesModule: the raw file bytes as a Uint8Array over
                // an IMMUTABLE ArrayBuffer (read as binary — a PNG fixture is
                // not UTF-8).
                "bytes" => {
                    let bytes = self.read_module_bytes(&path)?;
                    let buf = self.heap.alloc(HeapObj::ArrayBuffer {
                        data: bytes.into(),
                        detached: false,
                    });
                    if self.arraybuffer_proto != 0 {
                        self.proto_of
                            .insert(buf, Value::heap(self.arraybuffer_proto));
                    }
                    self.immutable_buffers.insert(buf);
                    // kind 1 = Uint8Array (TA_KINDS); view over the whole buffer.
                    self.build_typed_array(1, &[Value::heap(buf)])?
                }
                "json" | "text" => {
                    let text = self.read_module_text(&path)?;
                    match t {
                        "json" => self.json_parse(text.as_bytes())?,
                        _ => self.alloc_str(text),
                    }
                }
                _ => return Err(Thrown::join(&["TypeError: unsupported module type '", t, "'"])),
            };
            // Keep the globals backing allocation immovable. Native code pins
            // its base for an activation and JIT property ways may point at a
            // live module slot, so even a cold typed-module import must draw
            // from the eval pool reserved at boot, never a reallocating push.
            let slot = self.alloc_module_shared_slot()?;
            self.globals[slot as usize] = val;
            self.bump_global_gen(slot);
            let ns_idx = self.alloc_empty_namespace();
            self.populate_module_namespace(ns_idx, &[("default".to_string(), slot)]);
            self.typed_module_cache
                .insert((path.clone(), t.to_string()), Value::heap(ns_idx));
            return Ok(Value::heap(ns_idx));
        }
        // Node's builtins and CommonJS files, for a program run with Node's
        // globals: a namespace over what they export.
        #[cfg(feature = "node")]
        if self.node_installed {
            if let Some(ns) = self.node_import_special(&path)? {
                return Ok(ns);
            }
        }
        let mut read = self.module_text(&path)?;
        let ast = read.parse(&path)?;
        let origin = read.text.origin();
        let code = read.text.code;
        let mut prog = match crate::compile::compile_eval(
            &ast,
            &code,
            true,
            false,
            None,
            false,
            rustc_hash::FxHashSet::default(),
            true,
            false,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            false,
            false,
            origin,
            Some(self.static_key_plan_budget()),
            None,
            None,
        ) {
            Ok(p) => p,
            // Top-level await in an IMPORTED module needs the async-module
            // evaluation pipeline (not built yet): surface a host TypeError —
            // a SyntaxError would misreport a spec-VALID module as malformed.
            Err(e)
                if e.contains("only valid inside an async function")
                    || e.contains("only valid in an async function") =>
            {
                return Err(Thrown::from_static(
                    "TypeError: top-level await is not supported in imported modules yet",
                ));
            }
            Err(e) => return Err(Thrown::from_compile_error(e)),
        };
        drop(code);
        // Charged now rather than when the module is prepared: its imports
        // install their own programs before that, and the budget this one
        // was compiled within is the one it has to be charged against.
        self.admit_static_key_plans(&mut prog);
        // Linking owns this metadata. prepare_eval_program only needs the
        // globals and declarations, including when it runs before imports.
        // Resolve each name once while the program still owns the global
        // names. A missing binding must stay unresolved through cycle linking.
        let exports: Vec<_> = std::mem::take(&mut prog.module_exports)
            .into_iter()
            .map(|(exported, local)| {
                let slot = prog.global_names.iter().position(|n| n == &local);
                (exported, slot.map(|i| i as u32))
            })
            .collect();
        let imports = std::mem::take(&mut prog.module_imports);
        let pending = std::sync::Arc::new((
            std::mem::take(&mut prog.module_reexports),
            std::mem::take(&mut prog.module_star_reexports),
            std::mem::take(&mut prog.module_ns_reexports),
            path.parent().map(std::path::Path::to_path_buf),
        ));
        let (reexports, star_reexports, ns_reexports, dir) = &*pending;
        // STATIC imports resolve BEFORE this module's body prepares/runs
        // (dependencies instantiate + evaluate first, per the link order):
        // Named/Default locals alias the dependency's live export slot;
        // Namespace locals get the namespace value written post-prepare;
        // SideEffect just evaluates the dependency. Resolution failures are
        // link-time SyntaxErrors. A SELF-import (the dominant test262 cycle)
        // aliases the module's OWN exported local by COMPILE slot — resolved
        // to the live slot inside prepare's second pass. Other in-flight
        // cycles are guarded (no recursion blowup).
        let mut import_aliases: rustc_hash::FxHashMap<u32, u32> = Default::default();
        let mut self_aliases: rustc_hash::FxHashMap<u32, u32> = Default::default();
        let mut ns_writes: Vec<(u32, Value)> = Vec::new();
        // Own (exported name -> compile slot), for self-import aliasing.
        let own_cslot = |name: &str| -> Option<u32> {
            exports
                .iter()
                .find(|(e, _)| e == name)
                .and_then(|(_, slot)| *slot)
        };
        // Share one path per specifier across aliasing, linking and re-exports.
        // A failed lookup still uses the raw path for the alias pre-pass.
        // Retry those failures in source order in the loading phase below.
        use crate::bytecode::ImportName as IN;
        let mut resolved = ResolvedImports::default();
        let mut unresolved = Vec::new();
        #[cfg(all(windows, not(feature = "safe-sandbox")))]
        if let Some(dir) = dir.as_deref() {
            self.resolve_siblings(dir, &imports);
        }
        for e in &imports {
            let spec = e.specifier.as_str();
            if matches!(e.import, IN::Source) && spec == "<module source>" {
                continue;
            }
            resolved.entry(spec).or_insert_with(|| {
                let raw = self.specifier_path_cached(dir.as_deref(), spec);
                self.resolve_module_path(&raw).unwrap_or_else(|_| {
                    unresolved.push(spec);
                    raw
                })
            });
        }
        // EARLY-PREPARE eligibility: every Named/Default import resolves
        // WITHOUT loading a dependency (i.e. is a self-import of an own
        // export). Such a module's environment instantiates BEFORE its
        // dependencies evaluate — the spec links the whole cycle before any
        // evaluation — so a cycle dependency that calls one of our hoisted
        // functions mid-evaluation (verify-dfs) finds the real binding.
        // Modules with external Named/Default imports keep the
        // resolve-then-prepare order (their live-slot aliases need the
        // dependency loaded first); cycle members calling THEIR hoisted
        // functions before they prepare stay a known limit.
        let early_prepare = imports.iter().all(|e| match &e.import {
            IN::Named(n) => {
                e.mtype.is_none()
                    && resolved[e.specifier.as_str()] == path
                    && own_cslot(n).is_some()
            }
            IN::Default => {
                e.mtype.is_none()
                    && resolved[e.specifier.as_str()] == path
                    && own_cslot("default").is_some()
            }
            _ => true,
        });
        // Aliases resolvable BEFORE any dependency loads: a SELF-import of an
        // own export aliases the module's own compile slot (prepare's second
        // pass maps both onto ONE live slot); `import * as ns` and
        // `import source x` locals alias the target's CANONICAL shared slot
        // (slot identity == spec binding identity; the VALUES fill in below).
        for e in &imports {
            match &e.import {
                IN::Named(n)
                    if e.mtype.is_none() && resolved[e.specifier.as_str()] == path =>
                {
                    if let Some(c) = own_cslot(n) {
                        self_aliases.insert(e.local_slot, c);
                    }
                }
                IN::Default
                    if e.mtype.is_none() && resolved[e.specifier.as_str()] == path =>
                {
                    if let Some(c) = own_cslot("default") {
                        self_aliases.insert(e.local_slot, c);
                    }
                }
                IN::Namespace if e.mtype.is_none() => {
                    let slot = self.module_ns_slot(&resolved[e.specifier.as_str()])?;
                    import_aliases.insert(e.local_slot, slot);
                }
                IN::Source => {
                    let key = if e.specifier == "<module source>" {
                        std::path::Path::new("<module source>")
                    } else {
                        resolved[e.specifier.as_str()].as_path()
                    };
                    let slot = self.module_source_slot(key)?;
                    import_aliases.insert(e.local_slot, slot);
                }
                _ => {}
            }
        }
        // PRE-REGISTER this module BEFORE any dependency loads (a CYCLIC
        // re-export back into this module — a dependency doing
        // `export { x } from './me'` while we are mid-load — must resolve to
        // the real binding instead of re-evaluating this module as a second
        // instance). EARLY mode prepares the whole environment now; LATE mode
        // pre-allocates live slots for the declared exports (prepare reuses
        // them). An export whose local is itself an IMPORT binding resolves
        // through its dependency; its map entry is patched after prepare.
        let import_locals: rustc_hash::FxHashSet<u32> = imports
            .iter()
            .filter(|e| e.local_slot != u32::MAX)
            .map(|e| e.local_slot)
            .collect();
        let mut prealloc: rustc_hash::FxHashMap<u32, u32> = Default::default();
        let mut own_pre = super::super::ExportSlots::default();
        // A `var` export is `undefined` from instantiation on (InitializeEnvironment
        // step 21), not in a TDZ: a cycle member that reads it before this
        // module's body runs sees `undefined`, as `let`/`const`/`class` would
        // throw. (A TypeScript `namespace` or `enum` is such a `var`.)
        if !early_prepare && !exports.is_empty() {
            let decl_set: rustc_hash::FxHashSet<u32> =
                prog.module_decl_globals.iter().copied().collect();
            let var_names: std::collections::HashSet<String> =
                crate::compile::hoisted_var_names(&ast.body).into_iter().collect();
            for (exported, slot) in &exports {
                if let Some(c) = *slot {
                    let local = &prog.global_names[c as usize];
                    if import_locals.contains(&c) || !decl_set.contains(&c) {
                        continue;
                    }
                    if let Some(&live) = prealloc.get(&c) {
                        own_pre.insert(exported.clone(), live);
                        continue;
                    }
                    let init = if var_names.contains(local) {
                        Value::UNDEFINED
                    } else {
                        Value::UNINITIALIZED
                    };
                    let live = match self.module_forward.remove(&(path.clone(), exported.clone())) {
                        Some(slot) => slot,
                        None => self.alloc_global_pool_slot(init, "module bindings")?,
                    };
                    self.pool_slot_names
                        .insert(live, crate::vm::PoolSlotName::Module(local.as_str().into()));
                    prealloc.insert(c, live);
                    own_pre.insert(exported.clone(), live);
                }
            }
        }
        // No parent syntax tree needs to stay live across recursive imports.
        drop(ast);
        let mut prog_opt = Some(prog);
        let ns_idx = self.alloc_empty_namespace();
        self.module_cache.insert(path.clone(), Value::heap(ns_idx));
        self.module_pending_reexports.insert(path.clone(), pending.clone());
        // EARLY mode: instantiate the environment (per-module slots, function/
        // class install, hoisting) NOW — cycle dependencies see the real
        // bindings; LATE mode registers the pre-allocated own-export slots.
        let mut gmap_base = None;
        let mut full: Vec<(String, u32)> = Vec::new();
        if early_prepare {
            // Exports a cycle member already bound (`module_forward`) keep
            // those slots.
            let mut forward: rustc_hash::FxHashMap<u32, u32> = Default::default();
            if !self.module_forward.is_empty() {
                for (exported, cslot) in &exports {
                    if let Some(slot) = self.module_forward.remove(&(path.clone(), exported.clone())) {
                        if let Some(i) = *cslot {
                            forward.insert(i, slot);
                        }
                    }
                }
            }
            let prog = prog_opt.take().expect("module program");
            let prepared = self.prepare_eval_program(
                prog,
                true,
                None,
                false,
                None,
                if import_aliases.is_empty() {
                    None
                } else {
                    Some(&import_aliases)
                },
                if self_aliases.is_empty() {
                    None
                } else {
                    Some(&self_aliases)
                },
                if forward.is_empty() { None } else { Some(&forward) },
                true,
            );
            match prepared {
                Ok((gmap, base_func, candidates)) => {
                    let end = (self.main_func_count + self.eval_funcs.len()) as u32;
                    self.push_module_func_range(base_func, end, ns_idx);
                    full = self.register_module_own(ns_idx, &path, &exports, &gmap);
                    gmap_base = Some((gmap, base_func, candidates));
                }
                Err(e) => {
                    self.module_cache.remove(&path);
                    self.module_namespaces.remove(&ns_idx);
                    self.module_pending_reexports.remove(&path);
                    return Err(e);
                }
            }
        } else {
            self.register_module_namespace(ns_idx, own_pre.clone());
            self.module_own.insert(path.clone(), own_pre);
        }
        // Dependencies that suspend at top-level await get collected past this
        // mark (nested links use their own marks via the same discipline).
        let lp_mark = self.link_pending_deps.len();
        self.module_loading.insert(path.clone());
        // InnerModuleEvaluation steps 5-10: EVALUATING, on the DFS stack.
        self.module_dfs_enter(&path, lp_mark);
        let import_res = (|| -> Result<(), Thrown> {
            // LOADING phase: every requested module (including phase-import
            // requests) must resolve to a readable file BEFORE linking starts.
            for spec in unresolved {
                let target = resolved.get_mut(spec).expect("pre-resolved import");
                let confined = self.module_root.is_some();
                *target = self.resolve_module_path(target).map_err(|err| {
                    if confined {
                        err
                    } else {
                        err_resolve_spec(spec)
                    }
                })?;
            }
            for e in &imports {
                // The synthetic `<module source>` host module has no file to
                // canonicalize (`resolve_module_path` would report it as
                // missing): its (module, ~source~) binding — the shared slot
                // holding the %AbstractModuleSource%-linked object — was
                // created in the pre-pass, and the record never loads, links
                // or evaluates (InitializeEnvironment 7.c binds the local
                // straight to [[ModuleSource]]). Nothing further to do.
                if matches!(e.import, IN::Source) && e.specifier == "<module source>" {
                    continue;
                }
                let dep = &resolved[e.specifier.as_str()];
                // A TYPED import (json/text) is a DISTINCT module record even
                // for the importing file itself — never self/in-flight.
                let is_self = e.mtype.is_none() && dep == &path;
                let in_flight =
                    !is_self && e.mtype.is_none() && self.module_loading.contains(dep);
                match &e.import {
                    IN::LoadOnly => {
                        // A phase import's dep is LOADED (recursively — its own
                        // requests resolve eagerly per LoadRequestedModules)
                        // but never linked or evaluated.
                        if !is_self && !in_flight {
                            let mut seen = std::collections::HashSet::new();
                            self.prescan_module_requests(dep, &mut seen)?;
                        }
                    }
                    IN::Source => {
                        // The synthetic `<module source>` host module was
                        // skipped above. A REAL target is a Source Text
                        // Module Record, and SourceTextModule.GetModuleSource
                        // throws a SyntaxError at link time — only host-defined
                        // module types carry a [[ModuleSource]] (source-phase
                        // imports proposal). The target's request graph still
                        // resolves FIRST: loading errors precede link errors.
                        if !is_self && !in_flight {
                            let mut seen = std::collections::HashSet::new();
                            self.prescan_module_requests(dep, &mut seen)?;
                        }
                        return Err(Thrown::join(&[
                            "SyntaxError: The requested module '",
                            &e.specifier,
                            "' does not provide a module source",
                        ]));
                    }
                    IN::DeferNamespace => {
                        let ns = self.deferred_namespace_for(dep, e.mtype.as_deref())?;
                        ns_writes.push((e.local_slot, ns));
                    }
                    IN::SideEffect => {
                        if !is_self && !in_flight {
                            self.import_module_sync(dep, e.mtype.as_deref())?;
                        }
                    }
                    IN::Named(_) | IN::Default => {
                        let name = match &e.import {
                            IN::Named(n) => n.as_str(),
                            _ => "default",
                        };
                        // The pre-pass already aliased own-export self-imports.
                        // For indirect self-exports and cycles, walk the pending
                        // re-exports without evaluating the dependency again.
                        if !is_self || own_cslot(name).is_none() {
                            let slot = if is_self || in_flight {
                                self.resolve_pending_export(dep, name, &mut Default::default())?
                            } else {
                                self.resolve_export(dep, name, e.mtype.as_deref())?
                            };
                            let slot = slot.ok_or_else(|| err_no_export(&e.specifier, name))?;
                            import_aliases.insert(e.local_slot, slot);
                        }
                    }
                    IN::Namespace => {
                        if let Some(t) = e.mtype.as_deref() {
                            // A TYPED namespace import is a DISTINCT module
                            // record (even of the importing file itself):
                            // per-local value write after prepare.
                            let ns = self.import_module_sync(dep, Some(t))?;
                            ns_writes.push((e.local_slot, ns));
                        } else {
                            // The local aliases the dependency's CANONICAL
                            // namespace slot (pre-pass); here we ensure the
                            // slot's VALUE: a self/in-flight target's
                            // namespace is already pre-registered in the
                            // cache, anything else imports (evaluates) now.
                            let slot = self.module_ns_slot(dep)?;
                            let nsv = if is_self || in_flight {
                                self.module_cache.get(dep).copied()
                            } else {
                                Some(self.import_module_sync(dep, None)?)
                            };
                            if let Some(v) = nsv {
                                self.globals[slot as usize] = v;
                                self.bump_global_gen(slot);
                                if !is_self
                                    && !in_flight
                                    && v.is_heap()
                                    && !self.deferred_ns_state.contains_key(&v.heap_index())
                                {
                                    self.immutable_module_consts.insert(slot);
                                }
                            }
                        }
                    }
                }
                // InnerModuleEvaluation step 11.c for an EVALUATION-phase
                // request of a JS module record: cycle bookkeeping, the
                // requested component's recorded error, its pending async
                // root. A typed request is a distinct synthetic record and a
                // phase request is not an evaluation edge.
                if e.mtype.is_none()
                    && matches!(
                        e.import,
                        IN::SideEffect | IN::Named(_) | IN::Default | IN::Namespace
                    )
                {
                    self.module_dfs_edge(dep)?;
                }
            }
            Ok(())
        })();
        self.module_loading.remove(&path);
        let cleanup_on_err = |vm: &mut Self| {
            vm.module_dfs_unwind(&path);
            vm.module_cache.remove(&path);
            vm.module_namespaces.remove(&ns_idx);
            vm.module_own.remove(&path);
            vm.module_pending_reexports.remove(&path);
            vm.link_pending_deps.truncate(lp_mark);
        };
        if let Err(e) = import_res {
            cleanup_on_err(self);
            return Err(e);
        }
        // PREPARE the module's environment (declared globals → fresh per-module slots,
        // install funcs/classes, hoist) WITHOUT running the body yet — unless the
        // EARLY path already did, before the dependency loop. `gmap[i]` is the
        // live slot for compile-time global slot `i`. The post-prepare
        // registration REFRESHES the pre-registered maps with the final own
        // exports (an export whose local is an import binding now has its real
        // aliased slot; the namespace itself was registered before the
        // dependency loop, so cyclic re-exports already resolved against the
        // pre-allocated slots).
        let (gmap, base_func, candidates) = match gmap_base {
            Some(p) => p,
            None => {
                let prog = prog_opt.take().expect("module program");
                let prepared = self.prepare_eval_program(
                    prog,
                    true,
                    None,
                    false,
                    None,
                    if import_aliases.is_empty() {
                        None
                    } else {
                        Some(&import_aliases)
                    },
                    if self_aliases.is_empty() {
                        None
                    } else {
                        Some(&self_aliases)
                    },
                    if prealloc.is_empty() {
                        None
                    } else {
                        Some(&prealloc)
                    },
                    true,
                );
                match prepared {
                    Ok((gmap, base_func, candidates)) => {
                        let end = (self.main_func_count + self.eval_funcs.len()) as u32;
                        self.push_module_func_range(base_func, end, ns_idx);
                        full = self.register_module_own(ns_idx, &path, &exports, &gmap);
                        (gmap, base_func, candidates)
                    }
                    Err(e) => {
                        cleanup_on_err(self);
                        return Err(e);
                    }
                }
            }
        };
        // Typed/deferred namespace import locals are initialized PRIOR to
        // evaluation (plain namespace locals alias their canonical shared
        // slot, written during the dependency loop).
        for (cslot, ns) in ns_writes {
            let live = gmap[cslot as usize] as usize;
            self.globals[live] = ns;
            self.bump_global_gen(live as u32);
        }
        // Re-exports LINK (and their dependencies evaluate) BEFORE this body
        // runs — the namespace must be complete at evaluation start (a TDZ
        // read of an indirect export during the body must find its binding).
        let linked = self.link_module_reexports(
            full,
            reexports,
            star_reexports,
            ns_reexports,
            dir.as_deref(),
            &resolved,
            crate::lang::ts::is_ts_path(&path),
        );
        // The link is over: no further static edge originates here.
        self.module_link_pop(&path);
        let linked = match linked {
            Ok((full2, ambiguous)) => {
                // EARLY ObjMap fill: reflection DURING the body (Object.keys,
                // defineProperty of @@toStringTag, descriptors) sees the real
                // key set + tag; snapshot values refresh after execution.
                self.populate_module_namespace(ns_idx, &full2);
                if !ambiguous.is_empty() {
                    self.module_ambiguous.insert(ns_idx, ambiguous.clone());
                }
                // Dependencies that SUSPENDED at top-level await: defer this
                // body until every one settles (spec AsyncEvaluating). The
                // capability promise stands in as OUR body promise — importers
                // up the chain wait on it transitively.
                let pending_deps: Vec<Value> = self.link_pending_deps.split_off(lp_mark);
                if !pending_deps.is_empty() {
                    let cap = self.alloc_promise();
                    self.deferred_mods.insert(
                        cap,
                        DeferredModuleExec {
                            remaining: pending_deps.len(),
                            base_func,
                            ns_idx,
                            full2: full2.clone(),
                        },
                    );
                    for bp in pending_deps {
                        let _gc = self.gc_lock_guard();
                        let ok_t =
                            Value::heap(self.heap.alloc(HeapObj::Native(native::MODULE_DEP_OK)));
                        let on_ok = Value::heap(self.heap.alloc(HeapObj::Bound {
                            target: ok_t,
                            this: Value::num(cap as f64),
                            args: Vec::new(),
                        }));
                        let fail_t =
                            Value::heap(self.heap.alloc(HeapObj::Native(native::MODULE_DEP_FAIL)));
                        let on_fail = Value::heap(self.heap.alloc(HeapObj::Bound {
                            target: fail_t,
                            this: Value::num(cap as f64),
                            args: Vec::new(),
                        }));
                        self.then_internal(bp.heap_index(), on_ok, on_fail, None);
                    }
                    self.pending_module_body = Some(Value::heap(cap));
                    self.module_body_promise
                        .insert(path.clone(), (Value::heap(cap), true));
                    // EVALUATING-ASYNC: InnerModuleEvaluation step 16.
                    self.module_dfs_close(&path);
                    return {
                        self.module_own.remove(&path);
                        self.module_pending_reexports.remove(&path);
                        Ok(Value::heap(ns_idx))
                    };
                }
                self.executing_modules.insert(path.clone());
                self.pending_module_body_marker = true;
                let exec = self.execute_eval_program(
                    base_func,
                    // Module code's top-level `this` is UNDEFINED (never
                    // the global object).
                    Some(Value::UNDEFINED),
                    None,
                    Value::UNDEFINED,
                    None,
                    None,
                    None,
                );
                self.executing_modules.remove(&path);
                match exec {
                    Ok(v) => {
                        // The body is an ASYNC activation: the result is its
                        // body promise. A no-await body settles synchronously;
                        // a REJECTED body is the module's thrown error; a
                        // PENDING one suspended at top-level await — the
                        // namespace is linked, the promise is published for
                        // the importer to settle from (stage-1 TLA).
                        let st = if v.is_heap() {
                            match self.heap.get(v.heap_index()) {
                                HeapObj::Promise { state, result, .. } => Some((*state, *result)),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        match st {
                            Some((crate::heap::PromiseState::Rejected, r)) => {
                                if let HeapObj::Promise { handled, .. } =
                                    self.heap.get_mut(v.heap_index())
                                {
                                    *handled = true; // the loader consumes it
                                }
                                let msg = self.throw_message(r);
                                self.module_errors.insert(path.clone(), r);
                                // Evaluate step 9: every module still on
                                // this stack — the requesters above and the
                                // finished members of the unclosed component
                                // — is EVALUATED with this error.
                                self.module_dfs_fail(r);
                                self.pending_throw = Some(r);
                                Err(Thrown(msg))
                            }
                            Some((crate::heap::PromiseState::Pending, _)) => {
                                self.pending_module_body = Some(v);
                                // Register for late importers ONLY when the
                                // suspension is a REAL top-level await. A body
                                // can also suspend at its own dynamic-import
                                // ops — chaining a self-import on that body
                                // promise is a deadlock cycle (the resumption
                                // depends on the import it would wait for).
                                if self.module_has_tla(&path) {
                                    self.module_body_promise.insert(path.clone(), (v, false));
                                }
                                Ok((full2, ambiguous))
                            }
                            Some((crate::heap::PromiseState::Fulfilled, _)) | None => {
                                // Remapping excluded inner stores and eval sites.
                                // Only own declarations can become immutable here.
                                for cslot in candidates {
                                    if import_locals.contains(&cslot) {
                                        continue;
                                    }
                                    if let Some(&rs) = gmap.get(cslot as usize) {
                                        if self
                                            .globals
                                            .get(rs as usize)
                                            .is_some_and(|v| !v.is_uninitialized())
                                        {
                                            self.immutable_module_consts.insert(rs);
                                        }
                                    }
                                }
                                Ok((full2, ambiguous))
                            }
                        }
                    }
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        };
        self.module_own.remove(&path);
        self.module_pending_reexports.remove(&path);
        match linked {
            Ok((full, ambiguous)) => {
                self.populate_module_namespace(ns_idx, &full);
                if !ambiguous.is_empty() {
                    self.module_ambiguous.insert(ns_idx, ambiguous);
                }
                // EVALUATED / EVALUATING-ASYNC: InnerModuleEvaluation step 16.
                self.module_dfs_close(&path);
                if let Some(&slot) = self.module_ns_slots.get(&path) {
                    if self
                        .globals
                        .get(slot as usize)
                        .is_some_and(|v| v.is_heap() && !self.deferred_ns_state.contains_key(&v.heap_index()))
                    {
                        self.immutable_module_consts.insert(slot);
                    }
                }
                Ok(Value::heap(ns_idx))
            }
            Err(e) => {
                // The module threw / a dependency failed: discard the half-built entry
                // so a later import re-evaluates rather than seeing a partial namespace.
                self.module_dfs_unwind(&path);
                self.module_cache.remove(&path);
                self.module_namespaces.remove(&ns_idx);
                Err(e)
            }
        }
    }

    /// Resolve a module's re-exports into `full` (the export name→slot list). Split out
    /// of `import_module` so the in-progress (`module_own`) marker is cleaned up by the
    /// caller on every exit path. A name an `export {x} from` dependency doesn't export
    /// (incl. a circular chain that never grounds) is a link-time SyntaxError per
    /// ResolveExport. `export *` copies the dependency's exports except `default`; a
    /// name supplied by TWO different star sources is AMBIGUOUS — excluded from the
    /// namespace and a SyntaxError to resolve by name (the second tuple element).
    ///
    /// `typescript`: the re-exporting module is TypeScript, where `export { T }
    /// from "./types"` may name a type, which exists only at compile time: a
    /// name the dependency does not export is left out rather than an error
    /// (in checked TypeScript it can only be a type).
    fn link_module_reexports(
        &mut self,
        mut full: Vec<(String, u32)>,
        reexports: &[(String, String, String)],
        star_reexports: &[String],
        ns_reexports: &[(String, String)],
        dir: Option<&std::path::Path>,
        resolved: &ResolvedImports<'_>,
        typescript: bool,
    ) -> Result<(Vec<(String, u32)>, rustc_hash::FxHashSet<String>), Thrown> {
        // The compiler also emits a side-effect import for each re-export.
        // Keep the normal resolver as a fallback for unmatched specifiers.
        let target = |vm: &mut Self, spec: &str| match resolved.get(spec) {
            Some(path) => Ok(std::borrow::Cow::Borrowed(path)),
            None => vm.canon_join(dir, spec).map(std::borrow::Cow::Owned),
        };
        // `export * as name from`: import the dependency and export its
        // NAMESPACE object under `name` through the dependency's CANONICAL
        // namespace slot (`self.globals` is a GC root) — the same slot every
        // `import * as` of that module aliases, so the binding identity
        // matches the spec's (module, ~namespace~) ResolvedBinding. Cycles
        // resolve through the loader's pre-registered cache entry.
        for (exported, spec) in ns_reexports {
            let dep = target(self, spec)?;
            let slot = self.module_ns_slot(&dep)?;
            let ns = self.import_module_sync(&dep, None)?;
            self.module_dfs_edge(&dep)?;
            self.globals[slot as usize] = ns;
            self.bump_global_gen(slot);
            full.push((exported.clone(), slot));
        }
        for (exported, imported, spec) in reexports {
            let dep = target(self, spec)?;
            if let Some(slot) = self.resolve_export(&dep, imported, None)? {
                full.push((exported.clone(), slot));
            } else if !typescript {
                return Err(err_no_export(spec, imported));
            }
            // `resolve_export` answers from the namespace maps without
            // re-entering the loader: the evaluation edge is taken here.
            self.module_dfs_edge(&dep)?;
        }
        if star_reexports.is_empty() {
            return Ok((full, Default::default()));
        }
        let own: rustc_hash::FxHashSet<String> = full.iter().map(|(n, _)| n.clone()).collect();
        let mut star_seen: rustc_hash::FxHashMap<String, u32> = Default::default();
        let mut ambiguous: rustc_hash::FxHashSet<String> = Default::default();
        for spec in star_reexports {
            let dep = target(self, spec)?;
            for (name, slot) in self.all_exports(&dep)? {
                if own.contains(&name) {
                    continue; // a local/indirect export shadows star names
                }
                match star_seen.get(&name) {
                    Some(&prev) if prev != slot => {
                        ambiguous.insert(name);
                    }
                    Some(_) => {}
                    None => {
                        star_seen.insert(name.clone(), slot);
                        full.push((name, slot));
                    }
                }
            }
            self.module_dfs_edge(&dep)?;
        }
        if !ambiguous.is_empty() {
            full.retain(|(n, _)| !ambiguous.contains(n));
        }
        Ok((full, ambiguous))
    }

    /// Resolve a single exported `name` from canonical module `dep` to its live
    /// global slot (for `export … from` linking). Consults the namespace cache, then
    /// the in-progress own-exports map (cycle break), else recursively loads it.
    /// `Ok(None)` if the module doesn't export `name`.
    fn resolve_export(
        &mut self,
        dep: &std::path::PathBuf,
        name: &str,
        mtype: Option<&str>,
    ) -> Result<Option<u32>, Thrown> {
        // A TYPED request (json/text) is its own module record: resolve via
        // the typed loader, never the (possibly in-flight) JS module's
        // registries — a file may import ITSELF as text.
        if mtype.is_some() {
            let ns = self.import_module_sync(dep, mtype)?;
            return Ok(self
                .module_namespaces
                .get(&ns.heap_index())
                .and_then(|m| m.get(name).copied()));
        }
        let ambiguous_check = |vm: &Self, ns_idx: u32| -> Result<(), Thrown> {
            if vm
                .module_ambiguous
                .get(&ns_idx)
                .is_some_and(|s| s.contains(name))
            {
                return Err(Thrown::join(&[
                    "SyntaxError: The requested module contains conflicting star exports for name '",
                    name,
                    "'",
                ]));
            }
            Ok(())
        };
        if let Some(&ns) = self.module_cache.get(dep) {
            ambiguous_check(self, ns.heap_index())?;
            if let Some(slot) = self
                .module_namespaces
                .get(&ns.heap_index())
                .and_then(|m| m.get(name).copied())
            {
                return Ok(Some(slot));
            }
            // IN-FLIGHT module (pre-registered, link incomplete): its
            // `export … from` entries haven't resolved into the namespace —
            // walk them statically (spec ResolveExport through a cycle; a
            // chain that never grounds yields None → the requester's
            // SyntaxError).
            if self.module_pending_reexports.contains_key(dep) {
                let mut seen = std::collections::HashSet::new();
                return self.resolve_pending_export(dep, name, &mut seen);
            }
            return Ok(None);
        }
        if let Some(m) = self.module_own.get(dep) {
            return Ok(m.get(name).copied());
        }
        let ns = self.import_module_sync(dep, mtype)?;
        ambiguous_check(self, ns.heap_index())?;
        Ok(self
            .module_namespaces
            .get(&ns.heap_index())
            .and_then(|m| m.get(name).copied()))
    }

    /// The DEFERRED namespace singleton for the module at `raw_path`
    /// (`import defer * as ns` / `import.defer()`): the module's graph LOADS
    /// now (resolution/parse failures surface at link time) but evaluation
    /// waits for the first triggering access. The object starts as a sealed
    /// null-proto carrier of just @@toStringTag = "Deferred Module"; a
    /// trigger evaluates the module and copies the real namespace's bindings
    /// into it (the spec's [[Deferred]] namespace is a distinct object from
    /// the eager one, with its own tag).
    pub(crate) fn deferred_namespace_for(
        &mut self,
        raw_path: &std::path::Path,
        mtype: Option<&str>,
    ) -> Result<Value, Thrown> {
        self.require_external_code_enabled()?;
        let confined = self.module_root.is_some();
        let path = self.resolve_module_path(raw_path).map_err(|err| {
            if confined {
                err
            } else {
                err_resolve_spec(&raw_path.to_string_lossy())
            }
        })?;
        // Keyed by (path, type): the same file imported with and without
        // `with { type: "json" }` is two different modules, so one cache entry
        // must not answer for both.
        let key = (path.clone(), mtype.map(str::to_string));
        if let Some(&ns) = self.deferred_ns_cache.get(&key) {
            return Ok(ns);
        }
        // A non-JS module type (`with { type: "json" }`, and the bytes/text
        // forms) has no module requests and no top-level await by construction,
        // so neither the prescan nor the eager-async sweep below applies — and
        // both of them PARSE the file as JavaScript to find out, which turns a
        // deferred JSON import into `SyntaxError: expected ';'` on the JSON's
        // own opening brace. Skip straight to the deferred namespace object;
        // the trigger re-imports through `import_module`, which knows how to
        // read the type.
        let non_js = matches!(mtype, Some("json") | Some("text") | Some("bytes"));
        if !non_js {
            let mut seen = std::collections::HashSet::new();
            self.prescan_module_requests(&path, &mut seen)?;
            // GatherAsynchronousTransitiveDependencies: the proposal evaluates
            // a deferred graph's ASYNC subgraphs EAGERLY at the importer's
            // link (so a later trigger can stay synchronous). Each async
            // dependency found is a static edge of the importer
            // (InnerModuleEvaluation 11.b.ii): imported through the link in
            // flight, whose body then waits for it; sync-only parts of the
            // graph stay deferred. DFS request order (deterministic —
            // evaluation logs are observable).
            let mut gseen = std::collections::HashSet::new();
            let mut stack = vec![path.clone()];
            while let Some(m) = stack.pop() {
                if !gseen.insert(m.clone()) {
                    continue;
                }
                // Step 6: EVALUATING — on an evaluation stack (linking,
                // executing, or a finished member of a component whose root
                // has not closed). The walk stops HERE: its requests belong
                // to that evaluation, not to this importer.
                if self.module_dfs.contains_key(&m) {
                    continue;
                }
                if self.module_cache.contains_key(&m) || self.module_errors.contains_key(&m) {
                    // EVALUATING-ASYNC / EVALUATED. Step 6 also stops at an
                    // EVALUATED component (IsModuleSCCEvaluated: its ROOT
                    // settled — an errored component counts, its error
                    // surfaces at the trigger). A component whose root is
                    // still pending is an additional async dependency of the
                    // importer, reached through this member: the cache-hit
                    // path publishes the root's promise for the link. A
                    // HasTLA member ends the walk (step 7); a sync member's
                    // requests are walked on (step 8).
                    if self.module_pending_promise(&m).is_none() {
                        continue;
                    }
                    self.import_module_sync(&m, None)?;
                    self.module_dfs_edge(&m)?;
                    if self.module_has_tla(&m) {
                        continue;
                    }
                } else if self.module_has_tla(&m) {
                    // Step 7: an unevaluated async module is gathered — it
                    // evaluates now, its own dependencies with it.
                    self.import_module_sync(&m, None)?;
                    self.module_dfs_edge(&m)?;
                    continue;
                }
                // Step 8: the EVALUATION and DEFER requests; a SOURCE request
                // is never evaluated. Reverse so the explicit stack pops
                // requests in source order.
                if let Ok(reqs) = self.module_requests(&m) {
                    for (r, phase) in reqs.iter().rev() {
                        if *phase != ModuleRequestPhase::Source {
                            stack.push(r.clone());
                        }
                    }
                }
            }
        }
        let _gc = self.gc_lock_guard();
        let tag = self.alloc_str("Deferred Module".to_string());
        let mut m = crate::heap::ObjMap::new();
        m.define(
            "@@toStringTag",
            tag,
            crate::heap::PropAttr {
                writable: false,
                enumerable: false,
                configurable: false,
                accessor: false,
                setter: Value::UNDEFINED,
            },
        );
        m.extensible = false;
        m.pin_dict();
        let idx = self.heap.alloc(HeapObj::Object(Box::new(m)));
        self.heap.pin_mirror_dict(idx);
        self.heap.bump_version(idx);
        self.proto_of.insert(idx, Value::NULL);
        self.deferred_ns_cache.insert(key, Value::heap(idx));
        self.deferred_ns_state
            .insert(idx, (path, mtype.map(str::to_string)));
        self.deferred_ns_nonempty = 1;
        self.heap
            .set_jit_slow_flag(crate::heap::JIT_SLOW_DEFERRED_NS, true);
        Ok(Value::heap(idx))
    }

    /// A TRIGGERING access on a deferred namespace: evaluate the module (and
    /// its eager dependencies) now, then graft the real namespace's live-slot
    /// map and snapshot keys onto the deferred object — keeping ITS
    /// @@toStringTag. No-op for anything that is not an unevaluated deferred
    /// namespace. Call sites gate on `deferred_ns_state` being non-empty.
    pub(crate) fn defer_ns_trigger(&mut self, idx: u32) -> Result<(), Thrown> {
        let Some((path, mtype)) = self.deferred_ns_state.get(&idx).cloned() else {
            return Ok(());
        };
        // ReadyForSyncExecution: the module — or ANYTHING its graph reaches —
        // mid-evaluation/loading (or an unevaluated async subgraph) cannot be
        // completed by a synchronous trigger: TypeError per the proposal,
        // BEFORE evaluating any part of the graph.
        let mut seen = std::collections::HashSet::new();
        if !self.ready_for_sync_execution(&path, &mut seen) {
            return Err(Thrown::from_static(
                "TypeError: Cannot synchronously evaluate a deferred module that is currently evaluating",
            ));
        }
        let real = self.import_module(&path, mtype.as_deref())?;
        // A TLA module's body may still be pending; its bindings update
        // through the shared live slots as it completes.
        self.pending_module_body = None;
        self.defer_ns_adopt(idx, real);
        Ok(())
    }

    /// Graft the REAL namespace's bindings onto deferred namespace `idx`
    /// (live-slot map + snapshot keys), keeping the DEFERRED tag, and mark it
    /// evaluated.
    pub(crate) fn defer_ns_adopt(&mut self, idx: u32, real: Value) {
        self.deferred_ns_state.remove(&idx);
        self.deferred_ns_nonempty = (!self.deferred_ns_state.is_empty()) as u8;
        self.heap.set_jit_slow_flag(
            crate::heap::JIT_SLOW_DEFERRED_NS,
            self.deferred_ns_nonempty != 0,
        );
        if real.is_heap() {
            let rid = real.heap_index();
            if let Some(map) = self.module_namespaces.get(&rid).cloned() {
                self.register_module_namespace(idx, map);
            }
            if let Some(amb) = self.module_ambiguous.get(&rid).cloned() {
                self.module_ambiguous.insert(idx, amb);
            }
            // Copy the snapshot ObjMap (export keys for reflection), then
            // restore the DEFERRED tag.
            let real_map = match self.heap.get(rid) {
                HeapObj::Object(m) => Some(m.clone()),
                _ => None,
            };
            if let Some(mut m) = real_map {
                let _gc = self.gc_lock_guard();
                let tag = self.alloc_str("Deferred Module".to_string());
                m.define(
                    "@@toStringTag",
                    tag,
                    crate::heap::PropAttr {
                        writable: false,
                        enumerable: false,
                        configurable: false,
                        accessor: false,
                        setter: Value::UNDEFINED,
                    },
                );
                m.extensible = false;
                m.pin_dict();
                if let HeapObj::Object(slot) = self.heap.get_mut(idx) {
                    *slot = m;
                }
                // The deferred namespace was created at link time and is
                // usually old by now: barrier the young tag (and any young
                // snapshot value) the replaced map carries.
                self.heap.write_barrier(idx);
                self.heap.pin_mirror_dict(idx);
                // Whole-map replacement: invalidate any JIT inline cache that
                // captured the old vals pointer.
                self.heap.bump_version(idx);
            }
        }
    }

    /// Whether the module at canonical `path` uses TOP-LEVEL await (its body
    /// compiles to an activation containing Await ops). Used by import.defer:
    /// the proposal evaluates a deferred graph's ASYNC modules eagerly.
    pub(crate) fn module_has_tla(&mut self, path: &std::path::Path) -> bool {
        // Canonical keys: probe before the canonicalize syscall (see
        // `module_requests`).
        if let Some(&tla) = self.module_tla_cache.get(path) {
            return tla;
        }
        let Ok(path) = self.resolve_module_path(path) else {
            return false;
        };
        if let Some(&tla) = self.module_tla_cache.get(&path) {
            return tla;
        }
        let Ok((text, ast)) = self.peek_module(&path) else {
            return false;
        };
        let Ok(prog) = crate::compile::compile_eval(
            &ast,
            &text.code,
            true,
            false,
            None,
            false,
            rustc_hash::FxHashSet::default(),
            true,
            false,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            false,
            false,
            None,
            None,
            None,
            None,
        ) else {
            return false;
        };
        let tla = prog
            .functions
            .first()
            .map(|f| {
                f.code.iter().any(|i| {
                    matches!(
                        i,
                        crate::bytecode::Instr::Await { .. }
                            | crate::bytecode::Instr::ForAwaitNext { .. }
                    )
                })
            })
            .unwrap_or(false);
        self.module_tla_cache.insert(path, tla);
        tla
    }

    /// Whether a [[Get]]/[[Has]]/[[Delete]]/[[DefineOwnProperty]] key
    /// TRIGGERS deferred evaluation: every STRING key except "then" (symbol
    /// keys — "@@"-encoded — and "then" never trigger).
    pub(crate) fn defer_key_triggers(key: &str) -> bool {
        key != "then" && !key.starts_with("@@")
    }

    /// Trigger hook for KEYED operations on a possibly-deferred namespace.
    /// Zero-cost when no unevaluated deferred namespace exists.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    #[inline]
    pub(crate) fn defer_check(&mut self, obj: Value, key: &str) -> Result<(), Thrown> {
        if !self.deferred_ns_state.is_empty()
            && obj.is_heap()
            && Self::defer_key_triggers(key)
            && self.deferred_ns_state.contains_key(&obj.heap_index())
        {
            self.defer_ns_trigger(obj.heap_index())?;
        }
        Ok(())
    }

    /// The WebAssembly embedder cannot create a deferred module namespace.
    #[cfg(feature = "wasm-no-fs-loader")]
    #[inline(always)]
    pub(crate) fn defer_check(&mut self, _obj: Value, _key: &str) -> Result<(), Thrown> {
        Ok(())
    }

    /// Trigger hook for [[OwnPropertyKeys]]-class operations (always trigger).
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    #[inline]
    pub(crate) fn defer_check_all(&mut self, obj: Value) -> Result<(), Thrown> {
        if !self.deferred_ns_state.is_empty()
            && obj.is_heap()
            && self.deferred_ns_state.contains_key(&obj.heap_index())
        {
            self.defer_ns_trigger(obj.heap_index())?;
        }
        Ok(())
    }

    /// The WebAssembly embedder cannot create a deferred module namespace.
    #[cfg(feature = "wasm-no-fs-loader")]
    #[inline(always)]
    pub(crate) fn defer_check_all(&mut self, _obj: Value) -> Result<(), Thrown> {
        Ok(())
    }

    /// The canonical paths of `path`'s DIRECT module requests (import /
    /// export-from / export-* sources) in source order, each with its
    /// phase, resolving each against the file's dir. Parsed ONCE per
    /// canonical path (module source is immutable for the life of the
    /// loader); every later call is one map probe — the walks that call this
    /// per graph node never re-read or re-parse a file. A file that fails to
    /// read, parse or resolve is not cached: its error surfaces at link.
    pub(crate) fn module_requests(
        &mut self,
        path: &std::path::PathBuf,
    ) -> Result<std::sync::Arc<Vec<(std::path::PathBuf, ModuleRequestPhase)>>, Thrown> {
        // The graph walks pass the canonical paths this cache is keyed by, so
        // probe it before canonicalizing: a hit skips a filesystem syscall per
        // visited node (the deferred-import walks revisit whole graphs).
        if let Some(cached) = self.module_requests_cache.get(path) {
            return Ok(cached.clone());
        }
        let path = self.resolve_module_path(path)?;
        if let Some(cached) = self.module_requests_cache.get(&path) {
            return Ok(cached.clone());
        }
        let confined = self.module_root.is_some();
        let (_, ast) = self.peek_module(&path).map_err(|err| {
            if confined || err.0 != MODULE_NOT_FOUND {
                err
            } else {
                err_resolve_spec(&path.to_string_lossy())
            }
        })?;
        let dir = path.parent().map(|p| p.to_path_buf());
        let mut out = Vec::new();
        for s in &ast.body {
            use crate::parse::ast::{ExportDecl, ImportPhase, Stmt};
            let spec: Option<(String, ModuleRequestPhase)> = match s {
                Stmt::Import(d) => Some((
                    d.source.to_lossy_string(),
                    match d.phase {
                        ImportPhase::Evaluation => ModuleRequestPhase::Evaluation,
                        ImportPhase::Defer => ModuleRequestPhase::Defer,
                        ImportPhase::Source => ModuleRequestPhase::Source,
                    },
                )),
                Stmt::Export(e) => match &**e {
                    ExportDecl::Named {
                        source: Some(src), ..
                    } => Some((src.to_lossy_string(), ModuleRequestPhase::Evaluation)),
                    ExportDecl::All { source, .. } => {
                        Some((source.to_lossy_string(), ModuleRequestPhase::Evaluation))
                    }
                    _ => None,
                },
                _ => None,
            };
            if let Some((spec, phase)) = spec {
                // The synthetic `<module source>` host module (source-phase
                // imports) has no file and never evaluates — not a request.
                if spec == "<module source>" {
                    continue;
                }
                let raw = self.specifier_path_cached(dir.as_deref(), &spec);
                let canon = self.resolve_module_path(&raw).map_err(|err| {
                    if confined {
                        err
                    } else {
                        err_resolve_spec(&spec)
                    }
                })?;
                out.push((canon, phase));
            }
        }
        let out = std::sync::Arc::new(out);
        self.module_requests_cache.insert(path, out.clone());
        Ok(out)
    }

    /// InnerModuleEvaluation steps 5-10 for a module entering its link:
    /// status EVALUATING, [[DFSIndex]] = [[DFSAncestorIndex]] = the next
    /// index, pushed on the stack; and it becomes the requester of every
    /// static edge until `module_link_pop`.
    fn module_dfs_enter(&mut self, path: &std::path::PathBuf, lp_mark: usize) {
        let idx = self.module_dfs_next;
        self.module_dfs_next += 1;
        self.module_dfs.insert(path.clone(), (idx, idx));
        self.module_dfs_stack.push(path.clone());
        self.module_link_stack.push((path.clone(), lp_mark));
    }

    /// The link of `path` (dependency loop + re-export link) is over.
    fn module_link_pop(&mut self, path: &std::path::Path) {
        if self
            .module_link_stack
            .last()
            .is_some_and(|(p, _)| p.as_path() == path)
        {
            self.module_link_stack.pop();
        }
    }

    /// `m`'s (index, ancestor index) if it is EVALUATING on the CURRENT
    /// Evaluate()'s stack segment.
    fn module_on_dfs_stack(&self, m: &std::path::Path) -> Option<(u32, u32)> {
        match self.module_dfs.get(m) {
            Some(&(idx, anc)) if idx >= self.module_dfs_seg_base => Some((idx, anc)),
            _ => None,
        }
    }

    /// InnerModuleEvaluation step 16: `path`'s evaluation phase is over (its
    /// body ran, suspended at top-level await, or was deferred behind
    /// pending async dependencies). A ROOT — ancestor index == own index —
    /// closes its strongly connected component: every member above it on
    /// the stack is popped, leaves EVALUATING, and records `path` as its
    /// [[CycleRoot]]. A non-root stays on the stack until its root closes.
    fn module_dfs_close(&mut self, path: &std::path::PathBuf) {
        self.module_link_pop(path);
        let Some(&(idx, anc)) = self.module_dfs.get(path) else {
            return;
        };
        if anc != idx {
            return;
        }
        while let Some(m) = self.module_dfs_stack.pop() {
            self.module_dfs.remove(&m);
            if m == *path {
                break;
            }
            self.module_cycle_root.insert(m, path.clone());
        }
    }

    /// The evaluation of `path` aborted — a link error, or an evaluation
    /// error `module_dfs_fail` has already recorded on the stack: drop it
    /// and everything above it from the stack. No [[CycleRoot]] is recorded
    /// (Evaluate step 9 leaves an errored stack's roots EMPTY; each module
    /// answers with its own recorded error).
    fn module_dfs_unwind(&mut self, path: &std::path::PathBuf) {
        self.module_link_pop(path);
        if let Some(pos) = self.module_dfs_stack.iter().rposition(|m| m == path) {
            for m in self.module_dfs_stack.drain(pos..) {
                self.module_dfs.remove(&m);
            }
        }
    }

    /// Evaluate step 9: an abrupt InnerModuleEvaluation completion makes
    /// EVERY module still on this Evaluate()'s stack EVALUATED with
    /// [[EvaluationError]] = `err` — the requesters up the chain and the
    /// finished members of a component that never closed. A module that
    /// already recorded an error keeps it. A no-op outside a link (a
    /// dynamic import of an errored module has an empty stack).
    pub(crate) fn module_dfs_fail(&mut self, err: Value) {
        let base = self.module_dfs_seg_base;
        for m in self.module_dfs_stack.iter().rev() {
            match self.module_dfs.get(m) {
                Some(&(idx, _)) if idx >= base => {}
                _ => break,
            }
            self.module_errors.entry(m.clone()).or_insert(err);
        }
    }

    /// InnerModuleEvaluation step 11.c for the static request edge from the
    /// link in flight (top of `module_link_stack`) to `dep`, taken AFTER the
    /// request was resolved / evaluated:
    /// - iii. `dep` still EVALUATING on this stack (a back-edge, or a fresh
    ///   dependency that joined an ancestor's component): the requester's
    ///   [[DFSAncestorIndex]] drops to `dep`'s.
    /// - iv. otherwise `dep` stands for its [[CycleRoot]]: a recorded
    ///   [[EvaluationError]] aborts the evaluation (Evaluate step 9).
    /// - v. an async-evaluating `dep` (its root's pending promise) becomes a
    ///   pending async dependency of the requester.
    /// Named / default imports and `export … from` resolve through the
    /// namespace maps without re-entering the loader, so this is the ONLY
    /// place those edges get their evaluation-time bookkeeping. A no-op
    /// outside a link and for a self-request.
    pub(crate) fn module_dfs_edge(&mut self, dep: &std::path::PathBuf) -> Result<(), Thrown> {
        let Some((parent, _)) = self.module_link_stack.last() else {
            return Ok(());
        };
        if parent == dep {
            return Ok(());
        }
        if let Some((_, dep_anc)) = self.module_on_dfs_stack(dep) {
            if let Some(p) = self.module_dfs.get_mut(parent) {
                p.1 = p.1.min(dep_anc);
            }
        } else if let Some(e) = self.module_cycle_error(dep) {
            self.module_dfs_fail(e);
            let msg = self.throw_message(e);
            self.pending_throw = Some(e);
            return Err(Thrown(msg));
        }
        if let Some(bp) = self.module_pending_promise(dep) {
            self.link_collect_pending(bp);
        }
        Ok(())
    }

    /// Record a pending dependency promise for the link in flight — the
    /// importer's body waits for it — once per link frame (the same root
    /// is reached through several members of its component).
    pub(crate) fn link_collect_pending(&mut self, bp: Value) {
        let mark = self.module_link_stack.last().map_or(0, |(_, m)| *m);
        let mark = mark.min(self.link_pending_deps.len());
        if !self.link_pending_deps[mark..].contains(&bp) {
            self.link_pending_deps.push(bp);
        }
    }

    /// `m`'s registered promise if it is still PENDING.
    fn module_registered_pending(&self, m: &std::path::Path) -> Option<Value> {
        let &(bp, _) = self.module_body_promise.get(m)?;
        let pending = bp.is_heap()
            && matches!(
                self.heap.get(bp.heap_index()),
                HeapObj::Promise {
                    state: crate::heap::PromiseState::Pending,
                    ..
                }
            );
        pending.then_some(bp)
    }

    /// The still-pending promise a requester of `m` must wait on, if any:
    /// its recorded [[CycleRoot]]'s while the component is evaluating-async
    /// (InnerModuleEvaluation 11.c.iv/v wait on the root; the root's
    /// completion transitively covers every async member), else `m`'s own
    /// suspended body. Two map probes.
    pub(crate) fn module_pending_promise(&self, m: &std::path::Path) -> Option<Value> {
        if let Some(root) = self.module_cycle_root.get(m) {
            if let Some(bp) = self.module_registered_pending(root) {
                return Some(bp);
            }
        }
        self.module_registered_pending(m)
    }

    /// `m`'s own [[EvaluationError]]: recorded synchronously in
    /// `module_errors`, or — AsyncModuleExecutionRejected step 5 — its
    /// registered body / capability promise having REJECTED after it
    /// suspended, memoised into `module_errors` on first sight (the loader
    /// consumes the rejection).
    fn module_recorded_error(&mut self, m: &std::path::PathBuf) -> Option<Value> {
        if let Some(&e) = self.module_errors.get(m) {
            return Some(e);
        }
        let &(bp, _) = self.module_body_promise.get(m)?;
        if !bp.is_heap() {
            return None;
        }
        let r = match self.heap.get(bp.heap_index()) {
            HeapObj::Promise {
                state: crate::heap::PromiseState::Rejected,
                result,
                ..
            } => *result,
            _ => return None,
        };
        if let HeapObj::Promise { handled, .. } = self.heap.get_mut(bp.heap_index()) {
            *handled = true;
        }
        self.module_errors.insert(m.clone(), r);
        Some(r)
    }

    /// The permanent [[EvaluationError]] a re-import of an already-cached
    /// (EVALUATING-ASYNC / EVALUATED) module must re-throw, or None when it
    /// evaluated — or is still evaluating — cleanly.
    ///
    /// Evaluate step 2.a redirects the module to its recorded [[CycleRoot]]
    /// and InnerModuleEvaluation step 2.b returns the root's error: a
    /// rejection anywhere in a component propagates up
    /// [[AsyncParentModules]] to its root, so a member whose own body
    /// finished cleanly still re-throws the component's error — and the
    /// root's error wins even over the member's OWN later rejection
    /// (AsyncModuleExecutionRejected step 2 leaves an already-errored root's
    /// [[EvaluationError]] in place, and the root's [[TopLevelCapability]]
    /// is what the import settles from). A module with no recorded root
    /// (its own root, or errored synchronously — Evaluate step 9 records no
    /// root) answers for itself. The effective error is memoised under the
    /// member's own path.
    ///
    /// Cost: two `is_empty` checks when nothing ever failed or suspended;
    /// otherwise at most four map probes — the root is RECORDED at DFS
    /// time, never re-derived from the request graph.
    pub(crate) fn module_cycle_error(&mut self, path: &std::path::PathBuf) -> Option<Value> {
        if self.module_errors.is_empty() && self.module_body_promise.is_empty() {
            return None;
        }
        if let Some(&e) = self.module_errors.get(path) {
            return Some(e);
        }
        // EVALUATING (on a stack): InnerModuleEvaluation step 3 — no error yet.
        if self.module_dfs.contains_key(path) {
            return None;
        }
        if let Some(root) = self.module_cycle_root.get(path).cloned() {
            if let Some(e) = self.module_recorded_error(&root) {
                self.module_errors.insert(path.clone(), e);
                return Some(e);
            }
        }
        self.module_recorded_error(path)
    }

    /// The spec's LOADING phase for a module that is never evaluated (a phase
    /// import's target): read + parse it and resolve its requested specifiers
    /// recursively — an unreadable file is a host TypeError, a parse failure a
    /// SyntaxError. Already-cached / already-seen modules are done. Every
    /// phase of request loads (LoadRequestedModules).
    pub(crate) fn prescan_module_requests(
        &mut self,
        path: &std::path::PathBuf,
        seen: &mut std::collections::HashSet<std::path::PathBuf>,
    ) -> Result<(), Thrown> {
        self.with_confined_module_depth(|vm| vm.prescan_module_requests_inner(path, seen))
    }

    fn prescan_module_requests_inner(
        &mut self,
        path: &std::path::PathBuf,
        seen: &mut std::collections::HashSet<std::path::PathBuf>,
    ) -> Result<(), Thrown> {
        if !seen.insert(path.clone()) || self.module_cache.contains_key(path) {
            return Ok(());
        }
        let reqs = self.module_requests(path)?;
        for (canon, _) in reqs.iter() {
            self.prescan_module_requests(canon, seen)?;
        }
        Ok(())
    }

    /// The proposal's ReadyForSyncExecution: can `path`'s graph evaluate
    /// synchronously RIGHT NOW? False when any reachable unevaluated module
    /// is mid-evaluation/loading or contains top-level await.
    pub(crate) fn ready_for_sync_execution(
        &mut self,
        path: &std::path::PathBuf,
        seen: &mut std::collections::HashSet<std::path::PathBuf>,
    ) -> bool {
        self.with_confined_module_depth(|vm| Ok(vm.ready_for_sync_execution_inner(path, seen)))
            .unwrap_or(false)
    }

    fn ready_for_sync_execution_inner(
        &mut self,
        path: &std::path::PathBuf,
        seen: &mut std::collections::HashSet<std::path::PathBuf>,
    ) -> bool {
        if !seen.insert(path.clone()) {
            return true;
        }
        // EVALUATING — on an evaluation stack (linking, executing, or a
        // finished member of a component whose root has not closed). BEFORE
        // the cache check: a namespace is pre-registered (cached) while its
        // module is still evaluating / mid-link.
        if self.module_dfs.contains_key(path) {
            return false;
        }
        if self.module_cache.contains_key(path) || self.module_errors.contains_key(path) {
            // EVALUATED / EVALUATING-ASYNC: IsModuleSCCEvaluated — ready once
            // the component's root (and this member) settled; an errored
            // component is EVALUATED (the trigger re-throws its error).
            return self.module_pending_promise(path).is_none();
        }
        if self.module_has_tla(path) {
            return false; // HasTLA, not yet evaluated
        }
        let Ok(reqs) = self.module_requests(path) else {
            return true; // resolution errors surface at evaluation
        };
        for (dep, phase) in reqs.iter() {
            // A SOURCE request is never evaluated.
            if *phase == ModuleRequestPhase::Source {
                continue;
            }
            if !self.ready_for_sync_execution(dep, seen) {
                return false;
            }
        }
        true
    }

    /// ResolveExport through modules whose link is IN FLIGHT: own bindings
    /// resolve directly; `export {x as y} from` / `export *` entries recurse.
    /// `seen` is the spec's resolveSet — a repeated (module, name) request is
    /// a circular chain that never grounds → None.
    pub(crate) fn resolve_pending_export(
        &mut self,
        dep: &std::path::PathBuf,
        name: &str,
        seen: &mut std::collections::HashSet<(std::path::PathBuf, String)>,
    ) -> Result<Option<u32>, Thrown> {
        self.with_confined_module_depth(|vm| vm.resolve_pending_export_inner(dep, name, seen))
    }

    fn resolve_pending_export_inner(
        &mut self,
        dep: &std::path::PathBuf,
        name: &str,
        seen: &mut std::collections::HashSet<(std::path::PathBuf, String)>,
    ) -> Result<Option<u32>, Thrown> {
        if !seen.insert((dep.clone(), name.to_string())) {
            return Ok(None);
        }
        if let Some(slot) = self.module_own.get(dep).and_then(|m| m.get(name).copied()) {
            return Ok(Some(slot));
        }
        let key = (dep.clone(), name.to_string());
        if let Some(&slot) = self.module_pending_resolved.get(&key) {
            return Ok(Some(slot));
        }
        let Some(pending) = self.module_pending_reexports.get(dep).cloned() else {
            // Not loaded at all yet: bind its own export without evaluating
            // it ahead of its turn (see `module_forward`).
            if !self.module_cache.contains_key(dep) {
                match self.static_export(dep, name)? {
                    StaticExport::Own { is_var } => {
                        return self.module_forward_slot(dep, name, is_var).map(Some);
                    }
                    StaticExport::Absent => return Ok(None),
                    StaticExport::Indirect => {}
                }
            }
            // Completed (or never in-flight): normal resolution.
            return self.resolve_export(dep, name, None);
        };
        let (reex, stars, nsreex, pdir) = &*pending;
        for (exported, imported, spec) in reex {
            if exported == name {
                let target = self.canon_join(pdir.as_deref(), spec)?;
                let r = self.resolve_pending_export(&target, imported, seen)?;
                if let Some(slot) = r {
                    self.module_pending_resolved.insert(key, slot);
                }
                return Ok(r);
            }
        }
        // `export * as name from spec`: an INDIRECT export whose binding is
        // the dependency's namespace — its canonical shared slot (created on
        // demand; the value fills in when the dependency links).
        for (exported, spec) in nsreex {
            if exported == name {
                let target = self.canon_join(pdir.as_deref(), spec)?;
                return Ok(Some(self.module_ns_slot(&target)?));
            }
        }
        if name != "default" {
            for spec in stars {
                let target = self.canon_join(pdir.as_deref(), spec)?;
                if let Some(slot) = self.resolve_pending_export(&target, name, seen)? {
                    self.module_pending_resolved.insert(key, slot);
                    return Ok(Some(slot));
                }
            }
        }
        Ok(None)
    }

    /// `spec` requested from directory `pdir`, canonicalized once per run.
    fn canon_join(
        &mut self,
        pdir: Option<&std::path::Path>,
        spec: &str,
    ) -> Result<std::path::PathBuf, Thrown> {
        let raw = self.specifier_path_cached(pdir, spec);
        self.resolve_module_path(&raw)
    }

    /// The forward slot for export `name` of the not-yet-loaded module `dep`
    /// (see `module_forward`): `undefined` for a `var`, else uninitialized
    /// (a TDZ) until the module's own environment takes it over.
    fn module_forward_slot(
        &mut self,
        dep: &std::path::Path,
        name: &str,
        is_var: bool,
    ) -> Result<u32, Thrown> {
        let key = (dep.to_path_buf(), name.to_string());
        if let Some(&slot) = self.module_forward.get(&key) {
            return Ok(slot);
        }
        let init = if is_var { Value::UNDEFINED } else { Value::UNINITIALIZED };
        let slot = self.alloc_global_pool_slot(init, "module bindings")?;
        self.pool_slot_names
            .insert(slot, crate::vm::PoolSlotName::Module(name.into()));
        self.module_forward.insert(key, slot);
        Ok(slot)
    }

    /// What the module at canonical `dep` says about export `name` without
    /// running it, from its parsed top level (read once per module).
    fn static_export(&mut self, dep: &std::path::Path, name: &str) -> Result<StaticExport, Thrown> {
        if !self.module_static_exports.contains_key(dep) {
            let table = self.read_static_exports(dep);
            self.module_static_exports.insert(dep.to_path_buf(), table);
        }
        let t = &self.module_static_exports[dep];
        Ok(if t.unknown {
            StaticExport::Indirect
        } else if t.functions.contains(name) {
            // A function exists from link time on, so a cycle member may call
            // it before its module runs. Loading an inert module to get it is
            // unobservable; any other keeps its turn, the binding forwarded
            // (and callable once the module has loaded).
            if t.inert {
                StaticExport::Indirect
            } else {
                StaticExport::Own { is_var: false }
            }
        } else if let Some(&is_var) = t.own.get(name) {
            StaticExport::Own { is_var }
        } else if t.indirect.contains(name) || (t.star && name != "default") {
            StaticExport::Indirect
        } else {
            StaticExport::Absent
        })
    }

    fn read_static_exports(&mut self, dep: &std::path::Path) -> crate::vm::ModuleStaticExports {
        use crate::parse::ast::{ExportDecl, ExportDefault, ModuleExportName, Stmt, VarKind};
        let mut t = crate::vm::ModuleStaticExports::default();
        let Ok((_, ast)) = self.peek_module(dep) else {
            t.unknown = true;
            return t;
        };
        let text = |n: &ModuleExportName| match n {
            ModuleExportName::Ident(n) => n.to_string(),
            ModuleExportName::Str(s) => s.to_lossy_string(),
        };
        let mut vars: std::collections::HashSet<String> = Default::default();
        // Import bindings: re-exporting one (`import { x } …; export { x }`)
        // is indirect.
        let mut imported: std::collections::HashSet<String> = Default::default();
        // Top-level function declarations, exported by name or not.
        let mut functions: std::collections::HashSet<String> = Default::default();
        // (exported, local) of `export { local as exported }`, judged once
        // every top-level `var` is known.
        let mut locals: Vec<(String, String)> = Vec::new();
        for s in &ast.body {
            match s {
                Stmt::Import(d) => {
                    for sp in &d.specifiers {
                        let local = match sp {
                            crate::parse::ast::ImportSpecifier::Default(n)
                            | crate::parse::ast::ImportSpecifier::Namespace(n) => n,
                            crate::parse::ast::ImportSpecifier::Named { local, .. } => local,
                        };
                        imported.insert(local.to_string());
                    }
                }
                Stmt::FnDecl(f) => {
                    if let Some(n) = &f.name {
                        functions.insert(n.to_string());
                    }
                }
                Stmt::VarDecl(d) if d.kind == VarKind::Var => {
                    let mut names = Vec::new();
                    for dc in &d.decls {
                        crate::parse::stmt::collect_pattern_names(&dc.id, &mut names);
                    }
                    vars.extend(names.iter().map(|n| n.to_string()));
                }
                Stmt::Export(e) => match &**e {
                    ExportDecl::Decl(d) => match &**d {
                        Stmt::VarDecl(v) => {
                            let mut names = Vec::new();
                            for dc in &v.decls {
                                crate::parse::stmt::collect_pattern_names(&dc.id, &mut names);
                            }
                            for n in names {
                                if v.kind == VarKind::Var {
                                    vars.insert(n.to_string());
                                }
                                t.own.insert(n.to_string(), v.kind == VarKind::Var);
                            }
                        }
                        // A function is instantiated at link time, so a
                        // cycle member may call it before its module runs:
                        // no forward slot (which holds nothing until then)
                        // stands in for it — it resolves by loading.
                        Stmt::FnDecl(f) => {
                            if let Some(n) = &f.name {
                                functions.insert(n.to_string());
                                t.functions.insert(n.to_string());
                            }
                        }
                        Stmt::ClassDecl(c) => {
                            if let Some(n) = &c.name {
                                t.own.insert(n.to_string(), false);
                            }
                        }
                        _ => {}
                    },
                    ExportDecl::Named { specifiers, source, .. } => {
                        for sp in specifiers {
                            match (source, &sp.local) {
                                (None, ModuleExportName::Ident(l)) => locals.push((text(&sp.exported), l.to_string())),
                                _ => {
                                    t.indirect.insert(text(&sp.exported));
                                }
                            }
                        }
                    }
                    ExportDecl::Default(ExportDefault::Function(_)) => {
                        t.functions.insert("default".into());
                    }
                    ExportDecl::Default(_) => {
                        t.own.insert("default".into(), false);
                    }
                    ExportDecl::All { alias: Some(a), .. } => {
                        t.indirect.insert(text(a));
                    }
                    ExportDecl::All { alias: None, .. } => t.star = true,
                },
                _ => {}
            }
        }
        for (exported, local) in locals {
            if imported.contains(&local) {
                t.indirect.insert(exported);
            } else if functions.contains(&local) {
                t.functions.insert(exported);
            } else {
                let is_var = vars.contains(&local);
                t.own.insert(exported, is_var);
            }
        }
        // A name both declared here and re-exported is settled by loading.
        let indirect: Vec<String> = t.indirect.iter().cloned().collect();
        for n in indirect {
            t.own.remove(&n);
            t.functions.remove(&n);
        }
        t.inert = ast.body.iter().all(inert_stmt);
        t
    }

    /// Enumerate all exports of canonical module `dep` (excluding `default`) as
    /// (name, live slot), for `export * from`. Uses the cache / in-progress map, else
    /// recursively loads it.
    fn all_exports(
        &mut self,
        dep: &std::path::Path,
    ) -> Result<Vec<(String, u32)>, Thrown> {
        let collect = |m: &super::super::ExportSlots| -> Vec<(String, u32)> {
            m.iter()
                .filter(|(n, _)| n.as_str() != "default")
                .map(|(n, s)| (n.clone(), *s))
                .collect()
        };
        if let Some(&ns) = self.module_cache.get(dep) {
            return Ok(self
                .module_namespaces
                .get(&ns.heap_index())
                .map(collect)
                .unwrap_or_default());
        }
        if let Some(m) = self.module_own.get(dep) {
            return Ok(collect(m));
        }
        let ns = self.import_module_sync(dep, None)?;
        Ok(self
            .module_namespaces
            .get(&ns.heap_index())
            .map(collect)
            .unwrap_or_default())
    }
}

#[cfg(test)]
mod confined_budget_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    struct TestDir(std::path::PathBuf);

    impl TestDir {
        fn new() -> Self {
            let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("zipp-module-budget-{}-{id}", std::process::id()));
            std::fs::create_dir(&path).expect("create isolated module fixture directory");
            Self(path)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn with_confined_vm(test: impl FnOnce(&mut Vm<'_>, &std::path::Path)) {
        let dir = TestDir::new();
        let ast = crate::front::parse_script("").expect("parse empty host");
        let program = crate::compile::compile_program(&ast, "").expect("compile empty host");
        let mut vm = Vm::new(&program);
        vm.set_module_root(dir.path().to_path_buf(), 1024 * 1024)
            .expect("confine loader");
        test(&mut vm, dir.path());
    }

    #[test]
    fn namespace_sorts_keys_and_keeps_the_first_binding() {
        with_confined_vm(|vm, _| {
            vm.run().expect("initialize host realm");
            let first = vm.alloc_module_shared_slot().unwrap();
            let second = vm.alloc_module_shared_slot().unwrap();
            vm.globals[first as usize] = Value::int(1);
            vm.globals[second as usize] = Value::int(2);
            let idx = vm.alloc_empty_namespace();
            let exports = [("z".into(), first), ("a".into(), second), ("z".into(), second)];
            vm.populate_module_namespace(idx, &exports);
            let slots = vm.module_namespaces.get(&idx).unwrap();
            assert_eq!(slots.len(), 2);
            assert_eq!(slots.get("z"), Some(&first));
            let HeapObj::Object(map) = vm.heap.get(idx) else {
                panic!("missing namespace object");
            };
            assert_eq!(map.key_at(0), "a");
            assert_eq!(map.key_at(1), "z");
            assert_eq!(map.val_at(1), Value::int(1));
        });
    }

    #[test]
    fn repeated_canonical_reads_charge_only_observed_growth() {
        with_confined_vm(|vm, root| {
            let path = root.join("same.mjs");
            std::fs::write(&path, b"export const x=1;").expect("write fixture");
            let path = std::fs::canonicalize(path).expect("canonical fixture");

            let first = vm.read_module_bytes(&path).expect("first read");
            assert_eq!(vm.module_read_bytes.len(), 1);
            assert_eq!(vm.module_total_bytes, first.len() as u64);

            let second = vm.read_module_bytes(&path).expect("repeated read");
            assert_eq!(second, first);
            assert_eq!(vm.module_read_bytes.len(), 1);
            assert_eq!(vm.module_total_bytes, first.len() as u64);

            std::fs::write(&path, b"export const x=123456;").expect("grow fixture");
            let grown = vm.read_module_bytes(&path).expect("grown read");
            assert!(grown.len() > first.len());
            assert_eq!(vm.module_read_bytes.len(), 1);
            assert_eq!(vm.module_total_bytes, grown.len() as u64);
        });
    }

    #[test]
    fn deferred_typed_and_eager_views_share_the_same_path_charge() {
        with_confined_vm(|vm, root| {
            vm.run().expect("initialize host realm");
            let path = root.join("multi-view.mjs");
            std::fs::write(&path, b"export const value=7;").expect("write fixture");
            let path = std::fs::canonicalize(path).expect("canonical fixture");
            let expected = std::fs::metadata(&path).expect("fixture metadata").len();

            let deferred = vm
                .deferred_namespace_for(&path, None)
                .expect("deferred prescan");
            assert_eq!(vm.module_read_bytes.len(), 1);
            assert_eq!(vm.module_total_bytes, expected);

            vm.defer_ns_trigger(deferred.heap_index())
                .expect("trigger eager evaluation");
            assert_eq!(vm.module_read_bytes.len(), 1);
            assert_eq!(vm.module_total_bytes, expected);

            vm.import_module(&path, Some("text"))
                .expect("typed view of same canonical file");
            assert_eq!(vm.module_read_bytes.len(), 1);
            assert_eq!(vm.module_total_bytes, expected);
        });
    }

    #[test]
    fn distinct_confined_module_count_is_bounded() {
        with_confined_vm(|vm, root| {
            let mut first = None;
            for i in 0..CONFINED_MODULE_COUNT_LIMIT {
                let path = root.join(format!("m{i}.mjs"));
                std::fs::write(&path, []).expect("write fixture");
                let path = std::fs::canonicalize(path).expect("canonical fixture");
                vm.read_module_bytes(&path)
                    .expect("within module count budget");
                first.get_or_insert(path);
            }
            assert_eq!(vm.module_read_bytes.len(), CONFINED_MODULE_COUNT_LIMIT);

            // Cache/prescan/typed paths may reread an existing file after the
            // count is full; that must remain allowed and uncharged.
            vm.read_module_bytes(first.as_ref().expect("first path"))
                .expect("existing path is not double-charged");

            let extra = root.join("too-many.mjs");
            std::fs::write(&extra, []).expect("write extra fixture");
            let extra = std::fs::canonicalize(extra).expect("canonical extra fixture");
            let err = vm
                .read_module_bytes(&extra)
                .expect_err("new path past count cap must fail closed");
            assert!(err.0.contains("module count limit"), "got {err:?}");
        });
    }

    #[test]
    fn aggregate_bytes_are_checked_before_committing_a_new_path() {
        with_confined_vm(|vm, root| {
            let charged = root.join("already-charged.mjs");
            vm.module_read_bytes
                .insert(charged, CONFINED_MODULE_TOTAL_BYTES_LIMIT - 2);
            vm.module_total_bytes = CONFINED_MODULE_TOTAL_BYTES_LIMIT - 2;

            let path = root.join("overflow.mjs");
            std::fs::write(&path, b"abc").expect("write fixture");
            let path = std::fs::canonicalize(path).expect("canonical fixture");
            let err = vm
                .read_module_bytes(&path)
                .expect_err("aggregate overflow must fail closed");
            assert!(err.0.contains("aggregate module size limit"), "got {err:?}");
            assert!(!vm.module_read_bytes.contains_key(&path));
            assert_eq!(vm.module_total_bytes, CONFINED_MODULE_TOTAL_BYTES_LIMIT - 2);
        });
    }

    #[test]
    fn recursive_module_prescan_is_bounded_and_unwinds() {
        with_confined_vm(|vm, root| {
            for i in 0..=CONFINED_MODULE_RECURSION_LIMIT {
                let source = if i == CONFINED_MODULE_RECURSION_LIMIT {
                    String::new()
                } else {
                    format!("import './m{}.mjs';", i + 1)
                };
                std::fs::write(root.join(format!("m{i}.mjs")), source)
                    .expect("write chain fixture");
            }
            let entry = std::fs::canonicalize(root.join("m0.mjs")).expect("canonical entry");
            let mut seen = std::collections::HashSet::new();
            let err = vm
                .prescan_module_requests(&entry, &mut seen)
                .expect_err("deep request graph must fail closed");
            assert!(err.0.contains("module recursion limit"), "got {err:?}");
            assert_eq!(
                vm.module_load_depth, 0,
                "error path must unwind the counter"
            );
        });
    }

    #[test]
    fn deferred_import_walks_hit_the_canonical_caches_before_canonicalizing() {
        // Every deferred import re-walks the shared unevaluated graph; those
        // revisits pass canonical paths, so they must be cache probes rather
        // than a canonicalize syscall per visited node (K x G syscalls).
        const K: usize = 20;
        const G: usize = 20;
        with_confined_vm(|vm, root| {
            vm.run().expect("initialize host realm");
            let mut entry_src = String::new();
            for k in 0..K {
                entry_src.push_str(&format!("import defer * as n{k} from './a{k}.mjs';\n"));
                std::fs::write(root.join(format!("a{k}.mjs")), "import './c0.mjs';")
                    .expect("write deferred fixture");
            }
            for g in 0..G {
                let source = if g + 1 == G {
                    String::new()
                } else {
                    format!("import './c{}.mjs';", g + 1)
                };
                std::fs::write(root.join(format!("c{g}.mjs")), source)
                    .expect("write chain fixture");
            }
            std::fs::write(root.join("entry.mjs"), entry_src).expect("write entry");
            let entry = std::fs::canonicalize(root.join("entry.mjs")).expect("canonical entry");
            let before = CANONICALIZE_CALLS.with(|c| c.get());
            vm.import_module(&entry, None)
                .expect("deferred graph links");
            let calls = CANONICALIZE_CALLS.with(|c| c.get()) - before;
            assert!(
                calls > 0 && calls < 8 * (K + G),
                "{calls} canonicalize calls for {K} deferred imports over a {G}-module graph"
            );
        });
    }

    #[cfg(all(windows, not(feature = "safe-sandbox")))]
    #[test]
    fn windows_sibling_resolution_keeps_fallbacks_and_module_order() {
        let root = TestDir::new();
        let dir = root.path().join("children");
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(root.path().join("entry")).unwrap();
        let mut source = String::new();
        for i in 0..8 {
            std::fs::write(dir.join(format!("m{i}.mjs")), format!("console.log({i});")).unwrap();
            source.push_str(&format!("import '../children/m{i}.mjs';\n"));
        }
        std::fs::write(dir.join("other.mjs"), "console.log('unexpected');").unwrap();
        source.push_str("import '../children/m3';\n");
        source.push_str("import text from '../children/m0.mjs' with { type: 'text' }; console.log(text);");
        let main = root.path().join("entry/main.mjs");
        std::fs::write(&main, source).unwrap();
        let ast = crate::front::parse_script("").unwrap();
        let program = crate::compile::compile_program(&ast, "").unwrap();
        let mut vm = Vm::new(&program);
        vm.run().expect("initialize host realm");
        let before = CANONICALIZE_CALLS.with(|c| c.get());
        vm.import_module(&main, None).expect("load sibling imports");
        // The entry, one parent check and the extensionless fallback.
        assert_eq!(CANONICALIZE_CALLS.with(|c| c.get()) - before, 3);
        assert_eq!(vm.output, ["0", "1", "2", "3", "4", "5", "6", "7", "console.log(0);"]);
        let other = std::fs::canonicalize(dir.join("other.mjs")).unwrap();
        assert!(!vm.module_canon_memo.contains_key(&other));
    }

    #[cfg(all(windows, not(feature = "safe-sandbox")))]
    #[test]
    fn windows_sibling_resolution_accepts_only_exact_regular_files_outside_confinement() {
        let fixture = TestDir::new();
        let root = fixture.path();
        let dir = std::fs::canonicalize(root).unwrap();
        for name in ["a", "b", "c", "d", "e", "f", "Mixed"] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        std::fs::create_dir(dir.join("folder")).unwrap();
        // Creating file symlinks may require Developer Mode.
        let _ = std::os::windows::fs::symlink_file(dir.join("a"), dir.join("alias"));
        let imports = ["a", "b", "c", "d", "e", "f", "mixed", "alias", "folder", "missing"]
            .map(|name| crate::bytecode::ImportEntry {
                local_slot: u32::MAX,
                import: crate::bytecode::ImportName::SideEffect,
                specifier: format!("./{name}"),
                mtype: None,
            });
        let ast = crate::front::parse_script("").unwrap();
        let program = crate::compile::compile_program(&ast, "").unwrap();
        let mut vm = Vm::new(&program);
        vm.resolve_siblings(&dir, &imports);
        for name in ["a", "b", "c", "d", "e", "f"] {
            let path = dir.join(name);
            assert_eq!(vm.module_canon_memo.get(&path), Some(&path));
        }
        for name in ["mixed", "alias", "folder", "missing"] {
            let path = dir.join(name);
            assert!(!vm.module_canon_memo.contains_key(&path));
            assert_eq!(vm.resolve_module_path(&path).ok(), std::fs::canonicalize(path).ok());
        }
        vm.module_canon_memo.clear();
        vm.set_module_root(dir.clone(), 1024 * 1024).unwrap();
        vm.resolve_siblings(&dir, &imports);
        assert!(vm.module_canon_memo.is_empty());
    }

    #[test]
    fn repeated_bindings_share_a_resolved_path_but_keep_typed_records_distinct() {
        with_confined_vm(|vm, root| {
            vm.run().expect("initialize host realm");
            let source = "export const a = 1; export default 2;";
            std::fs::write(root.join("dep.mjs"), source).expect("write dependency");
            std::fs::write(
                root.join("entry.mjs"),
                "import b, { a } from './dep';
                 import * as ns from './dep';
                 import text from './dep' with { type: 'text' };
                 console.log(String(a + b + ns.a));
                 console.log(text);",
            )
            .expect("write entry");
            let entry = std::fs::canonicalize(root.join("entry.mjs")).expect("canonical entry");
            let before = CANONICALIZE_CALLS.with(|c| c.get());
            vm.import_module(&entry, None).expect("load extensionless imports");
            assert_eq!(vm.output, ["4", source]);
            assert_eq!(vm.module_read_bytes.len(), 2);
            assert_eq!(CANONICALIZE_CALLS.with(|c| c.get()) - before, 2);
        });
    }

    #[test]
    fn remapping_preserves_live_imports_and_direct_eval_scope() {
        with_confined_vm(|vm, root| {
            vm.run().expect("initialize host realm");
            let root = std::fs::canonicalize(root).expect("canonical module root");
            std::fs::write(
                root.join("dep.mjs"),
                "export let changing = 1;
                 export function write() { changing = 2; }
                 export const fixed = 3;",
            )
            .expect("write dependency");
            std::fs::write(
                root.join("entry.mjs"),
                "import { changing as alias, write, fixed } from './dep.mjs';
                 export { alias };
                 export const local = fixed;
                 write();
                 console.log(String(alias));",
            )
            .expect("write entry");
            let ns = vm.import_module(&root.join("entry.mjs"), None).expect("load entry");
            let exports = &vm.module_namespaces[&ns.heap_index()];
            let alias = exports["alias"];
            assert_eq!(vm.output, ["2"]);
            assert!(vm.bytecode_stored_slots.contains(&alias));
            assert!(!vm.immutable_module_consts.contains(&alias));
            assert!(vm.immutable_module_consts.contains(&exports["local"]));

            std::fs::write(
                root.join("scope.mjs"),
                "import { alias as ref } from './entry.mjs';
                 export function read() { return eval('ref'); }",
            )
            .expect("write scope");
            vm.import_module(&root.join("scope.mjs"), None).expect("load scope");
            let scope = vm.module_scopes.last().expect("direct eval needs a module scope");
            assert_eq!(scope.slots.get("ref"), Some(&alias));
        });
    }

    #[test]
    fn missing_dependency_precedes_link_errors_and_prevents_evaluation() {
        with_confined_vm(|vm, root| {
            vm.run().expect("initialize host realm");
            std::fs::write(root.join("dep.mjs"), "console.log('unexpected');")
                .expect("write dependency");
            std::fs::write(
                root.join("entry.mjs"),
                "import { missing } from './dep.mjs'; import './absent.mjs';",
            )
            .expect("write entry");
            let entry = std::fs::canonicalize(root.join("entry.mjs")).expect("canonical entry");
            let err = vm.import_module(&entry, None).expect_err("missing file");
            assert_eq!(err.0, MODULE_NOT_FOUND);
            assert!(vm.output.is_empty());
            assert!(!vm.module_cache.contains_key(&entry));
            assert!(vm.module_loading.is_empty());
        });
    }

    #[test]
    fn a_confined_module_url_names_no_host_path() {
        with_confined_vm(|vm, root| {
            vm.run().expect("initialize host realm");
            std::fs::create_dir(root.join("lib")).expect("create lib");
            std::fs::write(root.join("lib").join("dep.mjs"), "console.log(import.meta.url);")
                .expect("write dependency");
            std::fs::write(root.join("entry.mjs"), "import './lib/dep.mjs'; console.log(import.meta.url);")
                .expect("write entry");
            let entry = std::fs::canonicalize(root.join("entry.mjs")).expect("canonical entry");
            vm.import_module(&entry, None).expect("the graph runs");
            assert_eq!(vm.output, ["file:///lib/dep.mjs", "file:///entry.mjs"]);
        });
    }

    #[test]
    fn a_var_export_read_through_a_cycle_is_undefined_not_a_tdz() {
        with_confined_vm(|vm, root| {
            vm.run().expect("initialize host realm");
            std::fs::write(root.join("a.mjs"), "import { b } from './b.mjs'; export var A = 1;")
                .expect("write a");
            std::fs::write(root.join("b.mjs"), "import { A } from './a.mjs'; export var b = 2; console.log(String(A));")
                .expect("write b");
            let entry = std::fs::canonicalize(root.join("a.mjs")).expect("canonical entry");
            vm.import_module(&entry, None).expect("the cycle runs");
            assert_eq!(vm.output, ["undefined"]);
        });
    }

    #[test]
    fn a_barrel_evaluates_its_modules_in_order() {
        // `a` imports `B` back through the barrel while the barrel is linking:
        // binding it must not run `b` ahead of `a`.
        with_confined_vm(|vm, root| {
            vm.run().expect("initialize host realm");
            std::fs::write(root.join("barrel.mjs"), "export * from './a.mjs'; export * from './b.mjs';")
                .expect("write barrel");
            std::fs::write(root.join("a.mjs"), "import { B } from './barrel.mjs'; console.log('a'); export var A = { f() { return 1 } };")
                .expect("write a");
            std::fs::write(root.join("b.mjs"), "import { A } from './barrel.mjs'; console.log('b'); export var B = A.f();")
                .expect("write b");
            std::fs::write(root.join("main.mjs"), "import { B } from './barrel.mjs'; console.log(String(B));")
                .expect("write main");
            let entry = std::fs::canonicalize(root.join("main.mjs")).expect("canonical entry");
            vm.import_module(&entry, None).expect("the barrel runs");
            assert_eq!(vm.output, ["a", "b", "1"]);
        });
    }

    #[test]
    fn a_hoisted_function_is_callable_through_a_barrel_before_its_module_runs() {
        with_confined_vm(|vm, root| {
            vm.run().expect("initialize host realm");
            std::fs::write(root.join("barrel.mjs"), "export * from './a.mjs'; export * from './c.mjs';")
                .expect("write barrel");
            std::fs::write(root.join("a.mjs"), "import { f } from './barrel.mjs'; export const y = f();")
                .expect("write a");
            std::fs::write(root.join("c.mjs"), "export function f() { return 1 }").expect("write c");
            std::fs::write(root.join("main.mjs"), "import { y } from './barrel.mjs'; console.log(String(y));")
                .expect("write main");
            let entry = std::fs::canonicalize(root.join("main.mjs")).expect("canonical entry");
            vm.import_module(&entry, None).expect("the barrel runs");
            assert_eq!(vm.output, ["1"]);
        });
    }
}
