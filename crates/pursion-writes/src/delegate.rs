//! Application, window and text-storage delegate (an Objective-C class
//! defined in Rust). It owns the open document's [`Session`] and keeps it
//! in sync with the text view:
//!
//! * every character edit in `NSTextStorage` becomes a `TextEdit` on the
//!   `Document`, is restyled incrementally and noted for autosave;
//! * a 250 ms timer saves when the `Autosaver` says so;
//! * the folder watcher reports external changes, which reload silently
//!   when the document is clean and ask (reload / keep mine) otherwise.

use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::ptr::NonNull;
use std::time::Instant;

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
    NSFont, NSFontAttributeName, NSForegroundColorAttributeName, NSModalResponseOK,
    NSMutableParagraphStyle, NSOpenPanel, NSParagraphStyleAttributeName, NSSavePanel,
    NSTextAlignment, NSTextStorage, NSTextStorageDelegate, NSTextStorageEditActions,
    NSViewFrameDidChangeNotification, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    NSAttributedString, NSAttributedStringKey, NSDictionary, NSInteger, NSNotification,
    NSNotificationCenter, NSObject, NSObjectProtocol, NSPoint, NSRange, NSRect, NSSize, NSString,
    NSTimer, NSURL,
};
use pursion_core::{CoreError, Document, ExternalChange, Utf16Range};

use crate::editor::Editor;
use crate::session::Session;
use crate::styling::Styler;
use crate::theme::Theme;
use crate::{fonts, APP_NAME};

const INITIAL_WINDOW_SIZE: NSSize = NSSize::new(960.0, 720.0);
const MIN_WINDOW_SIZE: NSSize = NSSize::new(480.0, 320.0);
/// The only place the font foundry is named (see CLAUDE.md branding rule).
const FONT_CREDIT: &str = "iA Writer fonts by Information Architects Inc., SIL Open Font License";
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
}

