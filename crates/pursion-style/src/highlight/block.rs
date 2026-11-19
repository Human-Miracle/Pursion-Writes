//! Block-level line scanner: one line in, spans plus the next line's
//! [`BlockState`] out. Pure function of `(line text, incoming state)`; that
//! is what makes the incremental convergence check in `highlight.rs` sound.

use super::inline::{self, Ctx};
use super::RawSpan;
use crate::span::SpanKind;

/// What kind of container the line is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// First line of the document (the only place front matter may open).
    DocStart,
    Normal,
    /// Inside `---` … `---` YAML front matter.
    FrontMatter,
    /// Inside a fenced code block opened by `len` × `ch` at `indent` columns.
    Fence {
        ch: u8,
        len: usize,
        indent: usize,
    },
}

/// What the previous line was, as far as the next line cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Prev {
    Blank,
    /// Paragraph-like text: an indented line after it is a lazy
    /// continuation, not indented code.
    Paragraph,
    Other,
}

/// Block state carried from one line to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BlockState {
    pub mode: Mode,
    pub prev: Prev,
    /// Inside a list: indented lines are item continuations (not code) and
    /// fences may be indented.
    pub in_list: bool,
}

impl BlockState {
    /// Incoming state of the first line. Front matter may open there only
    /// when the document has a closing `---`/`...` line within reach (see
    /// [`front_matter_closes`]); otherwise a leading `---` is a rule.
    pub fn start(front_matter: bool) -> Self {
        let mode = if front_matter {
            Mode::DocStart
        } else {
            Mode::Normal
        };
        Self {
            mode,
            prev: Prev::Blank,
            in_list: false,
        }
    }

    fn normal(prev: Prev, in_list: bool) -> Self {
        Self {
            mode: Mode::Normal,
            prev,
            in_list,
        }
    }
}

/// Front matter is only recognised when it closes within this many lines…
const FRONT_MATTER_MAX_LINES: usize = 200;
/// …and this many bytes, so the check stays cheap on every edit.
const FRONT_MATTER_MAX_BYTES: usize = 32 * 1024;

/// True if `text` starts with a `---` line that a `---` or `...` line closes
/// within the first [`FRONT_MATTER_MAX_LINES`] lines (and
/// [`FRONT_MATTER_MAX_BYTES`] bytes). An unclosed `---` therefore never
/// greys the rest of the document. Cost is bounded by the limits.
pub(super) fn front_matter_closes(text: &str) -> bool {
    let window = if text.len() > FRONT_MATTER_MAX_BYTES {
        // Cut after the last complete line in reach (`\n` is ASCII, so the
        // cut is on a char boundary); a truncated line must not match.
        let head = &text.as_bytes()[..FRONT_MATTER_MAX_BYTES];
        match head.iter().rposition(|&b| b == b'\n') {
            Some(i) => &text[..i],
            None => return false,
        }
    } else {
        text
    };
    let mut lines = window.split('\n').map(str::trim_end);
    if lines.next() != Some("---") {
        return false;
    }
    lines
        .take(FRONT_MATTER_MAX_LINES)
        .any(|l| l == "---" || l == "...")
}

/// Styles one line. `line` excludes the line terminator (`\n`, and a `\r`
/// before it). Spans are byte offsets into `line`, unsorted.
pub(super) fn scan_line(line: &str, st: BlockState, out: &mut Vec<RawSpan>) -> BlockState {
    let b = line.as_bytes();
    let len = b.len();
    match st.mode {
        Mode::Fence { ch, len: n, indent } => {
            if is_fence_close(b, ch, n, indent) {
                let (_, ib) = indent_of(b);
                out.push((ib, trim_end(b), SpanKind::Syntax));
                return BlockState::normal(Prev::Other, st.in_list);
            }
            out.push((0, len, SpanKind::CodeBlock));
            return st;
        }
        Mode::FrontMatter => {
            out.push((0, len, SpanKind::Syntax));
            let t = line.trim_end();
            if t == "---" || t == "..." {
                return BlockState::normal(Prev::Other, false);
            }
            return st;
        }
        Mode::DocStart if line.trim_end() == "---" => {
            out.push((0, len, SpanKind::Syntax));
            return BlockState {
                mode: Mode::FrontMatter,
                prev: Prev::Other,
                in_list: false,
            };
        }
        Mode::DocStart | Mode::Normal => {}
    }

    let (cols, ib) = indent_of(b);
    if ib == len {
        return BlockState::normal(Prev::Blank, st.in_list);
    }
    if cols >= 4 && !st.in_list {
        if st.prev == Prev::Paragraph {
            inline::scan(line, ib, len, Ctx::default(), out);
            return BlockState::normal(Prev::Paragraph, false);
        }
        out.push((0, len, SpanKind::CodeBlock));
        return BlockState::normal(Prev::Other, false);
    }
    if let Some((ch, n)) = fence_open(b, ib) {
        out.push((ib, len, SpanKind::Syntax));
        return BlockState {
            mode: Mode::Fence {
                ch,
                len: n,
                indent: cols,
            },
            prev: Prev::Other,
            in_list: st.in_list,
        };
    }
    // Only list items may sit deeper than 3 columns from here on.
    let shallow = cols <= 3;
    let keep_list = st.in_list && cols > 0;
    if shallow {
        if heading(line, ib, 0, true, out) {
            return BlockState::normal(Prev::Other, keep_list);
        }
        if is_hr(b, ib) {
            out.push((ib, trim_end(b), SpanKind::HorizontalRule));
            return BlockState::normal(Prev::Other, keep_list);
        }
        if b[ib] == b'>' {
            quote(line, ib, out);
            return BlockState::normal(Prev::Paragraph, keep_list);
        }
        if b[ib] == b'|' {
            table_row(line, ib, out);
            return BlockState::normal(Prev::Paragraph, keep_list);
        }
        if ref_definition(line, ib, out) {
            return BlockState::normal(Prev::Other, keep_list);
        }
    }
    if let Some(m) = list_marker(b, ib) {
        out.push((ib, m, SpanKind::ListMarker));
        inline::scan(line, m, len, Ctx::default(), out);
        return BlockState::normal(Prev::Paragraph, true);
    }
    inline::scan(line, ib, len, Ctx::default(), out);
    let in_list = st.in_list && !(cols == 0 && st.prev == Prev::Blank);
    BlockState::normal(Prev::Paragraph, in_list)
}

