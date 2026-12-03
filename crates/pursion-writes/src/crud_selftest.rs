//! `PURSION_CRUD_SELFTEST=1` (with `PURSION_LIBRARY=<scratch copy>`)
//! drives the sidebar CRUD paths against the library: New Folder and New
//! Note with inline titles, invalid / duplicate / cancelled renames,
//! renaming the open note and the folder holding it (the document follows,
//! the watcher never sees it as deleted, the search index follows), File >
//! Rename…, empty folders surviving watcher refreshes, context menus, drag
//! and drop moves (and refused drops), ⌘⌫ and Move to Trash for notes and
//! folders, and trashing the open note's folder with unsaved edits (saved
//! first, not resurrected afterwards). Prints `crud selftest: ...` lines
//! (`FAIL` = failure), removes what it put in the Trash and quits.
//!
//! `PURSION_CRUD_SNAPSHOTS=<dir>` also writes `crud-*.png` renders of the
//! window at the interesting moments. The library should hold `Ideas.md`,
//! `Journal/2024.md` and `Journal/Today.md`.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::MainThreadOnly;
use objc2_app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType};
use objc2_foundation::{NSPoint, NSRange, NSString};
use pursion_search::IndexRequest;

use crate::crud;
use crate::delegate::{with_app, AppDelegate, Prompt};
use crate::library::{self, with_lib, RowKind};
use crate::library_selftest::after_closure;
use crate::selftest;

pub const ENV_VAR: &str = "PURSION_CRUD_SELFTEST";
const SNAPSHOT_ENV: &str = "PURSION_CRUD_SNAPSHOTS";

/// Paths of the last search the test asked the index for.
static SEARCH: Mutex<Option<Vec<PathBuf>>> = Mutex::new(None);

pub fn schedule_from_env() {
    if std::env::var_os(ENV_VAR).is_none() {
        return;
    }
    let steps: [fn(&AppDelegate); 13] = [
        step_create_folder,
        step_create_note,
        step_invalid_names,
        step_rename_folder_of_open_note,
        step_after_watcher,
        step_tree_survives_refresh,
        step_moves,
        step_trash_notes,
        step_trash_open_folder,
        step_after_trash,
        step_guards,
        step_pin,
        step_finish,
    ];
    for (i, step) in steps.into_iter().enumerate() {
        after_closure(0.8 + 1.3 * i as f64, move || with_app(step));
    }
}

fn check(ok: bool, what: &str) {
    eprintln!("crud selftest: {what}: {}", if ok { "ok" } else { "FAIL" });
}

fn root() -> PathBuf {
    library::library_root().unwrap_or_default()
}

fn names() -> Vec<String> {
    library::sidebar_rows_for_selftest()
        .into_iter()
        .map(|r| r.1)
        .collect()
}

fn row_index(name: &str) -> Option<usize> {
    names().iter().position(|n| n == name)
}

fn kind_of(name: &str) -> Option<RowKind> {
    let index = row_index(name)?;
    with_lib(|lib| lib.rows.get(index).map(|r| r.kind.clone())).flatten()
}

fn doc_is(app: &AppDelegate, path: &Path) -> bool {
    app.document_path().as_deref() == Some(path)
}

fn window_title(app: &AppDelegate) -> String {
    app.window()
        .map(|w| w.title().to_string())
        .unwrap_or_default()
}

fn edit_text() -> Option<String> {
    crud::edit_field().map(|f| f.stringValue().to_string())
}

/// Types `name` into the inline field and presses Return (synchronously).
fn type_and_commit(app: &AppDelegate, name: &str) {
    if let Some(field) = crud::edit_field() {
        field.setStringValue(&NSString::from_str(name));
    }
    crud::commit_edit(app);
}

fn editor_has_focus(app: &AppDelegate) -> bool {
    let (Some(window), Some(editor)) = (app.window(), app.editor()) else {
        return false;
    };
    window.firstResponder().is_some_and(|r| {
        std::ptr::eq(
            &*r as *const _ as *const AnyObject,
            &*editor.text_view as *const _ as *const AnyObject,
        )
    })
}

