//! Edge-case tests for `pursion-style`: empty and CRLF documents, tabs, emoji
//! and ZWJ sequences, combining marks, huge lines, deeply nested lists,
//! unterminated fences and front matter, and incremental restyling checked
//! against a full pass for every single-position edit of a corpus.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use pursion_core::text::{utf16_len, utf16_range_to_bytes};
use pursion_style::focus::{focus_range, FocusUnit};
use pursion_style::html::to_html;
use pursion_style::pos::PartOfSpeech;
use pursion_style::span::{SpanKind, StyleSpan};
use pursion_style::{Highlighter, Restyle, TextEdit, Utf16Range};

use SpanKind::*;

/// `(covered text, kind)` for every span of a full pass over `text`.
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

fn pair(s: &str, k: SpanKind) -> (String, SpanKind) {
    (s.to_string(), k)
}

/// Replaces UTF-16 range `start..end` of `text` with `new`, returning the edit.
fn replace(text: &mut String, start: usize, end: usize, new: &str) -> TextEdit {
    let b = utf16_range_to_bytes(text, Utf16Range::new(start, end)).unwrap();
    text.replace_range(b, new);
    TextEdit {
        old: Utf16Range::new(start, end),
        new_len: utf16_len(new),
    }
}

/// Applies an incremental `Restyle` to a model of the old spans. Spans never
/// cross lines, so the old spans split into a prefix before the restyled
/// region, the region itself (replaced by `r.spans`) and a tail that shifts by
/// the edit's length delta.
fn apply_to_model(old: &[StyleSpan], edit: TextEdit, r: &Restyle) -> Vec<StyleSpan> {
    let delta = edit.delta();
    let region_start = r.range.start;
    let old_region_end = (r.range.end as isize - delta) as usize;
    let mut out: Vec<StyleSpan> = old
        .iter()
        .filter(|s| s.range.end <= region_start)
        .copied()
        .collect();
    out.extend(r.spans.iter().copied());
    for s in old.iter().filter(|s| s.range.start >= old_region_end) {
        let shift = |u: usize| (u as isize + delta) as usize;
        out.push(StyleSpan::new(
            Utf16Range::new(shift(s.range.start), shift(s.range.end)),
            s.kind,
        ));
    }
    out
}

/// Checks structural invariants of a full pass over `text`.
fn assert_invariants(text: &str, spans: &[StyleSpan]) {
    let len = utf16_len(text);
    let mut prev_start = 0;
    for s in spans {
        assert!(s.range.start < s.range.end, "empty span {s:?}");
        assert!(s.range.end <= len, "span {s:?} past end {len}");
        assert!(s.range.start >= prev_start, "spans not sorted at {s:?}");
        prev_start = s.range.start;
        let b = utf16_range_to_bytes(text, s.range)
            .unwrap_or_else(|_| panic!("span {s:?} splits a char"));
        assert!(!text[b].contains('\n'), "span {s:?} crosses a line break");
    }
}

/// Every single-position edit of `base` (insert, delete, replace with several
/// snippets) must restyle incrementally to exactly what a full pass produces.
fn check_every_edit(base: &str, stride: usize) {
    let snippets = [
        "*",
        "\n",
        "```\n",
        "- ",
        "\r\n",
        "👨\u{200d}",
        "# ",
        "---\n",
        "\t",
    ];
    let len = utf16_len(base);
    let mut checked = 0usize;
    for pos in (0..=len).step_by(stride.max(1)) {
        for &new in &snippets {
            for del in [0usize, 1, 3] {
                let end = (pos + del).min(len);
                // Skip edits that would split a surrogate pair of `base`.
                let mut text = base.to_string();
                if utf16_range_to_bytes(base, Utf16Range::new(pos, end)).is_err() {
                    continue;
                }
                let mut hl = Highlighter::new();
                let full = hl.highlight_all(base);
                let edit = replace(&mut text, pos, end, new);
                let r = hl.apply_edit(&text, edit);
                let model = apply_to_model(&full.spans, edit, &r);
                let expected = Highlighter::new().highlight_all(&text);
                assert_eq!(
                    model, expected.spans,
                    "incremental != full for base {base:?} edit {edit:?} -> {new:?} (text {text:?})"
                );
                assert_invariants(&text, &model);
                checked += 1;
            }
        }
    }
    assert!(checked > 0);
}

