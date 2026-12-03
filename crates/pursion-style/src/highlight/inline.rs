//! Line-local inline scanner: emphasis, strong, strike, code spans, links,
//! wiki links, autolinks, bare URLs, backslash escapes and table pipes.
//!
//! Works on byte offsets inside one line (`[start, end)`); never looks past
//! the line. Emphasis follows the CommonMark delimiter-run algorithm
//! (left/right flanking, rule of three, `openers_bottom`), restricted to the
//! line. Link text is scanned as its own delimiter context, so emphasis never
//! crosses a link boundary.

use super::RawSpan;
use crate::span::SpanKind;

/// Upper bound on how far `<` or a wiki link looks for its closer, and on a
/// `[ref]` label. Keeps pathological lines linear.
const MAX_LINK_SCAN: usize = 2048;

/// Backtick run lengths tracked by the "no closer exists" cache.
const CODE_CACHE: usize = 31;

/// Scanning context.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Ctx {
    /// 0 at top level, 1 inside link text / image alt text. Links, images
    /// and wiki links are only recognised at depth 0.
    pub depth: u8,
    /// Grey unescaped `|` (the line is a table row).
    pub table: bool,
}

/// Scans `line[start..end]` and appends spans (byte offsets into `line`).
pub(super) fn scan(line: &str, start: usize, end: usize, ctx: Ctx, out: &mut Vec<RawSpan>) {
    let b = line.as_bytes();
    let mut delims: Vec<Delim> = Vec::new();
    let mut code = CodeSpans::default();
    let mut pairs: Option<Pairs> = None;
    let mut i = start;
    while i < end {
        match b[i] {
            b'\\' => {
                if is_escape(b, i, end) {
                    out.push((i, i + 1, SpanKind::Syntax));
                    i += 2;
                } else {
                    i += 1;
                }
            }
            b'`' => {
                let (n, close) = code.close(b, i, end);
                if let Some(c) = close {
                    out.push((i, i + n, SpanKind::Syntax));
                    out.push((i + n, c, SpanKind::InlineCode));
                    out.push((c, c + n, SpanKind::Syntax));
                    i = c + n;
                } else {
                    i += n;
                }
            }
            c @ (b'*' | b'_' | b'~') => {
                let n = run_len(b, i, end, c);
                delims.push(Delim::new(line, i, n, c));
                i += n;
            }
            b'!' if ctx.depth == 0 && i + 1 < end && b[i + 1] == b'[' => {
                let p = pairs.get_or_insert_with(|| Pairs::new(b, start, end));
                i = try_link(line, i + 1, end, true, ctx, p, out).unwrap_or(i + 1);
            }
            b'[' if ctx.depth == 0 => {
                let p = pairs.get_or_insert_with(|| Pairs::new(b, start, end));
                i = try_wiki(b, i, end, out)
                    .or_else(|| try_link(line, i, end, false, ctx, p, out))
                    .unwrap_or(i + 1);
            }
            b'<' => {
                i = try_color_tag(b, i, end, out)
                    .or_else(|| try_autolink(b, i, end, out))
                    .unwrap_or(i + 1);
            }
            b'h' => i = try_bare_url(b, i, start, end, out).unwrap_or(i + 1),
            b'|' if ctx.table => {
                out.push((i, i + 1, SpanKind::Syntax));
                i += 1;
            }
            _ => i += 1,
        }
    }
    process_emphasis(&mut delims, out);
}

use crate::format::{COLOR_CLOSE, COLOR_OPEN};

/// `<span style="color:#RRGGBB">` (content up to a `</span>` on this line is
/// `Colored`) or a stray `</span>`. Returns the index after the tag; the
/// content is scanned on by the caller so emphasis inside colour still works.
fn try_color_tag(b: &[u8], i: usize, end: usize, out: &mut Vec<RawSpan>) -> Option<usize> {
    let rest = &b[i..end];
    if rest.starts_with(COLOR_CLOSE.as_bytes()) {
        out.push((i, i + COLOR_CLOSE.len(), SpanKind::Syntax));
        return Some(i + COLOR_CLOSE.len());
    }
    let open = COLOR_OPEN.as_bytes();
    if !rest.starts_with(open) || rest.len() < open.len() + 8 {
        return None;
    }
    let hex = std::str::from_utf8(&rest[open.len()..open.len() + 6]).ok()?;
    if !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let rgb = u32::from_str_radix(hex, 16).ok()?;
    if &rest[open.len() + 6..open.len() + 8] != b"\">" {
        return None;
    }
    let content = i + open.len() + 8;
    let close = b[content..end]
        .windows(COLOR_CLOSE.len())
        .position(|w| w == COLOR_CLOSE.as_bytes())?
        + content;
    out.push((i, content, SpanKind::Syntax));
    out.push((content, close, SpanKind::Colored { rgb }));
    Some(content)
}