fn snapshot(app: &AppDelegate, name: &str) {
    let Some(dir) = std::env::var_os(SNAPSHOT_ENV).map(PathBuf::from) else {
        return;
    };
    if let Some(view) = app.window().and_then(|w| w.contentView()) {
        crate::snapshot::write_png(&view, &dir.join(format!("crud-{name}.png")));
    }
}

fn search(query: &str) {
    if let Ok(mut s) = SEARCH.lock() {
        *s = None;
    }
    if let Some(worker) = library::index_worker() {
        worker.send(IndexRequest::Search {
            query: query.to_owned(),
            limit: 10,
            reply: Box::new(|hits| {
                if let Ok(mut s) = SEARCH.lock() {
                    *s = Some(hits.into_iter().map(|h| h.path).collect());
                }
            }),
        });
    }
}

fn search_result() -> Option<Vec<PathBuf>> {
    SEARCH.lock().ok().and_then(|s| s.clone())
}

/// ⌘⌫ as a real key-down sent to the sidebar list.
fn press_command_delete(app: &AppDelegate) -> bool {
    press_delete(app, NSEventModifierFlags::Command)
}

/// ⌫ with `flags` as a real key-down sent to the sidebar list.
fn press_delete(app: &AppDelegate, flags: NSEventModifierFlags) -> bool {
    let (Some(chrome), Some(window)) = (library::chrome(), app.window()) else {
        return false;
    };
    window.makeFirstResponder(Some(&chrome.list));
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        NSPoint::ZERO,
        flags,
        0.0,
        window.windowNumber(),
        None,
        &NSString::from_str("\u{7f}"),
        &NSString::from_str("\u{7f}"),
        false,
        51,
    );
    let Some(event) = event else {
        return false;
    };
    chrome.list.keyDown(&event);
    true
}

fn menu_titles(menu: Option<Retained<objc2_app_kit::NSMenu>>) -> Vec<String> {
    menu.map(|m| {
        m.itemArray()
            .iter()
            .filter(|i| !i.isSeparatorItem())
            .map(|i| i.title().to_string())
            .collect()
    })
    .unwrap_or_default()
}

// ----- Steps --------------------------------------------------------------------------------

fn step_create_folder(app: &AppDelegate) {
    selftest::enable_scripted_alerts();
    check(library::library_root().is_some(), "library opened");
    check(library::sidebar_visible(), "sidebar visible");
    let plus = menu_titles(Some(crud::new_menu(app.mtm())));
    check(
        plus == ["New Note", "New Folder"],
        "“+” offers New Note / New Folder",
    );

    crud::new_folder(app);
    let untitled = root().join("Untitled Folder");
    check(
        untitled.is_dir(),
        "New Folder creates “Untitled Folder” on disk",
    );
    check(
        edit_text().as_deref() == Some("Untitled Folder"),
        "the new folder's name is being edited",
    );
    check(
        names().iter().any(|n| n == "Untitled Folder"),
        "it is listed",
    );
    snapshot(app, "new-folder");
    type_and_commit(app, "Book");
    check(
        root().join("Book").is_dir() && !untitled.exists(),
        "typing a name + Return renames the folder",
    );
    check(
        crud::edit_field().is_none() && names().iter().any(|n| n == "Book"),
        "edit ended, row shows the new name",
    );
}

fn step_create_note(app: &AppDelegate) {
    // "Book" is selected: ⌘N goes inside it.
    check(
        with_lib(|lib| lib.selection.clone()).flatten()
            == Some(RowKind::Folder(PathBuf::from("Book"))),
        "the new folder is selected",
    );
    crud::new_note(app);
    let untitled = root().join("Book/Untitled.md");
    check(
        untitled.is_file(),
        "⌘N creates Book/Untitled.md on disk (no save panel)",
    );
    check(doc_is(app, &untitled), "and opens it");
    check(
        edit_text().as_deref() == Some("Untitled"),
        "its title is being edited",
    );
    snapshot(app, "new-note");
    type_and_commit(app, "Chapter One");
    let chapter = root().join("Book/Chapter One.md");
    check(
        chapter.is_file() && !untitled.exists(),
        "the title renames the file",
    );
    check(
        doc_is(app, &chapter),
        "the open document follows the rename",
    );
    check(
        window_title(app) == "Chapter One.md",
        "window title follows the rename",
    );
    check(
        editor_has_focus(app),
        "the editor has the keyboard after naming a new note",
    );
    selftest::insert(app, 0, "Call me Ishmael. crudneedle\n");
    app.flush(Prompt::Quiet);
    check(
        std::fs::read_to_string(&chapter).is_ok_and(|t| t.contains("crudneedle")),
        "typing in the new note saves to its file",
    );
}