/// Leading indentation as (columns, bytes). Tabs advance to the next
/// multiple of 4 columns.
fn indent_of(b: &[u8]) -> (usize, usize) {
    let mut cols = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b' ' => cols += 1,
            b'\t' => cols += 4 - cols % 4,
            _ => break,
        }
        i += 1;
    }
    (cols, i)
}

/// Byte index after the last non-blank (space/tab) byte.
fn trim_end(b: &[u8]) -> usize {
    let mut e = b.len();
    while e > 0 && matches!(b[e - 1], b' ' | b'\t') {
        e -= 1;
    }
    e
}

fn is_blank(c: u8) -> bool {
    c == b' ' || c == b'\t'
}

/// Index after the run of spaces/tabs starting at `i`.
fn skip_blanks(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && is_blank(b[i]) {
        i += 1;
    }
    i
}

/// A fence opener at `at`: 3+ backticks (info string without backticks) or
/// 3+ tildes. Returns `(char, run length)`.
fn fence_open(b: &[u8], at: usize) -> Option<(u8, usize)> {
    let ch = *b.get(at)?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let n = b[at..].iter().take_while(|&&c| c == ch).count();
    if n < 3 || (ch == b'`' && b[at + n..].contains(&b'`')) {
        return None;
    }
    Some((ch, n))
}

fn is_fence_close(b: &[u8], ch: u8, n: usize, indent: usize) -> bool {
    let (cols, ib) = indent_of(b);
    if cols > indent + 3 {
        return false;
    }
    let run = b[ib..].iter().take_while(|&&c| c == ch).count();
    run >= n && b[ib + run..].iter().all(|&c| is_blank(c))
}

/// ATX heading at `at`. `hanging`: emit `HeadingMarker` from `marker_from`
/// (line start, so leading indentation hangs too); otherwise the `#`s are
/// plain `Syntax` (e.g. inside a block quote, where nothing hangs).
fn heading(
    line: &str,
    at: usize,
    marker_from: usize,
    hanging: bool,
    out: &mut Vec<RawSpan>,
) -> bool {
    let b = line.as_bytes();
    let n = b[at..].iter().take_while(|&&c| c == b'#').count();
    let after = at + n;
    if !(1..=6).contains(&n) || (after < b.len() && !is_blank(b[after])) {
        return false;
    }
    let level = n as u8; // 1..=6
    let marker_end = skip_blanks(b, after);
    let content_end = trim_end(b).max(marker_end);
    // Optional closing sequence: `#`s preceded by a blank (or nothing).
    let mut k = content_end;
    while k > marker_end && b[k - 1] == b'#' {
        k -= 1;
    }
    let closing = k < content_end && (k == marker_end || is_blank(b[k - 1]));
    let text_end = if closing {
        let mut t = k;
        while t > marker_end && is_blank(b[t - 1]) {
            t -= 1;
        }
        t
    } else {
        content_end
    };
    if hanging {
        out.push((marker_from, marker_end, SpanKind::HeadingMarker { level }));
    } else {
        out.push((at, marker_end, SpanKind::Syntax));
    }
    out.push((marker_end, content_end, SpanKind::Heading { level }));
    inline::scan(line, marker_end, text_end, Ctx::default(), out);
    if closing {
        out.push((k, content_end, SpanKind::Syntax));
    }
    true
}