// ---------------------------------------------------------------------------
// Empty input and line endings
// ---------------------------------------------------------------------------

#[test]
fn empty_text_has_no_spans_and_an_empty_range() {
    let r = Highlighter::new().highlight_all("");
    assert_eq!(r.range, Utf16Range::new(0, 0));
    assert!(r.spans.is_empty());
}

#[test]
fn apply_edit_on_an_unprimed_highlighter_falls_back_to_full_pass() {
    let mut hl = Highlighter::new();
    let mut text = String::new();
    let edit = replace(&mut text, 0, 0, "# hi");
    let r = hl.apply_edit(&text, edit);
    assert_eq!(r.range, Utf16Range::new(0, 4));
    assert_eq!(r.spans.len(), 2);
}

#[test]
fn crlf_lines_never_include_the_carriage_return_in_spans() {
    assert_eq!(
        spans_of("# Head\r\n- item\r\n> quote\r\n"),
        vec![
            pair("# ", HeadingMarker { level: 1 }),
            pair("Head", Heading { level: 1 }),
            pair("- ", ListMarker),
            pair(">", Syntax),
            pair("quote", BlockQuote),
        ]
    );
}

#[test]
fn lone_carriage_returns_do_not_split_lines() {
    // A bare \r is not a line break for this highlighter: one line, one heading.
    let r = Highlighter::new().highlight_all("# a\rb\n");
    assert_eq!(r.range, Utf16Range::new(0, 6));
    assert!(matches!(r.spans[0].kind, HeadingMarker { level: 1 }));
    assert_invariants("# a\rb\n", &r.spans);
}

#[test]
fn crlf_only_blank_lines_produce_no_spans() {
    let r = Highlighter::new().highlight_all("\r\n\r\n\r\n");
    assert_eq!(r.range, Utf16Range::new(0, 6));
    assert!(r.spans.is_empty());
}

// ---------------------------------------------------------------------------
// Tabs, lists and nesting
// ---------------------------------------------------------------------------

#[test]
fn tab_indented_list_markers_exclude_indentation() {
    // Under a parent item a tab is list nesting, not an indented code block.
    assert_eq!(
        spans_of("- top\n\t- one\n\t\t- two\n\t\t\t- three\n"),
        vec![
            pair("- ", ListMarker),
            pair("- ", ListMarker),
            pair("- ", ListMarker),
            pair("- ", ListMarker),
        ]
    );
}

#[test]
fn leading_tab_at_document_start_is_indented_code() {
    // CommonMark: a tab is four columns, so with no preceding paragraph the
    // line is an indented code block and its marker is not a list marker.
    let spans = spans_of("\t- one\n");
    assert_eq!(spans, vec![pair("\t- one", CodeBlock)]);
}

#[test]
fn tabs_before_a_heading_do_not_crash_or_hang_the_marker() {
    let text = "\t# not really\n  # two spaces\n";
    let r = Highlighter::new().highlight_all(text);
    assert_invariants(text, &r.spans);
}

#[test]
fn deeply_nested_lists_stay_styled_and_fast() {
    let mut text = String::new();
    for depth in 0..200 {
        text.push_str(&" ".repeat(depth * 2));
        text.push_str("- *item* [[link]]\n");
    }
    let r = Highlighter::new().highlight_all(&text);
    assert_invariants(&text, &r.spans);
    let markers = r.spans.iter().filter(|s| s.kind == ListMarker).count();
    assert_eq!(markers, 200);
}

#[test]
fn nested_block_quotes_with_list_inside() {
    let text = "> > - deep\n> > > # h\n";
    let r = Highlighter::new().highlight_all(text);
    assert_invariants(text, &r.spans);
    assert!(r.spans.iter().any(|s| s.kind == ListMarker));
}

