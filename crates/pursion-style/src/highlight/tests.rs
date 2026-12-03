use std::time::Instant;

use pursion_core::text::{utf16_len, utf16_range_to_bytes, utf16_to_byte};

use super::*;
use crate::span::SpanKind::{self, *};

/// Highlights `text` and returns `(covered text, kind)` pairs in span order.
fn spans_of(text: &str) -> Vec<(String, SpanKind)> {
    let r = Highlighter::new().highlight_all(text);
    r.spans
        .iter()
        .map(|s| {
            let b = utf16_range_to_bytes(text, s.range).unwrap();
            (text[b].to_string(), s.kind)
        })
        .collect()
}

fn sp(pairs: &[(&str, SpanKind)]) -> Vec<(String, SpanKind)> {
    pairs.iter().map(|&(s, k)| (s.to_string(), k)).collect()
}

#[test]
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

#[test]
fn headings() {
    assert_eq!(
        spans_of("# A *b* #"),
        sp(&[
            ("# ", HeadingMarker { level: 1 }),
            ("A *b* #", Heading { level: 1 }),
            ("*", Syntax),
            ("b", Emphasis),
            ("*", Syntax),
            ("#", Syntax),
        ])
    );
    assert_eq!(
        spans_of("  ###### six"),
        sp(&[
            ("  ###### ", HeadingMarker { level: 6 }),
            ("six", Heading { level: 6 })
        ])
    );
    assert_eq!(spans_of("#"), sp(&[("#", HeadingMarker { level: 1 })]));
    assert!(spans_of("#hashtag").is_empty());
    assert!(spans_of("####### seven").is_empty());
}

#[test]
fn emphasis_strong_strike() {
    assert_eq!(
        spans_of("**b** _e_ ~~s~~"),
        sp(&[
            ("**", Syntax),
            ("b", Strong),
            ("**", Syntax),
            ("_", Syntax),
            ("e", Emphasis),
            ("_", Syntax),
            ("~~", Syntax),
            ("s", Strikethrough),
            ("~~", Syntax),
        ])
    );
    // Nested: <em><strong>x</strong></em>.
    assert_eq!(
        spans_of("***x***"),
        sp(&[
            ("*", Syntax),
            ("**x**", Emphasis),
            ("**", Syntax),
            ("x", Strong),
            ("**", Syntax),
            ("*", Syntax),
        ])
    );
    // Intraword underscore and unmatched / non-flanking delimiters.
    assert!(spans_of("snake_case_name").is_empty());
    assert!(spans_of("a * b * c").is_empty());
    assert!(spans_of("**open only").is_empty());
    // Rule of three: the inner `**` cannot close the `*` (CommonMark 412).
    assert_eq!(
        spans_of("*foo**bar*"),
        sp(&[("*", Syntax), ("foo**bar", Emphasis), ("*", Syntax)])
    );
}

#[test]
fn inline_is_line_local() {
    // An unclosed `*` on line 1 does not pair with one on line 2.
    assert!(spans_of("*a\nb*").is_empty());
    assert!(spans_of("`a\nb`").is_empty());
}

#[test]
fn code_spans() {
    assert_eq!(
        spans_of("a `*x*` ``b`c``"),
        sp(&[
            ("`", Syntax),
            ("*x*", InlineCode),
            ("`", Syntax),
            ("``", Syntax),
            ("b`c", InlineCode),
            ("``", Syntax),
        ])
    );
    assert!(spans_of("`` x `").is_empty());
}

