//! Library mode: a folder of notes shown in a sidebar next to the editor.
//!
//! * the window's content view becomes a container holding the sidebar and
//!   the editor; ⌘⇧L slides the sidebar in and out;
//! * `pursion_core::Vault` lists the notes (folders first, then notes, both
//!   sorted by name) and a recursive `VaultWatcher` keeps the listing live:
//!   events are coalesced on a background thread, the folder is re-listed
//!   there and the result is diffed on the main thread, which also feeds the
//!   `IndexWorker` (changed files are read on a background thread);
//! * File > Open Folder as Library… remembers the folder in
//!   `NSUserDefaults` (`pursion.libraryPath`) and reopens it at launch;
//! * ⌘-click on `[[wiki links]]` opens (or creates) the target note.
//!
//! The state lives in main-thread thread-locals so the shared files
//! (`delegate.rs`, `menu.rs`, `text_view.rs`) only need small hooks. Menu
//! items target [`Controller`] directly instead of travelling the
//! responder chain to the app delegate.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSAutoresizingMaskOptions, NSButton,
    NSEventModifierFlags, NSMenu, NSMenuItem, NSMenuItemValidation, NSModalResponseOK, NSOpenPanel,
    NSScrollView, NSScrollerStyle, NSTextField, NSView, NSWindow,
};
use objc2_foundation::{
    NSAttributedString, NSObject, NSObjectProtocol, NSPoint, NSRange, NSRect, NSSize, NSString,
    NSURL,
};
use pursion_core::{
    CoreError, Document, FolderEntry, RecursiveMode, Utf16Range, Vault, VaultEntry, VaultWatcher,
};
use pursion_search::links::{fold_name, parse_links};
use pursion_search::{IndexRequest, IndexWorker, Link, LinkTarget};

use crate::delegate::{with_app, AppDelegate};
use crate::palette::{
    runs, styled, BoxKind, BoxView, DragHandlers, Faces, FlippedClipView, PaletteColors, Row,
    RowList, RowStyle,
};
use crate::theme::Theme;
use crate::APP_NAME;

/// `NSUserDefaults` keys (all app keys share the `pursion.` prefix).
const DEFAULTS_LIBRARY: &str = "pursion.libraryPath";
const DEFAULTS_SIDEBAR: &str = "pursion.sidebarVisible";
/// Env var that opens a library at launch without remembering it (tests).
pub const ENV_LIBRARY: &str = "PURSION_LIBRARY";

pub(crate) const SIDEBAR_WIDTH: f64 = 260.0;
pub(crate) const SIDEBAR_FONT_SIZE: f64 = 14.0;
const SIDEBAR_ROW_HEIGHT: f64 = 28.0;
const SIDEBAR_HEADER_HEIGHT: f64 = 44.0;
const SLIDE_SECONDS: f64 = 0.2;
/// Below this window width the sidebar starts hidden (design token).
const SIDEBAR_AUTO_HIDE_BELOW: f64 = 900.0;
/// Indent per folder level (points).
const INDENT: f64 = 14.0;
/// Quiet period after the last file event before the folder is re-listed.
const SYNC_DELAY: Duration = Duration::from_millis(200);
/// The one row of an empty library (clicking it starts a note).
const EMPTY_LIBRARY_ROW: &str = "No notes yet — New Note ⌘N";

// ----- Pure helpers -------------------------------------------------------------

/// What a sidebar row stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKind {
    /// A folder, by path relative to the library root.
    Folder(PathBuf),
    /// A note, by absolute path.
    Note(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub kind: RowKind,
    pub name: String,
    pub depth: usize,
    /// A pinned note, listed above the tree.
    pub pinned: bool,
}

/// Flattens `entries` (notes) and `folders` (every folder, so empty ones
/// show too) into the visible sidebar rows: at each level folders first,
/// then notes, both sorted by name (case-insensitive). A folder's children
/// are listed only when its relative path is in `expanded`. Pinned notes
/// (`pinned`, in pin order) come first and are not repeated in the tree.
pub fn build_rows(
    entries: &[VaultEntry],
    folders: &[FolderEntry],
    expanded: &HashSet<PathBuf>,
    pinned: &[PathBuf],
) -> Vec<TreeRow> {
    #[derive(Default)]
    struct Dir<'a> {
        folders: BTreeSet<(String, String)>,
        notes: Vec<&'a VaultEntry>,
    }
    let mut dirs: HashMap<PathBuf, Dir> = HashMap::new();
    // Registers `dir` and every ancestor folder in its parent.
    fn register(dirs: &mut HashMap<PathBuf, Dir>, mut dir: PathBuf) {
        while let Some(up) = dir.parent().map(Path::to_path_buf) {
            let Some(name) = dir.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                break;
            };
            let inserted = dirs
                .entry(up.clone())
                .or_default()
                .folders
                .insert((name.to_lowercase(), name));
            if !inserted {
                break; // its ancestors are registered already
            }
            dir = up;
        }
    }
    let is_pinned = |e: &VaultEntry| pinned.contains(&e.path);
    for entry in entries.iter().filter(|e| !is_pinned(e)) {
        let parent = entry
            .rel_path
            .parent()
            .unwrap_or(Path::new(""))
            .to_path_buf();
        dirs.entry(parent.clone()).or_default().notes.push(entry);
        register(&mut dirs, parent);
    }
    for folder in folders {
        register(&mut dirs, folder.rel_path.clone());
    }
    fn emit(
        dir: &Path,
        depth: usize,
        dirs: &HashMap<PathBuf, Dir>,
        expanded: &HashSet<PathBuf>,
        out: &mut Vec<TreeRow>,
    ) {
        let Some(node) = dirs.get(dir) else {
            return;
        };
        for (_, name) in &node.folders {
            let rel = dir.join(name);
            out.push(TreeRow {
                kind: RowKind::Folder(rel.clone()),
                name: name.clone(),
                depth,
                pinned: false,
            });
            if expanded.contains(&rel) {
                emit(&rel, depth + 1, dirs, expanded, out);
            }
        }
        let mut notes: Vec<&&VaultEntry> = node.notes.iter().collect();
        notes.sort_by_key(|e| (e.title.to_lowercase(), e.title.clone()));
        for entry in notes {
            out.push(TreeRow {
                kind: RowKind::Note(entry.path.clone()),
                name: entry.title.clone(),
                depth,
                pinned: false,
            });
        }
    }
    let mut out: Vec<TreeRow> = pinned
        .iter()
        .filter_map(|p| entries.iter().find(|e| &e.path == p))
        .map(|e| TreeRow {
            kind: RowKind::Note(e.path.clone()),
            name: e.title.clone(),
            depth: 0,
            pinned: true,
        })
        .collect();
    emit(Path::new(""), 0, &dirs, expanded, &mut out);
    out
}

/// Strips a Markdown extension from a wiki-link name.
fn strip_note_extension(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    for ext in [".markdown", ".md"] {
        if lower.ends_with(ext) {
            return &name[..name.len() - ext.len()];
        }
    }
    name
}

/// The note a `[[name]]` link points at: matched by title (file stem) or,
/// when `name` has a `/`, by relative path without extension; case-insensitive.
/// Among several matches the one in `near`'s folder wins, then the one
/// closest to the root.
pub fn resolve_wiki<'a>(
    entries: &'a [VaultEntry],
    name: &str,
    near: Option<&Path>,
) -> Option<&'a VaultEntry> {
    let wanted = fold_name(strip_note_extension(name.trim()).trim_matches('/'));
    if wanted.is_empty() {
        return None;
    }
    let by_path = wanted.contains('/');
    let near_dir = near.and_then(Path::parent);
    entries
        .iter()
        .filter(|e| {
            if by_path {
                let rel = e.rel_path.with_extension("");
                fold_name(&rel.to_string_lossy()) == wanted
            } else {
                fold_name(&e.title) == wanted
            }
        })
        .min_by_key(|e| {
            (
                near_dir.is_none_or(|dir| e.path.parent() != Some(dir)),
                e.rel_path.components().count(),
            )
        })
}

