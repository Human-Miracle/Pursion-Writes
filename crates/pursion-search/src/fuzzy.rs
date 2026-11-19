//! Fuzzy matching for the quick switcher, backed by `nucleo-matcher`.

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use pursion_core::text::Utf16Cursor;
use unicode_segmentation::UnicodeSegmentation;

/// One matching candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuzzyHit {
    /// Index into the candidate slice passed to [`FuzzyMatcher::match_list`].
    pub index: usize,
    /// Higher is better.
    pub score: u32,
    /// UTF-16 offsets (into the candidate string) of matched characters,
    /// ascending, for bolding in the switcher list.
    pub positions: Vec<usize>,
}

/// Reusable matcher (keeps scratch buffers; create one per switcher session).
pub struct FuzzyMatcher {
    matcher: Matcher,
}

impl std::fmt::Debug for FuzzyMatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FuzzyMatcher").finish_non_exhaustive()
    }
}

impl Default for FuzzyMatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl FuzzyMatcher {
    pub fn new() -> Self {
        Self {
            matcher: Matcher::new(Config::DEFAULT.match_paths()),
        }
    }

    /// Matches `query` against `candidates` (typically vault-relative paths)
    /// and returns hits sorted best-first (ties keep candidate order). Smart
    /// case: case-insensitive unless the query has an uppercase letter. An
    /// empty query matches everything with score 0 in original order.
    pub fn match_list<S: AsRef<str>>(&mut self, query: &str, candidates: &[S]) -> Vec<FuzzyHit> {
        if query.trim().is_empty() {
            return (0..candidates.len())
                .map(|index| FuzzyHit {
                    index,
                    score: 0,
                    positions: Vec::new(),
                })
                .collect();
        }
        let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
        let mut buf = Vec::new();
        let mut char_idx = Vec::new();
        let mut hits = Vec::new();
        for (index, cand) in candidates.iter().enumerate() {
            let cand = cand.as_ref();
            char_idx.clear();
            let haystack = Utf32Str::new(cand, &mut buf);
            if let Some(score) = pattern.indices(haystack, &mut self.matcher, &mut char_idx) {
                char_idx.sort_unstable();
                char_idx.dedup();
                hits.push(FuzzyHit {
                    index,
                    score,
                    positions: indices_to_utf16(cand, &char_idx),
                });
            }
        }
        hits.sort_by(|a, b| b.score.cmp(&a.score).then(a.index.cmp(&b.index)));
        hits
    }
}

/// Maps nucleo match indices back to UTF-16 offsets into `s`.
///
/// `Utf32Str::new` builds its haystack in one of three ways, and the indices
/// nucleo reports are relative to whichever it chose:
/// * pure ASCII string: indices are bytes (= chars);
/// * non-ASCII string whose graphemes all *start* with an ASCII char (e.g. NFD
///   "Cafe\u{301}"): it falls back to the raw bytes, so indices are **bytes**;
/// * otherwise: one entry per **grapheme** (its first char), so indices are
///   grapheme indices.
///
/// The result is ascending and deduplicated; indices that do not land on a
/// valid position are dropped rather than panicking.
fn indices_to_utf16(s: &str, idx: &[u32]) -> Vec<usize> {
    let byte_mode = s.is_ascii()
        || s.graphemes(true)
            .all(|g| g.chars().next().is_some_and(|c| c.is_ascii()));
    let starts: Vec<usize> = if byte_mode {
        Vec::new()
    } else {
        s.grapheme_indices(true).map(|(b, _)| b).collect()
    };
    let mut cursor = Utf16Cursor::new(s);
    let mut out = Vec::with_capacity(idx.len());
    let mut next_min = 0usize;
    for &i in idx {
        let byte = if byte_mode {
            i as usize
        } else {
            match starts.get(i as usize) {
                Some(&b) => b,
                None => continue,
            }
        };
        if byte < next_min || byte >= s.len() || !s.is_char_boundary(byte) {
            continue;
        }
        if let Ok(u) = cursor.to_utf16(byte) {
            out.push(u);
            next_min = byte + 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_and_reports_positions() {
        let mut m = FuzzyMatcher::new();
        let cands = ["journal/2026-11-19.md", "ideas/pursion.md", "readme.md"];
        let hits = m.match_list("purs", &cands);
        assert_eq!(hits[0].index, 1);
        assert_eq!(hits[0].positions, vec![6, 7, 8, 9]);
        assert!(m.match_list("zzz", &cands).is_empty());
        assert_eq!(m.match_list("", &cands).len(), 3);
    }

    fn pos(query: &str, cand: &str) -> Vec<usize> {
        let mut m = FuzzyMatcher::new();
        let hits = m.match_list(query, &[cand]);
        assert_eq!(hits.len(), 1, "{query:?} should match {cand:?}");
        hits[0].positions.clone()
    }

    #[test]
    fn positions_are_utf16() {
        assert_eq!(indices_to_utf16("😀ab", &[1, 2]), vec![2, 3]);
    }

    #[test]
    fn ascii_positions() {
        assert_eq!(pos("abc", "xaxbxc"), vec![1, 3, 5]);
    }

    #[test]
    fn nfc_cafe() {
        assert_eq!(pos("fe", "caf\u{e9}"), vec![2, 3]);
        assert_eq!(pos("c", "notes/caf\u{e9}.md"), vec![6]);
    }

    #[test]
    fn nfd_cafe_falls_back_to_bytes() {
        let s = "Cafe\u{301}-notes";
        assert_eq!(pos("notes", s), vec![6, 7, 8, 9, 10]);
        assert_eq!(pos("cafe", s), vec![0, 1, 2, 3]);
    }

    #[test]
    fn nfd_mixed_with_non_ascii_grapheme() {
        let s = "e\u{301}x caf\u{e9}";
        assert_eq!(pos("x", s), vec![2]);
    }

    #[test]
    fn emoji_before_match() {
        assert_eq!(pos("plan", "😀 plan.md"), vec![3, 4, 5, 6]);
        let fam = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} kid";
        assert_eq!(pos("kid", fam), vec![9, 10, 11]);
    }

    #[test]
    fn cjk() {
        assert_eq!(pos("笔记", "我的笔记.md"), vec![2, 3]);
        assert_eq!(pos("md", "我的笔记.md"), vec![5, 6]);
    }

    #[test]
    fn positions_always_within_bounds_and_ascending() {
        let cands = ["日本語/ノート.md", "Cafe\u{301}/menu.md", "😀😀/a😀b.md"];
        let mut m = FuzzyMatcher::new();
        for q in ["md", "a", "n", "m"] {
            for h in m.match_list(q, &cands) {
                let len = pursion_core::text::utf16_len(cands[h.index]);
                assert!(h.positions.windows(2).all(|w| w[0] < w[1]));
                assert!(h.positions.iter().all(|&p| p < len));
            }
        }
    }
}
