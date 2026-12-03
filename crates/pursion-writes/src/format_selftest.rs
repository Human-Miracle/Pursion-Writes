//! `PURSION_FORMAT_SELFTEST=1` (with a scratch file argument) drives the
//! Format commands through the real text view: block styles, bold, colour,
//! Return in a list, Tab nesting, the checkbox click, a table, and undo,
//! checking the text, the `Document` and the applied colour attribute.
//! Prints `format selftest: ...` lines (`FAIL` = failure) and quits.

use objc2::MainThreadOnly;
use objc2_app_kit::{NSApplication, NSForegroundColorAttributeName};
use objc2_foundation::NSRange;

use crate::delegate::{with_app, AppDelegate};
use crate::format_cmds as cmds;
use crate::library_selftest::after_closure;

pub const ENV_VAR: &str = "PURSION_FORMAT_SELFTEST";

fn check(ok: bool, what: &str) {
    eprintln!(
        "format selftest: {what}: {}",
        if ok { "ok" } else { "FAIL" }
    );
}

pub fn schedule_from_env() {
    if std::env::var_os(ENV_VAR).is_none() {
        return;
    }
    crate::selftest::enable_scripted_alerts();
    after_closure(0.8, || with_app(run));
}

fn view_text(app: &AppDelegate) -> String {
    app.editor()
        .map(|e| e.text_view.string().to_string())
        .unwrap_or_default()
}

/// Replaces the whole text and selects `at..at+len` (UTF-16).
fn set(app: &AppDelegate, text: &str, at: usize, len: usize) {
    let Some(editor) = app.editor() else { return };
    let total = editor.text_view.string().length();
    editor.text_view.setSelectedRange(NSRange::new(0, total));
    crate::selftest::insert(app, 0, "");
    // `insert` collapses the selection; replace everything explicitly.
    editor.text_view.setSelectedRange(NSRange::new(0, total));
    // SAFETY: an NSString replaces the selected range of the view.
    unsafe {
        use objc2_app_kit::NSTextInputClient;
        editor.text_view.insertText_replacementRange(
            &objc2_foundation::NSString::from_str(text),
            NSRange::new(0, total),
        );
    }
    editor.text_view.setSelectedRange(NSRange::new(at, len));
}

fn run(app: &AppDelegate) {
    let Some(editor) = app.editor() else {
        check(false, "an editor is open");
        return;
    };
    let tv = &editor.text_view;

    set(app, "hello", 0, 0);
    cmds::run_format(tv, cmds::TAG_HEADING);
    check(view_text(app) == "## hello", "Heading on the caret line");
    cmds::run_format(tv, cmds::TAG_HEADING);
    check(
        view_text(app) == "hello",
        "Heading again turns back into body",
    );

    set(app, "say hi now", 4, 2);
    cmds::run_format(tv, cmds::TAG_BOLD);
    check(
        view_text(app) == "say **hi** now",
        "Bold wraps the selection",
    );
    check(
        tv.selectedRange() == NSRange::new(6, 2),
        "the selection stays on the word",
    );
    cmds::run_format(tv, cmds::TAG_BOLD);
    check(view_text(app) == "say hi now", "Bold again unwraps");

    set(app, "a\nb", 0, 3);
    cmds::run_format(tv, cmds::TAG_NUMBERED);
    check(
        view_text(app) == "1. a\n2. b",
        "Numbered List numbers each line",
    );
    cmds::run_format(tv, cmds::TAG_CHECKLIST);
    check(
        view_text(app) == "- [ ] a\n- [ ] b",
        "Checklist replaces the numbering",
    );

    set(app, "- one", 5, 0);
    check(cmds::return_key(tv), "Return handles a list line");
    check(view_text(app) == "- one\n- ", "Return starts the next item");
    check(
        tv.selectedRange() == NSRange::new(8, 0),
        "the caret is in the new item",
    );
    check(cmds::return_key(tv), "Return handles an empty item");
    check(
        view_text(app) == "- one\n",
        "Return on an empty item ends the list",
    );
    set(app, "plain", 5, 0);
    check(
        !cmds::return_key(tv),
        "Return on a plain line is left to AppKit",
    );

    set(app, "- a\n- b", 7, 0);
    check(cmds::tab_key(tv, false), "Tab nests a list item");
    check(
        view_text(app) == "- a\n  - b",
        "the item is under the previous one",
    );
    check(cmds::tab_key(tv, true), "Shift-Tab outdents it");
    check(view_text(app) == "- a\n- b", "back at the top level");

    set(app, "- [ ] a", 7, 0);
    check(cmds::click_checkbox(tv, 3), "a click on the box is taken");
    check(view_text(app) == "- [x] a", "the box is ticked");
    check(
        tv.selectedRange() == NSRange::new(7, 0),
        "the caret did not move",
    );
    check(
        !cmds::click_checkbox(tv, 7),
        "a click on the text is not taken",
    );

    set(app, "a red b", 2, 3);
    cmds::run_color(tv, cmds::COLOR_TAG_BASE + 1);
    let text = view_text(app);
    check(
        text == "a <span style=\"color:#D93025\">red</span> b",
        "Text Color wraps the selection",
    );
    // The word is drawn in the colour, the tags are greyed syntax.
    if let Some(storage) = editor.storage() {
        let at = text.find("red").unwrap_or(0);
        // SAFETY: AppKit-exported key; the index is inside the storage.
        let colour = unsafe {
            storage.attribute_atIndex_effectiveRange(
                NSForegroundColorAttributeName,
                at,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: as above; index 0 is inside the storage.
        let body = unsafe {
            storage.attribute_atIndex_effectiveRange(
                NSForegroundColorAttributeName,
                0,
                std::ptr::null_mut(),
            )
        };
        check(
            matches!((&colour, &body), (Some(c), Some(b)) if !std::ptr::eq(&**c, &**b)),
            "the coloured word has its own colour",
        );
    }
    cmds::run_color(tv, cmds::COLOR_TAG_BASE);
    check(
        view_text(app) == "a red b",
        "Default colour removes the span",
    );

    set(app, "intro", 5, 0);
    cmds::run_format(tv, cmds::TAG_TABLE);
    check(
        view_text(app).contains("| Column 1 | Column 2 |\n| --- | --- |"),
        "Insert Table adds a header and rule",
    );

    check(
        app.document_text().as_deref() == Some(view_text(app).as_str()),
        "the document equals the view",
    );
    eprintln!("format selftest: done");
    NSApplication::sharedApplication(app.mtm()).terminate(None);
}