#[test]
fn links() {
    assert_eq!(
        spans_of("[a *b*](http://x.y \"t\") ![i](p.png)"),
        sp(&[
            ("[", Syntax),
            ("a *b*", LinkText),
            ("*", Syntax),
            ("b", Emphasis),
            ("*", Syntax),
            ("](", Syntax),
            ("http://x.y \"t\"", LinkUrl),
            (")", Syntax),
            ("![", Syntax),
            ("i", LinkText),
            ("](", Syntax),
            ("p.png", LinkUrl),
            (")", Syntax),
        ])
    );
    assert_eq!(
        spans_of("[t][ref]"),
        sp(&[
            ("[", Syntax),
            ("t", LinkText),
            ("][", Syntax),
            ("ref", LinkUrl),
            ("]", Syntax),
        ])
    );
    assert_eq!(
        spans_of("[[Note|Alias]] [[Plain]]"),
        sp(&[
            ("[[", Syntax),
            ("Note", LinkUrl),
            ("|", Syntax),
            ("Alias", LinkText),
            ("]]", Syntax),
            ("[[", Syntax),
            ("Plain", LinkText),
            ("]]", Syntax),
        ])
    );
    assert_eq!(
        spans_of("<https://a.b/c> <me@x.org>"),
        sp(&[
            ("<", Syntax),
            ("https://a.b/c", LinkUrl),
            (">", Syntax),
            ("<", Syntax),
            ("me@x.org", LinkUrl),
            (">", Syntax),
        ])
    );
    assert_eq!(
        spans_of("see (https://x.org/a_(b)_c), ok"),
        sp(&[("https://x.org/a_(b)_c", LinkUrl)])
    );
    // Emphasis cannot cross a link boundary.
    assert_eq!(
        spans_of("*a [b* c](u)"),
        sp(&[
            ("[", Syntax),
            ("b* c", LinkText),
            ("](", Syntax),
            ("u", LinkUrl),
            (")", Syntax),
        ])
    );
    assert!(spans_of("[just brackets]").is_empty());
}

#[test]
fn escapes() {
    assert_eq!(spans_of(r"\*not\*"), sp(&[("\\", Syntax), ("\\", Syntax)]));
}

#[test]
fn lists() {
    assert_eq!(
        spans_of("- a\n  * b\n10. c\n- [x] done\n+"),
        sp(&[
            ("- ", ListMarker),
            ("* ", ListMarker),
            ("10. ", ListMarker),
            ("- [x] ", ListMarker),
            ("+", ListMarker),
        ])
    );
    assert!(spans_of("-not a list").is_empty());
    assert!(spans_of("1234567890. too long").is_empty());
}

#[test]
fn quotes() {
    assert_eq!(
        spans_of("> > *q*"),
        sp(&[
            (">", Syntax),
            (">", Syntax),
            ("*q*", BlockQuote),
            ("*", Syntax),
            ("q", Emphasis),
            ("*", Syntax),
        ])
    );
    assert_eq!(
        spans_of("> ## H"),
        sp(&[
            (">", Syntax),
            ("## H", BlockQuote),
            ("## ", Syntax),
            ("H", Heading { level: 2 }),
        ])
    );
    assert_eq!(spans_of(">"), sp(&[(">", Syntax)]));
}

#[test]
fn rules() {
    for hr in ["---", "***", "_ _ _", " - - -  "] {
        assert_eq!(spans_of(&format!("x\n{hr}"))[0].1, HorizontalRule, "{hr:?}");
    }
    assert_eq!(spans_of("x\n- - -")[0].0, "- - -");
}

#[test]
fn fenced_code() {
    let t = "```rust\nlet *x* = 1;\n\n~~~\n```\nafter *e*";
    assert_eq!(
        spans_of(t),
        sp(&[
            ("```rust", Syntax),
            ("let *x* = 1;", CodeBlock),
            ("~~~", CodeBlock),
            ("```", Syntax),
            ("*", Syntax),
            ("e", Emphasis),
            ("*", Syntax),
        ])
    );
    // Longer closing fences close; shorter ones do not.
    assert_eq!(
        spans_of("````\n```\n`````\nx"),
        sp(&[("````", Syntax), ("```", CodeBlock), ("`````", Syntax)])
    );
    // An unclosed fence runs to the end.
    assert_eq!(spans_of("~~~\n# no")[1], ("# no".into(), CodeBlock));
}

#[test]
fn indented_code() {
    assert_eq!(spans_of("    code")[0], ("    code".into(), CodeBlock));
    assert_eq!(spans_of("p\n\n    code")[0], ("    code".into(), CodeBlock));
    // Lazy continuation of a paragraph is not code.
    assert!(spans_of("para\n    more").is_empty());
    // Nor is an indented continuation inside a list.
    assert_eq!(spans_of("- a\n\n    more"), sp(&[("- ", ListMarker)]));
    // A non-indented paragraph after a blank line ends the list.
    assert_eq!(
        spans_of("- a\n\nb\n\n    c")[1],
        ("    c".into(), CodeBlock)
    );
}