/// The link whose source text covers UTF-16 offset `index` (ends count, so
/// a click just after `]]` still hits).
pub fn link_at(text: &str, index: usize) -> Option<Link> {
    parse_links(text)
        .into_iter()
        .find(|link| link.range.start <= index && index <= link.range.end)
}

/// `Untitled.md`, or `Untitled 2.md`, … — the first name not taken in `dir`.
pub fn unique_untitled(dir: &Path) -> String {
    unique_name(dir, "Untitled", ".md")
}

/// `<base><suffix>`, or `<base> 2<suffix>`, … — the first name not taken
/// in `dir` (by a file or a folder).
pub fn unique_name(dir: &Path, base: &str, suffix: &str) -> String {
    let first = format!("{base}{suffix}");
    let free = |name: &str| std::fs::symlink_metadata(dir.join(name)).is_err();
    if free(&first) {
        return first;
    }
    (2..)
        .map(|n| format!("{base} {n}{suffix}"))
        .find(|name| free(name))
        .unwrap_or_default()
}

/// Entries added, changed (modified time or size) and removed between two
/// listings of the same vault.
pub fn diff_entries(old: &[VaultEntry], new: &[VaultEntry]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let before: HashMap<&Path, (Option<std::time::SystemTime>, u64)> = old
        .iter()
        .map(|e| (e.path.as_path(), (e.modified, e.len)))
        .collect();
    let after: HashSet<&Path> = new.iter().map(|e| e.path.as_path()).collect();
    let changed = new
        .iter()
        .filter(|e| before.get(e.path.as_path()) != Some(&(e.modified, e.len)))
        .map(|e| e.path.clone())
        .collect();
    let removed = old
        .iter()
        .filter(|e| !after.contains(e.path.as_path()))
        .map(|e| e.path.clone())
        .collect();
    (changed, removed)
}

// ----- State ----------------------------------------------------------------------

pub(crate) struct Library {
    pub(crate) vault: Vault,
    pub(crate) entries: Vec<VaultEntry>,
    /// Every visible folder, empty ones included.
    pub(crate) folders: Vec<FolderEntry>,
    /// Expanded folders, by path relative to the root.
    pub(crate) expanded: HashSet<PathBuf>,
    pub(crate) rows: Vec<TreeRow>,
    /// Canonical path of the open document, if it is a note of this library.
    pub(crate) current: Option<PathBuf>,
    /// The highlighted sidebar row (a folder or a note). It follows the open
    /// note when that changes, and survives re-listings.
    pub(crate) selection: Option<RowKind>,
    /// Pinned notes (absolute paths, in pin order), shown above the tree.
    pub(crate) pinned: Vec<PathBuf>,
    /// Folder (absolute) a new note goes into when nothing is selected: the
    /// last opened note's.
    pub(crate) last_dir: PathBuf,
    pub(crate) worker: Arc<IndexWorker>,
    /// The library is the remembered one (not `PURSION_LIBRARY`): the open
    /// note is remembered too (`pursion.lastNote`).
    remembered: bool,
    _watcher: Option<VaultWatcher>,
    /// Numbers listings (watcher and main-thread ones share it).
    seq: Arc<AtomicU64>,
    /// Number of the newest listing applied (older ones that land late are
    /// dropped).
    listing_seq: u64,
}

thread_local! {
    static LIB: RefCell<Option<Library>> = const { RefCell::new(None) };
    static CHROME: RefCell<Option<Rc<Chrome>>> = const { RefCell::new(None) };
    static CONTROLLER: RefCell<Option<Retained<Controller>>> = const { RefCell::new(None) };
    static COLORS: RefCell<Option<PaletteColors>> = const { RefCell::new(None) };
}

/// Runs `f` on the library state, if a library is open and not busy.
pub(crate) fn with_lib<R>(f: impl FnOnce(&mut Library) -> R) -> Option<R> {
    LIB.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        guard.as_mut().map(f)
    })
}

pub(crate) fn chrome() -> Option<Rc<Chrome>> {
    CHROME.with(|c| c.borrow().clone())
}

/// Palette colours (set when the window chrome is installed).
pub fn palette_colors() -> Option<PaletteColors> {
    COLORS.with(|c| c.borrow().clone())
}

/// All notes of the open library (for the quick switcher).
pub fn entries_snapshot() -> Option<Vec<VaultEntry>> {
    with_lib(|lib| lib.entries.clone())
}

/// The shared index worker of the open library.
pub fn index_worker() -> Option<Arc<IndexWorker>> {
    with_lib(|lib| Arc::clone(&lib.worker))
}

pub fn library_root() -> Option<PathBuf> {
    with_lib(|lib| lib.vault.root().to_path_buf())
}

// ----- Menu actions ------------------------------------------------------------------

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionLibraryController"]
    pub struct Controller;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Controller {}

    // SAFETY: `validateMenuItem:` has the documented signature.
    unsafe impl NSMenuItemValidation for Controller {
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            // File > Rename… needs a file to rename.
            let enabled = Cell::new(true);
            if item.action() == Some(sel!(renameNote:)) {
                with_app(|app| enabled.set(app.document_path().is_some()));
            }
            enabled.get()
        }
    }

    impl Controller {
        // SAFETY: action-method signature `-(void)x:(id)sender`.
        #[unsafe(method(newNote:))]
        fn new_note_action(&self, _sender: Option<&AnyObject>) {
            with_app(new_note);
        }

        // SAFETY: action-method signature, as above.
        #[unsafe(method(openLibrary:))]
        fn open_library_action(&self, _sender: Option<&AnyObject>) {
            with_app(open_library_dialog);
        }

        // SAFETY: action-method signature, as above.
        #[unsafe(method(quickOpen:))]
        fn quick_open_action(&self, _sender: Option<&AnyObject>) {
            with_app(crate::switcher::show);
        }

        // SAFETY: action-method signature, as above.
        #[unsafe(method(searchLibrary:))]
        fn search_library_action(&self, _sender: Option<&AnyObject>) {
            with_app(|app| crate::search_panel::show(app, None));
        }

        // SAFETY: action-method signature, as above.
        #[unsafe(method(toggleSidebar:))]
        fn toggle_sidebar_action(&self, _sender: Option<&AnyObject>) {
            with_app(toggle_sidebar);
        }

        // SAFETY: action-method signature, as above (Help > Pursion Writes Guide).
        #[unsafe(method(showGuide:))]
        fn show_guide_action(&self, _sender: Option<&AnyObject>) {
            with_app(crate::onboarding::show_guide);
        }

        // SAFETY: action-method signature, as above (File > New Folder).
        #[unsafe(method(newFolder:))]
        fn new_folder_action(&self, _sender: Option<&AnyObject>) {
            with_app(crate::crud::new_folder);
        }

        // SAFETY: action-method signature, as above (File > Rename…).
        #[unsafe(method(renameNote:))]
        fn rename_note_action(&self, _sender: Option<&AnyObject>) {
            with_app(crate::crud::rename_open_note);
        }

        // SAFETY: action-method signature, as above (the sidebar's "+").
        #[unsafe(method(showNewMenu:))]
        fn show_new_menu_action(&self, _sender: Option<&AnyObject>) {
            crate::crud::show_new_menu(self.mtm());
        }

        // SAFETY: action-method signatures, as above (sidebar context menu;
        // the clicked row is remembered by `crud::context_menu`).
        #[unsafe(method(newNoteHere:))]
        fn new_note_here_action(&self, _sender: Option<&AnyObject>) {
            with_app(|app| crate::crud::menu_command(app, crate::crud::Command::NewNote));
        }

        #[unsafe(method(newFolderHere:))]
        fn new_folder_here_action(&self, _sender: Option<&AnyObject>) {
            with_app(|app| crate::crud::menu_command(app, crate::crud::Command::NewFolder));
        }

        #[unsafe(method(renameItem:))]
        fn rename_item_action(&self, _sender: Option<&AnyObject>) {
            with_app(|app| crate::crud::menu_command(app, crate::crud::Command::Rename));
        }

        #[unsafe(method(trashItem:))]
        fn trash_item_action(&self, _sender: Option<&AnyObject>) {
            with_app(|app| crate::crud::menu_command(app, crate::crud::Command::Trash));
        }

        #[unsafe(method(togglePinItem:))]
        fn toggle_pin_action(&self, _sender: Option<&AnyObject>) {
            with_app(|app| crate::crud::menu_command(app, crate::crud::Command::TogglePin));
        }

        #[unsafe(method(revealItem:))]
        fn reveal_item_action(&self, _sender: Option<&AnyObject>) {
            with_app(|app| crate::crud::menu_command(app, crate::crud::Command::Reveal));
        }
    }
);

