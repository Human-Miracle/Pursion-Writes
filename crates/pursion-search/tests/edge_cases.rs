//! Edge-case tests for `pursion-search`: empty and huge inputs, CRLF, tabs,
//! emoji/ZWJ/combining marks, NFD names, deeply nested or unterminated
//! links and fences, very long wiki links, worker ordering under concurrent
//! senders, and reply callbacks that run on the worker thread.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use pursion_core::text::{utf16_len, Utf16Range};
use pursion_search::fuzzy::FuzzyMatcher;
use pursion_search::index::SearchIndex;
use pursion_search::links::{parse_links, LinkGraph, LinkTarget};
use pursion_search::worker::{IndexRequest, IndexWorker};

fn slice16(s: &str, r: Utf16Range) -> String {
    let u: Vec<u16> = s.encode_utf16().collect();
    String::from_utf16_lossy(&u[r.start..r.end])
}

fn index_of(docs: &[(&str, &str)]) -> SearchIndex {
    let mut i = SearchIndex::new();
    for (p, t) in docs {
        i.upsert(Path::new(p), t);
    }
    i
}

fn targets(text: &str) -> Vec<LinkTarget> {
    parse_links(text).into_iter().map(|l| l.target).collect()
}

fn wiki(s: &str) -> LinkTarget {
    LinkTarget::Wiki(s.into())
}

// ---------------------------------------------------------------------------
// Fuzzy matching
// ---------------------------------------------------------------------------

#[test]
fn fuzzy_empty_candidate_list_matches_nothing() {
    let mut m = FuzzyMatcher::new();
    let none: [&str; 0] = [];
    assert!(m.match_list("abc", &none).is_empty());
    assert!(m.match_list("", &none).is_empty());
}

#[test]
fn fuzzy_blank_query_returns_everything_in_order() {
    let mut m = FuzzyMatcher::new();
    let cands = ["b.md", "a.md", "c.md"];
    let hits = m.match_list("   \t ", &cands);
    let idx: Vec<_> = hits.iter().map(|h| h.index).collect();
    assert_eq!(idx, vec![0, 1, 2]);
    assert!(hits.iter().all(|h| h.score == 0 && h.positions.is_empty()));
}

#[test]
fn fuzzy_query_longer_than_candidate_does_not_match() {
    let mut m = FuzzyMatcher::new();
    assert!(m.match_list("abcdefgh", &["abc"]).is_empty());
}

#[test]
fn fuzzy_smart_case_uppercase_query_is_case_sensitive() {
    let mut m = FuzzyMatcher::new();
    assert!(m.match_list("Pursion", &["pursion.md"]).is_empty());
    assert_eq!(m.match_list("pursion", &["Pursion.md"]).len(), 1);
}

#[test]
fn fuzzy_ties_keep_candidate_order() {
    let mut m = FuzzyMatcher::new();
    let hits = m.match_list("note", &["note.md", "note.md", "x/note.md"]);
    let order: Vec<_> = hits.iter().map(|h| h.index).collect();
    assert_eq!(hits.len(), 3);
    // Equal-score duplicates keep their original order.
    let dup_pos: Vec<_> = order.iter().filter(|&&i| i < 2).collect();
    assert_eq!(dup_pos, vec![&0, &1]);
}

#[test]
fn fuzzy_accepts_owned_strings_and_str_slices() {
    let mut m = FuzzyMatcher::new();
    let owned: Vec<String> = vec!["alpha.md".into(), "beta.md".into()];
    assert_eq!(m.match_list("beta", &owned)[0].index, 1);
    assert_eq!(m.match_list("alpha", owned.as_slice())[0].index, 0);
}

#[test]
fn fuzzy_huge_candidate_positions_are_ascending_and_in_bounds() {
    let mut m = FuzzyMatcher::new();
    let long = format!("{}needle😀{}.md", "x".repeat(100_000), "é".repeat(5000));
    let hits = m.match_list("needle", std::slice::from_ref(&long));
    assert_eq!(hits.len(), 1);
    let p = &hits[0].positions;
    assert_eq!(p.len(), 6);
    assert!(p.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(slice16(&long, Utf16Range::new(p[0], p[0] + 1)), "n");
    assert!(*p.last().unwrap() < utf16_len(&long));
}

#[test]
fn fuzzy_tab_and_newline_in_candidate() {
    let mut m = FuzzyMatcher::new();
    let hits = m.match_list("ab", &["a\tb.md"]);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].positions, vec![0, 2]);
}

