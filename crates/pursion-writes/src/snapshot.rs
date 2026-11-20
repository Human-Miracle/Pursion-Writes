//! Dev aid: `PURSION_SNAPSHOT=/path/out.png` renders the first window's
//! content view to a PNG shortly after launch (`PURSION_SNAPSHOT_DELAY`
//! seconds, default 1). Unlike `screencapture`, this
//! needs no Screen Recording permission, so agents and CI can verify the UI.
//!
//! The caret and the system titlebar are not part of the capture, unless
//! `PURSION_SNAPSHOT_FRAME=1` asks for the whole window frame (title bar
//! and its buttons included; the traffic lights may be missing).

use std::path::PathBuf;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSBitmapImageFileType, NSView, NSWindow};
use objc2_foundation::{NSDictionary, NSString, NSTimer};

use crate::text_view::{PursionTextView, CARET_WIDTH};

/// Env var naming the PNG to write.
pub const ENV_VAR: &str = "PURSION_SNAPSHOT";
/// Optional env var overriding the delay, in seconds.
pub const DELAY_ENV_VAR: &str = "PURSION_SNAPSHOT_DELAY";
/// Env var: `1` captures the window frame view (with the title bar).
pub const FRAME_ENV_VAR: &str = "PURSION_SNAPSHOT_FRAME";
/// Default delay so the first layout/draw pass has completed.
const DELAY_SECONDS: f64 = 1.0;

/// Schedules a one-shot capture if `PURSION_SNAPSHOT` is set.
pub fn schedule_from_env() {
    let Some(path) = std::env::var_os(ENV_VAR).map(PathBuf::from) else {
        return;
    };
    let delay = std::env::var(DELAY_ENV_VAR)
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d >= 0.0)
        .unwrap_or(DELAY_SECONDS);
    // Captures only a `PathBuf` (Send), as the timer API requires.
    let block = RcBlock::new(
        move |_timer: NonNull<NSTimer>| match MainThreadMarker::new() {
            Some(mtm) => capture(mtm, &path),
            None => eprintln!("snapshot: timer fired off the main thread"),
        },
    );
    // SAFETY: the block is Send-safe (captures only a PathBuf). A scheduled
    // timer fires on the current (main) run loop.
    let _timer =
        unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(delay, false, &block) };
}

fn capture(mtm: MainThreadMarker, path: &std::path::Path) {
    // A cached view render cannot capture web content: ask the web view.
    let mut shown_preview = false;
    crate::delegate::with_app(|app| {
        if let Some(preview) = app.preview().filter(|p| p.is_visible()) {
            preview.snapshot(path.to_path_buf());
            shown_preview = true;
        }
    });
    if shown_preview {
        return;
    }
    let windows = NSApplication::sharedApplication(mtm).windows();
    let Some(window) = windows.firstObject() else {
        eprintln!("snapshot: no window to capture");
        return;
    };
    if std::env::var(FRAME_ENV_VAR).is_ok_and(|v| v == "1") {
        write_window_png(&window, path);
    } else if let Some(view) = window.contentView() {
        write_png(&view, path);
    }
    log_caret();
}

/// Renders the whole window frame (title bar included) to a PNG.
pub fn write_window_png(window: &NSWindow, path: &std::path::Path) -> bool {
    // SAFETY: the frame view is owned by `window`, which outlives this call.
    match window.contentView().and_then(|v| unsafe { v.superview() }) {
        Some(frame) => write_png(&frame, path),
        None => {
            eprintln!("snapshot: window has no frame view");
            false
        }
    }
}

/// Renders `view` to a PNG at `path`. Returns true when written.
pub fn write_png(view: &NSView, path: &std::path::Path) -> bool {
    let bounds = view.bounds();
    let Some(rep) = view.bitmapImageRepForCachingDisplayInRect(bounds) else {
        eprintln!("snapshot: could not create bitmap");
        return false;
    };
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
    // SAFETY: an empty properties dictionary is valid for every file type.
    let png = unsafe {
        rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    };
    let written = png.is_some_and(|data| {
        data.writeToFile_atomically(&NSString::from_str(&path.to_string_lossy()), true)
    });
    if written {
        eprintln!("snapshot: wrote {}", path.display());
    } else {
        eprintln!("snapshot: failed to write {}", path.display());
    }
    written
}

/// The caret is not in the bitmap, so report its geometry instead: the
/// macOS 14+ `NSTextInsertionIndicator` frames (or that the legacy
/// `drawInsertionPointInRect:` path is in use).
fn log_caret() {
    let mut text_view: Option<Retained<PursionTextView>> = None;
    crate::delegate::with_app(|app| {
        text_view = app.editor().map(|e| e.text_view.clone());
    });
    let Some(text_view) = text_view else {
        return;
    };
    let indicators = text_view.insertion_indicators();
    if indicators.is_empty() {
        eprintln!("snapshot: caret uses legacy drawing ({CARET_WIDTH} pt rect)");
    }
    for indicator in indicators {
        let frame = indicator.frame();
        eprintln!(
            "snapshot: caret indicator at ({:.1}, {:.1}) size {:.1}x{:.1}, mode {:?}, hidden {}",
            frame.origin.x,
            frame.origin.y,
            frame.size.width,
            frame.size.height,
            indicator.displayMode(),
            indicator.isHidden(),
        );
    }
}