/// A backslash escape (`\` + ASCII punctuation) at `i`.
fn is_escape(b: &[u8], i: usize, end: usize) -> bool {
    i + 1 < end && b[i + 1].is_ascii_punctuation()
}

/// Length of the run of `c` starting at `i` (bounded by `end`).
fn run_len(b: &[u8], i: usize, end: usize, c: u8) -> usize {
    b[i..end].iter().take_while(|&&x| x == c).count()
}

/// Code span matching with a "no closer" cache: once a run of length `n`
/// has no closer after some position, none exists after any later one, so
/// lines full of unmatched backticks stay linear.
#[derive(Default)]
struct CodeSpans {
    no_closer: [bool; CODE_CACHE + 1],
}

impl CodeSpans {
    /// For the backtick run at `i`: its length and the start of the
    /// matching closing run, if any.
    fn close(&mut self, b: &[u8], i: usize, end: usize) -> (usize, Option<usize>) {
        let n = run_len(b, i, end, b'`');
        if n <= CODE_CACHE && self.no_closer[n] {
            return (n, None);
        }
        let mut j = i + n;
        while j < end {
            if b[j] == b'`' {
                let m = run_len(b, j, end, b'`');
                if m == n {
                    return (n, Some(j));
                }
                j += m;
            } else {
                j += 1;
            }
        }
        if n <= CODE_CACHE {
            self.no_closer[n] = true;
        }
        (n, None)
    }
}

/// Matching `[`/`]` and `(`/`)` pairs of one scan context, computed in a
/// single stack pass (so a line of a million `[` is linear, not quadratic).
/// Brackets skip escapes and code spans; parens skip escapes only.
struct Pairs {
    brackets: Vec<(usize, usize)>,
    parens: Vec<(usize, usize)>,
}

impl Pairs {
    fn new(b: &[u8], start: usize, end: usize) -> Self {
        Self {
            brackets: match_pairs(b, start, end, b'[', b']', true),
            parens: match_pairs(b, start, end, b'(', b')', false),
        }
    }

    fn lookup(pairs: &[(usize, usize)], open: usize) -> Option<usize> {
        pairs
            .binary_search_by_key(&open, |p| p.0)
            .ok()
            .map(|i| pairs[i].1)
    }
}

/// `[[target]]` or `[[target|alias]]`. Returns the index after `]]`.
fn try_wiki(b: &[u8], i: usize, end: usize, out: &mut Vec<RawSpan>) -> Option<usize> {
    if i + 1 >= end || b[i + 1] != b'[' {
        return None;
    }
    let inner = i + 2;
    let limit = end.min(inner + MAX_LINK_SCAN);
    let mut pipe = None;
    let mut close = None;
    for j in inner..limit {
        match b[j] {
            b']' if j + 1 < end && b[j + 1] == b']' => {
                close = Some(j);
                break;
            }
            b'[' | b']' => return None,
            b'|' if pipe.is_none() => pipe = Some(j),
            _ => {}
        }
    }
    let j = close.filter(|&j| j > inner)?;
    out.push((i, inner, SpanKind::Syntax));
    match pipe {
        Some(p) => {
            out.push((inner, p, SpanKind::LinkUrl));
            out.push((p, p + 1, SpanKind::Syntax));
            out.push((p + 1, j, SpanKind::LinkText));
        }
        None => out.push((inner, j, SpanKind::LinkText)),
    }
    out.push((j, j + 2, SpanKind::Syntax));
    Some(j + 2)
}

/// Inline link `[text](dest "title")`, full/collapsed reference
/// `[text][ref]`, or the image forms when `image` (then `lb - 1` is `!`).
/// Returns the index after the construct.
fn try_link(
    line: &str,
    lb: usize,
    end: usize,
    image: bool,
    ctx: Ctx,
    pairs: &Pairs,
    out: &mut Vec<RawSpan>,
) -> Option<usize> {
    let b = line.as_bytes();
    let close = Pairs::lookup(&pairs.brackets, lb)?;
    let after = close + 1;
    let (dest_open, dest_close) = if after < end && b[after] == b'(' {
        (after, Pairs::lookup(&pairs.parens, after)?)
    } else if after < end && b[after] == b'[' {
        let limit = end.min(after + 1 + MAX_LINK_SCAN);
        let rb = (after + 1..limit).find(|&j| matches!(b[j], b'[' | b']'))?;
        if b[rb] != b']' {
            return None;
        }
        (after, rb)
    } else {
        return None;
    };
    let open_start = if image { lb - 1 } else { lb };
    let inner_ctx = Ctx {
        depth: ctx.depth + 1,
        ..ctx
    };
    out.push((open_start, lb + 1, SpanKind::Syntax));
    out.push((lb + 1, close, SpanKind::LinkText));
    scan(line, lb + 1, close, inner_ctx, out);
    out.push((close, dest_open + 1, SpanKind::Syntax));
    out.push((dest_open + 1, dest_close, SpanKind::LinkUrl));
    out.push((dest_close, dest_close + 1, SpanKind::Syntax));
    Some(dest_close + 1)
}

