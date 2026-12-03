//! Application, window and text-storage delegate (an Objective-C class
//! defined in Rust). It owns the open document's [`Session`] and keeps it
//! in sync with the text view:
//!
//! * every character edit in `NSTextStorage` becomes a `TextEdit` on the
//!   `Document`, is restyled incrementally and noted for autosave;
//! * a 250 ms timer saves when the `Autosaver` says so;
//! * the folder watcher reports external changes, which reload silently
//!   when the document is clean and ask (reload / keep mine) otherwise;
//!   whichever version loses a conflict is kept as a conflict copy;
//! * closing the window, quitting and File > Open… ask before unsaved
//!   text could be lost.

use std::cell::{Cell, OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::time::Instant;

use dispatch2::DispatchQueue;

use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{
    define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message,
};
use objc2_app_kit::{
    NSAboutPanelOptionApplicationName, NSAboutPanelOptionApplicationVersion,
    NSAboutPanelOptionCredits, NSAboutPanelOptionVersion, NSAlert, NSAlertFirstButtonReturn,
    NSApplication, NSApplicationDelegate, NSApplicationTerminateReply, NSBackingStoreType, NSColor,
    NSFont, NSFontAttributeName, NSForegroundColorAttributeName, NSMenuItem, NSMenuItemValidation,
    NSModalResponseOK, NSMutableParagraphStyle, NSOpenPanel, NSParagraphStyleAttributeName,
    NSSavePanel, NSTextAlignment, NSTextStorage, NSTextStorageDelegate, NSTextStorageEditActions,
    NSViewFrameDidChangeNotification, NSWindow, NSWindowCollectionBehavior, NSWindowDelegate,
    NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::{
    NSAttributedString, NSAttributedStringKey, NSDate, NSDateFormatter, NSDictionary, NSInteger,
    NSLocale, NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol, NSPoint, NSRange,
    NSRect, NSSize, NSString, NSTimer, NSURL,
};
use pursion_core::{conflict_copy_path, CoreError, Document, ExternalChange, Utf16Range};

use crate::editor::Editor;
use crate::session::Session;
use crate::styling::Styler;
use crate::theme::Theme;
use crate::view::ViewState;
use crate::{fonts, fontsize, APP_NAME};

const INITIAL_WINDOW_SIZE: NSSize = NSSize::new(960.0, 720.0);
const MIN_WINDOW_SIZE: NSSize = NSSize::new(480.0, 320.0);
/// The About panel's one line of text. The font licence lives in
/// Help › Acknowledgements (acknowledgements.rs), not here.
const ABOUT_CREDIT: &str = "A quiet place to write.";
/// How often the autosave timer asks the `Autosaver` whether a save is due.
const AUTOSAVE_TICK_SECONDS: f64 = 0.25;

thread_local! {
    /// The app delegate, for main-queue blocks and timers, which must be
    /// `Send` and so cannot capture it. Main thread only by construction.
    static APP: RefCell<Option<Weak<AppDelegate>>> = const { RefCell::new(None) };
}

/// Runs `f` with the app delegate. Call on the main thread (GCD main-queue
/// blocks and main-run-loop timers); elsewhere it does nothing.
pub fn with_app(f: impl FnOnce(&AppDelegate)) {
    if MainThreadMarker::new().is_none() {
        eprintln!("{APP_NAME}: with_app called off the main thread");
        return;
    }
    let app = APP.with(|cell| cell.borrow().as_ref().and_then(Weak::load));
    if let Some(app) = app {
        f(&app);
    }
}

pub struct Ivars {
    initial: RefCell<Option<Document>>,
    window: OnceCell<Retained<NSWindow>>,
    editor: OnceCell<Editor>,
    styler: OnceCell<Styler>,
    session: RefCell<Option<Session>>,
    /// True while we change the text storage ourselves (load, reload,
    /// restyle), so the storage delegate ignores those edits.
    applying: Cell<bool>,
    /// True while a modal alert or panel is up; external-change checks
    /// and autosave wait (they run again on the next event / tick).
    modal: Cell<bool>,
    /// An external-change check arrived during a modal; run it afterwards.
    check_deferred: RefCell<Option<Vec<PathBuf>>>,
    /// The window close was confirmed (and saved): quitting needs no
    /// second prompt.
    closing: Cell<bool>,
    /// Preview, stats overlay and font size (see `view.rs`).
    view: ViewState,
}

/// What a save attempt needs next.
enum SaveOutcome {
    Saved,
    Untitled,
    Failed(CoreError),
}

/// How a save (or flush) ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveResult {
    Saved,
    /// The text is still unsaved (I/O error, or a conflict not asked about).
    Failed,
    /// The user cancelled a save panel or conflict alert.
    Cancelled,
}

/// Whether a save may show the conflict alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prompt {
    /// Never show UI (app deactivation): a conflict just stays unsaved.
    Quiet,
    /// Show the conflict alert (⌘S, close, quit, autosave once).
    Ask,
}

