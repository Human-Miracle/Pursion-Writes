//! Dev aid: `PURSION_SELFTEST=1` drives programmatic edits through the text
//! view shortly after launch (the same path as typing: undo registration,
//! then the text-storage delegate) and checks that the `Document` stays in
//! sync and that the incrementally applied styling matches a fresh full
//! highlight. Results go to stderr as `selftest: ...` lines. The edits are
//! real, so autosave writes them: run it on a scratch copy.
//!
//! When a file was opened, further scenarios exercise the document
//! lifecycle against that file: input-method composition, the always-on
//! length check, save conflicts (conflict copies, Return default, the
//! latch), deletion, rename on disk (through the real watcher), and the
//! untitled-edits prompt on File > Open… and window close. Alerts never
//! run modally under the self-test: they are answered from a script
//! ([`scripted_alert`]) and logged as `selftest: alert ...`. Lines ending
//! in `FAIL` are failures.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};

use block2::RcBlock;
use objc2::runtime::AnyObject;
use objc2::{msg_send, MainThreadMarker};
use objc2_app_kit::{
    NSAlert, NSFontAttributeName, NSForegroundColorAttributeName, NSParagraphStyle,
    NSParagraphStyleAttributeName, NSTextInputClient,
};
use objc2_foundation::{NSNotFound, NSRange, NSString, NSTimer};
use pursion_core::Document;
use pursion_style::{Highlighter, SpanKind};

use crate::delegate::{with_app, AppDelegate, Prompt, SaveResult};

/// Env var enabling the self-test.
pub const ENV_VAR: &str = "PURSION_SELFTEST";

const APPENDED: &str = "\n\n## Added *heading*\n\nplain line\n\nemoji é😀 **bold** and `code`\n";

thread_local! {
    /// Scripted alert answers (button indices); `Some` while the self-test
    /// runs. Main thread only.
    static ANSWERS: RefCell<Option<VecDeque<usize>>> = const { RefCell::new(None) };
    /// Message texts of the alerts shown so far.
    static SHOWN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Schedules the self-test if `PURSION_SELFTEST` is set. Edits run at
/// 0.4 s; undo/redo run on a later tick so the typing undo group is closed.
pub fn schedule_from_env() {
    if std::env::var_os("PURSION_EXPERIMENT").is_some() {
        after(0.3, || with_app(|app| {
            let tlm = app.editor().unwrap().text_view.textLayoutManager().unwrap();
            crate::overlay::add_red(&tlm, NSRange::new(10, 10));
            crate::overlay::add_red(&tlm, NSRange::new(300, 10));
            crate::overlay::dump(&tlm, "before");
            insert(app, 0, "XXXXX");
            crate::overlay::dump(&tlm, "after-sync");
        }));
        after(0.6, || with_app(|app| {
            let tlm = app.editor().unwrap().text_view.textLayoutManager().unwrap();
            crate::overlay::dump(&tlm, "after-tick");
            insert(app, 305, "YYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYYY");
            crate::overlay::dump(&tlm, "after-insert-in-para2");
        }));
        after(0.9, || with_app(|app| {
            let tlm = app.editor().unwrap().text_view.textLayoutManager().unwrap();
            crate::overlay::dump(&tlm, "after-tick2");
        }));
        return;
    }
    if std::env::var_os(ENV_VAR).is_none() {
        return;
    }
    ANSWERS.with(|a| *a.borrow_mut() = Some(VecDeque::new()));
    after(0.4, || with_app(edit_step));
    after(0.7, || with_app(undo_step));
    after(0.9, || with_app(desync_step));
    after(1.0, || with_app(ime_and_reload_step));
    after(1.3, || with_app(conflict_cancel_step));
    after(2.8, || with_app(conflict_latched_step));
    after(3.1, || with_app(deleted_step));
    after(3.4, || with_app(rename_step));
    after(5.9, || with_app(rename_check_step));
    after(6.2, || with_app(untitled_step));
    after(6.6, || with_app(close_step));
}

/// Under the self-test, answers `alert` from the script instead of running
/// it modally, and logs it (with `*` on the Return-key button). `None`
/// outside the self-test.
pub fn scripted_alert(alert: &NSAlert) -> Option<usize> {
    let mut queue = ANSWERS.with(|a| a.borrow().clone())?;
    let buttons = alert.buttons();
    let titles: Vec<String> = (0..buttons.count())
        .map(|i| {
            let button = buttons.objectAtIndex(i);
            let star = if button.keyEquivalent().to_string() == "\r" {
                "*"
            } else {
                ""
            };
            format!("{}{star}", button.title())
        })
        .collect();
    let answer = queue.pop_front().unwrap_or_else(|| {
        eprintln!("selftest: unexpected alert FAIL");
        titles.len().saturating_sub(1)
    });
    ANSWERS.with(|a| *a.borrow_mut() = Some(queue));
    let message = alert.messageText().to_string();
    eprintln!(
        "selftest: alert “{message}” [{}] -> {}",
        titles.join(", "),
        titles.get(answer).map_or("?", String::as_str)
    );
    SHOWN.with(|s| s.borrow_mut().push(message));
    Some(answer)
}

fn answer_next(answers: &[usize]) {
    ANSWERS.with(|a| {
        if let Some(queue) = a.borrow_mut().as_mut() {
            queue.extend(answers);
        }
    });
}

fn alerts_shown() -> usize {
    SHOWN.with(|s| s.borrow().len())
}

fn check(ok: bool, what: &str) {
    eprintln!("selftest: {what}: {}", if ok { "ok" } else { "FAIL" });
}

fn after(seconds: f64, f: fn()) {
    let block = RcBlock::new(move |_timer: NonNull<NSTimer>| {
        if MainThreadMarker::new().is_some() {
            f();
        }
    });
    // SAFETY: the block captures only a fn pointer (Send); a scheduled
    // timer fires on the current (main) run loop.
    let _timer =
        unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(seconds, false, &block) };
}

