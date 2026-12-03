//! First run: a brand-new user gets a library straight away.
//!
//! * At launch, when no library is remembered (`pursion.libraryPath`) or
//!   the remembered folder is gone, the default library
//!   `~/Documents/Pursion Writes` is used (a missing remembered folder,
//!   e.g. on an unplugged drive, stays remembered, so it comes back next
//!   time it is there). When that folder does not exist
//!   it is created with a small starter set (`Welcome.md`,
//!   `Getting Started/Keyboard Shortcuts.md`, `Getting Started/Dictation.md`
//!   and an empty `Projects` folder). Existing files are never overwritten.
//! * The note opened at launch: `Welcome.md` on first run, else the last
//!   note (`pursion.lastNote`), else `Welcome.md`, else the first note, else
//!   the empty page.
//! * Help › Pursion Writes Guide opens `Getting Started/Keyboard
//!   Shortcuts.md` of the open library, recreating it when it was deleted.
//!
//! Dev harness runs (any `PURSION_*` variable) never create the default
//! library or open a note by themselves unless `PURSION_DOCUMENTS_DIR`
//! points somewhere safe (see `prefs.rs`); `PURSION_ONBOARDING_SELFTEST`
//! drives a fresh-user launch that way.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::delegate::AppDelegate;
use crate::{library, prefs, APP_NAME};

/// Name of the default library folder inside Documents.
pub const LIBRARY_FOLDER: &str = "Pursion Writes";
pub const WELCOME: &str = "Welcome.md";
pub const GUIDE: &str = "Getting Started/Keyboard Shortcuts.md";
pub const DICTATION: &str = "Getting Started/Dictation.md";
pub const PROJECTS: &str = "Projects";
/// `NSUserDefaults` key: the last note opened in the remembered library.
pub const DEFAULTS_LAST_NOTE: &str = "pursion.lastNote";

const WELCOME_TEXT: &str = include_str!("starter/Welcome.md");
pub const GUIDE_TEXT: &str = include_str!("starter/Keyboard Shortcuts.md");
const DICTATION_TEXT: &str = include_str!("starter/Dictation.md");

/// The starter notes, by path relative to the library root.
pub const STARTER_NOTES: &[(&str, &str)] = &[
    (WELCOME, WELCOME_TEXT),
    (GUIDE, GUIDE_TEXT),
    (DICTATION, DICTATION_TEXT),
];

// ----- Files (no AppKit) ------------------------------------------------------------

/// Writes `text` to `path` unless something is already there (never
/// overwrites, even in a race). Creates missing parent folders. Returns
/// true when the file was written.
pub fn write_new(path: &Path, text: &str) -> std::io::Result<bool> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path);
    match file {
        Ok(mut file) => {
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(err),
    }
}

/// Whether anything (even a broken link) is at `path`. Only "not found"
/// counts as nothing: any other error (e.g. Documents access denied) is
/// returned, so the starter set is never moved over something unseen.
fn something_at(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Creates the library folder `root` with the starter notes, but only when
/// nothing exists at `root` yet. The notes are written into a hidden
/// sibling folder first and moved into place in one step, so an interrupted
/// first run never leaves half a starter set. Returns true when created.
pub fn create_starter_library(root: &Path) -> std::io::Result<bool> {
    if something_at(root)? {
        return Ok(false);
    }
    let parent = root.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| LIBRARY_FOLDER.to_owned());
    let staging = parent.join(format!(".{name}.starter-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    let built = (|| {
        std::fs::create_dir(&staging)?;
        for (rel, text) in STARTER_NOTES {
            write_new(&staging.join(rel), text)?;
        }
        std::fs::create_dir_all(staging.join(PROJECTS))
    })();
    if let Err(err) = built {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err);
    }
    // Someone made the folder meanwhile (or it can't be checked): keep
    // theirs untouched.
    match something_at(root) {
        Ok(false) => {}
        other => {
            let _ = std::fs::remove_dir_all(&staging);
            return other.map(|_| false);
        }
    }
    if let Err(err) = std::fs::rename(&staging, root) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err);
    }
    Ok(true)
}

