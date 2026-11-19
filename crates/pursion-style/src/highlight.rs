//! Incremental, line-based Markdown highlighter (iA Writer style: syntax stays
//! visible and is reported as greyed spans; nothing is hidden).
//!
//! # Model
//!
//! The text is a sequence of lines split on `\n` (a `\r` before the `\n` is
//! ignored for styling). A document with `k` newlines has `k + 1` lines; the
//! last one has no terminator and may be empty. For every line the
//! highlighter stores its byte length, its UTF-16 length and its **incoming
//! block state** ([`block::BlockState`]: fenced code / front matter / normal,
//! what the previous line was, whether we are inside a list).
//!
//! Styling a line is a pure function `(line text, incoming state) ->
//! (spans, outgoing state)`. Nothing else feeds into it.
//!
//! # The incremental rule
//!
//! * **Inline constructs are line-local.** Emphasis, strong, strikethrough,
//!   code spans, links, wiki links and autolinks are matched only within a
//!   single line: an unclosed `*` or `` ` `` never reaches into the next line.
//!   This deliberately differs from CommonMark (which lets inline constructs
//!   span the soft line breaks of a paragraph). It suits a writing app where
//!   paragraphs are single soft-wrapped lines, keeps a half-typed `**` from
//!   restyling the rest of a paragraph, and makes restyling a line-range
//!   operation.
//! * **Block state carries across lines.** Fenced code blocks, YAML front
//!   matter (only if the first line is exactly `---` and a `---` or `...`
//!   line closes it within the first 200 lines; an unclosed `---` is a
//!   plain rule, so it never greys the rest of the document), indented code (needs a preceding non-paragraph line) and list
//!   context are tracked in the state passed from line to line.
//! * **Convergence.** After an edit, every line the edit touched is
//!   re-split and re-styled starting from the stored incoming state of the
//!   first touched line. Styling then continues into the following,
//!   untouched lines only while the freshly computed incoming state differs
//!   from the stored one. As soon as they match, the remaining lines are
//!   provably unchanged (same text, same incoming state => same spans) and
//!   the pass stops. Typing in prose therefore restyles one line; opening a
//!   code fence restyles until the fence closes (or the document ends).
//! * [`Restyle::range`] always covers whole lines, including their
//!   terminators, so the app can reset that range to the body style and
//!   apply the spans. Spans never cross a line boundary and never include
//!   the `\n`.
//!
//! # Why a hand-written scanner and not pulldown-cmark
//!
//! pulldown-cmark is a whole-document parser: it cannot resume from a stored
//! line state, its source ranges do not separate delimiters from content for
//! every construct, and its paragraph-wide inline parsing contradicts the
//! line-local rule above. A purpose-built line scanner is a few hundred
//! lines, needs no allocation per line in the common (ASCII) case, styles a
//! 1 MB document in a few milliseconds and gives exact control over which
//! bytes are `Syntax`. pulldown-cmark stays in use for the HTML preview.
//!
//! # Scope
//!
//! Block: ATX headings (with closing `#`s), unordered/ordered/task list
//! markers, block quotes (nested `>`; headings, rules and list markers inside
//! them), fenced code (backtick and tilde), indented code, thematic breaks,
//! YAML front matter, link reference and footnote definitions, table rows
//! starting with `|`. Inline: `*`/`_` emphasis and strong (CommonMark
//! delimiter rules), `~`/`~~` strikethrough, code spans, inline/reference
//! links and images, `[[wiki|links]]`, `<autolinks>`, bare `http(s)://` URLs,
//! backslash escapes (the backslash is `Syntax`). Setext headings, HTML and
//! fences inside block quotes are styled as plain text.
//!
//! Hanging: `HeadingMarker` starts at the line start (leading indentation
//! included) so the app can hang it. Inside block quotes the `#`s are plain
//! `Syntax`. `ListMarker` starts at the bullet (indentation excluded,
//! because nesting depth is meaningful).

mod block;
mod inline;

use std::cmp::Reverse;

use pursion_core::text::{utf16_len, TextEdit, Utf16Cursor, Utf16Range};

use crate::span::{SpanKind, StyleSpan};
use block::BlockState;

/// `(start, end, kind)` in bytes relative to the start of a line.
type RawSpan = (usize, usize, SpanKind);

