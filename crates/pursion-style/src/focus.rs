//! Focus mode: which range stays at full contrast while the rest is dimmed.

use pursion_core::text::{self, Utf16Range};
use pursion_core::Result;
use unicode_segmentation::UnicodeSegmentation;

/// Granularity of focus mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusUnit {
    /// The Unicode (UAX #29) sentence containing the caret, clipped to its paragraph.
    #[default]
    Sentence,
    /// The paragraph containing the caret. A paragraph is the text between
    /// `\n` characters (same as NSString paragraph ranges), excluding the `\n`.
    Paragraph,
}

/// Returns the range to keep undimmed for a caret at UTF-16 offset `caret`.
///
/// A caret exactly at the end of a sentence (e.g. after typing its final
/// period) belongs to that sentence. Errors if `caret` is not a valid UTF-16
/// boundary of `text`.
pub fn focus_range(text: &str, caret: usize, unit: FocusUnit) -> Result<Utf16Range> {
    let caret_b = text::utf16_to_byte(text, caret)?;
    let para_start = text[..caret_b].rfind('\n').map_or(0, |i| i + 1);
    let para_end = text[caret_b..]
        .find('\n')
        .map_or(text.len(), |i| caret_b + i);
    let (start, end) = match unit {
        FocusUnit::Paragraph => (para_start, para_end),
        FocusUnit::Sentence => {
            let para = &text[para_start..para_end];
            let rel = caret_b - para_start;
            let mut found = (para_start, para_end);
            for (i, s) in para.split_sentence_bound_indices() {
                let (s_start, s_end) = (i, i + s.len());
                if rel >= s_start && (rel < s_end || s_end == para.len()) {
                    found = (para_start + s_start, para_start + s_end);
                    break;
                }
                // Caret right after a sentence's trailing whitespace belongs
                // to the next sentence, handled by the next iteration.
            }
            found
        }
    };
    text::byte_range_to_utf16(text, start..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "First one. Second one!\nNext para.";

    #[test]
    fn paragraph() {
        let r = focus_range(T, 3, FocusUnit::Paragraph).unwrap();
        assert_eq!(r, Utf16Range::new(0, 22));
        let r = focus_range(T, 25, FocusUnit::Paragraph).unwrap();
        assert_eq!(r, Utf16Range::new(23, 33));
    }

    #[test]
    fn sentence() {
        // caret inside "Second"
        let r = focus_range(T, 13, FocusUnit::Sentence).unwrap();
        assert_eq!(r, Utf16Range::new(11, 22));
        // caret inside "First"
        let r = focus_range(T, 2, FocusUnit::Sentence).unwrap();
        assert_eq!(r, Utf16Range::new(0, 11));
        // caret at the very end of the paragraph
        let r = focus_range(T, 22, FocusUnit::Sentence).unwrap();
        assert_eq!(r, Utf16Range::new(11, 22));
    }

    #[test]
    fn empty_text() {
        assert_eq!(
            focus_range("", 0, FocusUnit::Sentence).unwrap(),
            Utf16Range::new(0, 0)
        );
    }
}
