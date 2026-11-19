//! Dev aids for the library UI.
//!
//! * `PURSION_LIBRARY=<dir>` opens `<dir>` as the library at launch (sidebar
//!   visible, not remembered).
//! * `PURSION_QUICKOPEN=<query>` / `PURSION_SEARCH=<query>` open the panels
//!   shortly after launch; `PURSION_SNAPSHOT_PANEL=<png>` then renders the
//!   panel (a separate window the normal `PURSION_SNAPSHOT` does not show).
//! * `PURSION_LIBRARY_SELFTEST=1` drives the real library paths against the
//!   library folder (run it on a scratch copy): live sidebar updates from
//!   the watcher, opening notes, ⌘-click on wiki links (existing and
//!   missing targets), Quick Open, search and its selection, New, and the
//!   sidebar toggle. It prints `library selftest: ...` lines (those ending
//!   in `FAIL` are failures) and quits.

use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSApplication, NSView};
use objc2_foundation::NSTimer;

use crate::delegate::{with_app, AppDelegate};
use crate::library;

/// Env var enabling the library self-test.
pub const ENV_VAR: &str = "PURSION_LIBRARY_SELFTEST";

/// Runs `f` once on the main run loop after `seconds`.
pub fn after_closure(seconds: f64, f: impl Fn() + Send + 'static) {
    let block = RcBlock::new(move |_timer: NonNull<NSTimer>| {
        if MainThreadMarker::new().is_some() {
            f();
        }
    });
    // SAFETY: the block captures only Send data; a scheduled timer fires on
    // the current (main) run loop.
    let _timer =
        unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(seconds, false, &block) };
}

/// If env var `env` names a PNG path, renders the view `getter` returns to
/// it after `delay` seconds.
pub fn snapshot_view_later(env: &str, delay: f64, getter: fn() -> Option<Retained<NSView>>) {
    let Some(path) = std::env::var_os(env).map(PathBuf::from) else {
        return;
    };
    after_closure(delay, move || match getter() {
        Some(view) => {
            crate::snapshot::write_png(&view, &path);
        }
        None => eprintln!("snapshot: no panel to capture for {}", path.display()),
    });
}

/// Schedules whatever the environment asks for.
pub fn schedule_from_env() {
    crate::search_panel::schedule_from_env();
    if std::env::var_os(ENV_VAR).is_none() {
        return;
    }
    after_closure(0.8, || with_app(step_sidebar));
    after_closure(1.8, || with_app(step_live_update));
    after_closure(2.6, || with_app(step_links));
    after_closure(3.4, || with_app(step_quick_open));
    after_closure(4.0, || with_app(step_search));
    after_closure(4.8, || with_app(step_search_open));
    after_closure(5.2, || with_app(step_new_and_toggle));
    after_closure(5.8, || with_app(step_cleanup));
}

fn check(ok: bool, what: &str) {
    eprintln!(
        "library selftest: {what}: {}",
        if ok { "ok" } else { "FAIL" }
    );
}

fn root() -> PathBuf {
    library::library_root().unwrap_or_default()
}

fn same(a: Option<PathBuf>, b: &Path) -> bool {
    a.and_then(|p| std::fs::canonicalize(p).ok()) == std::fs::canonicalize(b).ok()
}

fn step_sidebar(app: &AppDelegate) {
    check(library::library_root().is_some(), "library opened");
    check(library::sidebar_visible(), "sidebar visible");
    let rows = library::sidebar_rows_for_selftest();
    eprintln!("library selftest: sidebar rows {rows:?}");
    check(!rows.is_empty(), "sidebar lists the library");
    // Folders come before notes at the top level.
    let first_note = rows.iter().position(|r| !r.2);
    let last_folder = rows.iter().rposition(|r| r.2 && r.0 == 0);
    check(
        match (first_note, last_folder) {
            (Some(n), Some(f)) => f < n,
            _ => true,
        },
        "folders sort before notes",
    );
    // Click the first note row: the editor switches to that file.
    if let Some(index) = first_note {
        library::click_row_for_selftest(app, index);
        let opened = app.document_path();
        check(opened.is_some(), "clicking a note opens it");
        check(
            opened
                .as_ref()
                .and_then(|p| std::fs::read_to_string(p).ok())
                == app.document_text(),
            "editor text matches the file",
        );
    }
    // A fixture for the later steps, written behind the app's back so the
    // watcher has to pick them up.
    let root = root();
    let _ = std::fs::write(
        root.join("selftest-a.md"),
        "# A\n\nSee [[selftest-b]] and [[selftest-new]] today.\n",
    );
    let _ = std::fs::write(
        root.join("selftest-b.md"),
        "# B\n\nThe needle phrase lives here, émoji 😀 before the needle again.\n",
    );
}