/// `<root>/Getting Started/Keyboard Shortcuts.md`, written again when it is
/// missing (an existing one is left as the user edited it).
pub fn ensure_guide(root: &Path) -> std::io::Result<PathBuf> {
    let path = root.join(GUIDE);
    write_new(&path, GUIDE_TEXT)?;
    Ok(path)
}

/// `~/Documents/Pursion Writes` (or under `PURSION_DOCUMENTS_DIR`).
pub fn default_library_path() -> Option<PathBuf> {
    prefs::documents_dir().map(|dir| dir.join(LIBRARY_FOLDER))
}

/// The note to open at launch, from the candidates in order of preference:
/// the last note (unless `fresh`), `Welcome.md`, then the first of `notes`.
/// Only existing files inside `root` qualify.
pub fn launch_note(
    root: &Path,
    fresh: bool,
    last: Option<&Path>,
    notes: &[PathBuf],
) -> Option<PathBuf> {
    let root = std::fs::canonicalize(root).ok()?;
    let inside = |p: &Path| {
        std::fs::canonicalize(p)
            .ok()
            .filter(|c| c.starts_with(&root) && c.is_file())
    };
    let last = if fresh { None } else { last.and_then(inside) };
    last.or_else(|| inside(&root.join(WELCOME)))
        .or_else(|| notes.iter().find_map(|p| inside(p)))
}

// ----- Launch -----------------------------------------------------------------------

/// True for paths macOS may delete on its own (`/tmp`, `/var/folders`, ...).
pub fn is_temporary_path(path: &Path) -> bool {
    [
        "/tmp",
        "/private/tmp",
        "/var/folders",
        "/private/var/folders",
    ]
    .iter()
    .any(|t| path.starts_with(t))
}

/// The library to open at launch and whether it was just created: the
/// remembered one if it still exists, else the default library (created
/// with the starter notes when missing). `None` leaves the app without a
/// library (a harness run, or the folder could not be made).
pub fn launch_library(remembered: Option<PathBuf>) -> Option<(PathBuf, bool)> {
    if let Some(path) = remembered {
        // A library in a temporary folder is wiped by macOS; never keep notes
        // there. Harness runs (suite / documents override) use scratch dirs.
        let real_user = std::env::var_os(prefs::ENV_DEFAULTS_SUITE).is_none()
            && std::env::var_os(prefs::ENV_DOCUMENTS_DIR).is_none();
        if real_user && is_temporary_path(&path) {
            eprintln!(
                "{APP_NAME}: library {} is in a temporary folder; using the default library",
                path.display()
            );
        } else if path.is_dir() {
            return Some((path, false));
        }
        eprintln!(
            "{APP_NAME}: library {} is gone; using the default library",
            path.display()
        );
    }
    if prefs::harness_without_documents_override() {
        return None;
    }
    let root = default_library_path()?;
    match create_starter_library(&root) {
        Ok(true) => {
            eprintln!("{APP_NAME}: created the library {}", root.display());
            Some((root, true))
        }
        Ok(false) if root.is_dir() => Some((root, false)),
        Ok(false) => {
            eprintln!("{APP_NAME}: {} is not a folder", root.display());
            None
        }
        Err(err) => {
            eprintln!("{APP_NAME}: could not create {}: {err}", root.display());
            None
        }
    }
}

/// Opens the launch note of the open library (see [`launch_note`]), or the
/// empty page when it has none.
pub fn open_launch_note(app: &AppDelegate, fresh: bool) {
    let Some(root) = library::library_root() else {
        return;
    };
    let last = prefs::string(DEFAULTS_LAST_NOTE).map(PathBuf::from);
    let mut notes: Vec<PathBuf> = library::entries_snapshot()
        .unwrap_or_default()
        .into_iter()
        .map(|e| e.path)
        .collect();
    notes.sort();
    match launch_note(&root, fresh, last.as_deref(), &notes) {
        Some(path) => {
            library::open_note(app, &path, None);
        }
        None => app.show_empty_page(),
    }
}

// ----- Help › Pursion Writes Guide --------------------------------------------------

