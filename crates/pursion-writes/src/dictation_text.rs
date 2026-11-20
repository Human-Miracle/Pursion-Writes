//! Turns recognized speech segments into text for the editor (pure Rust, no
//! AppKit).
//!
//! The dictation controller hands every FINAL recognized segment to
//! [`process_segment`] together with the text just before the caret; the
//! returned string is inserted at the caret. This module decides spacing and
//! capitalisation, removes filler words, and turns spoken punctuation and
//! Markdown commands ("comma", "new paragraph", "heading one", "bold ... end
//! bold") into characters.
//!
//! English is the first-class language. Text that is not clearly English is
//! passed through: a segment containing any non-ASCII letter (French accents,
//! kana, Hangul, ...) skips command parsing and filler removal, and no space
//! is ever inserted next to Chinese/Japanese/Thai text. Callers dictating in
//! another language should also set both options to `false`, because words
//! like German "um" are real words.
//!
//! Spoken forms (case-insensitive, whole words) when `spoken_markdown`:
//!
//! | Say | Inserts |
//! |---|---|
//! | comma, period / full stop, question mark, exclamation mark / point, colon, semicolon | `,` `.` `?` `!` `:` `;` attached to the previous word |
//! | dash | an em dash `—` with no spaces around it |
//! | open quote / close quote (also end quote, unquote) | a straight `"` attached to the quoted text |
//! | new line / new paragraph | `\n` / `\n\n` |
//! | heading one/two/three `<text>` (segment start) | `# ` `## ` `### ` on a new line |
//! | bullet `<text>` (segment start), new bullet | `- ` on a new line |
//! | numbered item | `N. ` on a new line, continuing a list above the caret |
//! | bold `<text>` end bold | `**text**` (only when "end bold" follows) |
//! | italic `<text>` end italic | `*text*` (only when "end italic" follows) |

/// Which clean-ups [`process_segment`] applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceOptions {
    /// Drop standalone "um", "uh", "erm", "uhm", "hmm" (and stretched forms
    /// such as "ummm").
    pub remove_fillers: bool,
    /// Interpret spoken punctuation and Markdown commands.
    pub spoken_markdown: bool,
}

impl Default for VoiceOptions {
    fn default() -> Self {
        Self {
            remove_fillers: true,
            spoken_markdown: true,
        }
    }
}

/// Turn one FINAL recognized segment into the text to insert at the caret.
///
/// `before` is up to ~200 chars of document text immediately before the
/// caret (used for spacing and capitalisation decisions). Returns an empty
/// string when nothing should be inserted. Never starts with whitespace when
/// `before` ends with a newline.
pub fn process_segment(before: &str, raw: &str, opts: &VoiceOptions) -> String {
    let ctx = Ctx::new(before);
    // Non-ASCII letters: probably not English, so do not interpret anything.
    let english_like = !raw.chars().any(|c| c.is_alphabetic() && !c.is_ascii());
    let fillers = opts.remove_fillers && english_like;
    let spoken = opts.spoken_markdown && english_like;

    let toks = tokenize(raw, fillers);
    if toks.is_empty() {
        return String::new();
    }
    let mut items = if spoken {
        parse_commands(&toks)
    } else {
        toks.iter().map(|t| Item::Word(t.text.clone())).collect()
    };
    merge_breaks(&mut items);

    // A recognizer capitalises the first word of every segment. Undo that
    // for common words when the caret is mid-sentence.
    if !ctx.sentence_start {
        if let Some(Item::Word(w)) = items.first_mut() {
            if let Some(lower) = lowercase_common_word(w) {
                *w = lower;
            }
        }
    }

    let first_needs_space = matches!(items.first(), Some(Item::Word(_) | Item::Open(_)));
    let mut out = render(&items, &ctx);
    if out.is_empty() {
        return out;
    }

    if first_needs_space
        && !ctx.empty
        && !ctx.ends_ws
        && !ctx.opening
        && !out.starts_with(char::is_whitespace)
    {
        let cjk_next = out.chars().next().is_some_and(is_unspaced_script);
        let cjk_prev = ctx.last_char.is_some_and(is_unspaced_script);
        if !cjk_next && !cjk_prev {
            out.insert(0, ' ');
        }
    }
    if ctx.ends_newline {
        out = out.trim_start().to_owned();
    }
    out
}

// ---------------------------------------------------------------------------
// Context from the text before the caret
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct Ctx {
    empty: bool,
    last_char: Option<char>,
    ends_ws: bool,
    ends_newline: bool,
    /// The caret is at the start of a line (possibly after indentation).
    at_line_start: bool,
    /// Number of `\n` in the trailing whitespace run.
    nl_run: usize,
    /// The caret follows an opening bracket/quote (no space wanted).
    opening: bool,
    /// The next word starts a sentence.
    sentence_start: bool,
    /// Number of the last numbered list item above the caret, if any.
    last_num: Option<u32>,
}

/// Only the tail of `before` matters; avoids scanning huge strings.
const CONTEXT_CHARS: usize = 400;

impl Ctx {
    fn new(before: &str) -> Self {
        let before = tail_chars(before, CONTEXT_CHARS);
        let last_char = before.chars().next_back();
        let ends_ws = last_char.is_some_and(char::is_whitespace);
        let ends_newline = before.ends_with('\n');
        let trimmed = before.trim_end();
        let trailing_ws = &before[trimmed.len()..];
        let nl_run = trailing_ws.matches('\n').count();
        let at_line_start = before.is_empty() || nl_run > 0;

        let opening = match last_char {
            Some('(' | '[' | '{' | '“' | '‘' | '«' | '¿' | '¡' | '—') => true,
            Some('"' | '\'') => match before.chars().rev().nth(1) {
                None => true,
                Some(prev) => prev.is_whitespace() || matches!(prev, '(' | '[' | '{' | '—'),
            },
            _ => false,
        };

        let last_line = trimmed.rsplit('\n').next().unwrap_or("");
        let sentence_start = before.is_empty()
            || at_line_start
            || is_block_marker(last_line)
            || ends_sentence(trimmed);

        let last_num = before
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .and_then(numbered_line_number);

        Self {
            empty: before.is_empty(),
            last_char,
            ends_ws,
            ends_newline,
            at_line_start,
            nl_run,
            opening,
            sentence_start,
            last_num,
        }
    }
}