#[test]
fn front_matter() {
    assert_eq!(
        spans_of("---\ntitle: *x*\n---\n*e*"),
        sp(&[
            ("---", Syntax),
            ("title: *x*", Syntax),
            ("---", Syntax),
            ("*", Syntax),
            ("e", Emphasis),
            ("*", Syntax),
        ])
    );
    // Only on the first line.
    assert_eq!(spans_of("\n---")[0].1, HorizontalRule);
    // `...` closes too, and CRLF line ends work.
    assert_eq!(spans_of("---\r\na\r\n...\r\nb").len(), 3);
}

#[test]
fn unclosed_front_matter_does_not_grey_the_document() {
    // No closing line: a leading `---` is a rule, the rest is Markdown.
    assert_eq!(
        spans_of("---\ntitle: x\n*e*"),
        sp(&[
            ("---", HorizontalRule),
            ("*", Syntax),
            ("e", Emphasis),
            ("*", Syntax),
        ])
    );
    // A closing line beyond the line limit does not count.
    let far = format!("---\n{}---\n*e*", "k: v\n".repeat(300));
    assert_eq!(spans_of(&far)[0].1, HorizontalRule);
    assert!(spans_of(&far).iter().any(|(_, k)| *k == Emphasis));
    // A closing line past the byte limit does not count either.
    let long = format!("---\n{}\n---\n", "x".repeat(40 * 1024));
    assert_eq!(spans_of(&long)[0].1, HorizontalRule);
}

#[test]
fn typing_the_closing_line_turns_front_matter_on_and_off() {
    let mut text = String::from("---\ntitle: *x*\n\n# Body\n");
    let mut h = Highlighter::new();
    h.highlight_all(&text);
    // Type the closing `---` after the title line, one char at a time.
    let at = utf16_len("---\ntitle: *x*\n");
    for (i, ch) in ["-", "-", "-"].iter().enumerate() {
        let e = replace(&mut text, at + i, at + i, ch);
        let r = h.apply_edit(&text, e);
        let mut full = Highlighter::new();
        assert_eq!(
            r.spans
                .iter()
                .filter(|s| s.range.start >= r.range.start)
                .count(),
            r.spans.len()
        );
        let expected = full.highlight_all(&text);
        if i == 2 {
            assert_eq!(r, expected, "closing line restyles everything");
        }
        assert_eq!(h.lines, full.lines);
    }
    assert_eq!(spans_of(&text)[1], ("title: *x*".into(), Syntax));
    // Deleting it again turns front matter off.
    let e = replace(&mut text, at, at + 1, "");
    let r = h.apply_edit(&text, e);
    assert_eq!(r, Highlighter::new().highlight_all(&text));
    assert_eq!(h.lines, Highlighter::new().tap_all(&text).lines);
}

#[test]
fn tables_and_definitions() {
    assert_eq!(
        spans_of("| a | `|` |\n|---|:-:|"),
        sp(&[
            ("|", Syntax),
            ("|", Syntax),
            ("`", Syntax),
            ("|", InlineCode),
            ("`", Syntax),
            ("|", Syntax),
            ("|---|:-:|", Syntax),
        ])
    );
    assert_eq!(
        spans_of("[id]: https://x.y\n[^1]: *n*"),
        sp(&[
            ("[", Syntax),
            ("id", LinkText),
            ("]:", Syntax),
            ("https://x.y", LinkUrl),
            ("[^1]:", Syntax),
            ("*", Syntax),
            ("n", Emphasis),
            ("*", Syntax),
        ])
    );
}

#[test]
fn utf16_offsets_and_crlf() {
    let text = "é😀 **ü**\r\n# 😀";
    let r = Highlighter::new().highlight_all(text);
    assert_eq!(r.range, Utf16Range::new(0, utf16_len(text)));
    // "é😀 " is 4 UTF-16 units.
    assert_eq!(r.spans[0], StyleSpan::new(Utf16Range::new(4, 6), Syntax));
    assert_eq!(r.spans[1], StyleSpan::new(Utf16Range::new(6, 7), Strong));
    assert_eq!(
        spans_of(text),
        sp(&[
            ("**", Syntax),
            ("ü", Strong),
            ("**", Syntax),
            ("# ", HeadingMarker { level: 1 }),
            ("😀", Heading { level: 1 }),
        ])
    );
}

