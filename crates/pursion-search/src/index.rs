//! In-memory full-text index for ⌘⇧F.
//!
//! The index lives on the background [`crate::IndexWorker`] thread. For a
//! personal notes folder (thousands of files, a few MB) a lowered-text linear
//! scan is fast enough; swap the internals for an inverted index only if
//! profiling demands it — the public API must not change.
//!
//! Case- and normalization-insensitivity: every note is stored together with
//! a folded copy: lowercased (per-char `to_lowercase`, which can expand a
//! char, e.g. `İ` -> `i̇`) and NFC-normalized, so NFD text (macOS file names,
//! some pasted text) matches an NFC query and vice versa. Folding works per
//! segment (a starter plus its combining marks); for non-ASCII notes a
//! per-segment map from folded byte offsets back to original byte offsets
//! keeps reported ranges exact. ASCII notes need no map.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use pursion_core::text::{utf16_len, Utf16Cursor, Utf16Range};
use unicode_normalization::char::canonical_combining_class;
use unicode_normalization::{is_nfc_quick, IsNormalized, UnicodeNormalization};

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

/// One indexed note.
#[derive(Debug)]
struct Doc {
    text: String,
    /// Lowercased copy of `text` used for matching.
    folded: String,
    /// For non-ASCII docs only: one `(folded_byte_start, orig_byte_start)` per
    /// original char, ascending, so folded match offsets map back to `text`.
    /// `None` when `text` is ASCII (folding preserves byte offsets).
    map: Option<Vec<(u32, u32)>>,
}

impl Doc {
    fn new(text: &str) -> Self {
        let (folded, map) = fold_with_map(text);
        Self {
            text: text.to_owned(),
            folded,
            map,
        }
    }

    /// Maps a folded byte range to the original byte range it came from.
    fn to_orig(&self, fs: usize, fe: usize) -> (usize, usize) {
        let Some(map) = &self.map else {
            return (fs, fe);
        };
        // Entry containing folded byte `b`: last with folded_start <= b.
        let entry = |b: usize| {
            map.partition_point(|&(f, _)| (f as usize) <= b)
                .saturating_sub(1)
        };
        let si = entry(fs);
        let ei = entry(fe.saturating_sub(1).max(fs));
        let start = map.get(si).map_or(0, |&(_, o)| o as usize);
        let end = map
            .get(ei + 1)
            .map_or(self.text.len(), |&(_, o)| o as usize);
        (start, end.max(start))
    }
}

/// Folds `s` (lowercase + NFC, per segment = starter plus following
/// combining marks) and records how to map folded byte offsets back to
/// original ones (`None` for ASCII input, where offsets are identical).
fn fold_with_map(s: &str) -> (String, Option<Vec<(u32, u32)>>) {
    if s.is_ascii() {
        return (s.to_ascii_lowercase(), None);
    }
    let mut folded = String::with_capacity(s.len());
    let mut map = Vec::with_capacity(s.len());
    let mut seg_start = 0usize;
    for (ob, ch) in s.char_indices() {
        if ob > seg_start && canonical_combining_class(ch) == 0 {
            push_segment(&s[seg_start..ob], seg_start, &mut folded, &mut map);
            seg_start = ob;
        }
    }
    if seg_start < s.len() {
        push_segment(&s[seg_start..], seg_start, &mut folded, &mut map);
    }
    (folded, Some(map))
}

fn push_segment(seg: &str, orig_start: usize, folded: &mut String, map: &mut Vec<(u32, u32)>) {
    map.push((folded.len() as u32, orig_start as u32));
    let lower = seg.chars().flat_map(char::to_lowercase);
    if is_nfc_quick(lower.clone()) == IsNormalized::Yes {
        folded.extend(lower);
    } else {
        folded.extend(lower.nfc());
    }
}

fn fold(s: &str) -> String {
    fold_with_map(s).0
}

/// Max chars of context in a snippet.
const SNIPPET_CHARS: usize = 120;

/// Full-text index over note contents.
#[derive(Debug, Default)]
pub struct SearchIndex {
    docs: BTreeMap<PathBuf, Doc>,
}

