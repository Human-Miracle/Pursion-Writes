//! Dev aid: `PURSION_SELFTEST=1` drives programmatic edits through the text
//! view shortly after launch (the same path as typing: undo registration,
//! then the text-storage delegate) and checks that the `Document` stays in
//! sync and that the incrementally applied styling matches a fresh full
//! highlight. Results go to stderr as `selftest: ...` lines. The edits are
//! real, so autosave writes them: run it on a scratch copy.

use std::ptr::{self, NonNull};

use block2::RcBlock;
use objc2::runtime::AnyObject;
use objc2::{msg_send, MainThreadMarker};
use objc2_app_kit::{
    NSFontAttributeName, NSForegroundColorAttributeName, NSParagraphStyle,
    NSParagraphStyleAttributeName, NSTextInputClient,
};
use objc2_foundation::{NSNotFound, NSRange, NSString, NSTimer};
use pursion_style::{Highlighter, SpanKind};

use crate::delegate::{with_app, AppDelegate};

/// Env var enabling the self-test.
pub const ENV_VAR: &str = "PURSION_SELFTEST";

const APPENDED: &str = "\n\n## Added *heading*\n\nplain line\n\nemoji é😀 **bold** and `code`\n";

/// Schedules the self-test if `PURSION_SELFTEST` is set. Edits run at
/// 0.4 s; undo/redo run on a later tick so the typing undo group is closed.
pub fn schedule_from_env() {
    if std::env::var_os(ENV_VAR).is_none() {
        return;
    }
    after(0.4, || with_app(edit_step));
    after(0.7, || with_app(undo_step));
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