/// Stack-matches `open`/`close` bytes in `[start, end)`, skipping backslash
/// escapes and (with `skip_code`) code spans. Result sorted by open index.
fn match_pairs(
    b: &[u8],
    start: usize,
    end: usize,
    open: u8,
    close: u8,
    skip_code: bool,
) -> Vec<(usize, usize)> {
    let mut code = CodeSpans::default();
    let mut stack = Vec::new();
    let mut pairs = Vec::new();
    let mut j = start;
    while j < end {
        let c = b[j];
        if c == b'\\' && is_escape(b, j, end) {
            j += 2;
        } else if c == b'`' && skip_code {
            let (n, closing) = code.close(b, j, end);
            j = closing.map_or(j + n, |c| c + n);
        } else {
            if c == open {
                stack.push(j);
            } else if c == close {
                if let Some(o) = stack.pop() {
                    pairs.push((o, j));
                }
            }
            j += 1;
        }
    }
    pairs.sort_unstable();
    pairs
}

/// `<scheme:…>` or `<user@host>` autolinks.
fn try_autolink(b: &[u8], i: usize, end: usize, out: &mut Vec<RawSpan>) -> Option<usize> {
    let limit = end.min(i + 1 + MAX_LINK_SCAN);
    let s = i + 1;
    // URI autolink: scheme of 2..=32 chars, then ':'.
    let mut j = s;
    if j < limit && b[j].is_ascii_alphabetic() {
        while j < limit && (b[j].is_ascii_alphanumeric() || matches!(b[j], b'+' | b'.' | b'-')) {
            j += 1;
        }
        let scheme = j - s;
        if (2..=32).contains(&scheme) && j < limit && b[j] == b':' {
            while j < limit && b[j] > b' ' && b[j] != b'<' && b[j] != b'>' {
                j += 1;
            }
            if j < limit && b[j] == b'>' {
                return Some(push_autolink(i, j, out));
            }
            return None;
        }
    }
    // Email autolink.
    let is_local = |c: u8| c.is_ascii_alphanumeric() || b".!#$%&'*+/=?^_`{|}~-".contains(&c);
    let mut j = s;
    while j < limit && is_local(b[j]) {
        j += 1;
    }
    if j == s || j >= limit || b[j] != b'@' {
        return None;
    }
    j += 1;
    let host = j;
    while j < limit && (b[j].is_ascii_alphanumeric() || matches!(b[j], b'.' | b'-')) {
        j += 1;
    }
    if j > host && j < limit && b[j] == b'>' {
        return Some(push_autolink(i, j, out));
    }
    None
}

fn push_autolink(lt: usize, gt: usize, out: &mut Vec<RawSpan>) -> usize {
    out.push((lt, lt + 1, SpanKind::Syntax));
    out.push((lt + 1, gt, SpanKind::LinkUrl));
    out.push((gt, gt + 1, SpanKind::Syntax));
    gt + 1
}