// ---------------------------------------------------------------------------
// Emoji, ZWJ, combining marks and wide text
// ---------------------------------------------------------------------------

#[test]
fn zwj_emoji_in_a_heading_is_measured_in_utf16() {
    // "# " (2) + family emoji (8) + " " (1) + "*x*" (3)
    let text = "# 👨\u{200d}👩\u{200d}👧 *x*\n";
    let spans = spans_of(text);
    assert_eq!(spans[0], pair("# ", HeadingMarker { level: 1 }));
    assert_eq!(spans[1].0, "👨\u{200d}👩\u{200d}👧 *x*");
    assert_eq!(spans[1].1, Heading { level: 1 });
    assert!(spans.contains(&pair("x", Emphasis)));
    let r = Highlighter::new().highlight_all(text);
    assert_eq!(r.range, Utf16Range::new(0, utf16_len(text)));
    assert_invariants(text, &r.spans);
}

#[test]
fn combining_marks_stay_inside_their_base_span() {
    // NFD "é" = e + U+0301, inside emphasis.
    let text = "*Cafe\u{301}* ok";
    let spans = spans_of(text);
    assert!(spans.contains(&pair("Cafe\u{301}", Emphasis)), "{spans:?}");
}

#[test]
fn emoji_inside_code_spans_and_links_keep_offsets() {
    let text = "😀 `😀code` and [😀](https://x.y) end";
    let r = Highlighter::new().highlight_all(text);
    assert_invariants(text, &r.spans);
    let spans = spans_of(text);
    assert!(spans.contains(&pair("😀code", InlineCode)), "{spans:?}");
}

#[test]
fn cjk_heading_and_list_offsets() {
    let text = "## 日本語の見出し\n- 項目\n";
    let spans = spans_of(text);
    assert_eq!(spans[0], pair("## ", HeadingMarker { level: 2 }));
    assert_eq!(spans[1], pair("日本語の見出し", Heading { level: 2 }));
    assert_eq!(spans[2], pair("- ", ListMarker));
}

#[test]
fn surrogate_pairs_are_never_split_by_spans() {
    let text = "*😀* `😀` [[😀]] ~~😀~~ 😀\n";
    let r = Highlighter::new().highlight_all(text);
    assert_invariants(text, &r.spans);
}

// ---------------------------------------------------------------------------
// Unterminated fences and front matter
// ---------------------------------------------------------------------------

#[test]
fn unterminated_fence_keeps_the_rest_of_the_document_as_code() {
    let text = "```\n# not a heading\n*not emphasis*\n";
    let spans = spans_of(text);
    assert!(
        spans.contains(&pair("# not a heading", CodeBlock)),
        "{spans:?}"
    );
    assert!(!spans.iter().any(|(_, k)| matches!(k, Emphasis)));
}

#[test]
fn fence_closed_only_by_a_longer_run() {
    let text = "````\n```\n# still code\n````\n# real heading\n";
    let spans = spans_of(text);
    assert!(
        spans.contains(&pair("# still code", CodeBlock)),
        "{spans:?}"
    );
    assert!(spans.contains(&pair("real heading", Heading { level: 1 })));
}

#[test]
fn tilde_fence_is_not_closed_by_backticks() {
    let text = "~~~\n```\n# code\n```\n~~~\n# after\n";
    let spans = spans_of(text);
    assert!(spans.contains(&pair("# code", CodeBlock)), "{spans:?}");
    assert!(spans.contains(&pair("after", Heading { level: 1 })));
}

#[test]
fn unclosed_front_matter_is_a_rule_and_not_a_block() {
    let text = "---\ntitle: never closed\n# Heading\n*x*";
    let spans = spans_of(text);
    assert!(
        spans.contains(&pair("Heading", Heading { level: 1 })),
        "{spans:?}"
    );
    assert!(spans.contains(&pair("x", Emphasis)));
}

