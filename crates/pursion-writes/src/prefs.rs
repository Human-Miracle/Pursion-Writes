//! Where the app keeps its settings and its default library, with two
//! test-only overrides so a self-test can play a brand-new user without
//! touching the real preferences or `~/Documents`:
//!
//! * `PURSION_DEFAULTS_SUITE=<name or /abs/path>`: every setting goes to
//!   `-[NSUserDefaults initWithSuiteName:]` instead of the standard
//!   defaults (`com.pursion.writes`). An absolute path names a plist file.
//! * `PURSION_DOCUMENTS_DIR=<dir>`: used instead of `~/Documents` for the
//!   default library (`<dir>/Pursion Writes`).
//!
//! Every `NSUserDefaults` access in the app goes through [`defaults`].

use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_foundation::{
    NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask, NSString, NSUserDefaults,
};

/// Env var naming a defaults suite to use instead of the standard defaults.
pub const ENV_DEFAULTS_SUITE: &str = "PURSION_DEFAULTS_SUITE";
/// Env var naming a folder to use instead of `~/Documents`.
pub const ENV_DOCUMENTS_DIR: &str = "PURSION_DOCUMENTS_DIR";

/// The user defaults: the standard ones, or the `PURSION_DEFAULTS_SUITE`
/// suite when that is set (self-tests).
pub fn defaults() -> Retained<NSUserDefaults> {
    if let Some(suite) = std::env::var_os(ENV_DEFAULTS_SUITE).filter(|s| !s.is_empty()) {
        let name = NSString::from_str(&suite.to_string_lossy());
        if let Some(suite) = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&name))
        {
            return suite;
        }
        // Never fall back to the real preferences when a test asked for a
        // suite: a nil suite (e.g. the app's own bundle id) is a test bug.
        eprintln!(
            "{}: invalid {ENV_DEFAULTS_SUITE}; using a volatile suite",
            crate::APP_NAME
        );
        let volatile = NSString::from_str("com.pursion.writes.invalid-suite");
        if let Some(suite) =
            NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&volatile))
        {
            return suite;
        }
    }
    NSUserDefaults::standardUserDefaults()
}

pub fn string(key: &str) -> Option<String> {
    defaults()
        .stringForKey(&NSString::from_str(key))
        .map(|s| s.to_string())
}

pub fn set_string(key: &str, value: &str) {
    let value = NSString::from_str(value);
    // SAFETY: an NSString is a valid property-list value.
    unsafe { defaults().setObject_forKey(Some(&value), &NSString::from_str(key)) };
}

/// The stored bool, or `None` when the key was never written.
pub fn bool(key: &str) -> Option<bool> {
    let defaults = defaults();
    let key = NSString::from_str(key);
    defaults
        .objectForKey(&key)
        .map(|_| defaults.boolForKey(&key))
}

pub fn set_bool(key: &str, value: bool) {
    defaults().setBool_forKey(value, &NSString::from_str(key));
}

/// The user's Documents folder (or `PURSION_DOCUMENTS_DIR`).
pub fn documents_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(ENV_DOCUMENTS_DIR).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let urls = NSFileManager::defaultManager().URLsForDirectory_inDomains(
        NSSearchPathDirectory::DocumentDirectory,
        NSSearchPathDomainMask::UserDomainMask,
    );
    urls.firstObject()
        .and_then(|url| url.path())
        .map(|p| PathBuf::from(p.to_string()))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Documents")))
}

/// True when a dev harness drives this run (any `PURSION_*` variable) and
/// `PURSION_DOCUMENTS_DIR` is not set. Such runs never create the default
/// library or open notes on their own unless `PURSION_DOCUMENTS_DIR` points
/// them somewhere safe, so a harness can't write into a real library.
pub fn harness_without_documents_override() -> bool {
    if std::env::var_os(ENV_DOCUMENTS_DIR).is_some() {
        return false;
    }
    std::env::vars_os().any(|(name, _)| name.to_string_lossy().starts_with("PURSION_"))
}
