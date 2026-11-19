//! In-memory full-text index for ⌘⇧F.
//!
//! The index lives on the background [`crate::IndexWorker`] thread. For a
//! personal notes folder (thousands of files, a few MB) a lowered-text linear
//! scan is fast enough; swap the internals for an inverted index only if
//! profiling demands it — the public API must not change.

use std::path::{Path, PathBuf};

use pursion_core::text::Utf16Range;

/// One occurrence of the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    /// Absolute path of the note.
    pub path: PathBuf,
    /// 0-based line number of the match.
    pub line: usize,
    /// Match range in the whole document (UTF-16), for selecting it in the editor.
    pub range: Utf16Range,
    /// The matching line, trimmed to at most ~120 chars around the match.
    pub snippet: String,
    /// Match range within `snippet` (UTF-16), for bolding in the results list.
    pub snippet_range: Utf16Range,
}

/// Full-text index over note contents.
#[derive(Debug, Default)]
pub struct SearchIndex {
    // Implementation detail; the search feature agent owns the layout.
    _docs: Vec<(PathBuf, String)>,
}

impl SearchIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds or replaces the contents of `path`.
    pub fn upsert(&mut self, path: &Path, text: &str) {
        let _ = (path, text);
        todo!("pursion-search: SearchIndex::upsert")
    }

    /// Removes `path`; no-op if absent.
    pub fn remove(&mut self, path: &Path) {
        let _ = path;
        todo!("pursion-search: SearchIndex::remove")
    }

    /// Moves an entry to a new path without re-reading it; no-op if absent.
    pub fn rename(&mut self, from: &Path, to: &Path) {
        let _ = (from, to);
        todo!("pursion-search: SearchIndex::rename")
    }

    /// Number of indexed documents.
    pub fn len(&self) -> usize {
        self._docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self._docs.is_empty()
    }

    /// Case-insensitive (Unicode simple case folding) substring search. Returns
    /// at most `limit` hits ordered by path, then position. Whitespace-only
    /// queries return no hits.
    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        let _ = (query, limit);
        todo!("pursion-search: SearchIndex::search")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "SearchIndex not implemented yet"]
    fn finds_case_insensitive_with_utf16_ranges() {
        let mut idx = SearchIndex::new();
        idx.upsert(Path::new("/v/a.md"), "😀 Hello\nworld HELLO");
        let hits = idx.search("hello", 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].range, Utf16Range::new(3, 8));
        assert_eq!(hits[1].line, 1);
        assert_eq!(hits[1].range, Utf16Range::new(15, 20));
    }
}
