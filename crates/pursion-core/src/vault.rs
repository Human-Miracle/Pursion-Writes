//! A vault is a folder of Markdown files shown in the library sidebar.
//!
//! Rules:
//! * Notes are files with extension `md` or `markdown` (case-insensitive).
//! * Hidden entries (name starts with `.`) are skipped, recursively. This also
//!   hides the temp files written by [`crate::atomic_write`].
//! * Paths handed out are absolute and live under [`Vault::root`].
//! * A note's title is its file name without extension; a project is a folder
//!   inside the vault. All mutating operations validate names with
//!   [`validate_name`] and keep every path inside the vault root (lexically
//!   and, for existing paths, after resolving symlinks).

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use unicode_normalization::UnicodeNormalization;

use crate::error::{CoreError, Result};

/// Extensions treated as notes (lowercase, without dot).
pub const NOTE_EXTENSIONS: &[&str] = &["md", "markdown"];

/// Extension used for newly created notes.
pub const DEFAULT_EXTENSION: &str = "md";

/// One note file in the vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultEntry {
    /// Absolute path.
    pub path: PathBuf,
    /// Path relative to the vault root (used for display, sorting and fuzzy matching).
    pub rel_path: PathBuf,
    /// File stem, used as the note's display title.
    pub title: String,
    pub modified: Option<SystemTime>,
    pub len: u64,
}

/// One visible folder (project) inside the vault, empty or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderEntry {
    /// Absolute path.
    pub path: PathBuf,
    /// Path relative to the vault root (never empty: the root is not listed).
    pub rel_path: PathBuf,
    /// Folder name, used as the project's display title.
    pub name: String,
    pub modified: Option<SystemTime>,
}

/// Longest file name (in UTF-8 bytes) accepted by APFS and others.
pub const MAX_NAME_BYTES: usize = 255;

/// A library folder.
#[derive(Debug, Clone)]
pub struct Vault {
    root: PathBuf,
}