#[test]
fn fuzzy_zwj_and_combining_in_candidate_stay_in_bounds() {
    let mut m = FuzzyMatcher::new();
    let cands = [
        "👨\u{200d}👩\u{200d}👧 family/kid.md",
        "Cafe\u{301}/x.md",
        "Cafe\u{301}\u{301}\u{301}/y.md",
    ];
    for q in ["kid", "x", "y", "cafe", "fam"] {
        for h in m.match_list(q, &cands) {
            let len = utf16_len(cands[h.index]);
            assert!(h.positions.iter().all(|&p| p < len), "{q} {h:?}");
            assert!(h.positions.windows(2).all(|w| w[0] < w[1]), "{q} {h:?}");
        }
    }
}

#[test]
fn fuzzy_no_panic_on_query_with_only_combining_marks() {
    let mut m = FuzzyMatcher::new();
    let _ = m.match_list("\u{301}", &["Cafe\u{301}.md", "plain.md"]);
    let _ = m.match_list("\u{200d}", &["👨\u{200d}👩.md"]);
}

// ---------------------------------------------------------------------------
// Full-text index: empty, huge, CRLF, tabs, emoji
// ---------------------------------------------------------------------------

#[test]
fn index_empty_document_is_indexed_but_never_matches() {
    let mut i = SearchIndex::new();
    i.upsert(Path::new("/v/empty.md"), "");
    assert_eq!(i.len(), 1);
    assert!(i.search("anything", 10).is_empty());
}

#[test]
fn index_match_at_end_of_a_one_megabyte_line_is_windowed() {
    let line = format!("{}tail-needle", "a".repeat(1_000_000));
    let i = index_of(&[("/v/a.md", &line)]);
    let h = i.search("tail-needle", 5);
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].range, Utf16Range::new(1_000_000, 1_000_011));
    assert!(h[0].snippet.chars().count() <= 120);
    assert_eq!(slice16(&h[0].snippet, h[0].snippet_range), "tail-needle");
}

#[test]
fn index_query_longer_than_snippet_window_still_slices_exactly() {
    let text = "z".repeat(300);
    let i = index_of(&[("/v/a.md", &text)]);
    let q = "z".repeat(200);
    let h = i.search(&q, 10);
    assert_eq!(h.len(), 1);
    // The 200-char match is wider than the 120-char window: the snippet is
    // clipped to the window and the highlight covers what is visible.
    let hit = &h[0];
    assert!(hit.snippet.chars().count() <= 120);
    let shown = slice16(&hit.snippet, hit.snippet_range);
    assert!(
        !shown.is_empty() && shown.chars().all(|c| c == 'z'),
        "{shown:?}"
    );
}

#[test]
fn index_exact_120_char_line_is_not_windowed() {
    let line = format!("{}hit", "a".repeat(117));
    assert_eq!(line.chars().count(), 120);
    let i = index_of(&[("/v/a.md", &line)]);
    let h = i.search("hit", 5);
    assert_eq!(h[0].snippet, line);
    assert_eq!(h[0].snippet_range, Utf16Range::new(117, 120));
}

#[test]
fn index_crlf_document_with_matches_on_every_line() {
    let i = index_of(&[("/v/a.md", "x\r\nfoo\r\n\r\nfoo bar\r\n")]);
    let h = i.search("foo", 10);
    assert_eq!(h.len(), 2);
    assert_eq!((h[0].line, h[0].range), (1, Utf16Range::new(3, 6)));
    assert_eq!((h[1].line, h[1].range), (3, Utf16Range::new(10, 13)));
    assert_eq!(h[1].snippet, "foo bar");
}

#[test]
fn index_tabs_in_query_and_text_match_literally() {
    let i = index_of(&[("/v/a.md", "a\tb\t\tc")]);
    // Whitespace-only queries return nothing (documented contract).
    assert!(i.search("\t\t", 10).is_empty());
    let h = i.search("b\t\t", 10);
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].range, Utf16Range::new(2, 5));
    assert_eq!(i.search("a\tb", 10).len(), 1);
}

#[test]
fn index_emoji_and_zwj_offsets_are_utf16() {
    let text = "👨\u{200d}👩\u{200d}👧 target 😀 target";
    let i = index_of(&[("/v/a.md", text)]);
    let h = i.search("target", 10);
    assert_eq!(h.len(), 2);
    assert_eq!(h[0].range, Utf16Range::new(9, 15));
    assert_eq!(h[1].range, Utf16Range::new(19, 25));
    assert_eq!(slice16(text, h[1].range), "target");
    // The snippet is the whole line, so its range is relative to the line start.
    assert_eq!(h[1].snippet_range, Utf16Range::new(19, 25));
}