/// The menu-action target (created on first use, lives for the process).
pub fn controller(mtm: MainThreadMarker) -> Retained<Controller> {
    CONTROLLER.with(|cell| {
        cell.borrow_mut()
            .get_or_insert_with(|| {
                // SAFETY: `-[NSObject init]` on a freshly allocated instance.
                unsafe { msg_send![Controller::alloc(mtm), init] }
            })
            .clone()
    })
}

// ----- Menu items ----------------------------------------------------------------------

/// A menu item that targets the library [`Controller`] directly.
pub(crate) fn menu_item(
    mtm: MainThreadMarker,
    title: &str,
    action: objc2::runtime::Sel,
    key: &str,
    modifiers: NSEventModifierFlags,
) -> Retained<NSMenuItem> {
    // SAFETY: `action` is implemented by `Controller`, the item's target.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(key),
        )
    };
    item.setKeyEquivalentModifierMask(modifiers);
    // SAFETY: the target is a live object that outlives the menu (the
    // controller is kept in a thread-local for the process lifetime).
    unsafe { item.setTarget(Some(&*controller(mtm))) };
    item
}

/// File > New Note (⌘N).
pub fn new_item(mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    menu_item(
        mtm,
        "New Note",
        sel!(newNote:),
        "n",
        NSEventModifierFlags::Command,
    )
}

/// File > New Folder (⇧⌘N).
pub fn new_folder_item(mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    menu_item(
        mtm,
        "New Folder",
        sel!(newFolder:),
        "n",
        NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
    )
}

/// File > Rename… (no shortcut): renames the open note.
pub fn rename_item(mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    menu_item(
        mtm,
        "Rename…",
        sel!(renameNote:),
        "",
        NSEventModifierFlags::empty(),
    )
}

/// File > Open Folder as Library… (⌥⌘O).
pub fn open_library_item(mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    menu_item(
        mtm,
        "Open Folder as Library…",
        sel!(openLibrary:),
        "o",
        NSEventModifierFlags::Command | NSEventModifierFlags::Option,
    )
}

/// The "Go" menu: Quick Open (⌘O), Search in Library (⌘⇧F), Toggle Library
/// Sidebar (⌘⇧L). Returns the top-level menu-bar item.
pub fn go_menu(mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let cmd = NSEventModifierFlags::Command;
    let cmd_shift = cmd | NSEventModifierFlags::Shift;
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Go"));
    menu.addItem(&menu_item(mtm, "Quick Open…", sel!(quickOpen:), "o", cmd));
    menu.addItem(&menu_item(
        mtm,
        "Search in Library…",
        sel!(searchLibrary:),
        "f",
        cmd_shift,
    ));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&menu_item(
        mtm,
        "Toggle Library Sidebar",
        sel!(toggleSidebar:),
        "l",
        cmd_shift,
    ));
    let top = NSMenuItem::new(mtm);
    top.setTitle(&NSString::from_str("Go"));
    top.setSubmenu(Some(&menu));
    top
}

// ----- Window chrome --------------------------------------------------------------------

pub(crate) struct Chrome {
    container: Retained<NSView>,
    sidebar: Retained<BoxView>,
    editor: Retained<NSScrollView>,
    pub(crate) list: Retained<RowList>,
    pub(crate) scroll: Retained<NSScrollView>,
    pub(crate) plus: Retained<NSButton>,
    title: Retained<NSTextField>,
    /// A short, non-modal note at the foot of the sidebar (rename errors):
    /// the label and the rounded box around it.
    pub(crate) message: Retained<NSTextField>,
    pub(crate) message_box: Retained<BoxView>,
    pub(crate) message_seq: Cell<u64>,
    pub(crate) faces: Faces,
    pub(crate) colors: PaletteColors,
    pub(crate) visible: Cell<bool>,
    /// The library changed while the sidebar was hidden: rebuild on show.
    stale: Cell<bool>,
    /// The inline rename field, while a row title is being edited.
    pub(crate) edit: RefCell<Option<crate::crud::InlineEdit>>,
    /// A rebuild was skipped while editing; run it when the edit ends.
    pub(crate) rebuild_pending: Cell<bool>,
    /// Row titles already styled, by name (a library re-listing restyles
    /// only names it has not seen).
    names: RefCell<HashMap<String, Retained<NSAttributedString>>>,
}

impl Chrome {
    fn frames(&self, visible: bool) -> (NSRect, NSRect) {
        let bounds = self.container.bounds();
        let width = SIDEBAR_WIDTH.min(bounds.size.width);
        let shown = if visible { 0.0 } else { -width };
        let editor_x = if visible { width } else { 0.0 };
        (
            NSRect::new(
                NSPoint::new(shown, 0.0),
                NSSize::new(width, bounds.size.height),
            ),
            NSRect::new(
                NSPoint::new(editor_x, 0.0),
                NSSize::new(bounds.size.width - editor_x, bounds.size.height),
            ),
        )
    }

    /// Slides the sidebar in or out (or jumps, without `animate`).
    pub(crate) fn set_visible(&self, visible: bool, animate: bool) {
        self.visible.set(visible);
        if visible && self.stale.get() {
            rebuild_sidebar();
        }
        let (sidebar, editor) = self.frames(visible);
        if animate {
            NSAnimationContext::beginGrouping();
            NSAnimationContext::currentContext().setDuration(SLIDE_SECONDS);
            self.sidebar.animator().setFrame(sidebar);
            self.editor.animator().setFrame(editor);
            NSAnimationContext::endGrouping();
        } else {
            self.sidebar.setFrame(sidebar);
            self.editor.setFrame(editor);
        }
    }
}

