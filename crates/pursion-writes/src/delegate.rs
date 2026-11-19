//! Application + window delegate (an Objective-C class defined in Rust).

use std::cell::OnceCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{
    define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly,
};
use objc2_app_kit::{
    NSAboutPanelOptionApplicationName, NSAboutPanelOptionApplicationVersion,
    NSAboutPanelOptionCredits, NSAboutPanelOptionVersion, NSApplication, NSApplicationDelegate,
    NSBackingStoreType, NSColor, NSFont, NSFontAttributeName, NSForegroundColorAttributeName,
    NSMutableParagraphStyle, NSParagraphStyleAttributeName, NSTextAlignment,
    NSViewFrameDidChangeNotification, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    NSAttributedString, NSAttributedStringKey, NSDictionary, NSNotification, NSNotificationCenter,
    NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
};

use crate::editor::Editor;
use crate::theme::Theme;
use crate::{fonts, InitialDocument, APP_NAME};

const INITIAL_WINDOW_SIZE: NSSize = NSSize::new(960.0, 720.0);
const MIN_WINDOW_SIZE: NSSize = NSSize::new(480.0, 320.0);
/// The only place the font foundry is named (see CLAUDE.md branding rule).
const FONT_CREDIT: &str = "iA Writer fonts by Information Architects Inc., SIL Open Font License";

pub struct Ivars {
    initial: InitialDocument,
    window: OnceCell<Retained<NSWindow>>,
    editor: OnceCell<Editor>,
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
            self.open_main_window();
        }

        // SAFETY: signature matches; `bool` is bridged to `BOOL`.
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn should_terminate_after_last_window_closed(&self, _sender: &NSApplication) -> bool {
            true
        }
    }

    // SAFETY: NSWindowDelegate has no safety requirements. Resizing is
    // handled via the clip view's frame notification (see below), which
    // also covers full screen and future sidebar toggles.
    unsafe impl NSWindowDelegate for AppDelegate {}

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
    }
);

impl AppDelegate {
    pub fn new(mtm: MainThreadMarker, initial: InitialDocument) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            initial,
            window: OnceCell::new(),
            editor: OnceCell::new(),
        });
        // SAFETY: `-[NSObject init]` takes no arguments and returns `self`.
        unsafe { msg_send![super(this), init] }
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
        if let Some(name) = &self.ivars().initial.file_name {
            window.setSubtitle(&NSString::from_str(name));
        }
        window.setTitlebarAppearsTransparent(true);
        window.setBackgroundColor(Some(&theme.background));
        window.setContentMinSize(MIN_WINDOW_SIZE);

        let editor = Editor::new(mtm, frame, &font, &theme, &self.ivars().initial.text);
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

        // Ignore the Err: the cells are only filled here, once.
        let _ = self.ivars().editor.set(editor);
        let _ = self.ivars().window.set(window);

        crate::snapshot::schedule_from_env();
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
