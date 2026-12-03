//! Library CRUD from the sidebar: notes (a note's title is its file name
//! without `.md`) and folders (projects).
//!
//! * Create: ⌘N makes `Untitled.md` (`Untitled 2.md`, …) in the selected
//!   folder (else the open note's) on disk right away, opens it and starts
//!   editing its title in the row; ⇧⌘N does the same for "Untitled Folder".
//!   The sidebar's "+" offers both.
//! * Rename: inline in the row (double-click, or select + Return; Esc
//!   cancels, an invalid name reverts with a short note at the foot of the
//!   sidebar), and File > Rename… for the open note.
//! * Delete: Move to Trash (context menu, ⌘⌫ in the sidebar) through
//!   `NSFileManager`; only a folder that holds notes asks first.
//! * Move: drag rows onto folders (or empty space for the root).
//!
//! When the open note (or a folder above it) is renamed or moved, the
//! document follows it (`AppDelegate::document_relocated`), so the file
//! watcher never sees it as deleted. When it is trashed, edits are saved
//! first and another note (or an empty page) replaces it, so nothing
//! recreates the file. Every change feeds the search index
//! (`IndexRequest::Rename` / `Remove`) and re-lists the library at once.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSControl, NSControlTextEditingDelegate, NSEvent,
    NSEventModifierFlags, NSFocusRingType, NSLineBreakMode, NSMenu, NSMenuItem, NSTextField,
    NSTextFieldDelegate, NSTextView, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSFileManager, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRange, NSRect,
    NSSize, NSString, NSURL,
};
use pursion_core::{validate_name, CoreError, Document, Vault};
use pursion_search::IndexRequest;

use crate::delegate::{with_app, AppDelegate, Prompt, SaveResult};
use crate::library::{
    chrome, menu_item, rebuild_sidebar, relist, unique_name, with_lib, Library, RowKind,
};
use crate::palette::ListKey;
use crate::APP_NAME;

/// Height of the inline title field.
const FIELD_HEIGHT: f64 = 22.0;
/// How long a sidebar note (e.g. "invalid name") stays up.
const MESSAGE_SECONDS: f64 = 4.0;
const INVALID_NAME: &str = "A name can’t be empty, start with a dot, or contain “/” or “:”.";

thread_local! {
    /// The row a context menu was opened on (`None`: empty space).
    static MENU_ROW: RefCell<Option<RowKind>> = const { RefCell::new(None) };
    /// Numbers inline edits, so a late end-editing callback of an old field
    /// never commits a newer one.
    static EDIT_SEQ: Cell<u64> = const { Cell::new(0) };
    /// Where the last items moved to the Trash ended up (self-test cleanup).
    static TRASHED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

// ----- Inline title editing ---------------------------------------------------------

/// The title field over a sidebar row while it is being renamed.
pub(crate) struct InlineEdit {
    id: u64,
    pub(crate) kind: RowKind,
    pub(crate) field: Retained<NSTextField>,
    _delegate: Retained<RenameDelegate>,
    original: String,
    /// The library root the row belonged to: a commit after another
    /// library was opened is refused.
    root: PathBuf,
    /// The item was just created (⌘N / ⇧⌘N): after the edit a new note
    /// hands the keyboard to the editor.
    is_new: bool,
}

pub struct RenameIvars {
    id: u64,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionRenameDelegate"]
    #[ivars = RenameIvars]
    pub struct RenameDelegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for RenameDelegate {}

    // SAFETY: the methods match the NSControlTextEditingDelegate protocol.
    unsafe impl NSControlTextEditingDelegate for RenameDelegate {
        // SAFETY: `-control:textView:doCommandBySelector:` -> BOOL.
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn do_command(&self, _control: &NSControl, _text_view: &NSTextView, command: Sel) -> bool {
            let commit = if command == sel!(insertNewline:) || command == sel!(insertTab:) {
                Some(true)
            } else if command == sel!(cancelOperation:) {
                Some(false)
            } else {
                None
            };
            // Not from inside the field editor's own key handling.
            if let Some(commit) = commit {
                defer_finish(self.ivars().id, commit, true);
            }
            commit.is_some()
        }

        // SAFETY: `-controlTextDidEndEditing:(NSNotification *)`.
        #[unsafe(method(controlTextDidEndEditing:))]
        fn did_end_editing(&self, _notification: &NSNotification) {
            // Focus went elsewhere (a click in the editor): keep the name.
            defer_finish(self.ivars().id, true, false);
        }
    }

    // SAFETY: NSTextFieldDelegate has no required methods.
    unsafe impl NSTextFieldDelegate for RenameDelegate {}
);

impl RenameDelegate {
    fn new(mtm: MainThreadMarker, id: u64) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RenameIvars { id });
        // SAFETY: `-[NSObject init]` takes no arguments and returns `self`.
        unsafe { msg_send![super(this), init] }
    }
}

