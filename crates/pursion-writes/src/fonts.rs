//! Bundled iA Writer Quattro S (SIL OFL 1.1, see `resources/fonts/OFL.txt`).
//! The licence is shown under Help › Acknowledgements… (acknowledgements.rs).
//!
//! Fonts are registered process-wide with CoreText at startup. Inside the
//! .app they may already be active via `ATSApplicationFontsPath`; then
//! registration is skipped.

use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};

use objc2::rc::Retained;
use objc2_app_kit::{NSFont, NSFontWeightRegular};
use objc2_core_foundation::{CFError, CFRetained, CFURL};
use objc2_core_text::{CTFontManagerRegisterFontsForURL, CTFontManagerScope};
use objc2_foundation::{NSBundle, NSString};

/// PostScript name of the body face.
pub const BODY_FONT_NAME: &str = "iAWriterQuattroS-Regular";
/// The one font size (design token).
pub const BODY_FONT_SIZE: f64 = 17.0;

/// `kCTFontManagerErrorAlreadyRegistered`: harmless, the font is usable.
const CT_ERROR_ALREADY_REGISTERED: isize = 105;

/// Font folder name, relative to the bundle's `Contents/Resources`, the
/// executable's `resources/` and this crate's `resources/`.
/// `scripts/bundle.sh` copies `resources/` verbatim and `Info.plist` names
/// the folder in `ATSApplicationFontsPath`, so all of them use this exact
/// lowercase spelling (APFS volumes can be case-sensitive).
const FONT_DIR_NAME: &str = "fonts";

/// Candidate font directories, most specific first:
/// 1. `<App>.app/Contents/Resources/fonts` (packaged app),
/// 2. `<exe dir>/resources/fonts` (copied next to a bare binary),
/// 3. debug builds only: the crate's `resources/fonts` (`cargo run`).
///    Release binaries must not depend on the build machine's paths.
pub(crate) fn font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(res) = NSBundle::mainBundle().resourcePath() {
        dirs.push(PathBuf::from(res.to_string()).join(FONT_DIR_NAME));
    }
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        dirs.push(exe_dir.join("resources").join(FONT_DIR_NAME));
    }
    #[cfg(debug_assertions)]
    dirs.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join(FONT_DIR_NAME),
    );
    dirs
}

/// Registers one font file for this process. `Err` carries the CoreText
/// error code, if any.
fn register_font_file(path: &Path) -> Result<(), Option<isize>> {
    let url = CFURL::from_file_path(path).ok_or(None)?;
    let mut error: *mut CFError = ptr::null_mut();
    // SAFETY: `url` is a valid file CFURL and `error` is a valid out-pointer
    // that CoreText either leaves null or fills with a +1 CFError.
    let ok =
        unsafe { CTFontManagerRegisterFontsForURL(&url, CTFontManagerScope::Process, &mut error) };
    if ok {
        return Ok(());
    }
    let code = NonNull::new(error).map(|error| {
        // SAFETY: CoreText hands out the error under the Create rule (+1),
        // so we take ownership and release it on drop.
        let error = unsafe { CFRetained::from_raw(error) };
        error.code()
    });
    match code {
        Some(CT_ERROR_ALREADY_REGISTERED) => Ok(()),
        other => Err(other),
    }
}

/// Registers every `.ttf`/`.otf` in the first font directory that exists.
/// Returns the number of files registered (0 means "use the fallback").
pub fn register_bundled_fonts() -> usize {
    if NSFont::fontWithName_size(&NSString::from_str(BODY_FONT_NAME), BODY_FONT_SIZE).is_some() {
        return 1; // Already active (ATSApplicationFontsPath or user-installed).
    }
    let Some(dir) = font_dirs().into_iter().find(|d| d.is_dir()) else {
        eprintln!("fonts: no bundled font directory found; using system font");
        return 0;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut count = 0;
    for path in entries.flatten().map(|e| e.path()) {
        let is_font = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf"));
        if !is_font {
            continue;
        }
        match register_font_file(&path) {
            Ok(()) => count += 1,
            Err(code) => eprintln!("fonts: failed to register {} ({code:?})", path.display()),
        }
    }
    count
}

/// The body font, or the system monospaced font when the bundled one is
/// unavailable. The bool is true when the bundled face is in use.
pub fn body_font(size: f64) -> (Retained<NSFont>, bool) {
    match NSFont::fontWithName_size(&NSString::from_str(BODY_FONT_NAME), size) {
        Some(font) => (font, true),
        None => {
            // SAFETY: AppKit-exported constant `NSFontWeight` static.
            let weight = unsafe { NSFontWeightRegular };
            (
                NSFont::monospacedSystemFontOfSize_weight(size, weight),
                false,
            )
        }
    }
}
