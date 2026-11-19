//! The in-memory buffer for a single Markdown file.
//!
//! Ownership: a `Document` is owned by the main thread (the app's window
//! controller). It is `Send` so it may be moved, but it is never shared; other
//! threads receive *copies* of the text (e.g. for indexing).
//!
//! Source of truth: while a window is open, `NSTextStorage` is what the user
//! edits; the app mirrors every edit into the `Document` via
//! [`Document::replace_range`] (from `NSTextStorageDelegate`) so both always
//! hold identical text. `Document` is the source of truth for saving,
//! dirtiness and external-change detection.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::error::{CoreError, Result};
use crate::save::{atomic_write, resolve_target};
use crate::text::{self, TextEdit, Utf16Range};

/// What we last knew about the file on disk (after open, save or reload).
///
/// `hash` is a stable 64-bit FNV-1a hash of the exact file bytes (including any
/// BOM). It lets us ignore watcher events caused by our own saves and detect
/// external edits before overwriting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskState {
    pub modified: Option<SystemTime>,
    pub len: u64,
    pub hash: u64,
    /// `(device, inode)` of the file, to recognise it after a rename.
    pub id: Option<(u64, u64)>,
}

impl DiskState {
    fn of(bytes: &[u8], meta: Option<&fs::Metadata>) -> Self {
        Self {
            modified: meta.and_then(|m| m.modified().ok()),
            len: bytes.len() as u64,
            hash: content_hash(bytes),
            id: meta.map(file_id),
        }
    }
}

/// Result of comparing the document's last known disk state with the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalChange {
    /// Disk content equals what we last read or wrote (includes our own saves).
    Unchanged,
    /// Someone else changed the file. Contains the new disk text.
    /// The app decides: silently reload if the document is clean, otherwise ask.
    Modified { disk_text: String },
    /// The file no longer exists at `path` (deleted or moved away).
    Deleted,
}

/// A Markdown document: UTF-8 text plus file identity and dirty state.
#[derive(Debug, Clone)]
pub struct Document {
    path: Option<PathBuf>,
    text: String,
    /// `text` length in UTF-16 units, kept up to date on every change so
    /// the app can compare it with `NSTextStorage.length` in O(1).
    utf16_len: usize,
    dirty: bool,
    generation: u64,
    disk: Option<DiskState>,
    /// The file started with a UTF-8 BOM; it is stripped from `text` and
    /// written back on save.
    had_bom: bool,
}

impl Document {
    /// A new, empty, untitled document.
    pub fn new_untitled() -> Self {
        Self {
            path: None,
            text: String::new(),
            utf16_len: 0,
            dirty: false,
            generation: 0,
            disk: None,
            had_bom: false,
        }
    }

    /// Opens `path`, which must be UTF-8. The path is canonicalized (symlinks
    /// resolved) so watcher events match. A leading BOM is stripped from the
    /// text and restored when saving.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let path = fs::canonicalize(&path).map_err(|e| CoreError::io(&path, e))?;
        let (text, disk, had_bom) = read_disk(&path)?;
        Ok(Self {
            path: Some(path),
            utf16_len: text::utf16_len(&text),
            text,
            dirty: false,
            generation: 0,
            disk: Some(disk),
            had_bom,
        })
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Length in UTF-16 units; equals `NSTextStorage.length` when in sync.
    /// O(1): maintained incrementally.
    pub fn utf16_len(&self) -> usize {
        self.utf16_len
    }