/// What to restyle after an edit.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Restyle {
    /// Region of the new text (UTF-16) whose attributes the app resets to the
    /// base body style before applying `spans`. Always covers whole lines.
    pub range: Utf16Range,
    /// Spans inside `range`, sorted per the [`StyleSpan`] ordering contract.
    pub spans: Vec<StyleSpan>,
}

/// Per-line bookkeeping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LineInfo {
    /// Length in bytes, including the `\n` terminator if any.
    bytes: usize,
    /// Length in UTF-16 code units, including the terminator.
    units: usize,
    /// Block state at the start of this line.
    state_in: BlockState,
}

/// Holds per-line block state for one document. One instance per open document,
/// owned by the main thread alongside the `Document`.
#[derive(Debug, Clone, Default)]
pub struct Highlighter {
    /// Empty until the first [`Highlighter::highlight_all`].
    lines: Vec<LineInfo>,
    total_bytes: usize,
    total_units: usize,
    /// Whether the text had closed front matter at the last pass; the first
    /// line's incoming state depends on it.
    front_matter: bool,
    scratch: Scratch,
}

/// Reusable buffers so the per-line path does not allocate.
#[derive(Debug, Clone, Default)]
struct Scratch {
    raw: Vec<RawSpan>,
    points: Vec<usize>,
    mapped: Vec<usize>,
}

impl Highlighter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Highlights the whole `text`, resetting internal state. Use on open and
    /// after a reload. The returned `Restyle.range` spans the full text.
    pub fn highlight_all(&mut self, text: &str) -> Restyle {
        self.lines.clear();
        let mut spans = Vec::new();
        self.front_matter = block::front_matter_closes(text);
        let mut state = BlockState::start(self.front_matter);
        let mut units = 0;
        for piece in split_lines(text, true) {
            let (next, n) = style_line(piece, units, state, &mut self.scratch, &mut spans);
            self.lines.push(LineInfo {
                bytes: piece.len(),
                units: n,
                state_in: state,
            });
            state = next;
            units += n;
        }
        self.total_bytes = text.len();
        self.total_units = units;
        Restyle {
            range: Utf16Range::new(0, units),
            spans,
        }
    }

    /// Updates state after `edit` was applied, where `text` is the text
    /// *after* the edit (exactly what `Document::text()` returns after
    /// `Document::replace_range`). Must be called for every edit, in order.
    ///
    /// Restyles only the lines the edit touched, plus following lines until
    /// the block state converges (see the module docs). If the edit does not
    /// fit the stored line table (e.g. an edit was skipped, or
    /// [`Highlighter::highlight_all`] was never called), falls back to a full
    /// [`Highlighter::highlight_all`].
    pub fn apply_edit(&mut self, text: &str, edit: TextEdit) -> Restyle {
        match self.try_apply_edit(text, edit) {
            Some(r) => r,
            None => self.highlight_all(text),
        }
    }

    fn try_apply_edit(&mut self, text: &str, edit: TextEdit) -> Option<Restyle> {
        let old = edit.old;
        if self.lines.is_empty() || old.end < old.start || old.end > self.total_units {
            return None;
        }
        if block::front_matter_closes(text) != self.front_matter {
            // Front matter appeared or went away (its closing line was
            // typed or deleted): the first line's state changed. Rare.
            return Some(self.highlight_all(text));
        }

        // Locate the first (i0) and last (i1) old lines the edit touches. An
        // offset at a line's start belongs to that line; the end of the text
        // belongs to the last line. `old.end` at the start of line j touches
        // j too (deleting the preceding `\n` joins it with its predecessor).
        let last = self.lines.len() - 1;
        let (mut u, mut b) = (0usize, 0usize);
        let mut first: Option<(usize, usize, usize)> = None; // (i0, u0, b0)
        let mut end_line: Option<(usize, usize, usize)> = None; // (i1, u1, b1)
        for (idx, line) in self.lines.iter().enumerate() {
            let (u_end, b_end) = (u + line.units, b + line.bytes);
            if first.is_none() && (old.start < u_end || idx == last) {
                first = Some((idx, u, b));
            }
            if first.is_some() && (old.end < u_end || idx == last) {
                end_line = Some((idx, u_end, b_end));
                break;
            }
            u = u_end;
            b = b_end;
        }
        let ((i0, u0, b0), (i1, u1_old, b1_old)) = (first?, end_line?);

        // Bytes after the touched lines are unchanged, so their length tells
        // where the touched region ends in the new text.
        let suffix = self.total_bytes - b1_old;
        let b1_new = text.len().checked_sub(suffix)?;
        let region = text.get(b0..b1_new)?;
        let at_end = i1 == last;
        let prefix_ok = b0 == 0 || text.as_bytes().get(b0 - 1) == Some(&b'\n');
        if !prefix_ok || (!at_end && !region.ends_with('\n')) {
            return None;
        }
        let expected_units = (u1_old - u0)
            .checked_add(edit.new_len)?
            .checked_sub(old.len())?;
        if piece_units(region) != expected_units {
            return None;
        }

        // Re-style the touched region.
        let mut spans = Vec::new();
        let mut state = self.lines[i0].state_in;
        let mut new_lines = Vec::new();
        let mut units = u0;
        for piece in split_lines(region, at_end) {
            let (next, n) = style_line(piece, units, state, &mut self.scratch, &mut spans);
            new_lines.push(LineInfo {
                bytes: piece.len(),
                units: n,
                state_in: state,
            });
            state = next;
            units += n;
        }
        let added = new_lines.len();
        self.lines.splice(i0..=i1, new_lines);
        self.total_bytes = text.len();
        // Cannot overflow: the region check above pinned the new length.
        self.total_units = self.total_units - old.len() + edit.new_len;

        // Continue until the incoming state converges.
        let mut j = i0 + added;
        let mut byte = b1_new;
        while j < self.lines.len() && self.lines[j].state_in != state {
            let info = &mut self.lines[j];
            info.state_in = state;
            let piece = text.get(byte..byte + info.bytes)?;
            let (next, n) = style_line(piece, units, state, &mut self.scratch, &mut spans);
            state = next;
            units += n;
            byte += piece.len();
            j += 1;
        }
        Some(Restyle {
            range: Utf16Range::new(u0, units),
            spans,
        })
    }
}

