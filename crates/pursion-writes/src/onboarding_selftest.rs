//! First-run self-test: `PURSION_ONBOARDING_SELFTEST=fresh|again` with
//! `PURSION_DEFAULTS_SUITE` and `PURSION_DOCUMENTS_DIR` pointing at scratch
//! locations, so it plays a brand-new user without touching the real
//! preferences or `~/Documents`.
//!
//! * `fresh` (first launch, nothing there yet): the default library was
//!   created with the starter notes, Welcome is open, the sidebar shows,
//!   the title-bar buttons are there (and fade / wake), the path is
//!   remembered; Help › Pursion Writes Guide recreates a deleted guide;
//!   an empty library shows the "New Note" row and the empty page, whose
//!   row click starts a note.
//! * `again` (second launch on the same folders, after the caller edited
//!   `Welcome.md`): nothing was duplicated or overwritten and the last
//!   note reopened.
//!
//! `PURSION_ONBOARDING_SNAPSHOTS=<dir>` writes `fresh.png` / `again.png`
//! (whole window, title bar included) and `empty.png`. Lines start with
//! `onboarding selftest:` and end in `ok` or `FAIL`; the app then quits.

use std::path::{Path, PathBuf};

use objc2::MainThreadOnly;
use objc2_app_kit::NSApplication;

use crate::delegate::{with_app, AppDelegate};
use crate::library_selftest::after_closure;
use crate::onboarding::{self, DICTATION, GUIDE, LIBRARY_FOLDER, PROJECTS, WELCOME};
use crate::{empty_page, library, prefs, titlebar};

pub const ENV_VAR: &str = "PURSION_ONBOARDING_SELFTEST";
pub const SNAPSHOTS_ENV: &str = "PURSION_ONBOARDING_SNAPSHOTS";
/// Line the caller appends to `Welcome.md` between the two launches.
pub const USER_EDIT: &str = "A line the user wrote.";

pub fn schedule_from_env() {
    let Ok(mode) = std::env::var(ENV_VAR) else {
        return;
    };
    let safe = std::env::var_os(prefs::ENV_DEFAULTS_SUITE).is_some()
        && std::env::var_os(prefs::ENV_DOCUMENTS_DIR).is_some();
    if !safe {
        eprintln!(
            "onboarding selftest: needs {} and {}: FAIL",
            prefs::ENV_DEFAULTS_SUITE,
            prefs::ENV_DOCUMENTS_DIR
        );
        quit_later();
        return;
    }
    match mode.as_str() {
        "again" => {
            after_closure(1.2, || with_app(step_again));
            quit_after(2.0);
        }
        _ => {
            after_closure(1.2, || with_app(step_fresh));
            after_closure(2.0, || with_app(step_fade));
            after_closure(2.8, || with_app(step_guide));
            after_closure(3.6, || with_app(step_empty_library));
            after_closure(4.6, || with_app(step_empty_row_click));
            quit_after(5.4);
        }
    }
}

fn quit_later() {
    quit_after(0.5);
}

fn quit_after(seconds: f64) {
    after_closure(seconds, || {
        with_app(|app| {
            eprintln!("onboarding selftest: done");
            NSApplication::sharedApplication(app.mtm()).terminate(None);
        });
    });
}

fn check(ok: bool, what: &str) {
    eprintln!(
        "onboarding selftest: {what}: {}",
        if ok { "ok" } else { "FAIL" }
    );
}

fn canon(p: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(p).ok()
}

fn same(a: Option<PathBuf>, b: &Path) -> bool {
    a.as_deref()
        .and_then(canon)
        .is_some_and(|a| Some(a) == canon(b))
}

fn root() -> PathBuf {
    onboarding::default_library_path().unwrap_or_default()
}