fn step_live_update(_app: &AppDelegate) {
    let names: Vec<String> = library::sidebar_rows_for_selftest()
        .into_iter()
        .map(|r| r.1)
        .collect();
    check(
        names.iter().any(|n| n == "selftest-a") && names.iter().any(|n| n == "selftest-b"),
        "watcher added new files to the sidebar",
    );
    check(
        library::entries_snapshot().is_some_and(|e| e.iter().any(|e| e.title == "selftest-b")),
        "library entries include the new files",
    );
}

fn step_links(app: &AppDelegate) {
    let root = root();
    let a = root.join("selftest-a.md");
    check(library::open_note(app, &a, None), "open selftest-a");
    let text = app.document_text().unwrap_or_default();
    let offset = |needle: &str| {
        text.find(needle)
            .map(|byte| text[..byte].encode_utf16().count() + 4)
    };
    let existing = offset("[[selftest-b]]").unwrap_or(0);
    check(
        library::command_click(existing) && same(app.document_path(), &root.join("selftest-b.md")),
        "cmd-click on an existing wiki link opens its note",
    );
    check(library::open_note(app, &a, None), "back to selftest-a");
    let missing = offset("[[selftest-new]]").unwrap_or(0);
    let handled = library::command_click(missing);
    let created = root.join("selftest-new.md");
    check(
        handled && created.exists() && same(app.document_path(), &created),
        "cmd-click on a missing wiki link creates and opens it",
    );
    check(
        !library::command_click(0),
        "cmd-click outside a link is not handled",
    );
}

fn step_quick_open(app: &AppDelegate) {
    crate::switcher::show_for_harness(app, "stb", false);
    let titles = crate::switcher::shown_titles();
    eprintln!("library selftest: quick open results {titles:?}");
    check(
        titles.first().map(String::as_str) == Some("selftest-b"),
        "quick open ranks selftest-b first",
    );
    check(crate::switcher::is_visible(), "quick open panel visible");
    crate::switcher::press_return(app);
    check(
        same(app.document_path(), &root().join("selftest-b.md")) && !crate::switcher::is_visible(),
        "Return in quick open opens the note and closes the panel",
    );
}

fn step_search(app: &AppDelegate) {
    crate::search_panel::show_for_harness(app, "needle", false);
}

fn step_search_open(app: &AppDelegate) {
    let hits = crate::search_panel::hit_count();
    check(hits >= 2, &format!("search found the matches ({hits})"));
    // Open the second hit from a different note to prove it switches and selects.
    let _ = library::open_note(app, &root().join("selftest-a.md"), None);
    crate::search_panel::show_for_harness(app, "needle", false);
    crate::search_panel::press_return(app);
    let selected = app.editor().map(|e| e.text_view.selectedRange());
    let text = app.document_text().unwrap_or_default();
    let units: Vec<u16> = text.encode_utf16().collect();
    let picked = selected.and_then(|r| units.get(r.location..r.location + r.length));
    check(
        same(app.document_path(), &root().join("selftest-b.md"))
            && picked.is_some_and(|u| String::from_utf16_lossy(u) == "needle"),
        "opening a hit selects the match",
    );
}

fn step_new_and_toggle(app: &AppDelegate) {
    library::new_note(app);
    let created = app.document_path();
    check(
        created.as_ref().is_some_and(|p| {
            p.is_file()
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("Untitled"))
                && std::fs::canonicalize(p.parent().unwrap_or(p)).ok()
                    == std::fs::canonicalize(root()).ok()
        }),
        "New creates Untitled.md in the library and opens it",
    );
    check(
        library::sidebar_rows_for_selftest()
            .iter()
            .any(|r| r.1.starts_with("Untitled")),
        "the new note is listed in the sidebar",
    );
    // Leave it for an untitled document, then remove the file.
    if app.confirm_replace() {
        library::new_untitled_note(app);
    }
    check(
        app.document_path().is_none(),
        "untitled document without a library file",
    );
    if let Some(path) = created {
        let _ = std::fs::remove_file(path);
    }
    check(
        library::save_panel_defaults().is_some_and(|(dir, _)| {
            std::fs::canonicalize(&dir).ok() == std::fs::canonicalize(root()).ok()
        }),
        "untitled notes default to saving into the library",
    );
    let before = library::sidebar_visible();
    library::toggle_sidebar(app);
    let after = library::sidebar_visible();
    library::toggle_sidebar(app);
    check(
        before != after && library::sidebar_visible() == before,
        "sidebar toggles",
    );
    let _ = std::fs::remove_file(root().join("selftest-a.md"));
}

fn step_cleanup(app: &AppDelegate) {
    let names: Vec<String> = library::sidebar_rows_for_selftest()
        .into_iter()
        .map(|r| r.1)
        .collect();
    check(
        !names.iter().any(|n| n == "selftest-a"),
        "watcher removed a deleted file from the sidebar",
    );
    let _ = std::fs::remove_file(root().join("selftest-b.md"));
    let _ = std::fs::remove_file(root().join("selftest-new.md"));
    eprintln!("library selftest: done");
    NSApplication::sharedApplication(app.mtm()).terminate(None);
}