impl Vault {
    /// Opens a vault rooted at `root` (canonicalized). Errors if it is not a directory.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        let root = fs::canonicalize(root).map_err(|e| CoreError::io(root, e))?;
        if !root.is_dir() {
            return Err(CoreError::InvalidPath(root));
        }
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// True if `path` names a note file by extension and is not hidden.
    pub fn is_note_path(path: &Path) -> bool {
        let visible = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| !n.starts_with('.'));
        let ext_ok = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| NOTE_EXTENSIONS.iter().any(|n| e.eq_ignore_ascii_case(n)));
        visible && ext_ok
    }

    /// True if `path` is inside the vault root (lexical check, no I/O). A
    /// path with a `..` component is never inside: `<root>/../x` starts with
    /// the root but names a file outside it.
    pub fn contains(&self, path: &Path) -> bool {
        path.starts_with(&self.root)
            && !path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
    }

    /// Recursively lists all notes, sorted by `rel_path`. Unreadable
    /// subdirectories are skipped rather than failing the whole listing;
    /// an unreadable root is an error.
    pub fn list(&self) -> Result<Vec<VaultEntry>> {
        let mut out = Vec::new();
        let rd = fs::read_dir(&self.root).map_err(|e| CoreError::io(&self.root, e))?;
        self.walk(rd, &mut out);
        out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        Ok(out)
    }

    fn walk(&self, rd: fs::ReadDir, out: &mut Vec<VaultEntry>) {
        for entry in rd.flatten() {
            let path = entry.path();
            let hidden = entry.file_name().to_string_lossy().starts_with('.');
            let Ok(ft) = entry.file_type() else { continue };
            if hidden {
                continue;
            }
            if ft.is_dir() {
                if let Ok(sub) = fs::read_dir(&path) {
                    self.walk(sub, out);
                }
            } else if ft.is_file() && Self::is_note_path(&path) {
                if let Some(e) = self.entry_for(&path) {
                    out.push(e);
                }
            }
        }
    }

    /// Builds a [`VaultEntry`] for an existing note under the root.
    pub fn entry_for(&self, path: &Path) -> Option<VaultEntry> {
        let rel_path = path.strip_prefix(&self.root).ok()?.to_path_buf();
        let meta = fs::metadata(path).ok()?;
        Some(VaultEntry {
            path: path.to_path_buf(),
            title: path.file_stem()?.to_string_lossy().into_owned(),
            rel_path,
            modified: meta.modified().ok(),
            len: meta.len(),
        })
    }

    /// Recursively lists every visible folder under the root (empty or not),
    /// sorted by `rel_path`. Hidden folders and symlinks are skipped. This is
    /// the companion of [`Vault::list`], which only yields notes: the sidebar
    /// merges both so empty projects show up.
    pub fn list_folders(&self) -> Result<Vec<FolderEntry>> {
        let rd = fs::read_dir(&self.root).map_err(|e| CoreError::io(&self.root, e))?;
        let mut out = Vec::new();
        self.walk_folders(rd, &mut out);
        out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        Ok(out)
    }

    fn walk_folders(&self, rd: fs::ReadDir, out: &mut Vec<FolderEntry>) {
        for entry in rd.flatten() {
            let path = entry.path();
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if !ft.is_dir() {
                continue;
            }
            if let Ok(rel_path) = path.strip_prefix(&self.root) {
                out.push(FolderEntry {
                    rel_path: rel_path.to_path_buf(),
                    name: entry.file_name().to_string_lossy().into_owned(),
                    modified: entry.metadata().ok().and_then(|m| m.modified().ok()),
                    path: path.clone(),
                });
            }
            if let Ok(sub) = fs::read_dir(&path) {
                self.walk_folders(sub, out);
            }
        }
    }

    /// Every note under `dir` (absolute inside the root, or relative to it),
    /// recursively, sorted. Use it to re-index before a folder is renamed,
    /// moved or trashed. Returns an empty list when `dir` is outside the
    /// vault, missing or not a directory.
    pub fn notes_under(&self, dir: &Path) -> Vec<PathBuf> {
        let Ok(dir) = self.resolve_dir(dir) else {
            return Vec::new();
        };
        let Ok(rd) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        self.walk(rd, &mut out);
        let mut paths: Vec<PathBuf> = out.into_iter().map(|e| e.path).collect();
        paths.sort();
        paths
    }

    /// Creates an empty note `<title>.md` in `dir` (relative to root, `""` for
    /// root; an absolute path inside the root is accepted too). `title` goes
    /// through [`validate_name`]; a title already ending in `.md`/`.markdown`
    /// keeps it. Errors with `AlreadyExists` instead of overwriting.
    pub fn create_note(&self, dir: &Path, title: &str) -> Result<PathBuf> {
        let path = self.note_path(dir, title)?;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(CoreError::AlreadyExists(path))
            }
            Err(e) => Err(CoreError::io(&path, e)),
        }
    }

    /// Like [`Vault::create_note`], but first creates `dir` (and its parents)
    /// under the root. The path is validated before anything is created, so
    /// a `dir` with `..` or an absolute path creates nothing.
    pub fn create_note_creating_dirs(&self, dir: &Path, title: &str) -> Result<PathBuf> {
        let path = self.note_path(dir, title)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| CoreError::io(parent, e))?;
        }
        self.create_note(dir, title)
    }

    /// Renames a note in place. `new_title` goes through [`validate_name`];
    /// the file keeps its extension unless the new title ends in a note
    /// extension itself. Case-only renames work on case-insensitive volumes.
    /// Errors with `AlreadyExists` when another file has that name.
    pub fn rename_note(&self, from: &Path, new_title: &str) -> Result<PathBuf> {
        self.check_inside(from, false)?;
        let ext = from
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or(DEFAULT_EXTENSION);
        let file_name = note_file_name(new_title, ext)?;
        self.rename_to(from, &file_name)
    }

    /// Creates the folder `name` inside `parent_dir` (relative to the root,
    /// `""` for the root, or an absolute path inside it). Errors with
    /// `AlreadyExists` instead of reusing an existing entry.
    pub fn create_folder(&self, parent_dir: &Path, name: &str) -> Result<PathBuf> {
        let parent = self.resolve_dir(parent_dir)?;
        let name = validate_name(name)?;
        let path = parent.join(name);
        match fs::create_dir(&path) {
            Ok(()) => Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(CoreError::AlreadyExists(path))
            }
            Err(e) => Err(CoreError::io(&path, e)),
        }
    }

    /// Renames a folder in place (the vault root itself cannot be renamed).
    /// Case-only renames work on case-insensitive volumes. Every note path
    /// below `dir` changes: call [`Vault::notes_under`] first to re-index.
    pub fn rename_folder(&self, dir: &Path, new_name: &str) -> Result<PathBuf> {
        let dir = self.resolve_item_dir(dir)?;
        let name = validate_name(new_name)?;
        self.rename_to(&dir, &name)
    }

    /// Moves a note or folder into `to_dir` (relative to the root, `""` for
    /// the root, or absolute inside it), keeping its file name, and returns
    /// the new path. Moving into the current parent is a no-op. Errors:
    /// `AlreadyExists` on a name collision, `InvalidPath` for a folder moved
    /// into itself or a descendant, for the root, hidden or non-note items,
    /// and anything outside the vault.
    pub fn move_item(&self, from: &Path, to_dir: &Path) -> Result<PathBuf> {
        self.check_inside(from, false)?;
        let meta = fs::symlink_metadata(from).map_err(|e| CoreError::io(from, e))?;
        let name = from
            .file_name()
            .ok_or_else(|| CoreError::InvalidPath(from.to_path_buf()))?;
        let is_dir = meta.is_dir();
        let movable = if is_dir {
            !name.to_string_lossy().starts_with('.')
        } else {
            meta.is_file() && Self::is_note_path(from)
        };
        if from == self.root || !movable {
            return Err(CoreError::InvalidPath(from.to_path_buf()));
        }
        let dest_dir = self.resolve_dir(to_dir)?;
        if is_dir {
            let src = fs::canonicalize(from).map_err(|e| CoreError::io(from, e))?;
            let dst = fs::canonicalize(&dest_dir).map_err(|e| CoreError::io(&dest_dir, e))?;
            if dst.starts_with(&src) {
                return Err(CoreError::InvalidPath(dest_dir));
            }
        }
        let to = dest_dir.join(name);
        if to == from {
            return Ok(to);
        }
        if fs::symlink_metadata(&to).is_ok() {
            return Err(CoreError::AlreadyExists(to));
        }
        fs::rename(from, &to).map_err(|e| CoreError::io(from, e))?;
        Ok(to)
    }

    /// Renames `from` (a file or folder) to `file_name` in the same
    /// directory, tolerating case-only and normalisation-only changes.
    fn rename_to(&self, from: &Path, file_name: &str) -> Result<PathBuf> {
        let to = from.with_file_name(file_name);
        if to != from && fs::symlink_metadata(&to).is_ok() && !same_file(from, &to) {
            return Err(CoreError::AlreadyExists(to));
        }
        fs::rename(from, &to).map_err(|e| CoreError::io(from, e))?;
        Ok(to)
    }

    fn note_path(&self, dir: &Path, title: &str) -> Result<PathBuf> {
        let dir_abs = self.resolve_dir(dir)?;
        let file_name = note_file_name(title, DEFAULT_EXTENSION)?;
        Ok(dir_abs.join(file_name))
    }

    /// Resolves a directory argument: relative to the root, or absolute inside
    /// it. Rejects `..`, hidden components and symlink escapes. The directory
    /// itself may not exist yet (parents are checked), except where callers
    /// go on to require it.
    fn resolve_dir(&self, dir: &Path) -> Result<PathBuf> {
        let abs = if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            self.root.join(dir)
        };
        let bad_component = abs.components().any(|c| matches!(c, Component::ParentDir));
        let rel = abs.strip_prefix(&self.root).ok();
        let hidden = rel.is_none_or(|r| {
            r.components().any(|c| match c {
                Component::Normal(n) => n.to_string_lossy().starts_with('.'),
                Component::CurDir => false,
                _ => true,
            })
        });
        if bad_component || hidden {
            return Err(CoreError::InvalidPath(abs));
        }
        let abs: PathBuf = abs.components().collect(); // drops `.` components
        self.check_inside(&abs, true)?;
        Ok(abs)
    }

    /// An existing, non-root, non-hidden folder inside the vault.
    fn resolve_item_dir(&self, dir: &Path) -> Result<PathBuf> {
        self.check_inside(dir, false)?;
        let hidden = dir
            .file_name()
            .is_none_or(|n| n.to_string_lossy().starts_with('.'));
        let is_dir = fs::symlink_metadata(dir)
            .map_err(|e| CoreError::io(dir, e))?
            .is_dir();
        if dir == self.root || hidden || !is_dir {
            return Err(CoreError::InvalidPath(dir.to_path_buf()));
        }
        Ok(dir.to_path_buf())
    }

    /// Lexical containment plus a symlink check: the nearest existing
    /// ancestor of `path` (of its parent when `follow_final` is false, since
    /// the item itself may legitimately be a symlink) must resolve inside
    /// the root.
    fn check_inside(&self, path: &Path, follow_final: bool) -> Result<()> {
        if !self.contains(path) {
            return Err(CoreError::InvalidPath(path.to_path_buf()));
        }
        let start = if follow_final {
            Some(path)
        } else {
            path.parent()
        };
        let resolved = start
            .into_iter()
            .flat_map(Path::ancestors)
            .find_map(|a| fs::canonicalize(a).ok());
        match resolved {
            Some(r) if r.starts_with(&self.root) => Ok(()),
            _ => Err(CoreError::InvalidPath(path.to_path_buf())),
        }
    }
}