fn snapshot(app: &AppDelegate, name: &str) {
    let Some(dir) = std::env::var_os(SNAPSHOTS_ENV).map(PathBuf::from) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(name);
    let written = match name {
        "empty.png" => app
            .window()
            .and_then(|w| w.contentView())
            .is_some_and(|v| crate::snapshot::write_png(&v, &path)),
        _ => app
            .window()
            .is_some_and(|w| crate::snapshot::write_window_png(w, &path)),
    };
    check(written, &format!("snapshot {}", path.display()));
}

/// Shared checks of both launches: library, sidebar, title bar.
fn check_library_and_chrome() {
    let root = root();
    check(
        root.ends_with(LIBRARY_FOLDER)
            && root.starts_with(
                std::env::var_os(prefs::ENV_DOCUMENTS_DIR)
                    .map(PathBuf::from)
                    .unwrap_or_default(),
            ),
        &format!(
            "default library is under the documents override ({})",
            root.display()
        ),
    );
    check(
        same(library::library_root(), &root),
        "the default library is open",
    );
    check(
        prefs::string("pursion.libraryPath").is_some_and(|p| same(Some(PathBuf::from(p)), &root)),
        "the library path is remembered (in the test suite)",
    );
    check(library::sidebar_visible(), "the sidebar is visible");
    let rows = library::sidebar_rows_for_selftest();
    eprintln!("onboarding selftest: sidebar rows {rows:?}");
    let has = |name: &str, folder: bool| rows.iter().any(|r| r.1 == name && r.2 == folder);
    check(
        has("Getting Started", true) && has("Projects", true) && has("Welcome", false),
        "the sidebar lists Getting Started, Projects and Welcome",
    );
    let (buttons, accessories) = titlebar::buttons_for_selftest();
    eprintln!("onboarding selftest: title-bar buttons {buttons:?}");
    check(
        accessories == 3,
        "three title-bar accessories (left, right and the format bar)",
    );
    let (bar, shown) = crate::formatbar::buttons_for_selftest();
    eprintln!("onboarding selftest: format bar {bar:?}");
    check(
        shown && bar.len() == 14 && bar.iter().all(|b| b.2 && !b.1.is_empty()),
        "the format bar shows 14 tools, each with an icon and tooltip",
    );
    let symbols: Vec<&str> = buttons.iter().map(|b| b.0.as_str()).collect();
    check(
        symbols
            == [
                "sidebar.left",
                "square.and.pencil",
                "magnifyingglass",
                "mic",
                "eye",
            ],
        "title-bar buttons: sidebar, new note, quick open, dictation, preview",
    );
    check(
        buttons.iter().all(|b| b.2),
        "every title-bar button has its SF Symbol",
    );
    let tips: Vec<&str> = buttons.iter().map(|b| b.1.as_str()).collect();
    check(
        ["⇧⌘L", "⌘N", "⌘O", "⇧⌘D", "⌘R"]
            .iter()
            .zip(&tips)
            .all(|(key, tip)| tip.contains(key)),
        "tooltips name the shortcuts",
    );
    check(!empty_page::is_shown(), "no empty page over a note");
}

fn step_fresh(app: &AppDelegate) {
    let root = root();
    check(root.join(WELCOME).is_file(), "Welcome.md was created");
    check(
        root.join(GUIDE).is_file(),
        "Getting Started/Keyboard Shortcuts.md was created",
    );
    check(
        root.join(DICTATION).is_file(),
        "Getting Started/Dictation.md was created",
    );
    check(
        root.join(PROJECTS).is_dir(),
        "an empty Projects folder was created",
    );
    check(
        std::fs::read_to_string(root.join(GUIDE)).is_ok_and(|t| t == onboarding::GUIDE_TEXT),
        "the guide holds the shortcut list",
    );
    check(
        same(app.document_path(), &root.join(WELCOME)),
        "Welcome.md is open",
    );
    check(
        app.document_text()
            .is_some_and(|t| t.starts_with("# Welcome")),
        "the editor shows the welcome note",
    );
    check_library_and_chrome();
    snapshot(app, "fresh.png");
}