fn step_invalid_names(app: &AppDelegate) {
    let chapter = root().join("Book/Chapter One.md");
    crud::begin_edit(app, RowKind::Note(chapter.clone()), false);
    type_and_commit(app, "bad/name");
    check(
        crud::message_shown().is_some_and(|m| m.contains("can’t")),
        "an invalid name shows a short message",
    );
    check(
        chapter.is_file() && names().iter().any(|n| n == "Chapter One"),
        "and the name reverts",
    );
    snapshot(app, "invalid-name");
    crud::begin_edit(app, RowKind::Note(chapter.clone()), false);
    if let Some(field) = crud::edit_field() {
        field.setStringValue(&NSString::from_str("Other"));
    }
    crud::cancel_edit(app);
    check(
        chapter.is_file() && !root().join("Book/Other.md").exists(),
        "Esc cancels the rename",
    );
    if let Some(journal) = kind_of("Journal") {
        crud::begin_edit(app, journal, false);
        type_and_commit(app, "Book");
        check(
            crud::message_shown().is_some_and(|m| m.contains("already exists"))
                && root().join("Journal").is_dir(),
            "a name already taken is refused",
        );
    } else {
        check(false, "fixture folder Journal listed");
    }
}

fn step_rename_folder_of_open_note(app: &AppDelegate) {
    let Some(book) = kind_of("Book") else {
        check(false, "Book listed");
        return;
    };
    // Return on the selected row starts the edit, like a double-click.
    crud::begin_edit(app, book, false);
    type_and_commit(app, "Novel");
    let moved = root().join("Novel/Chapter One.md");
    check(
        moved.is_file() && !root().join("Book").exists(),
        "renaming the folder renames it on disk",
    );
    check(
        doc_is(app, &moved),
        "the open note inside the renamed folder follows it",
    );
    check(
        app.document_state().is_some_and(|(unsaved, _, _)| !unsaved),
        "the open note is not marked missing",
    );
    check(
        names().iter().any(|n| n == "Chapter One"),
        "the renamed folder stays expanded",
    );
    search("crudneedle");
}

fn step_after_watcher(app: &AppDelegate) {
    let moved = root().join("Novel/Chapter One.md");
    check(
        doc_is(app, &moved)
            && app.document_state().is_some_and(|(unsaved, _, _)| !unsaved)
            && !root().join("Book").exists(),
        "after the watcher ran: still following, nothing recreated",
    );
    let hits = search_result();
    check(
        hits.as_deref() == Some(std::slice::from_ref(&moved)),
        &format!("the search index follows the folder rename ({hits:?})"),
    );
    // File > Rename… on the open note.
    crud::rename_open_note(app);
    check(
        edit_text().as_deref() == Some("Chapter One"),
        "File > Rename… edits the open note's title",
    );
    type_and_commit(app, "Chapter 1");
    let renamed = root().join("Novel/Chapter 1.md");
    check(
        renamed.is_file() && doc_is(app, &renamed) && window_title(app) == "Chapter 1.md",
        "File > Rename… renames the open note",
    );
    // An empty folder from the context menu on empty space (the root).
    let menu = menu_titles(crud::context_menu(None));
    check(
        menu == ["New Note", "New Folder", "Reveal in Finder"],
        &format!("empty-space context menu {menu:?}"),
    );
    crud::menu_command(app, crud::Command::NewFolder);
    check(
        root().join("Untitled Folder").is_dir(),
        "context menu New Folder on empty space creates it at the root",
    );
    type_and_commit(app, "Empty Project");
}