define_class!(
    // SAFETY:
    // - NSObject has no subclassing requirements.
    // - `AppDelegate` does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionAppDelegate"]
    #[ivars = Ivars]
    pub struct AppDelegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for AppDelegate {}

    // SAFETY: NSApplicationDelegate has no safety requirements.
    unsafe impl NSApplicationDelegate for AppDelegate {
        // SAFETY: signature matches `-applicationDidFinishLaunching:`.
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _notification: &NSNotification) {
            APP.with(|cell| *cell.borrow_mut() = Some(Weak::from_retained(&self.retain())));
            self.open_main_window();
        }

        // SAFETY: signature matches; `bool` is bridged to `BOOL`.
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn should_terminate_after_last_window_closed(&self, _sender: &NSApplication) -> bool {
            true
        }

        // SAFETY: signature matches `-applicationShouldTerminate:`, which
        // returns an `NSApplicationTerminateReply` (NSUInteger enum).
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _sender: &NSApplication) -> NSApplicationTerminateReply {
            // After a confirmed window close the app quits because it was
            // the last window; that close already asked and saved.
            if self.ivars().closing.get() || self.prepare_to_close("Quit Anyway") {
                NSApplicationTerminateReply::TerminateNow
            } else {
                NSApplicationTerminateReply::TerminateCancel
            }
        }

        // SAFETY: signature matches `-applicationWillResignActive:`.
        #[unsafe(method(applicationWillResignActive:))]
        fn will_resign_active(&self, _notification: &NSNotification) {
            // Never pop an alert while the user is switching away.
            self.flush(Prompt::Quiet);
            crate::dictation::app_resigned();
        }

        // SAFETY: signature matches `-applicationShouldHandleReopen:
        // hasVisibleWindows:` (NSApplication*, BOOL) -> BOOL.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _sender: &NSApplication, has_visible: bool) -> bool {
            // Dock click with no visible window (e.g. a cancelled quit
            // after the window was ordered out): bring the editor back.
            if !has_visible {
                if let Some(window) = self.ivars().window.get() {
                    window.makeKeyAndOrderFront(None);
                }
            }
            true
        }
    }

    // SAFETY: NSWindowDelegate has no safety requirements. Resizing is
    // handled via the clip view's frame notification (see below), which
    // also covers full screen and future sidebar toggles.
    unsafe impl NSWindowDelegate for AppDelegate {
        // SAFETY: signature matches `-windowShouldClose:` (NSWindow*) -> BOOL.
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _sender: &NSWindow) -> bool {
            // Ask and save *before* the window goes away, so Cancel (or a
            // failed save) leaves the text reachable.
            let ok = self.prepare_to_close("Close Anyway");
            self.ivars().closing.set(ok);
            ok
        }

        // SAFETY: signature matches `-windowWillEnterFullScreen:`.
        #[unsafe(method(windowWillEnterFullScreen:))]
        fn window_will_enter_full_screen(&self, _notification: &NSNotification) {
            // A calm page: no title text while the title bar is revealed.
            if let Some(window) = self.ivars().window.get() {
                window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
            }
        }

        // SAFETY: signature matches `-windowDidExitFullScreen:`.
        #[unsafe(method(windowDidExitFullScreen:))]
        fn window_did_exit_full_screen(&self, _notification: &NSNotification) {
            if let Some(window) = self.ivars().window.get() {
                window.setTitleVisibility(NSWindowTitleVisibility::Visible);
            }
        }
    }

    // SAFETY: `validateMenuItem:` has the documented signature.
    unsafe impl NSMenuItemValidation for AppDelegate {
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            self.validate_view_item(item)
        }
    }

    // SAFETY: NSTextStorageDelegate has no safety requirements.
    unsafe impl NSTextStorageDelegate for AppDelegate {
        // SAFETY: signature matches `-textStorage:didProcessEditing:range:
        // changeInLength:` (NSTextStorage*, NSTextStorageEditActions,
        // NSRange, NSInteger).
        #[unsafe(method(textStorage:didProcessEditing:range:changeInLength:))]
        fn text_storage_did_process_editing(
            &self,
            storage: &NSTextStorage,
            mask: NSTextStorageEditActions,
            edited: NSRange,
            delta: NSInteger,
        ) {
            if self.ivars().applying.get() || !mask.contains(NSTextStorageEditActions::EditedCharacters) {
                return;
            }
            self.on_text_edit(storage, edited, delta);
        }
    }

    impl AppDelegate {
        // SAFETY: notification-observer signature `-(void)x:(NSNotification *)`.
        #[unsafe(method(clipViewFrameDidChange:))]
        fn clip_view_frame_did_change(&self, _notification: &NSNotification) {
            if let Some(editor) = self.ivars().editor.get() {
                editor.refresh_insets();
            }
        }

        // SAFETY: action-method signature `-(void)x:(id)sender`. Reached via
        // the responder chain (nil-targeted menu item -> NSApp -> delegate).
        #[unsafe(method(showAboutPanel:))]
        fn show_about_panel(&self, _sender: Option<&AnyObject>) {
            show_about_panel(self.mtm());
        }

        // SAFETY: action-method signature, as above (Help > Acknowledgements…).
        #[unsafe(method(showAcknowledgements:))]
        fn show_acknowledgements(&self, _sender: Option<&AnyObject>) {
            crate::acknowledgements::show(self.mtm());
        }

        // SAFETY: action-method signature, as above (File > Open…).
        #[unsafe(method(openFile:))]
        fn open_file_action(&self, _sender: Option<&AnyObject>) {
            self.open_file();
        }

        // SAFETY: action-method signature, as above (File > Save).
        #[unsafe(method(saveFile:))]
        fn save_file_action(&self, _sender: Option<&AnyObject>) {
            self.save(Prompt::Ask);
        }

        // SAFETY: action-method signatures, as above (View menu).
        #[unsafe(method(togglePreview:))]
        fn toggle_preview_action(&self, _sender: Option<&AnyObject>) {
            self.toggle_preview();
        }

        #[unsafe(method(toggleStats:))]
        fn toggle_stats_action(&self, _sender: Option<&AnyObject>) {
            self.toggle_stats();
        }

        #[unsafe(method(fontBigger:))]
        fn font_bigger_action(&self, _sender: Option<&AnyObject>) {
            self.font_bigger();
        }

        #[unsafe(method(fontSmaller:))]
        fn font_smaller_action(&self, _sender: Option<&AnyObject>) {
            self.font_smaller();
        }

        #[unsafe(method(fontActual:))]
        fn font_actual_action(&self, _sender: Option<&AnyObject>) {
            self.font_actual();
        }
    }
);

