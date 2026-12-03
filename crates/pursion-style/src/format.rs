//! Pure text-formatting commands for the Format menu and editing keys.
//!
//! Every command takes the document text plus a selection and returns an
//! [`Edit`]: replace `range` (in the *old* text) with `text`, then select
//! `selection` (in the *new* text). All ranges are UTF-16 (`Utf16Range`).
//! `None` means "nothing to do here" (the app falls back to default
//! behaviour, e.g. a plain newline).

use pursion_core::text::{byte_range_to_utf16, utf16_range_to_bytes, utf16_to_byte, Utf16Range};
use std::ops::Range;

/// The opening tag Pursion writes for coloured text (followed by 6 hex digits
/// and `">`).
pub const COLOR_OPEN: &str = "<span style=\"color:#";
/// The closing tag of a coloured span.
pub const COLOR_CLOSE: &str = "</span>";
/// Length of a full opening colour tag.
const COLOR_TAG_LEN: usize = COLOR_OPEN.len() + 8;

/// A text replacement and the selection to restore afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    /// Range of the old text to replace.
    pub range: Utf16Range,
    /// Replacement text.
    pub text: String,
    /// Selection in the new text.
    pub selection: Utf16Range,
}

/// Paragraph styles of the Format menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockStyle {
    /// Plain paragraph: strips heading, list and quote markers.
    Body,
    /// `# `
    Title,
    /// `## `
    Heading,
    /// `### `
    Subheading,
    /// Fenced code block around the lines.
    Monospaced,
    /// `- `
    Bulleted,
    /// `1. `
    Numbered,
    /// `- [ ] `
    Checklist,
    /// `> `
    Quote,
}

/// Inline marks of the Format menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineMark {
    Bold,
    Italic,
    Strikethrough,
    Code,
}

impl InlineMark {
    fn marker(self) -> &'static str {
        match self {
            Self::Bold => "**",
            Self::Italic => "*",
            Self::Strikethrough => "~~",
            Self::Code => "`",
        }
    }
}

// ----- Helpers -----------------------------------------------------------------------

fn make_edit(text: &str, old: Range<usize>, new_text: String, sel: Range<usize>) -> Option<Edit> {
    let range = byte_range_to_utf16(text, old.clone()).ok()?;
    let start16 = range.start;
    let sel16 = byte_range_to_utf16(&new_text, sel).ok()?;
    Some(Edit {
        range,
        text: new_text,
        selection: Utf16Range::new(start16 + sel16.start, start16 + sel16.end),
    })
}

/// Byte range of the lines touched by `sel` (without the final newline).
fn line_bounds(text: &str, sel: &Range<usize>) -> Range<usize> {
    let start = text[..sel.start].rfind('\n').map_or(0, |p| p + 1);
    // A non-empty selection ending right after a newline excludes that line.
    let probe = if sel.end > sel.start && text.as_bytes().get(sel.end - 1) == Some(&b'\n') {
        sel.end - 1
    } else {
        sel.end
    };
    let end = text[probe..].find('\n').map_or(text.len(), |p| probe + p);
    start..end
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Plain,
    Heading,
    Bullet(char),
    Numbered(u64, char),
    Task(char, bool),
    Quote,
}

#[derive(Debug, Clone, Copy)]
struct Prefix {
    /// Leading spaces.
    indent: usize,
    kind: Kind,
    /// Bytes of indent + marker (+ task box) + trailing space.
    len: usize,
    /// Width of the list marker alone (`- `, `12. `), for nesting.
    marker_width: usize,
}