fn step_tree_survives_refresh(app: &AppDelegate) {
    let rows = library::sidebar_rows_for_selftest();
    eprintln!("crud selftest: rows {rows:?}");
    check(
        root().join("Empty Project").is_dir() && names().iter().any(|n| n == "Empty Project"),
        "an empty folder is listed after watcher refreshes",
    );
    check(
        names().iter().any(|n| n == "Chapter 1"),
        "expansion survives watcher refreshes",
    );
    let selected = library::chrome().and_then(|c| c.list.selected());
    check(
        selected.is_some() && selected == row_index("Empty Project"),
        "selection survives watcher refreshes",
    );
    let menu = menu_titles(crud::context_menu(row_index("Chapter 1")));
    check(
        menu == [
            "New Note",
            "New Folder",
            "Pin to Top",
            "Rename",
            "Move to Trash",
            "Reveal in Finder",
        ],
        &format!("row context menu {menu:?}"),
    );
    // Context menu > New Folder on a note row: inside the note's folder.
    crud::menu_command(app, crud::Command::NewFolder);
    type_and_commit(app, "Part");
    check(
        root().join("Novel/Part").is_dir(),
        "New Folder inside a folder",
    );
    snapshot(app, "tree");
}

fn step_moves(app: &AppDelegate) {
    let Some(chrome) = library::chrome() else {
        return;
    };
    let (Some(novel), Some(part), Some(chapter), Some(empty)) = (
        row_index("Novel"),
        row_index("Part"),
        row_index("Chapter 1"),
        row_index("Empty Project"),
    ) else {
        check(false, &format!("rows for the move step {:?}", names()));
        return;
    };
    check(
        !chrome.list.validate_drop_for_selftest(novel, Some(part)),
        "a folder cannot be dropped into its own subfolder",
    );
    check(
        !chrome.list.validate_drop_for_selftest(chapter, Some(novel)),
        "dropping a note on its own folder is refused",
    );
    check(
        chrome.list.validate_drop_for_selftest(chapter, Some(empty)),
        "dropping a note on another folder is accepted",
    );
    chrome.list.set_drop_target(Some(Some(empty)));
    snapshot(app, "drop");
    chrome.list.set_drop_target(None);
    let moved = root().join("Empty Project/Chapter 1.md");
    check(
        chrome.list.drop_for_selftest(chapter, Some(empty)) && moved.is_file(),
        "drag and drop moves the open note into a folder",
    );
    check(doc_is(app, &moved), "the open note follows the move");
    // The folder now holding the open note, into Novel.
    let (Some(empty), Some(novel)) = (row_index("Empty Project"), row_index("Novel")) else {
        check(false, "rows after the first move");
        return;
    };
    let nested = root().join("Novel/Empty Project/Chapter 1.md");
    check(
        chrome.list.drop_for_selftest(empty, Some(novel)) && nested.is_file(),
        "drag and drop moves a folder into another",
    );
    check(
        doc_is(app, &nested) && app.document_state().is_some_and(|(u, _, _)| !u),
        "the open note follows its folder's move",
    );
}

fn step_trash_notes(app: &AppDelegate) {
    let ideas = root().join("Ideas.md");
    let Some(index) = row_index("Ideas") else {
        check(false, "fixture note Ideas listed");
        return;
    };
    let alerts = selftest::last_alert();
    crud::select_row_for_selftest(app, index);
    check(press_command_delete(app), "⌘⌫ sent to the sidebar");
    check(!ideas.exists(), "⌘⌫ moves the selected note to the Trash");
    check(
        !names().iter().any(|n| n == "Ideas"),
        "and it leaves the sidebar",
    );
    check(
        selftest::last_alert() == alerts,
        "a note goes to the Trash without asking",
    );
    let nested = root().join("Novel/Empty Project/Chapter 1.md");
    check(doc_is(app, &nested), "the open note is untouched");
    // An empty folder needs no confirmation either.
    if let Some(part) = kind_of("Part") {
        check(
            crud::trash(app, &part) && !root().join("Novel/Part").exists(),
            "an empty folder goes to the Trash",
        );
        check(selftest::last_alert() == alerts, "without asking");
    }
}