impl AppDelegate {
    pub fn new(mtm: MainThreadMarker, initial: Document) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            initial: RefCell::new(Some(initial)),
            window: OnceCell::new(),
            editor: OnceCell::new(),
            styler: OnceCell::new(),
            session: RefCell::new(None),
            applying: Cell::new(false),
            modal: Cell::new(false),
            check_deferred: RefCell::new(None),
            closing: Cell::new(false),
            view: ViewState::default(),
        });
        // SAFETY: `-[NSObject init]` takes no arguments and returns `self`.
        unsafe { msg_send![super(this), init] }
    }

    pub fn editor(&self) -> Option<&Editor> {
        self.ivars().editor.get()
    }

    pub fn styler(&self) -> Option<&Styler> {
        self.ivars().styler.get()
    }

    /// Preview, stats and font-size state (see `view.rs`).
    pub fn view_state(&self) -> &ViewState {
        &self.ivars().view
    }

    /// Restyles the whole document, e.g. after the font size changed.
    pub fn restyle_all(&self) {
        let ivars = self.ivars();
        let (Some(editor), Some(styler)) = (ivars.editor.get(), ivars.styler.get()) else {
            return;
        };
        let Some(storage) = editor.storage() else {
            return;
        };
        let mut guard = ivars.session.borrow_mut();
        let Some(session) = guard.as_mut() else {
            return;
        };
        ivars.applying.set(true);
        let restyle = session.highlighter.highlight_all(session.doc.text());
        storage.beginEditing();
        styler.apply(&storage, session.doc.text(), &restyle, editor.layout());
        storage.endEditing();
        editor.text_view.reapply_marked_attributes(&storage);
        ivars.applying.set(false);
    }

    pub fn window(&self) -> Option<&NSWindow> {
        self.ivars().window.get().map(|w| &**w)
    }

    /// The document text (a copy), for self-checks.
    pub fn document_text(&self) -> Option<String> {
        let session = self.ivars().session.borrow();
        session.as_ref().map(|s| s.doc.text().to_owned())
    }

    /// The document's path, for self-checks.
    pub fn document_path(&self) -> Option<PathBuf> {
        let session = self.ivars().session.borrow();
        session
            .as_ref()
            .and_then(|s| s.doc.path().map(PathBuf::from))
    }

    /// `(dirty, edited, conflict latched)`, for self-checks.
    pub fn document_state(&self) -> Option<(bool, bool, bool)> {
        let session = self.ivars().session.borrow();
        session
            .as_ref()
            .map(|s| (s.unsaved(), s.edited, s.conflict))
    }

    /// Self-test only: changes the `Document` behind the view's back, so
    /// the next edit must detect the mismatch and resync.
    pub fn desync_document_for_selftest(&self) {
        if let Some(session) = self.ivars().session.borrow_mut().as_mut() {
            let mut text = session.doc.text().to_owned();
            text.push_str("desync");
            session.doc.set_text(text);
        }
    }

    fn open_main_window(&self) {
        let mtm = self.mtm();
        let registered = fonts::register_bundled_fonts();
        let font_size = fontsize::stored();
        self.ivars().view.set_initial_size(font_size);
        let (font, bundled) = fonts::body_font(font_size);
        eprintln!(
            "{APP_NAME}: registered {registered} font file(s); body font = {} ({})",
            font.fontName(),
            if bundled {
                "bundled"
            } else {
                "system fallback"
            }
        );

        let theme = Theme::new();
        let frame = NSRect::new(NSPoint::ZERO, INITIAL_WINDOW_SIZE);
        let window = new_window(mtm, frame);
        window.setTitle(&NSString::from_str(APP_NAME));
        window.setTitlebarAppearsTransparent(true);
        window.setBackgroundColor(Some(&theme.background));
        window.setContentMinSize(MIN_WINDOW_SIZE);
        window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);

        let editor = Editor::new(mtm, frame, &font, &theme);
        let styler = Styler::new(mtm, &font, editor.layout(), &theme);
        if let Some(storage) = editor.storage() {
            // The storage holds its delegate weakly; `self` outlives it.
            storage.setDelegate(Some(ProtocolObject::from_ref(self)));
        }
        // The library chrome wraps the editor with the (initially hidden) sidebar.
        crate::library::install_chrome(mtm, &window, &editor.scroll_view, &theme);
        window.setDelegate(Some(ProtocolObject::from_ref(self)));
        self.observe_clip_view(&editor);
        window.center();
        window.makeKeyAndOrderFront(None);
        window.makeFirstResponder(Some(&editor.text_view));
        editor.refresh_insets();
        eprintln!(
            "{APP_NAME}: editor on TextKit {}; measure {} pt, gutter {} pt",
            if editor.is_textkit2() { 2 } else { 1 },
            editor.layout().measure,
            editor.layout().gutter,
        );

        #[allow(deprecated)] // `activate` is macOS 14+; we support 13.
        NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);

        // Ignore the Errs: the cells are only filled here, once.
        let _ = self.ivars().editor.set(editor);
        let _ = self.ivars().styler.set(styler);
        let _ = self.ivars().window.set(window);

        let initial = self.ivars().initial.borrow_mut().take();
        self.load(initial.unwrap_or_else(Document::new_untitled));
        self.setup_view(&theme);
        crate::dictation::install(self, &theme);
        if let (Some(editor), Some(window)) = (self.editor(), self.window()) {
            crate::empty_page::install(mtm, &editor.scroll_view, &theme, font_size);
            crate::titlebar::install(self, window, &theme);
            crate::formatbar::install(self, window, &theme);
        }
        start_autosave_timer();
        if let Some(editor) = self.editor() {
            crate::overlay::install(editor);
        }
        crate::library::restore_on_launch(self);

        crate::snapshot::schedule_from_env();
        crate::library::schedule_from_env();
        crate::selftest::schedule_from_env();
        crate::format_selftest::schedule_from_env();
        crate::integration_selftest::schedule_from_env();
        crate::onboarding_selftest::schedule_from_env();
        crate::acknowledgements::schedule_from_env();
    }

    /// Re-applies the editor insets whenever the clip view (the visible
    /// part of the scroll view) changes size, whatever the cause.
    fn observe_clip_view(&self, editor: &Editor) {
        let clip = editor.clip_view();
        // SAFETY: `self` implements `clipViewFrameDidChange:` with the
        // observer signature; the notification centre holds observers
        // weakly (macOS 10.11+) and the delegate outlives the window anyway.
        // The name is an AppKit-exported constant.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                self,
                sel!(clipViewFrameDidChange:),
                Some(NSViewFrameDidChangeNotification),
                Some(&clip),
            );
        }
    }

    // ----- Editing ---------------------------------------------------------

    /// A character edit in the text storage: mirror it into the
    /// `Document`, restyle the touched lines and note it for autosave.
    fn on_text_edit(&self, storage: &NSTextStorage, edited: NSRange, delta: NSInteger) {
        let ivars = self.ivars();
        let (Some(editor), Some(styler)) = (ivars.editor.get(), ivars.styler.get()) else {
            return;
        };
        let string = storage.string();
        let inserted = string.substringWithRange(edited).to_string();
        let old_len = edited.length.checked_add_signed(-delta);

        let mut guard = ivars.session.borrow_mut();
        let Some(session) = guard.as_mut() else {
            return;
        };
        let edit = old_len.map(|len| Utf16Range::from_location_length(edited.location, len));
        let restyle = match edit.map(|old| session.doc.replace_range(old, &inserted)) {
            Some(Ok(edit)) => session.highlighter.apply_edit(session.doc.text(), edit),
            other => {
                // Should not happen; recover by resyncing from the view.
                eprintln!("{APP_NAME}: edit out of sync ({other:?}); resyncing document");
                session.doc.set_text(string.to_string());
                session.highlighter.highlight_all(session.doc.text())
            }
        };
        // Always double-check the mirror (both lengths are O(1)) so a desync
        // is repaired instead of autosaved over the file. Never panic here:
        // unwinding out of an ObjC callback aborts.
        let restyle = if session.doc.utf16_len() != string.length() {
            eprintln!("{APP_NAME}: document length differs from the view; resyncing");
            session.doc.set_text(string.to_string());
            session.highlighter.highlight_all(session.doc.text())
        } else {
            restyle
        };

        // Attribute-only changes; AppKit allows them in didProcessEditing.
        ivars.applying.set(true);
        styler.apply(storage, session.doc.text(), &restyle, editor.layout());
        // The restyle reset the line to body attributes, wiping the input
        // method's marked-text underline; put it back over the composition.
        editor.text_view.reapply_marked_attributes(storage);
        ivars.applying.set(false);

        session.autosaver.note_edit(Instant::now());
        session.edited = true;
        drop(guard);
        if let Some(window) = ivars.window.get() {
            window.setDocumentEdited(true);
        }
        if let Some(stats) = self.stats() {
            stats.request_update();
        }
    }

    /// Makes `doc` the open document: caret at the start, scrolled to the
    /// top, writing-mode overlays repainted from scratch, and the preview
    /// (if it is up) showing the new text.
    pub fn load(&self, doc: Document) {
        crate::dictation::cancel();
        crate::empty_page::hide(self);
        *self.ivars().session.borrow_mut() = Some(Session::new(doc));
        if let Some(editor) = self.editor() {
            // Before the text swap, so the preview renders from the top.
            editor.text_view.setSelectedRange(NSRange::new(0, 0));
            editor.clip_view().scrollToPoint(NSPoint::ZERO);
        }
        self.show_document_text();
        if let Some(editor) = self.editor() {
            editor
                .scroll_view
                .reflectScrolledClipView(&editor.clip_view());
        }
        crate::overlay::reset(true);
        crate::library::on_document_loaded(self);
    }

    /// No note is open (an empty library, or the open note was trashed): an
    /// empty untitled session behind the calm empty page (`empty_page.rs`),
    /// which is not editable, so nothing can float outside the library.
    pub fn show_empty_page(&self) {
        self.load(Document::new_untitled());
        crate::empty_page::show(self);
    }

    /// Replaces the view's text with the document's, fully restyled, and
    /// marks the window clean (after open or reload).
    fn show_document_text(&self) {
        let ivars = self.ivars();
        let (Some(editor), Some(styler)) = (ivars.editor.get(), ivars.styler.get()) else {
            return;
        };
        let mut guard = ivars.session.borrow_mut();
        let Some(session) = guard.as_mut() else {
            return;
        };
        let Session {
            doc, highlighter, ..
        } = session;
        let started = Instant::now();
        let mut highlighted = started;
        ivars.applying.set(true);
        editor.replace_all(doc.text(), styler.body_attributes(), |storage| {
            let restyle = highlighter.highlight_all(doc.text());
            highlighted = Instant::now();
            styler.apply(storage, doc.text(), &restyle, editor.layout());
        });
        ivars.applying.set(false);
        eprintln!(
            "{APP_NAME}: loaded {} UTF-16 units in {:.1} ms (highlight {:.1} ms)",
            doc.utf16_len(),
            started.elapsed().as_secs_f64() * 1e3,
            highlighted.duration_since(started).as_secs_f64() * 1e3,
        );
        session.autosaver.note_saved();
        session.edited = false;
        session.conflict = false;
        session.missing = None;
        drop(guard);
        self.update_window();
        // A reload or open while the preview is up: render the new text.
        if let Some(preview) = self.preview().filter(|p| p.is_visible()) {
            preview.show(self);
        }
        if let Some(stats) = self.stats() {
            stats.update_now(self);
        }
    }

    /// The app itself renamed or moved the open document's file (sidebar
    /// rename, move, folder rename) to `path`: follow it (new path, watcher
    /// on the new folder, window title) instead of treating the old path as
    /// deleted. Pending edits must have been flushed before the move.
    pub fn document_relocated(&self, path: &Path) {
        if let Some(session) = self.ivars().session.borrow_mut().as_mut() {
            eprintln!("{APP_NAME}: document moved to {}", path.display());
            session.doc.relocate(path);
            session.rewatch();
            session.found_again();
        }
        self.update_window();
        crate::library::on_document_loaded(self);
    }

    /// Title (file name), proxy icon and edited dot.
    fn update_window(&self) {
        let Some(window) = self.ivars().window.get() else {
            return;
        };
        let session = self.ivars().session.borrow();
        let Some(session) = session.as_ref() else {
            return;
        };
        window.setTitle(&NSString::from_str(&session.title()));
        let url = session
            .doc
            .path()
            .map(|p| NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy())));
        window.setRepresentedURL(url.as_deref());
        window.setDocumentEdited(session.edited);
    }

    // ----- Saving ----------------------------------------------------------

    /// Called by the autosave timer.
    pub fn autosave_tick(&self) {
        if self.ivars().modal.get() {
            return;
        }
        // A conflict the user put off ("Cancel") is not asked about again
        // while typing: ⌘S, close and quit ask.
        let due = {
            let session = self.ivars().session.borrow();
            session.as_ref().is_some_and(|s| {
                s.doc.path().is_some() && !s.conflict && s.autosaver.should_save(Instant::now())
            })
        };
        if due {
            self.save(Prompt::Ask);
        }
    }

    /// Saves if a titled document has unsaved changes.
    pub fn flush(&self, prompt: Prompt) -> SaveResult {
        let pending = {
            let session = self.ivars().session.borrow();
            session.as_ref().is_some_and(|s| {
                s.doc.path().is_some() && (s.autosaver.has_pending() || s.unsaved())
            })
        };
        if pending {
            self.save(prompt)
        } else {
            SaveResult::Saved
        }
    }

    /// Saves the document (asking for a path when untitled). A conflict
    /// shows the conflict alert unless `prompt` is `Quiet`.
    pub fn save(&self, prompt: Prompt) -> SaveResult {
        let outcome = {
            let mut session = self.ivars().session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return SaveResult::Saved;
            };
            if session.doc.path().is_none() {
                SaveOutcome::Untitled
            } else {
                match session.doc.save() {
                    Ok(()) => SaveOutcome::Saved,
                    Err(err) => SaveOutcome::Failed(err),
                }
            }
        };
        match outcome {
            SaveOutcome::Saved => {
                self.mark_saved();
                SaveResult::Saved
            }
            SaveOutcome::Untitled => {
                if self.save_as() {
                    SaveResult::Saved
                } else {
                    SaveResult::Cancelled
                }
            }
            SaveOutcome::Failed(CoreError::Conflict { .. }) if prompt == Prompt::Quiet => {
                eprintln!("{APP_NAME}: save found the file changed on disk; will ask later");
                SaveResult::Failed
            }
            SaveOutcome::Failed(CoreError::Conflict { disk_text }) => {
                eprintln!("{APP_NAME}: save found the file changed on disk; asking");
                self.resolve_conflict(disk_text)
            }
            SaveOutcome::Failed(err) => {
                eprintln!("{APP_NAME}: save failed: {err}");
                // Retry after the idle delay rather than on every tick.
                if let Some(session) = self.ivars().session.borrow_mut().as_mut() {
                    session.autosaver.note_saved();
                    session.autosaver.note_edit(Instant::now());
                }
                SaveResult::Failed
            }
        }
    }

    fn mark_saved(&self) {
        if let Some(session) = self.ivars().session.borrow_mut().as_mut() {
            session.autosaver.note_saved();
            session.edited = false;
            session.conflict = false;
            session.missing = None;
            if let Some(path) = session.doc.path() {
                eprintln!("{APP_NAME}: saved {}", path.display());
            }
        }
        self.update_window();
        crate::library::on_saved(self);
    }

    /// Save panel for an untitled document; it then becomes that file.
    fn save_as(&self) -> bool {
        let mtm = self.mtm();
        let panel = NSSavePanel::savePanel(mtm);
        panel.setNameFieldStringValue(&NSString::from_str("Untitled.md"));
        // With a library open, a new note is saved into it by default.
        if let Some((dir, name)) = crate::library::save_panel_defaults() {
            panel.setNameFieldStringValue(&NSString::from_str(&name));
            let url = NSURL::fileURLWithPath_isDirectory(
                &NSString::from_str(&dir.to_string_lossy()),
                true,
            );
            panel.setDirectoryURL(Some(&url));
        }
        let Some(path) = self.run_modal(|| {
            (panel.runModal() == NSModalResponseOK)
                .then(|| panel.URL().and_then(|url| url.path()))
                .flatten()
        }) else {
            return false;
        };
        let result = {
            let mut session = self.ivars().session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return false;
            };
            let result = session.doc.save_as(PathBuf::from(path.to_string()));
            if result.is_ok() {
                session.rewatch();
            }
            result
        };
        match result {
            Ok(()) => {
                self.mark_saved();
                true
            }
            Err(err) => {
                self.alert(
                    "The document could not be saved.",
                    &err.to_string(),
                    &["OK"],
                    0,
                );
                false
            }
        }
    }

    /// An untitled document with user edits is about to be replaced or
    /// closed: Save… / Don't Save / Cancel. Returns true to go ahead.
    pub fn confirm_untitled_edits(&self) -> bool {
        let untitled_edits = {
            let session = self.ivars().session.borrow();
            session
                .as_ref()
                .is_some_and(|s| s.doc.path().is_none() && s.edited)
        };
        if !untitled_edits {
            return true;
        }
        match self.alert(
            "Do you want to save the changes to this document?",
            "Your changes will be lost if you don't save them.",
            &["Save…", "Don't Save", "Cancel"],
            0,
        ) {
            0 => self.save_as(),
            1 => {
                // Discarded on purpose: don't ask again (e.g. at quit).
                if let Some(session) = self.ivars().session.borrow_mut().as_mut() {
                    session.edited = false;
                }
                true
            }
            _ => false,
        }
    }

    /// Before closing the window or quitting: save, and ask about anything
    /// that cannot be saved. `anyway` labels the button that discards
    /// ("Close Anyway", "Quit Anyway"). Returns true to go ahead.
    pub fn prepare_to_close(&self, anyway: &str) -> bool {
        crate::dictation::finish_now();
        if !self.confirm_untitled_edits() {
            return false;
        }
        match self.flush(Prompt::Ask) {
            SaveResult::Saved => true,
            SaveResult::Cancelled => false,
            SaveResult::Failed => {
                let verb = anyway.split(' ').next().unwrap_or("close").to_lowercase();
                self.alert(
                    "The document could not be saved.",
                    &format!("If you {verb} now, your latest changes will be lost."),
                    &["Cancel", anyway],
                    0,
                ) == 1
            }
        }
    }

    // ----- External changes ------------------------------------------------

    /// The watcher saw the document's file change (main thread).
    /// `candidates` are files that appeared next to it while it was missing
    /// (where it may have been renamed to).
    pub fn check_external_change(&self, candidates: Vec<PathBuf>) {
        if self.ivars().modal.get() {
            // Run it when the modal ends; keep the candidates.
            let mut deferred = self.ivars().check_deferred.borrow_mut();
            deferred.get_or_insert_with(Vec::new).extend(candidates);
            return;
        }
        let (change, dirty, latched) = {
            let mut session = self.ivars().session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return;
            };
            let change = session.doc.check_external_change();
            if !matches!(change, Ok(ExternalChange::Deleted)) {
                // The file is back (or was never gone).
                session.found_again();
            }
            (change, session.doc.is_dirty(), session.conflict)
        };
        match change {
            Ok(ExternalChange::Unchanged) => {}
            Ok(ExternalChange::Modified { .. }) if !dirty => {
                eprintln!("{APP_NAME}: file changed on disk; reloading");
                self.reload_from_disk();
            }
            Ok(ExternalChange::Modified { .. }) if latched => {
                eprintln!("{APP_NAME}: file changed on disk again; conflict still open");
            }
            Ok(ExternalChange::Modified { disk_text }) => {
                eprintln!("{APP_NAME}: file changed on disk while edited; asking");
                self.resolve_conflict(disk_text);
            }
            Ok(ExternalChange::Deleted) => self.file_missing(&candidates),
            Err(err) => eprintln!("{APP_NAME}: could not check the file on disk: {err}"),
        }
    }

    /// The document's file is gone from its path: follow it if it was
    /// renamed next to it, else keep the text as unsaved so closing or
    /// quitting recreates the file (and the edited dot says so).
    fn file_missing(&self, candidates: &[PathBuf]) {
        let moved = {
            let mut session = self.ivars().session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return;
            };
            match session.doc.locate_moved(candidates) {
                Some(to) => {
                    eprintln!("{APP_NAME}: file was renamed to {}", to.display());
                    session.doc.relocate(to);
                    session.rewatch();
                    session.found_again();
                    true
                }
                None => {
                    if session.missing.is_none() {
                        eprintln!("{APP_NAME}: file was deleted or moved away; keeping the text");
                        session.missing = Some(session.edited);
                        session.edited = true;
                    }
                    false
                }
            }
        };
        self.update_window();
        if moved {
            // It may also have changed while it moved.
            self.check_external_change(Vec::new());
        }
    }

    /// The disk and the editor both changed. Asks which version to keep;
    /// the other one is first written next to the file as a conflict copy,
    /// so nothing is lost either way. The alert is latched: until resolved,
    /// autosave and the watcher do not show it again.
    fn resolve_conflict(&self, disk_text: String) -> SaveResult {
        // One stamp for the name promised in the alert and the file written,
        // even if the minute changes while the alert is up.
        let stamp = conflict_stamp();
        let (title, copy_name) = {
            let mut session = self.ivars().session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return SaveResult::Failed;
            };
            session.conflict = true;
            let copy_name = session.doc.path().map(|p| {
                conflict_copy_path(p, &stamp)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
            (session.title(), copy_name.unwrap_or_default())
        };
        eprintln!("{APP_NAME}: showing conflict alert");
        // Return picks Cancel: the alert can appear while the user is
        // typing, and a stray Return must not choose for them.
        let choice = self.alert(
            &format!("“{title}” was changed by another app."),
            &format!(
                "You have edits that are not saved yet. Keep your version, or reload \
                 the file from disk. The version you don't keep is saved next to it \
                 as “{copy_name}”."
            ),
            &["Keep Mine", "Reload from Disk", "Cancel"],
            2,
        );
        let keep_mine = match choice {
            0 => true,
            1 => false,
            _ => return SaveResult::Cancelled,
        };
        let copied = {
            let session = self.ivars().session.borrow();
            let Some(session) = session.as_ref() else {
                return SaveResult::Failed;
            };
            let loser = if keep_mine {
                disk_text.as_str()
            } else {
                session.doc.text()
            };
            session.doc.save_conflict_copy(loser, &stamp)
        };
        match copied {
            Ok(path) => {
                eprintln!("{APP_NAME}: kept the other version as {}", path.display());
                let written = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if written != copy_name {
                    // Another copy took the promised name meanwhile.
                    self.alert(
                        "The other version was saved under a different name.",
                        &format!("It is next to the file as “{written}”."),
                        &["OK"],
                        0,
                    );
                }
            }
            Err(err) => {
                self.alert(
                    "The conflict copy could not be saved.",
                    &format!("Nothing was changed. {err}"),
                    &["OK"],
                    0,
                );
                return SaveResult::Failed;
            }
        }
        if !keep_mine {
            return if self.reload_from_disk() {
                SaveResult::Saved
            } else {
                SaveResult::Failed
            };
        }
        let result = {
            let mut session = self.ivars().session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return SaveResult::Failed;
            };
            session.doc.save_overwriting()
        };
        match result {
            Ok(()) => {
                self.mark_saved();
                SaveResult::Saved
            }
            Err(err) => {
                eprintln!("{APP_NAME}: save failed: {err}");
                SaveResult::Failed
            }
        }
    }

    pub fn reload_from_disk(&self) -> bool {
        let result = {
            let mut session = self.ivars().session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return false;
            };
            session.doc.reload()
        };
        match result {
            Ok(()) => {
                self.show_document_text();
                true
            }
            Err(err) => {
                eprintln!("{APP_NAME}: reload failed: {err}");
                false
            }
        }
    }

    // ----- Opening ---------------------------------------------------------

    /// Makes sure nothing unsaved is lost before the open document is
    /// replaced by another (Open…, a library note, New): asks about
    /// untitled edits, saves, and offers "Open Anyway" if saving fails.
    /// Returns true to go ahead.
    pub fn confirm_replace(&self) -> bool {
        crate::dictation::finish_now();
        if !self.confirm_untitled_edits() {
            return false;
        }
        match self.flush(Prompt::Ask) {
            SaveResult::Saved => true,
            SaveResult::Cancelled => false,
            SaveResult::Failed => {
                self.alert(
                    "The document could not be saved.",
                    "If you open another document now, your latest changes will be lost.",
                    &["Cancel", "Open Anyway"],
                    0,
                ) == 1
            }
        }
    }

    /// Opens the file at `path` as the document (after `confirm_replace`).
    /// Returns false when cancelled or the file could not be opened. A
    /// path that is already the open document just succeeds.
    pub fn open_path(&self, path: &Path) -> bool {
        let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        if self
            .document_path()
            .is_some_and(|open| canonical(&open) == canonical(path))
        {
            return true;
        }
        if !self.confirm_replace() {
            return false;
        }
        match Document::open(path) {
            Ok(doc) => {
                self.load(doc);
                true
            }
            Err(err) => {
                self.alert(
                    &format!("“{}” could not be opened.", path.display()),
                    &err.to_string(),
                    &["OK"],
                    0,
                );
                false
            }
        }
    }

    /// File > Open…: make sure nothing unsaved is lost, then pick another.
    pub fn open_file(&self) {
        if !self.confirm_replace() {
            return;
        }
        let panel = NSOpenPanel::openPanel(self.mtm());
        panel.setCanChooseDirectories(false);
        panel.setAllowsMultipleSelection(false);
        let path = self.run_modal(|| {
            (panel.runModal() == NSModalResponseOK)
                .then(|| panel.URLs().firstObject().and_then(|url| url.path()))
                .flatten()
        });
        let Some(path) = path else {
            return;
        };
        let path = PathBuf::from(path.to_string());
        match Document::open(&path) {
            Ok(doc) => self.load(doc),
            Err(err) => {
                self.alert(
                    &format!("“{}” could not be opened.", path.display()),
                    &err.to_string(),
                    &["OK"],
                    0,
                );
            }
        }
    }

    // ----- Modal helpers ---------------------------------------------------

    /// Runs `f` (a modal panel/alert) with background checks paused; a
    /// check that arrived meanwhile runs right after.
    pub fn run_modal<T>(&self, f: impl FnOnce() -> T) -> T {
        let modal = &self.ivars().modal;
        let was = modal.replace(true);
        let result = f();
        modal.set(was);
        if !was && self.ivars().check_deferred.borrow().is_some() {
            // Later on the main queue, not re-entrantly from inside the
            // caller (which may still hold state about the old disk text).
            DispatchQueue::main().exec_async(|| {
                with_app(|app| {
                    let deferred = app.ivars().check_deferred.borrow_mut().take();
                    if let Some(candidates) = deferred {
                        app.check_external_change(candidates);
                    }
                });
            });
        }
        result
    }

    /// A modal alert; returns the index of the clicked button. Return
    /// activates `buttons[default]`.
    pub fn alert(&self, message: &str, info: &str, buttons: &[&str], default: usize) -> usize {
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str(message));
        alert.setInformativeText(&NSString::from_str(info));
        for title in buttons {
            alert.addButtonWithTitle(&NSString::from_str(title));
        }
        let views = alert.buttons();
        if default != 0 && default < views.count() {
            // AppKit gives the first button Return; move it.
            views
                .objectAtIndex(0)
                .setKeyEquivalent(&NSString::from_str(""));
            views
                .objectAtIndex(default)
                .setKeyEquivalent(&NSString::from_str("\r"));
        }
        if let Some(answer) = crate::selftest::scripted_alert(&alert) {
            return answer;
        }
        let response = self.run_modal(|| alert.runModal());
        usize::try_from(response - NSAlertFirstButtonReturn).unwrap_or(0)
    }
}