fn defer_finish(id: u64, commit: bool, refocus: bool) {
    DispatchQueue::main().exec_async(move || {
        with_app(|app| finish(app, Some(id), commit, refocus));
    });
}

/// Starts editing the title of `kind`'s row in place (showing the sidebar
/// and expanding the folders above it as needed).
pub fn begin_edit(app: &AppDelegate, kind: RowKind, is_new: bool) {
    finish(app, None, true, false);
    let Some(chrome) = chrome() else {
        return;
    };
    if !chrome.visible.get() {
        chrome.set_visible(true, true);
    }
    with_lib(|lib| {
        lib.selection = Some(kind.clone());
        let parent = match &kind {
            RowKind::Folder(rel) => rel.parent().map(Path::to_path_buf),
            RowKind::Note(path) => path
                .parent()
                .and_then(|d| d.strip_prefix(lib.vault.root()).ok())
                .map(Path::to_path_buf),
        };
        if let Some(parent) = parent {
            expand_chain(lib, &parent);
        }
    });
    rebuild_sidebar();
    let Some((index, name)) = with_lib(|lib| {
        let index = lib.rows.iter().position(|r| r.kind == kind)?;
        Some((index, lib.rows[index].name.clone()))
    })
    .flatten() else {
        return;
    };
    chrome.list.select(Some(index));
    chrome.list.reveal(index);

    let mtm = app.mtm();
    let id = EDIT_SEQ.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    let field = NSTextField::initWithFrame(
        NSTextField::alloc(mtm),
        chrome.list.text_rect(index, FIELD_HEIGHT),
    );
    field.setStringValue(&NSString::from_str(&name));
    field.setFont(Some(&chrome.faces.regular));
    field.setTextColor(Some(&chrome.colors.text));
    field.setBackgroundColor(Some(&chrome.colors.background));
    field.setDrawsBackground(true);
    field.setBezeled(false);
    field.setBordered(false);
    field.setEditable(true);
    field.setFocusRingType(NSFocusRingType::Exterior);
    field.setUsesSingleLineMode(true);
    field.setLineBreakMode(NSLineBreakMode::ByClipping);
    if let Some(cell) = field.cell() {
        cell.setScrollable(true);
    }
    let delegate = RenameDelegate::new(mtm, id);
    // SAFETY: the delegate lives in the `InlineEdit` next to the field and
    // the field is removed from its superview before that is dropped.
    unsafe { field.setDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
    chrome.list.addSubview(&field);
    *chrome.edit.borrow_mut() = Some(InlineEdit {
        id,
        kind,
        field: field.clone(),
        _delegate: delegate,
        original: name,
        root: with_lib(|lib| lib.vault.root().to_path_buf()).unwrap_or_default(),
        is_new,
    });
    if let Some(window) = app.window() {
        window.makeFirstResponder(Some(&field));
    }
    if let Some(editor) = field.currentEditor() {
        let len = field.stringValue().length();
        editor.setSelectedRange(NSRange::new(0, len));
    }
}

/// Ends the inline edit (`id`: only that one), renaming on `commit`.
/// `refocus` gives the keyboard back to the sidebar (or, for a note just
/// created, to the editor).
fn finish(app: &AppDelegate, id: Option<u64>, commit: bool, refocus: bool) {
    let Some(chrome) = chrome() else {
        return;
    };
    let edit = {
        let mut slot = chrome.edit.borrow_mut();
        if id.is_some() && slot.as_ref().map(|e| e.id) != id {
            return;
        }
        slot.take()
    };
    let Some(edit) = edit else {
        return;
    };
    let text = edit.field.stringValue().to_string();
    if refocus {
        if let Some(window) = app.window() {
            match (edit.is_new, &edit.kind, app.editor()) {
                (true, RowKind::Note(_), Some(editor)) => {
                    window.makeFirstResponder(Some(&editor.text_view));
                }
                _ => {
                    window.makeFirstResponder(Some(&chrome.list));
                }
            }
        }
    }
    edit.field.removeFromSuperview();
    let changed = text.trim() != edit.original;
    let same_library = with_lib(|lib| lib.vault.root() == edit.root).unwrap_or(false);
    if commit && changed && same_library {
        if let Err(message) = rename(app, &edit.kind, &text) {
            show_message(&message);
        }
    }
    // A rebuild skipped while editing, or the field's row to redraw.
    rebuild_sidebar();
}

/// Ends any inline edit now, keeping what was typed (self-checks, and
/// before another command changes the library).
pub fn commit_edit(app: &AppDelegate) {
    finish(app, None, true, true);
}

/// Cancels any inline edit (Esc).
pub fn cancel_edit(app: &AppDelegate) {
    finish(app, None, false, true);
}

/// The text field of the running inline edit (self-checks).
pub fn edit_field() -> Option<Retained<NSTextField>> {
    chrome().and_then(|c| c.edit.borrow().as_ref().map(|e| e.field.clone()))
}

/// Shows `text` at the foot of the sidebar for a few seconds.
pub fn show_message(text: &str) {
    eprintln!("{APP_NAME}: {text}");
    let Some(chrome) = chrome() else {
        return;
    };
    let seq = chrome.message_seq.get() + 1;
    chrome.message_seq.set(seq);
    chrome.message.setStringValue(&NSString::from_str(text));
    // Fit the box to the wrapped text.
    let width = chrome.message.frame().size.width;
    let height = chrome
        .message
        .cell()
        .map(|cell| {
            cell.cellSizeForBounds(NSRect::new(NSPoint::ZERO, NSSize::new(width, 400.0)))
                .height
                .ceil()
        })
        .unwrap_or(40.0);
    chrome.message.setFrame(NSRect::new(
        NSPoint::new(10.0, 8.0),
        NSSize::new(width, height),
    ));
    let frame = chrome.message_box.frame();
    chrome
        .message_box
        .setFrameSize(NSSize::new(frame.size.width, height + 16.0));
    chrome.message_box.setNeedsDisplay(true);
    chrome.message_box.setHidden(false);
    crate::library_selftest::after_closure(MESSAGE_SECONDS, move || {
        if let Some(current) = crate::library::chrome() {
            if current.message_seq.get() == seq {
                current.message_box.setHidden(true);
            }
        }
    });
}

/// The sidebar note currently shown, if any (self-checks).
pub fn message_shown() -> Option<String> {
    chrome()
        .filter(|c| !c.message_box.isHidden())
        .map(|c| c.message.stringValue().to_string())
}

// ----- Paths and library state --------------------------------------------------------

fn abs_path(lib: &Library, kind: &RowKind) -> PathBuf {
    match kind {
        RowKind::Folder(rel) => lib.vault.root().join(rel),
        RowKind::Note(path) => path.clone(),
    }
}

/// The folder a new item goes into for a row (`None`: the root).
fn dir_for(lib: &Library, kind: Option<&RowKind>) -> PathBuf {
    match kind {
        Some(RowKind::Folder(rel)) => lib.vault.root().join(rel),
        Some(RowKind::Note(path)) => path
            .parent()
            .map_or_else(|| lib.vault.root().to_path_buf(), Path::to_path_buf),
        None => lib.vault.root().to_path_buf(),
    }
}

/// The folder ⌘N / ⇧⌘N create in: the selected row's, else the open
/// note's.
fn selected_dir(lib: &Library) -> PathBuf {
    match &lib.selection {
        Some(kind) => dir_for(lib, Some(kind)),
        None => lib.last_dir.clone(),
    }
}

/// `path` moved from `from` to `to` (both the item itself or a folder
/// above it), else `None`.
pub fn rebase(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    })
}