#[test]
fn index_combining_mark_text_matches_nfd_query() {
    let i = index_of(&[("/v/a.md", "Cafe\u{301} menu")]);
    let h = i.search("Cafe\u{301}", 10);
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].range, Utf16Range::new(0, 5));
    assert_eq!(i.search("menu", 10)[0].range, Utf16Range::new(6, 10));
}

#[test]
#[ignore = "BUG: SearchIndex compares raw code points, so an NFC query (\"café\") does not find NFD text (\"cafe\u{301}\"), which is how macOS stores names and often pasted text"]
fn index_nfc_query_finds_nfd_text() {
    let i = index_of(&[("/v/a.md", "Cafe\u{301} menu")]);
    assert_eq!(i.search("caf\u{e9}", 10).len(), 1);
}

#[test]
fn index_huge_document_many_matches_respects_limit() {
    let mut text = String::new();
    for n in 0..20_000 {
        text.push_str("line with x\n");
        if n % 1000 == 0 {
            text.push_str("x x x\n");
        }
    }
    let i = index_of(&[("/v/big.md", &text)]);
    let h = i.search("x", 100);
    assert_eq!(h.len(), 100);
    assert!(h.windows(2).all(|w| w[0].range.start < w[1].range.start));
    assert_eq!(i.search("x", usize::MAX).len(), 20_060);
}

#[test]
fn index_hits_are_ordered_by_path_across_documents() {
    let i = index_of(&[("/v/c.md", "k"), ("/v/a.md", "k k"), ("/v/b.md", "k")]);
    let paths: Vec<_> = i.search("k", 10).into_iter().map(|h| h.path).collect();
    assert_eq!(
        paths,
        vec![
            PathBuf::from("/v/a.md"),
            PathBuf::from("/v/a.md"),
            PathBuf::from("/v/b.md"),
            PathBuf::from("/v/c.md"),
        ]
    );
}

#[test]
fn index_query_with_whitespace_inside_matches_across_spaces_only() {
    let i = index_of(&[("/v/a.md", "one two\nthree")]);
    assert_eq!(i.search("one two", 5).len(), 1);
    assert!(i.search("two\nthree", 5).is_empty());
    assert!(i.search("\r", 5).is_empty());
}

#[test]
fn index_rename_onto_existing_path_replaces_it() {
    let mut i = index_of(&[("/v/a.md", "alpha"), ("/v/b.md", "beta")]);
    i.rename(Path::new("/v/a.md"), Path::new("/v/b.md"));
    assert_eq!(i.len(), 1);
    assert!(i.search("beta", 5).is_empty());
    assert_eq!(i.search("alpha", 5)[0].path, Path::new("/v/b.md"));
}

// ---------------------------------------------------------------------------
// Links: unterminated, nested, very long, escapes
// ---------------------------------------------------------------------------

#[test]
fn very_long_wiki_link_parses_in_full() {
    let name = "n".repeat(20_000);
    let text = format!("start [[{name}]] end");
    let links = parse_links(&text);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target, LinkTarget::Wiki(name));
    assert_eq!(links[0].range, Utf16Range::new(6, 6 + 4 + 20_000));
}

#[test]
fn wiki_link_with_unclosed_open_is_skipped_for_the_next_one() {
    assert_eq!(targets("[[a [[b]]"), vec![wiki("b")]);
}

#[test]
fn triple_brackets_resolve_to_the_inner_name() {
    assert_eq!(targets("[[[a]]]"), vec![wiki("a")]);
}

#[test]
fn deeply_nested_open_brackets_do_not_panic_or_link() {
    let text = "[".repeat(5000);
    assert!(parse_links(&text).is_empty());
    let text = format!("{}x]({}", "[".repeat(3000), "a.md");
    let _ = parse_links(&text);
}

#[test]
fn escaped_backslash_does_not_escape_the_following_bracket() {
    // `\\` is a literal backslash, so `[[a]]` after it is a real link.
    assert_eq!(targets("\\\\[[a]]"), vec![wiki("a")]);
}

#[test]
fn backslash_at_end_of_line_is_harmless() {
    assert!(parse_links("trailing\\").is_empty());
    assert_eq!(targets("\\\n[[x]]"), vec![wiki("x")]);
}

#[test]
fn fence_info_string_with_backtick_is_not_a_fence() {
    assert_eq!(targets("```a`b\n[[c]]"), vec![wiki("c")]);
}