fn tail_chars(s: &str, n: usize) -> &str {
    match s.char_indices().rev().nth(n.saturating_sub(1)) {
        Some((idx, _)) if s.chars().count() > n => &s[idx..],
        _ => s,
    }
}

/// True when `t` (already right-trimmed) ends a sentence: `.`, `!` or `?`,
/// optionally followed by closing quotes/brackets/emphasis, but not an
/// ellipsis.
fn ends_sentence(t: &str) -> bool {
    let t = t.trim_end_matches(['"', '\'', ')', ']', '}', '”', '’', '»', '*', '_']);
    if t.ends_with("...") || t.ends_with('…') {
        return false;
    }
    t.ends_with(['.', '!', '?'])
}

/// A line that holds only a heading, list, task or quote marker.
fn is_block_marker(line: &str) -> bool {
    let mut s = line.trim();
    let mut quoted = false;
    while let Some(rest) = s.strip_prefix('>') {
        s = rest.trim_start();
        quoted = true;
    }
    if s.is_empty() {
        return quoted;
    }
    if s.len() <= 6 && s.chars().all(|c| c == '#') {
        return true;
    }
    if let Some(rest) = s.strip_prefix(['-', '*', '+']) {
        let rest = rest.trim();
        return rest.is_empty() || matches!(rest, "[ ]" | "[x]" | "[X]");
    }
    let digits = s.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && digits <= 9 && matches!(&s[digits..], "." | ")")
}

/// `N. text` (or `N.`) -> `Some(N)`.
fn numbered_line_number(line: &str) -> Option<u32> {
    let s = line.trim_start();
    let digits = s.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 || digits > 3 {
        return None;
    }
    let rest = &s[digits..];
    let after = rest.strip_prefix('.')?;
    if !(after.is_empty() || after.starts_with(' ')) {
        return None;
    }
    s[..digits].parse().ok()
}

/// Scripts written without spaces between words.
fn is_unspaced_script(c: char) -> bool {
    matches!(c as u32,
        0x0E00..=0x0E7F      // Thai
        | 0x3000..=0x303F    // CJK punctuation
        | 0x3040..=0x30FF    // Hiragana, Katakana
        | 0x3400..=0x4DBF    // CJK extension A
        | 0x4E00..=0x9FFF    // CJK ideographs
        | 0xF900..=0xFAFF    // CJK compatibility ideographs
        | 0xFF00..=0xFFEF    // Fullwidth forms
        | 0x20000..=0x2FFFF  // CJK extensions B+
    )
}

// ---------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------

const EDGE_PUNCT: &[char] = &[',', '.', ';', ':', '!', '?', '…'];

#[derive(Debug, Clone)]
struct Tok {
    /// The token exactly as recognized.
    text: String,
    /// Lowercased text without edge punctuation (for matching).
    core: String,
    /// Edge punctuation after the core (e.g. `,` or `?!`).
    trail: String,
}

impl Tok {
    fn new(text: String) -> Self {
        let body = text.trim_end_matches(EDGE_PUNCT);
        let trail = text[body.len()..].to_owned();
        let core = body.trim_start_matches(EDGE_PUNCT).to_lowercase();
        Self { text, core, trail }
    }
}

fn is_lone_punct(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| EDGE_PUNCT.contains(&c))
}

/// Split on whitespace and (optionally) drop fillers.
fn tokenize(raw: &str, remove_fillers: bool) -> Vec<Tok> {
    let mut kept: Vec<Tok> = Vec::new();
    let mut after_filler = false;
    for word in raw.split_whitespace() {
        let tok = Tok::new(word.to_owned());
        if remove_fillers && is_filler(&tok.core) {
            // Keep sentence-ending punctuation the filler carried.
            if let Some(end) = tok.trail.chars().find(|c| matches!(c, '.' | '!' | '?')) {
                if let Some(prev) = kept.last_mut() {
                    if !prev.text.ends_with(EDGE_PUNCT) {
                        let mut text = std::mem::take(&mut prev.text);
                        text.push(end);
                        *prev = Tok::new(text);
                    }
                }
            }
            after_filler = true;
            continue;
        }
        // "hello um ," -> "hello,": a stray punctuation token that the
        // removal left behind sticks to the previous word.
        if after_filler && is_lone_punct(&tok.text) {
            if let Some(prev) = kept.last_mut() {
                if !prev.text.ends_with(EDGE_PUNCT) {
                    let mut text = std::mem::take(&mut prev.text);
                    text.push_str(&tok.text);
                    *prev = Tok::new(text);
                }
                after_filler = false;
                continue;
            }
        }
        after_filler = false;
        kept.push(tok);
    }
    kept
}

/// Standalone hesitation sounds; stretched spellings ("ummm", "hmmm") count.
fn is_filler(core: &str) -> bool {
    if core.is_empty() || !core.is_ascii() || !core.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    let mut squeezed = String::with_capacity(core.len());
    for c in core.chars() {
        if !squeezed.ends_with(c) {
            squeezed.push(c);
        }
    }
    matches!(squeezed.as_str(), "um" | "uh" | "uhm" | "erm" | "hm")
}