/// Expands `rel` and every folder above it.
fn expand_chain(lib: &mut Library, rel: &Path) {
    let mut acc = PathBuf::new();
    for part in rel.components() {
        acc.push(part);
        lib.expanded.insert(acc.clone());
    }
}

fn root_rel(lib: &Library, abs: &Path) -> Option<PathBuf> {
    abs.strip_prefix(lib.vault.root())
        .ok()
        .map(Path::to_path_buf)
}

/// The open document is `path` or inside it.
fn open_doc_inside(app: &AppDelegate, path: &Path) -> bool {
    app.document_path().is_some_and(|doc| doc.starts_with(path))
}

/// The library state after `from` became `to` on disk (a rename or move;
/// `notes` = the notes that were at or under `from`): index, expanded
/// folders, selection, the open document, then a fresh listing.
fn after_move(app: &AppDelegate, from: &Path, to: &Path, notes: Vec<PathBuf>) {
    crate::library::rebase_pins(from, to);
    let worker = with_lib(|lib| {
        if let Some(dir) = rebase(&lib.last_dir, from, to) {
            lib.last_dir = dir;
        }
        if let (Some(old_rel), Some(new_rel)) = (root_rel(lib, from), root_rel(lib, to)) {
            let moved: Vec<PathBuf> = lib
                .expanded
                .iter()
                .filter(|p| p.starts_with(&old_rel))
                .cloned()
                .collect();
            for p in moved {
                lib.expanded.remove(&p);
                if let Some(new) = rebase(&p, &old_rel, &new_rel) {
                    lib.expanded.insert(new);
                }
            }
            lib.selection = match lib.selection.take() {
                Some(RowKind::Folder(rel)) => Some(RowKind::Folder(
                    rebase(&rel, &old_rel, &new_rel).unwrap_or(rel),
                )),
                Some(RowKind::Note(path)) => {
                    Some(RowKind::Note(rebase(&path, from, to).unwrap_or(path)))
                }
                None => None,
            };
        }
        std::sync::Arc::clone(&lib.worker)
    });
    if let Some(worker) = worker {
        for note in notes {
            if let Some(new) = rebase(&note, from, to) {
                worker.send(IndexRequest::Rename {
                    from: note,
                    to: new,
                });
            }
        }
    }
    if let Some(new) = app.document_path().and_then(|doc| rebase(&doc, from, to)) {
        app.document_relocated(&new);
    }
    relist(app);
}

