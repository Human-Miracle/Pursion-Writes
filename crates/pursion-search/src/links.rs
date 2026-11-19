//! Links between notes and the backlink graph.
//!
//! Recognised links:
//! * `[[Note Title]]` and `[[Note Title|alias]]` — resolved by file stem,
//!   case-insensitively, anywhere in the vault.
//! * `[text](relative/path.md)` — resolved relative to the linking note.
//!   External URLs (with a scheme) are ignored.

use std::path::{Path, PathBuf};

use pursion_core::text::Utf16Range;

/// Where a link points, before resolution.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LinkTarget {
    /// `[[Title]]` — the title as written (alias stripped).
    Wiki(String),
    /// `[x](path.md)` — the destination as written, percent-decoded.
    Path(PathBuf),
}

/// An outgoing link in a note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub target: LinkTarget,
    /// Range of the whole link syntax in the source note (UTF-16).
    pub range: Utf16Range,
}

/// A note that links to the queried note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backlink {
    /// Absolute path of the linking note.
    pub from: PathBuf,
    pub link: Link,
}

/// Extracts links from Markdown `text`, in document order. Links inside code
/// spans and fenced code blocks are ignored.
pub fn parse_links(text: &str) -> Vec<Link> {
    let _ = text;
    todo!("pursion-search: parse_links")
}

/// Graph of links between notes in one vault.
#[derive(Debug, Default)]
pub struct LinkGraph {
    // Implementation detail; the search feature agent owns the layout.
    _outgoing: Vec<(PathBuf, Vec<Link>)>,
}

impl LinkGraph {
    pub fn new() -> Self {
        Self::default()
    }

    /// Re-parses the links of `path` from `text`.
    pub fn update(&mut self, path: &Path, text: &str) {
        let _ = (path, text);
        todo!("pursion-search: LinkGraph::update")
    }

    /// Forgets `path` as a link source.
    pub fn remove(&mut self, path: &Path) {
        let _ = path;
        todo!("pursion-search: LinkGraph::remove")
    }

    /// Outgoing links of `path` (empty if unknown).
    pub fn outgoing(&self, path: &Path) -> &[Link] {
        let _ = path;
        todo!("pursion-search: LinkGraph::outgoing")
    }

    /// Notes linking to `path`, ordered by source path then position.
    pub fn backlinks(&self, path: &Path) -> Vec<Backlink> {
        let _ = path;
        todo!("pursion-search: LinkGraph::backlinks")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "parse_links not implemented yet"]
    fn parses_wiki_and_path_links() {
        let links = parse_links("See [[Other|alias]] and [x](sub/b.md) and [w](https://x.y).");
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].target, LinkTarget::Wiki("Other".into()));
        assert_eq!(links[0].range, Utf16Range::new(4, 19));
        assert_eq!(links[1].target, LinkTarget::Path("sub/b.md".into()));
    }
}
