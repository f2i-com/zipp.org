//! File-backed projects for the modular Python CLI. Each run gets a fresh
//! manifest and a separate change log. Embedded and stdin runs cannot write
//! through to the disk.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use super::bytecode::{PyFile, PY_VFS_FILE_LIMIT};

type Stamp = (u64, Option<SystemTime>);

fn stamp(m: &fs::Metadata) -> Stamp {
    (m.len(), m.modified().ok())
}

#[derive(Default)]
pub(crate) struct Project {
    pub root: Option<PathBuf>,
    unreadable: Arc<Mutex<Vec<String>>>,
    loaded: HashMap<String, Stamp>,
    pub complete: bool,
    pub changes: Vec<(String, Option<String>)>,
}

impl Project {
    pub fn finish(self) -> bool {
        let Some(root) = self.root else {
            // Inline code and standard input have no folder to write to.
            if !self.changes.is_empty() {
                let names: Vec<_> = self.changes.iter().map(|(path, _)| path.as_str()).collect();
                eprintln!("zipp py: the program has no project folder, its file changes were discarded: {}", names.join(", "));
            }
            return true;
        };
        let unreadable = self.unreadable.lock().unwrap_or_else(|e| e.into_inner());
        if !unreadable.is_empty() {
            eprintln!("zipp py: files could not be read when the program opened them (it saw them as missing): {}", unreadable.join(", "));
        }
        if self.changes.is_empty() {
            return true;
        }
        if !self.complete {
            eprintln!("zipp py: incomplete project changes, nothing written back");
            return false;
        }
        // A failed lazy read must not turn a previously indexed path into
        // a new file, even if it disappeared before writeback.
        let blocked = unreadable.iter().map(|p| disk_key(p)).collect();
        let refused = write_project_changes(&root, self.changes, &self.loaded, &blocked);
        if !refused.is_empty() {
            eprintln!("zipp py: some project changes were not written back");
            for (path, reason) in &refused {
                eprintln!("zipp py: not written back: {path}: {reason}");
            }
        }
        refused.is_empty()
    }
}

fn module_name(path: &Path) -> Option<&str> {
    let stem = path.file_stem()?.to_str()?;
    let mut chars = stem.chars();
    (stem != "__main__"
        && stem.len() <= 200
        && matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then_some(stem)
}

fn read_file(path: &Path, expected: Stamp) -> Option<Vec<u8>> {
    let m = fs::symlink_metadata(path).ok()?;
    if is_link(&m) || !m.is_file() || stamp(&m) != expected {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(expected.0 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 == expected.0).then_some(bytes)
}

/// Index the same single folder used for sibling imports. Only Python
/// modules are read eagerly. Other files stay on disk until opened.
pub fn load(
    file: &str,
    modules: &mut Vec<(String, String)>,
    files: &mut Vec<(String, PyFile)>,
    mut project: Option<&mut Project>,
) -> Result<(), String> {
    if matches!(file, "<stdin>" | "<string>" | "<python>") {
        return Ok(());
    }
    let path = Path::new(file);
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !dir.is_dir() {
        return Ok(());
    }
    if let Some(p) = project.as_deref_mut() {
        p.root = Some(dir.to_owned());
    }
    let mut total = 0;
    let mut entries = Vec::new();
    for ent in fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .flatten()
    {
        let path = ent.path();
        let py = is_python_path(&path);
        if !py && project.is_none() {
            continue;
        }
        let Ok(m) = ent.metadata() else { continue };
        if is_link(&m) || !m.is_file() || m.len() > PY_VFS_FILE_LIMIT as u64 {
            continue;
        }
        entries.push((!py, path, stamp(&m)));
    }
    // Reserve the project's budget for importable code first. Prefer .py
    // to .pyw when both would supply the same module.
    entries.sort_unstable_by_key(|(data, path, _)| {
        (
            *data,
            path.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("pyw")),
        )
    });
    for (data, path, stamp) in entries {
        let Some(name) = path
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| valid_relative(s))
        else {
            continue;
        };
        if total + stamp.0 > 64 * 1024 * 1024 {
            continue;
        }
        let name = name.to_owned();
        if !data {
            if let Some(stem) = module_name(&path) {
                if modules.len() < 256 && !modules.iter().any(|(m, _)| m == stem) {
                    if let Ok(text) = fs::read_to_string(&path) {
                        modules.push((stem.to_owned(), text));
                    }
                }
            }
        }
        if let Some(p) = project.as_deref_mut() {
            p.loaded.insert(disk_key(&name), stamp);
        }
        let unreadable = project.as_ref().map(|p| Arc::clone(&p.unreadable));
        total += stamp.0;
        files.push((
            name,
            PyFile::Deferred {
                size: stamp.0 as usize,
                read: Arc::new(move || {
                    let bytes = read_file(&path, stamp);
                    if bytes.is_none() {
                        if let (Some(log), Some(name)) = (&unreadable, path.file_name()) {
                            log.lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push(name.to_string_lossy().into_owned());
                        }
                    }
                    bytes
                }),
            },
        ));
    }
    Ok(())
}

/// Apply the same extension rules as language detection.
fn is_python_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("py") || s.eq_ignore_ascii_case("pyw"))
}