fn edit_step(app: &AppDelegate) {
    let Some(editor) = app.editor() else { return };
    let view = &editor.text_view;
    let end = view.string().length();
    insert(app, end, APPENDED);
    report_sync(app, "append");

    let plain = view
        .string()
        .rangeOfString(&NSString::from_str("plain line"));
    insert(app, plain.location, "# ");
    report_sync(app, "make heading");

    let added = view.string().rangeOfString(&NSString::from_str("Added "));
    view.setSelectedRange(added);
    // SAFETY: `deleteBackward:` is a standard NSResponder action taking an
    // optional sender.
    let _: () = unsafe { msg_send![&**view, deleteBackward: ptr::null::<AnyObject>()] };
    report_sync(app, "delete");
}

fn undo_step(app: &AppDelegate) {
    let Some(undo) = app.editor().and_then(|e| e.text_view.undoManager()) else {
        eprintln!("selftest: no undo manager");
        return;
    };
    let can_undo = undo.canUndo();
    undo.undo();
    report_sync(app, &format!("undo (canUndo {can_undo})"));
    undo.redo();
    report_sync(app, "redo");
    report_styling(app);
}

/// The release-mode length check: a Document that silently diverged from
/// the view is resynced on the next edit.
fn desync_step(app: &AppDelegate) {
    app.desync_document_for_selftest();
    let Some(end) = app.editor().map(|e| e.text_view.string().length()) else {
        return;
    };
    insert(app, end, "z");
    report_sync(app, "desync repaired");
}

/// Composes with an input method (marked text), checks the composition
/// keeps its marked-text attributes through the restyle, then has the
/// file change on disk mid-composition and picks "Reload from Disk": the
/// composition must be dropped and the edits kept as a conflict copy.
fn ime_and_reload_step(app: &AppDelegate) {
    let Some(editor) = app.editor() else { return };
    let view = &editor.text_view;
    let end = view.string().length();
    view.setSelectedRange(NSRange::new(end, 0));
    for (i, text) in ["\n# か", "\n# かな"].iter().enumerate() {
        let marked = NSString::from_str(text);
        // SAFETY: an NSString is a valid marked-text object; NSNotFound
        // means "replace the current marked text / selection".
        unsafe {
            view.setMarkedText_selectedRange_replacementRange(
                &marked,
                NSRange::new(marked.length(), 0),
                NSRange::new(NSNotFound as usize, 0),
            );
        }
        report_marked_attributes(app, &format!("composition {i}"));
    }
    report_sync(app, "composing");

    let Some(path) = app.document_path() else {
        eprintln!("selftest: no file; skipping disk scenarios");
        return;
    };
    let mine = app.document_text().unwrap_or_default();
    let disk = "external edit\n";
    let copies_before = conflict_copies(&path);
    if fs::write(&path, disk).is_err() {
        eprintln!("selftest: cannot write {} FAIL", path.display());
        return;
    }
    answer_next(&[1]); // Reload from Disk
    app.check_external_change(Vec::new());
    check(!view.hasMarkedText(), "reload dropped the composition");
    check(
        app.document_text().as_deref() == Some(disk),
        "reloaded the disk version",
    );
    report_sync(app, "after reload");
    let new = new_copies(&path, &copies_before);
    check(
        new.len() == 1
            && new
                .iter()
                .all(|p| fs::read_to_string(p).ok() == Some(mine.clone())),
        "my version kept as a conflict copy",
    );
}