/// Bare `http://` / `https://` URL (GFM autolink extension, simplified).
fn try_bare_url(
    b: &[u8],
    i: usize,
    start: usize,
    end: usize,
    out: &mut Vec<RawSpan>,
) -> Option<usize> {
    if i > start && b[i - 1].is_ascii_alphanumeric() {
        return None;
    }
    let rest = &b[i..end];
    let scheme = if rest.starts_with(b"https://") {
        8
    } else if rest.starts_with(b"http://") {
        7
    } else {
        return None;
    };
    let mut j = i + scheme;
    while j < end && !b[j].is_ascii_whitespace() && b[j] != b'<' {
        j += 1;
    }
    // Trim trailing punctuation and unbalanced closing parens. All trimmed
    // bytes are ASCII, so `j` stays on a char boundary.
    loop {
        if j <= i + scheme {
            return None;
        }
        let last = b[j - 1];
        if b"?!.,:;*_~'\"".contains(&last) {
            j -= 1;
        } else if last == b')' {
            let url = &b[i..j];
            let opens = url.iter().filter(|&&c| c == b'(').count();
            let closes = url.iter().filter(|&&c| c == b')').count();
            if closes > opens {
                j -= 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    out.push((i, j, SpanKind::LinkUrl));
    Some(j)
}

/// One `*`, `_` or `~` delimiter run.
#[derive(Debug, Clone, Copy)]
struct Delim {
    ch: u8,
    pos: usize,
    /// Original run length (for the rule of three).
    orig: usize,
    /// Remaining unmatched characters. Openers lose characters from their
    /// right end, closers from their left end.
    count: usize,
    can_open: bool,
    can_close: bool,
}

impl Delim {
    fn new(line: &str, pos: usize, n: usize, ch: u8) -> Self {
        let before = line[..pos].chars().next_back().unwrap_or(' ');
        let after = line[pos + n..].chars().next().unwrap_or(' ');
        let (bw, bp) = (before.is_whitespace(), is_punct(before));
        let (aw, ap) = (after.is_whitespace(), is_punct(after));
        let left = !aw && (!ap || bw || bp);
        let right = !bw && (!bp || aw || ap);
        let (can_open, can_close) = if ch == b'_' {
            (left && (!right || bp), right && (!left || ap))
        } else {
            (left, right)
        };
        Self {
            ch,
            pos,
            orig: n,
            count: n,
            can_open,
            can_close,
        }
    }
}

/// Unicode punctuation or symbol (approximation of the CommonMark definition).
fn is_punct(c: char) -> bool {
    c.is_ascii_punctuation() || (!c.is_alphanumeric() && !c.is_whitespace() && !c.is_control())
}

/// CommonMark "process emphasis", line-local.
fn process_emphasis(d: &mut [Delim], out: &mut Vec<RawSpan>) {
    let n = d.len();
    if n < 2 {
        return;
    }
    // prev[i]: previous delimiter still on the stack (None = bottom).
    let mut prev: Vec<Option<usize>> = (0..n).map(|i| i.checked_sub(1)).collect();
    // openers_bottom keyed by (char, closer can_open, closer orig % 3):
    // openers at index < bottom[key] were already ruled out.
    let mut bottom = [0usize; 18];
    for ci in 0..n {
        if !d[ci].can_close {
            continue;
        }
        let key = key_of(&d[ci]);
        while d[ci].count > 0 {
            let lo = bottom[key];
            let mut cand = prev[ci];
            let mut found = None;
            while let Some(oi) = cand {
                if oi < lo {
                    break;
                }
                if matches(&d[oi], &d[ci]) {
                    found = Some(oi);
                    break;
                }
                cand = prev[oi];
            }
            let Some(oi) = found else {
                bottom[key] = ci;
                break;
            };
            let (o, c) = (d[oi], d[ci]);
            let used = if c.ch == b'~' {
                c.count
            } else if o.count >= 2 && c.count >= 2 {
                2
            } else {
                1
            };
            let o_end = o.pos + o.count;
            let c_start = c.pos + (c.orig - c.count);
            let kind = match (c.ch, used) {
                (b'~', _) => SpanKind::Strikethrough,
                (_, 1) => SpanKind::Emphasis,
                _ => SpanKind::Strong,
            };
            out.push((o_end - used, o_end, SpanKind::Syntax));
            out.push((o_end, c_start, kind));
            out.push((c_start, c_start + used, SpanKind::Syntax));
            d[oi].count -= used;
            d[ci].count -= used;
            // Delimiters between opener and closer can no longer match.
            prev[ci] = Some(oi);
            if d[oi].count == 0 {
                prev[ci] = prev[oi];
            }
        }
    }
}

fn key_of(c: &Delim) -> usize {
    let ch = match c.ch {
        b'*' => 0,
        b'_' => 1,
        _ => 2,
    };
    ch * 6 + usize::from(c.can_open) * 3 + c.orig % 3
}

/// Can `o` open for closer `c`?
fn matches(o: &Delim, c: &Delim) -> bool {
    if o.ch != c.ch || !o.can_open || o.count == 0 {
        return false;
    }
    if c.ch == b'~' {
        // GFM: strikethrough needs runs of equal length, 1 or 2.
        return o.orig == c.orig && o.orig <= 2 && o.count == o.orig && c.count == c.orig;
    }
    // Rule of three.
    if (o.can_close || c.can_open)
        && (o.orig + c.orig) % 3 == 0
        && !(o.orig % 3 == 0 && c.orig % 3 == 0)
    {
        return false;
    }
    true
}
