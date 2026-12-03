//! Pursion Writes — native macOS Markdown writing app.
//!
//! This crate is the ONLY one allowed to use `unsafe` and AppKit; all logic
//! lives in `pursion-core`, `pursion-style` and `pursion-search`.
//!
//! Phase 1: one window editing one Markdown file. TextKit 2 NSTextView kept
//! in sync with a `pursion_core::Document`, incremental `pursion_style`
//! highlighting (greyed syntax, hanging heading/list markers), autosave
//! with conflict detection and external-change reload.

#[cfg(target_os = "macos")]
mod acknowledgements;
#[cfg(target_os = "macos")]
mod crud;
#[cfg(target_os = "macos")]
mod crud_selftest;
#[cfg(target_os = "macos")]
mod delegate;
#[cfg(target_os = "macos")]
mod dictation;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // used by `dictation`
mod dictation_text;
#[cfg(target_os = "macos")]
mod editor;
#[cfg(target_os = "macos")]
mod empty_page;
#[cfg(target_os = "macos")]
mod focus;
#[cfg(target_os = "macos")]
mod fonts;
#[cfg(target_os = "macos")]
mod fontsize;
mod format_cmds;
mod format_selftest;
mod formatbar;
#[cfg(target_os = "macos")]
mod integration_selftest;
#[cfg(target_os = "macos")]
mod layout;
#[cfg(target_os = "macos")]
mod library;
#[cfg(target_os = "macos")]
mod library_selftest;
#[cfg(target_os = "macos")]
mod menu;
#[cfg(target_os = "macos")]
mod menu_selftest;
#[cfg(target_os = "macos")]
mod onboarding;
#[cfg(target_os = "macos")]
mod onboarding_selftest;
#[cfg(target_os = "macos")]
mod overlay;
#[cfg(target_os = "macos")]
mod palette;
#[cfg(target_os = "macos")]
mod pos;
#[cfg(target_os = "macos")]
mod prefs;
#[cfg(target_os = "macos")]
mod preview;
#[cfg(target_os = "macos")]
mod search_panel;
#[cfg(target_os = "macos")]
mod selftest;
#[cfg(target_os = "macos")]
mod session;
#[cfg(target_os = "macos")]
mod snapshot;
#[cfg(target_os = "macos")]
mod stats;
#[cfg(target_os = "macos")]
mod styling;
#[cfg(target_os = "macos")]
mod switcher;
#[cfg(target_os = "macos")]
mod text_view;
#[cfg(target_os = "macos")]
mod theme;
#[cfg(target_os = "macos")]
mod titlebar;
#[cfg(target_os = "macos")]
mod typewriter;
#[cfg(target_os = "macos")]
mod view;

// Linked now so versions are pinned and resolved; later phases use them.
use pursion_search as _;

/// Bundle identifier used in Info.plist and for user defaults.
pub const BUNDLE_ID: &str = "com.pursion.writes";
/// User-visible app name.
pub const APP_NAME: &str = "Pursion Writes";

/// Text shown when the app is started without a file argument.
#[cfg(target_os = "macos")]
const WELCOME_TEXT: &str = include_str!("welcome.md");

/// The first positional argument. Skips `-psn_…` (old Finder launches) and
/// `-Key value` pairs, which Cocoa reads as the NSUserDefaults argument
/// domain (e.g. `-NSRequiresAquaSystemAppearance YES`).
#[cfg(target_os = "macos")]
fn file_argument() -> Option<std::ffi::OsString> {
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        if text.starts_with("-psn_") {
            continue;
        }
        if text.starts_with('-') {
            args.next();
            continue;
        }
        return Some(arg);
    }
    None
}

/// Opens the file argument or falls back to the (untitled) welcome text.
/// Errors are reported on stderr and never abort startup.
#[cfg(target_os = "macos")]
fn initial_document() -> pursion_core::Document {
    if let Some(arg) = file_argument() {
        let path = std::path::PathBuf::from(arg);
        match pursion_core::Document::open(&path) {
            Ok(doc) => return doc,
            Err(err) => eprintln!("{APP_NAME}: could not open {}: {err}", path.display()),
        }
    }
    let mut doc = pursion_core::Document::new_untitled();
    doc.set_text(WELCOME_TEXT.to_owned());
    doc
}

#[cfg(target_os = "macos")]
fn main() {
    use objc2::runtime::ProtocolObject;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    use objc2_foundation::{NSProcessInfo, NSString};

    #[allow(clippy::expect_used)] // Programmer error: Rust runs `main` on the main thread.
    let mtm = MainThreadMarker::new().expect("main() must run on the main thread");

    // Unbundled `cargo run` builds otherwise show the binary name in the
    // menu bar; inside the .app bundle the Info.plist name wins anyway.
    NSProcessInfo::processInfo().setProcessName(&NSString::from_str(APP_NAME));

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    app.setMainMenu(Some(&menu::build_main_menu(mtm, &app)));

    let delegate = delegate::AppDelegate::new(mtm, initial_document());
    // NSApplication holds its delegate weakly; `delegate` lives on this
    // stack frame for the whole `run()` (terminate exits the process).
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("{APP_NAME} ({BUNDLE_ID}) only runs on macOS");
    std::process::exit(1);
}