fn error_message(err: &CoreError, name: &str) -> String {
    match err {
        CoreError::AlreadyExists(_) => format!("“{name}” already exists in this folder."),
        CoreError::InvalidPath(_) => INVALID_NAME.to_owned(),
        other => other.to_string(),
    }
}

// ----- Create -----------------------------------------------------------------------------

/// File > New Note (⌘N): a note in the selected folder (else the open
/// note's), on disk at once, title being edited. Without a library: an
/// untitled document.
pub fn new_note(app: &AppDelegate) {
    match with_lib(|lib| selected_dir(lib)) {
        Some(dir) => new_note_in(app, &dir),
        None => {
            if app.confirm_replace() {
                crate::library::new_untitled_note(app);
            }
        }
    }
}

/// Creates `Untitled.md` (or `Untitled N.md`) in `dir`, opens it and
/// starts editing its title.
pub fn new_note_in(app: &AppDelegate, dir: &Path) {
    commit_edit(app);
    if !app.confirm_replace() {
        return;
    }
    let Some((vault, worker)) =
        with_lib(|lib| (lib.vault.clone(), std::sync::Arc::clone(&lib.worker)))
    else {
        return;
    };
    // `unique_name` checks names; `create_note` never overwrites, so a name
    // taken meanwhile just tries the next one.
    let mut created = Err(CoreError::AlreadyExists(dir.to_path_buf()));
    for _ in 0..3 {
        let name = unique_name(dir, "Untitled", ".md");
        let title = name.strip_suffix(".md").unwrap_or(&name);
        created = vault.create_note(dir, title);
        if !matches!(created, Err(CoreError::AlreadyExists(_))) {
            break;
        }
    }
    let path = match created {
        Ok(path) => path,
        Err(err) => {
            show_message(&format!("The note could not be created. {err}"));
            return;
        }
    };
    eprintln!("{APP_NAME}: created note {}", path.display());
    worker.send(IndexRequest::Upsert {
        path: path.clone(),
        text: String::new(),
    });
    relist(app);
    // Already confirmed above: opening must not ask a second time.
    match Document::open(&path) {
        Ok(doc) => app.load(doc),
        Err(err) => {
            let _ = std::fs::remove_file(&path);
            worker.send(IndexRequest::Remove { path });
            relist(app);
            show_message(&format!("The note could not be opened. {err}"));
            return;
        }
    }
    begin_edit(app, RowKind::Note(path), true);
}

/// File > New Folder (⇧⌘N): "Untitled Folder" in the selected folder (else
/// the open note's), name being edited. Without a library it offers to
/// open one.
pub fn new_folder(app: &AppDelegate) {
    if !crate::library::require_library(app) {
        return;
    }
    if let Some(dir) = with_lib(|lib| selected_dir(lib)) {
        new_folder_in(app, &dir);
    }
}

pub fn new_folder_in(app: &AppDelegate, dir: &Path) {
    commit_edit(app);
    let Some(vault) = with_lib(|lib| lib.vault.clone()) else {
        return;
    };
    let mut created = Err(CoreError::AlreadyExists(dir.to_path_buf()));
    for _ in 0..3 {
        let name = unique_name(dir, "Untitled Folder", "");
        created = vault.create_folder(dir, &name);
        if !matches!(created, Err(CoreError::AlreadyExists(_))) {
            break;
        }
    }
    let path = match created {
        Ok(path) => path,
        Err(err) => {
            show_message(&format!("The folder could not be created. {err}"));
            return;
        }
    };
    eprintln!("{APP_NAME}: created folder {}", path.display());
    let Some(rel) = with_lib(|lib| {
        let rel = root_rel(lib, &path)?;
        if let Some(parent) = rel.parent() {
            expand_chain(lib, parent);
        }
        Some(rel)
    })
    .flatten() else {
        return;
    };
    relist(app);
    begin_edit(app, RowKind::Folder(rel), true);
}

// ----- Rename -----------------------------------------------------------------------------