fn step_fade(_app: &AppDelegate) {
    titlebar::set_faded_for_selftest(true);
    let (faded, _) = titlebar::buttons_for_selftest();
    check(
        faded.iter().all(|b| b.3 < 0.5),
        "typing fades the title-bar buttons",
    );
    titlebar::wake();
    let (woken, _) = titlebar::buttons_for_selftest();
    check(
        woken.iter().all(|b| b.3 > 0.99),
        "moving the pointer brings them back",
    );
    titlebar::set_listening(true);
    let accent = titlebar::mic_is_accent_for_selftest();
    titlebar::set_listening(false);
    check(
        accent && !titlebar::mic_is_accent_for_selftest(),
        "the microphone turns blue only while listening",
    );
}

fn step_guide(app: &AppDelegate) {
    let guide = root().join(GUIDE);
    let _ = std::fs::remove_file(&guide);
    onboarding::show_guide(app);
    check(guide.is_file(), "Help › Guide recreates a deleted guide");
    check(same(app.document_path(), &guide), "and opens it");
}

fn empty_library() -> PathBuf {
    std::env::var_os(prefs::ENV_DOCUMENTS_DIR)
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("Empty Library")
}

fn step_empty_library(app: &AppDelegate) {
    let dir = empty_library();
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    // Not remembered: the default library stays the one to reopen.
    check(
        library::open_library(app, &dir, false, true),
        "an empty folder opens as a library",
    );
    app.show_empty_page();
    check(empty_page::is_shown(), "no note open: the empty page shows");
    check(
        empty_page::button_title().is_some_and(|t| t.contains("New Note") && t.contains("⌘N")),
        "the empty page offers New Note ⌘N",
    );
    check(
        app.editor().is_some_and(|e| !e.text_view.isEditable()),
        "nothing can be typed into the empty page",
    );
    check(
        library::sidebar_rows_for_selftest().is_empty(),
        "an empty library has no rows (only the New Note affordance)",
    );
    snapshot(app, "empty.png");
}

fn step_empty_row_click(app: &AppDelegate) {
    library::click_row_for_selftest(app, 0);
    let created = empty_library().join("Untitled.md");
    check(
        created.is_file(),
        "clicking “No notes yet — New Note” creates a note",
    );
    check(same(app.document_path(), &created), "and opens it");
    check(
        !empty_page::is_shown() && app.editor().is_some_and(|e| e.text_view.isEditable()),
        "the empty page gives way to the editor",
    );
    crate::crud::commit_edit(app);
    check(
        prefs::string("pursion.libraryPath").is_some_and(|p| same(Some(PathBuf::from(p)), &root())),
        "the remembered library is still the default one",
    );
}

fn step_again(app: &AppDelegate) {
    let root = root();
    let docs = root.parent().map(Path::to_path_buf).unwrap_or_default();
    let siblings: Vec<String> = std::fs::read_dir(&docs)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with(LIBRARY_FOLDER) || n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default();
    check(
        siblings == [LIBRARY_FOLDER],
        &format!("no second library or leftover staging folder ({siblings:?})"),
    );
    check(
        std::fs::read_to_string(root.join(WELCOME)).is_ok_and(|t| t.contains(USER_EDIT)),
        "the user's edit to Welcome.md was kept",
    );
    let notes = library::entries_snapshot().unwrap_or_default();
    let mut names: Vec<String> = notes
        .iter()
        .map(|e| e.rel_path.to_string_lossy().into_owned())
        .collect();
    names.sort();
    check(
        names == [DICTATION, GUIDE, WELCOME],
        &format!("exactly the three starter notes, no duplicates ({names:?})"),
    );
    check(
        same(app.document_path(), &root.join(GUIDE)),
        "the last note (the guide) reopened",
    );
    check_library_and_chrome();
    snapshot(app, "again.png");
}