/// Splits into lines, each including its `\n`. With `at_text_end`, a
/// trailing empty line is produced after a final `\n` (and for empty input),
/// matching the "k newlines => k + 1 lines" model.
fn split_lines(s: &str, at_text_end: bool) -> impl Iterator<Item = &str> {
    let tail = at_text_end && (s.is_empty() || s.ends_with('\n'));
    s.split_inclusive('\n').chain(tail.then_some(""))
}

fn piece_units(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        utf16_len(s)
    }
}

/// Styles one line (`piece` includes its terminator) starting at UTF-16
/// offset `base`. Appends sorted spans to `out`; returns the outgoing state
/// and the piece's UTF-16 length.
fn style_line(
    piece: &str,
    base: usize,
    state: BlockState,
    scratch: &mut Scratch,
    out: &mut Vec<StyleSpan>,
) -> (BlockState, usize) {
    let content = piece.strip_suffix('\n').unwrap_or(piece);
    let content = content.strip_suffix('\r').unwrap_or(content);
    let raw = &mut scratch.raw;
    raw.clear();
    let next = block::scan_line(content, state, raw);
    raw.retain(|&(s, e, _)| s < e);
    // Outer spans first for equal starts; stable, so equal ranges keep
    // emission order (deterministic for both full and incremental passes).
    raw.sort_by_key(|&(s, e, _)| (s, Reverse(e)));

    let ascii = piece.is_ascii();
    if ascii {
        out.extend(
            raw.iter()
                .map(|&(s, e, k)| StyleSpan::new(Utf16Range::new(base + s, base + e), k)),
        );
        return (next, piece.len());
    }

    // Non-ASCII: map every distinct byte boundary through one forward cursor.
    let points = &mut scratch.points;
    points.clear();
    points.extend(raw.iter().flat_map(|&(s, e, _)| [s, e]));
    points.sort_unstable();
    points.dedup();
    let mut cursor = Utf16Cursor::new(content);
    let mapped = &mut scratch.mapped;
    mapped.clear();
    for &p in points.iter() {
        match cursor.to_utf16(p) {
            Ok(u) => mapped.push(u),
            Err(_) => {
                // Unreachable: the scanners only split at ASCII bytes.
                debug_assert!(false, "span boundary not on a char boundary");
                return (next, utf16_len(piece));
            }
        }
    }
    let at = |p: usize| points.binary_search(&p).map_or(0, |i| mapped[i]);
    out.extend(
        raw.iter()
            .map(|&(s, e, k)| StyleSpan::new(Utf16Range::new(base + at(s), base + at(e)), k)),
    );
    (next, utf16_len(piece))
}

#[cfg(test)]
mod tests;