fn parse_prefix(line: &str) -> Prefix {
    let b = line.as_bytes();
    let indent = b.iter().take_while(|&&c| c == b' ').count();
    let rest = &line[indent..];
    let rb = rest.as_bytes();
    let plain = Prefix {
        indent,
        kind: Kind::Plain,
        len: 0,
        marker_width: 0,
    };
    let hashes = rb.iter().take_while(|&&c| c == b'#').count();
    if (1..=6).contains(&hashes) && rb.get(hashes) == Some(&b' ') {
        return Prefix {
            indent,
            kind: Kind::Heading,
            len: indent + hashes + 1,
            marker_width: 0,
        };
    }
    if let Some(&c) = rb.first() {
        if matches!(c, b'-' | b'*' | b'+') && rb.get(1) == Some(&b' ') {
            let ch = c as char;
            for (boxed, checked) in [("[ ] ", false), ("[x] ", true), ("[X] ", true)] {
                if rest[2..].starts_with(boxed) {
                    return Prefix {
                        indent,
                        kind: Kind::Task(ch, checked),
                        len: indent + 2 + 4,
                        marker_width: 2,
                    };
                }
            }
            return Prefix {
                indent,
                kind: Kind::Bullet(ch),
                len: indent + 2,
                marker_width: 2,
            };
        }
        if c == b'>' {
            let sp = usize::from(rb.get(1) == Some(&b' '));
            return Prefix {
                indent,
                kind: Kind::Quote,
                len: indent + 1 + sp,
                marker_width: 0,
            };
        }
    }
    let digits = rb.iter().take_while(|c| c.is_ascii_digit()).count();
    if (1..=9).contains(&digits)
        && matches!(rb.get(digits), Some(b'.' | b')'))
        && rb.get(digits + 1) == Some(&b' ')
    {
        let n = rest[..digits].parse().unwrap_or(1);
        return Prefix {
            indent,
            kind: Kind::Numbered(n, rb[digits] as char),
            len: indent + digits + 2,
            marker_width: digits + 2,
        };
    }
    plain
}

// ----- Paragraph styles --------------------------------------------------------------

/// Applies `style` to every line touched by `sel` (a byte-accurate UTF-16
/// selection). Applying the style a block already has turns it back into body
/// text, as in Apple Notes.
pub fn set_block_style(text: &str, sel: Utf16Range, style: BlockStyle) -> Option<Edit> {
    let sel = utf16_range_to_bytes(text, sel).ok()?;
    let lines = line_bounds(text, &sel);
    if style == BlockStyle::Monospaced {
        return toggle_fence(text, &sel, lines);
    }
    let old: Vec<&str> = text[lines.clone()].split('\n').collect();
    let same = old.iter().all(|l| {
        let k = parse_prefix(l).kind;
        match style {
            BlockStyle::Title => is_heading(l, 1),
            BlockStyle::Heading => is_heading(l, 2),
            BlockStyle::Subheading => is_heading(l, 3),
            BlockStyle::Bulleted => matches!(k, Kind::Bullet(_)),
            BlockStyle::Numbered => matches!(k, Kind::Numbered(..)),
            BlockStyle::Checklist => matches!(k, Kind::Task(..)),
            BlockStyle::Quote => k == Kind::Quote,
            BlockStyle::Body | BlockStyle::Monospaced => false,
        }
    });
    let target = if same { BlockStyle::Body } else { style };
    let mut n = 0u64;
    let mut new_lines = Vec::with_capacity(old.len());
    for l in &old {
        let p = parse_prefix(l);
        let keeps_indent = matches!(
            target,
            BlockStyle::Bulleted | BlockStyle::Numbered | BlockStyle::Checklist
        ) && matches!(
            p.kind,
            Kind::Bullet(_) | Kind::Numbered(..) | Kind::Task(..)
        );
        let indent = if keeps_indent { &l[..p.indent] } else { "" };
        let body = &l[p.len..];
        // A blank line stays blank for list-like styles being applied.
        n += 1;
        let marker = match target {
            BlockStyle::Body | BlockStyle::Monospaced => String::new(),
            BlockStyle::Title => "# ".into(),
            BlockStyle::Heading => "## ".into(),
            BlockStyle::Subheading => "### ".into(),
            BlockStyle::Bulleted => "- ".into(),
            BlockStyle::Numbered => format!("{n}. "),
            BlockStyle::Checklist => "- [ ] ".into(),
            BlockStyle::Quote => "> ".into(),
        };
        new_lines.push(format!("{indent}{marker}{body}"));
    }
    let new_text = new_lines.join("\n");
    let caret_from_end = lines.end.saturating_sub(sel.end);
    let selection = if sel.is_empty() {
        let c = new_text
            .len()
            .saturating_sub(caret_from_end.min(new_text.len()));
        // Keep the caret inside its own line.
        let c = last_line_clamp(&new_text, c);
        c..c
    } else {
        0..new_text.len()
    };
    make_edit(text, lines, new_text, selection)
}

