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
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::error::Result;
use crate::vault::Vault;

/// A change in the vault, already filtered to note files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultEvent {
    /// A note was created or its contents changed (path exists now).
    Changed(PathBuf),
    /// A note no longer exists at this path (deleted or moved away).
    Removed(PathBuf),
    /// A note was renamed and both ends are known (not guaranteed on macOS;
    /// FSEvents often reports a rename as `Removed` + `Changed`).
    Renamed { from: PathBuf, to: PathBuf },
    /// Something structural happened (directory change, overflow): rescan the
    /// vault with [`Vault::list`].
    Rescan,
}

/// Watches a vault directory recursively. Dropping it stops watching.
pub struct VaultWatcher {
    _watcher: RecommendedWatcher,
}

impl std::fmt::Debug for VaultWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultWatcher").finish_non_exhaustive()
    }
}

impl VaultWatcher {
    /// Starts watching `root`. `on_event` is called on a background thread,
    /// possibly many times in a burst; the app should coalesce per path.
    pub fn start<F>(root: &Path, on_event: F) -> Result<Self>
    where
        F: Fn(VaultEvent) + Send + 'static,
    {
        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<Event>| match res {
                Ok(ev) => {
                    for e in translate(&ev) {
                        on_event(e);
                    }
                }
                Err(_) => on_event(VaultEvent::Rescan),
            })?;
        watcher.watch(root, RecursiveMode::Recursive)?;
        Ok(Self { _watcher: watcher })
    }
}

/// Maps a raw `notify` event to zero or more [`VaultEvent`]s.
fn translate(ev: &Event) -> Vec<VaultEvent> {
    if ev.need_rescan() {
        return vec![VaultEvent::Rescan];
    }
    if let EventKind::Modify(ModifyKind::Name(RenameMode::Both)) = ev.kind {
        if let [from, to] = ev.paths.as_slice() {
            if Vault::is_note_path(from) && Vault::is_note_path(to) {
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
        if Vault::is_note_path(p) {
            out.push(if p.exists() {
                VaultEvent::Changed(p.clone())
            } else {
                VaultEvent::Removed(p.clone())
            });
        } else if is_visible_dir_like(p) && !out.contains(&VaultEvent::Rescan) {
            out.push(VaultEvent::Rescan);
        }
    }
    out
}

/// A visible path that is (or, if gone, probably was) a directory.
fn is_visible_dir_like(p: &Path) -> bool {
    let visible = p
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| !n.starts_with('.'));
    visible && (p.is_dir() || (!p.exists() && p.extension().is_none()))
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
        assert_eq!(translate(&ev), vec![VaultEvent::Changed(note.clone())]);

        let tmp = dir.path().join(".a.md.pursion-tmp-1");
        let ev = Event::new(EventKind::Create(CreateKind::File)).add_path(tmp);
        assert!(translate(&ev).is_empty());

        let gone = dir.path().join("gone.md");
        let ev = Event::new(EventKind::Remove(RemoveKind::File)).add_path(gone.clone());
        assert_eq!(translate(&ev), vec![VaultEvent::Removed(gone)]);
    }
}