fn step_trash_open_folder(app: &AppDelegate) {
    // Unsaved edits in the open note, then trash the folder above it.
    selftest::insert(app, 0, "crudtail unsaved line\n");
    let Some(index) = row_index("Novel") else {
        check(false, "Novel listed");
        return;
    };
    let menu = menu_titles(crud::context_menu(Some(index)));
    check(
        menu.contains(&"Move to Trash".to_owned()),
        "row menu has Move to Trash",
    );
    selftest::answer_next(&[0]);
    crud::menu_command(app, crud::Command::Trash);
    check(
        selftest::last_alert().as_deref() == Some("Move “Novel” and its 1 note to the Trash?"),
        &format!(
            "trashing a folder with notes asks ({:?})",
            selftest::last_alert()
        ),
    );
    check(!root().join("Novel").exists(), "the folder is in the Trash");
    let trashed = crud::trashed_paths()
        .into_iter()
        .rev()
        .find(|p| p.file_name().is_some_and(|n| n == "Novel"));
    check(
        trashed
            .as_ref()
            .and_then(|t| std::fs::read_to_string(t.join("Empty Project/Chapter 1.md")).ok())
            .is_some_and(|t| t.contains("crudtail")),
        "edits were saved before trashing",
    );
    check(
        app.document_path().is_none() && app.document_text().as_deref() == Some(""),
        "no sibling note: an empty page replaces it",
    );
    search("crudneedle");
}

fn step_after_trash(app: &AppDelegate) {
    check(
        !root().join("Novel").exists() && app.document_path().is_none(),
        "the trashed note is not resurrected",
    );
    check(
        search_result().is_some_and(|hits| hits.is_empty()),
        "trashed notes leave the search index",
    );
    // ⌘N after the open note's folder went: a note at the root.
    crud::new_note(app);
    let fresh = root().join("Untitled.md");
    check(
        fresh.is_file() && doc_is(app, &fresh),
        "⌘N after trashing the open note's folder creates the note at the root",
    );
    crud::cancel_edit(app);
    if let Some(kind) = kind_of("Untitled") {
        crud::trash(app, &kind);
    }
    // The open note trashed with a sibling next to it.
    let first = root().join("Journal/2024.md");
    let sibling = root().join("Journal/Today.md");
    check(library::open_note(app, &first, None), "open Journal/2024");
    if let Some(kind) = kind_of("2024") {
        crud::trash(app, &kind);
    }
    check(!first.exists(), "the open note goes to the Trash");
    check(
        doc_is(app, &sibling),
        "and the next note of its folder opens",
    );
}

