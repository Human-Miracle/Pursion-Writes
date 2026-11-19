//! `PURSION_INTEGRATION_SELFTEST=1` (with `PURSION_LIBRARY=<scratch copy>`):
//! checks that the library, the writing modes and the view features work
//! together. It runs the menu check ([`crate::menu_selftest`]), then
//! switches notes through the library, Quick Open and Search with Focus /
//! Syntax Highlight on (overlays must be repainted for the new note, with
//! nothing stale), with the preview up (it must show the new note; a search
//! match closes it so the match shows), changes the font size with Focus
//! on (overlays and typewriter centring must follow), and checks the
//! Focus/Typewriter interplay. Lines start with `integration:`; lines
//! ending in `FAIL` are failures. It writes `int-*.md` fixtures into the
//! library and removes them, then quits.

use std::path::{Path, PathBuf};

use objc2::MainThreadOnly;
use objc2_app_kit::NSApplication;
use objc2_foundation::NSRange;
use pursion_style::FocusUnit;

use crate::delegate::{with_app, AppDelegate};
use crate::library;
use crate::library_selftest::after_closure;
use crate::pos::PosKinds;

pub const ENV_VAR: &str = "PURSION_INTEGRATION_SELFTEST";

const NOTE_A: &str = "# Alpha\n\nThe first sentence of alpha is short. The second sentence of \
alpha is a little longer than the first one. A third one ends the paragraph.\n\nAnother \
paragraph follows here, with *emphasis* and a [link](https://example.com). It has two \
sentences.\n";
const NOTE_B: &str = "# Bravo\n\nBravo starts with a quiet line. Writers write words \
slowly and carefully.\n\n- a list item about bright colours\n- another item\n";
const NOTE_C: &str = "# Charlie\n\nNothing to see in the first paragraph. Really nothing.\n\n\
The zebra runs quickly across the wide plain. A second zebra follows.\n";

fn check(ok: bool, what: &str) {
    eprintln!("integration: {what}: {}", if ok { "ok" } else { "FAIL" });
}

fn root() -> PathBuf {
    library::library_root().unwrap_or_default()
}

fn note(name: &str) -> PathBuf {
    root().join(format!("{name}.md"))
}

fn is_open(app: &AppDelegate, path: &Path) -> bool {
    app.document_path()
        .and_then(|p| std::fs::canonicalize(p).ok())
        == std::fs::canonicalize(path).ok()
}

/// Schedules the steps when the env var is set.
pub fn schedule_from_env() {
    if std::env::var_os(ENV_VAR).is_none() {
        return;
    }
    after_closure(0.8, || with_app(step_menu));
    after_closure(1.8, || with_app(step_focus_switch));
    after_closure(2.4, || with_app(step_pos_switch));
    after_closure(3.2, || with_app(step_search_open));
    after_closure(3.6, || with_app(step_preview_on));
    after_closure(4.2, || with_app(step_preview_switch));
    after_closure(4.8, || with_app(step_preview_follows));
    after_closure(5.4, || with_app(step_preview_search));
    after_closure(5.8, || with_app(step_font_size));
    after_closure(6.4, || with_app(step_font_size_check));
    after_closure(6.8, || with_app(step_typewriter_interplay));
    after_closure(7.2, || with_app(step_cleanup));
}

fn step_menu(app: &AppDelegate) {
    crate::menu_selftest::check_menu(app);
    crate::menu_selftest::check_key_equivalents(app);
    check(library::library_root().is_some(), "library open");
    for (name, text) in [("int-a", NOTE_A), ("int-b", NOTE_B), ("int-c", NOTE_C)] {
        let _ = std::fs::write(note(name), text);
    }
}

/// Every offset of the open note follows the focus rule: dimmed outside
/// the focus range, not dimmed inside it.
fn focus_rule_holds(app: &AppDelegate, label: &str) {
    let Some(editor) = app.editor() else { return };
    let string = editor.text_view.string();
    let selection = editor.text_view.selectedRange();
    let focus = crate::focus::focus_for_selection(&string, selection, FocusUnit::Sentence);
    let (start, end) = (focus.location, focus.location + focus.length);
    let len = string.length();
    let (mut outside_ok, mut inside_ok) = (true, true);
    for at in 0..len {
        let dimmed = crate::overlay::override_at(at) == Some(true);
        if (start..end).contains(&at) {
            inside_ok &= !dimmed;
        } else {
            outside_ok &= dimmed;
        }
    }
    eprintln!("integration: {label}: focus {start}..{end} of {len}");
    check(outside_ok, &format!("{label}: outside focus dimmed"));
    check(inside_ok, &format!("{label}: focus not dimmed"));
}