/// Validates and normalises a note title or folder name: trims whitespace,
/// NFC-normalises (what macOS file names use), and rejects empty names, `/`,
/// `:`, NUL, a leading `.` (hidden) and anything over [`MAX_NAME_BYTES`]
/// bytes of UTF-8. The error carries the offending name as its path.
pub fn validate_name(name: &str) -> Result<String> {
    let name: String = name.trim().nfc().collect();
    let bad = name.is_empty()
        || name.starts_with('.')
        || name.contains(['/', ':', '\0'])
        || name.len() > MAX_NAME_BYTES;
    if bad {
        return Err(CoreError::InvalidPath(PathBuf::from(name)));
    }
    Ok(name)
}

/// File name for a note titled `title`: the validated title, plus `.ext`
/// unless it already ends in a note extension. The result must also fit in
/// [`MAX_NAME_BYTES`].
fn note_file_name(title: &str, ext: &str) -> Result<String> {
    let name = validate_name(title)?;
    let has_ext = Path::new(&name).extension().is_some_and(|e| {
        e.to_str()
            .is_some_and(|e| NOTE_EXTENSIONS.iter().any(|n| e.eq_ignore_ascii_case(n)))
    });
    // A bare ".md" is not a title (it is hidden and was rejected above).
    let file_name = if has_ext {
        name
    } else {
        format!("{name}.{ext}")
    };
    if file_name.len() > MAX_NAME_BYTES {
        return Err(CoreError::InvalidPath(PathBuf::from(file_name)));
    }
    Ok(file_name)
}

