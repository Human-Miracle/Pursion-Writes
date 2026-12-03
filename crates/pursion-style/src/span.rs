//! Style span types: the contract between the highlighter and the app.
//!
//! The highlighter says *what* a range is; the app decides *how it looks*
//! (font weight, grey syntax colour, hanging indent) using the design tokens
//! in `docs/ARCHITECTURE.md`. Every kind is rendered at the same font size —
//! typography is the UI, so headings are distinguished by weight only.

use pursion_core::text::Utf16Range;

/// Semantic kind of a highlighted range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpanKind {
    /// Markdown punctuation that stays visible but greyed: `*`, `_`, `~~`,
    /// backticks, `>`, `[`, `]`, `(`, `)`, code fences, `---`, table pipes.
    Syntax,
    /// The leading `#`s *and the following space* of an ATX heading. Greyed;
    /// the app hangs it in the left margin (negative first-line indent equal
    /// to the rendered width of this range) so heading text aligns with body text.
    HeadingMarker { level: u8 },
    /// Heading text after the marker (bold, same size). `level` is 1..=6.
    Heading { level: u8 },
    /// A list bullet / number plus its trailing space (`- `, `* `, `1. `,
    /// `- [ ] `). Greyed; the app may hang it like a heading marker.
    ListMarker,
    /// Text inside `**…**` / `__…__` (markers themselves are `Syntax`).
    Strong,
    /// Text inside `*…*` / `_…_`.
    Emphasis,
    /// Text inside `~~…~~`.
    Strikethrough,
    /// Text inside inline code backticks.
    InlineCode,
    /// Body lines of a fenced or indented code block (fences are `Syntax`).
    CodeBlock,
    /// Content of a block quote line (the `>` marker is `Syntax`).
    BlockQuote,
    /// The visible text of a link or a `[[wiki link]]`.
    LinkText,
    /// A link destination / autolink URL. Greyed like syntax.
    LinkUrl,
    /// A thematic break line (`---`, `***`).
    HorizontalRule,
    /// Text inside `<span style="color:#RRGGBB">…</span>` (the tags are
    /// `Syntax`). `rgb` is `0xRRGGBB`.
    Colored { rgb: u32 },
}

/// A highlighted range.
///
/// Ordering contract: a list of spans is sorted by `range.start`; when spans
/// nest (e.g. `Syntax` for `**` inside a `Strong` span) the outer span comes
/// first, so applying attributes in list order lets inner spans win.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StyleSpan {
    pub range: Utf16Range,
    pub kind: SpanKind,
}

impl StyleSpan {
    pub fn new(range: Utf16Range, kind: SpanKind) -> Self {
        Self { range, kind }
    }

    /// True for kinds the app draws in the greyed syntax colour.
    pub fn is_greyed(&self) -> bool {
        matches!(
            self.kind,
            SpanKind::Syntax
                | SpanKind::HeadingMarker { .. }
                | SpanKind::ListMarker
                | SpanKind::LinkUrl
        )
    }
}