/// Replaces the window's content view (the editor's scroll view) with a
/// container holding the sidebar (hidden for now) and the editor.
pub fn install_chrome(
    mtm: MainThreadMarker,
    window: &NSWindow,
    editor: &NSScrollView,
    theme: &Theme,
) {
    let colors = PaletteColors {
        background: theme.background.clone(),
        text: theme.text.clone(),
        dim: theme.text.colorWithAlphaComponent(0.55),
        line: theme.syntax.clone(),
        caret: theme.caret.clone(),
        selection: theme.selection.clone(),
    };
    COLORS.with(|c| *c.borrow_mut() = Some(colors.clone()));

    let frame = editor.frame();
    let container = NSView::initWithFrame(NSView::alloc(mtm), frame);
    let height = frame.size.height;
    let sidebar_frame = NSRect::new(
        NSPoint::new(-SIDEBAR_WIDTH, 0.0),
        NSSize::new(SIDEBAR_WIDTH, height),
    );
    let sidebar = BoxView::new(
        mtm,
        sidebar_frame,
        BoxKind::RightEdge,
        colors.background.clone(),
        colors.line.colorWithAlphaComponent(0.12),
        colors.line.colorWithAlphaComponent(0.45),
    );
    sidebar.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable);

    let faces = Faces::new(SIDEBAR_FONT_SIZE);
    let controller = controller(mtm);

    let title = NSTextField::labelWithString(&NSString::from_str(""), mtm);
    title.setFont(Some(&faces.bold));
    title.setTextColor(Some(&colors.dim));
    title.setFrame(NSRect::new(
        NSPoint::new(16.0, height - 34.0),
        NSSize::new(SIDEBAR_WIDTH - 64.0, 18.0),
    ));
    title.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
    sidebar.addSubview(&title);

    // SAFETY: `showNewMenu:` is implemented by `Controller`, which lives
    // for the whole process.
    let plus = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str("+"),
            Some(&*controller),
            Some(sel!(showNewMenu:)),
            mtm,
        )
    };
    plus.setBordered(false);
    plus.setToolTip(Some(&NSString::from_str(
        "New Note (⌘N) or New Folder (⇧⌘N)",
    )));
    plus.setFrame(NSRect::new(
        NSPoint::new(SIDEBAR_WIDTH - 44.0, height - 40.0),
        NSSize::new(30.0, 26.0),
    ));
    plus.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewMinYMargin | NSAutoresizingMaskOptions::ViewMinXMargin,
    );
    sidebar.addSubview(&plus);

    let list = RowList::new(
        mtm,
        NSRect::new(
            NSPoint::ZERO,
            NSSize::new(SIDEBAR_WIDTH - 1.0, SIDEBAR_ROW_HEIGHT),
        ),
        RowStyle::SingleLine,
        SIDEBAR_ROW_HEIGHT,
        colors.selection.clone(),
    );
    list.set_glyph_column(true);
    list.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    list.set_focusable(true);
    list.set_on_click(|index, clicks| with_app(|app| sidebar_click(app, index, clicks)));
    list.set_on_key(|key, event| {
        let handled = Cell::new(false);
        with_app(|app| handled.set(crate::crud::sidebar_key(app, key, event)));
        handled.get()
    });
    list.set_on_menu(crate::crud::context_menu);
    list.set_drag_handlers(
        DragHandlers {
            url: Box::new(|index| {
                let path = with_lib(|lib| {
                    lib.rows.get(index).map(|row| match &row.kind {
                        RowKind::Folder(rel) => lib.vault.root().join(rel),
                        RowKind::Note(path) => path.clone(),
                    })
                })
                .flatten()?;
                Some(NSURL::fileURLWithPath(&NSString::from_str(
                    &path.to_string_lossy(),
                )))
            }),
            validate: Box::new(crate::crud::validate_drop),
            drop: Box::new(|source, target| {
                let done = Cell::new(false);
                with_app(|app| done.set(crate::crud::drop_row(app, source, target)));
                done.get()
            }),
        },
        colors.caret.clone(),
    );

    let scroll = NSScrollView::initWithFrame(
        NSScrollView::alloc(mtm),
        NSRect::new(
            NSPoint::ZERO,
            NSSize::new(SIDEBAR_WIDTH - 1.0, height - SIDEBAR_HEADER_HEIGHT),
        ),
    );
    scroll.setContentView(&FlippedClipView::new(mtm));
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);
    scroll.setScrollerStyle(NSScrollerStyle::Overlay);
    scroll.setDrawsBackground(false);
    scroll.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    scroll.setDocumentView(Some(&list));
    sidebar.addSubview(&scroll);

    // A small rounded note at the foot of the sidebar (hidden until used).
    let message_box = BoxView::new(
        mtm,
        NSRect::new(
            NSPoint::new(12.0, 12.0),
            NSSize::new(SIDEBAR_WIDTH - 25.0, 56.0),
        ),
        BoxKind::Rounded(8.0),
        colors.background.clone(),
        colors.background.clone(),
        colors.line.colorWithAlphaComponent(0.7),
    );
    message_box.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMaxYMargin);
    message_box.setHidden(true);
    let message = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
    message.setFont(Some(&Faces::new(SIDEBAR_FONT_SIZE - 2.0).regular));
    message.setTextColor(Some(&colors.text));
    message.setFrame(NSRect::new(
        NSPoint::new(10.0, 8.0),
        NSSize::new(SIDEBAR_WIDTH - 45.0, 40.0),
    ));
    message_box.addSubview(&message);
    sidebar.addSubview(&message_box);

    editor.setFrame(NSRect::new(NSPoint::ZERO, frame.size));
    container.addSubview(&sidebar);
    container.addSubview(editor);
    window.setContentView(Some(&container));

    let chrome = Chrome {
        container,
        sidebar,
        editor: editor.retain(),
        list,
        scroll,
        plus,
        title,
        message,
        message_box,
        message_seq: Cell::new(0),
        faces,
        colors,
        visible: Cell::new(false),
        stale: Cell::new(false),
        edit: RefCell::new(None),
        rebuild_pending: Cell::new(false),
        names: RefCell::new(HashMap::new()),
    };
    CHROME.with(|c| *c.borrow_mut() = Some(Rc::new(chrome)));
}

fn defaults_set_bool(key: &str, value: bool) {
    crate::prefs::set_bool(key, value);
}

fn defaults_bool(key: &str) -> Option<bool> {
    crate::prefs::bool(key)
}

fn defaults_string(key: &str) -> Option<String> {
    crate::prefs::string(key)
}

fn defaults_set_string(key: &str, value: &str) {
    crate::prefs::set_string(key, value);
}

const DEFAULTS_PINNED: &str = "pursion.pinnedNotes";

