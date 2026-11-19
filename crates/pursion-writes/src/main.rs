//! Pursion Writes — native macOS Markdown writing app.
//!
//! Phase 0 placeholder. The AppKit spike (NSApplication + NSWindow +
//! NSTextView via objc2) replaces this. This crate is the ONLY one allowed to
//! use `unsafe` and AppKit; all logic lives in `pursion-core`,
//! `pursion-style` and `pursion-search`.

// Linked now so versions are pinned and resolved; the spike uses them for real.
#[cfg(target_os = "macos")]
use objc2_natural_language as _;
use pursion_search as _;
#[cfg(target_os = "macos")]
use {block2 as _, dispatch2 as _, objc2 as _, objc2_app_kit as _, objc2_foundation as _};

/// Bundle identifier used in Info.plist and for user defaults.
pub const BUNDLE_ID: &str = "com.pursion.writes";
/// User-visible app name.
pub const APP_NAME: &str = "Pursion Writes";

fn main() {
    // Touch the pure crates so the dependency graph is exercised at link time.
    let doc = pursion_core::Document::new_untitled();
    let _ = pursion_style::to_html(doc.text());
    println!("{APP_NAME} ({BUNDLE_ID}) — Phase 0 placeholder");
}