impl SearchIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds or replaces the contents of `path`.
    pub fn upsert(&mut self, path: &Path, text: &str) {
        self.docs.insert(path.to_path_buf(), Doc::new(text));
    }

    /// Removes `path`; no-op if absent.
    pub fn remove(&mut self, path: &Path) {
        self.docs.remove(path);
    }

    /// Moves an entry to a new path without re-reading it; no-op if absent.
    /// An existing entry at `to` is replaced.
    pub fn rename(&mut self, from: &Path, to: &Path) {
        if from == to {
            return;
        }
        if let Some(doc) = self.docs.remove(from) {
            self.docs.insert(to.to_path_buf(), doc);
        }
    }

    /// Number of indexed documents.
    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    /// Case-insensitive (per-char Unicode lowercase) and normalization-
    /// insensitive (NFC) substring search. Returns
    /// at most `limit` hits ordered by path, then position. Matches are
    /// non-overlapping and never span lines (a query containing a line break
    /// matches nothing). Whitespace-only queries return no hits.
    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        let mut hits = Vec::new();
        if limit == 0 || query.trim().is_empty() || query.contains(['\n', '\r']) {
            return hits;
        }
        let q = fold(query);
        for (path, doc) in &self.docs {
            if hits.len() >= limit {
                break;
            }
            search_doc(path, doc, &q, limit, &mut hits);
        }
        hits
    }
}

fn search_doc(path: &Path, doc: &Doc, q: &str, limit: usize, hits: &mut Vec<SearchHit>) {
    let text = doc.text.as_str();
    let ascii = doc.map.is_none();
    let mut cursor = Utf16Cursor::new(text);
    let mut from = 0usize; // folded byte offset to resume at
    let mut line = 0usize;
    let mut counted_to = 0usize; // orig byte offset up to which '\n' were counted
    while hits.len() < limit {
        let Some(rel) = doc.folded[from..].find(q) else {
            break;
        };
        let fs = from + rel;
        let fe = fs + q.len();
        from = fe;
        let (os, oe) = doc.to_orig(fs, fe);
        if os < counted_to
            || oe > text.len()
            || !text.is_char_boundary(os)
            || !text.is_char_boundary(oe)
        {
            continue;
        }
        // A match crossing a line break (only possible via odd folding) is skipped.
        if text[os..oe].contains('\n') {
            continue;
        }
        line += text.as_bytes()[counted_to..os]
            .iter()
            .filter(|&&b| b == b'\n')
            .count();
        counted_to = os;

        let u_start = if ascii {
            os
        } else {
            match cursor.to_utf16(os) {
                Ok(u) => u,
                Err(_) => continue,
            }
        };
        let u_len = if ascii {
            oe - os
        } else {
            utf16_len(&text[os..oe])
        };

        let ls = text[..os].rfind('\n').map_or(0, |i| i + 1);
        let le = text[oe..].find('\n').map_or(text.len(), |i| oe + i);
        let line_text = text[ls..le].trim_end_matches('\r');
        let le = ls + line_text.len();
        let (snippet, snippet_range) = make_snippet(&text[ls..le], os - ls, (oe - ls).min(le - ls));

        hits.push(SearchHit {
            path: path.to_path_buf(),
            line,
            range: Utf16Range::new(u_start, u_start + u_len),
            snippet,
            snippet_range,
        });
    }
}

