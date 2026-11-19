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

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::error::{CoreError, Result};
use crate::save::atomic_write;
use crate::text::{self, TextEdit, Utf16Range};

/// What we last knew about the file on disk (after open, save or reload).
///
/// `hash` is an in-process content hash (not stable across Rust versions; never
/// persist it). It lets us ignore watcher events caused by our own saves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskState {
    pub modified: Option<SystemTime>,
    pub len: u64,
    pub hash: u64,
}

impl DiskState {
    fn of(bytes: &[u8], modified: Option<SystemTime>) -> Self {
        Self {
            modified,
            len: bytes.len() as u64,
            hash: content_hash(bytes),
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
    dirty: bool,
    generation: u64,
    disk: Option<DiskState>,
}

impl Document {
    /// A new, empty, untitled document.
    pub fn new_untitled() -> Self {
        Self {
            path: None,
            text: String::new(),
            dirty: false,
            generation: 0,
            disk: None,
        }
    }

    /// Opens `path`, which must be UTF-8. A leading BOM is stripped.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let (text, disk) = read_disk(&path)?;
        Ok(Self {
            path: Some(path),
            text,
            dirty: false,
            generation: 0,
            disk: Some(disk),
        })
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Length in UTF-16 units; equals `NSTextStorage.length` when in sync.
    pub fn utf16_len(&self) -> usize {
        text::utf16_len(&self.text)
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
        self.touch();
        Ok(TextEdit {
            old: range,
            new_len: text::utf16_len(replacement),
        })
    }

    /// Replaces the whole text (e.g. after an external reload the user accepted
    /// while keeping the document dirty). Marks the document dirty.
    pub fn set_text(&mut self, text: String) {
        self.text = text;
        self.touch();
    }

    /// Writes the document to its path atomically and marks it clean.
    pub fn save(&mut self) -> Result<()> {
        let path = self.path.clone().ok_or(CoreError::Untitled)?;
        self.write_to(&path)
    }

    /// Writes to `path`, which becomes the document's path.
    pub fn save_as(&mut self, path: impl Into<PathBuf>) -> Result<()> {
        let path = path.into();
        self.write_to(&path)?;
        self.path = Some(path);
        Ok(())
    }

    /// Updates the path after the file was renamed/moved on disk (by us or
    /// detected via the watcher). Does not touch the disk.
    pub fn relocate(&mut self, path: impl Into<PathBuf>) {
        self.path = Some(path.into());
    }

    /// Compares the disk with the last known state. Cheap when unchanged
    /// (one read + hash). Untitled documents always report `Unchanged`.
    pub fn check_external_change(&self) -> Result<ExternalChange> {
        let Some(path) = &self.path else {
            return Ok(ExternalChange::Unchanged);
        };
        match read_disk(path) {
            Ok((text, disk)) => {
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
        let (text, disk) = read_disk(&path)?;
        self.text = text;
        self.disk = Some(disk);
        self.dirty = false;
        self.generation += 1;
        Ok(())
    }

    fn write_to(&mut self, path: &Path) -> Result<()> {
        atomic_write(path, self.text.as_bytes())?;
        let modified = fs::metadata(path).and_then(|m| m.modified()).ok();
        self.disk = Some(DiskState::of(self.text.as_bytes(), modified));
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

fn read_disk(path: &Path) -> Result<(String, DiskState)> {
    let bytes = fs::read(path).map_err(|e| CoreError::io(path, e))?;
    let modified = fs::metadata(path).and_then(|m| m.modified()).ok();
    let disk = DiskState::of(&bytes, modified);
    let mut text = String::from_utf8(bytes).map_err(|_| CoreError::NotUtf8 {
        path: path.to_path_buf(),
    })?;
    if text.starts_with('\u{feff}') {
        text.drain(..'\u{feff}'.len_utf8());
    }
    Ok((text, disk))
}

fn content_hash(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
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
    fn invalid_range_leaves_text_untouched() {
        let mut doc = Document::new_untitled();
        doc.set_text("😀".into());
        assert!(doc.replace_range(Utf16Range::new(1, 2), "x").is_err());
        assert_eq!(doc.text(), "😀");
    }
}