/// `(dimmed offsets, other overrides)` over the whole note.
fn overrides(app: &AppDelegate) -> (usize, usize) {
    let len = app.editor().map_or(0, |e| e.text_view.string().length());
    (0..len).fold((0, 0), |(d, c), at| match crate::overlay::override_at(at) {
        Some(true) => (d + 1, c),
        Some(false) => (d, c + 1),
        None => (d, c),
    })
}

fn caret_at_top(app: &AppDelegate) -> bool {
    app.editor().is_some_and(|e| {
        e.text_view.selectedRange() == NSRange::new(0, 0)
            && (!e.typewriter() && e.clip_view().bounds().origin.y == 0.0 || e.typewriter())
    })
}

fn step_focus_switch(app: &AppDelegate) {
    crate::overlay::apply_for_selftest(|s| {
        s.focus = true;
        s.unit = FocusUnit::Sentence;
        s.typewriter = false;
        s.pos = PosKinds::default();
    });
    check(
        library::open_note(app, &note("int-a"), None) && is_open(app, &note("int-a")),
        "library opens int-a",
    );
    check(caret_at_top(app), "int-a: caret at the start");
    focus_rule_holds(app, "int-a (library)");
    // Move into the second paragraph, then switch notes via Quick Open.
    if let Some(editor) = app.editor() {
        let at = NOTE_A
            .find("Another")
            .map_or(0, |b| NOTE_A[..b].encode_utf16().count());
        editor.text_view.setSelectedRange(NSRange::new(at + 3, 0));
    }
    crate::switcher::show_for_harness(app, "int-b", false);
    crate::switcher::press_return(app);
    check(is_open(app, &note("int-b")), "quick open switches to int-b");
    check(caret_at_top(app), "int-b: caret at the start");
    focus_rule_holds(app, "int-b (quick open)");
    check(
        app.editor().is_some_and(|e| e.typewriter()),
        "focus implies typewriter centring",
    );
}

fn step_pos_switch(app: &AppDelegate) {
    crate::overlay::apply_for_selftest(|s| {
        s.focus = false;
        s.pos = PosKinds::all();
    });
    check(
        app.editor().is_some_and(|e| !e.typewriter()),
        "focus off returns to the typewriter setting (off)",
    );
    let (dimmed, coloured) = overrides(app);
    eprintln!("integration: int-b with syntax: {dimmed} dimmed, {coloured} coloured");
    check(dimmed == 0, "int-b: focus dimming cleared");
    check(coloured > 0, "int-b: parts of speech coloured");
    crate::search_panel::show_for_harness(app, "zebra", false);
}

fn step_search_open(app: &AppDelegate) {
    check(
        crate::search_panel::hit_count() >= 1,
        "search finds zebra in int-c",
    );
    crate::search_panel::press_return(app);
    check(is_open(app, &note("int-c")), "search switches to int-c");
    check(selected_text(app) == "zebra", "search selects the match");
    let (dimmed, coloured) = overrides(app);
    eprintln!("integration: int-c with syntax: {dimmed} dimmed, {coloured} coloured");
    check(dimmed == 0 && coloured > 0, "int-c: fresh syntax colours");
    // Nothing coloured past the end of the shorter note survives.
    check(
        app.editor().is_some_and(|e| {
            let len = e.text_view.string().length();
            crate::overlay::override_at(len).is_none()
        }),
        "int-c: no override past the end",
    );
}

fn selected_text(app: &AppDelegate) -> String {
    let Some(editor) = app.editor() else {
        return String::new();
    };
    let r = editor.text_view.selectedRange();
    let text = app.document_text().unwrap_or_default();
    let units: Vec<u16> = text.encode_utf16().collect();
    units
        .get(r.location..r.location + r.length)
        .map(String::from_utf16_lossy)
        .unwrap_or_default()
}

