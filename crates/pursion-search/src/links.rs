//! Links between notes and the backlink graph.
//!
//! Recognised links:
//! * `[[Note Title]]`, `[[Note Title|alias]]` and `[[Note Title#Heading]]` —
//!   resolved by file stem, case-insensitively, anywhere in the vault.
//!   Names and paths are compared NFC-normalized (NFD == NFC).
//! * `[text](relative/path.md)` — resolved relative to the linking note.
//!   External URLs (with a scheme), in-page `#anchors` and images are ignored.
//!
//! Links inside fenced code blocks and inline code spans are ignored. Inline
//! constructs are only recognised within a single line.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use pursion_core::text::{Utf16Cursor, Utf16Range};
use unicode_normalization::UnicodeNormalization;

/// Where a link points, before resolution.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LinkTarget {
    /// `[[Title]]` — the title as written (alias and `#heading` stripped).
    Wiki(String),
    /// `[x](path.md)` — the destination as written, percent-decoded, without
    /// any `#fragment`.
    Path(PathBuf),
}

/// An outgoing link in a note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub target: LinkTarget,
    /// The `#heading` / `#fragment` part of the destination, if any.
    pub heading: Option<String>,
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
    let mut raw: Vec<(usize, usize, LinkTarget, Option<String>)> = Vec::new();
    let mut fence: Option<(u8, usize)> = None;
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        match fence {
            Some((ch, len)) => {
                if is_fence_close(content, ch, len) {
                    fence = None;
                }
            }
            None => {
                if let Some(open) = fence_open(content) {
                    fence = Some(open);
                } else {
                    scan_line(content, offset, &mut raw);
                }
            }
        }
        offset += line.len();
    }
    let mut cursor = Utf16Cursor::new(text);
    let mut out = Vec::with_capacity(raw.len());
    for (s, e, target, heading) in raw {
        if let (Ok(a), Ok(b)) = (cursor.to_utf16(s), cursor.to_utf16(e)) {
            out.push(Link {
                target,
                heading,
                range: Utf16Range::new(a, b),
            });
        }
    }
    out
}

/// Opening fence: up to 3 spaces, then 3+ backticks or tildes. Returns the
/// fence char and run length.
fn fence_open(line: &str) -> Option<(u8, usize)> {
    let t = line.trim_start_matches(' ');
    if line.len() - t.len() > 3 {
        return None;
    }
    let ch = *t.as_bytes().first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let n = t.bytes().take_while(|&b| b == ch).count();
    if n < 3 {
        return None;
    }
    // Backtick fences may not have backticks in the info string.
    if ch == b'`' && t[n..].contains('`') {
        return None;
    }
    Some((ch, n))
}

fn is_fence_close(line: &str, ch: u8, len: usize) -> bool {
    let t = line.trim_start_matches(' ');
    if line.len() - t.len() > 3 {
        return false;
    }
    let n = t.bytes().take_while(|&b| b == ch).count();
    n >= len && t[n..].trim().is_empty()
}