/// Opens the keyboard-shortcut guide of the open library, writing it again
/// when it was deleted. Without a library, the default one is opened first.
pub fn show_guide(app: &AppDelegate) {
    let root = match library::library_root() {
        Some(root) => root,
        None => {
            let opened = launch_library(None)
                .filter(|(path, _)| library::open_library(app, path, true, true));
            match opened {
                Some((path, _)) => path,
                None => {
                    app.alert(
                        "The guide could not be opened.",
                        "Choose File › Open Folder as Library… to pick a folder for your notes.",
                        &["OK"],
                        0,
                    );
                    return;
                }
            }
        }
    };
    match ensure_guide(&root) {
        Ok(path) => {
            library::relist(app);
            if library::open_note(app, &path, None) && !library::sidebar_visible() {
                library::toggle_sidebar(app);
            }
        }
        Err(err) => {
            app.alert(
                "The guide could not be opened.",
                &format!("“{GUIDE}” could not be written: {err}"),
                &["OK"],
                0,
            );
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn starter_library_is_created_once_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(LIBRARY_FOLDER);
        assert!(create_starter_library(&root).unwrap());
        for (rel, text) in STARTER_NOTES {
            assert_eq!(std::fs::read_to_string(root.join(rel)).unwrap(), *text);
        }
        assert!(root.join(PROJECTS).is_dir());
        // No staging folder is left behind.
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from(LIBRARY_FOLDER)]);

        std::fs::write(root.join(WELCOME), "mine").unwrap();
        std::fs::remove_file(root.join(DICTATION)).unwrap();
        assert!(!create_starter_library(&root).unwrap());
        assert_eq!(std::fs::read_to_string(root.join(WELCOME)).unwrap(), "mine");
        assert!(
            !root.join(DICTATION).exists(),
            "an existing library is left alone"
        );
    }

    #[test]
    fn an_existing_file_at_the_root_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(LIBRARY_FOLDER);
        std::fs::write(&root, "a file").unwrap();
        assert!(!create_starter_library(&root).unwrap());
        assert_eq!(std::fs::read_to_string(&root).unwrap(), "a file");
    }

    #[test]
    fn guide_is_recreated_but_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = ensure_guide(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), GUIDE_TEXT);
        std::fs::write(&path, "edited").unwrap();
        ensure_guide(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "edited");
        assert!(!write_new(&path, "again").unwrap());
    }

    #[test]
    fn launch_note_prefers_last_then_welcome_then_first() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let a = root.join("a.md");
        let b = root.join("Sub/b.md");
        write_new(&a, "a").unwrap();
        write_new(&b, "b").unwrap();
        let notes = vec![a.clone(), b.clone()];
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap();
        assert_eq!(launch_note(root, false, Some(&b), &notes), Some(canon(&b)));
        assert_eq!(launch_note(root, false, None, &notes), Some(canon(&a)));
        write_new(&root.join(WELCOME), "w").unwrap();
        assert_eq!(
            launch_note(root, true, Some(&b), &notes),
            Some(canon(&root.join(WELCOME))),
            "a fresh library opens Welcome"
        );
        let outside = tempfile::tempdir().unwrap();
        let stray = outside.path().join("x.md");
        write_new(&stray, "x").unwrap();
        assert_eq!(
            launch_note(root, false, Some(&stray), &notes),
            Some(canon(&root.join(WELCOME))),
            "a last note outside the library is ignored"
        );
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(launch_note(empty.path(), false, None, &[]), None);
    }

    #[test]
    fn guide_lists_every_menu_shortcut() {
        for (_, title, shortcut) in crate::menu_selftest::SHORTCUTS {
            // ⌘+ is ⇧⌘= on most keyboards; the guide says ⌘+.
            let shortcut = shortcut.replace("⇧⌘+", "⌘+");
            assert!(
                GUIDE_TEXT
                    .lines()
                    .any(|line| line.contains(title) && line.contains(&shortcut)),
                "the guide is missing {title} {shortcut}"
            );
        }
    }

    #[test]
    fn starter_notes_never_name_another_product() {
        for (_, text) in STARTER_NOTES {
            assert!(
                !text.contains("iA"),
                "starter notes carry only our own name"
            );
        }
    }
}