/// Renames the note or folder of a row to `new_name`; returns the message
/// to show when that is not possible.
pub fn rename(app: &AppDelegate, kind: &RowKind, new_name: &str) -> Result<RowKind, String> {
    let name = validate_name(new_name).map_err(|_| INVALID_NAME.to_owned())?;
    let Some((vault, from)) = with_lib(|lib| (lib.vault.clone(), abs_path(lib, kind))) else {
        return Err("No library is open.".to_owned());
    };
    let notes = match kind {
        RowKind::Folder(_) => vault.notes_under(&from),
        RowKind::Note(_) => vec![from.clone()],
    };
    if open_doc_inside(app, &from) {
        // The text on disk moves with the file.
        app.flush(Prompt::Quiet);
    }
    let result = match kind {
        RowKind::Folder(_) => vault.rename_folder(&from, &name),
        RowKind::Note(_) => vault.rename_note(&from, &name),
    };
    let to = result.map_err(|err| error_message(&err, &name))?;
    eprintln!("{APP_NAME}: renamed {} to {}", from.display(), to.display());
    after_move(app, &from, &to, notes);
    Ok(match kind {
        RowKind::Folder(_) => RowKind::Folder(
            with_lib(|lib| root_rel(lib, &to))
                .flatten()
                .unwrap_or_default(),
        ),
        RowKind::Note(_) => RowKind::Note(to),
    })
}

/// File > Rename…: edits the open note's title in the sidebar; a file
/// outside the library is renamed through a small dialog.
pub fn rename_open_note(app: &AppDelegate) {
    let Some(path) = app.document_path() else {
        return;
    };
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let in_library = with_lib(|lib| lib.vault.contains(&path)).unwrap_or(false);
    if in_library && chrome().is_some() {
        begin_edit(app, RowKind::Note(path), false);
    } else {
        rename_outside(app, &path);
    }
}

/// Renames a document that is not in the library (a dialog with a field).
fn rename_outside(app: &AppDelegate, path: &Path) {
    let Some(dir) = path.parent() else {
        return;
    };
    let title = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mtm = app.mtm();
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&format!("Rename “{title}”")));
    alert.setInformativeText(&NSString::from_str("Enter a new title for the note."));
    alert.addButtonWithTitle(&NSString::from_str("Rename"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    let field = NSTextField::initWithFrame(
        NSTextField::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(260.0, 24.0)),
    );
    field.setStringValue(&NSString::from_str(&title));
    alert.setAccessoryView(Some(&field));
    alert.window().setInitialFirstResponder(Some(&field));
    let answer = crate::selftest::scripted_alert(&alert).unwrap_or_else(|| {
        let response = app.run_modal(|| alert.runModal());
        usize::try_from(response - NSAlertFirstButtonReturn).unwrap_or(1)
    });
    let new_title = field.stringValue().to_string();
    if answer != 0 || new_title.trim() == title {
        return;
    }
    app.flush(Prompt::Quiet);
    let renamed = Vault::open(dir).and_then(|vault| vault.rename_note(path, &new_title));
    match renamed {
        Ok(to) => app.document_relocated(&to),
        Err(err) => {
            app.alert(
                &format!("“{title}” could not be renamed."),
                &error_message(&err, new_title.trim()),
                &["OK"],
                0,
            );
        }
    }
}

// ----- Delete -----------------------------------------------------------------------------

