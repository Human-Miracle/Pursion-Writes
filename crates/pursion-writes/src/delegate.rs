//! Application + window delegate (an Objective-C class defined in Rust).

use std::cell::OnceCell;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationDelegate, NSBackingStoreType, NSWindow, NSWindowDelegate,
    NSWindowStyleMask,
};
use objc2_foundation::{
    NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
};

use crate::editor::Editor;
use crate::theme::Theme;
use crate::{fonts, InitialDocument, APP_NAME};

const INITIAL_WINDOW_SIZE: NSSize = NSSize::new(960.0, 720.0);
const MIN_WINDOW_SIZE: NSSize = NSSize::new(480.0, 320.0);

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

    // SAFETY: NSWindowDelegate has no safety requirements.
    unsafe impl NSWindowDelegate for AppDelegate {
        // SAFETY: signature matches `-windowDidResize:`.
        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _notification: &NSNotification) {
            if let Some(editor) = self.ivars().editor.get() {
                editor.update_insets();
            }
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
        window.center();
        window.makeKeyAndOrderFront(None);
        window.makeFirstResponder(Some(&editor.text_view));
        editor.update_insets();
        eprintln!(
            "{APP_NAME}: editor on TextKit {}",
            if editor.is_textkit2() { 2 } else { 1 }
        );

        #[allow(deprecated)] // `activate` is macOS 14+; we support 13.
        NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);

        // Ignore the Err: the cells are only filled here, once.
        let _ = self.ivars().editor.set(editor);
        let _ = self.ivars().window.set(window);

        crate::snapshot::schedule_from_env();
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