fn step_preview_on(app: &AppDelegate) {
    crate::overlay::apply_for_selftest(|s| s.pos = PosKinds::default());
    app.toggle_preview();
}

fn step_preview_switch(app: &AppDelegate) {
    let preview = app.preview();
    check(
        preview.is_some_and(|p| p.is_visible() && p.rendered() == (NOTE_C.to_owned(), true)),
        "preview shows int-c",
    );
    check(
        library::open_note(app, &note("int-a"), None),
        "library opens int-a with the preview up",
    );
}

fn step_preview_follows(app: &AppDelegate) {
    check(
        app.preview()
            .is_some_and(|p| p.is_visible() && p.rendered() == (NOTE_A.to_owned(), true)),
        "preview follows the note switch to int-a",
    );
    crate::search_panel::show_for_harness(app, "zebra", false);
}

fn step_preview_search(app: &AppDelegate) {
    crate::search_panel::press_return(app);
    check(is_open(app, &note("int-c")), "search opens int-c");
    check(
        app.preview().is_some_and(|p| !p.is_visible()),
        "a search match closes the preview",
    );
    check(selected_text(app) == "zebra", "the match is selected");
    let responder_is_editor = app
        .window()
        .and_then(|w| w.firstResponder())
        .is_some_and(|r| {
            app.editor().is_some_and(|e| {
                std::ptr::eq(
                    &*r as *const _ as *const u8,
                    &*e.text_view as *const _ as *const u8,
                )
            })
        });
    check(responder_is_editor, "the editor has keyboard focus");
}

fn step_font_size(app: &AppDelegate) {
    crate::overlay::apply_for_selftest(|s| {
        s.focus = true;
        s.unit = FocusUnit::Sentence;
    });
    if let Some(editor) = app.editor() {
        let caret = editor.text_view.selectedRange().location;
        editor.text_view.setSelectedRange(NSRange::new(caret, 0));
    }
    app.set_font_size(app.font_size() + 4.0, false);
}

fn step_font_size_check(app: &AppDelegate) {
    let Some(editor) = app.editor() else { return };
    check(
        editor.layout().font_size == app.font_size(),
        "layout rebuilt at the new size",
    );
    focus_rule_holds(app, "int-c after font size change");
    let caret = editor.text_view.selectedRange().location;
    let clip = editor.clip_view().bounds();
    match crate::typewriter::caret_line_rect(&editor.text_view, caret) {
        Some(line) => {
            let mid = line.origin.y + line.size.height / 2.0;
            let centre = clip.origin.y + clip.size.height / 2.0;
            eprintln!("integration: caret line mid {mid:.1}, viewport centre {centre:.1}");
            check(
                (mid - centre).abs() <= 1.0,
                "caret line centred after font size change",
            );
        }
        None => check(false, "caret line rect"),
    }
    app.set_font_size(app.font_size() - 4.0, false);
}

fn step_typewriter_interplay(app: &AppDelegate) {
    let Some(editor) = app.editor() else { return };
    let mut seen = Vec::new();
    for (focus, typewriter) in [(false, false), (false, true), (true, false), (true, true)] {
        crate::overlay::apply_for_selftest(|s| {
            s.focus = focus;
            s.typewriter = typewriter;
        });
        seen.push(editor.typewriter() == (focus || typewriter));
    }
    crate::overlay::apply_for_selftest(|s| {
        s.focus = false;
        s.typewriter = false;
    });
    check(
        seen.iter().all(|&ok| ok) && !editor.typewriter(),
        "typewriter centring = Typewriter Mode or Focus Mode",
    );
}

fn step_cleanup(app: &AppDelegate) {
    // Leave the fixtures first, so deleting them changes no open note
    // (an untitled note: New would create a file in the library).
    if app.confirm_replace() {
        library::new_untitled_note(app);
    }
    for name in ["int-a", "int-b", "int-c"] {
        let _ = std::fs::remove_file(note(name));
    }
    eprintln!("integration: done");
    NSApplication::sharedApplication(app.mtm()).terminate(None);
}
