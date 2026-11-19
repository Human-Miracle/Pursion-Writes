//! Dev aid: `PURSION_SNAPSHOT=/path/out.png` renders the first window's
//! content view to a PNG shortly after launch. Unlike `screencapture`, this
//! needs no Screen Recording permission, so agents and CI can verify the UI.
//!
//! The caret and the system titlebar are not part of the capture.

use std::path::PathBuf;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSBitmapImageFileType};
use objc2_foundation::{NSDictionary, NSString, NSTimer};

/// Env var naming the PNG to write.
pub const ENV_VAR: &str = "PURSION_SNAPSHOT";
/// Delay so the first layout/draw pass has completed.
const DELAY_SECONDS: f64 = 1.0;

/// Schedules a one-shot capture if `PURSION_SNAPSHOT` is set.
pub fn schedule_from_env() {
    let Some(path) = std::env::var_os(ENV_VAR).map(PathBuf::from) else {
        return;
    };
    // Captures only a `PathBuf` (Send), as the timer API requires.
    let block = RcBlock::new(
        move |_timer: NonNull<NSTimer>| match MainThreadMarker::new() {
            Some(mtm) => capture(mtm, &path),
            None => eprintln!("snapshot: timer fired off the main thread"),
        },
    );
    // SAFETY: the block is Send-safe (captures only a PathBuf). A scheduled
    // timer fires on the current (main) run loop.
    let _timer = unsafe {
        NSTimer::scheduledTimerWithTimeInterval_repeats_block(DELAY_SECONDS, false, &block)
    };
}

fn capture(mtm: MainThreadMarker, path: &std::path::Path) {
    let windows = NSApplication::sharedApplication(mtm).windows();
    let Some(view) = windows.firstObject().and_then(|w| w.contentView()) else {
        eprintln!("snapshot: no window to capture");
        return;
    };
    let bounds = view.bounds();
    let Some(rep) = view.bitmapImageRepForCachingDisplayInRect(bounds) else {
        eprintln!("snapshot: could not create bitmap");
        return;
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
}