    /// True if there are edits not yet written to disk.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Monotonic counter bumped on every content change. Background jobs
    /// (indexing, POS tagging) tag results with the generation they used and
    /// the app drops results whose generation is stale.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Replaces `range` (UTF-16, in the current text) with `replacement`.
    ///
    /// Returns the [`TextEdit`] to feed to the highlighter. Errors without
    /// modifying the document if `range` is invalid.
    pub fn replace_range(&mut self, range: Utf16Range, replacement: &str) -> Result<TextEdit> {
        let bytes = text::utf16_range_to_bytes(&self.text, range)?;
        self.text.replace_range(bytes, replacement);
        let new_len = text::utf16_len(replacement);
        // `range` was validated against the text, so it fits.
        self.utf16_len = self.utf16_len.saturating_sub(range.len()) + new_len;
        self.touch();
        Ok(TextEdit {
            old: range,
            new_len,
        })
    }

    /// Replaces the whole text (e.g. after an external reload the user accepted
    /// while keeping the document dirty). Marks the document dirty.
    pub fn set_text(&mut self, text: String) {
        self.utf16_len = text::utf16_len(&text);
        self.text = text;
        self.touch();
    }

    /// Writes the document to its path atomically and marks it clean.
    ///
    /// If the file changed on disk since we last read or wrote it, nothing is
    /// written and [`CoreError::Conflict`] is returned. A file that no longer
    /// exists is not a conflict (it is recreated). Use
    /// [`Document::save_overwriting`] once the user chose "keep mine".
    pub fn save(&mut self) -> Result<()> {
        let path = self.path.clone().ok_or(CoreError::Untitled)?;
        self.check_conflict(&path)?;
        self.write_to(&path)
    }

    /// Like [`Document::save`] but skips the conflict check.
    pub fn save_overwriting(&mut self) -> Result<()> {
        let path = self.path.clone().ok_or(CoreError::Untitled)?;
        self.write_to(&path)
    }

    /// Writes to `path`, which becomes the document's path. Saving to the
    /// document's own path performs the conflict check of [`Document::save`];
    /// any other path is written unconditionally (the caller's save panel has
    /// already confirmed replacing it).
    pub fn save_as(&mut self, path: impl Into<PathBuf>) -> Result<()> {
        let path = canonical_for_write(&path.into());
        if self.path.as_deref() == Some(path.as_path()) {
            self.check_conflict(&path)?;
        }
        self.write_to(&path)?;
        self.path = Some(path);
        Ok(())
    }

    /// Updates the path after the file was renamed/moved on disk (by us or
    /// detected via the watcher). Does not touch the disk other than
    /// canonicalizing the path when the file exists.
    pub fn relocate(&mut self, path: impl Into<PathBuf>) {
        self.path = Some(canonical_for_write(&path.into()));
    }

    /// After the file vanished from its path: the candidate that is the same
    /// file (same device and inode as when we last read or wrote it), i.e.
    /// where it was renamed or moved to. `None` if the document has no
    /// known file identity or no candidate matches.
    pub fn locate_moved(&self, candidates: &[PathBuf]) -> Option<PathBuf> {
        let id = self.disk.as_ref()?.id?;
        candidates
            .iter()
            .filter(|c| self.path.as_deref() != Some(c.as_path()))
            .find(|c| fs::metadata(c).is_ok_and(|m| m.is_file() && file_id(&m) == id))
            .cloned()
    }

    /// Writes `text` next to the document as
    /// `<stem> (conflict <stamp>).<ext>` (see [`conflict_copy_path`]), so the
    /// losing side of a save conflict is never thrown away. Returns the
    /// path written. Errors for untitled documents.
    pub fn save_conflict_copy(&self, text: &str, stamp: &str) -> Result<PathBuf> {
        let path = self.path.as_deref().ok_or(CoreError::Untitled)?;
        let copy = conflict_copy_path(path, stamp);
        atomic_write(&copy, text.as_bytes())?;
        Ok(copy)
    }

    /// Compares the disk with the last known state. Cheap when unchanged
    /// (one read + hash). Untitled documents always report `Unchanged`.
    pub fn check_external_change(&self) -> Result<ExternalChange> {
        let Some(path) = &self.path else {
            return Ok(ExternalChange::Unchanged);
        };
        match read_disk(path) {
            Ok((text, disk, _)) => {
                if self.disk.as_ref().map(|d| d.hash) == Some(disk.hash) {
                    Ok(ExternalChange::Unchanged)
                } else {
                    Ok(ExternalChange::Modified { disk_text: text })
                }
            }
            Err(CoreError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
                Ok(ExternalChange::Deleted)
            }
            Err(e) => Err(e),
        }
    }

