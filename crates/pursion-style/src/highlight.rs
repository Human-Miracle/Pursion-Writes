//! Incremental, line-based Markdown highlighter.
//!
//! Design: Markdown is block structured, so the highlighter keeps per-line
//! state (e.g. "inside fenced code block") from the previous full pass. After
//! an edit it re-highlights from the first touched line and continues until a
//! line's end state matches the stored state again, then stops. The result is
//! a [`Restyle`]: a region of the *new* text to reset to the base style, plus
//! the spans to apply inside it.
//!
//! Scope: block-level constructs (ATX headings, lists, quotes, fences, rules)
//! plus inline emphasis/strong/strike/code/links/wiki links. Setext headings,
//! HTML blocks and reference definitions are styled as plain text.

use pursion_core::text::{TextEdit, Utf16Range};

use crate::span::StyleSpan;

/// What to restyle after an edit.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Restyle {
    /// Region of the new text (UTF-16) whose attributes the app resets to the
    /// base body style before applying `spans`. Always covers whole lines.
    pub range: Utf16Range,
    /// Spans inside `range`, sorted per the [`StyleSpan`] ordering contract.
    pub spans: Vec<StyleSpan>,
}

/// Holds per-line block state for one document. One instance per open document,
/// owned by the main thread alongside the `Document`.
#[derive(Debug, Clone, Default)]
pub struct Highlighter {
    // Implementation detail; the feature agent owns the layout.
    _lines: Vec<()>,
}

impl Highlighter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Highlights the whole `text`, resetting internal state. Use on open and
    /// after a reload. The returned `Restyle.range` spans the full text.
    pub fn highlight_all(&mut self, text: &str) -> Restyle {
        let _ = text;
        todo!("pursion-style: full highlight pass")
    }

    /// Updates state after `edit` was applied, where `text` is the text
    /// *after* the edit (exactly what `Document::text()` returns after
    /// `Document::replace_range`). Must be called for every edit, in order.
    pub fn apply_edit(&mut self, text: &str, edit: TextEdit) -> Restyle {
        let _ = (text, edit);
        todo!("pursion-style: incremental highlight")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::span::SpanKind;

    #[test]
    #[ignore = "highlighter not implemented yet"]
    fn heading_marker_hangs() {
        let mut h = Highlighter::new();
        let r = h.highlight_all("## Title\n");
        assert_eq!(r.range, Utf16Range::new(0, 9));
        assert_eq!(
            r.spans[..2],
            [
                StyleSpan::new(Utf16Range::new(0, 3), SpanKind::HeadingMarker { level: 2 }),
                StyleSpan::new(Utf16Range::new(3, 8), SpanKind::Heading { level: 2 }),
            ]
        );
    }
}