#[test]
fn front_matter_with_crlf_closes() {
    let text = "---\r\ntitle: x\r\n---\r\n# Real\r\n";
    let spans = spans_of(text);
    assert!(
        spans.contains(&pair("Real", Heading { level: 1 })),
        "{spans:?}"
    );
}

#[test]
fn front_matter_closing_far_away_is_ignored() {
    // A `---` closer well past the scan window does not turn the first
    // line into front matter, so the heading below it stays a heading.
    let mut text = String::from("---\n");
    for _ in 0..1000 {
        text.push_str("filler\n");
    }
    text.push_str("---\n# after\n");
    let spans = spans_of(&text);
    assert!(
        spans.contains(&pair("after", Heading { level: 1 })),
        "{spans:?}"
    );
}

#[test]
fn closing_fence_at_end_of_text_without_newline() {
    let text = "```\ncode\n```";
    let spans = spans_of(text);
    assert!(spans.contains(&pair("code", CodeBlock)), "{spans:?}");
}

// ---------------------------------------------------------------------------
// Huge lines and documents
// ---------------------------------------------------------------------------

#[test]
fn huge_heading_line_is_one_marker_and_one_heading() {
    let text = format!("# {}\n", "word ".repeat(40_000));
    let r = Highlighter::new().highlight_all(&text);
    assert_eq!(r.spans.len(), 2, "{:?}", r.spans.len());
    assert_eq!(r.spans[0].range, Utf16Range::new(0, 2));
    assert_eq!(r.spans[1].range.start, 2);
    assert_eq!(r.spans[1].kind, Heading { level: 1 });
    assert_invariants(&text, &r.spans);
}

#[test]
fn huge_unclosed_emphasis_does_not_leak_past_its_line() {
    let text = format!("*{}\nnext *ok*\n", "x".repeat(100_000));
    let spans = spans_of(&text);
    assert!(spans.contains(&pair("ok", Emphasis)));
    assert!(!spans.iter().any(|(s, _)| s.contains('\n')));
}

#[test]
fn incremental_edit_on_a_huge_line_matches_full_pass() {
    let mut text = format!("# h\n{}\n*tail*\n", "a".repeat(20_000));
    let mut hl = Highlighter::new();
    let full = hl.highlight_all(&text);
    let mut model = full.spans;
    let pos = utf16_len("# h\n") + 10_000;
    let edit = replace(&mut text, pos, pos, "*");
    let r = hl.apply_edit(&text, edit);
    // Only the 20k line is restyled, not the whole document.
    assert!(r.range.len() < 20_100);
    model = apply_to_model(&model, edit, &r);
    assert_eq!(model, Highlighter::new().highlight_all(&text).spans);
}

// ---------------------------------------------------------------------------
// Incremental restyling against a full pass on a hostile corpus
// ---------------------------------------------------------------------------

#[test]
fn incremental_matches_full_for_every_edit_of_mixed_block_text() {
    check_every_edit("# T\r\n\r\n- a\r\n\t- b\r\n```\r\ncode\r\n```\r\n", 1);
}

#[test]
fn incremental_matches_full_for_unicode_and_inline_text() {
    check_every_edit("*😀* `👨\u{200d}👩` [[Cafe\u{301}]]\n> é 日本\n", 1);
}

#[test]
fn incremental_matches_full_for_unterminated_fence_and_front_matter() {
    check_every_edit("---\nkey: v\n# h\n```\n*c*\n- l\n", 1);
}

#[test]
fn incremental_matches_full_for_empty_and_blank_text() {
    check_every_edit("", 1);
    check_every_edit("\n\n", 1);
    check_every_edit("\r\n", 1);
}

#[test]
fn incremental_matches_full_for_a_long_line_sampled_positions() {
    let base = format!("# {}\n", "ab *cd* ".repeat(200));
    check_every_edit(&base, 97);
}

// ---------------------------------------------------------------------------
// Spans helpers and contracts
// ---------------------------------------------------------------------------

