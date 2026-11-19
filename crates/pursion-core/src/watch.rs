//! Background file watching for a vault.
//!
//! Threading: the callback passed to [`VaultWatcher::start`] runs on a
//! `notify` background thread. The app must hop to the main thread (GCD main
//! queue via `dispatch2`) before touching AppKit or a `Document`.
//!
//! Self-writes: our own atomic saves also produce events. The app filters them
//! by calling [`crate::Document::check_external_change`], which compares
//! content hashes and returns `Unchanged` for our own writes.

use std::path::{Path, PathBuf};

use notify::event::{ModifyKind, RenameMode};
pub use notify::RecursiveMode;
use notify::{Event, EventKind, RecommendedWatcher, Watcher};

use crate::error::{CoreError, Result};
use crate::vault::Vault;

/// A change in the vault, already filtered to note files (or, for
/// [`VaultWatcher::start_file`], to the watched file and its visible
/// siblings).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultEvent {
    /// A note was created or its contents changed (path exists now).
    Changed(PathBuf),
    /// A note no longer exists at this path (deleted or moved away).
    Removed(PathBuf),
    /// A note was renamed and both ends are known (not guaranteed on macOS;
    /// FSEvents often reports a rename as `Removed` + `Changed`).
    Renamed { from: PathBuf, to: PathBuf },
    /// Something structural happened: rescan the vault with [`Vault::list`].
    /// Vault watchers report it for directory changes and for event
    /// overflow; file watchers only for overflow (events were dropped).
    Rescan,
}

/// Which paths a watcher reports.
#[derive(Debug, Clone)]
enum Filter {
    /// Note files; directory changes become [`VaultEvent::Rescan`].
    Notes,
    /// One file, whatever its extension, plus its visible sibling files
    /// (rename candidates); directory changes are ignored.
    File(PathBuf),
}

/// Watches a vault directory, or the folder of one file. Dropping it stops
/// watching.
pub struct VaultWatcher {
    _watcher: RecommendedWatcher,
}

impl std::fmt::Debug for VaultWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultWatcher").finish_non_exhaustive()
    }
}

impl VaultWatcher {
    /// Starts watching `root` (recursively or not, per `mode`) for note
    /// changes. `on_event` is called on a background thread, possibly many
    /// times in a burst; the app should coalesce per path.
    pub fn start<F>(root: &Path, mode: RecursiveMode, on_event: F) -> Result<Self>
    where
        F: Fn(VaultEvent) + Send + 'static,
    {
        Self::start_filtered(root, mode, Filter::Notes, on_event)
    }

    /// Watches the single file `path` (any extension) by watching its folder
    /// non-recursively. Reports `path` itself and the folder's other visible
    /// files (a rename in Finder shows up as `Removed(path)` plus
    /// `Changed(new path)`); temp/hidden files and subfolders are ignored.
    /// `Rescan` means events were lost and the file should be re-checked.
    pub fn start_file<F>(path: &Path, on_event: F) -> Result<Self>
    where
        F: Fn(VaultEvent) + Send + 'static,
    {
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| CoreError::InvalidPath(path.to_path_buf()))?;
        let filter = Filter::File(path.to_path_buf());
        Self::start_filtered(dir, RecursiveMode::NonRecursive, filter, on_event)
    }

    fn start_filtered<F>(
        root: &Path,
        mode: RecursiveMode,
        filter: Filter,
        on_event: F,
    ) -> Result<Self>
    where
        F: Fn(VaultEvent) + Send + 'static,
    {
        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<Event>| match res {
                Ok(ev) => {
                    for e in translate(&ev, &filter) {
                        on_event(e);
                    }
                }
                Err(_) => on_event(VaultEvent::Rescan),
            })?;
        watcher.watch(root, mode)?;
        Ok(Self { _watcher: watcher })
    }
}

/// Maps a raw `notify` event to zero or more [`VaultEvent`]s.
fn translate(ev: &Event, filter: &Filter) -> Vec<VaultEvent> {
    if ev.need_rescan() {
        return vec![VaultEvent::Rescan];
    }
    let accept = |p: &Path| match filter {
        Filter::Notes => Vault::is_note_path(p),
        Filter::File(target) => p == target || (is_visible(p) && !p.is_dir()),
    };
    if let EventKind::Modify(ModifyKind::Name(RenameMode::Both)) = ev.kind {
        if let [from, to] = ev.paths.as_slice() {
            if accept(from) && accept(to) {
                return vec![VaultEvent::Renamed {
                    from: from.clone(),
                    to: to.clone(),
                }];
            }
        }
    }
    if matches!(ev.kind, EventKind::Access(_)) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for p in &ev.paths {
        if accept(p) {
            out.push(if p.exists() {
                VaultEvent::Changed(p.clone())
            } else {
                VaultEvent::Removed(p.clone())
            });
        } else if matches!(filter, Filter::Notes)
            && is_visible_dir_like(p)
            && !out.contains(&VaultEvent::Rescan)
        {
            out.push(VaultEvent::Rescan);
        }
    }
    out
}