/// What a save attempt needs next.
enum SaveOutcome {
    Saved,
    Untitled,
    Failed(CoreError),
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
            if self.prepare_to_close() {
                NSApplicationTerminateReply::TerminateNow
            } else {
                NSApplicationTerminateReply::TerminateCancel
            }
        }

        // SAFETY: signature matches `-applicationWillResignActive:`.
        #[unsafe(method(applicationWillResignActive:))]
        fn will_resign_active(&self, _notification: &NSNotification) {
            self.flush();
        }
    }

    // SAFETY: NSWindowDelegate has no safety requirements. Resizing is
    // handled via the clip view's frame notification (see below), which
    // also covers full screen and future sidebar toggles.
    unsafe impl NSWindowDelegate for AppDelegate {
        // SAFETY: signature matches `-windowWillClose:`.
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            self.flush();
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

        // SAFETY: action-method signature, as above (File > Open…).
        #[unsafe(method(openFile:))]
        fn open_file_action(&self, _sender: Option<&AnyObject>) {
            self.open_file();
        }

        // SAFETY: action-method signature, as above (File > Save).
        #[unsafe(method(saveFile:))]
        fn save_file_action(&self, _sender: Option<&AnyObject>) {
            self.save(false);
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

    /// The document text (a copy), for self-checks.
    pub fn document_text(&self) -> Option<String> {
        let session = self.ivars().session.borrow();
        session.as_ref().map(|s| s.doc.text().to_owned())
    }

    fn open_main_window(&self) {
        let mtm = self.mtm();
        let registered = fonts::register_bundled_fonts();
        let (font, bundled) = fonts::body_font(fonts::BODY_FONT_SIZE);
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

        let editor = Editor::new(mtm, frame, &font, &theme);
        let styler = Styler::new(mtm, &font, editor.layout(), &theme);
        if let Some(storage) = editor.storage() {
            // The storage holds its delegate weakly; `self` outlives it.
            storage.setDelegate(Some(ProtocolObject::from_ref(self)));
        }
        window.setContentView(Some(&editor.scroll_view));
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
        start_autosave_timer();

        crate::snapshot::schedule_from_env();
        crate::selftest::schedule_from_env();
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
        // Debug builds double-check the mirror (O(n), so not in release).
        // Never panic here: unwinding out of an ObjC callback aborts.
        let restyle = if cfg!(debug_assertions) && session.doc.utf16_len() != string.length() {
            eprintln!("{APP_NAME}: document length differs from the view; resyncing");
            session.doc.set_text(string.to_string());
            session.highlighter.highlight_all(session.doc.text())
        } else {
            restyle
        };

        // Attribute-only changes; AppKit allows them in didProcessEditing.
        ivars.applying.set(true);
        styler.apply(storage, session.doc.text(), &restyle, editor.layout());
        ivars.applying.set(false);

        session.autosaver.note_edit(Instant::now());
        session.edited = true;
        drop(guard);
        if let Some(window) = ivars.window.get() {
            window.setDocumentEdited(true);
        }
    }

    /// Makes `doc` the open document.
    fn load(&self, doc: Document) {
        *self.ivars().session.borrow_mut() = Some(Session::new(doc));
        self.show_document_text();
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
        ivars.applying.set(true);
        editor.replace_all(doc.text(), styler.body_attributes(), |storage| {
            let restyle = highlighter.highlight_all(doc.text());
            styler.apply(storage, doc.text(), &restyle, editor.layout());
        });
        ivars.applying.set(false);
        session.autosaver.note_saved();
        session.edited = false;
        drop(guard);
        self.update_window();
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
    fn autosave_tick(&self) {
        if self.ivars().modal.get() {
            return;
        }
        let due = {
            let session = self.ivars().session.borrow();
            session
                .as_ref()
                .is_some_and(|s| s.doc.path().is_some() && s.autosaver.should_save(Instant::now()))
        };
        if due {
            self.save(false);
        }
    }

    /// Saves if a titled document has unsaved changes. Returns false only
    /// when a save was attempted and the text is still unsaved.
    fn flush(&self) -> bool {
        let pending = {
            let session = self.ivars().session.borrow();
            session.as_ref().is_some_and(|s| {
                s.doc.path().is_some() && (s.autosaver.has_pending() || s.doc.is_dirty())
            })
        };
        !pending || self.save(false)
    }

    /// Saves the document (asking for a path when untitled). `force`
    /// skips the conflict check ("keep mine"). Returns true when saved.
    fn save(&self, force: bool) -> bool {
        let outcome = {
            let mut session = self.ivars().session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return true;
            };
            if session.doc.path().is_none() {
                SaveOutcome::Untitled
            } else {
                let result = if force {
                    session.doc.save_overwriting()
                } else {
                    session.doc.save()
                };
                match result {
                    Ok(()) => SaveOutcome::Saved,
                    Err(err) => SaveOutcome::Failed(err),
                }
            }
        };
        match outcome {
            SaveOutcome::Saved => {
                self.mark_saved();
                true
            }
            SaveOutcome::Untitled => self.save_as(),
            SaveOutcome::Failed(CoreError::Conflict { .. }) => {
                eprintln!("{APP_NAME}: save found the file changed on disk; asking");
                self.resolve_conflict()
            }
            SaveOutcome::Failed(err) => {
                eprintln!("{APP_NAME}: save failed: {err}");
                // Retry after the idle delay rather than on every tick.
                if let Some(session) = self.ivars().session.borrow_mut().as_mut() {
                    session.autosaver.note_saved();
                    session.autosaver.note_edit(Instant::now());
                }
                false
            }
        }
    }

    fn mark_saved(&self) {
        if let Some(session) = self.ivars().session.borrow_mut().as_mut() {
            session.autosaver.note_saved();
            session.edited = false;
            if let Some(path) = session.doc.path() {
                eprintln!("{APP_NAME}: saved {}", path.display());
            }
        }
        self.update_window();
    }

    /// Save panel for an untitled document; it then becomes that file.
    fn save_as(&self) -> bool {
        let mtm = self.mtm();
        let panel = NSSavePanel::savePanel(mtm);
        panel.setNameFieldStringValue(&NSString::from_str("Untitled.md"));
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
                );
                false
            }
        }
    }

    /// Before quitting: save, and ask about anything that cannot be saved.
    fn prepare_to_close(&self) -> bool {
        let untitled_edits = {
            let session = self.ivars().session.borrow();
            session
                .as_ref()
                .is_some_and(|s| s.doc.path().is_none() && s.edited)
        };
        if untitled_edits {
            return match self.alert(
                "Do you want to save the changes to this document?",
                "Your changes will be lost if you don't save them.",
                &["Save…", "Don't Save", "Cancel"],
            ) {
                0 => self.save_as(),
                1 => true,
                _ => false,
            };
        }
        if self.flush() {
            return true;
        }
        self.alert(
            "The document could not be saved.",
            "If you quit now, your latest changes will be lost.",
            &["Cancel", "Quit Anyway"],
        ) == 1
    }

    // ----- External changes ------------------------------------------------

    /// The watcher saw the document's file change (main thread).
    pub fn check_external_change(&self) {
        if self.ivars().modal.get() {
            return;
        }
        let (change, dirty) = {
            let session = self.ivars().session.borrow();
            let Some(session) = session.as_ref() else {
                return;
            };
            (session.doc.check_external_change(), session.doc.is_dirty())
        };
        match change {
            Ok(ExternalChange::Unchanged) => {}
            Ok(ExternalChange::Modified { .. }) if !dirty => {
                eprintln!("{APP_NAME}: file changed on disk; reloading");
                self.reload_from_disk();
            }
            Ok(ExternalChange::Modified { .. }) => {
                eprintln!("{APP_NAME}: file changed on disk while edited; asking");
                self.resolve_conflict();
            }
            Ok(ExternalChange::Deleted) => {
                // Keep the text; the next save recreates the file.
                eprintln!("{APP_NAME}: file was deleted or moved on disk");
                if let Some(window) = self.ivars().window.get() {
                    window.setDocumentEdited(true);
                }
            }
            Err(err) => eprintln!("{APP_NAME}: could not check the file on disk: {err}"),
        }
    }

    /// The disk and the editor both changed: ask which one wins. Returns
    /// true when the document ends up saved (either way).
    fn resolve_conflict(&self) -> bool {
        let title = {
            let session = self.ivars().session.borrow();
            session.as_ref().map(Session::title).unwrap_or_default()
        };
        eprintln!("{APP_NAME}: showing conflict alert");
        let choice = self.alert(
            &format!("“{title}” was changed by another app."),
            "You have edits that are not saved yet. Keep your version and \
             overwrite the file on disk, or reload the file and discard your edits.",
            &["Keep Mine", "Reload from Disk"],
        );
        if choice == 1 {
            self.reload_from_disk()
        } else {
            self.save(true)
        }
    }

    fn reload_from_disk(&self) -> bool {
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

    /// File > Open…: save the current document, then pick another.
    fn open_file(&self) {
        if !self.flush() {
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
                );
            }
        }
    }

    // ----- Modal helpers ---------------------------------------------------

    /// Runs `f` (a modal panel/alert) with background checks paused.
    fn run_modal<T>(&self, f: impl FnOnce() -> T) -> T {
        let modal = &self.ivars().modal;
        let was = modal.replace(true);
        let result = f();
        modal.set(was);
        result
    }

    /// A modal alert; returns the index of the clicked button.
    fn alert(&self, message: &str, info: &str, buttons: &[&str]) -> usize {
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str(message));
        alert.setInformativeText(&NSString::from_str(info));
        for title in buttons {
            alert.addButtonWithTitle(&NSString::from_str(title));
        }
        let response = self.run_modal(|| alert.runModal());
        usize::try_from(response - NSAlertFirstButtonReturn).unwrap_or(0)
    }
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

/// The standard About panel, with the font credit as its only extra text.
fn show_about_panel(mtm: MainThreadMarker) {
    let credits = font_credit();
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

/// Small, centred, secondary-colour credit line.
fn font_credit() -> Retained<NSAttributedString> {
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
            &NSString::from_str(FONT_CREDIT),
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
