//! Help › Acknowledgements…: a small, calm, read-only window holding the
//! font licence (SIL Open Font License 1.1) that ships in
//! `Contents/Resources/fonts/OFL.txt`. The licence must travel with the
//! fonts, so it is shown here rather than in the About panel.
//!
//! `PURSION_ACKNOWLEDGEMENTS_SNAPSHOT=<png>` opens the window at launch and
//! writes it to a PNG (the About-style windows are not part of
//! `PURSION_SNAPSHOT`).

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSFont, NSScrollView, NSTextView, NSView,
    NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

use crate::fonts::font_dirs;

/// Licence file name, inside the font folder (see `fonts::font_dirs`).
const LICENCE_FILE: &str = "OFL.txt";
/// Shown when the licence file cannot be found (an unbundled debug run
/// outside the crate tree, for example).
const MISSING_TEXT: &str =
    "The font licence file could not be found in this copy of Pursion Writes.";
const WINDOW_TITLE: &str = "Acknowledgements";
const WINDOW_SIZE: NSSize = NSSize::new(560.0, 640.0);
const MIN_WINDOW_SIZE: NSSize = NSSize::new(360.0, 240.0);
/// Secondary window text: one size, same family as the rest of the UI.
const TEXT_SIZE: f64 = 13.0;
const TEXT_INSET: NSSize = NSSize::new(24.0, 24.0);
/// Env var that opens the window at launch and names the PNG to write.
const SNAPSHOT_ENV_VAR: &str = "PURSION_ACKNOWLEDGEMENTS_SNAPSHOT";

thread_local! {
    /// The window, built on first use and kept for the rest of the process
    /// (it is hidden, not released, when closed). Main thread only.
    static WINDOW: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
}

/// Shows the window, building it on first use.
pub fn show(mtm: MainThreadMarker) {
    let window = WINDOW.with(|cell| {
        cell.borrow_mut()
            .get_or_insert_with(|| build_window(mtm))
            .clone()
    });
    window.makeKeyAndOrderFront(None);
}

/// Opens the window at launch when `PURSION_ACKNOWLEDGEMENTS_SNAPSHOT` is set.
pub fn schedule_from_env() {
    if std::env::var_os(SNAPSHOT_ENV_VAR).is_none() {
        return;
    }
    if let Some(mtm) = MainThreadMarker::new() {
        show(mtm);
    }
    crate::library_selftest::snapshot_view_later(SNAPSHOT_ENV_VAR, 1.0, content_view);
}

/// The window's content view, for the snapshot harness.
fn content_view() -> Option<Retained<NSView>> {
    WINDOW.with(|cell| cell.borrow().as_ref().and_then(|w| w.contentView()))
}

/// The licence text exactly as shipped. The licence itself names the
/// typefaces and their copyright holder, which it requires.
fn licence_text() -> String {
    font_dirs()
        .iter()
        .find_map(|dir| std::fs::read_to_string(dir.join(LICENCE_FILE)).ok())
        .unwrap_or_else(|| MISSING_TEXT.to_owned())
}

fn build_window(mtm: MainThreadMarker) -> Retained<NSWindow> {
    let frame = NSRect::new(NSPoint::ZERO, WINDOW_SIZE);
    let style =
        NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Resizable;
    // SAFETY: designated initialiser with a valid rect, style and backing.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: we own the window through `Retained`; without this AppKit would
    // also release it on close, causing a double free.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str(WINDOW_TITLE));
    window.setMinSize(MIN_WINDOW_SIZE);
    window.center();

    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);
    scroll.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );

    // Read-only, selectable text that wraps to the window width.
    let text = NSTextView::initWithFrame(NSTextView::alloc(mtm), frame);
    text.setEditable(false);
    text.setSelectable(true);
    text.setRichText(false);
    text.setTextContainerInset(TEXT_INSET);
    text.setFont(Some(&NSFont::systemFontOfSize(TEXT_SIZE)));
    text.setString(&NSString::from_str(&licence_text()));
    text.setMinSize(NSSize::new(0.0, frame.size.height));
    text.setMaxSize(NSSize::new(f64::MAX, f64::MAX));
    text.setVerticallyResizable(true);
    text.setHorizontallyResizable(false);
    text.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    // SAFETY: the text container belongs to the text view for its lifetime;
    // only its width tracking and size are changed here.
    if let Some(container) = unsafe { text.textContainer() } {
        container.setWidthTracksTextView(true);
        container.setContainerSize(NSSize::new(frame.size.width, f64::MAX));
    }

    scroll.setDocumentView(Some(&text));
    window.setContentView(Some(&scroll));
    window
}