#[test]
fn spans_are_sorted_and_within_lines() {
    let text = sample_doc(200);
    let r = Highlighter::new().highlight_all(&text);
    for w in r.spans.windows(2) {
        let (a, b) = (w[0].range, w[1].range);
        assert!(a.start < b.start || (a.start == b.start && a.end >= b.end));
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    for s in &r.spans {
        assert!(!s.range.is_empty());
        assert!(!units[s.range.start..s.range.end].contains(&(b'\n' as u16)));
    }
}

#[test]
fn empty_and_newline_only() {
    let mut h = Highlighter::new();
    assert_eq!(h.highlight_all(""), Restyle::default());
    assert_eq!(h.lines.len(), 1);
    let r = h.highlight_all("\n\n");
    assert_eq!(r.range, Utf16Range::new(0, 2));
    assert_eq!(h.lines.len(), 3);
}

// ---------------------------------------------------------------------------
// Incremental behaviour
// ---------------------------------------------------------------------------

/// Applies `edit` to a full-document span list the way the app's
/// `NSTextStorage` would, then splices in the restyle.
fn apply_to_model(model: &[StyleSpan], edit: TextEdit, r: &Restyle) -> Vec<StyleSpan> {
    let delta = edit.delta();
    let shifted = model.iter().filter_map(|s| {
        if s.range.end <= edit.old.start && s.range.start < edit.old.start {
            Some(*s)
        } else if s.range.start >= edit.old.end && s.range.end > edit.old.end {
            let m = |x: usize| (x as isize + delta) as usize;
            Some(StyleSpan::new(
                Utf16Range::new(m(s.range.start), m(s.range.end)),
                s.kind,
            ))
        } else {
            None // overlaps the edit: lies in a touched line, so in r.range
        }
    });
    let mut before = Vec::new();
    let mut after = Vec::new();
    for s in shifted {
        if s.range.end <= r.range.start {
            before.push(s);
        } else if s.range.start >= r.range.end {
            after.push(s);
        } else {
            assert!(
                s.range.start >= r.range.start && s.range.end <= r.range.end,
                "span {s:?} straddles restyle range {:?}",
                r.range
            );
        }
    }
    before.extend_from_slice(&r.spans);
    before.extend(after);
    before
}

/// Applies a replacement given in UTF-16 units to `text`; returns the edit.
fn replace(text: &mut String, start: usize, end: usize, new: &str) -> TextEdit {
    let b = utf16_range_to_bytes(text, Utf16Range::new(start, end)).unwrap();
    text.replace_range(b, new);
    TextEdit {
        old: Utf16Range::new(start, end),
        new_len: utf16_len(new),
    }
}

#[test]
fn typing_in_prose_restyles_one_line() {
    let mut text = String::from("one\ntwo *x*\nthree\n");
    let mut h = Highlighter::new();
    h.highlight_all(&text);
    let e = replace(&mut text, 5, 5, "*");
    let r = h.apply_edit(&text, e);
    assert_eq!(r.range, Utf16Range::new(4, 13)); // "t*wo *x*\n"
    assert_eq!(r.spans.len(), 3);
}

#[test]
fn opening_a_fence_restyles_until_converged() {
    let mut text = String::from("a\n\nb\n```\nc\n```\nd\n");
    let mut h = Highlighter::new();
    h.highlight_all(&text);
    // Turn line "b" into a fence opener: "b" becomes code-fence, the old
    // opener becomes code, the old closer opens a new fence, "d" is code.
    let e = replace(&mut text, 3, 4, "```");
    let r = h.apply_edit(&text, e);
    assert_eq!(r.range, Utf16Range::new(3, utf16_len(&text)));
    // Closing it again converges right after the edited line.
    let e = replace(&mut text, 3, 6, "b");
    let r = h.apply_edit(&text, e);
    assert_eq!(r.range.start, 3);
    assert_eq!(r.range.end, utf16_len(&text), "states differ until the end");
    assert_eq!(h.lines, Highlighter::new().tap_all(&text).lines);
}

#[test]
fn newline_edits_split_and_join_lines() {
    let mut text = String::from("# ab\n*c*");
    let mut h = Highlighter::new();
    h.highlight_all(&text);
    let e = replace(&mut text, 3, 3, "\n"); // "# a\nb\n*c*"
    let r = h.apply_edit(&text, e);
    assert_eq!(r.range, Utf16Range::new(0, 9));
    let e = replace(&mut text, 3, 4, ""); // join back
    let r = h.apply_edit(&text, e);
    assert_eq!(r.range, Utf16Range::new(0, 8));
    // Delete the final newline: joins the last two lines.
    let e = replace(&mut text, 4, 5, "");
    let r = h.apply_edit(&text, e);
    assert_eq!(r.range, Utf16Range::new(0, 7));
    assert_eq!(h.lines, Highlighter::new().tap_all(&text).lines);
}

#[test]
fn inconsistent_edit_falls_back_to_full_pass() {
    let mut h = Highlighter::new();
    // Never initialised.
    let r = h.apply_edit(
        "# x",
        TextEdit {
            old: Utf16Range::new(0, 0),
            new_len: 1,
        },
    );
    assert_eq!(r.range, Utf16Range::new(0, 3));
    // Edit lengths that do not match the text.
    let r = h.apply_edit(
        "# xyz",
        TextEdit {
            old: Utf16Range::new(0, 0),
            new_len: 1,
        },
    );
    assert_eq!(r.range, Utf16Range::new(0, 5));
    let r = h.apply_edit(
        "ab",
        TextEdit {
            old: Utf16Range::new(9, 12),
            new_len: 0,
        },
    );
    assert_eq!(r.range, Utf16Range::new(0, 2));
    let bogus = TextEdit {
        old: Utf16Range::new(0, 1),
        new_len: usize::MAX,
    };
    assert_eq!(h.apply_edit("xy", bogus).range, Utf16Range::new(0, 2));
}

impl Highlighter {
    fn tap_all(mut self, text: &str) -> Self {
        self.highlight_all(text);
        self
    }
}

/// xorshift64* — deterministic, dependency-free.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len())]
    }
}