// Windows junctions and other reparse points must not bypass the symlink policy.
fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

/// A root-relative `/` path the project may name: no empty, `.` or `..`
/// segment, no absolute or prefixed component, no NUL, and none of the
/// separators the host filesystem would read differently (`\` everywhere,
/// and `:`, which is stream syntax, on Windows).
fn valid_relative(relative: &str) -> bool {
    !relative.is_empty()
        && !relative.contains(['\\', '\0'])
        && !(cfg!(windows) && relative.contains(':'))
        && relative.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !(cfg!(windows) && part.ends_with([' ', '.']))
        })
        && Path::new(relative)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Refuse links in every existing component, including the final file.
/// The trusted CLI assumes another process is not replacing this tree mid-run.
fn checked_project_path(
    root: &Path,
    relative: &str,
    create_parents: bool,
) -> Result<PathBuf, String> {
    if !valid_relative(relative) {
        return Err(format!("invalid project path: {relative:?}"));
    }
    let parts: Vec<_> = relative.split('/').collect();
    let mut target = root.to_path_buf();
    for (i, part) in parts.iter().enumerate() {
        target.push(part);
        let parent = i + 1 < parts.len();
        match fs::symlink_metadata(&target) {
            Ok(metadata) => {
                if is_link(&metadata) {
                    return Err(format!(
                        "project path contains a symlink or reparse point: {}",
                        target.display()
                    ));
                }
                if parent && !metadata.is_dir() {
                    return Err(format!("not a project directory: {}", target.display()));
                }
                if !parent && !metadata.is_file() {
                    return Err(format!("not a regular project file: {}", target.display()));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if parent && create_parents {
                    fs::create_dir(&target).map_err(|e| format!("{}: {e}", target.display()))?;
                }
            }
            Err(error) => return Err(format!("{}: {error}", target.display())),
        }
    }
    Ok(target)
}

/// Fold case on platforms where project filenames normally alias by case.
fn disk_key(relative: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        relative.to_lowercase()
    } else {
        relative.to_owned()
    }
}

/// Replace through a fresh sibling so failed writes leave the original
/// intact and never truncate a hard link to another file.
fn replace_file(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.create_new(true).write(true);
    // A new name may be the destination of a private file's rename.
    // The VFS carries bytes only, so avoid granting access to other users.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    if let Ok(meta) = fs::metadata(target) {
        if meta.permissions().readonly() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            opts.mode(meta.permissions().mode() & 0o777);
        }
    }
    let tmp = target.with_file_name(format!(".zipp-write-{}.tmp", std::process::id()));
    let mut file = opts.open(&tmp)?;
    let result = file.write_all(bytes);
    drop(file);
    let result = result.and_then(|_| fs::rename(&tmp, target));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn validate_target(
    root: &Path,
    relative: &str,
    loaded: &HashMap<String, Stamp>,
) -> Result<PathBuf, String> {
    let target = checked_project_path(root, relative, false)?;
    match fs::symlink_metadata(&target) {
        Ok(m) if loaded.get(&disk_key(relative)) != Some(&stamp(&m)) => {
            Err("file was not loaded into the program or has since changed".into())
        }
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.to_string()),
        Err(_) if loaded.contains_key(&disk_key(relative)) => {
            Err("file was removed after project indexing".into())
        }
        _ => Ok(target),
    }
}

/// Validate all changes before modifying the project. Each change is a
/// final VFS state, so a rename is a write plus a separate deletion.
/// Apply deletions only after successful writes to preserve rename sources
/// if any destination was refused. Case aliases of a write survive.
fn write_project_changes(
    root: &Path,
    reported: Vec<(String, Option<String>)>,
    loaded: &HashMap<String, Stamp>,
    blocked: &HashSet<String>,
) -> Vec<(String, String)> {
    let mut refused = Vec::new();
    let mut writes = Vec::new();
    let mut deletions = Vec::new();
    for (path, data) in reported {
        if !blocked.is_empty() && blocked.contains(&disk_key(&path)) {
            refused.push((path, "file could not be read when opened".into()));
            continue;
        }
        match validate_target(root, &path, loaded) {
            Ok(target) => match data {
                Some(text) => writes.push((path, text)),
                None => deletions.push((path, target)),
            },
            Err(reason) => refused.push((path, reason)),
        }
    }
    let mut written = HashSet::new();
    for (path, text) in writes {
        let result = checked_project_path(root, &path, true).and_then(|target| {
            let bytes = decode_base64(&text).ok_or("invalid VFS data")?;
            replace_file(&target, &bytes).map_err(|e| e.to_string())
        });
        match result {
            Ok(()) => {
                written.insert(disk_key(&path));
            }
            Err(reason) => refused.push((path, reason)),
        }
    }
    let allow_delete = refused.is_empty();
    for (path, target) in deletions {
        if written.contains(&disk_key(&path)) {
            continue;
        }
        if !allow_delete {
            refused.push((path, "kept because another project change failed".into()));
        } else if let Err(e) = fs::remove_file(target) {
            if e.kind() != io::ErrorKind::NotFound {
                refused.push((path, e.to_string()));
            }
        }
    }
    refused
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => continue,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}