#[test]
fn greyed_kinds_are_exactly_the_syntax_like_ones() {
    let g = |k| StyleSpan::new(Utf16Range::new(0, 1), k).is_greyed();
    assert!(g(Syntax));
    assert!(g(HeadingMarker { level: 3 }));
    assert!(g(ListMarker));
    assert!(g(LinkUrl));
    for k in [
        Heading { level: 1 },
        Strong,
        Emphasis,
        Strikethrough,
        InlineCode,
        CodeBlock,
        BlockQuote,
        LinkText,
        HorizontalRule,
    ] {
        assert!(!g(k), "{k:?} should not be greyed");
    }
}

#[test]
fn part_of_speech_tags_are_case_sensitive() {
    assert_eq!(PartOfSpeech::from_nl_tag("noun"), None);
    assert_eq!(PartOfSpeech::from_nl_tag(""), None);
    assert_eq!(
        PartOfSpeech::from_nl_tag("Adjective"),
        Some(PartOfSpeech::Adjective)
    );
    assert_eq!(PartOfSpeech::ALL.len(), 5);
}

// ---------------------------------------------------------------------------
// Focus mode on odd text
// ---------------------------------------------------------------------------

#[test]
fn focus_on_empty_paragraphs_between_newlines() {
    let t = "a\n\nb";
    assert_eq!(
        focus_range(t, 2, FocusUnit::Paragraph).unwrap(),
        Utf16Range::new(2, 2)
    );
    assert_eq!(
        focus_range(t, 2, FocusUnit::Sentence).unwrap(),
        Utf16Range::new(2, 2)
    );
    assert_eq!(
        focus_range(t, 4, FocusUnit::Sentence).unwrap(),
        Utf16Range::new(3, 4)
    );
}

#[test]
fn focus_caret_at_start_of_next_sentence_belongs_to_it() {
    // "A. B." — offset 3 is the 'B'.
    assert_eq!(
        focus_range("A. B.", 3, FocusUnit::Sentence).unwrap(),
        Utf16Range::new(3, 5)
    );
    assert_eq!(
        focus_range("A. B.", 2, FocusUnit::Sentence).unwrap(),
        Utf16Range::new(0, 3)
    );
}

#[test]
fn focus_rejects_offsets_inside_surrogate_pairs_and_past_the_end() {
    let t = "😀 hi";
    assert!(focus_range(t, 1, FocusUnit::Sentence).is_err());
    assert!(focus_range(t, 99, FocusUnit::Paragraph).is_err());
    assert_eq!(
        focus_range(t, utf16_len(t), FocusUnit::Sentence).unwrap(),
        Utf16Range::new(0, utf16_len(t))
    );
}

#[test]
fn focus_on_a_huge_paragraph_returns_a_valid_range() {
    let t = format!("{}. end", "word ".repeat(50_000));
    let caret = utf16_len(&t) - 2;
    let r = focus_range(&t, caret, FocusUnit::Sentence).unwrap();
    assert!(r.start <= caret && caret <= r.end);
    assert_eq!(r.end, utf16_len(&t));
}

// ---------------------------------------------------------------------------
// HTML preview on odd input
// ---------------------------------------------------------------------------

#[test]
fn html_of_empty_input_is_empty() {
    assert_eq!(to_html(""), "");
}

#[test]
fn html_unterminated_fence_renders_as_code_to_the_end() {
    let html = to_html("```\n# not heading\n");
    assert!(html.contains("<pre><code>"), "{html}");
    assert!(!html.contains("<h1>"), "{html}");
}

#[test]
fn html_deeply_nested_lists_do_not_overflow_the_stack_on_moderate_depth() {
    let mut md = String::new();
    for d in 0..60 {
        md.push_str(&" ".repeat(d * 2));
        md.push_str("- item\n");
    }
    let html = to_html(&md);
    assert_eq!(html.matches("<li>").count(), 60);
}

#[test]
fn html_keeps_zwj_emoji_and_crlf_text() {
    let html = to_html("# 👨\u{200d}👩\u{200d}👧\r\n\r\nbody\r\n");
    assert!(html.contains("👨\u{200d}👩\u{200d}👧"));
    assert!(html.contains("<h1>"));
}