/// Review fixes: a plain ⌫ in the sidebar, a drag whose rows moved, a
/// folder of non-note files, and an inline rename across a library switch.
fn step_guards(app: &AppDelegate) {
    let Some(chrome) = library::chrome() else {
        return;
    };
    // A plain ⌫ with the sidebar focused never deletes editor text.
    selftest::insert(app, 0, "guard text\n");
    if let Some(editor) = app.editor() {
        editor.text_view.setSelectedRange(NSRange::new(0, 5));
    }
    let before = app.document_text();
    check(
        press_delete(app, NSEventModifierFlags::empty()),
        "⌫ sent to the sidebar",
    );
    check(
        app.document_text() == before && !editor_has_focus(app),
        "a plain ⌫ in the sidebar leaves the note's text alone",
    );

    // A drag remembers its item, not its row number.
    let Some(dragged) = row_index("Journal") else {
        check(false, &format!("Journal listed {:?}", names()));
        return;
    };
    check(
        chrome.list.begin_drag_for_selftest(dragged),
        "a drag begins on Journal",
    );
    check(chrome.list.drag_is_live_for_selftest(), "and is live");
    let shifter = crud_vault().and_then(|v| v.create_folder(&root(), "Aaa Shift").ok());
    library::relist(app);
    check(
        shifter.is_some() && row_index("Journal") != Some(dragged),
        "a new folder shifted the rows",
    );
    check(
        !chrome.list.drag_is_live_for_selftest()
            && !chrome
                .list
                .drop_for_selftest(dragged, row_index("Aaa Shift")),
        "after the rows shifted the drop is refused",
    );
    chrome.list.end_drag_for_selftest();
    if let Some(path) = shifter {
        let _ = std::fs::remove_dir(path);
    }
    library::relist(app);

    // A folder holding only non-note files still asks before the Trash.
    let assets = root().join("Assets Only");
    let made = std::fs::create_dir(&assets).is_ok()
        && std::fs::write(assets.join("pic.png"), b"png").is_ok();
    library::relist(app);
    match kind_of("Assets Only") {
        Some(kind) if made => {
            selftest::answer_next(&[1]);
            check(
                !crud::trash(app, &kind) && assets.exists(),
                "cancelling keeps a folder of non-note files",
            );
            check(
                selftest::last_alert().as_deref()
                    == Some("Move “Assets Only” and everything in it to the Trash?"),
                &format!("and it asked ({:?})", selftest::last_alert()),
            );
        }
        _ => check(false, "fixture folder Assets Only listed"),
    }
    let _ = std::fs::remove_dir_all(&assets);
    library::relist(app);

    // An inline rename left open does not follow a library switch.
    let original = root();
    let other = original.with_file_name(format!("crud-other-lib-{}", std::process::id()));
    let made = std::fs::create_dir_all(other.join("Journal")).is_ok()
        && std::fs::write(other.join("Journal/keep.md"), "keep\n").is_ok();
    match kind_of("Journal") {
        Some(kind) if made => {
            crud::begin_edit(app, kind, false);
            if let Some(field) = crud::edit_field() {
                field.setStringValue(&NSString::from_str("Renamed Elsewhere"));
            }
            check(
                library::open_library(app, &other, false, false),
                "another library opens",
            );
            check(
                crud::edit_field().is_none(),
                "the open inline rename ended with the switch",
            );
            crud::commit_edit(app);
            check(
                other.join("Journal").is_dir() && !other.join("Renamed Elsewhere").exists(),
                "the other library's folder was not renamed",
            );
            check(
                original.join("Journal").is_dir() && !original.join("Renamed Elsewhere").exists(),
                "and neither was the old one",
            );
            check(
                library::open_library(app, &original, false, false),
                "the first library reopens",
            );
        }
        _ => check(false, "fixture Journal for the library switch"),
    }
    let _ = std::fs::remove_dir_all(&other);
}

fn crud_vault() -> Option<pursion_core::Vault> {
    with_lib(|lib| lib.vault.clone())
}

/// Pinned notes: listed first, once, and gone again after unpinning.
fn step_pin(_app: &AppDelegate) {
    let Some(note) = with_lib(|lib| {
        lib.entries
            .last()
            .map(|e| (e.path.clone(), e.title.clone()))
    })
    .flatten() else {
        check(false, "a note to pin");
        return;
    };
    check(library::toggle_pin(&note.0), "pinning reports pinned");
    let rows = library::sidebar_rows_for_selftest();
    check(
        rows.first()
            .is_some_and(|r| r.1 == note.1 && r.0 == 0 && !r.2),
        "the pinned note is the first row",
    );
    check(
        rows.iter().filter(|r| r.1 == note.1).count() == 1,
        "and is listed once",
    );
    check(!library::toggle_pin(&note.0), "unpinning reports unpinned");
    check(
        with_lib(|lib| lib.rows.iter().all(|r| !r.pinned)).unwrap_or(false),
        "no pinned rows are left",
    );
}

fn step_finish(app: &AppDelegate) {
    check(
        !root().join("Journal/2024.md").exists(),
        "still not resurrected after the watcher ran",
    );
    snapshot(app, "final");
    // Only what this run put in the Trash.
    for path in crud::trashed_paths() {
        let removed = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(err) = removed {
            eprintln!("crud selftest: could not empty {}: {err}", path.display());
        }
    }
    eprintln!("crud selftest: done");
    NSApplication::sharedApplication(app.mtm()).terminate(None);
}