// ---------------------------------------------------------------------------
// Command parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Prefix {
    Heading(usize),
    Bullet,
    Numbered,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    Word(String),
    /// Punctuation attached to the previous word.
    Punct(String),
    Dash,
    /// 1 = new line, 2 = new paragraph.
    Break(usize),
    /// Attaches to the following word (opening quote, `**`, `*`).
    Open(&'static str),
    /// Attaches to the preceding word.
    Close(&'static str),
    /// Block marker that starts its own line.
    Prefix(Prefix),
}

fn parse_commands(toks: &[Tok]) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::new();
    let mut bold_open = false;
    let mut italic_open = false;
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        let next = toks.get(i + 1);
        // Block commands are recognised at the segment start or right after
        // a spoken line/paragraph break.
        let at_block_start = matches!(items.last(), None | Some(Item::Break(_)));
        // Two-word commands: the first word may not carry punctuation.
        if let Some(n) = next.filter(|_| t.trail.is_empty() && !t.core.is_empty()) {
            let handled = match (t.core.as_str(), n.core.as_str()) {
                ("new", "line") => {
                    items.push(Item::Break(1));
                    true
                }
                ("new", "paragraph") => {
                    items.push(Item::Break(2));
                    true
                }
                ("full", "stop") => {
                    items.push(Item::Punct(".".into()));
                    true
                }
                ("question", "mark") => {
                    items.push(Item::Punct("?".into()));
                    true
                }
                ("exclamation", "mark" | "point") => {
                    items.push(Item::Punct("!".into()));
                    true
                }
                ("open", "quote") => {
                    items.push(Item::Open("\""));
                    true
                }
                ("close" | "end", "quote") => {
                    items.push(Item::Close("\""));
                    push_trailing(&mut items, &n.trail);
                    true
                }
                ("new", "bullet") => {
                    items.push(Item::Prefix(Prefix::Bullet));
                    true
                }
                ("numbered", "item") => {
                    items.push(Item::Prefix(Prefix::Numbered));
                    true
                }
                ("end", "bold") if bold_open => {
                    bold_open = false;
                    items.push(Item::Close("**"));
                    push_trailing(&mut items, &n.trail);
                    true
                }
                ("end", "italic") if italic_open => {
                    italic_open = false;
                    items.push(Item::Close("*"));
                    push_trailing(&mut items, &n.trail);
                    true
                }
                ("heading", level @ ("one" | "1" | "two" | "2" | "three" | "3"))
                    if at_block_start =>
                {
                    let depth = match level {
                        "one" | "1" => 1,
                        "two" | "2" => 2,
                        _ => 3,
                    };
                    items.push(Item::Prefix(Prefix::Heading(depth)));
                    true
                }
                _ => false,
            };
            if handled {
                i += 2;
                continue;
            }
        }

        // One-word commands (trailing punctuation from the recognizer is
        // dropped so "comma." does not double up).
        if !t.core.is_empty() {
            let single = match t.core.as_str() {
                "comma" => Some(Item::Punct(",".into())),
                "period" => Some(Item::Punct(".".into())),
                "colon" => Some(Item::Punct(":".into())),
                "semicolon" => Some(Item::Punct(";".into())),
                "dash" => Some(Item::Dash),
                "unquote" => Some(Item::Close("\"")),
                "bullet"
                    if at_block_start
                        && !matches!(next.map(|n| n.core.as_str()), Some("point" | "points")) =>
                {
                    Some(Item::Prefix(Prefix::Bullet))
                }
                "bold" if !bold_open && has_closer(&toks[i + 1..], "bold") => {
                    bold_open = true;
                    Some(Item::Open("**"))
                }
                "italic" if !italic_open && has_closer(&toks[i + 1..], "italic") => {
                    italic_open = true;
                    Some(Item::Open("*"))
                }
                _ => None,
            };
            if let Some(item) = single {
                if matches!(item, Item::Close(_)) {
                    items.push(item);
                    push_trailing(&mut items, &t.trail);
                } else {
                    items.push(item);
                }
                i += 1;
                continue;
            }
        }

        items.push(Item::Word(t.text.clone()));
        i += 1;
    }
    items
}

/// Re-emit punctuation the recognizer glued to a closing command
/// ("end bold." -> `**` then `.`).
fn push_trailing(items: &mut Vec<Item>, trail: &str) {
    if !trail.is_empty() {
        items.push(Item::Punct(trail.to_owned()));
    }
}

/// Is there an "end <kind>" pair after at least one content token?
fn has_closer(rest: &[Tok], kind: &str) -> bool {
    rest.windows(2).enumerate().any(|(idx, w)| {
        idx >= 1 && w[0].core == "end" && w[0].trail.is_empty() && w[1].core == kind
    })
}

/// Adjacent breaks add up (capped at a blank line).
fn merge_breaks(items: &mut Vec<Item>) {
    let mut merged: Vec<Item> = Vec::with_capacity(items.len());
    for item in items.drain(..) {
        if let (Item::Break(n), Some(Item::Break(prev))) = (&item, merged.last_mut()) {
            *prev = (*prev + n).min(2);
            continue;
        }
        merged.push(item);
    }
    *items = merged;
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn render(items: &[Item], ctx: &Ctx) -> String {
    let mut out = String::new();
    let mut need_space = false;
    let mut cap_next = ctx.sentence_start;
    let mut num = ctx.last_num;

    for item in items {
        match item {
            Item::Word(w) => {
                if need_space {
                    out.push(' ');
                }
                if cap_next {
                    out.push_str(&capitalize_first(w));
                } else {
                    out.push_str(w);
                }
                need_space = true;
                cap_next = false;
            }
            Item::Punct(p) => {
                push_punct(&mut out, p, ctx);
                need_space = true;
                if p.ends_with(['.', '!', '?']) {
                    cap_next = true;
                }
            }
            Item::Dash => {
                out.push('—');
                need_space = false;
            }
            Item::Break(n) => {
                trim_trailing_blanks(&mut out);
                let existing = if out.is_empty() {
                    ctx.nl_run
                } else {
                    out.chars().rev().take_while(|&c| c == '\n').count()
                };
                out.push_str(&"\n".repeat(n.saturating_sub(existing)));
                need_space = false;
                cap_next = true;
            }
            Item::Open(s) => {
                if need_space {
                    out.push(' ');
                }
                out.push_str(s);
                need_space = false;
            }
            Item::Close(s) => {
                out.push_str(s);
                need_space = true;
            }
            Item::Prefix(kind) => {
                let at_line_start = if out.is_empty() {
                    ctx.at_line_start
                } else {
                    out.ends_with('\n')
                };
                if !at_line_start {
                    trim_trailing_blanks(&mut out);
                    out.push('\n');
                }
                match kind {
                    Prefix::Heading(depth) => {
                        out.push_str(&"#".repeat(*depth));
                        out.push(' ');
                    }
                    Prefix::Bullet => out.push_str("- "),
                    Prefix::Numbered => {
                        let n = num.map_or(1, |n| n.saturating_add(1));
                        num = Some(n);
                        out.push_str(&format!("{n}. "));
                    }
                }
                need_space = false;
                cap_next = true;
            }
        }
    }
    out
}

fn trim_trailing_blanks(out: &mut String) {
    let len = out.trim_end_matches([' ', '\t']).len();
    out.truncate(len);
}

/// Append `p`, avoiding the doubled punctuation that happens when the
/// recognizer already inserted it ("hello," + "comma").
fn push_punct(out: &mut String, p: &str, ctx: &Ctx) {
    const MARKS: &[char] = &[',', '.', ';', ':', '!', '?'];
    let mut chars = p.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if MARKS.contains(&c) {
            let prev = out.chars().next_back().or(ctx.last_char);
            if prev == Some(c) {
                return;
            }
            // Replace a different single mark ("hello. comma" -> "hello,"),
            // but never touch an ellipsis or text from before the caret.
            let mut rev = out.chars().rev();
            if rev.next().is_some_and(|m| MARKS.contains(&m))
                && !rev.next().is_some_and(|m| MARKS.contains(&m))
            {
                out.pop();
            }
        }
    }
    out.push_str(p);
}

