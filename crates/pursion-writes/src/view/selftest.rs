//! Self-test steps for the view features (run under `PURSION_SELFTEST`, on
//! top of the edit steps in `selftest.rs`): font size change, stats text
//! following edits, preview toggle. Nothing is persisted.

use std::ptr::NonNull;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSFont, NSFontAttributeName, NSResponder, NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::NSTimer;

use crate::delegate::{with_app, AppDelegate};
use crate::{fonts, stats};

fn check(ok: bool, what: &str) {
    eprintln!("selftest: {what}: {}", if ok { "ok" } else { "FAIL" });
}

fn after(seconds: f64, f: fn(&AppDelegate)) {
    let block = RcBlock::new(move |_timer: NonNull<NSTimer>| {
        if MainThreadMarker::new().is_some() {
            with_app(f);
        }
    });
    // SAFETY: the block captures only a fn pointer (Send); a scheduled
    // timer fires on the current (main) run loop.
    let _timer =
        unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(seconds, false, &block) };
}

/// Schedules the steps when `PURSION_SELFTEST` is set.
pub fn schedule() {
    if std::env::var_os("PURSION_SELFTEST").is_none() || crate::selftest::dictation_only() {
        return;
    }
    after(0.15, font_step);
    after(0.2, preview_on_step);
    after(0.3, preview_off_step);
    after(0.62, stats_step);
    after(0.8, enter_full_screen_step);
    after(2.2, in_full_screen_step);
    after(2.3, exit_full_screen_step);
    after(3.8, out_of_full_screen_step);
    after(6.3, restore_step);
}

fn font_step(app: &AppDelegate) {
    let Some(editor) = app.editor() else { return };
    app.set_font_size(20.0, false);
    check(app.font_size() == 20.0, "font size: 20 pt");
    check(
        editor.layout().font_size == 20.0,
        "font size: layout rebuilt",
    );
    let at_start = editor.storage().and_then(|storage| {
        // SAFETY: index 0 is inside a non-empty string; a null effective
        // range is allowed. The key is an AppKit-exported constant.
        unsafe {
            storage.attribute_atIndex_effectiveRange(NSFontAttributeName, 0, std::ptr::null_mut())
        }
    });
    let size = at_start
        .and_then(|font| font.downcast::<NSFont>().ok())
        .map(|font| font.pointSize());
    check(size == Some(20.0), "font size: text restyled at 20 pt");
    app.set_font_size(fonts::BODY_FONT_SIZE + 1.0, false);
    check(
        editor.layout().font_size == fonts::BODY_FONT_SIZE + 1.0,
        "font size: 18 pt layout",
    );
    app.set_font_size(20.0, false);
    check(
        editor.layout().font_size == 20.0,
        "font size: back to 20 pt",
    );
}

fn preview_on_step(app: &AppDelegate) {
    if let Some(preview) = app.preview() {
        preview.toggle(app);
        check(preview.is_visible(), "preview: shown by toggle");
    }
    if let Some(overlay) = app.stats() {
        overlay.set_visible(true, || stats::current_summary(app));
    }
}

fn preview_off_step(app: &AppDelegate) {
    if let Some(preview) = app.preview() {
        preview.toggle(app);
        check(!preview.is_visible(), "preview: hidden by toggle");
    }
    let focused = app.window().zip(app.editor()).is_some_and(|(w, e)| {
        w.firstResponder()
            .is_some_and(|r| std::ptr::eq(&*r, e.text_view.as_ref() as &NSResponder))
    });
    check(focused, "preview: editor focused again");
}

fn stats_step(app: &AppDelegate) {
    let (Some(overlay), Some(text)) = (app.stats(), app.document_text()) else {
        return;
    };
    let want = stats::summary(stats::count(&text));
    check(
        overlay.label_text() == want,
        "stats: label follows the edit",
    );
    eprintln!("selftest: stats label = {}", overlay.label_text());
}

fn restore_step(app: &AppDelegate) {
    app.set_font_size(fonts::BODY_FONT_SIZE, false);
    if let Some(overlay) = app.stats() {
        overlay.set_visible(false, String::new);
    }
}

fn enter_full_screen_step(app: &AppDelegate) {
    if let Some(window) = app.window() {
        window.toggleFullScreen(None);
    }
}

/// Full screen: title text hidden, column still centred in the wider view.
fn in_full_screen_step(app: &AppDelegate) {
    let (Some(window), Some(editor)) = (app.window(), app.editor()) else {
        return;
    };
    check(
        window.styleMask().contains(NSWindowStyleMask::FullScreen),
        "full screen: entered",
    );
    check(
        window.titleVisibility() == NSWindowTitleVisibility::Hidden,
        "full screen: title text hidden",
    );
    let visible = editor.scroll_view.contentSize();
    let column = editor.layout().column(visible.width);
    let inset = editor.text_view.textContainerInset().width;
    let right = visible.width - inset - column.container_width;
    eprintln!(
        "selftest: full screen: view {:.0} pt wide, left inset {inset:.1}, right {right:.1}",
        visible.width
    );
    // The gutter hangs left of the body column: the body is what centres.
    let left = inset + column.container_width - editor.layout().measure;
    check(
        (left - right).abs() <= 1.0,
        "full screen: body column centred",
    );
}

fn exit_full_screen_step(app: &AppDelegate) {
    if let Some(window) = app.window() {
        window.toggleFullScreen(None);
    }
}

fn out_of_full_screen_step(app: &AppDelegate) {
    let Some(window) = app.window() else { return };
    check(
        !window.styleMask().contains(NSWindowStyleMask::FullScreen),
        "full screen: left",
    );
    check(
        window.titleVisibility() == NSWindowTitleVisibility::Visible,
        "full screen: title text back",
    );
}