/// Moves the item of a row to the Trash. A folder holding notes asks
/// first. When the open note goes with it, its edits are saved first and
/// the next note of the same folder (or an empty page) is opened instead.
/// Returns whether the item was trashed.
pub fn trash(app: &AppDelegate, kind: &RowKind) -> bool {
    commit_edit(app);
    let Some((vault, path, name, worker)) = with_lib(|lib| {
        let path = abs_path(lib, kind);
        let name = lib
            .rows
            .iter()
            .find(|r| r.kind == *kind)
            .map(|r| r.name.clone())
            .unwrap_or_else(|| {
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
        (
            lib.vault.clone(),
            path,
            name,
            std::sync::Arc::clone(&lib.worker),
        )
    }) else {
        return false;
    };
    let is_folder = matches!(kind, RowKind::Folder(_));
    let notes = if is_folder {
        vault.notes_under(&path)
    } else {
        vec![path.clone()]
    };
    if is_folder && std::fs::read_dir(&path).is_ok_and(|mut d| d.next().is_some()) {
        let n = notes.len();
        let message = if n == 0 {
            format!("Move “{name}” and everything in it to the Trash?")
        } else {
            format!(
                "Move “{name}” and its {n} note{} to the Trash?",
                if n == 1 { "" } else { "s" }
            )
        };
        let answer = app.alert(
            &message,
            "You can put them back from the Trash in Finder.",
            &["Move to Trash", "Cancel"],
            0,
        );
        if answer != 0 {
            return false;
        }
    }
    let affected = open_doc_inside(app, &path);
    if affected && app.flush(Prompt::Ask) != SaveResult::Saved {
        app.alert(
            &format!("“{name}” was not moved to the Trash."),
            "The open note could not be saved first.",
            &["OK"],
            0,
        );
        return false;
    }
    let next = if affected {
        with_lib(|lib| next_sibling_note(lib, &path)).flatten()
    } else {
        None
    };
    if let Err(err) = trash_path(&path) {
        app.alert(
            &format!("“{name}” could not be moved to the Trash."),
            &err,
            &["OK"],
            0,
        );
        return false;
    }
    eprintln!("{APP_NAME}: moved {} to the Trash", path.display());
    for note in notes {
        worker.send(IndexRequest::Remove { path: note });
    }
    with_lib(|lib| {
        if let Some(rel) = root_rel(lib, &path) {
            lib.expanded.retain(|p| !p.starts_with(&rel));
        }
        if lib.last_dir.starts_with(&path) {
            // New notes must not go into the folder that just left.
            lib.last_dir = path
                .parent()
                .map_or_else(|| lib.vault.root().to_path_buf(), Path::to_path_buf);
        }
        if lib
            .selection
            .as_ref()
            .is_some_and(|k| abs_path(lib, k).starts_with(&path))
        {
            lib.selection = next.clone().map(RowKind::Note);
        }
    });
    if affected {
        // Replace the session: the trashed file has no document any more,
        // so nothing saves (and recreates) it.
        // No next note: the empty page, not an untitled document.
        match next.as_deref().and_then(|p| Document::open(p).ok()) {
            Some(doc) => app.load(doc),
            None => app.show_empty_page(),
        }
    }
    relist(app);
    true
}

/// Moves `path` to the Trash; returns the error text on failure.
fn trash_path(path: &Path) -> Result<(), String> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let mut out: Option<Retained<NSURL>> = None;
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, Some(&mut out))
        .map_err(|err| err.localizedDescription().to_string())?;
    if let Some(trashed) = out.and_then(|u| u.path()) {
        TRASHED.with(|t| t.borrow_mut().push(PathBuf::from(trashed.to_string())));
    }
    Ok(())
}

/// Where the items trashed so far ended up (self-test cleanup).
pub fn trashed_paths() -> Vec<PathBuf> {
    TRASHED.with(|t| t.borrow().clone())
}

/// The note to open after `gone` is trashed: the next note in the same
/// folder (in sidebar order), else the previous one.
fn next_sibling_note(lib: &Library, gone: &Path) -> Option<PathBuf> {
    let parent = gone.parent()?;
    let siblings: Vec<&PathBuf> = {
        let mut notes: Vec<_> = lib
            .entries
            .iter()
            .filter(|e| e.path.parent() == Some(parent) && !e.path.starts_with(gone))
            .collect();
        notes.sort_by_key(|e| (e.title.to_lowercase(), e.title.clone()));
        notes.into_iter().map(|e| &e.path).collect()
    };
    let gone_key = gone
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    siblings
        .iter()
        .find(|p| {
            p.file_stem()
                .is_some_and(|s| s.to_string_lossy().to_lowercase() > gone_key)
        })
        .or_else(|| siblings.last())
        .map(|p| (*p).clone())
}

// ----- Move (drag and drop) -----------------------------------------------------------------

struct DropPlan {
    from: PathBuf,
    to_dir: PathBuf,
    highlight: Option<usize>,
}

/// Where row `source` lands when dropped over `target` (`None`: empty
/// space, the root). A note row stands for its folder. `None` when the
/// drop would do nothing or is impossible: onto its own folder, a folder
/// into itself or a descendant, or a name already taken there.
fn drop_plan(lib: &Library, source: usize, target: Option<usize>) -> Option<DropPlan> {
    let source_kind = &lib.rows.get(source)?.kind;
    let from = abs_path(lib, source_kind);
    let (to_rel, highlight) = match target.and_then(|t| lib.rows.get(t).map(|r| (t, &r.kind))) {
        None => (PathBuf::new(), None),
        Some((t, RowKind::Folder(rel))) => (rel.clone(), Some(t)),
        Some((_, RowKind::Note(path))) => {
            let rel = path
                .parent()
                .and_then(|d| root_rel(lib, d))
                .unwrap_or_default();
            let row = lib
                .rows
                .iter()
                .position(|r| r.kind == RowKind::Folder(rel.clone()));
            (rel, row)
        }
    };
    let to_dir = lib.vault.root().join(&to_rel);
    let name = from.file_name()?;
    if from.parent() == Some(to_dir.as_path())
        || to_dir.starts_with(&from)
        || std::fs::symlink_metadata(to_dir.join(name)).is_ok()
    {
        return None;
    }
    Some(DropPlan {
        from,
        to_dir,
        highlight,
    })
}

/// Drag validation for the sidebar list (see [`crate::palette::DragHandlers`]).
pub fn validate_drop(source: usize, target: Option<usize>) -> Option<Option<usize>> {
    with_lib(|lib| drop_plan(lib, source, target).map(|plan| plan.highlight)).flatten()
}