const PIECES: &[&str] = &[
    "a",
    "word ",
    " ",
    "\n",
    "\n\n",
    "\r\n",
    "*",
    "**",
    "_",
    "__",
    "~~",
    "~",
    "`",
    "```",
    "~~~",
    "```rust\n",
    "# ",
    "### ",
    "#",
    "> ",
    ">",
    "- ",
    "* ",
    "1. ",
    "- [ ] ",
    "[",
    "]",
    "(",
    ")",
    "[[",
    "]]",
    "|",
    "\\",
    "<",
    ">",
    "http://x.y/z ",
    "---",
    "---\n",
    "    ",
    "\t",
    "é",
    "😀",
    "ü*",
    "[t](u)",
    "`c`",
    "**b**",
    "_e_",
    "...",
    ":",
    "^",
];

fn random_text(rng: &mut Rng, pieces: usize) -> String {
    (0..pieces).map(|_| rng.pick(PIECES)).collect()
}

/// UTF-16 offset of a random char boundary in `text`.
fn random_offset(rng: &mut Rng, text: &str) -> usize {
    let chars = text.chars().count();
    let ci = rng.below(chars + 1);
    let byte = text.char_indices().nth(ci).map_or(text.len(), |(b, _)| b);
    utf16_len(&text[..byte])
}

#[test]
fn incremental_matches_full_on_random_edits() {
    for seed in 1..=40u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut text = random_text(&mut rng, 60);
        let mut h = Highlighter::new();
        let mut model = h.highlight_all(&text).spans;
        for step in 0..150 {
            let a = random_offset(&mut rng, &text);
            let b = random_offset(&mut rng, &text);
            let (start, mut end) = (a.min(b), a.max(b));
            if end - start > 12 && rng.below(4) != 0 {
                // Keep most deletions short so edits stay local.
                let byte = utf16_to_byte(&text, start).unwrap();
                end = start + utf16_len(&text[byte..].chars().take(3).collect::<String>());
            }
            let insert = if rng.below(3) == 0 {
                String::new()
            } else {
                {
                    let n = 1 + rng.below(3);
                    random_text(&mut rng, n)
                }
            };
            let before = text.clone();
            let edit = replace(&mut text, start, end, &insert);
            let r = h
                .try_apply_edit(&text, edit)
                .expect("consistent edits take the incremental path");
            assert!(
                r.range.start <= edit.old.start && edit.new_range().end <= r.range.end,
                "restyle {:?} must cover edit {edit:?}",
                r.range
            );
            model = apply_to_model(&model, edit, &r);
            let mut full = Highlighter::new();
            let expected = full.highlight_all(&text).spans;
            assert_eq!(
                model, expected,
                "seed {seed} step {step}: {before:?} --{edit:?} {insert:?}--> {text:?}"
            );
            assert_eq!(h.lines, full.lines, "seed {seed} step {step}: line table");
        }
    }
}