/// Scans one line (no line terminator); `base` is its byte offset in the text.
fn scan_line(line: &str, base: usize, out: &mut Vec<(usize, usize, LinkTarget, Option<String>)>) {
    let b = line.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        match b[i] {
            b'\\' => {
                // Skip the escaped char (keep UTF-8 boundaries intact).
                i += 1;
                if let Some(c) = line[i..].chars().next() {
                    i += c.len_utf8();
                }
            }
            b'`' => {
                let n = b[i..].iter().take_while(|&&c| c == b'`').count();
                i = match find_closing_run(b, i + n, n) {
                    Some(end) => end,
                    None => i + n,
                };
            }
            b'[' => {
                if b.get(i + 1) == Some(&b'[') {
                    if let Some((end, target, heading)) = parse_wiki(line, i) {
                        out.push((base + i, base + end, target, heading));
                        i = end;
                        continue;
                    }
                } else if i == 0 || b[i - 1] != b'!' {
                    if let Some((end, target, heading)) = parse_md_link(line, i) {
                        out.push((base + i, base + end, target, heading));
                        i = end;
                        continue;
                    }
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
}

/// Finds a backtick run of exactly `n` starting at or after `from`; returns the
/// index just past it.
fn find_closing_run(b: &[u8], from: usize, n: usize) -> Option<usize> {
    let mut i = from;
    while i < b.len() {
        if b[i] == b'`' {
            let run = b[i..].iter().take_while(|&&c| c == b'`').count();
            if run == n {
                return Some(i + run);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

type Parsed = (usize, LinkTarget, Option<String>);

/// `[[...]]` starting at `start`; returns the end index (past `]]`).
fn parse_wiki(line: &str, start: usize) -> Option<Parsed> {
    let rest = &line[start + 2..];
    let close = rest.find("]]")?;
    let inner = &rest[..close];
    if inner.contains(['[', ']']) {
        return None;
    }
    let target_part = inner.split('|').next().unwrap_or("");
    let (name, heading) = match target_part.split_once('#') {
        Some((n, h)) => (n, Some(h.trim().to_owned()).filter(|h| !h.is_empty())),
        None => (target_part, None),
    };
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    Some((
        start + 2 + close + 2,
        LinkTarget::Wiki(name.to_owned()),
        heading,
    ))
}

/// `[text](dest)` starting at `start`.
fn parse_md_link(line: &str, start: usize) -> Option<Parsed> {
    let b = line.as_bytes();
    // Matching `]` with nesting and escapes.
    let mut depth = 0usize;
    let mut i = start;
    let close = loop {
        if i >= b.len() {
            return None;
        }
        match b[i] {
            b'\\' => i += 1,
            b'[' => depth += 1,
            b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break i;
                }
            }
            _ => {}
        }
        i += 1;
    };
    if b.get(close + 1) != Some(&b'(') {
        return None;
    }
    let dest_start = close + 2;
    // Matching `)` with balanced parens; `<...>` destinations may contain spaces.
    let mut j = dest_start;
    let mut parens = 0usize;
    let mut angle = false;
    let end = loop {
        if j >= b.len() {
            return None;
        }
        match b[j] {
            b'\\' => j += 1,
            b'<' if j == dest_start => angle = true,
            b'>' if angle => angle = false,
            b'(' if !angle => parens += 1,
            b')' if !angle => {
                if parens == 0 {
                    break j;
                }
                parens -= 1;
            }
            _ => {}
        }
        j += 1;
    };
    let raw = line[dest_start..end].trim();
    let dest = if let Some(rest) = raw.strip_prefix('<') {
        rest.split('>').next().unwrap_or("")
    } else {
        // Drop an optional title: first whitespace-separated token.
        raw.split_whitespace().next().unwrap_or("")
    };
    let (path_part, heading) = match dest.split_once('#') {
        Some((p, h)) => (p, Some(percent_decode(h)).filter(|h| !h.is_empty())),
        None => (dest, None),
    };
    if path_part.is_empty() || has_scheme(path_part) || path_part.starts_with("//") {
        return None;
    }
    Some((
        end + 1,
        LinkTarget::Path(PathBuf::from(percent_decode(path_part))),
        heading,
    ))
}

/// True for `scheme:` prefixes such as `https:`, `mailto:`.
fn has_scheme(s: &str) -> bool {
    let Some(colon) = s.find(':') else {
        return false;
    };
    let scheme = &s[..colon];
    colon >= 2
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Lexically normalises `.` and `..` components.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Folds a note name or path for comparison: lowercase, NFC-normalized
/// (an NFD `e\u{301}` equals the NFC `é`). Used for wiki-link resolution
/// here and in the app.
pub fn fold_name(s: &str) -> String {
    s.to_lowercase().nfc().collect()
}

/// Lowercased, NFC-normalized name without a trailing `.md`.
fn lower_no_ext(s: &str) -> String {
    let l = fold_name(s);
    l.strip_suffix(".md").map(str::to_owned).unwrap_or(l)
}

/// `p` with every component NFC-normalized (macOS stores names as NFD on
/// some volumes; links may be typed either way).
fn nfc_path(p: &Path) -> PathBuf {
    match p.to_str() {
        Some(s) => PathBuf::from(s.nfc().collect::<String>()),
        None => p.to_path_buf(),
    }
}

/// Does `link` found in `source` point at the note `target`?
fn resolves_to(link: &Link, source: &Path, target: &Path) -> bool {
    match &link.target {
        LinkTarget::Wiki(name) => {
            let name = lower_no_ext(name.trim_matches('/'));
            if name.is_empty() {
                return false;
            }
            let full = lower_no_ext(&target.with_extension("").to_string_lossy());
            // Whole trailing path components must match (stem when no '/').
            full == name || full.ends_with(&format!("/{name}"))
        }
        LinkTarget::Path(rel) => {
            let joined = nfc_path(&match source.parent() {
                Some(dir) => normalize(&dir.join(rel)),
                None => normalize(rel),
            });
            let t = nfc_path(&normalize(target));
            if joined == t {
                return true;
            }
            // Extension-less link to a Markdown note.
            joined.extension().is_none() && joined.with_extension("md") == t
        }
    }
}

/// Graph of links between notes in one vault.
#[derive(Debug, Default)]
pub struct LinkGraph {
    outgoing: BTreeMap<PathBuf, Vec<Link>>,
}

impl LinkGraph {
    pub fn new() -> Self {
        Self::default()
    }

    /// Re-parses the links of `path` from `text`.
    pub fn update(&mut self, path: &Path, text: &str) {
        self.outgoing.insert(path.to_path_buf(), parse_links(text));
    }

    /// Forgets `path` as a link source.
    pub fn remove(&mut self, path: &Path) {
        self.outgoing.remove(path);
    }

    /// Moves the outgoing links of `from` to `to` (a renamed note keeps its
    /// links). No-op if `from` is unknown. Links *to* the note resolve lazily
    /// (by stem / relative path), so they need no bookkeeping.
    pub fn rename(&mut self, from: &Path, to: &Path) {
        if from == to {
            return;
        }
        if let Some(links) = self.outgoing.remove(from) {
            self.outgoing.insert(to.to_path_buf(), links);
        }
    }

    /// Outgoing links of `path` (empty if unknown).
    pub fn outgoing(&self, path: &Path) -> &[Link] {
        self.outgoing.get(path).map_or(&[], Vec::as_slice)
    }

    /// Notes linking to `path`, ordered by source path then position. A note's
    /// links to itself are not reported.
    pub fn backlinks(&self, path: &Path) -> Vec<Backlink> {
        let mut out = Vec::new();
        for (from, links) in &self.outgoing {
            if from == path {
                continue;
            }
            for link in links {
                if resolves_to(link, from, path) {
                    out.push(Backlink {
                        from: from.clone(),
                        link: link.clone(),
                    });
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(text: &str) -> Vec<LinkTarget> {
        parse_links(text).into_iter().map(|l| l.target).collect()
    }

    fn wiki(s: &str) -> LinkTarget {
        LinkTarget::Wiki(s.into())
    }

    #[test]
    fn parses_wiki_and_path_links() {
        let links = parse_links("See [[Other|alias]] and [x](sub/b.md) and [w](https://x.y).");
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].target, LinkTarget::Wiki("Other".into()));
        assert_eq!(links[0].range, Utf16Range::new(4, 19));
        assert_eq!(links[1].target, LinkTarget::Path("sub/b.md".into()));
    }

    #[test]
    fn wiki_heading_and_alias() {
        let l = parse_links("[[Note#Intro]] [[Note#Intro|see]] [[ Spaced ]] [[#only]] [[]]");
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].target, wiki("Note"));
        assert_eq!(l[0].heading.as_deref(), Some("Intro"));
        assert_eq!(l[1].heading.as_deref(), Some("Intro"));
        assert_eq!(l[2].target, wiki("Spaced"));
        assert_eq!(l[2].heading, None);
    }

    #[test]
    fn path_link_details() {
        let l = parse_links(
            "[a](my%20note.md#Top) [b](<with space.md>) [c](x.md \"title\") [d](#local) \
             [e](mailto:a@b.c) [f](//cdn/x.md) ![img](pic.md) [g](f(1).md)",
        );
        let t: Vec<_> = l.iter().map(|l| l.target.clone()).collect();
        assert_eq!(
            t,
            vec![
                LinkTarget::Path("my note.md".into()),
                LinkTarget::Path("with space.md".into()),
                LinkTarget::Path("x.md".into()),
                LinkTarget::Path("f(1).md".into()),
            ]
        );
        assert_eq!(l[0].heading.as_deref(), Some("Top"));
    }

    #[test]
    fn nested_brackets_in_text() {
        assert_eq!(
            targets("[a [b] c](n.md)"),
            vec![LinkTarget::Path("n.md".into())]
        );
        assert!(targets("[unclosed](n.md").is_empty());
        assert!(targets("[just text] (n.md)").is_empty());
    }

    #[test]
    fn ignores_code() {
        let text = "`[[a]]` and ``[[b]] ` [[c]]`` then [[d]]\n\
                    ```\n[[e]]\n```\n\
                    ~~~rust\n[[f]]\n~~~\n\
                    [[g]]\n\
                    ````\n```\n[[h]]\n````\n\
                    [[i]]";
        assert_eq!(targets(text), vec![wiki("d"), wiki("g"), wiki("i")]);
    }

    #[test]
    fn unclosed_fence_swallows_rest_and_backtick_unmatched_is_literal() {
        assert_eq!(targets("[[a]]\n```\n[[b]]"), vec![wiki("a")]);
        assert_eq!(targets("a ` [[b]]"), vec![wiki("b")]);
    }

    #[test]
    fn escaped_brackets_are_ignored() {
        assert_eq!(targets("\\[[a]] [[b]]"), vec![wiki("b")]);
    }

    #[test]
    fn ranges_are_utf16() {
        let l = parse_links("😀 é [[Ñ]]\n日本 [x](y.md)");
        assert_eq!(l[0].range, Utf16Range::new(5, 10));
        assert_eq!(l[1].range, Utf16Range::new(14, 23));
    }

    #[test]
    fn crlf_and_indented_fence() {
        assert_eq!(
            targets("[[a]]\r\n   ```\r\n[[b]]\r\n   ```\r\n[[c]]"),
            vec![wiki("a"), wiki("c")]
        );
        // 4 spaces of indent is not a fence.
        assert_eq!(targets("    ```\n[[b]]"), vec![wiki("b")]);
    }

    #[test]
    fn percent_decode_edge_cases() {
        assert_eq!(percent_decode("a%2"), "a%2");
        assert_eq!(percent_decode("a%"), "a%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%E6%97%A5"), "日");
        assert_eq!(percent_decode("%41"), "A");
    }

    fn graph() -> LinkGraph {
        let mut g = LinkGraph::new();
        g.update(
            Path::new("/v/a.md"),
            "[[Beta]] and [b](sub/beta.md) and [[nope]]",
        );
        g.update(
            Path::new("/v/sub/c.md"),
            "[up](../a.md) [[BETA|x]] [[beta]]",
        );
        g.update(Path::new("/v/beta.md"), "[[beta]] self [[a]]");
        g
    }

    #[test]
    fn backlinks_by_stem_case_insensitive() {
        let g = graph();
        let bl = g.backlinks(Path::new("/v/beta.md"));
        let from: Vec<_> = bl.iter().map(|b| b.from.to_str().unwrap()).collect();
        // a.md: [[Beta]]; sub/c.md: [[BETA|x]], [[beta]]; self excluded.
        assert_eq!(from, vec!["/v/a.md", "/v/sub/c.md", "/v/sub/c.md"]);
        assert!(bl[1].link.range.start < bl[2].link.range.start);
    }

    #[test]
    fn backlinks_by_relative_path() {
        let g = graph();
        let bl: Vec<_> = g
            .backlinks(Path::new("/v/sub/beta.md"))
            .into_iter()
            .filter(|b| matches!(b.link.target, LinkTarget::Path(_)))
            .collect();
        assert_eq!(bl.len(), 1);
        assert_eq!(bl[0].from, Path::new("/v/a.md"));
        // Wiki links match `a` by stem; `../a.md` resolves too.
        let bl = g.backlinks(Path::new("/v/a.md"));
        let from: Vec<_> = bl.iter().map(|b| b.from.to_str().unwrap()).collect();
        assert_eq!(from, vec!["/v/beta.md", "/v/sub/c.md"]);
    }

    #[test]
    fn extensionless_path_link_and_path_wiki() {
        let mut g = LinkGraph::new();
        g.update(Path::new("/v/x.md"), "[a](notes/n) [[notes/m]] [[M.md]]");
        assert_eq!(g.backlinks(Path::new("/v/notes/n.md")).len(), 1);
        assert_eq!(g.backlinks(Path::new("/v/notes/m.md")).len(), 2);
        assert!(g.backlinks(Path::new("/v/other/m.md")).len() == 1); // `[[M.md]]` by stem
        assert!(g.backlinks(Path::new("/v/mm.md")).is_empty());
    }

    #[test]
    fn remove_and_outgoing() {
        let mut g = graph();
        assert_eq!(g.outgoing(Path::new("/v/a.md")).len(), 3);
        assert!(g.outgoing(Path::new("/v/zzz.md")).is_empty());
        g.remove(Path::new("/v/sub/c.md"));
        assert_eq!(g.backlinks(Path::new("/v/beta.md")).len(), 1);
        g.update(Path::new("/v/a.md"), "nothing");
        assert!(g.backlinks(Path::new("/v/beta.md")).is_empty());
    }

    #[test]
    fn rename_keeps_outgoing_and_retargets_backlinks() {
        let mut g = graph();
        g.rename(Path::new("/v/a.md"), Path::new("/v/alpha.md"));
        assert!(g.outgoing(Path::new("/v/a.md")).is_empty());
        assert_eq!(g.outgoing(Path::new("/v/alpha.md")).len(), 3);
        let bl = g.backlinks(Path::new("/v/beta.md"));
        assert!(bl.iter().any(|b| b.from == Path::new("/v/alpha.md")));
        g.rename(Path::new("/v/ghost.md"), Path::new("/v/g2.md"));
        assert!(g.outgoing(Path::new("/v/g2.md")).is_empty());
    }
}