/// Uppercase the first letter of a word unless that would damage it
/// (mixed case like "iPhone", URLs, e-mail, digits first).
fn capitalize_first(w: &str) -> String {
    if w.contains("://") || w.contains('@') || w.chars().any(char::is_uppercase) {
        return w.to_owned();
    }
    let Some((idx, c)) = w.char_indices().find(|(_, c)| c.is_alphanumeric()) else {
        return w.to_owned();
    };
    if !c.is_alphabetic() {
        return w.to_owned();
    }
    let mut s = String::with_capacity(w.len() + 1);
    s.push_str(&w[..idx]);
    s.extend(c.to_uppercase());
    s.push_str(&w[idx + c.len_utf8()..]);
    s
}

/// Common function words a recognizer capitalises only because they start a
/// segment.
const COMMON_WORDS: &[&str] = &[
    "the", "a", "an", "and", "but", "or", "so", "then", "this", "that", "these", "those", "it",
    "its", "we", "you", "they", "he", "she", "is", "are", "was", "were", "be", "to", "of", "in",
    "on", "for", "with", "as", "at", "by", "if", "when", "because", "my", "our", "your", "his",
    "her", "their", "there", "here", "what", "which", "who", "how", "why", "not", "do", "does",
    "did", "have", "has", "had", "will", "would", "can", "could", "should", "from", "about",
    "just", "also", "very", "than", "while", "where", "yet", "nor", "after", "before", "into",
    "all", "some", "no", "now", "well", "maybe", "perhaps",
];