    /// Discards in-memory text and reloads from disk; marks the document clean.
    pub fn reload(&mut self) -> Result<()> {
        let path = self.path.clone().ok_or(CoreError::Untitled)?;
        let (text, disk, had_bom) = read_disk(&path)?;
        self.utf16_len = text::utf16_len(&text);
        self.text = text;
        self.disk = Some(disk);
        self.had_bom = had_bom;
        self.dirty = false;
        self.generation += 1;
        Ok(())
    }

    /// Errors with `Conflict` if the disk no longer matches what we last saw.
    fn check_conflict(&self, path: &Path) -> Result<()> {
        let Some(known) = &self.disk else {
            return Ok(());
        };
        match read_disk(path) {
            Ok((disk_text, disk, _)) => {
                if disk.hash == known.hash {
                    Ok(())
                } else {
                    Err(CoreError::Conflict { disk_text })
                }
            }
            Err(CoreError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn write_to(&mut self, path: &Path) -> Result<()> {
        let mut bytes = Vec::with_capacity(self.text.len() + 3);
        if self.had_bom {
            bytes.extend_from_slice("\u{feff}".as_bytes());
        }
        bytes.extend_from_slice(self.text.as_bytes());
        atomic_write(path, &bytes)?;
        let meta = fs::metadata(path).ok();
        self.disk = Some(DiskState::of(&bytes, meta.as_ref()));
        self.dirty = false;
        Ok(())
    }

    fn touch(&mut self) {
        self.dirty = true;
        self.generation += 1;
    }
}

impl Default for Document {
    fn default() -> Self {
        Self::new_untitled()
    }
}

/// Canonicalizes `path` if it exists, else its parent plus the file name.
fn canonical_for_write(path: &Path) -> PathBuf {
    if path.exists() {
        return resolve_target(path);
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => fs::canonicalize(parent)
            .map(|p| p.join(name))
            .unwrap_or_else(|_| path.to_path_buf()),
        _ => path.to_path_buf(),
    }
}

/// Reads and decodes `path`. Returns the text without BOM, the disk state of
/// the exact bytes, and whether a BOM was present.
fn read_disk(path: &Path) -> Result<(String, DiskState, bool)> {
    let bytes = fs::read(path).map_err(|e| CoreError::io(path, e))?;
    let meta = fs::metadata(path).ok();
    let disk = DiskState::of(&bytes, meta.as_ref());
    let mut text = String::from_utf8(bytes).map_err(|_| CoreError::NotUtf8 {
        path: path.to_path_buf(),
    })?;
    let had_bom = text.starts_with('\u{feff}');
    if had_bom {
        text.drain(..'\u{feff}'.len_utf8());
    }
    Ok((text, disk, had_bom))
}

/// `<stem> (conflict <stamp>).<ext>` next to `path` (`.md` when `path` has
/// no extension). If that name is taken, ` 2`, ` 3`, … is appended to the
/// stamp so an earlier copy is never overwritten.
pub fn conflict_copy_path(path: &Path, stamp: &str) -> PathBuf {
    let dir = path.parent().unwrap_or_else(|| Path::new(""));
    let stem = path
        .file_stem()
        .map_or_else(|| "Untitled".into(), |s| s.to_string_lossy());
    let ext = path
        .extension()
        .map_or_else(|| "md".into(), |e| e.to_string_lossy());
    (1u32..)
        .map(|n| {
            let suffix = if n == 1 {
                String::new()
            } else {
                format!(" {n}")
            };
            dir.join(format!("{stem} (conflict {stamp}{suffix}).{ext}"))
        })
        .find(|p| fs::symlink_metadata(p).is_err())
        .unwrap_or_else(|| dir.join(format!("{stem} (conflict {stamp}).{ext}")))
}

fn file_id(meta: &fs::Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

fn content_hash(bytes: &[u8]) -> u64 {
    // FNV-1a, 64-bit: stable across Rust versions and platforms.
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_save_and_detect_external_change() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.md");
        fs::write(&p, "# Hi 😀\n").unwrap();

        let mut doc = Document::open(&p).unwrap();
        assert!(!doc.is_dirty());
        // Replace the emoji (UTF-16 offset 5, length 2) with "there".
        let edit = doc.replace_range(Utf16Range::new(5, 7), "there").unwrap();
        assert_eq!(edit.delta(), 3);
        assert_eq!(doc.text(), "# Hi there\n");
        assert!(doc.is_dirty());

        doc.save().unwrap();
        assert!(!doc.is_dirty());
        assert_eq!(
            doc.check_external_change().unwrap(),
            ExternalChange::Unchanged
        );

        fs::write(&p, "changed elsewhere").unwrap();
        assert!(matches!(
            doc.check_external_change().unwrap(),
            ExternalChange::Modified { .. }
        ));

        fs::remove_file(&p).unwrap();
        assert_eq!(
            doc.check_external_change().unwrap(),
            ExternalChange::Deleted
        );
    }

    #[test]
    fn save_detects_external_edit_and_force_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.md");
        fs::write(&p, "one").unwrap();
        let mut doc = Document::open(&p).unwrap();
        doc.set_text("mine".into());
        fs::write(&p, "theirs").unwrap();

        match doc.save() {
            Err(CoreError::Conflict { disk_text }) => assert_eq!(disk_text, "theirs"),
            other => panic!("expected conflict, got {other:?}"),
        }
        assert_eq!(fs::read_to_string(&p).unwrap(), "theirs");
        assert!(doc.is_dirty());

        doc.save_overwriting().unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "mine");
        assert!(!doc.is_dirty());
        doc.set_text("mine2".into());
        doc.save().unwrap();
    }

    #[test]
    fn save_after_delete_is_not_a_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.md");
        fs::write(&p, "one").unwrap();
        let mut doc = Document::open(&p).unwrap();
        fs::remove_file(&p).unwrap();
        doc.save().unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "one");
    }

    #[test]
    fn save_as_same_path_checks_conflict_other_path_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.md");
        fs::write(&p, "one").unwrap();
        let mut doc = Document::open(&p).unwrap();
        fs::write(&p, "theirs").unwrap();
        assert!(matches!(doc.save_as(&p), Err(CoreError::Conflict { .. })));
        let q = dir.path().join("b.md");
        doc.save_as(&q).unwrap();
        assert_eq!(doc.path().unwrap().file_name().unwrap(), "b.md");
        assert_eq!(fs::read_to_string(&q).unwrap(), "one");
    }

    #[test]
    fn open_canonicalizes_and_save_keeps_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real = fs::canonicalize(dir.path()).unwrap().join("real.md");
        fs::write(&real, "one").unwrap();
        let link = dir.path().join("link.md");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut doc = Document::open(&link).unwrap();
        assert_eq!(doc.path().unwrap(), real.as_path());
        doc.set_text("two".into());
        doc.save().unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "two");
    }

    #[test]
    fn bom_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.md");
        fs::write(&p, "\u{feff}hello").unwrap();
        let mut doc = Document::open(&p).unwrap();
        assert_eq!(doc.text(), "hello");
        doc.set_text("hello world".into());
        doc.save().unwrap();
        assert_eq!(fs::read(&p).unwrap(), "\u{feff}hello world".as_bytes());
        assert_eq!(
            doc.check_external_change().unwrap(),
            ExternalChange::Unchanged
        );
        doc.save().unwrap(); // no spurious conflict
    }

    #[test]
    fn content_hash_is_stable() {
        assert_eq!(content_hash(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(content_hash(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn utf16_len_is_tracked_incrementally() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.md");
        fs::write(&p, "\u{feff}aé😀\n").unwrap();
        let mut doc = Document::open(&p).unwrap();
        assert_eq!(doc.utf16_len(), text::utf16_len(doc.text()));
        let edits: [(usize, usize, &str); 4] =
            [(0, 0, "😀😀"), (2, 4, ""), (2, 4, "xyz"), (5, 7, "é\n")];
        for (start, end, with) in edits {
            doc.replace_range(Utf16Range::new(start, end), with)
                .unwrap();
            assert_eq!(doc.utf16_len(), text::utf16_len(doc.text()), "{doc:?}");
        }
        assert!(doc.replace_range(Utf16Range::new(0, 99), "x").is_err());
        assert_eq!(doc.utf16_len(), text::utf16_len(doc.text()));
        doc.set_text("ab😀".into());
        assert_eq!(doc.utf16_len(), 4);
        fs::write(&p, "x").unwrap();
        doc.reload().unwrap();
        assert_eq!(doc.utf16_len(), 1);
    }

    #[test]
    fn locate_moved_finds_renamed_file_by_identity() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let p = root.join("a.md");
        fs::write(&p, "one").unwrap();
        let other = root.join("other.md");
        fs::write(&other, "one").unwrap();
        let mut doc = Document::open(&p).unwrap();
        // Save once so the identity is that of the atomically written file.
        doc.set_text("two".into());
        doc.save().unwrap();

        let moved = root.join("renamed.txt");
        fs::rename(&p, &moved).unwrap();
        assert_eq!(
            doc.check_external_change().unwrap(),
            ExternalChange::Deleted
        );
        let candidates = [other.clone(), root.join("missing.md"), moved.clone()];
        assert_eq!(doc.locate_moved(&candidates), Some(moved.clone()));
        assert_eq!(doc.locate_moved(&[other]), None);

        doc.relocate(&moved);
        assert_eq!(doc.path(), Some(moved.as_path()));
        assert_eq!(
            doc.check_external_change().unwrap(),
            ExternalChange::Unchanged
        );
        assert_eq!(Document::new_untitled().locate_moved(&[moved]), None);
    }

    #[test]
    fn conflict_copies_never_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("notes.md");
        fs::write(&p, "mine").unwrap();
        let doc = Document::open(&p).unwrap();
        let first = doc.save_conflict_copy("theirs", "2026-11-19 1432").unwrap();
        assert_eq!(
            first.file_name().unwrap(),
            "notes (conflict 2026-11-19 1432).md"
        );
        let second = doc.save_conflict_copy("again", "2026-11-19 1432").unwrap();
        assert_eq!(
            second.file_name().unwrap(),
            "notes (conflict 2026-11-19 1432 2).md"
        );
        assert_eq!(fs::read_to_string(&first).unwrap(), "theirs");
        assert_eq!(fs::read_to_string(&second).unwrap(), "again");
        assert_eq!(fs::read_to_string(&p).unwrap(), "mine");

        let bare = conflict_copy_path(Path::new("/x/README"), "s");
        assert_eq!(bare, Path::new("/x/README (conflict s).md"));
        let txt = conflict_copy_path(Path::new("/x/a.txt"), "s");
        assert_eq!(txt, Path::new("/x/a (conflict s).txt"));
        assert!(matches!(
            Document::new_untitled().save_conflict_copy("x", "s"),
            Err(CoreError::Untitled)
        ));
    }

    #[test]
    fn invalid_range_leaves_text_untouched() {
        let mut doc = Document::new_untitled();
        doc.set_text("😀".into());
        assert!(doc.replace_range(Utf16Range::new(1, 2), "x").is_err());
        assert_eq!(doc.text(), "😀");
    }
}
