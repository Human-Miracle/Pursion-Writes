//! Fuzzy matching for the quick switcher, backed by `nucleo-matcher`.

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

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
                    positions: char_indices_to_utf16(cand, &char_idx),
                });
            }
        }
        hits.sort_by(|a, b| b.score.cmp(&a.score).then(a.index.cmp(&b.index)));
        hits
    }
}

/// Converts ascending char indices to UTF-16 offsets.
fn char_indices_to_utf16(s: &str, char_idx: &[u32]) -> Vec<usize> {
    let mut out = Vec::with_capacity(char_idx.len());
    let mut wanted = char_idx.iter().peekable();
    let mut u16_pos = 0usize;
    for (ci, ch) in s.chars().enumerate() {
        if wanted.peek().is_some_and(|&&w| w as usize == ci) {
            out.push(u16_pos);
            wanted.next();
        }
        u16_pos += ch.len_utf16();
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

    #[test]
    fn positions_are_utf16() {
        assert_eq!(char_indices_to_utf16("😀ab", &[1, 2]), vec![2, 3]);
    }
}