/// The pinned notes, stored as one path per line.
fn load_pins() -> Vec<PathBuf> {
    defaults_string(DEFAULTS_PINNED)
        .map(|s| {
            s.lines()
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

fn store_pins(pins: &[PathBuf]) {
    let joined: Vec<String> = pins
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    defaults_set_string(DEFAULTS_PINNED, &joined.join("\n"));
}

/// Pins or unpins the note at `path`; returns whether it is pinned now.
pub(crate) fn toggle_pin(path: &Path) -> bool {
    let now = with_lib(|lib| {
        let was = lib.pinned.iter().position(|p| p == path);
        match was {
            Some(i) => {
                lib.pinned.remove(i);
            }
            None => lib.pinned.push(path.to_path_buf()),
        }
        store_pins(&lib.pinned);
        was.is_none()
    })
    .unwrap_or(false);
    rebuild_sidebar();
    now
}

/// Keeps pins on notes that were renamed or moved from `from` to `to`.
pub(crate) fn rebase_pins(from: &Path, to: &Path) {
    with_lib(|lib| {
        let mut changed = false;
        for p in &mut lib.pinned {
            if let Ok(rest) = p.strip_prefix(from) {
                *p = to.join(rest);
                changed = true;
            }
        }
        if changed {
            store_pins(&lib.pinned);
        }
    });
}

// ----- Sidebar ---------------------------------------------------------------------------

/// Redraws the sidebar rows from the library state.
///
/// Skipped while the sidebar is hidden (it is marked stale and rebuilt
/// when shown). Titles are styled once per name and cached.
pub(crate) fn rebuild_sidebar() {
    let Some(chrome) = chrome() else {
        return;
    };
    if !chrome.visible.get() {
        chrome.stale.set(true);
        return;
    }
    if chrome.edit.borrow().is_some() {
        // Rows must not move under the rename field: rebuild afterwards.
        chrome.rebuild_pending.set(true);
        return;
    }
    chrome.stale.set(false);
    chrome.rebuild_pending.set(false);
    let Some((rows, expanded, current, name, empty)) = with_lib(|lib| {
        lib.rows = build_rows(&lib.entries, &lib.folders, &lib.expanded, &lib.pinned);
        // The selection, else the open note.
        let selected = lib
            .selection
            .clone()
            .or_else(|| lib.current.clone().map(RowKind::Note));
        (
            lib.rows.clone(),
            lib.expanded.clone(),
            selected,
            lib.vault
                .root()
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            lib.entries.is_empty() && lib.folders.is_empty(),
        )
    }) else {
        return;
    };
    chrome.title.setStringValue(&NSString::from_str(&name));
    let colors = &chrome.colors;
    let mut selected = None;
    let glyph = |g: &str| styled(g, &chrome.faces, &colors.dim, &colors.dim, &[]);
    let (open_glyph, closed_glyph) = (glyph("▾"), glyph("▸"));
    let pin_glyph = glyph("◆");
    let mut names = chrome.names.borrow_mut();
    if names.len() > 2 * rows.len() + 256 {
        names.clear(); // renamed / deleted notes: drop old titles
    }
    let mut view_rows: Vec<Row> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            if current.as_ref() == Some(&row.kind) {
                selected = Some(i);
            }
            let (glyph, hl) = match &row.kind {
                RowKind::Folder(rel) => {
                    let open = expanded.contains(rel);
                    (
                        Some(if open { &open_glyph } else { &closed_glyph }.clone()),
                        runs(&[]),
                    )
                }
                RowKind::Note(_) if row.pinned => (Some(pin_glyph.clone()), runs(&[])),
                RowKind::Note(_) => (None, runs(&[])),
            };
            let primary = names
                .entry(row.name.clone())
                .or_insert_with(|| {
                    styled(&row.name, &chrome.faces, &colors.text, &colors.text, &hl)
                })
                .clone();
            Row {
                indent: row.depth as f64 * INDENT,
                glyph,
                primary,
                secondary: None,
            }
        })
        .collect();
    drop(names);
    if empty {
        view_rows.push(Row {
            indent: 0.0,
            glyph: None,
            // A quiet affordance: clicking it starts a note.
            primary: styled(
                EMPTY_LIBRARY_ROW,
                &chrome.faces,
                &colors.dim,
                &colors.text,
                &[(
                    EMPTY_LIBRARY_ROW.encode_utf16().count() - "New Note ⌘N".encode_utf16().count(),
                    "New Note".encode_utf16().count(),
                )],
            ),
            secondary: None,
        });
    }
    // Keep the scroll position: a re-listing must not jump the sidebar.
    let clip = chrome.scroll.contentView();
    let origin = clip.bounds().origin;
    chrome.list.set_rows(view_rows, selected);
    chrome.list.fit_height(clip.bounds().size.height);
    clip.scrollToPoint(origin);
    chrome.scroll.reflectScrolledClipView(&clip);
    if let Some(i) = selected {
        chrome.list.reveal(i);
    }
}

/// A click on sidebar row `index` (`clicks` = click count; an index past
/// the rows is empty space). A note opens (the sidebar keeps the keyboard,
/// typing goes on in the editor); a folder opens or closes. A double-click
/// renames the row inline.
fn sidebar_click(app: &AppDelegate, index: usize, clicks: isize) {
    let Some(row) = with_lib(|lib| lib.rows.get(index).cloned()).flatten() else {
        if index == 0 && with_lib(|lib| lib.rows.is_empty()).unwrap_or(false) {
            // The "No notes yet — New Note" row of an empty library.
            crate::crud::new_note(app);
            return;
        }
        // Empty space: nothing selected, so ⌘N goes to the open note's
        // folder (the context menu there targets the root).
        crate::crud::commit_edit(app);
        with_lib(|lib| lib.selection = None);
        if let Some(chrome) = chrome() {
            chrome.list.select(None);
        }
        return;
    };
    with_lib(|lib| lib.selection = Some(row.kind.clone()));
    match &row.kind {
        RowKind::Folder(rel) => {
            with_lib(|lib| {
                if !lib.expanded.remove(rel) {
                    lib.expanded.insert(rel.clone());
                }
            });
            rebuild_sidebar();
        }
        RowKind::Note(path) => {
            if let Some(chrome) = chrome() {
                chrome.list.select(Some(index));
            }
            if !app.open_path(path) {
                return;
            }
        }
    }
    if clicks >= 2 {
        crate::crud::begin_edit(app, row.kind, false);
    }
}

// ----- Opening a library ----------------------------------------------------------------

/// File > Open Folder as Library…
pub fn open_library_dialog(app: &AppDelegate) {
    let panel = NSOpenPanel::openPanel(app.mtm());
    panel.setCanChooseDirectories(true);
    panel.setCanChooseFiles(false);
    panel.setCanCreateDirectories(true);
    panel.setAllowsMultipleSelection(false);
    panel.setMessage(Some(&NSString::from_str(
        "Choose a folder of notes to open as a library.",
    )));
    panel.setPrompt(Some(&NSString::from_str("Open Library")));
    let path = app.run_modal(|| {
        (panel.runModal() == NSModalResponseOK)
            .then(|| panel.URLs().firstObject().and_then(|url| url.path()))
            .flatten()
    });
    if let Some(path) = path {
        open_library(app, Path::new(&path.to_string()), true, true);
    }
}

/// Opens `path` as the library: lists it, starts watching and indexing,
/// fills the sidebar and (with `show`) slides it in. `remember` stores it
/// as the folder to reopen at launch.
pub fn open_library(app: &AppDelegate, path: &Path, remember: bool, show: bool) -> bool {
    let vault = match Vault::open(path) {
        Ok(vault) => vault,
        Err(err) => {
            eprintln!("{APP_NAME}: cannot open library {}: {err}", path.display());
            return false;
        }
    };
    let entries = match vault.list() {
        Ok(entries) => entries,
        Err(err) => {
            app.alert(
                &format!("“{}” could not be opened as a library.", path.display()),
                &err.to_string(),
                &["OK"],
                0,
            );
            return false;
        }
    };
    let folders = vault.list_folders().unwrap_or_default();
    let worker = match IndexWorker::spawn() {
        Ok(worker) => Arc::new(worker),
        Err(err) => {
            eprintln!("{APP_NAME}: index thread failed to start: {err}");
            return false;
        }
    };
    index_files(&worker, entries.iter().map(|e| e.path.clone()).collect());
    let seq = Arc::new(AtomicU64::new(0));
    let watcher = start_watcher(&vault, &seq);
    eprintln!(
        "{APP_NAME}: library {} ({} notes)",
        vault.root().display(),
        entries.len()
    );
    if remember {
        defaults_set_string(DEFAULTS_LIBRARY, &vault.root().to_string_lossy());
    }
    let last_dir = vault.root().to_path_buf();
    // A title still being edited belongs to the library being left.
    crate::crud::cancel_edit(app);
    // Replaces (and so stops watching / indexing) any previous library.
    let previous = LIB.with(|cell| {
        cell.replace(Some(Library {
            vault,
            entries,
            folders,
            expanded: HashSet::new(),
            rows: Vec::new(),
            current: None,
            selection: None,
            pinned: load_pins(),
            last_dir,
            worker,
            remembered: remember,
            _watcher: watcher,
            seq,
            listing_seq: 0,
        }))
    });
    if let Some(old) = previous {
        // Stop watching now; the old index worker drains its queue before
        // its thread exits, so let that join happen off the main thread.
        let Library {
            worker, _watcher, ..
        } = old;
        drop(_watcher);
        let joined = std::thread::Builder::new()
            .name("pursion-index-drop".into())
            .spawn(move || drop(worker));
        if let Err(err) = joined {
            eprintln!("{APP_NAME}: could not retire the old index thread: {err}");
        }
    }
    on_document_loaded(app);
    rebuild_sidebar();
    if show {
        if let Some(chrome) = chrome() {
            chrome.set_visible(true, true);
            if remember {
                defaults_set_bool(DEFAULTS_SIDEBAR, true);
            }
        }
    }
    true
}

/// Reads `paths` on a background thread and feeds them to the index. It
/// holds the worker weakly and stops once the library is replaced.
fn index_files(worker: &Arc<IndexWorker>, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let worker = Arc::downgrade(worker);
    let spawned = std::thread::Builder::new()
        .name("pursion-indexer".into())
        .spawn(move || {
            for path in paths {
                let Some(worker) = worker.upgrade() else {
                    return;
                };
                if let Ok(text) = std::fs::read_to_string(&path) {
                    worker.send(IndexRequest::Upsert { path, text });
                }
            }
        });
    if let Err(err) = spawned {
        eprintln!("{APP_NAME}: could not start the indexer thread: {err}");
    }
}

/// Watches the whole vault. A burst of events becomes one background
/// re-listing, whose result the main thread diffs ([`apply_listing`]).
fn start_watcher(vault: &Vault, seq: &Arc<AtomicU64>) -> Option<VaultWatcher> {
    let queued = Arc::new(AtomicBool::new(false));
    let seq = Arc::clone(seq);
    let listing_vault = vault.clone();
    let on_event = move |_event| {
        if queued.swap(true, Ordering::AcqRel) {
            return;
        }
        let queued = Arc::clone(&queued);
        let seq = Arc::clone(&seq);
        let vault = listing_vault.clone();
        std::thread::spawn(move || {
            std::thread::sleep(SYNC_DELAY);
            // Events during the listing start the next round, which may
            // overlap this one; the number orders their results.
            queued.store(false, Ordering::Release);
            let n = seq.fetch_add(1, Ordering::AcqRel) + 1;
            match (vault.list(), vault.list_folders()) {
                (Ok(list), Ok(folders)) => {
                    let root = vault.root().to_path_buf();
                    DispatchQueue::main().exec_async(move || {
                        with_app(|app| apply_listing(app, &root, list, folders, n));
                    });
                }
                (Err(err), _) | (_, Err(err)) => {
                    eprintln!("{APP_NAME}: library re-listing failed: {err}");
                }
            }
        });
    };
    match VaultWatcher::start(vault.root(), RecursiveMode::Recursive, on_event) {
        Ok(watcher) => Some(watcher),
        Err(err) => {
            eprintln!("{APP_NAME}: not watching {}: {err}", vault.root().display());
            None
        }
    }
}

/// Lists the library now (main thread) and applies it, numbered so a
/// watcher listing that started earlier and lands later is dropped. Used
/// right after the app itself changed the library.
pub(crate) fn relist(app: &AppDelegate) {
    let Some((vault, seq)) = with_lib(|lib| (lib.vault.clone(), Arc::clone(&lib.seq))) else {
        return;
    };
    let n = seq.fetch_add(1, Ordering::AcqRel) + 1;
    match (vault.list(), vault.list_folders()) {
        (Ok(list), Ok(folders)) => apply_listing(app, vault.root(), list, folders, n),
        (Err(err), _) | (_, Err(err)) => eprintln!("{APP_NAME}: library listing failed: {err}"),
    }
}

/// A fresh listing of the library arrived (main thread): update the index
/// with whatever changed, and the sidebar only when notes or folders were
/// added, removed or renamed (a save changes just a modified time). `seq`
/// numbers listings; one older than the last applied is dropped.
pub fn apply_listing(
    app: &AppDelegate,
    root: &Path,
    list: Vec<VaultEntry>,
    folders: Vec<FolderEntry>,
    seq: u64,
) {
    let change = with_lib(|lib| {
        if lib.vault.root() != root || seq < lib.listing_seq {
            return None;
        }
        lib.listing_seq = seq;
        let (changed, removed) = diff_entries(&lib.entries, &list);
        // Both listings are sorted by `rel_path`.
        let same_folders = lib.folders.len() == folders.len()
            && lib
                .folders
                .iter()
                .zip(&folders)
                .all(|(a, b)| a.rel_path == b.rel_path);
        if changed.is_empty() && removed.is_empty() && same_folders {
            return None;
        }
        let same_notes = lib.entries.len() == list.len()
            && lib.entries.iter().zip(&list).all(|(a, b)| a.path == b.path);
        lib.entries = list;
        lib.folders = folders;
        Some((
            changed,
            removed,
            Arc::clone(&lib.worker),
            !same_notes || !same_folders,
        ))
    })
    .flatten();
    let Some((changed, removed, worker, notes_changed)) = change else {
        return;
    };
    for path in removed {
        worker.send(IndexRequest::Remove { path });
    }
    index_files(&worker, changed);
    if notes_changed {
        rebuild_sidebar();
    }
    // The open note may have just been created or renamed into the library.
    on_document_loaded(app);
}

// ----- Hooks from the app delegate -----------------------------------------------------------

/// The open document changed (loaded, opened, new): highlight its row,
/// reveal it and remember its folder for new notes.
pub fn on_document_loaded(app: &AppDelegate) {
    let current = app
        .document_path()
        .and_then(|p| std::fs::canonicalize(p).ok());
    let update = with_lib(|lib| {
        let inside = current.as_ref().filter(|p| lib.vault.contains(p));
        let mut expanded = false;
        if let Some(path) = inside {
            if let Some(dir) = path.parent() {
                lib.last_dir = dir.to_path_buf();
                // Expand the folders leading to the note.
                if let Ok(rel) = dir.strip_prefix(lib.vault.root()) {
                    let mut acc = PathBuf::new();
                    for part in rel.components() {
                        acc.push(part);
                        expanded |= lib.expanded.insert(acc.clone());
                    }
                }
            }
        }
        let new = inside.cloned();
        if lib.current == new && !expanded {
            return None;
        }
        if lib.current != new {
            if let Some(path) = &new {
                lib.selection = Some(RowKind::Note(path.clone()));
            }
        }
        if lib.current != new && lib.remembered {
            if let Some(path) = &new {
                defaults_set_string(
                    crate::onboarding::DEFAULTS_LAST_NOTE,
                    &path.to_string_lossy(),
                );
            }
        }
        lib.current = new.clone();
        // Same rows, another note: only the highlight moves.
        let row = new.and_then(|path| {
            lib.rows
                .iter()
                .position(|r| matches!(&r.kind, RowKind::Note(p) if *p == path))
        });
        Some((expanded, row))
    })
    .flatten();
    let Some((expanded, row)) = update else {
        return;
    };
    match chrome() {
        Some(chrome)
            if !expanded
                && chrome.visible.get()
                && !chrome.stale.get()
                && chrome.edit.borrow().is_none() =>
        {
            chrome.list.select(row);
            if let Some(i) = row {
                chrome.list.reveal(i);
            }
        }
        _ => rebuild_sidebar(),
    }
}

/// The document was saved: keep the index current (a new file also shows up
/// through the watcher).
pub fn on_saved(app: &AppDelegate) {
    let (Some(path), Some(text)) = (app.document_path(), app.document_text()) else {
        return;
    };
    let Ok(path) = std::fs::canonicalize(path) else {
        return;
    };
    with_lib(|lib| {
        if lib.vault.contains(&path) {
            lib.worker.send(IndexRequest::Upsert { path, text });
        }
    });
}

/// Where and under which name the first save of an untitled note goes.
pub fn save_panel_defaults() -> Option<(PathBuf, String)> {
    with_lib(|lib| (lib.last_dir.clone(), unique_untitled(&lib.last_dir)))
}

// ----- Commands ---------------------------------------------------------------------------------

/// Opens `path` as the document and, with `select`, selects that range
/// (UTF-16, clamped) and scrolls to it. Focus goes to the editor.
pub fn open_note(app: &AppDelegate, path: &Path, select: Option<Utf16Range>) -> bool {
    if !app.open_path(path) {
        return false;
    }
    if let (Some(editor), Some(window)) = (app.editor(), app.window()) {
        if let Some(range) = select {
            // A search match is shown in the editor, not the preview.
            if let Some(preview) = app.preview() {
                preview.dismiss(app);
            }
            let len = editor.text_view.string().length();
            let start = range.start.min(len);
            let end = range.end.min(len).max(start);
            let selection = NSRange::new(start, end - start);
            editor.text_view.setSelectedRange(selection);
            editor.text_view.scrollRangeToVisible(selection);
            editor.text_view.showFindIndicatorForRange(selection);
        }
        window.makeFirstResponder(Some(&editor.text_view));
    }
    true
}

/// File > New Note (⌘N): see [`crate::crud::new_note`].
pub fn new_note(app: &AppDelegate) {
    crate::crud::new_note(app);
}

/// An untitled document (no file until the first save), after
/// `confirm_replace` has run.
pub fn new_untitled_note(app: &AppDelegate) {
    app.load(Document::new_untitled());
    if let (Some(editor), Some(window)) = (app.editor(), app.window()) {
        window.makeFirstResponder(Some(&editor.text_view));
    }
}

/// True when a library is open; otherwise offers to pick one (the panels
/// and the sidebar need it) and reports whether that produced one.
pub fn require_library(app: &AppDelegate) -> bool {
    if library_root().is_none() {
        open_library_dialog(app);
    }
    library_root().is_some()
}

/// ⌘⇧L. Without a library it offers to pick one.
pub fn toggle_sidebar(app: &AppDelegate) {
    if library_root().is_none() {
        open_library_dialog(app);
        return;
    }
    if let Some(chrome) = chrome() {
        let show = !chrome.visible.get();
        chrome.set_visible(show, true);
        defaults_set_bool(DEFAULTS_SIDEBAR, show);
    }
}

pub fn sidebar_visible() -> bool {
    chrome().is_some_and(|c| c.visible.get())
}

/// ⌘-click at UTF-16 `index` of the editor text. Returns true when it hit
/// a link (which has been followed), so the click is not also an edit.
pub fn command_click(index: usize) -> bool {
    let handled = Cell::new(false);
    with_app(|app| handled.set(follow_link_at(app, index)));
    handled.get()
}

fn follow_link_at(app: &AppDelegate, index: usize) -> bool {
    let (Some(text), Some(link)) = (
        app.document_text(),
        app.document_text().and_then(|t| link_at(&t, index)),
    ) else {
        return false;
    };
    let _ = text;
    let current = app
        .document_path()
        .and_then(|p| std::fs::canonicalize(p).ok());
    match &link.target {
        LinkTarget::Wiki(name) => follow_wiki(app, name, current.as_deref()),
        LinkTarget::Path(rel) => {
            let Some(dir) = current.as_deref().and_then(Path::parent) else {
                return false;
            };
            let mut target = dir.join(rel);
            if target.extension().is_none() {
                target.set_extension("md");
            }
            match std::fs::canonicalize(&target) {
                Ok(path) if Vault::is_note_path(&path) => open_note(app, &path, None),
                _ => false,
            }
        }
    }
}

/// Opens the note `[[name]]` refers to, creating it when missing.
fn follow_wiki(app: &AppDelegate, name: &str, current: Option<&Path>) -> bool {
    let found =
        with_lib(|lib| resolve_wiki(&lib.entries, name, current).map(|e| e.path.clone())).flatten();
    if let Some(path) = found {
        return open_note(app, &path, None);
    }
    // Missing: create it next to the linking note (or at the root). Ask
    // about unsaved edits first, so Cancel leaves no stray empty note.
    if !app.confirm_replace() {
        return true;
    }
    let created = with_lib(|lib| {
        let name = strip_note_extension(name.trim())
            .trim_matches('/')
            .to_owned();
        let (dir_part, title) = match name.rsplit_once('/') {
            Some((dir, title)) => (PathBuf::from(dir), title.to_owned()),
            None => {
                let near = current
                    .and_then(Path::parent)
                    .and_then(|d| d.strip_prefix(lib.vault.root()).ok())
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                (near, name.clone())
            }
        };
        // Validates `dir_part` (no `..`, inside the vault) before creating
        // any folder.
        let make = lib.vault.create_note_creating_dirs(&dir_part, &title);
        (make, Arc::clone(&lib.worker), lib.vault.clone())
    });
    let Some((result, worker, vault)) = created else {
        return false;
    };
    match result {
        Ok(path) | Err(CoreError::AlreadyExists(path)) => {
            eprintln!("{APP_NAME}: created note {}", path.display());
            worker.send(IndexRequest::Upsert {
                path: path.clone(),
                text: String::new(),
            });
            // Show it in the sidebar now instead of waiting for the watcher.
            let _ = vault;
            relist(app);
            open_note(app, &path, None)
        }
        Err(err) => {
            app.alert(
                &format!("“{name}” could not be created."),
                &err.to_string(),
                &["OK"],
                0,
            );
            true
        }
    }
}

// ----- Launch ---------------------------------------------------------------------------------------

/// At launch: open `PURSION_LIBRARY` (harnesses), else the remembered
/// library, else the default one, created with starter notes for a new
/// user (see `onboarding.rs`); restore the sidebar (visible unless the user
/// hid it) and, when no file was opened, open a note of the library.
pub fn restore_on_launch(app: &AppDelegate) {
    if let Some(path) = std::env::var_os(ENV_LIBRARY).map(PathBuf::from) {
        if path.is_dir() && open_library(app, &path, false, false) {
            if let Some(chrome) = chrome() {
                chrome.set_visible(true, false);
            }
        }
        return;
    }
    let remembered = defaults_string(DEFAULTS_LIBRARY).map(PathBuf::from);
    let Some((path, fresh)) = crate::onboarding::launch_library(remembered.clone()) else {
        return;
    };
    // A remembered library that is missing (say, on an unplugged drive)
    // stays remembered: the default library stands in for this launch only.
    let remember = remembered.as_ref().is_none_or(|r| *r == path);
    if !open_library(app, &path, remember, false) {
        return;
    }
    // A new user sees the library; later launches keep their choice.
    let wide = app
        .window()
        .is_some_and(|w| w.frame().size.width >= SIDEBAR_AUTO_HIDE_BELOW);
    let visible = fresh || defaults_bool(DEFAULTS_SIDEBAR).unwrap_or(wide);
    if let Some(chrome) = chrome() {
        chrome.set_visible(visible, false);
    }
    // A file argument wins; a harness never opens (and edits) a real note.
    if app.document_path().is_none() && !crate::prefs::harness_without_documents_override() {
        crate::onboarding::open_launch_note(app, fresh);
    }
}

/// Hooks for the dev harnesses (panels, library self-test).
pub fn schedule_from_env() {
    crate::switcher::schedule_from_env();
    crate::library_selftest::schedule_from_env();
    crate::crud_selftest::schedule_from_env();
}

/// Clicks sidebar row `index`, for self-checks.
pub fn click_row_for_selftest(app: &AppDelegate, index: usize) {
    sidebar_click(app, index, 1);
}

/// The sidebar's folder names and notes as `(depth, name, is_folder)`.
pub fn sidebar_rows_for_selftest() -> Vec<(usize, String, bool)> {
    with_lib(|lib| {
        lib.rows
            .iter()
            .map(|r| {
                (
                    r.depth,
                    r.name.clone(),
                    matches!(r.kind, RowKind::Folder(_)),
                )
            })
            .collect()
    })
    .unwrap_or_default()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn entry(root: &str, rel: &str) -> VaultEntry {
        let rel_path = PathBuf::from(rel);
        VaultEntry {
            path: PathBuf::from(root).join(&rel_path),
            title: rel_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            rel_path,
            modified: None,
            len: 0,
        }
    }

    fn sample() -> Vec<VaultEntry> {
        [
            "Zeta.md",
            "alpha.md",
            "Projects/Plan.md",
            "Projects/old/Archive.md",
            "Journal/2024.md",
        ]
        .iter()
        .map(|r| entry("/lib", r))
        .collect()
    }

    #[test]
    fn rows_list_folders_first_then_notes_sorted() {
        let rows = build_rows(&sample(), &[], &HashSet::new(), &[]);
        let names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Journal", "Projects", "alpha", "Zeta"]);
        assert!(matches!(rows[0].kind, RowKind::Folder(_)));
        assert!(matches!(rows[2].kind, RowKind::Note(_)));
    }

    #[test]
    fn expanded_folders_show_children_nested() {
        let expanded: HashSet<PathBuf> =
            [PathBuf::from("Projects"), PathBuf::from("Projects/old")].into();
        let rows = build_rows(&sample(), &[], &expanded, &[]);
        let shape: Vec<_> = rows.iter().map(|r| (r.depth, r.name.as_str())).collect();
        assert_eq!(
            shape,
            [
                (0, "Journal"),
                (0, "Projects"),
                (1, "old"),
                (2, "Archive"),
                (1, "Plan"),
                (0, "alpha"),
                (0, "Zeta"),
            ]
        );
    }

    fn folder(rel: &str) -> FolderEntry {
        FolderEntry {
            path: PathBuf::from("/lib").join(rel),
            rel_path: PathBuf::from(rel),
            name: Path::new(rel)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            modified: None,
        }
    }

    #[test]
    fn empty_folders_are_listed_and_sorted_with_the_others() {
        let folders = [
            folder("Empty"),
            folder("Projects"),
            folder("Projects/old"),
            folder("Projects/new empty"),
        ];
        let rows = build_rows(&sample(), &folders, &HashSet::new(), &[]);
        let names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Empty", "Journal", "Projects", "alpha", "Zeta"]);
        let expanded: HashSet<PathBuf> = [PathBuf::from("Projects")].into();
        let rows = build_rows(&sample(), &folders, &expanded, &[]);
        let shape: Vec<_> = rows.iter().map(|r| (r.depth, r.name.as_str())).collect();
        assert_eq!(
            shape,
            [
                (0, "Empty"),
                (0, "Journal"),
                (0, "Projects"),
                (1, "new empty"),
                (1, "old"),
                (1, "Plan"),
                (0, "alpha"),
                (0, "Zeta"),
            ]
        );
        assert_eq!(
            rows[3].kind,
            RowKind::Folder(PathBuf::from("Projects/new empty"))
        );
    }

    #[test]
    fn pinned_notes_come_first_and_leave_the_tree() {
        let entries = sample();
        let pin = entries.last().map(|e| e.path.clone()).unwrap();
        let rows = build_rows(&entries, &[], &HashSet::new(), std::slice::from_ref(&pin));
        assert_eq!(rows[0].kind, RowKind::Note(pin.clone()));
        assert!(rows[0].pinned && rows[0].depth == 0);
        let count = rows
            .iter()
            .filter(|r| r.kind == RowKind::Note(pin.clone()))
            .count();
        assert_eq!(count, 1, "listed once");
        assert!(rows[1..].iter().all(|r| !r.pinned));
        // A pin for a note that no longer exists is ignored.
        let rows = build_rows(&entries, &[], &HashSet::new(), &[PathBuf::from("/gone.md")]);
        assert!(rows.iter().all(|r| !r.pinned));
    }

    #[test]
    fn folders_alone_build_rows() {
        let rows = build_rows(&[], &[folder("a"), folder("a/b")], &HashSet::new(), &[]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, RowKind::Folder(PathBuf::from("a")));
    }

    #[test]
    fn unique_names_skip_files_and_folders() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            unique_name(dir.path(), "Untitled Folder", ""),
            "Untitled Folder"
        );
        std::fs::create_dir(dir.path().join("Untitled Folder")).unwrap();
        assert_eq!(
            unique_name(dir.path(), "Untitled Folder", ""),
            "Untitled Folder 2"
        );
        std::fs::write(dir.path().join("Untitled Folder 2"), "").unwrap();
        assert_eq!(
            unique_name(dir.path(), "Untitled Folder", ""),
            "Untitled Folder 3"
        );
    }

    #[test]
    fn collapsed_ancestor_hides_expanded_child() {
        let expanded: HashSet<PathBuf> = [PathBuf::from("Projects/old")].into();
        let rows = build_rows(&sample(), &[], &expanded, &[]);
        assert!(rows.iter().all(|r| r.name != "Archive"));
    }

    #[test]
    fn wiki_resolves_by_stem_case_insensitively() {
        let entries = sample();
        let hit = resolve_wiki(&entries, "plan", None).map(|e| e.title.as_str());
        assert_eq!(hit, Some("Plan"));
        let hit = resolve_wiki(&entries, "Plan.md", None).map(|e| e.title.as_str());
        assert_eq!(hit, Some("Plan"));
        assert!(resolve_wiki(&entries, "nothing", None).is_none());
        assert!(resolve_wiki(&entries, "  ", None).is_none());
    }

    #[test]
    fn wiki_resolution_ignores_unicode_normalization() {
        let entries = vec![
            entry("/v", "Caf\u{e9}.md"),
            entry("/v", "R\u{e9}sum\u{e9}/Plan.md"),
        ];
        let hit = resolve_wiki(&entries, "cafe\u{301}", None).map(|e| e.title.as_str());
        assert_eq!(hit, Some("Caf\u{e9}"));
        let hit = resolve_wiki(&entries, "Re\u{301}sume\u{301}/plan", None);
        assert!(hit.is_some());
    }

    #[test]
    fn wiki_with_slash_matches_relative_path() {
        let entries = sample();
        let hit = resolve_wiki(&entries, "projects/old/archive", None).map(|e| e.rel_path.clone());
        assert_eq!(hit, Some(PathBuf::from("Projects/old/Archive.md")));
        assert!(resolve_wiki(&entries, "old/archive", None).is_none());
    }

    #[test]
    fn wiki_prefers_the_linking_notes_folder_then_shallowest() {
        let entries: Vec<_> = ["a/Note.md", "b/Note.md", "Note.md"]
            .iter()
            .map(|r| entry("/lib", r))
            .collect();
        let near = Path::new("/lib/b/other.md");
        let hit = resolve_wiki(&entries, "note", Some(near)).map(|e| e.rel_path.clone());
        assert_eq!(hit, Some(PathBuf::from("b/Note.md")));
        let hit = resolve_wiki(&entries, "note", None).map(|e| e.rel_path.clone());
        assert_eq!(hit, Some(PathBuf::from("Note.md")));
    }

    #[test]
    fn link_at_finds_wiki_link_by_utf16_offset() {
        let text = "é😀 see [[Plan|the plan]] now";
        // "é" 1 + "😀" 2 + " see " 5 = 8 -> link starts at 8.
        let link = link_at(text, 10).expect("inside the link");
        assert_eq!(link.target, LinkTarget::Wiki("Plan".into()));
        assert!(link_at(text, 2).is_none());
        let end = link.range.end;
        assert!(link_at(text, end).is_some(), "just after ]] still hits");
        assert!(link_at(text, end + 2).is_none());
    }

    #[test]
    fn link_at_ignores_code() {
        assert!(link_at("`[[Plan]]`", 4).is_none());
    }

    #[test]
    fn untitled_names_skip_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(unique_untitled(dir.path()), "Untitled.md");
        std::fs::write(dir.path().join("Untitled.md"), "").unwrap();
        assert_eq!(unique_untitled(dir.path()), "Untitled 2.md");
        std::fs::write(dir.path().join("Untitled 2.md"), "").unwrap();
        assert_eq!(unique_untitled(dir.path()), "Untitled 3.md");
    }

    #[test]
    fn diff_reports_changed_added_and_removed() {
        let t = std::time::SystemTime::UNIX_EPOCH;
        let mut a = entry("/lib", "a.md");
        a.modified = Some(t);
        let mut b = entry("/lib", "b.md");
        b.modified = Some(t);
        let old = vec![a.clone(), b.clone()];
        let mut a2 = a.clone();
        a2.len = 5;
        let c = entry("/lib", "c.md");
        let new = vec![a2, c];
        let (changed, removed) = diff_entries(&old, &new);
        assert_eq!(
            changed,
            [PathBuf::from("/lib/a.md"), PathBuf::from("/lib/c.md")]
        );
        assert_eq!(removed, [PathBuf::from("/lib/b.md")]);
        let (changed, removed) = diff_entries(&old, &old);
        assert!(changed.is_empty() && removed.is_empty());
    }
}
