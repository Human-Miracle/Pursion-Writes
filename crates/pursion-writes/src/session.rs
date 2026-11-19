//! The open document's engine state: the `Document`, its incremental
//! `Highlighter`, the `Autosaver` and the file watcher. Owned by the app
//! delegate on the main thread; AppKit glue lives in `delegate.rs`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use dispatch2::DispatchQueue;
use pursion_core::{Autosaver, Document, VaultEvent, VaultWatcher};
use pursion_style::Highlighter;

use crate::APP_NAME;

/// At most this many rename candidates are kept between two checks.
const MAX_CANDIDATES: usize = 32;

pub struct Session {
    pub doc: Document,
    pub highlighter: Highlighter,
    pub autosaver: Autosaver,
    /// User edits since the last load or save. Drives the window's
    /// edited dot (the welcome text is "dirty" but not user-edited).
    pub edited: bool,
    /// A save conflict was shown and not resolved yet ("Cancel"). While
    /// set, autosave and the watcher do not ask again; ⌘S, close and quit
    /// do.
    pub conflict: bool,
    /// The file vanished from its path (deleted, or moved where we could
    /// not follow). Holds `edited` from before, restored if the file turns
    /// up again. While set the text counts as unsaved, so close / quit /
    /// deactivation recreate the file, and the edited dot shows.
    pub missing: Option<bool>,
    /// Watches the document's folder; dropping it stops watching.
    watcher: Option<VaultWatcher>,
}

impl Session {
    pub fn new(doc: Document) -> Self {
        let watcher = doc.path().and_then(watch);
        Self {
            doc,
            highlighter: Highlighter::default(),
            autosaver: Autosaver::default(),
            edited: false,
            conflict: false,
            missing: None,
            watcher,
        }
    }

    /// (Re)starts watching after the document got a new path (Save As,
    /// or the file was renamed on disk).
    pub fn rewatch(&mut self) {
        self.watcher = None;
        self.watcher = self.doc.path().and_then(watch);
    }

    /// Text that is not on disk: edits, or a file that went missing.
    pub fn unsaved(&self) -> bool {
        self.doc.is_dirty() || self.missing.is_some()
    }

    /// The file is at its (possibly new) path again: undo the "missing"
    /// marking.
    pub fn found_again(&mut self) {
        if let Some(edited) = self.missing.take() {
            // Edits typed meanwhile still count.
            self.edited = edited || self.doc.is_dirty();
        }
    }

    /// The window title: the file name, or "Untitled".
    pub fn title(&self) -> String {
        self.doc.path().and_then(Path::file_name).map_or_else(
            || "Untitled".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        )
    }
}

/// Watches `path` (its folder, non-recursively) and, when an event concerns
/// `path`, asks the app delegate (on the main thread) to check for an
/// external change. Bursts are coalesced: at most one check is queued at a
/// time.
///
/// While `path` is missing, files appearing next to it are collected as
/// rename candidates (Finder renames arrive as "old path removed" plus "new
/// path changed") and handed to the check, which matches them by identity.
fn watch(path: &Path) -> Option<VaultWatcher> {
    let target: PathBuf = path.to_path_buf();
    let queued = Arc::new(AtomicBool::new(false));
    let candidates: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let on_event = move |event: VaultEvent| {
        let (hit, candidate) = match event {
            VaultEvent::Changed(p) | VaultEvent::Removed(p) if p == target => (true, None),
            VaultEvent::Renamed { from, to } if from == target => (true, Some(to)),
            VaultEvent::Renamed { to, .. } if to == target => (true, None),
            VaultEvent::Changed(p) | VaultEvent::Renamed { to: p, .. } => {
                // A cheap stat on this background thread; only a sibling
                // appearing while our file is gone is worth a check.
                if target.exists() {
                    (false, None)
                } else {
                    (true, Some(p))
                }
            }
            VaultEvent::Removed(_) => (false, None),
            // Only real overflow for a file watcher (events were lost).
            VaultEvent::Rescan => (true, None),
        };
        if let Some(p) = candidate {
            if let Ok(mut list) = candidates.lock() {
                if list.len() >= MAX_CANDIDATES {
                    list.remove(0);
                }
                list.push(p);
            }
        }
        if !hit || queued.swap(true, Ordering::AcqRel) {
            return;
        }
        let queued = Arc::clone(&queued);
        let candidates = Arc::clone(&candidates);
        DispatchQueue::main().exec_async(move || {
            queued.store(false, Ordering::Release);
            let found = candidates
                .lock()
                .map(|mut list| std::mem::take(&mut *list))
                .unwrap_or_default();
            crate::delegate::with_app(|app| app.check_external_change(found));
        });
    };
    match VaultWatcher::start_file(path, on_event) {
        Ok(watcher) => Some(watcher),
        Err(err) => {
            eprintln!("{APP_NAME}: not watching {}: {err}", path.display());
            None
        }
    }
}