fn is_heading(line: &str, level: usize) -> bool {
    let p = parse_prefix(line);
    p.kind == Kind::Heading && p.len - p.indent == level + 1
}

fn last_line_clamp(s: &str, c: usize) -> usize {
    let mut c = c.min(s.len());
    while !s.is_char_boundary(c) {
        c -= 1;
    }
    c
}

fn toggle_fence(text: &str, sel: &Range<usize>, lines: Range<usize>) -> Option<Edit> {
    let before_start = text[..lines.start].trim_end_matches('\n').rfind('\n');
    let before = text[before_start.map_or(0, |p| p + 1)..lines.start].trim_end_matches('\n');
    let after_end = text[lines.end..]
        .strip_prefix('\n')
        .map(|r| r.find('\n').map_or(text.len(), |p| lines.end + 1 + p));
    let after = after_end.map(|e| &text[lines.end + 1..e]);
    if lines.start > 0 && before.starts_with("```") && after.is_some_and(|a| a.starts_with("```")) {
        // Unfence: remove both fence lines.
        let from = before_start.map_or(0, |p| p + 1);
        let to = after_end?;
        let body = text[lines.clone()].to_string();
        let to = (to + usize::from(text[to..].starts_with('\n'))).min(text.len());
        return make_edit(text, from..to, format!("{body}\n"), 0..body.len());
    }
    let body = &text[lines.clone()];
    let fence = {
        let mut f = String::from("```");
        while body.contains(&f) {
            f.push('`');
        }
        f
    };
    let new_text = format!("{fence}\n{body}\n{fence}");
    let inner = fence.len() + 1;
    let selection = if sel.is_empty() {
        let c = inner + (sel.start - lines.start);
        c..c
    } else {
        inner..inner + body.len()
    };
    make_edit(text, lines, new_text, selection)
}

// ----- Inline marks and colour -------------------------------------------------------

fn run_before(text: &str, at: usize, c: u8) -> usize {
    text.as_bytes()[..at]
        .iter()
        .rev()
        .take_while(|&&x| x == c)
        .count()
}

fn run_after(text: &str, at: usize, c: u8) -> usize {
    text.as_bytes()[at..]
        .iter()
        .take_while(|&&x| x == c)
        .count()
}

/// Toggles `mark` around the selection (inserts an empty pair at a caret).
pub fn toggle_inline(text: &str, sel: Utf16Range, mark: InlineMark) -> Option<Edit> {
    let sel = utf16_range_to_bytes(text, sel).ok()?;
    let m = mark.marker();
    let ml = m.len();
    let first = m.as_bytes()[0];
    if sel.is_empty() {
        let new_text = format!("{m}{m}");
        return make_edit(text, sel.clone(), new_text, ml..ml);
    }
    // Already wrapped just outside the selection?
    let (rb, ra) = (
        run_before(text, sel.start, first),
        run_after(text, sel.end, first),
    );
    let wrapped = match mark {
        InlineMark::Italic => rb.min(ra) % 2 == 1,
        InlineMark::Bold => rb.min(ra) >= 2,
        InlineMark::Strikethrough | InlineMark::Code => rb.min(ra) >= ml,
    };
    if wrapped {
        let body = text[sel.clone()].to_string();
        let n = body.len();
        return make_edit(text, sel.start - ml..sel.end + ml, body, 0..n);
    }
    // Markers inside the selection?
    let s = &text[sel.clone()];
    if s.len() > 2 * ml && s.starts_with(m) && s.ends_with(m) {
        let inner = s[ml..s.len() - ml].to_string();
        let n = inner.len();
        return make_edit(text, sel, inner, 0..n);
    }
    // Wrap, keeping edge whitespace outside the marks.
    let lead = s.len() - s.trim_start().len();
    let trail = s.len() - s.trim_end().len();
    if lead == s.len() {
        return None;
    }
    let core = &s[lead..s.len() - trail];
    let new_text = format!("{}{m}{core}{m}{}", &s[..lead], &s[s.len() - trail..]);
    make_edit(text, sel, new_text, lead + ml..lead + ml + core.len())
}