/// A save conflict, cancelled: the alert latches, so neither the watcher
/// nor autosave ask again while typing.
fn conflict_cancel_step(app: &AppDelegate) {
    let Some(path) = app.document_path() else {
        return;
    };
    let Some(end) = app.editor().map(|e| e.text_view.string().length()) else {
        return;
    };
    insert(app, end, "mine\n");
    let _ = fs::write(&path, "theirs\n");
    answer_next(&[2]); // Cancel
    let shown = alerts_shown();
    let result = app.save(Prompt::Ask);
    check(
        result == SaveResult::Cancelled && alerts_shown() == shown + 1,
        "conflict alert shown once, cancelled",
    );
    check(
        app.document_state() == Some((true, true, true)),
        "conflict latched, still unsaved",
    );
    app.check_external_change(Vec::new());
    check(alerts_shown() == shown + 1, "watcher does not ask again");
    // Type again: autosave becomes due after the idle delay (checked in
    // `conflict_latched_step`).
    insert(app, end, "x");
}

fn conflict_latched_step(app: &AppDelegate) {
    let Some(path) = app.document_path() else {
        return;
    };
    let before = conflict_copies(&path);
    check(
        fs::read_to_string(&path).ok().as_deref() == Some("theirs\n"),
        "autosave did not overwrite while latched",
    );
    let shown = alerts_shown();
    app.autosave_tick();
    check(alerts_shown() == shown, "autosave does not ask again");
    answer_next(&[0]); // Keep Mine (⌘S asks even while latched)
    let result = app.save(Prompt::Ask);
    let mine = app.document_text().unwrap_or_default();
    check(
        result == SaveResult::Saved && fs::read_to_string(&path).ok() == Some(mine),
        "keep mine saved my version",
    );
    let new = new_copies(&path, &before);
    check(
        new.len() == 1
            && new
                .iter()
                .all(|p| fs::read_to_string(p).ok().as_deref() == Some("theirs\n")),
        "their version kept as a conflict copy",
    );
    check(
        app.document_state() == Some((false, false, false)),
        "conflict resolved",
    );
}

/// The file is deleted on disk: the text is kept as unsaved (edited dot)
/// and the next flush recreates the file.
fn deleted_step(app: &AppDelegate) {
    let Some(path) = app.document_path() else {
        return;
    };
    let _ = fs::remove_file(&path);
    app.check_external_change(Vec::new());
    let edited = app.window().is_some_and(|w| w.isDocumentEdited());
    check(
        app.document_state() == Some((true, true, false)) && edited,
        "deleted file marks the document unsaved",
    );
    let result = app.flush(Prompt::Quiet);
    check(
        result == SaveResult::Saved && fs::read_to_string(&path).ok() == app.document_text(),
        "flush recreated the file",
    );
}

/// Renames the file on disk (like Finder) and lets the real watcher
/// report it; `rename_check_step` checks the document followed.
fn rename_step(app: &AppDelegate) {
    let Some(path) = app.document_path() else {
        return;
    };
    let to = renamed_path(&path);
    if let Err(err) = fs::rename(&path, &to) {
        eprintln!("selftest: rename failed: {err} FAIL");
    }
}

fn rename_check_step(app: &AppDelegate) {
    let Some(path) = app.document_path() else {
        return;
    };
    let title = app.window().map(|w| w.title().to_string());
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    check(
        path.file_stem()
            .is_some_and(|s| s.to_string_lossy().ends_with(" renamed"))
            && title == name,
        &format!("followed the rename to {}", path.display()),
    );
    check(
        app.document_state() == Some((false, false, false)),
        "renamed document is clean",
    );
}

/// An edited untitled document: File > Open… and closing the window must
/// ask first, and Cancel keeps everything (window open, text intact).
fn untitled_step(app: &AppDelegate) {
    app.load(Document::new_untitled());
    insert(app, 0, "draft");
    let shown = alerts_shown();
    answer_next(&[2]); // Cancel
    app.open_file();
    check(
        alerts_shown() == shown + 1 && app.document_text().as_deref() == Some("draft"),
        "open asks about untitled edits; cancel keeps them",
    );
    let Some(window) = app.window() else { return };
    answer_next(&[2]); // Cancel
    window.performClose(None);
    check(
        window.isVisible() && alerts_shown() == shown + 2,
        "close asks about untitled edits; cancel keeps the window",
    );
    report_sync(app, "untitled");
}

/// Closes the window with "Don't Save": the app then quits (last window)
/// without asking a second time (an extra alert would log `FAIL`).
fn close_step(app: &AppDelegate) {
    eprintln!("selftest: done; closing the window (Don't Save)");
    answer_next(&[1]);
    if let Some(window) = app.window() {
        window.performClose(None);
    }
}