// ---------------------------------------------------------------------------
// Performance
// ---------------------------------------------------------------------------

/// A realistic Markdown document of roughly `kb` kilobytes.
fn sample_doc(kb: usize) -> String {
    let block = "# Chapter *one*\n\n\
        Prose with **strong**, _emphasis_, ~~strike~~, `code`, a [link](https://example.com/a) \
        and a [[Wiki Note]] plus https://bare.example.org/path. Here is some more ordinary prose \
        that wraps softly in the editor, é and 😀 included.\n\n\
        - item one\n- [ ] task two\n  1. nested *three*\n\n\
        > A quote with `code` and **bold**.\n\n\
        ```rust\nfn main() { println!(\"*not emphasis*\"); }\n```\n\n\
        | a | b |\n|---|---|\n| 1 | 2 |\n\n---\n\n";
    let mut s = String::with_capacity(kb * 1024 + block.len());
    while s.len() < kb * 1024 {
        s.push_str(block);
    }
    s
}

#[test]
fn one_char_edit_in_1mb_doc_touches_one_line() {
    let mut text = sample_doc(1024);
    let mut h = Highlighter::new();
    h.highlight_all(&text);
    // Type a character in the middle of a prose line.
    let mid = text.len() / 2;
    let line_start = text[..mid].rfind("\nProse").unwrap() + 1;
    let at = utf16_len(&text[..line_start + 10]);
    let e = replace(&mut text, at, at, "x");
    let started = Instant::now();
    let r = h.try_apply_edit(&text, e).unwrap();
    let elapsed = started.elapsed();
    let line_units = utf16_len(&text[line_start..]).min(400);
    assert!(
        r.range.len() <= line_units,
        "restyled {} units",
        r.range.len()
    );
    assert!(r.spans.len() < 40);
    // Splitting the line with a fence opener restyles up to the next fence
    // close, then converges.
    let e = replace(&mut text, at, at, "\n```\n");
    let r = h.try_apply_edit(&text, e).unwrap();
    assert!(r.range.len() < 2_000, "restyled {} units", r.range.len());
    eprintln!("apply_edit (1 MB doc): {elapsed:?}");
}

#[test]
fn highlight_all_1mb_is_fast() {
    let text = sample_doc(1024);
    let mut h = Highlighter::new();
    let started = Instant::now();
    let r = h.highlight_all(&text);
    let elapsed = started.elapsed();
    eprintln!(
        "highlight_all: {} bytes, {} spans in {elapsed:?}",
        text.len(),
        r.spans.len()
    );
    if !cfg!(debug_assertions) {
        assert!(elapsed.as_millis() < 50, "took {elapsed:?}");
    }
}

#[test]
fn pathological_lines_stay_fast() {
    let units = [
        "[", "[a](", "`", "a`` ", "*a ", "_a* ", "<a", "![", "[[a", "~", "http://", "\\", "a*",
        "**a*_", " ~~a",
    ];
    for unit in units {
        let line = unit.repeat(200_000 / unit.len());
        let started = Instant::now();
        Highlighter::new().highlight_all(&line);
        let elapsed = started.elapsed();
        eprintln!("{unit:?}: {elapsed:?}");
        if !cfg!(debug_assertions) {
            assert!(elapsed.as_millis() < 100, "{unit:?} took {elapsed:?}");
        }
    }
}

#[test]
fn colour_span_and_stray_tags() {
    assert_eq!(
        spans_of("a <span style=\"color:#FF0000\">red</span> b"),
        sp(&[
            ("<span style=\"color:#FF0000\">", Syntax),
            ("red", Colored { rgb: 0xFF0000 }),
            ("</span>", Syntax),
        ])
    );
    // Unterminated or malformed tags are plain text.
    assert!(spans_of("<span style=\"color:#GG0000\">x</span>")
        .iter()
        .all(|(_, k)| !matches!(k, Colored { .. })));
    assert!(spans_of("<span style=\"color:#00FF00\">no close").is_empty());
}
