//! Focus mode: which part of the text stays at full contrast.
//!
//! The rule itself is `pursion_style::focus_range`. This module feeds it
//! only the caret's paragraph (found by `NSString`, natively), so a
//! keystroke in a 1 MB document never converts or copies the whole text.
//! Very long paragraphs are windowed around the caret for the sentence
//! search; the result is the same unless a single sentence is longer than
//! the window.

use objc2_foundation::{NSRange, NSString};
use pursion_style::{focus_range, FocusUnit};

/// Longest stretch (UTF-16 units) of one paragraph handed to the sentence
/// segmenter; half of it on each side of the caret.
const SENTENCE_WINDOW: usize = 8192;

/// The undimmed range for the selection `selection` in `string`. A caret
/// gets its sentence / paragraph; a selection gets the union of the units
/// at its two ends, so selected text is never dimmed.
pub fn focus_for_selection(string: &NSString, selection: NSRange, unit: FocusUnit) -> NSRange {
    let start = focus_at(string, selection.location, unit);
    if selection.length == 0 {
        return start;
    }
    let end = focus_at(string, selection.location + selection.length, unit);
    let lo = start.location.min(end.location);
    let hi = (start.location + start.length).max(end.location + end.length);
    NSRange::new(lo, hi - lo)
}

/// The undimmed range for a caret at `caret` (UTF-16) in `string`.
pub fn focus_at(string: &NSString, caret: usize, unit: FocusUnit) -> NSRange {
    let len = string.length();
    let caret = caret.min(len);
    let (start, contents_end) = paragraph_at(string, caret);
    match unit {
        FocusUnit::Paragraph => NSRange::new(start, contents_end - start),
        FocusUnit::Sentence => sentence_at(string, caret, start, contents_end),
    }
}

/// `(start, contents end)` of the paragraph holding `caret`; the contents
/// end excludes the line terminator. A caret right after a final newline
/// is in the empty last paragraph.
fn paragraph_at(string: &NSString, caret: usize) -> (usize, usize) {
    let (mut start, mut end, mut contents_end) = (0usize, 0usize, 0usize);
    // SAFETY: the three out-pointers are valid for writes; `caret` is
    // clamped to the string length, so the empty range is in bounds.
    unsafe {
        string.getParagraphStart_end_contentsEnd_forRange(
            &mut start,
            &mut end,
            &mut contents_end,
            NSRange::new(caret, 0),
        );
    }
    let _ = end;
    (start, contents_end.max(start))
}

fn sentence_at(string: &NSString, caret: usize, start: usize, contents_end: usize) -> NSRange {
    let paragraph = NSRange::new(start, contents_end - start);
    let (lo, hi) = window(caret, start, contents_end, SENTENCE_WINDOW);
    // Never cut a surrogate pair or a composed character in two.
    let snapped = if (lo, hi) == (start, contents_end) {
        paragraph
    } else {
        string.rangeOfComposedCharacterSequencesForRange(NSRange::new(lo, hi - lo))
    };
    let text = string.substringWithRange(snapped).to_string();
    match focus_range(
        &text,
        caret.saturating_sub(snapped.location),
        FocusUnit::Sentence,
    ) {
        Ok(r) => NSRange::new(snapped.location + r.start, r.len()),
        // Only if the text and the caret disagree (it never should).
        Err(_) => paragraph,
    }
}

/// `[lo, hi)` of at most `size` units around `caret`, inside `[start, end)`.
fn window(caret: usize, start: usize, end: usize, size: usize) -> (usize, usize) {
    if end - start <= size {
        return (start, end);
    }
    let half = size / 2;
    let lo = caret.saturating_sub(half).max(start);
    let hi = (lo + size).min(end);
    (hi.saturating_sub(size).max(start), hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "First one. Second one!\nNext para.\n";

    #[test]
    fn sentence_and_paragraph() {
        let s = NSString::from_str(T);
        let r = focus_at(&s, 13, FocusUnit::Sentence);
        assert_eq!((r.location, r.length), (11, 11));
        let r = focus_at(&s, 2, FocusUnit::Paragraph);
        assert_eq!((r.location, r.length), (0, 22));
        let r = focus_at(&s, 25, FocusUnit::Paragraph);
        assert_eq!((r.location, r.length), (23, 10));
        // After the final newline: the empty last paragraph.
        let r = focus_at(&s, T.len(), FocusUnit::Sentence);
        assert_eq!((r.location, r.length), (T.len(), 0));
    }

    #[test]
    fn selection_unions_both_ends() {
        let s = NSString::from_str(T);
        let r = focus_for_selection(&s, NSRange::new(2, 23), FocusUnit::Sentence);
        assert_eq!((r.location, r.length), (0, 33));
    }

    #[test]
    fn long_paragraph_is_windowed() {
        let text = "Word word word. ".repeat(4000) + "Last é😀 one.";
        let s = NSString::from_str(&text);
        let caret = s.length() - 3;
        let r = focus_at(&s, caret, FocusUnit::Sentence);
        assert_eq!(r.location + r.length, s.length());
        assert_eq!(r.length, "Last é😀 one.".encode_utf16().count());
        let r = focus_at(&s, 17, FocusUnit::Sentence);
        assert_eq!((r.location, r.length), (16, 16));
    }

    #[test]
    fn window_stays_inside_paragraph() {
        assert_eq!(window(5, 0, 10, 100), (0, 10));
        assert_eq!(window(50, 0, 1000, 100), (0, 100));
        assert_eq!(window(500, 0, 1000, 100), (450, 550));
        assert_eq!(window(990, 0, 1000, 100), (900, 1000));
    }
}