#[test]
fn fence_inside_a_list_item_with_tilde_hides_links() {
    assert_eq!(
        targets("- item\n  ~~~\n  [[hidden]]\n  ~~~\n[[shown]]"),
        vec![wiki("shown")]
    );
}

#[test]
fn unbalanced_parens_in_path_link_are_not_a_link() {
    assert!(targets("[a](b(c.md)").is_empty());
    assert_eq!(
        targets("[a](b(c).md)"),
        vec![LinkTarget::Path("b(c).md".into())]
    );
}

#[test]
fn path_links_with_emoji_and_percent_escapes() {
    assert_eq!(
        targets("[x](📝%20notes/😀.md)"),
        vec![LinkTarget::Path("📝 notes/😀.md".into())]
    );
}

#[test]
fn wiki_with_empty_heading_and_whitespace_name() {
    let l = parse_links("[[Note#]] [[   ]]");
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].target, wiki("Note"));
    assert_eq!(l[0].heading, None);
}

#[test]
fn inline_code_with_longer_run_closes_only_on_same_length() {
    // Double-backtick span holds a single backtick; the [[b]] after is live.
    assert_eq!(targets("``a ` b`` [[b]]"), vec![wiki("b")]);
    // A run of three never closes a run of one, so the single backtick is
    // literal and [[c]] stays live.
    assert_eq!(targets("`a ``` [[c]]"), vec![wiki("c")]);
}

#[test]
fn utf16_ranges_for_links_after_huge_multibyte_prefix() {
    let prefix = "日".repeat(10_000);
    let text = format!("{prefix}[[x]]");
    let l = parse_links(&text);
    assert_eq!(l[0].range, Utf16Range::new(10_000, 10_005));
}

#[test]
fn links_across_crlf_lines_keep_ranges_on_the_right_line() {
    let l = parse_links("[[a]]\r\n[[b]]\r\n");
    assert_eq!(l[0].range, Utf16Range::new(0, 5));
    assert_eq!(l[1].range, Utf16Range::new(7, 12));
}

// ---------------------------------------------------------------------------
// Link graph resolution edges
// ---------------------------------------------------------------------------

#[test]
fn wiki_with_folder_suffix_resolves_by_trailing_components() {
    let mut g = LinkGraph::new();
    g.update(Path::new("/v/index.md"), "[[a/b]] [[b]]");
    // Both links resolve to a/b.md; only the stem link resolves to c/b.md.
    assert_eq!(g.backlinks(Path::new("/v/x/a/b.md")).len(), 2);
    assert_eq!(g.backlinks(Path::new("/v/x/c/b.md")).len(), 1);
}

#[test]
fn wiki_name_slash_and_empty_targets_do_not_match_everything() {
    let mut g = LinkGraph::new();
    g.update(Path::new("/v/index.md"), "[[/]] [[a]]");
    assert!(g.backlinks(Path::new("/v/any.md")).is_empty());
}

#[test]
fn updating_a_note_replaces_its_outgoing_links() {
    let mut g = LinkGraph::new();
    g.update(Path::new("/v/a.md"), "[[x]] [[y]]");
    assert_eq!(g.outgoing(Path::new("/v/a.md")).len(), 2);
    g.update(Path::new("/v/a.md"), "[[z]]");
    assert_eq!(g.outgoing(Path::new("/v/a.md")).len(), 1);
    g.remove(Path::new("/v/never.md"));
}

#[test]
#[ignore = "BUG: link resolution compares raw paths and names, so an NFD wiki link ([[Cafe\u{301}]]) does not resolve to a note stored as NFC (\"Café.md\")"]
fn nfd_wiki_link_resolves_to_nfc_note() {
    let mut g = LinkGraph::new();
    g.update(Path::new("/v/index.md"), "[[Cafe\u{301}]]");
    assert_eq!(g.backlinks(Path::new("/v/Caf\u{e9}.md")).len(), 1);
}

// ---------------------------------------------------------------------------
// Worker: ordering, concurrency, reply thread, drop drains
// ---------------------------------------------------------------------------

fn search_blocking(w: &IndexWorker, q: &str, limit: usize) -> Vec<pursion_search::SearchHit> {
    let (tx, rx) = mpsc::channel();
    assert!(w.send(IndexRequest::Search {
        query: q.into(),
        limit,
        reply: Box::new(move |h| {
            let _ = tx.send(h);
        }),
    }));
    rx.recv_timeout(Duration::from_secs(10)).unwrap()
}

