//! Pursion Writes — native macOS Markdown writing app.
//!
//! This crate is the ONLY one allowed to use `unsafe` and AppKit; all logic
//! lives in `pursion-core`, `pursion-style` and `pursion-search`.
//!
//! Phase 0 spike: NSApplication + menu + NSWindow + TextKit 2 NSTextView,
//! bundled iA Writer Quattro font, 64-character measure, 1.5x line height,
//! design-token colours that follow light/dark.

#[cfg(target_os = "macos")]
mod delegate;
#[cfg(target_os = "macos")]
mod editor;
#[cfg(target_os = "macos")]
mod fonts;
#[cfg(target_os = "macos")]
mod layout;
#[cfg(target_os = "macos")]
mod menu;
#[cfg(target_os = "macos")]
mod snapshot;
#[cfg(target_os = "macos")]
mod text_view;
#[cfg(target_os = "macos")]
mod theme;

// Linked now so versions are pinned and resolved; later phases use them.
#[cfg(target_os = "macos")]
use objc2_natural_language as _;
use pursion_search as _;
#[cfg(target_os = "macos")]
use {dispatch2 as _, pursion_style as _};

/// Bundle identifier used in Info.plist and for user defaults.
pub const BUNDLE_ID: &str = "com.pursion.writes";
/// User-visible app name.
pub const APP_NAME: &str = "Pursion Writes";

/// Text shown when the app is started without a file argument.
#[cfg(target_os = "macos")]
const WELCOME_TEXT: &str = include_str!("welcome.md");

/// What the first window shows.
#[cfg(target_os = "macos")]
pub struct InitialDocument {
    /// The Markdown source.
    pub text: String,
    /// File name for the window subtitle, if a file was opened.
    pub file_name: Option<String>,
}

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

/// Loads the file argument or falls back to the welcome text. Errors are
/// reported on stderr and never abort startup.
#[cfg(target_os = "macos")]
fn initial_document() -> InitialDocument {
    let arg = file_argument();
    if let Some(arg) = arg {
        let path = std::path::PathBuf::from(arg);
        match pursion_core::Document::open(&path) {
            Ok(doc) => {
                return InitialDocument {
                    text: doc.text().to_owned(),
                    file_name: path.file_name().map(|n| n.to_string_lossy().into_owned()),
                }
            }
            Err(err) => eprintln!("{APP_NAME}: could not open {}: {err}", path.display()),
        }
    }
    InitialDocument {
        text: WELCOME_TEXT.to_owned(),
        file_name: None,
    }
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
