//! The open document's engine state: the `Document`, its incremental
//! `Highlighter`, the `Autosaver` and the file watcher. Owned by the app
//! delegate on the main thread; AppKit glue lives in `delegate.rs`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use dispatch2::DispatchQueue;
use pursion_core::{Autosaver, Document, VaultEvent, VaultWatcher};
use pursion_style::Highlighter;

use crate::APP_NAME;

pub struct Session {
    pub doc: Document,
    pub highlighter: Highlighter,
    pub autosaver: Autosaver,
    /// User edits since the last load or save. Drives the window's
    /// edited dot (the welcome text is "dirty" but not user-edited).
    pub edited: bool,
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
            watcher,
        }
    }

    /// (Re)starts watching after the document got a path (Save As).
    pub fn rewatch(&mut self) {
        self.watcher = self.doc.path().and_then(watch);
    }

    /// The window title: the file name, or "Untitled".
    pub fn title(&self) -> String {
        self.doc.path().and_then(Path::file_name).map_or_else(
            || "Untitled".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        )
    }
}

/// Watches `path`'s folder and, when an event concerns `path`, asks the app
/// delegate (on the main thread) to check for an external change. Bursts
/// are coalesced: at most one check is queued at a time.
fn watch(path: &Path) -> Option<VaultWatcher> {
    let dir = path.parent()?;
    let target: PathBuf = path.to_path_buf();
    let queued = Arc::new(AtomicBool::new(false));
    let on_event = move |event: VaultEvent| {
        let hit = match &event {
            VaultEvent::Changed(p) | VaultEvent::Removed(p) => *p == target,
            VaultEvent::Renamed { from, to } => *from == target || *to == target,
            VaultEvent::Rescan => true,
        };
        if !hit || queued.swap(true, Ordering::AcqRel) {
            return;
        }
        let queued = Arc::clone(&queued);
        DispatchQueue::main().exec_async(move || {
            queued.store(false, Ordering::Release);
            crate::delegate::with_app(|app| app.check_external_change());
        });
    };
    match VaultWatcher::start(dir, on_event) {
        Ok(watcher) => Some(watcher),
        Err(err) => {
            eprintln!("{APP_NAME}: not watching {}: {err}", dir.display());
            None
        }
    }
}