/// Performs a sidebar drop; returns whether something moved.
pub fn drop_row(app: &AppDelegate, source: usize, target: Option<usize>) -> bool {
    let Some(plan) = with_lib(|lib| drop_plan(lib, source, target)).flatten() else {
        return false;
    };
    match move_item(app, &plan.from, &plan.to_dir) {
        Ok(_) => true,
        Err(message) => {
            show_message(&message);
            false
        }
    }
}

/// Moves a note or folder into `to_dir`, following the open document.
pub fn move_item(app: &AppDelegate, from: &Path, to_dir: &Path) -> Result<PathBuf, String> {
    commit_edit(app);
    let Some(vault) = with_lib(|lib| lib.vault.clone()) else {
        return Err("No library is open.".to_owned());
    };
    let notes = if from.is_dir() {
        vault.notes_under(from)
    } else {
        vec![from.to_path_buf()]
    };
    if open_doc_inside(app, from) {
        app.flush(Prompt::Quiet);
    }
    let name = from
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let to = vault.move_item(from, to_dir).map_err(|err| match err {
        CoreError::AlreadyExists(_) => format!("“{name}” already exists there."),
        CoreError::InvalidPath(_) => format!("“{name}” can’t be moved there."),
        other => other.to_string(),
    })?;
    eprintln!("{APP_NAME}: moved {} to {}", from.display(), to.display());
    with_lib(|lib| {
        if let Some(rel) = root_rel(lib, to_dir) {
            expand_chain(lib, &rel);
        }
    });
    after_move(app, from, &to, notes);
    Ok(to)
}

// ----- Menus and keys -----------------------------------------------------------------------

/// A context-menu command (the row is the one the menu was opened on).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    NewNote,
    NewFolder,
    Rename,
    Trash,
    Reveal,
    TogglePin,
}

/// The context menu for a right-click on sidebar row `row` (`None`: empty
/// space, which offers only New Note / New Folder / Reveal in Finder).
pub fn context_menu(row: Option<usize>) -> Option<Retained<NSMenu>> {
    let mtm = MainThreadMarker::new()?;
    let kind = row.and_then(|i| with_lib(|lib| lib.rows.get(i).map(|r| r.kind.clone())).flatten());
    with_lib(|_| ())?;
    if let Some(kind) = &kind {
        with_lib(|lib| lib.selection = Some(kind.clone()));
        if let Some(chrome) = chrome() {
            chrome.list.select(row);
        }
    }
    MENU_ROW.with(|m| *m.borrow_mut() = kind.clone());
    let none = NSEventModifierFlags::empty();
    let menu = NSMenu::new(mtm);
    menu.addItem(&menu_item(mtm, "New Note", sel!(newNoteHere:), "", none));
    menu.addItem(&menu_item(
        mtm,
        "New Folder",
        sel!(newFolderHere:),
        "",
        none,
    ));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    if kind.is_some() {
        if let Some(RowKind::Note(path)) = &kind {
            let pinned = with_lib(|lib| lib.pinned.contains(path)).unwrap_or(false);
            let title = if pinned { "Unpin" } else { "Pin to Top" };
            menu.addItem(&menu_item(mtm, title, sel!(togglePinItem:), "", none));
        }
        menu.addItem(&menu_item(mtm, "Rename", sel!(renameItem:), "", none));
        menu.addItem(&menu_item(mtm, "Move to Trash", sel!(trashItem:), "", none));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
    }
    menu.addItem(&menu_item(
        mtm,
        "Reveal in Finder",
        sel!(revealItem:),
        "",
        none,
    ));
    Some(menu)
}

/// Runs a context-menu command on the row the menu was opened on.
pub fn menu_command(app: &AppDelegate, command: Command) {
    let kind = MENU_ROW.with(|m| m.borrow_mut().take());
    match command {
        Command::NewNote => {
            if let Some(dir) = with_lib(|lib| dir_for(lib, kind.as_ref())) {
                new_note_in(app, &dir);
            }
        }
        Command::NewFolder => {
            if let Some(dir) = with_lib(|lib| dir_for(lib, kind.as_ref())) {
                new_folder_in(app, &dir);
            }
        }
        Command::Rename => {
            if let Some(kind) = kind {
                begin_edit(app, kind, false);
            }
        }
        Command::Trash => {
            if let Some(kind) = kind {
                trash(app, &kind);
            }
        }
        Command::TogglePin => {
            if let Some(RowKind::Note(path)) = kind {
                crate::library::toggle_pin(&path);
            }
        }
        Command::Reveal => {
            let path = with_lib(|lib| match &kind {
                Some(kind) => abs_path(lib, kind),
                None => lib.vault.root().to_path_buf(),
            });
            if let Some(path) = path {
                let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
                NSWorkspace::sharedWorkspace()
                    .activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
            }
        }
    }
}