/// Conflict copies of `path` currently on disk.
fn conflict_copies(path: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(stem)) = (path.parent(), path.file_stem()) else {
        return Vec::new();
    };
    let prefix = format!("{} (conflict ", stem.to_string_lossy());
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with(&prefix))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn new_copies(path: &Path, before: &[PathBuf]) -> Vec<PathBuf> {
    conflict_copies(path)
        .into_iter()
        .filter(|p| !before.contains(p))
        .collect()
}

/// `<stem> renamed.<ext>` next to `path`.
fn renamed_path(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let name = match path.extension() {
        Some(ext) => format!("{stem} renamed.{}", ext.to_string_lossy()),
        None => format!("{stem} renamed"),
    };
    path.with_file_name(name)
}

/// Are the text view's marked-text attributes present on the marked text?
fn report_marked_attributes(app: &AppDelegate, step: &str) {
    let Some(editor) = app.editor() else { return };
    let view = &editor.text_view;
    let (Some(storage), Some(attributes)) = (editor.storage(), view.markedTextAttributes()) else {
        eprintln!("selftest: {step}: no marked-text attributes");
        return;
    };
    let marked = view.markedRange();
    if !view.hasMarkedText() || marked.length == 0 {
        check(false, &format!("{step}: has marked text"));
        return;
    }
    let keys = attributes.allKeys();
    let present = (0..keys.count())
        .filter(|&i| {
            let key = keys.objectAtIndex(i);
            // SAFETY: the marked range is inside the storage; a null
            // effective-range pointer is allowed.
            unsafe {
                storage
                    .attribute_atIndex_effectiveRange(&key, marked.location, ptr::null_mut())
                    .is_some()
            }
        })
        .count();
    check(
        present == keys.count(),
        &format!(
            "{step}: marked attributes {present}/{} present",
            keys.count()
        ),
    );
}

fn insert(app: &AppDelegate, at: usize, text: &str) {
    let Some(editor) = app.editor() else { return };
    editor.text_view.setSelectedRange(NSRange::new(at, 0));
    let replacement = NSRange::new(NSNotFound as usize, 0);
    // SAFETY: the inserted object is an NSString, as the protocol expects;
    // NSNotFound means "replace the selection".
    unsafe {
        editor
            .text_view
            .insertText_replacementRange(&NSString::from_str(text), replacement);
    }
}

fn report_sync(app: &AppDelegate, step: &str) {
    let view_text = app.editor().map(|e| e.text_view.string().to_string());
    let ok = view_text.is_some() && view_text == app.document_text();
    eprintln!(
        "selftest: {step}: document {} view",
        if ok { "==" } else { "!=" }
    );
}

/// Compares the storage's attributes with a fresh `highlight_all`.
fn report_styling(app: &AppDelegate) {
    let (Some(editor), Some(styler)) = (app.editor(), app.styler()) else {
        return;
    };
    let Some(storage) = editor.storage() else {
        return;
    };
    let text = storage.string().to_string();
    let restyle = Highlighter::default().highlight_all(&text);
    let gutter = editor.layout().gutter;
    let (mut checks, mut mismatches) = (0, 0);
    for span in restyle.spans.iter().filter(|s| !s.range.is_empty()) {
        let at = span.range.start;
        let attr = |key| {
            // SAFETY: `at` is inside the string; a null effective-range
            // pointer is allowed. Keys are AppKit-exported constants.
            unsafe { storage.attribute_atIndex_effectiveRange(key, at, ptr::null_mut()) }
        };
        let mut check = |ok: bool, what: &str| {
            checks += 1;
            if !ok {
                mismatches += 1;
                eprintln!("selftest: mismatch at {at}: {what} for {:?}", span.kind);
            }
        };
        if span.is_greyed() {
            // SAFETY: AppKit-exported constant.
            let fg = attr(unsafe { NSForegroundColorAttributeName });
            check(styler.is_syntax_colour(fg.as_deref()), "not greyed");
        }
        match span.kind {
            SpanKind::Heading { .. } | SpanKind::Strong => {
                // SAFETY: AppKit-exported constant.
                let font = attr(unsafe { NSFontAttributeName });
                check(styler.is_bold(font.as_deref()), "not bold");
            }
            SpanKind::HeadingMarker { .. } => {
                // SAFETY: AppKit-exported constant.
                let style = attr(unsafe { NSParagraphStyleAttributeName })
                    .and_then(|s| s.downcast::<NSParagraphStyle>().ok());
                let hangs = style
                    .is_some_and(|s| s.firstLineHeadIndent() < gutter && s.headIndent() == gutter);
                check(hangs, "marker not hanging");
            }
            _ => {}
        }
    }
    eprintln!("selftest: styling: {checks} checks, {mismatches} mismatches");
}
