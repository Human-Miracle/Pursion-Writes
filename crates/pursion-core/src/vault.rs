//! A vault is a folder of Markdown files shown in the library sidebar.
//!
//! Rules:
//! * Notes are files with extension `md` or `markdown` (case-insensitive).
//! * Hidden entries (name starts with `.`) are skipped, recursively. This also
//!   hides the temp files written by [`crate::atomic_write`].
//! * Paths handed out are absolute and live under [`Vault::root`].

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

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

    /// Creates an empty note `<title>.md` in `dir` (relative to root, `""` for
    /// root). `title` must be non-empty and must not contain `/`, `:` or a
    /// leading `.`. Errors with `AlreadyExists` instead of overwriting.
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

    /// Renames a note in place to `<new_title>.<same extension>`.
    pub fn rename_note(&self, from: &Path, new_title: &str) -> Result<PathBuf> {
        if !self.contains(from) {
            return Err(CoreError::InvalidPath(from.to_path_buf()));
        }
        validate_title(new_title, from)?;
        let ext = from
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or(DEFAULT_EXTENSION);
        let to = from.with_file_name(format!("{new_title}.{ext}"));
        if to.exists() && !same_file(from, &to) {
            return Err(CoreError::AlreadyExists(to));
        }
        fs::rename(from, &to).map_err(|e| CoreError::io(from, e))?;
        Ok(to)
    }

    fn note_path(&self, dir: &Path, title: &str) -> Result<PathBuf> {
        let dir_abs = self.root.join(dir);
        if dir.is_absolute()
            || !self.contains(&dir_abs)
            || dir.components().any(|c| {
                !matches!(
                    c,
                    std::path::Component::Normal(_) | std::path::Component::CurDir
                )
            })
        {
            return Err(CoreError::InvalidPath(dir_abs));
        }
        validate_title(title, &dir_abs)?;
        Ok(dir_abs.join(format!("{title}.{DEFAULT_EXTENSION}")))
    }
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

fn validate_title(title: &str, context: &Path) -> Result<()> {
    let bad = title.trim().is_empty() || title.starts_with('.') || title.contains(['/', ':', '\0']);
    if bad {
        return Err(CoreError::InvalidPath(context.join(title)));
    }
    Ok(())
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
}