fn parse_color_tag(tag: &str) -> Option<u32> {
    let hex = tag.strip_prefix(COLOR_OPEN)?.strip_suffix("\">")?;
    (hex.len() == 6 && hex.bytes().all(|c| c.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(hex, 16).ok())?
}

/// Sets (`Some`) or clears (`None`) the text colour of the selection. A
/// selection already inside a colour span recolours or unwraps that span.
pub fn set_color(text: &str, sel: Utf16Range, rgb: Option<u32>) -> Option<Edit> {
    let sel = utf16_range_to_bytes(text, sel).ok()?;
    if sel.is_empty() {
        return None;
    }
    let new_open = rgb.map(|c| format!("{COLOR_OPEN}{c:06X}\">"));
    // Inside an existing span (tags right outside the selection)?
    if sel.start >= COLOR_TAG_LEN
        && text.is_char_boundary(sel.start - COLOR_TAG_LEN)
        && parse_color_tag(&text[sel.start - COLOR_TAG_LEN..sel.start]).is_some()
        && text[sel.end..].starts_with(COLOR_CLOSE)
    {
        let body = text[sel.clone()].to_string();
        let whole = sel.start - COLOR_TAG_LEN..sel.end + COLOR_CLOSE.len();
        return Some(match new_open {
            Some(open) => {
                let n = body.len();
                let t = format!("{open}{body}{COLOR_CLOSE}");
                make_edit(text, whole, t, open.len()..open.len() + n)?
            }
            None => {
                let n = body.len();
                make_edit(text, whole, body, 0..n)?
            }
        });
    }
    // Selection includes the tags themselves.
    let s = &text[sel.clone()];
    if s.len() > COLOR_TAG_LEN + COLOR_CLOSE.len()
        && s.is_char_boundary(COLOR_TAG_LEN)
        && parse_color_tag(&s[..COLOR_TAG_LEN]).is_some()
        && s.ends_with(COLOR_CLOSE)
    {
        let body = s[COLOR_TAG_LEN..s.len() - COLOR_CLOSE.len()].to_string();
        let n = body.len();
        return Some(match new_open {
            Some(open) => {
                let t = format!("{open}{body}{COLOR_CLOSE}");
                make_edit(text, sel, t, open.len()..open.len() + n)?
            }
            None => make_edit(text, sel, body, 0..n)?,
        });
    }
    let open = new_open?;
    let n = s.len();
    let t = format!("{open}{s}{COLOR_CLOSE}");
    make_edit(text, sel, t, open.len()..open.len() + n)
}

// ----- Lists -------------------------------------------------------------------------

/// What Return does on a list, task or quote line. `None` outside those (or
/// with the caret inside the marker): use the normal newline.
pub fn continue_list(text: &str, caret: Utf16Range) -> Option<Edit> {
    let caret = utf16_range_to_bytes(text, caret).ok()?;
    if !caret.is_empty() {
        return None;
    }
    let lines = line_bounds(text, &caret);
    let line = &text[lines.clone()];
    let p = parse_prefix(line);
    let marker = match p.kind {
        Kind::Plain | Kind::Heading => return None,
        Kind::Bullet(c) => format!("{c} "),
        Kind::Numbered(n, d) => format!("{}{d} ", n + 1),
        Kind::Task(c, _) => format!("{c} [ ] "),
        Kind::Quote => "> ".to_string(),
    };
    let at = caret.start - lines.start;
    if at < p.len {
        return None;
    }
    if line[p.len..].trim().is_empty() && at == line.len() {
        // Return on an empty item ends the list.
        return make_edit(text, lines.clone(), String::new(), 0..0);
    }
    let insert = format!("\n{}{marker}", &line[..p.indent]);
    let n = insert.len();
    make_edit(text, caret.clone(), insert, n..n)
}

/// Indents (`outdent == false`) or outdents the list items and quote lines in
/// the selection, nesting each under the previous item as CommonMark needs.
pub fn shift_indent(text: &str, sel: Utf16Range, outdent: bool) -> Option<Edit> {
    let sel = utf16_range_to_bytes(text, sel).ok()?;
    let lines = line_bounds(text, &sel);
    let before: Vec<&str> = if lines.start == 0 {
        Vec::new()
    } else {
        text[..lines.start - 1].split('\n').collect()
    };
    let mut done: Vec<String> = Vec::new();
    let mut changed = false;
    for l in text[lines.clone()].split('\n') {
        let p = parse_prefix(l);
        let mut new = l.to_string();
        match p.kind {
            Kind::Bullet(_) | Kind::Numbered(..) | Kind::Task(..) => {
                // Nearest previous non-blank line, from the edited ones first.
                let prev = done
                    .iter()
                    .rev()
                    .map(String::as_str)
                    .chain(before.iter().rev().copied())
                    .find(|x| !x.trim().is_empty());
                let new_indent = if outdent {
                    let parent_indent = done
                        .iter()
                        .rev()
                        .map(String::as_str)
                        .chain(before.iter().rev().copied())
                        .map(parse_prefix)
                        .find(|q| q.indent < p.indent && q.kind != Kind::Plain)
                        .map(|q| q.indent);
                    parent_indent.unwrap_or(p.indent.saturating_sub(2))
                } else {
                    match prev.map(parse_prefix) {
                        Some(q)
                            if matches!(
                                q.kind,
                                Kind::Bullet(_) | Kind::Numbered(..) | Kind::Task(..)
                            ) && q.indent <= p.indent =>
                        {
                            q.indent + q.marker_width
                        }
                        _ => p.indent + 2,
                    }
                };
                if new_indent != p.indent {
                    new = format!("{}{}", " ".repeat(new_indent), &l[p.indent..]);
                    changed = true;
                }
            }
            Kind::Quote => {
                if outdent {
                    if let Some(rest) = l.strip_prefix("> ").or_else(|| l.strip_prefix('>')) {
                        new = rest.to_string();
                        changed = true;
                    }
                } else {
                    new = format!("> {l}");
                    changed = true;
                }
            }
            _ => {}
        }
        done.push(new);
    }
    if !changed {
        return None;
    }
    let new_text = done.join("\n");
    let selection = if sel.is_empty() {
        let c = new_text.len().saturating_sub(lines.end - sel.start);
        let c = last_line_clamp(&new_text, c);
        c..c
    } else {
        0..new_text.len()
    };
    make_edit(text, lines, new_text, selection)
}

/// Flips the task box when `offset` (UTF-16) is on its `[ ]` / `[x]`.
pub fn toggle_task_at(text: &str, offset: usize) -> Option<Edit> {
    let at = utf16_to_byte(text, offset).ok()?;
    let lines = line_bounds(text, &(at..at));
    let line = &text[lines.clone()];
    let p = parse_prefix(line);
    let Kind::Task(_, checked) = p.kind else {
        return None;
    };
    let box_start = lines.start + p.indent + 2;
    if at < box_start || at > box_start + 3 {
        return None;
    }
    let new = if checked { "[ ]" } else { "[x]" };
    make_edit(text, box_start..box_start + 3, new.to_string(), 3..3).map(|mut e| {
        e.selection = Utf16Range::new(offset, offset);
        e
    })
}

// ----- Tables ------------------------------------------------------------------------

/// Inserts an empty Markdown table at the caret (on its own lines) and
/// selects the first header cell.
pub fn insert_table(text: &str, caret: Utf16Range, rows: usize, cols: usize) -> Option<Edit> {
    let sel = utf16_range_to_bytes(text, caret).ok()?;
    let (rows, cols) = (rows.clamp(1, 50), cols.clamp(1, 12));
    let before = if sel.start == 0 || text[..sel.start].ends_with("\n\n") {
        ""
    } else if text[..sel.start].ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let row = |cell: &dyn Fn(usize) -> String| {
        format!(
            "| {} |",
            (1..=cols).map(cell).collect::<Vec<_>>().join(" | ")
        )
    };
    let mut table = vec![
        row(&|c| format!("Column {c}")),
        format!("|{}", " --- |".repeat(cols)),
    ];
    for _ in 0..rows {
        table.push(row(&|_| " ".to_string()));
    }
    let after = match text[sel.end..].chars().next() {
        None => "\n",
        Some('\n') => "\n",
        Some(_) => "\n\n",
    };
    let body = table.join("\n");
    let new_text = format!("{before}{body}{after}");
    let first = before.len() + 2;
    make_edit(text, sel, new_text, first..first + "Column 1".len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(a: usize, b: usize) -> Utf16Range {
        Utf16Range::new(a, b)
    }

    /// Applies an edit to `text`.
    fn apply(text: &str, e: &Edit) -> String {
        let b = utf16_range_to_bytes(text, e.range).unwrap();
        format!("{}{}{}", &text[..b.start], e.text, &text[b.end..])
    }

    fn sel_text(text: &str, e: &Edit) -> String {
        let new = apply(text, e);
        let b = utf16_range_to_bytes(&new, e.selection).unwrap();
        new[b].to_string()
    }

    #[test]
    fn heading_styles_toggle_and_replace() {
        let t = "hello\nworld";
        let e = set_block_style(t, r(0, 0), BlockStyle::Heading).unwrap();
        assert_eq!(apply(t, &e), "## hello\nworld");
        let t2 = apply(t, &e);
        let e = set_block_style(&t2, r(3, 3), BlockStyle::Heading).unwrap();
        assert_eq!(apply(&t2, &e), "hello\nworld");
        let e = set_block_style(&t2, r(3, 3), BlockStyle::Title).unwrap();
        assert_eq!(apply(&t2, &e), "# hello\nworld");
    }

    #[test]
    fn lists_number_per_line_and_switch_kinds() {
        let t = "a\nb\nc";
        let e = set_block_style(t, r(0, 5), BlockStyle::Numbered).unwrap();
        assert_eq!(apply(t, &e), "1. a\n2. b\n3. c");
        let t2 = apply(t, &e);
        let e = set_block_style(&t2, r(0, t2.len()), BlockStyle::Checklist).unwrap();
        assert_eq!(apply(&t2, &e), "- [ ] a\n- [ ] b\n- [ ] c");
        let t3 = apply(&t2, &e);
        let e = set_block_style(&t3, r(0, t3.len()), BlockStyle::Body).unwrap();
        assert_eq!(apply(&t3, &e), "a\nb\nc");
    }

    #[test]
    fn selection_ending_after_newline_excludes_next_line() {
        let t = "a\nb";
        let e = set_block_style(t, r(0, 2), BlockStyle::Bulleted).unwrap();
        assert_eq!(apply(t, &e), "- a\nb");
    }

    #[test]
    fn caret_stays_on_its_line() {
        let t = "hello";
        let e = set_block_style(t, r(5, 5), BlockStyle::Heading).unwrap();
        assert_eq!(e.selection, r(8, 8));
    }

    #[test]
    fn monospaced_fences_and_unfences() {
        let t = "let x = 1;";
        let e = set_block_style(t, r(0, 3), BlockStyle::Monospaced).unwrap();
        let fenced = apply(t, &e);
        assert_eq!(fenced, "```\nlet x = 1;\n```");
        let e = set_block_style(&fenced, r(6, 6), BlockStyle::Monospaced).unwrap();
        assert_eq!(apply(&fenced, &e), "let x = 1;\n");
    }

    #[test]
    fn bold_wraps_unwraps_and_keeps_edge_spaces() {
        let t = "say hi now";
        let e = toggle_inline(t, r(3, 7), InlineMark::Bold).unwrap();
        assert_eq!(apply(t, &e), "say **hi** now");
        assert_eq!(sel_text(t, &e), "hi");
        let t2 = apply(t, &e);
        let e = toggle_inline(&t2, e.selection, InlineMark::Bold).unwrap();
        assert_eq!(apply(&t2, &e), "say hi now");
    }

    #[test]
    fn italic_is_not_confused_with_bold() {
        let t = "**hi**";
        let e = toggle_inline(t, r(2, 4), InlineMark::Italic).unwrap();
        assert_eq!(apply(t, &e), "***hi***");
        let t2 = apply(t, &e);
        let e = toggle_inline(&t2, r(3, 5), InlineMark::Italic).unwrap();
        assert_eq!(apply(&t2, &e), "**hi**");
    }

    #[test]
    fn empty_selection_inserts_a_pair() {
        let e = toggle_inline("ab", r(1, 1), InlineMark::Code).unwrap();
        assert_eq!(apply("ab", &e), "a``b");
        assert_eq!(e.selection, r(2, 2));
    }

    #[test]
    fn colour_wraps_recolours_and_clears() {
        let t = "a red b";
        let e = set_color(t, r(2, 5), Some(0xD93025)).unwrap();
        let t2 = apply(t, &e);
        assert_eq!(t2, "a <span style=\"color:#D93025\">red</span> b");
        assert_eq!(sel_text(t, &e), "red");
        let e2 = set_color(&t2, e.selection, Some(0x0000FF)).unwrap();
        assert_eq!(
            apply(&t2, &e2),
            "a <span style=\"color:#0000FF\">red</span> b"
        );
        let e3 = set_color(&t2, e.selection, None).unwrap();
        assert_eq!(apply(&t2, &e3), t);
        assert!(set_color(t, r(2, 2), Some(1)).is_none());
    }

    #[test]
    fn return_continues_lists_and_ends_them() {
        let t = "- one";
        let e = continue_list(t, r(5, 5)).unwrap();
        assert_eq!(apply(t, &e), "- one\n- ");
        let t = "9. nine";
        let e = continue_list(t, r(7, 7)).unwrap();
        assert_eq!(apply(t, &e), "9. nine\n10. ");
        let t = "- [x] done";
        let e = continue_list(t, r(10, 10)).unwrap();
        assert_eq!(apply(t, &e), "- [x] done\n- [ ] ");
        let t = "- one\n- ";
        let e = continue_list(t, r(8, 8)).unwrap();
        assert_eq!(apply(t, &e), "- one\n");
        assert!(continue_list("plain", r(5, 5)).is_none());
        assert!(continue_list("# head", r(6, 6)).is_none());
        assert!(continue_list("- one", r(1, 1)).is_none());
    }

    #[test]
    fn return_splits_an_item_mid_line() {
        let t = "- ab";
        let e = continue_list(t, r(3, 3)).unwrap();
        assert_eq!(apply(t, &e), "- a\n- b");
    }

    #[test]
    fn tab_nests_under_the_previous_item_and_shift_tab_undoes_it() {
        let t = "- a\n- b";
        let e = shift_indent(t, r(5, 5), false).unwrap();
        let t2 = apply(t, &e);
        assert_eq!(t2, "- a\n  - b");
        let e = shift_indent(&t2, e.selection, true).unwrap();
        assert_eq!(apply(&t2, &e), t);
        let t = "1. a\n2. b";
        let e = shift_indent(t, r(6, 6), false).unwrap();
        assert_eq!(apply(t, &e), "1. a\n   2. b");
        assert!(shift_indent("plain", r(0, 0), false).is_none());
        assert!(shift_indent("- a", r(0, 0), true).is_none());
    }

    #[test]
    fn quotes_indent_with_markers() {
        let e = shift_indent("> q", r(0, 0), false).unwrap();
        assert_eq!(apply("> q", &e), "> > q");
    }

    #[test]
    fn checkbox_toggles_only_on_the_box() {
        let t = "- [ ] a";
        let e = toggle_task_at(t, 3).unwrap();
        assert_eq!(apply(t, &e), "- [x] a");
        assert_eq!(
            apply("- [x] a", &toggle_task_at("- [x] a", 2).unwrap()),
            "- [ ] a"
        );
        assert!(toggle_task_at(t, 7).is_none());
        assert!(toggle_task_at("- a", 1).is_none());
    }

    #[test]
    fn table_is_inserted_on_its_own_lines() {
        let t = "intro";
        let e = insert_table(t, r(5, 5), 2, 2).unwrap();
        assert_eq!(
            apply(t, &e),
            "intro\n\n| Column 1 | Column 2 |\n| --- | --- |\n|   |   |\n|   |   |\n"
        );
        assert_eq!(sel_text(t, &e), "Column 1");
    }

    #[test]
    fn unicode_offsets_are_utf16() {
        let t = "😀 hi";
        // "hi" is UTF-16 units 3..5.
        let e = toggle_inline(t, r(3, 5), InlineMark::Bold).unwrap();
        assert_eq!(apply(t, &e), "😀 **hi**");
        assert_eq!(e.selection, r(5, 7));
    }
}