/// Trims `line` to about [`SNIPPET_CHARS`] chars around the match
/// (`ms..me` are byte offsets within `line`).
fn make_snippet(line: &str, ms: usize, me: usize) -> (String, Utf16Range) {
    let total_chars = line.chars().count();
    let (a, b) = if total_chars <= SNIPPET_CHARS {
        (0, line.len())
    } else {
        let match_chars = line[ms..me].chars().count();
        let before_chars = line[..ms].chars().count();
        let ctx = SNIPPET_CHARS.saturating_sub(match_chars) / 2;
        let first = before_chars.saturating_sub(ctx);
        let last = (first + SNIPPET_CHARS).min(total_chars);
        let first = last.saturating_sub(SNIPPET_CHARS).min(before_chars);
        let mut bounds = line.char_indices().map(|(i, _)| i).chain([line.len()]);
        let a = bounds.clone().nth(first).unwrap_or(0);
        let b = bounds.nth(last).unwrap_or(line.len());
        (a, b)
    };
    let snippet = &line[a..b];
    let rs = ms.max(a) - a;
    let re = me.min(b).max(ms.max(a)) - a;
    let start = utf16_len(&snippet[..rs]);
    let end = start + utf16_len(&snippet[rs..re]);
    (snippet.to_owned(), Utf16Range::new(start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idx(docs: &[(&str, &str)]) -> SearchIndex {
        let mut i = SearchIndex::new();
        for (p, t) in docs {
            i.upsert(Path::new(p), t);
        }
        i
    }

    fn slice16(s: &str, r: Utf16Range) -> String {
        let u: Vec<u16> = s.encode_utf16().collect();
        String::from_utf16_lossy(&u[r.start..r.end])
    }

    #[test]
    fn nfc_and_nfd_match_each_other_with_exact_ranges() {
        let nfd = "x Cafe\u{301} menu";
        let nfc = "x Caf\u{e9} menu";
        let i = idx(&[("/a", nfd), ("/b", nfc)]);
        for q in ["caf\u{e9}", "CAFE\u{301}"] {
            let h = i.search(q, 10);
            assert_eq!(h.len(), 2, "{q:?}");
            assert_eq!(slice16(nfd, h[0].range), "Cafe\u{301}");
            assert_eq!(slice16(nfc, h[1].range), "Caf\u{e9}");
        }
        // A bare base letter does not match its accented form.
        assert!(i.search("cafe ", 10).is_empty());
    }

    #[test]
    fn finds_case_insensitive_with_utf16_ranges() {
        let mut idx = SearchIndex::new();
        idx.upsert(Path::new("/v/a.md"), "😀 Hello\nworld HELLO");
        let hits = idx.search("hello", 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].range, Utf16Range::new(3, 8));
        assert_eq!(hits[1].line, 1);
        assert_eq!(hits[1].range, Utf16Range::new(15, 20));
        assert_eq!(hits[0].snippet, "😀 Hello");
        assert_eq!(hits[0].snippet_range, Utf16Range::new(3, 8));
        assert_eq!(hits[1].snippet, "world HELLO");
        assert_eq!(hits[1].snippet_range, Utf16Range::new(6, 11));
    }

    #[test]
    fn dotted_capital_i_does_not_shift_offsets() {
        // 'İ' lowercases to two chars; later offsets must not drift.
        let i = idx(&[("/v/a.md", "İİ target")]);
        let h = i.search("target", 10);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].range, Utf16Range::new(3, 9));
        assert_eq!(h[0].snippet_range, Utf16Range::new(3, 9));
        // Matching the expanded char itself maps to the whole original char.
        let h = i.search("i", 10);
        assert_eq!(h[0].range, Utf16Range::new(0, 1));
        assert_eq!(h[1].range, Utf16Range::new(1, 2));
    }

    #[test]
    fn dotted_i_whole_expansion_matches() {
        let i = idx(&[("/v/a.md", "xİy")]);
        let h = i.search("i\u{307}", 10);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].range, Utf16Range::new(1, 2));
    }

    #[test]
    fn capital_sharp_s() {
        let i = idx(&[("/v/a.md", "STRAẞE end")]);
        let h = i.search("straße", 10);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].range, Utf16Range::new(0, 6));
        let h = i.search("end", 10);
        assert_eq!(h[0].range, Utf16Range::new(7, 10));
    }

    #[test]
    fn cjk_and_astral() {
        let i = idx(&[("/v/a.md", "日本語 😀😀 ノート\n次の日本語")]);
        let h = i.search("日本語", 10);
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].range, Utf16Range::new(0, 3));
        assert_eq!(h[1].line, 1);
        assert_eq!(h[1].range, Utf16Range::new(15, 18));
    }

    #[test]
    fn ordering_limit_and_empty_queries() {
        let i = idx(&[("/v/b.md", "x"), ("/v/a.md", "x x x")]);
        let h = i.search("x", 10);
        assert_eq!(h.len(), 4);
        assert_eq!(h[0].path, Path::new("/v/a.md"));
        assert_eq!(h[3].path, Path::new("/v/b.md"));
        assert_eq!(i.search("x", 2).len(), 2);
        assert!(i.search("x", 0).is_empty());
        assert!(i.search("   ", 10).is_empty());
        assert!(i.search("", 10).is_empty());
        assert!(i.search("x\nx", 10).is_empty());
    }

    #[test]
    fn matches_do_not_overlap() {
        let i = idx(&[("/v/a.md", "aaaa")]);
        assert_eq!(i.search("aa", 10).len(), 2);
    }

    #[test]
    fn upsert_replaces_remove_and_rename() {
        let mut i = idx(&[("/v/a.md", "one"), ("/v/b.md", "two")]);
        assert_eq!(i.len(), 2);
        i.upsert(Path::new("/v/a.md"), "three");
        assert_eq!(i.len(), 2);
        assert!(i.search("one", 5).is_empty());
        assert_eq!(i.search("three", 5).len(), 1);
        i.rename(Path::new("/v/a.md"), Path::new("/v/c.md"));
        assert_eq!(i.search("three", 5)[0].path, Path::new("/v/c.md"));
        i.rename(Path::new("/v/zzz.md"), Path::new("/v/y.md"));
        assert_eq!(i.len(), 2);
        i.remove(Path::new("/v/c.md"));
        i.remove(Path::new("/v/c.md"));
        assert_eq!(i.len(), 1);
        assert!(!i.is_empty());
    }

    #[test]
    fn crlf_lines_are_trimmed() {
        let i = idx(&[("/v/a.md", "a\r\nfoo bar\r\n")]);
        let h = i.search("bar", 5);
        assert_eq!(h[0].line, 1);
        assert_eq!(h[0].snippet, "foo bar");
        assert_eq!(h[0].range, Utf16Range::new(7, 10));
    }

    #[test]
    fn long_lines_are_windowed() {
        let line = format!("{}needle{}", "a".repeat(300), "b".repeat(300));
        let i = idx(&[("/v/a.md", &line)]);
        let h = i.search("needle", 5);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].range, Utf16Range::new(300, 306));
        assert_eq!(h[0].snippet.chars().count(), SNIPPET_CHARS);
        assert_eq!(slice16(&h[0].snippet, h[0].snippet_range), "needle");
    }

    #[test]
    fn long_non_ascii_lines_are_windowed() {
        let line = format!("{}😀Needle{}", "日".repeat(200), "語".repeat(200));
        let i = idx(&[("/v/a.md", &line)]);
        let h = i.search("needle", 5);
        assert_eq!(slice16(&h[0].snippet, h[0].snippet_range), "Needle");
        assert_eq!(h[0].range, Utf16Range::new(202, 208));
    }

    #[test]
    fn match_at_start_and_end_of_text() {
        let i = idx(&[("/v/a.md", "foo\nbar")]);
        assert_eq!(i.search("foo", 5)[0].range, Utf16Range::new(0, 3));
        assert_eq!(i.search("bar", 5)[0].range, Utf16Range::new(4, 7));
    }

    #[test]
    #[ignore = "timing bench; run with --ignored --release"]
    fn bench_2k_notes_under_20ms() {
        let mut i = SearchIndex::new();
        let para = "The quick brown fox jumps over the lazy dog while writing notes. ";
        for n in 0..2000 {
            let mut t = String::new();
            while t.len() < 2048 {
                t.push_str(para);
                if n % 7 == 0 {
                    t.push('é');
                }
            }
            t.push_str(" zebra-marker");
            i.upsert(Path::new(&format!("/v/{n:05}.md")), &t);
        }
        let start = std::time::Instant::now();
        let h = i.search("zebra-marker", 200);
        let el = start.elapsed();
        assert_eq!(h.len(), 200);
        let start2 = std::time::Instant::now();
        let h2 = i.search("nomatchanywhere", 200);
        let el2 = start2.elapsed();
        assert!(h2.is_empty());
        eprintln!("hit search {el:?}, miss search {el2:?}");
        assert!(el2.as_millis() < 20, "miss search took {el2:?}");
    }
}