/// Local time as `YYYY-MM-DD HHMM`, for conflict copy names.
fn conflict_stamp() -> String {
    let formatter = NSDateFormatter::new();
    // Fixed POSIX locale: ASCII digits and a Gregorian calendar.
    formatter.setLocale(Some(&NSLocale::localeWithLocaleIdentifier(
        &NSString::from_str("en_US_POSIX"),
    )));
    formatter.setDateFormat(Some(&NSString::from_str("yyyy-MM-dd HHmm")));
    formatter.stringFromDate(&NSDate::now()).to_string()
}

/// A repeating main-run-loop timer driving [`AppDelegate::autosave_tick`].
/// It lives for the rest of the process (the run loop retains it).
fn start_autosave_timer() {
    // Captures nothing, so the block is Send as the timer API requires.
    let block = RcBlock::new(|_timer: NonNull<NSTimer>| with_app(AppDelegate::autosave_tick));
    // SAFETY: the block is Send-safe; a scheduled timer fires on the
    // current (main) run loop.
    let _timer = unsafe {
        NSTimer::scheduledTimerWithTimeInterval_repeats_block(AUTOSAVE_TICK_SECONDS, true, &block)
    };
}

/// The standard About panel, with a single neutral line as its credits.
fn show_about_panel(mtm: MainThreadMarker) {
    let credits = about_credits();
    let name = NSString::from_str(APP_NAME);
    let version = NSString::from_str(env!("CARGO_PKG_VERSION"));
    // An empty build version hides the redundant "(0.1.0)" suffix.
    let build = NSString::from_str("");
    // SAFETY: AppKit-exported constant option keys.
    let keys = unsafe {
        [
            NSAboutPanelOptionCredits,
            NSAboutPanelOptionApplicationName,
            NSAboutPanelOptionApplicationVersion,
            NSAboutPanelOptionVersion,
        ]
    };
    let values: [&AnyObject; 4] = [&credits, &name, &version, &build];
    let options = NSDictionary::from_slices(&keys, &values);
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: the credits key maps to an NSAttributedString and the other
    // keys to NSStrings, as documented for the About panel options.
    unsafe { app.orderFrontStandardAboutPanelWithOptions(&options) };
}