/// The file name does not start with `.` (hidden and temp files do).
fn is_visible(p: &Path) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| !n.starts_with('.'))
}

/// A visible path that is (or, if gone, probably was) a directory.
fn is_visible_dir_like(p: &Path) -> bool {
    is_visible(p) && (p.is_dir() || (!p.exists() && p.extension().is_none()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, RemoveKind};

    #[test]
    fn translates_note_events_and_ignores_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let note = dir.path().join("a.md");
        std::fs::write(&note, "x").unwrap();
        let ev = Event::new(EventKind::Create(CreateKind::File)).add_path(note.clone());
        assert_eq!(
            translate(&ev, &Filter::Notes),
            vec![VaultEvent::Changed(note.clone())]
        );

        let tmp = dir.path().join(".a.md.pursion-tmp-1");
        let ev = Event::new(EventKind::Create(CreateKind::File)).add_path(tmp);
        assert!(translate(&ev, &Filter::Notes).is_empty());

        let gone = dir.path().join("gone.md");
        let ev = Event::new(EventKind::Remove(RemoveKind::File)).add_path(gone.clone());
        assert_eq!(
            translate(&ev, &Filter::Notes),
            vec![VaultEvent::Removed(gone)]
        );

        // Folders trigger a rescan of a vault.
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let ev = Event::new(EventKind::Create(CreateKind::Folder)).add_path(sub);
        assert_eq!(translate(&ev, &Filter::Notes), vec![VaultEvent::Rescan]);
    }

    #[test]
    fn file_filter_matches_target_before_extension_and_ignores_folders() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("README");
        std::fs::write(&target, "x").unwrap();
        let filter = Filter::File(target.clone());
        let modify = |p: &Path| {
            Event::new(EventKind::Modify(ModifyKind::Data(
                notify::event::DataChange::Content,
            )))
            .add_path(p.to_path_buf())
        };
        // No `.md` extension, still reported.
        assert_eq!(
            translate(&modify(&target), &filter),
            vec![VaultEvent::Changed(target.clone())]
        );
        // A hidden target (dotfile) is reported too; hidden siblings are not.
        let hidden = dir.path().join(".env");
        assert_eq!(
            translate(&modify(&hidden), &Filter::File(hidden.clone())),
            vec![VaultEvent::Removed(hidden.clone())]
        );
        assert!(translate(&modify(&hidden), &filter).is_empty());
        // Visible siblings are rename candidates.
        let sibling = dir.path().join("renamed.txt");
        std::fs::write(&sibling, "x").unwrap();
        assert_eq!(
            translate(&modify(&sibling), &filter),
            vec![VaultEvent::Changed(sibling.clone())]
        );
        // Folder events are not a rescan for a single file.
        let sub = dir.path().join("build");
        std::fs::create_dir(&sub).unwrap();
        let ev = Event::new(EventKind::Create(CreateKind::Folder)).add_path(sub);
        assert!(translate(&ev, &filter).is_empty());
        // Overflow is.
        let ev = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        assert_eq!(translate(&ev, &filter), vec![VaultEvent::Rescan]);
        // Renames with both ends known involving the target.
        let ev = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
            .add_path(target.clone())
            .add_path(sibling.clone());
        assert_eq!(
            translate(&ev, &filter),
            vec![VaultEvent::Renamed {
                from: target,
                to: sibling,
            }]
        );
    }

    #[test]
    fn start_file_reports_changes_to_a_non_note_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let target = root.join("notes.txt");
        std::fs::write(&target, "one").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let watcher = VaultWatcher::start_file(&target, move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        std::fs::write(&target, "two").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut seen = false;
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(VaultEvent::Changed(p)) if p == target => {
                    seen = true;
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        drop(watcher);
        assert!(seen, "no Changed event for {}", target.display());
        assert!(VaultWatcher::start_file(Path::new("x"), |_| {}).is_err());
    }
}