#[test]
fn concurrent_senders_all_land_and_removals_apply_in_order() {
    let w = IndexWorker::spawn().unwrap();
    std::thread::scope(|s| {
        for t in 0..4 {
            let w = &w;
            s.spawn(move || {
                for n in 0..100 {
                    let p = format!("/v/t{t}-{n:03}.md");
                    assert!(w.send(IndexRequest::Upsert {
                        path: p.clone().into(),
                        text: "needle".into(),
                    }));
                    if n % 2 == 0 {
                        assert!(w.send(IndexRequest::Remove { path: p.into() }));
                    }
                }
            });
        }
    });
    // Each sender's Remove follows its own Upsert, so 200 notes remain.
    assert_eq!(search_blocking(&w, "needle", 10_000).len(), 200);
}

#[test]
fn same_path_from_many_threads_ends_with_one_of_the_written_texts() {
    let w = IndexWorker::spawn().unwrap();
    std::thread::scope(|s| {
        for t in 0..4 {
            let w = &w;
            s.spawn(move || {
                for n in 0..50 {
                    assert!(w.send(IndexRequest::Upsert {
                        path: "/v/shared.md".into(),
                        text: format!("writer{t} rev{n}"),
                    }));
                }
            });
        }
    });
    let hits = search_blocking(&w, "writer", 100);
    assert_eq!(hits.len(), 1);
    assert!(hits[0].snippet.starts_with("writer"));
}

#[test]
fn reply_callbacks_run_on_the_worker_thread() {
    let w = IndexWorker::spawn().unwrap();
    let (tx, rx) = mpsc::channel();
    assert!(w.send(IndexRequest::Search {
        query: "x".into(),
        limit: 1,
        reply: Box::new(move |_| {
            let name = std::thread::current().name().map(str::to_owned);
            let _ = tx.send(name);
        }),
    }));
    let name = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(name.as_deref(), Some("pursion-index"));
}

#[test]
fn dropping_the_worker_drains_queued_requests_first() {
    let w = IndexWorker::spawn().unwrap();
    for n in 0..300 {
        assert!(w.send(IndexRequest::Upsert {
            path: format!("/v/{n}.md").into(),
            text: "queued".into(),
        }));
    }
    let (tx, rx) = mpsc::channel();
    assert!(w.send(IndexRequest::Search {
        query: "queued".into(),
        limit: 1000,
        reply: Box::new(move |h| {
            let _ = tx.send(h.len());
        }),
    }));
    // Drop joins the thread, which processes everything already queued.
    drop(w);
    assert_eq!(rx.try_recv().unwrap(), 300);
}

#[test]
fn worker_indexes_a_five_megabyte_note() {
    let w = IndexWorker::spawn().unwrap();
    let text = format!("{}NEEDLE\n", "lorem ipsum ".repeat(400_000));
    assert!(w.send(IndexRequest::Upsert {
        path: "/v/big.md".into(),
        text,
    }));
    let hits = search_blocking(&w, "needle", 5);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].line, 0);
}

#[test]
fn worker_backlinks_follow_upsert_of_a_linking_note_and_its_removal() {
    let w = IndexWorker::spawn().unwrap();
    assert!(w.send(IndexRequest::Upsert {
        path: "/v/src.md".into(),
        text: "see [[Target]]".into(),
    }));
    let (tx, rx) = mpsc::channel();
    assert!(w.send(IndexRequest::Backlinks {
        path: "/v/Target.md".into(),
        reply: Box::new(move |b| {
            let _ = tx.send(b.len());
        }),
    }));
    assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), 1);

    assert!(w.send(IndexRequest::Remove {
        path: "/v/src.md".into(),
    }));
    let (tx, rx) = mpsc::channel();
    assert!(w.send(IndexRequest::Backlinks {
        path: "/v/Target.md".into(),
        reply: Box::new(move |b| {
            let _ = tx.send(b.len());
        }),
    }));
    assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), 0);
}

#[test]
fn request_debug_output_names_the_path_not_the_body() {
    let r = IndexRequest::Upsert {
        path: "/v/a.md".into(),
        text: "secret body".into(),
    };
    let s = format!("{r:?}");
    assert!(s.contains("/v/a.md"));
    assert!(!s.contains("secret body"));
    let q = IndexRequest::Search {
        query: "q".into(),
        limit: 1,
        reply: Box::new(|_| {}),
    };
    assert_eq!(format!("{q:?}"), "Search(\"q\")");
}