/// Small, centred, secondary-colour line for the About panel.
fn about_credits() -> Retained<NSAttributedString> {
    let paragraph = NSMutableParagraphStyle::new();
    paragraph.setAlignment(NSTextAlignment::Center);
    let font = NSFont::systemFontOfSize(NSFont::smallSystemFontSize());
    let color = NSColor::secondaryLabelColor();
    // SAFETY: AppKit-exported constant attribute keys.
    let keys = unsafe {
        [
            NSFontAttributeName,
            NSForegroundColorAttributeName,
            NSParagraphStyleAttributeName,
        ]
    };
    let values: [&AnyObject; 3] = [&font, &color, &paragraph];
    let attributes: Retained<NSDictionary<NSAttributedStringKey, AnyObject>> =
        NSDictionary::from_slices(&keys, &values);
    // SAFETY: keys map to an NSFont, NSColor and NSParagraphStyle.
    unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(ABOUT_CREDIT),
            Some(&attributes),
        )
    }
}

fn new_window(mtm: MainThreadMarker, frame: NSRect) -> Retained<NSWindow> {
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    // SAFETY: designated initialiser with a valid rect, style and backing.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: we own the window through `Retained`; without this AppKit would
    // also release it on close, causing a double free.
    unsafe { window.setReleasedWhenClosed(false) };
    window
}