/// True if both paths resolve to the same file (same device and inode). This
/// is what makes case-only renames work on case-insensitive volumes.
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_notes_recursively_skipping_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join("b.md"), "").unwrap();
        fs::write(root.join("sub/a.markdown"), "").unwrap();
        fs::write(root.join("notes.txt"), "").unwrap();
        fs::write(root.join(".hidden.md"), "").unwrap();
        fs::write(root.join(".git/x.md"), "").unwrap();

        let v = Vault::open(root).unwrap();
        let rels: Vec<_> = v.list().unwrap().into_iter().map(|e| e.rel_path).collect();
        assert_eq!(
            rels,
            vec![PathBuf::from("b.md"), PathBuf::from("sub/a.markdown")]
        );
    }

    #[test]
    fn create_and_rename() {
        let dir = tempfile::tempdir().unwrap();
        let v = Vault::open(dir.path()).unwrap();
        let p = v.create_note(Path::new(""), "Draft").unwrap();
        assert!(matches!(
            v.create_note(Path::new(""), "Draft"),
            Err(CoreError::AlreadyExists(_))
        ));
        assert!(v.create_note(Path::new("../x"), "Nope").is_err());
        assert!(v.create_note(Path::new(""), "a/b").is_err());
        let q = v.rename_note(&p, "Final").unwrap();
        assert_eq!(q.file_name().unwrap(), "Final.md");
    }

    #[test]
    fn create_note_creating_dirs_validates_before_creating() {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(base.join("vault")).unwrap();
        let v = Vault::open(base.join("vault")).unwrap();
        let p = v
            .create_note_creating_dirs(Path::new("a/b"), "Note")
            .unwrap();
        assert_eq!(p, v.root().join("a/b/Note.md"));
        assert!(p.is_file());
        assert!(v
            .create_note_creating_dirs(Path::new("../../x/y"), "Note")
            .is_err());
        assert!(!base.join("x").exists());
        assert!(v
            .create_note_creating_dirs(Path::new("/tmp/abs"), "Note")
            .is_err());
        assert!(v.rename_note(&v.root().join("../x.md"), "y").is_err());
    }

    #[test]
    fn case_only_rename_and_collision() {
        let dir = tempfile::tempdir().unwrap();
        let v = Vault::open(dir.path()).unwrap();
        let p = v.create_note(Path::new(""), "draft").unwrap();
        let q = v.rename_note(&p, "Draft").unwrap();
        assert_eq!(q.file_name().unwrap(), "Draft.md");
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["Draft.md".to_string()]);

        let other = v.create_note(Path::new(""), "Other").unwrap();
        assert!(matches!(
            v.rename_note(&other, "Draft"),
            Err(CoreError::AlreadyExists(_))
        ));
    }

    // ---- folders, names, moves ----

    fn vault_in_subdir() -> (tempfile::TempDir, PathBuf, Vault) {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(base.join("vault")).unwrap();
        let v = Vault::open(base.join("vault")).unwrap();
        (dir, base, v)
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut n: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        n.sort();
        n
    }

    #[test]
    fn validate_name_rules() {
        assert_eq!(validate_name("  Hello  ").unwrap(), "Hello");
        for bad in [
            "", "   ", "\t\n", "a/b", "a:b", ".hidden", "  .x", "a\0b", ".", "..",
        ] {
            assert!(validate_name(bad).is_err(), "{bad:?} should be rejected");
        }
        assert!(validate_name(&"a".repeat(255)).is_ok());
        assert!(validate_name(&"a".repeat(256)).is_err());
        // The limit is in bytes, not chars: 128 two-byte chars = 256 bytes.
        assert!(validate_name(&"é".repeat(127)).is_ok());
        assert!(validate_name(&"é".repeat(128)).is_err());
        // Inner dots, spaces and non-ASCII are fine.
        assert_eq!(
            validate_name("v1.2 draft – 日本").unwrap(),
            "v1.2 draft – 日本"
        );
    }

    #[test]
    fn validate_name_normalises_to_nfc() {
        let nfd = "Cafe\u{301}";
        let out = validate_name(nfd).unwrap();
        assert_eq!(out, "Caf\u{e9}");
        assert_eq!(out.len(), 5);
        // NFD input that is too long as NFD but fits as NFC is accepted.
        assert!(validate_name(&"e\u{301}".repeat(127)).is_ok());
    }

    #[test]
    fn note_names_keep_or_append_extension() {
        let dir = tempfile::tempdir().unwrap();
        let v = Vault::open(dir.path()).unwrap();
        let root = Path::new("");
        assert_eq!(
            v.create_note(root, "Plain").unwrap().file_name().unwrap(),
            "Plain.md"
        );
        assert_eq!(
            v.create_note(root, "kept.md").unwrap().file_name().unwrap(),
            "kept.md"
        );
        assert_eq!(
            v.create_note(root, "long.markdown")
                .unwrap()
                .file_name()
                .unwrap(),
            "long.markdown"
        );
        assert_eq!(
            v.create_note(root, "v1.2 notes")
                .unwrap()
                .file_name()
                .unwrap(),
            "v1.2 notes.md"
        );
        // "kept" and "kept.md" are the same note.
        assert!(matches!(
            v.create_note(root, "kept"),
            Err(CoreError::AlreadyExists(_))
        ));
        // Title is trimmed.
        assert_eq!(
            v.create_note(root, "  Spaced  ")
                .unwrap()
                .file_name()
                .unwrap(),
            "Spaced.md"
        );
        // Bare extension is hidden, so not a title.
        assert!(v.create_note(root, ".md").is_err());
        // The final name (with extension) must fit too.
        assert!(v.create_note(root, &"a".repeat(253)).is_err());
        assert!(v.create_note(root, &"a".repeat(252)).is_ok());
    }

    #[test]
    fn rename_note_keeps_extension_and_validates() {
        let dir = tempfile::tempdir().unwrap();
        let v = Vault::open(dir.path()).unwrap();
        fs::write(v.root().join("old.markdown"), "x").unwrap();
        let q = v
            .rename_note(&v.root().join("old.markdown"), " New ")
            .unwrap();
        assert_eq!(q.file_name().unwrap(), "New.markdown");
        assert_eq!(fs::read_to_string(&q).unwrap(), "x");
        let r = v.rename_note(&q, "Other.md").unwrap();
        assert_eq!(r.file_name().unwrap(), "Other.md");
        for bad in ["", "a/b", ".x", "a:b"] {
            assert!(v.rename_note(&r, bad).is_err());
        }
        assert!(r.exists());
    }

    #[test]
    fn unicode_note_and_folder_names_are_nfc() {
        let dir = tempfile::tempdir().unwrap();
        let v = Vault::open(dir.path()).unwrap();
        let note = v.create_note(Path::new(""), "Cafe\u{301} notes").unwrap();
        assert_eq!(
            note.file_name().unwrap().to_str().unwrap(),
            "Caf\u{e9} notes.md"
        );
        let folder = v.create_folder(Path::new(""), "Nin\u{303}o").unwrap();
        assert_eq!(folder.file_name().unwrap().to_str().unwrap(), "Ni\u{f1}o");
        let moved = v.move_item(&note, &folder).unwrap();
        assert_eq!(moved, folder.join("Caf\u{e9} notes.md"));
        // Renaming to the NFD spelling of the same name is not a collision
        // on APFS (same file) and yields the NFC name either way.
        let r = v.rename_folder(&folder, "Nin\u{303}o").unwrap();
        assert_eq!(r.file_name().unwrap().to_str().unwrap(), "Ni\u{f1}o");
        assert!(v
            .create_folder(Path::new(""), "日本語 😀")
            .unwrap()
            .is_dir());
    }

    #[test]
    fn create_folder_nested_and_collisions() {
        let (_g, _base, v) = vault_in_subdir();
        let a = v.create_folder(Path::new(""), "Projects").unwrap();
        assert_eq!(a, v.root().join("Projects"));
        assert!(a.is_dir());
        // Relative and absolute parents both work.
        let b = v.create_folder(Path::new("Projects"), "Novel").unwrap();
        assert_eq!(b, v.root().join("Projects/Novel"));
        let c = v.create_folder(&b, "Drafts").unwrap();
        assert_eq!(c, v.root().join("Projects/Novel/Drafts"));
        // Trimmed name.
        let d = v.create_folder(Path::new(""), "  Spaced  ").unwrap();
        assert_eq!(d.file_name().unwrap(), "Spaced");
        // Collision with a folder and with a file; neither is touched.
        assert!(matches!(
            v.create_folder(Path::new(""), "Projects"),
            Err(CoreError::AlreadyExists(_))
        ));
        fs::write(v.root().join("file"), "keep").unwrap();
        assert!(matches!(
            v.create_folder(Path::new(""), "file"),
            Err(CoreError::AlreadyExists(_))
        ));
        assert_eq!(fs::read_to_string(v.root().join("file")).unwrap(), "keep");
        // Missing parent is an I/O error, not auto-created.
        assert!(v.create_folder(Path::new("nope"), "X").is_err());
        assert!(!v.root().join("nope").exists());
        // A note can live in a nested project.
        let n = v
            .create_note(Path::new("Projects/Novel/Drafts"), "Ch 1")
            .unwrap();
        assert!(n.is_file());
    }

    #[test]
    fn create_folder_rejects_bad_names_and_escapes() {
        let (_g, base, v) = vault_in_subdir();
        for bad in ["", "  ", "a/b", "a:b", ".git", "a\0b", "../x", ".."] {
            assert!(v.create_folder(Path::new(""), bad).is_err(), "{bad:?}");
        }
        assert!(v.create_folder(Path::new(""), &"x".repeat(256)).is_err());
        assert!(v.create_folder(Path::new("../"), "Out").is_err());
        assert!(v.create_folder(Path::new("a/../../"), "Out").is_err());
        assert!(v.create_folder(Path::new("/tmp"), "Out").is_err());
        assert!(v.create_folder(&base, "Out").is_err());
        assert!(v.create_folder(&v.root().join("../"), "Out").is_err());
        assert!(!base.join("Out").exists());
        assert_eq!(names_in(v.root()), Vec::<String>::new());
        // Hidden parent is refused.
        fs::create_dir(v.root().join(".git")).unwrap();
        assert!(v.create_folder(Path::new(".git"), "x").is_err());
    }

    #[test]
    fn symlink_escape_is_rejected() {
        let (_g, base, v) = vault_in_subdir();
        fs::create_dir(base.join("outside")).unwrap();
        std::os::unix::fs::symlink(base.join("outside"), v.root().join("link")).unwrap();
        assert!(v.create_folder(Path::new("link"), "X").is_err());
        assert!(v.create_note(Path::new("link"), "X").is_err());
        assert!(!base.join("outside/X").exists());
        assert!(!base.join("outside/X.md").exists());
        // Moving into the link is refused; so is acting on an item inside it.
        let n = v.create_note(Path::new(""), "N").unwrap();
        assert!(v.move_item(&n, &v.root().join("link")).is_err());
        assert!(n.exists());
        fs::write(base.join("outside/o.md"), "").unwrap();
        assert!(v.rename_note(&v.root().join("link/o.md"), "p").is_err());
        assert!(v
            .move_item(&v.root().join("link/o.md"), Path::new(""))
            .is_err());
        assert!(base.join("outside/o.md").exists());
    }

    #[test]
    fn rename_folder_basic_and_collision() {
        let (_g, _base, v) = vault_in_subdir();
        let a = v.create_folder(Path::new(""), "Alpha").unwrap();
        let note = v.create_note(Path::new("Alpha"), "n").unwrap();
        v.create_folder(Path::new(""), "Beta").unwrap();
        let r = v.rename_folder(&a, "  Gamma ").unwrap();
        assert_eq!(r, v.root().join("Gamma"));
        assert!(!a.exists());
        assert!(v.root().join("Gamma/n.md").is_file());
        assert!(!note.exists());
        assert!(matches!(
            v.rename_folder(&r, "Beta"),
            Err(CoreError::AlreadyExists(_))
        ));
        assert!(r.is_dir(), "failed rename leaves the folder alone");
        // Collides with a file of that name too.
        fs::write(v.root().join("taken"), "").unwrap();
        assert!(matches!(
            v.rename_folder(&r, "taken"),
            Err(CoreError::AlreadyExists(_))
        ));
        // Same name is a harmless no-op.
        assert_eq!(v.rename_folder(&r, "Gamma").unwrap(), r);
        for bad in ["", "a/b", ".x", "a:b"] {
            assert!(v.rename_folder(&r, bad).is_err());
        }
    }

    #[test]
    fn rename_folder_case_only() {
        let (_g, _base, v) = vault_in_subdir();
        let a = v.create_folder(Path::new(""), "novel").unwrap();
        v.create_note(Path::new("novel"), "ch1").unwrap();
        let r = v.rename_folder(&a, "Novel").unwrap();
        assert_eq!(r.file_name().unwrap(), "Novel");
        assert_eq!(names_in(v.root()), vec!["Novel".to_string()]);
        assert_eq!(names_in(&r), vec!["ch1.md".to_string()]);
        // Nested too.
        let nested = v.create_folder(&r, "inner").unwrap();
        let r2 = v.rename_folder(&nested, "INNER").unwrap();
        assert_eq!(
            names_in(&r),
            vec!["INNER".to_string(), "ch1.md".to_string()]
        );
        assert_eq!(r2, r.join("INNER"));
    }

    #[test]
    fn rename_folder_rejects_root_files_and_outside() {
        let (_g, base, v) = vault_in_subdir();
        assert!(v.rename_folder(v.root(), "X").is_err());
        let n = v.create_note(Path::new(""), "n").unwrap();
        assert!(v.rename_folder(&n, "X").is_err());
        assert!(v.rename_folder(&v.root().join("missing"), "X").is_err());
        assert!(v.rename_folder(&base, "X").is_err());
        assert!(v.rename_folder(&v.root().join("../vault"), "X").is_err());
        fs::create_dir(v.root().join(".git")).unwrap();
        assert!(v.rename_folder(&v.root().join(".git"), "git").is_err());
        assert!(v.root().join(".git").exists());
        assert!(base.join("vault").exists());
    }

    #[test]
    fn move_note_between_folders() {
        let (_g, _base, v) = vault_in_subdir();
        let a = v.create_folder(Path::new(""), "A").unwrap();
        let b = v.create_folder(&a, "B").unwrap();
        let n = v.create_note(Path::new(""), "note").unwrap();
        fs::write(&n, "body").unwrap();
        let m = v.move_item(&n, &a).unwrap();
        assert_eq!(m, a.join("note.md"));
        assert_eq!(fs::read_to_string(&m).unwrap(), "body");
        assert!(!n.exists());
        // Relative target, deeper.
        let m2 = v.move_item(&m, Path::new("A/B")).unwrap();
        assert_eq!(m2, b.join("note.md"));
        // Back to the root with "".
        let m3 = v.move_item(&m2, Path::new("")).unwrap();
        assert_eq!(m3, v.root().join("note.md"));
        // Same parent is a no-op.
        assert_eq!(v.move_item(&m3, v.root()).unwrap(), m3);
        assert_eq!(fs::read_to_string(&m3).unwrap(), "body");
    }

    #[test]
    fn move_collision_leaves_both_untouched() {
        let (_g, _base, v) = vault_in_subdir();
        let a = v.create_folder(Path::new(""), "A").unwrap();
        let n1 = v.create_note(Path::new(""), "same").unwrap();
        let n2 = v.create_note(Path::new("A"), "same").unwrap();
        fs::write(&n1, "one").unwrap();
        fs::write(&n2, "two").unwrap();
        assert!(matches!(
            v.move_item(&n1, &a),
            Err(CoreError::AlreadyExists(_))
        ));
        assert_eq!(fs::read_to_string(&n1).unwrap(), "one");
        assert_eq!(fs::read_to_string(&n2).unwrap(), "two");
        // Folder collision: a folder "A" at root vs "A" inside "X".
        let x = v.create_folder(Path::new(""), "X").unwrap();
        v.create_folder(&x, "A").unwrap();
        assert!(matches!(
            v.move_item(&a, &x),
            Err(CoreError::AlreadyExists(_))
        ));
        assert!(a.is_dir());
        // A folder cannot take the place of a same-named note either.
        let nf = v.create_note(Path::new("X"), "A").unwrap();
        assert!(nf.exists());
    }

    #[test]
    fn move_folder_with_contents() {
        let (_g, _base, v) = vault_in_subdir();
        let src = v.create_folder(Path::new(""), "Src").unwrap();
        let sub = v.create_folder(&src, "Sub").unwrap();
        let n = v.create_note(&sub, "deep").unwrap();
        let dst = v.create_folder(Path::new(""), "Dst").unwrap();
        let moved = v.move_item(&src, &dst).unwrap();
        assert_eq!(moved, dst.join("Src"));
        assert!(!src.exists());
        assert!(dst.join("Src/Sub/deep.md").is_file());
        assert!(!n.exists());
        // And back out to the root.
        let back = v.move_item(&moved, Path::new("")).unwrap();
        assert_eq!(back, v.root().join("Src"));
        assert!(back.join("Sub/deep.md").is_file());
    }

    #[test]
    fn move_folder_into_itself_or_descendant_rejected() {
        let (_g, _base, v) = vault_in_subdir();
        let a = v.create_folder(Path::new(""), "A").unwrap();
        let b = v.create_folder(&a, "B").unwrap();
        let c = v.create_folder(&b, "C").unwrap();
        for target in [&a, &b, &c] {
            assert!(
                matches!(v.move_item(&a, target), Err(CoreError::InvalidPath(_))),
                "into {target:?}"
            );
        }
        assert!(v.move_item(&b, &c).is_err());
        assert!(c.is_dir() && b.is_dir() && a.is_dir());
        // A sibling whose name merely starts with the same prefix is fine.
        let ab = v.create_folder(Path::new(""), "AB").unwrap();
        assert_eq!(v.move_item(&a, &ab).unwrap(), ab.join("A"));
    }

    #[test]
    fn move_rejects_root_outside_hidden_and_non_notes() {
        let (_g, base, v) = vault_in_subdir();
        let a = v.create_folder(Path::new(""), "A").unwrap();
        let n = v.create_note(Path::new(""), "n").unwrap();
        assert!(v.move_item(v.root(), &a).is_err());
        assert!(v.move_item(&base, &a).is_err());
        assert!(v.move_item(&n, &base).is_err());
        assert!(v.move_item(&n, Path::new("..")).is_err());
        assert!(v.move_item(&n, Path::new("../..")).is_err());
        assert!(v.move_item(&n, Path::new("/tmp")).is_err());
        assert!(v.move_item(&n, Path::new("missing")).is_err());
        assert!(n.exists());
        fs::write(base.join("out.md"), "").unwrap();
        assert!(v.move_item(&base.join("out.md"), &a).is_err());
        assert!(v.move_item(&v.root().join("../out.md"), &a).is_err());
        fs::write(v.root().join("plain.txt"), "").unwrap();
        assert!(v.move_item(&v.root().join("plain.txt"), &a).is_err());
        fs::create_dir(v.root().join(".git")).unwrap();
        assert!(v.move_item(&v.root().join(".git"), &a).is_err());
        assert!(v.move_item(&n, &v.root().join(".git")).is_err());
        assert!(v.move_item(&v.root().join("ghost.md"), &a).is_err());
    }

    #[test]
    fn list_folders_includes_empty_and_skips_hidden() {
        let (_g, _base, v) = vault_in_subdir();
        assert!(v.list_folders().unwrap().is_empty());
        v.create_folder(Path::new(""), "Empty").unwrap();
        let full = v.create_folder(Path::new(""), "Full").unwrap();
        v.create_note(&full, "n").unwrap();
        let inner = v.create_folder(&full, "Inner").unwrap();
        v.create_folder(&inner, "Deep").unwrap();
        fs::create_dir_all(v.root().join(".git/objects")).unwrap();
        fs::create_dir_all(v.root().join("Full/.cache")).unwrap();

        let folders = v.list_folders().unwrap();
        let rels: Vec<_> = folders.iter().map(|f| f.rel_path.clone()).collect();
        assert_eq!(
            rels,
            vec![
                PathBuf::from("Empty"),
                PathBuf::from("Full"),
                PathBuf::from("Full/Inner"),
                PathBuf::from("Full/Inner/Deep"),
            ]
        );
        assert_eq!(folders[0].name, "Empty");
        assert_eq!(folders[0].path, v.root().join("Empty"));
        assert_eq!(folders[3].name, "Deep");
        // list() still yields notes only.
        assert_eq!(v.list().unwrap().len(), 1);
    }

    #[test]
    fn list_folders_tracks_create_rename_move() {
        let (_g, _base, v) = vault_in_subdir();
        let a = v.create_folder(Path::new(""), "A").unwrap();
        let b = v.create_folder(Path::new(""), "B").unwrap();
        let rels = |v: &Vault| -> Vec<String> {
            v.list_folders()
                .unwrap()
                .into_iter()
                .map(|f| f.rel_path.to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(rels(&v), vec!["A", "B"]);
        v.move_item(&a, &b).unwrap();
        assert_eq!(rels(&v), vec!["B", "B/A"]);
        v.rename_folder(&b, "C").unwrap();
        assert_eq!(rels(&v), vec!["C", "C/A"]);
    }

    #[test]
    fn notes_under_lists_recursively() {
        let (_g, base, v) = vault_in_subdir();
        let a = v.create_folder(Path::new(""), "A").unwrap();
        let b = v.create_folder(&a, "B").unwrap();
        let n1 = v.create_note(&a, "one").unwrap();
        let n2 = v.create_note(&b, "two").unwrap();
        let n3 = v.create_note(Path::new(""), "root").unwrap();
        fs::write(a.join("skip.txt"), "").unwrap();
        fs::create_dir(a.join(".hid")).unwrap();
        fs::write(a.join(".hid/x.md"), "").unwrap();
        v.create_folder(Path::new(""), "Empty").unwrap();

        let mut under_a = vec![n1.clone(), n2.clone()];
        under_a.sort();
        assert_eq!(v.notes_under(&a), under_a);
        assert_eq!(v.notes_under(Path::new("A/B")), vec![n2.clone()]);
        assert_eq!(
            v.notes_under(&v.root().join("Empty")),
            Vec::<PathBuf>::new()
        );
        let mut all = vec![n1, n2, n3];
        all.sort();
        assert_eq!(v.notes_under(Path::new("")), all);
        assert_eq!(v.notes_under(v.root()), all);
        // Escapes, missing dirs and files give nothing.
        assert!(v.notes_under(&base).is_empty());
        assert!(v.notes_under(Path::new("..")).is_empty());
        assert!(v.notes_under(Path::new("missing")).is_empty());
        assert!(v.notes_under(&a.join("one.md")).is_empty());
    }

    #[test]
    fn notes_under_before_and_after_rename_gives_reindex_mapping() {
        let (_g, _base, v) = vault_in_subdir();
        let a = v.create_folder(Path::new(""), "A").unwrap();
        v.create_note(&a, "x").unwrap();
        v.create_note(&a, "y").unwrap();
        let before = v.notes_under(&a);
        let r = v.rename_folder(&a, "Z").unwrap();
        let after = v.notes_under(&r);
        assert_eq!(before.len(), 2);
        let mapped: Vec<_> = before
            .iter()
            .map(|p| r.join(p.strip_prefix(&a).unwrap()))
            .collect();
        assert_eq!(mapped, after);
        assert!(v.notes_under(&a).is_empty());
    }
}