/// `Some(lowercased)` when `w` is a capitalised common word.
fn lowercase_common_word(w: &str) -> Option<String> {
    let mut chars = w.chars();
    let first = chars.next()?;
    if !first.is_uppercase() {
        return None;
    }
    let rest: String = chars.collect();
    if rest.chars().any(char::is_uppercase) {
        return None;
    }
    let core = w.trim_matches(EDGE_PUNCT).to_lowercase();
    if COMMON_WORDS.contains(&core.as_str()) {
        let mut s: String = first.to_lowercase().collect();
        s.push_str(&rest);
        Some(s)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full() -> VoiceOptions {
        VoiceOptions::default()
    }

    fn plain() -> VoiceOptions {
        VoiceOptions {
            remove_fillers: false,
            spoken_markdown: false,
        }
    }

    fn fillers_only() -> VoiceOptions {
        VoiceOptions {
            remove_fillers: true,
            spoken_markdown: false,
        }
    }

    fn markdown_only() -> VoiceOptions {
        VoiceOptions {
            remove_fillers: false,
            spoken_markdown: true,
        }
    }

    /// (name, before, raw, expected)
    type Case = (&'static str, &'static str, &'static str, &'static str);

    fn run(cases: &[Case], opts: &VoiceOptions) {
        for (name, before, raw, expected) in cases {
            let got = process_segment(before, raw, opts);
            assert_eq!(
                &got, expected,
                "case {name:?}: before={before:?} raw={raw:?}"
            );
        }
    }

    #[test]
    fn default_options_enable_everything() {
        let o = VoiceOptions::default();
        assert!(o.remove_fillers);
        assert!(o.spoken_markdown);
    }

    #[test]
    fn spacing_table() {
        run(
            &[
                ("empty doc", "", "hello world", "Hello world"),
                ("after word", "Hello", "world", " world"),
                ("after space", "Hello ", "world", "world"),
                ("after newline", "Hello\n", "world", "World"),
                ("after blank line", "Hello\n\n", "world", "World"),
                ("after tab", "Hello\t", "world", "world"),
                ("after open paren", "see (", "the docs", "the docs"),
                ("after open bracket", "a [", "link", "link"),
                ("after open quote", "He said \"", "stop", "stop"),
                ("after curly open quote", "He said “", "stop", "stop"),
                (
                    "after closing quote needs space",
                    "He said \"stop\"",
                    "and left",
                    " and left",
                ),
                ("after apostrophe plural", "the dogs'", "bowls", " bowls"),
                ("after comma", "Hello,", "world", " world"),
                ("after em dash tight", "Wait—", "what", "what"),
                ("trims segment whitespace", "Hello", "   world  ", " world"),
                (
                    "collapses inner whitespace",
                    "Hello",
                    "big    wide\tworld",
                    " big wide world",
                ),
                ("empty raw", "Hello", "", ""),
                ("whitespace raw", "Hello", "   \n\t ", ""),
                ("empty both", "", "", ""),
            ],
            &plain(),
        );
    }

    #[test]
    fn capitalisation_table() {
        run(
            &[
                ("start of doc", "", "this is it", "This is it"),
                ("after period space", "Done. ", "next thing", "Next thing"),
                (
                    "after period no space",
                    "Done.",
                    "next thing",
                    " Next thing",
                ),
                ("after question", "Why? ", "because", "Because"),
                ("after exclamation", "Wow! ", "nice", "Nice"),
                (
                    "after period then quote",
                    "He said \"go.\" ",
                    "then",
                    "Then",
                ),
                ("after period in parens", "(done.) ", "then", "Then"),
                ("after blank line", "A\n\n", "next", "Next"),
                ("after single newline", "A\n", "next", "Next"),
                ("after heading marker", "# ", "title here", "Title here"),
                ("after h2 marker no space", "##", "title", " Title"),
                ("after bullet marker", "- ", "item", "Item"),
                ("after star bullet", "* ", "item", "Item"),
                ("after numbered marker", "1. ", "item", "Item"),
                ("after task marker", "- [ ] ", "buy milk", "Buy milk"),
                ("after quote marker", "> ", "quoted", "Quoted"),
                ("after indented bullet", "  - ", "nested", "Nested"),
                (
                    "mid sentence keeps lower",
                    "I went to the",
                    "store",
                    " store",
                ),
                (
                    "mid sentence lowercases The",
                    "I like",
                    "The cat",
                    " the cat",
                ),
                (
                    "mid sentence lowercases And",
                    "I came,",
                    "And I saw",
                    " and I saw",
                ),
                ("mid sentence keeps I", "and then", "I left", " I left"),
                (
                    "mid sentence keeps I'm",
                    "and then",
                    "I'm here",
                    " I'm here",
                ),
                (
                    "mid sentence keeps proper noun",
                    "I met",
                    "Alice today",
                    " Alice today",
                ),
                (
                    "mid sentence keeps unknown word",
                    "so",
                    "Tomorrow we go",
                    " Tomorrow we go",
                ),
                (
                    "ellipsis is not sentence end",
                    "Well...",
                    "and then",
                    " and then",
                ),
                (
                    "unicode ellipsis not sentence end",
                    "Well…",
                    "And then",
                    " and then",
                ),
                (
                    "does not capitalise iPhone",
                    "Done. ",
                    "iPhone sales",
                    "iPhone sales",
                ),
                (
                    "does not capitalise url",
                    "Done. ",
                    "https://example.com",
                    "https://example.com",
                ),
                (
                    "does not capitalise digits",
                    "Done. ",
                    "3rd place",
                    "3rd place",
                ),
                (
                    "capitalises after emphasis close",
                    "**Done.** ",
                    "next",
                    "Next",
                ),
                ("shouting kept", "so", "THE END", " THE END"),
                ("capitalises across strip", "Done.", "and so", " And so"),
            ],
            &plain(),
        );
    }

    #[test]
    fn never_starts_with_whitespace_after_newline() {
        for before in ["x\n", "x\n\n", "# T\n", "- a\n"] {
            for raw in [
                "hello",
                " hello",
                "new paragraph hello",
                "new line hello",
                "comma hello",
                "new paragraph",
                "heading one hi",
                "um hello",
            ] {
                let got = process_segment(before, raw, &full());
                assert!(
                    !got.starts_with(char::is_whitespace),
                    "before={before:?} raw={raw:?} got={got:?}"
                );
            }
        }
    }

    #[test]
    fn spoken_punctuation_table() {
        run(
            &[
                ("comma", "", "hello comma world", "Hello, world"),
                ("period", "", "hello period", "Hello."),
                ("full stop", "", "hello full stop", "Hello."),
                ("question mark", "", "really question mark", "Really?"),
                ("exclamation mark", "", "wow exclamation mark", "Wow!"),
                ("exclamation point", "", "wow exclamation point", "Wow!"),
                ("colon", "", "note colon this", "Note: this"),
                ("semicolon", "", "yes semicolon no", "Yes; no"),
                ("dash", "", "wait dash what", "Wait—what"),
                ("case insensitive", "", "Hello COMMA world", "Hello, world"),
                (
                    "capital command word",
                    "",
                    "Hello Comma world",
                    "Hello, world",
                ),
                (
                    "capitalises after period",
                    "",
                    "hello period world",
                    "Hello. World",
                ),
                (
                    "capitalises after question",
                    "",
                    "why question mark because",
                    "Why? Because",
                ),
                (
                    "no capitalise after comma",
                    "",
                    "hello comma world",
                    "Hello, world",
                ),
                (
                    "no capitalise after colon",
                    "",
                    "note colon this",
                    "Note: this",
                ),
                ("punct at segment start", "Hello", "comma world", ", world"),
                (
                    "punct at segment end after text",
                    "Hello",
                    "world period",
                    " world.",
                ),
                ("only comma", "Hello", "comma", ","),
                (
                    "period capitalises next segment word",
                    "Hello",
                    "period and more",
                    ". And more",
                ),
                (
                    "apple doubled comma",
                    "",
                    "Hello, comma world",
                    "Hello, world",
                ),
                ("apple doubled period", "", "Done. period", "Done."),
                (
                    "command with attached punct",
                    "",
                    "hello comma. world",
                    "Hello, world",
                ),
                ("period then trailing period", "", "hello period.", "Hello."),
                (
                    "different mark replaced",
                    "",
                    "Hello. comma world",
                    "Hello, world",
                ),
                ("mark dedup vs before", "Hello,", "comma world", " world"),
                ("ellipsis untouched", "", "Wait... comma ok", "Wait..., ok"),
                (
                    "multiple commands",
                    "",
                    "a comma b comma c period",
                    "A, b, c.",
                ),
                (
                    "whole word only: commas",
                    "",
                    "commas are fine",
                    "Commas are fine",
                ),
                (
                    "whole word only: periodic",
                    "",
                    "periodic table",
                    "Periodic table",
                ),
                (
                    "whole word only: dashboard",
                    "",
                    "dashboard ready",
                    "Dashboard ready",
                ),
                (
                    "whole word only: colonel",
                    "",
                    "colonel smith",
                    "Colonel smith",
                ),
            ],
            &markdown_only(),
        );
    }

    #[test]
    fn spoken_quotes_table() {
        run(
            &[
                (
                    "open and close",
                    "",
                    "he said open quote stop close quote",
                    "He said \"stop\"",
                ),
                (
                    "quote with punct inside",
                    "",
                    "open quote go period close quote",
                    "\"Go.\"",
                ),
                (
                    "end quote synonym",
                    "",
                    "open quote hi end quote ok",
                    "\"Hi\" ok",
                ),
                (
                    "unquote synonym",
                    "",
                    "open quote hi unquote ok",
                    "\"Hi\" ok",
                ),
                (
                    "close quote with attached comma",
                    "",
                    "open quote hi close quote, ok",
                    "\"Hi\", ok",
                ),
                (
                    "open quote keeps case",
                    "He said",
                    "open quote Stop",
                    " \"Stop",
                ),
                (
                    "open quote after space",
                    "He said ",
                    "open quote stop close quote",
                    "\"stop\"",
                ),
            ],
            &markdown_only(),
        );
    }

    #[test]
    fn newline_commands_table() {
        run(
            &[
                ("new line", "Hello", "new line world", "\nWorld"),
                ("new paragraph", "Hello", "new paragraph world", "\n\nWorld"),
                ("inside segment", "", "one new line two", "One\nTwo"),
                (
                    "paragraph inside",
                    "",
                    "one new paragraph two",
                    "One\n\nTwo",
                ),
                (
                    "trailing break",
                    "",
                    "end of part new paragraph",
                    "End of part\n\n",
                ),
                (
                    "two new lines make a blank line",
                    "",
                    "a new line new line b",
                    "A\n\nB",
                ),
                (
                    "paragraph then line capped",
                    "",
                    "a new paragraph new line b",
                    "A\n\nB",
                ),
                ("break only", "Hello", "new line", "\n"),
                (
                    "break after existing newline",
                    "Hello\n",
                    "new paragraph world",
                    "World",
                ),
                (
                    "paragraph after blank line",
                    "Hello\n\n",
                    "new paragraph world",
                    "World",
                ),
                (
                    "new line after text with trailing space",
                    "Hello ",
                    "new line world",
                    "\nWorld",
                ),
                ("new capitalises", "", "a new line b", "A\nB"),
                ("lone new stays a word", "", "a new idea", "A new idea"),
                (
                    "new with punct is not a command",
                    "",
                    "brand new, line",
                    "Brand new, line",
                ),
            ],
            &markdown_only(),
        );
    }

    #[test]
    fn headings_table() {
        run(
            &[
                ("h1 empty doc", "", "heading one My Title", "# My Title"),
                ("h2", "", "heading two Section", "## Section"),
                ("h3", "", "heading three Part", "### Part"),
                ("digits", "", "heading 2 Section", "## Section"),
                (
                    "after paragraph",
                    "Some text.",
                    "heading one Title",
                    "\n# Title",
                ),
                (
                    "after newline",
                    "Some text.\n",
                    "heading one Title",
                    "# Title",
                ),
                (
                    "after blank line",
                    "Some text.\n\n",
                    "heading two Title",
                    "## Title",
                ),
                (
                    "mid-line trailing space",
                    "Some text. ",
                    "heading one Title",
                    "\n# Title",
                ),
                ("heading word only", "", "heading", "Heading"),
                (
                    "heading not followed by level",
                    "",
                    "heading to the store",
                    "Heading to the store",
                ),
                (
                    "heading four not supported",
                    "",
                    "heading four stuff",
                    "Heading four stuff",
                ),
                (
                    "not at start stays words",
                    "Hello",
                    "and heading one title",
                    " and heading one title",
                ),
                (
                    "after break",
                    "A",
                    "new paragraph heading one Title",
                    "\n\n# Title",
                ),
                (
                    "lowercase heading text capitalised",
                    "",
                    "heading one my title",
                    "# My title",
                ),
                (
                    "with comma",
                    "",
                    "heading one Plans comma big",
                    "# Plans, big",
                ),
            ],
            &markdown_only(),
        );
    }

    #[test]
    fn bullets_and_numbers_table() {
        run(
            &[
                ("bullet at start", "", "bullet buy milk", "- Buy milk"),
                (
                    "bullet after text",
                    "Shopping:",
                    "bullet buy milk",
                    "\n- Buy milk",
                ),
                (
                    "bullet after newline",
                    "Shopping:\n",
                    "bullet eggs",
                    "- Eggs",
                ),
                ("new bullet", "- one", "new bullet two", "\n- Two"),
                (
                    "new bullet inside segment",
                    "",
                    "bullet one new bullet two",
                    "- One\n- Two",
                ),
                ("new bullet at start", "- one", "new bullet", "\n- "),
                (
                    "bullet mid-segment is a word",
                    "",
                    "a bullet point list",
                    "A bullet point list",
                ),
                (
                    "bullet points at start is a phrase",
                    "",
                    "bullet points are great",
                    "Bullet points are great",
                ),
                ("bullet alone", "", "bullet", "- "),
                (
                    "numbered first",
                    "",
                    "numbered item buy milk",
                    "1. Buy milk",
                ),
                (
                    "numbered continues",
                    "1. Milk",
                    "numbered item eggs",
                    "\n2. Eggs",
                ),
                (
                    "numbered continues after newline",
                    "1. Milk\n",
                    "numbered item eggs",
                    "2. Eggs",
                ),
                (
                    "numbered continues from 9",
                    "9. a",
                    "numbered item b",
                    "\n10. B",
                ),
                (
                    "numbered ignores bullets",
                    "- a",
                    "numbered item b",
                    "\n1. B",
                ),
                (
                    "numbered chain in segment",
                    "",
                    "numbered item a numbered item b",
                    "1. A\n2. B",
                ),
                (
                    "numbered continues then chain",
                    "3. c",
                    "numbered item d numbered item e",
                    "\n4. D\n5. E",
                ),
                (
                    "numbered ignores year paragraph",
                    "2024. a long year",
                    "numbered item x",
                    "\n1. X",
                ),
                (
                    "numbered indented list",
                    "  1. a",
                    "numbered item b",
                    "\n2. B",
                ),
            ],
            &markdown_only(),
        );
    }

    #[test]
    fn bold_italic_table() {
        run(
            &[
                (
                    "bold",
                    "",
                    "this is bold very important end bold ok",
                    "This is **very important** ok",
                ),
                ("bold start", "", "bold wow end bold", "**Wow**"),
                ("bold mid doc", "Hello", "bold wow end bold", " **wow**"),
                (
                    "italic",
                    "",
                    "an italic word end italic here",
                    "An *word* here",
                ),
                ("italic start", "", "italic hmm end italic", "*Hmm*"),
                (
                    "bold with trailing period",
                    "",
                    "so bold bad end bold.",
                    "So **bad**.",
                ),
                (
                    "bold with comma inside",
                    "",
                    "bold yes comma no end bold",
                    "**Yes, no**",
                ),
                (
                    "unclosed bold is literal",
                    "",
                    "that was bold",
                    "That was bold",
                ),
                (
                    "unclosed italic is literal",
                    "",
                    "an italic move",
                    "An italic move",
                ),
                (
                    "empty bold is literal",
                    "",
                    "bold end bold",
                    "Bold end bold",
                ),
                (
                    "end bold without open is literal",
                    "",
                    "the end bold now",
                    "The end bold now",
                ),
                (
                    "nested",
                    "",
                    "bold one italic two end italic end bold",
                    "**One *two***",
                ),
                (
                    "two bolds",
                    "",
                    "bold a end bold and bold b end bold",
                    "**A** and **b**",
                ),
            ],
            &markdown_only(),
        );
    }

    #[test]
    fn filler_table() {
        run(
            &[
                ("um", "", "I um think so", "I think so"),
                ("uh", "", "I uh think so", "I think so"),
                ("erm", "", "I erm think so", "I think so"),
                ("uhm", "", "I uhm think so", "I think so"),
                ("hmm", "", "I hmm think so", "I think so"),
                ("capital filler", "", "Um I think so", "I think so"),
                (
                    "filler with comma",
                    "",
                    "I think, um, that works",
                    "I think, that works",
                ),
                (
                    "filler with comma mid-doc",
                    "Well",
                    "um, I think so",
                    " I think so",
                ),
                ("stretched", "", "I ummm think so", "I think so"),
                ("stretched hmm", "", "Hmmmm that is odd", "That is odd"),
                ("all fillers", "Hello", "um uh erm", ""),
                ("filler only with period", "Hello", "Um.", ""),
                (
                    "not inside words",
                    "",
                    "humming drummer umbrella",
                    "Humming drummer umbrella",
                ),
                ("not inside words 2", "", "hummus uhura", "Hummus uhura"),
                ("sentence punct kept", "", "That is it um.", "That is it."),
                (
                    "punct after filler sticks",
                    "",
                    "that is it um .",
                    "That is it.",
                ),
                ("several", "", "so um uh I erm guess", "So I guess"),
                ("double spaces collapse", "", "a  um   b", "A b"),
                (
                    "filler then lowercase fix",
                    "I like",
                    "Um the cat",
                    " the cat",
                ),
                (
                    "filler in sentence case",
                    "Done. ",
                    "um so we go",
                    "So we go",
                ),
                ("uh-huh is not a filler", "", "uh-huh sure", "Uh-huh sure"),
            ],
            &fillers_only(),
        );
    }

    #[test]
    fn fillers_kept_when_disabled() {
        run(
            &[
                ("um kept", "", "I um think", "I um think"),
                ("hmm kept", "", "hmm ok", "Hmm ok"),
            ],
            &markdown_only(),
        );
    }

    #[test]
    fn commands_ignored_when_disabled() {
        run(
            &[
                ("comma word", "", "hello comma world", "Hello comma world"),
                (
                    "new paragraph",
                    "Hi",
                    "new paragraph there",
                    " new paragraph there",
                ),
                ("heading", "", "heading one title", "Heading one title"),
                ("bold", "", "bold x end bold", "Bold x end bold"),
            ],
            &plain(),
        );
    }

    #[test]
    fn combined_options() {
        run(
            &[
                (
                    "filler + comma",
                    "",
                    "um hello comma uh world period",
                    "Hello, world.",
                ),
                (
                    "filler inside bold",
                    "",
                    "bold um very end bold",
                    "**Very**",
                ),
                ("filler then heading", "", "um heading one Title", "# Title"),
                ("filler then period command", "", "ok um period", "Ok."),
                (
                    "full sentence",
                    "Dear Sam,\n\n",
                    "um thanks for the note period new paragraph I will reply soon period",
                    "Thanks for the note.\n\nI will reply soon.",
                ),
                (
                    "list session",
                    "",
                    "heading two Groceries new line bullet milk new bullet eggs",
                    "## Groceries\n- Milk\n- Eggs",
                ),
            ],
            &full(),
        );
    }

    #[test]
    fn non_english_passthrough() {
        run(
            &[
                (
                    "french plain",
                    "",
                    "bonjour tout le monde",
                    "Bonjour tout le monde",
                ),
                (
                    "french accents untouched",
                    "Salut.",
                    "ça va très bien",
                    " Ça va très bien",
                ),
                (
                    "french colon is a noun",
                    "",
                    "le colon est arrivé à l'heure",
                    "Le colon est arrivé à l'heure",
                ),
                (
                    "french space before punct",
                    "",
                    "Bonjour tout le monde !",
                    "Bonjour tout le monde !",
                ),
                ("french question", "", "Comment ça va ?", "Comment ça va ?"),
                ("french um-like", "", "euh um très bien", "Euh um très bien"),
                (
                    "french period word",
                    "",
                    "la période est finie",
                    "La période est finie",
                ),
                (
                    "spanish",
                    "",
                    "¿cómo estás? bien comma gracias",
                    "¿Cómo estás? bien comma gracias",
                ),
                (
                    "german umlaut",
                    "",
                    "wir treffen uns um fünf Uhr",
                    "Wir treffen uns um fünf Uhr",
                ),
                ("japanese", "", "こんにちは世界", "こんにちは世界"),
                (
                    "japanese after japanese",
                    "今日は",
                    "いい天気ですね",
                    "いい天気ですね",
                ),
                (
                    "japanese after english",
                    "Hello",
                    "こんにちは",
                    "こんにちは",
                ),
                ("english after japanese", "こんにちは", "world", "world"),
                (
                    "japanese with space tokens",
                    "",
                    "こんにちは 世界",
                    "こんにちは 世界",
                ),
                ("chinese", "你好", "世界", "世界"),
                (
                    "japanese comma word",
                    "",
                    "こんにちは comma",
                    "こんにちは comma",
                ),
                ("korean", "", "안녕하세요 여러분", "안녕하세요 여러분"),
                ("korean after korean", "안녕", "하세요", " 하세요"),
                ("thai", "", "สวัสดีครับ", "สวัสดีครับ"),
                ("greek", "", "καλημέρα κόσμε", "Καλημέρα κόσμε"),
                ("cyrillic", "", "привет мир", "Привет мир"),
                (
                    "accented english name",
                    "",
                    "meet José comma now",
                    "Meet José comma now",
                ),
            ],
            &full(),
        );
    }

    #[test]
    fn japanese_never_gets_leading_space_or_case_change() {
        for before in ["", "Hello", "今日は", "Hi. "] {
            let got = process_segment(before, "こんにちは", &full());
            assert_eq!(got, "こんにちは", "before={before:?}");
        }
    }

    #[test]
    fn idempotence_of_plain_output() {
        for (before, raw) in [
            ("", "hello world"),
            ("Hello", "world again"),
            ("Done. ", "next one"),
            ("I like", "The cat"),
            ("", "so bold x end bold ok"),
            ("A", "b comma c period"),
        ] {
            let once = process_segment(before, raw, &full());
            let twice = process_segment(before, &once, &full());
            assert_eq!(once, twice, "before={before:?} raw={raw:?}");
        }
    }

    #[test]
    fn idempotence_of_already_clean_text() {
        for (before, text) in [
            ("", "Hello, world."),
            ("Hi", " there, friend"),
            ("Done. ", "Next sentence here."),
        ] {
            let got = process_segment(before, text, &full());
            assert_eq!(got.trim_start(), text.trim_start(), "before={before:?}");
        }
    }

    #[test]
    fn concatenating_segments_reads_naturally() {
        let segments = [
            "hello world period",
            "this is the second sentence comma okay question mark",
            "new paragraph",
            "um the third one",
        ];
        let mut doc = String::new();
        for seg in segments {
            let piece = process_segment(&doc, seg, &full());
            doc.push_str(&piece);
        }
        assert_eq!(
            doc,
            "Hello world. This is the second sentence, okay?\n\nThe third one"
        );
    }

    #[test]
    fn list_across_segments() {
        let mut doc = String::new();
        for seg in [
            "heading one Plan",
            "new line",
            "bullet first",
            "new bullet second",
            "numbered item third",
        ] {
            let piece = process_segment(&doc, seg, &full());
            doc.push_str(&piece);
        }
        assert_eq!(doc, "# Plan\n- First\n- Second\n1. Third");
    }

    #[test]
    fn numbered_list_across_segments() {
        let mut doc = String::new();
        for seg in [
            "numbered item one",
            "numbered item two",
            "numbered item three",
        ] {
            let piece = process_segment(&doc, seg, &full());
            doc.push_str(&piece);
        }
        assert_eq!(doc, "1. One\n2. Two\n3. Three");
    }

    #[test]
    fn long_context_is_cut_safely() {
        // Multi-byte text longer than the context window must not panic or
        // split a char.
        let before = "é".repeat(1000) + ". ";
        let got = process_segment(&before, "next", &full());
        assert_eq!(got, "Next");
        let before = "日".repeat(1000);
        assert_eq!(process_segment(&before, "x", &full()), "x");
    }

    #[test]
    fn tail_chars_boundaries() {
        assert_eq!(tail_chars("abc", 5), "abc");
        assert_eq!(tail_chars("abc", 3), "abc");
        assert_eq!(tail_chars("abcd", 3), "bcd");
        assert_eq!(tail_chars("日本語です", 2), "です");
        assert_eq!(tail_chars("", 3), "");
    }

    #[test]
    fn helper_is_filler() {
        for yes in [
            "um", "uh", "erm", "uhm", "hm", "hmm", "ummm", "uhhh", "errrm", "hmmmm",
        ] {
            assert!(is_filler(yes), "{yes}");
        }
        for no in [
            "", "hum", "umbrella", "ah", "er", "mm", "uh-huh", "üm", "um2", "humm",
        ] {
            assert!(!is_filler(no), "{no}");
        }
    }

    #[test]
    fn helper_block_marker() {
        for yes in [
            "#", "###", "- ", "*", "+", "1.", "12)", "- [ ]", "- [x]", "> -", ">",
        ] {
            assert!(is_block_marker(yes), "{yes}");
        }
        for no in [
            "",
            "####### x",
            "text",
            "- item",
            "1. item",
            "#hash",
            "2024",
        ] {
            assert!(!is_block_marker(no), "{no}");
        }
    }

    #[test]
    fn helper_numbered_line_number() {
        assert_eq!(numbered_line_number("1. a"), Some(1));
        assert_eq!(numbered_line_number("  12. a"), Some(12));
        assert_eq!(numbered_line_number("3."), Some(3));
        assert_eq!(numbered_line_number("3.5 apples"), None);
        assert_eq!(numbered_line_number("- 3. a"), None);
        assert_eq!(numbered_line_number("2024. year"), None);
        assert_eq!(numbered_line_number("a. b"), None);
    }

    #[test]
    fn helper_capitalize_first() {
        assert_eq!(capitalize_first("hello"), "Hello");
        assert_eq!(capitalize_first("\"hello\""), "\"Hello\"");
        assert_eq!(capitalize_first("**hello**"), "**Hello**");
        assert_eq!(capitalize_first("Hello"), "Hello");
        assert_eq!(capitalize_first("iPhone"), "iPhone");
        assert_eq!(capitalize_first("3rd"), "3rd");
        assert_eq!(capitalize_first("..."), "...");
        assert_eq!(capitalize_first(""), "");
        assert_eq!(capitalize_first("a@b.c"), "a@b.c");
        assert_eq!(capitalize_first("élan"), "Élan");
    }

    #[test]
    fn helper_lowercase_common_word() {
        assert_eq!(lowercase_common_word("The").as_deref(), Some("the"));
        assert_eq!(lowercase_common_word("And,").as_deref(), Some("and,"));
        assert_eq!(lowercase_common_word("I"), None);
        assert_eq!(lowercase_common_word("I'm"), None);
        assert_eq!(lowercase_common_word("Alice"), None);
        assert_eq!(lowercase_common_word("the"), None);
        assert_eq!(lowercase_common_word("THE"), None);
        assert_eq!(lowercase_common_word(""), None);
    }

    #[test]
    fn helper_ends_sentence() {
        assert!(ends_sentence("Done."));
        assert!(ends_sentence("Done?"));
        assert!(ends_sentence("Done!"));
        assert!(ends_sentence("He said \"go.\""));
        assert!(ends_sentence("**Done.**"));
        assert!(!ends_sentence("Done..."));
        assert!(!ends_sentence("Done…"));
        assert!(!ends_sentence("Done,"));
        assert!(!ends_sentence("Done"));
        assert!(!ends_sentence(""));
    }

    #[test]
    fn crlf_and_tabs_in_before() {
        run(
            &[
                ("crlf blank line", "A\r\n\r\n", "next", "Next"),
                ("trailing spaces after newline", "A\n  ", "next", "Next"),
                ("tab", "A.\t", "next", "Next"),
            ],
            &plain(),
        );
    }

    #[test]
    fn heading_text_continues_on_same_line() {
        // Not-a-sentence context after a heading line keeps lowercase words.
        let doc = "# Title";
        assert_eq!(process_segment(doc, "The plan", &full()), " the plan");
    }

    #[test]
    fn output_never_contains_double_spaces() {
        for raw in [
            "a  b",
            "a um b",
            "a comma  b",
            "a new line b",
            "bold a end bold  b",
            "um um um a",
        ] {
            let got = process_segment("x", raw, &full());
            assert!(!got.contains("  "), "raw={raw:?} got={got:?}");
        }
    }

    #[test]
    fn no_space_before_attached_punctuation() {
        for raw in [
            "a comma b",
            "a period b",
            "a colon b",
            "a semicolon b",
            "a question mark b",
        ] {
            let got = process_segment("", raw, &full());
            for p in [" ,", " .", " :", " ;", " ?"] {
                assert!(!got.contains(p), "raw={raw:?} got={got:?}");
            }
        }
    }
}