/// The menu behind the sidebar's "+".
pub fn new_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let cmd = NSEventModifierFlags::Command;
    let menu = NSMenu::new(mtm);
    menu.addItem(&menu_item(mtm, "New Note", sel!(newNote:), "n", cmd));
    menu.addItem(&menu_item(
        mtm,
        "New Folder",
        sel!(newFolder:),
        "n",
        cmd | NSEventModifierFlags::Shift,
    ));
    menu
}

/// The sidebar's "+": pops up New Note / New Folder under the button.
pub fn show_new_menu(mtm: MainThreadMarker) {
    let Some(chrome) = chrome() else {
        return;
    };
    let menu = new_menu(mtm);
    let bounds = chrome.plus.bounds();
    let y = if chrome.plus.isFlipped() {
        bounds.size.height + 4.0
    } else {
        -4.0
    };
    menu.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(0.0, y), Some(&chrome.plus));
}

/// Selects row `index` (opening it when it is a note and `open`).
fn select_index(app: &AppDelegate, index: usize, open: bool) {
    let Some(kind) = with_lib(|lib| {
        let kind = lib.rows.get(index)?.kind.clone();
        lib.selection = Some(kind.clone());
        Some(kind)
    })
    .flatten() else {
        return;
    };
    if let Some(chrome) = chrome() {
        chrome.list.select(Some(index));
        chrome.list.reveal(index);
    }
    if let (true, RowKind::Note(path)) = (open, &kind) {
        app.open_path(path);
    }
}

/// Selects row `index` without opening it (self-checks).
pub fn select_row_for_selftest(app: &AppDelegate, index: usize) {
    select_index(app, index, false);
}

/// A key pressed while the sidebar has the keyboard. Returns whether it
/// was handled.
pub fn sidebar_key(app: &AppDelegate, key: ListKey, event: &NSEvent) -> bool {
    let Some(chrome) = chrome() else {
        return false;
    };
    let rows = with_lib(|lib| lib.rows.len()).unwrap_or(0);
    let current = chrome.list.selected().filter(|i| *i < rows);
    let kind =
        current.and_then(|i| with_lib(|lib| lib.rows.get(i).map(|r| r.kind.clone())).flatten());
    let focus_editor = || {
        if let (Some(window), Some(editor)) = (app.window(), app.editor()) {
            window.makeFirstResponder(Some(&editor.text_view));
        }
    };
    match key {
        ListKey::Up | ListKey::Down => {
            if rows > 0 {
                let next = match (current, key) {
                    (Some(i), ListKey::Up) => i.saturating_sub(1),
                    (Some(i), _) => (i + 1).min(rows - 1),
                    (None, _) => 0,
                };
                select_index(app, next, true);
            }
        }
        ListKey::Left | ListKey::Right => {
            let expand = key == ListKey::Right;
            let changed = with_lib(|lib| match &kind {
                Some(RowKind::Folder(rel)) if expand => lib.expanded.insert(rel.clone()),
                Some(RowKind::Folder(rel)) if lib.expanded.contains(rel) => {
                    lib.expanded.remove(rel)
                }
                Some(other) if !expand => {
                    // Up to the enclosing folder.
                    let parent = match other {
                        RowKind::Folder(rel) => rel.parent().map(Path::to_path_buf),
                        RowKind::Note(path) => path.parent().and_then(|d| root_rel(lib, d)),
                    }
                    .filter(|p| !p.as_os_str().is_empty());
                    if let Some(parent) = parent {
                        lib.selection = Some(RowKind::Folder(parent));
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            })
            .unwrap_or(false);
            if changed {
                rebuild_sidebar();
            }
        }
        ListKey::Return => {
            if let Some(kind) = kind {
                begin_edit(app, kind, false);
            }
        }
        ListKey::Delete => {
            if let Some(kind) = kind {
                trash(app, &kind);
            }
        }
        ListKey::Tab | ListKey::Escape => focus_editor(),
        ListKey::Other => {
            // Typing goes on in the editor.
            focus_editor();
            if let Some(editor) = app.editor() {
                editor.text_view.keyDown(event);
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebase_moves_the_item_and_its_children() {
        let from = Path::new("/lib/a");
        let to = Path::new("/lib/b/a");
        assert_eq!(
            rebase(Path::new("/lib/a"), from, to),
            Some(to.to_path_buf())
        );
        assert_eq!(
            rebase(Path::new("/lib/a/x/n.md"), from, to),
            Some(PathBuf::from("/lib/b/a/x/n.md"))
        );
        assert_eq!(rebase(Path::new("/lib/ab/n.md"), from, to), None);
        assert_eq!(rebase(Path::new("/lib/n.md"), from, to), None);
    }
}