/// Thematic break: 3+ of the same `-`, `*` or `_`, blanks allowed between.
fn is_hr(b: &[u8], at: usize) -> bool {
    let ch = b[at];
    if !matches!(ch, b'-' | b'*' | b'_') {
        return false;
    }
    let mut count = 0;
    for &c in &b[at..] {
        if c == ch {
            count += 1;
        } else if !is_blank(c) {
            return false;
        }
    }
    count >= 3
}

/// Block quote line starting with `>` at `at`. Nested `>` markers are each
/// `Syntax`; the rest is `BlockQuote` with headings, rules, list markers and
/// inline spans inside it.
fn quote(line: &str, at: usize, out: &mut Vec<RawSpan>) {
    let b = line.as_bytes();
    let len = b.len();
    let mut p = at;
    while p < len && b[p] == b'>' {
        out.push((p, p + 1, SpanKind::Syntax));
        p += 1;
        let q = skip_blanks(b, p);
        if q < len && b[q] == b'>' && q - p <= 3 {
            p = q;
        } else if p < len && is_blank(b[p]) {
            p += 1;
        }
    }
    if trim_end(b) <= p {
        return;
    }
    out.push((p, len, SpanKind::BlockQuote));
    let ib = skip_blanks(b, p);
    if ib - p <= 3 {
        if heading(line, ib, ib, false, out) {
            return;
        }
        if is_hr(b, ib) {
            out.push((ib, trim_end(b), SpanKind::HorizontalRule));
            return;
        }
    }
    if let Some(m) = list_marker(b, ib) {
        out.push((ib, m, SpanKind::ListMarker));
        inline::scan(line, m, len, Ctx::default(), out);
        return;
    }
    inline::scan(line, ib, len, Ctx::default(), out);
}

/// Table row (line starts with `|`). A delimiter row (`|---|:--:|`) is all
/// `Syntax`; other rows grey their unescaped pipes outside code spans.
fn table_row(line: &str, at: usize, out: &mut Vec<RawSpan>) {
    let b = line.as_bytes();
    let rest = &b[at..];
    let is_delim_row = rest.contains(&b'-')
        && rest
            .iter()
            .all(|c| matches!(c, b'|' | b'-' | b':' | b' ' | b'\t'));
    if is_delim_row {
        out.push((at, trim_end(b), SpanKind::Syntax));
        return;
    }
    let ctx = Ctx {
        table: true,
        ..Ctx::default()
    };
    inline::scan(line, at, b.len(), ctx, out);
}

/// Link reference definition `[label]: url` or footnote definition
/// `[^id]: text` at `at`.
fn ref_definition(line: &str, at: usize, out: &mut Vec<RawSpan>) -> bool {
    let b = line.as_bytes();
    if b[at] != b'[' {
        return false;
    }
    let Some(rel) = b[at + 1..].iter().position(|&c| c == b']' || c == b'[') else {
        return false;
    };
    let rb = at + 1 + rel;
    if b[rb] != b']' || rb == at + 1 || b.get(rb + 1) != Some(&b':') {
        return false;
    }
    let colon = rb + 1;
    if b[at + 1] == b'^' {
        out.push((at, colon + 1, SpanKind::Syntax));
        inline::scan(line, colon + 1, b.len(), Ctx::default(), out);
        return true;
    }
    out.push((at, at + 1, SpanKind::Syntax));
    out.push((at + 1, rb, SpanKind::LinkText));
    out.push((rb, colon + 1, SpanKind::Syntax));
    let dest = skip_blanks(b, colon + 1);
    out.push((dest, trim_end(b).max(dest), SpanKind::LinkUrl));
    true
}

/// List marker at `at`: `-`/`*`/`+` or 1–9 digits plus `.`/`)`, then blanks,
/// then an optional task box `[ ]`/`[x]` and its blanks. Returns the index
/// after the whole marker.
fn list_marker(b: &[u8], at: usize) -> Option<usize> {
    let len = b.len();
    let mut p = match *b.get(at)? {
        b'-' | b'*' | b'+' => at + 1,
        c if c.is_ascii_digit() => {
            let digits = b[at..].iter().take_while(|c| c.is_ascii_digit()).count();
            let d = at + digits;
            if digits > 9 || d >= len || !matches!(b[d], b'.' | b')') {
                return None;
            }
            d + 1
        }
        _ => return None,
    };
    if p < len && !is_blank(b[p]) {
        return None;
    }
    p = skip_blanks(b, p);
    let task =
        b[p..].starts_with(b"[ ]") || b[p..].starts_with(b"[x]") || b[p..].starts_with(b"[X]");
    if task && (p + 3 == len || is_blank(b[p + 3])) {
        p = skip_blanks(b, p + 3);
    }
    Some(p)
}
