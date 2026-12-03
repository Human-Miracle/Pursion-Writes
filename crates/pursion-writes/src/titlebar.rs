//! Small, monochrome SF Symbol buttons in the window's title bar, so the
//! main features are discoverable without menus: the library sidebar on the
//! left (next to the window buttons); New Note, Quick Open, Dictation and
//! Preview on the right. Each has a tooltip with its shortcut.
//!
//! They stay out of the way: typing in the editor fades them (and nothing
//! else) to a low opacity, and moving the pointer brings them back. The
//! microphone turns caret blue while dictation listens. In full screen the
//! title bar, and the buttons with it, hide until the pointer reaches the
//! top of the screen (AppKit's own behaviour for title-bar accessories).
//! Colours are the theme's dynamic tokens, so light and dark both work.

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSButton, NSColor, NSEvent, NSEventMask,
    NSEventModifierFlags, NSFontWeightRegular, NSImage, NSImageScaling, NSImageSymbolConfiguration,
    NSLayoutAttribute, NSTitlebarAccessoryViewController, NSView, NSWindow,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};

use crate::delegate::{with_app, AppDelegate};
use crate::theme::Theme;

const BUTTON_SIZE: f64 = 28.0;
const SYMBOL_POINTS: f64 = 13.0;
/// Opacity of the buttons while the user types.
const FADED_ALPHA: f64 = 0.12;
const FADE_SECONDS: f64 = 0.35;
const WAKE_SECONDS: f64 = 0.15;

/// One button: symbol, accessibility label, tooltip, action.
struct Spec {
    symbol: &'static str,
    label: &'static str,
    tooltip: &'static str,
    action: Sel,
}

fn left_specs() -> [Spec; 1] {
    [Spec {
        symbol: "sidebar.left",
        label: "Library",
        tooltip: "Show or Hide the Library (⇧⌘L)",
        action: sel!(titlebarSidebar:),
    }]
}

fn right_specs() -> [Spec; 4] {
    [
        Spec {
            symbol: "square.and.pencil",
            label: "New Note",
            tooltip: "New Note (⌘N)",
            action: sel!(titlebarNewNote:),
        },
        Spec {
            symbol: "magnifyingglass",
            label: "Quick Open",
            tooltip: "Quick Open (⌘O)",
            action: sel!(titlebarQuickOpen:),
        },
        Spec {
            symbol: MIC,
            label: "Dictation",
            tooltip: "Start or Stop Dictation (⇧⌘D)",
            action: sel!(titlebarDictation:),
        },
        Spec {
            symbol: "eye",
            label: "Preview",
            tooltip: "Preview (⌘R)",
            action: sel!(titlebarPreview:),
        },
    ]
}

const MIC: &str = "mic";
const MIC_LISTENING: &str = "mic.fill";

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionTitlebarTarget"]
    pub struct Target;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Target {}

    impl Target {
        // SAFETY: action-method signatures `-(void)x:(id)sender`.
        #[unsafe(method(titlebarSidebar:))]
        fn sidebar(&self, _sender: Option<&AnyObject>) {
            with_app(crate::library::toggle_sidebar);
        }

        #[unsafe(method(titlebarNewNote:))]
        fn new_note(&self, _sender: Option<&AnyObject>) {
            with_app(crate::library::new_note);
        }

        #[unsafe(method(titlebarQuickOpen:))]
        fn quick_open(&self, _sender: Option<&AnyObject>) {
            with_app(crate::switcher::show);
        }

        #[unsafe(method(titlebarDictation:))]
        fn dictation(&self, _sender: Option<&AnyObject>) {
            crate::dictation::with_dictation(crate::dictation::Dictation::toggle);
        }

        #[unsafe(method(titlebarPreview:))]
        fn preview(&self, _sender: Option<&AnyObject>) {
            with_app(AppDelegate::toggle_preview);
        }
    }
);

struct Bar {
    window: Retained<NSWindow>,
    accessories: Vec<Retained<NSTitlebarAccessoryViewController>>,
    /// Each button with the index of its accessory in `accessories`.
    buttons: Vec<(&'static str, Retained<NSButton>, usize)>,
    mic: Retained<NSButton>,
    tint: Retained<NSColor>,
    accent: Retained<NSColor>,
    faded: Cell<bool>,
    _target: Retained<Target>,
    _monitor: Option<Retained<AnyObject>>,
}

thread_local! {
    static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) };
}

pub(crate) fn symbol(name: &str, label: &str) -> Option<Retained<NSImage>> {
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        Some(&NSString::from_str(label)),
    )?;
    // SAFETY: AppKit-exported constant font weight.
    let weight = unsafe { NSFontWeightRegular };
    let config =
        NSImageSymbolConfiguration::configurationWithPointSize_weight(SYMBOL_POINTS, weight);
    image.imageWithSymbolConfiguration(&config).or(Some(image))
}

fn button(
    mtm: MainThreadMarker,
    spec: &Spec,
    target: &Target,
    tint: &NSColor,
    x: f64,
) -> Retained<NSButton> {
    let image = symbol(spec.symbol, spec.label).unwrap_or_default();
    // SAFETY: `target` implements `spec.action` and lives as long as the bar.
    let button = unsafe {
        NSButton::buttonWithImage_target_action(&image, Some(target), Some(spec.action), mtm)
    };
    button.setBordered(false);
    button.setImageScaling(NSImageScaling::ScaleNone);
    button.setContentTintColor(Some(tint));
    button.setToolTip(Some(&NSString::from_str(spec.tooltip)));
    button.setRefusesFirstResponder(true);
    button.setFrame(NSRect::new(
        NSPoint::new(x, 0.0),
        NSSize::new(BUTTON_SIZE, BUTTON_SIZE),
    ));
    button
}

fn accessory(
    mtm: MainThreadMarker,
    specs: &[Spec],
    side: NSLayoutAttribute,
    target: &Target,
    tint: &NSColor,
    out: &mut Vec<(&'static str, Retained<NSButton>, usize)>,
) -> Retained<NSTitlebarAccessoryViewController> {
    let pad = 6.0;
    let width = specs.len() as f64 * BUTTON_SIZE + 2.0 * pad;
    let container = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(width, BUTTON_SIZE)),
    );
    for (i, spec) in specs.iter().enumerate() {
        let b = button(mtm, spec, target, tint, pad + i as f64 * BUTTON_SIZE);
        container.addSubview(&b);
        out.push((spec.symbol, b, usize::from(side != NSLayoutAttribute::Left)));
    }
    let controller = NSTitlebarAccessoryViewController::new(mtm);
    controller.setView(&container);
    controller.setLayoutAttribute(side);
    controller
}

/// Adds the buttons to `window`'s title bar. Call once, after the window
/// and the dictation controller exist.
pub fn install(app: &AppDelegate, window: &NSWindow, theme: &Theme) {
    let mtm = app.mtm();
    // SAFETY: `-[NSObject init]` on a freshly allocated instance.
    let target: Retained<Target> = unsafe { msg_send![Target::alloc(mtm), init] };
    let tint = theme.text.colorWithAlphaComponent(0.5);
    let mut buttons = Vec::new();
    let left = accessory(
        mtm,
        &left_specs(),
        NSLayoutAttribute::Left,
        &target,
        &tint,
        &mut buttons,
    );
    let right = accessory(
        mtm,
        &right_specs(),
        NSLayoutAttribute::Right,
        &target,
        &tint,
        &mut buttons,
    );
    window.addTitlebarAccessoryViewController(&left);
    window.addTitlebarAccessoryViewController(&right);
    // Pointer moves bring faded buttons back.
    window.setAcceptsMouseMovedEvents(true);
    let Some(mic) = buttons
        .iter()
        .find(|(s, _, _)| *s == MIC)
        .map(|(_, b, _)| b.clone())
    else {
        return;
    };
    let monitor = install_monitor();
    BAR.with(|cell| {
        *cell.borrow_mut() = Some(Bar {
            window: window.retain(),
            accessories: vec![left, right],
            buttons,
            mic,
            tint,
            accent: theme.caret.clone(),
            faded: Cell::new(false),
            _target: target,
            _monitor: monitor,
        });
    });
}

/// A local monitor: keys typed into the editor fade the buttons, pointer
/// movement wakes them. It never consumes an event.
fn install_monitor() -> Option<Retained<AnyObject>> {
    let block = RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit passes a valid event for the duration of the call.
        let e = unsafe { event.as_ref() };
        match e.r#type() {
            objc2_app_kit::NSEventType::KeyDown => {
                let command = e
                    .modifierFlags()
                    .intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control);
                if let (false, Some(mtm)) = (command, MainThreadMarker::new()) {
                    typing(e.window(mtm).as_deref());
                }
            }
            _ => wake(),
        }
        event.as_ptr()
    });
    // SAFETY: the handler returns the event it was given, as documented; a
    // local monitor runs on the main thread.
    unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(
            NSEventMask::KeyDown | NSEventMask::MouseMoved,
            &block,
        )
    }
}

/// A key went to `window`: fade the buttons when the editor has the keyboard.
fn typing(window: Option<&NSWindow>) {
    let fade = BAR.with(|cell| {
        cell.borrow().as_ref().is_some_and(|bar| {
            !bar.faded.get()
                && window.is_some_and(|w| std::ptr::eq(w, &*bar.window))
                && editor_has_keyboard(&bar.window)
        })
    });
    if fade {
        set_faded(true);
    }
}

fn editor_has_keyboard(window: &NSWindow) -> bool {
    let has = Cell::new(false);
    with_app(|app| {
        if let (Some(editor), Some(responder)) = (app.editor(), window.firstResponder()) {
            let text_view: &AnyObject = &editor.text_view;
            let responder: &AnyObject = &responder;
            has.set(std::ptr::eq(text_view, responder));
        }
    });
    has.get()
}

/// Brings faded buttons back (pointer moved).
pub fn wake() {
    let faded = BAR.with(|cell| cell.borrow().as_ref().is_some_and(|bar| bar.faded.get()));
    if faded {
        set_faded(false);
    }
}

fn set_faded(faded: bool) {
    BAR.with(|cell| {
        let guard = cell.borrow();
        let Some(bar) = guard.as_ref() else { return };
        bar.faded.set(faded);
        let (alpha, seconds) = if faded {
            (FADED_ALPHA, FADE_SECONDS)
        } else {
            (1.0, WAKE_SECONDS)
        };
        NSAnimationContext::beginGrouping();
        NSAnimationContext::currentContext().setDuration(seconds);
        for accessory in &bar.accessories {
            accessory.view().animator().setAlphaValue(alpha);
        }
        NSAnimationContext::endGrouping();
    });
}

/// Dictation started or stopped listening: the microphone shows it.
pub fn set_listening(on: bool) {
    BAR.with(|cell| {
        let guard = cell.borrow();
        let Some(bar) = guard.as_ref() else { return };
        let name = if on { MIC_LISTENING } else { MIC };
        if let Some(image) = symbol(name, "Dictation") {
            bar.mic.setImage(Some(&image));
        }
        bar.mic
            .setContentTintColor(Some(if on { &bar.accent } else { &bar.tint }));
    });
    if on {
        wake();
    }
}

/// `(symbol, tooltip, has image, alpha of its bar)` per button, and the
/// number of title-bar accessories on the window, for self-checks.
pub fn buttons_for_selftest() -> (Vec<(String, String, bool, f64)>, usize) {
    BAR.with(|cell| {
        let guard = cell.borrow();
        let Some(bar) = guard.as_ref() else {
            return (Vec::new(), 0);
        };
        let rows = bar
            .buttons
            .iter()
            .map(|(symbol, b, side)| {
                let alpha = bar
                    .accessories
                    .get(*side)
                    .map_or(1.0, |a| a.view().alphaValue());
                (
                    (*symbol).to_owned(),
                    b.toolTip().map(|t| t.to_string()).unwrap_or_default(),
                    b.image().is_some_and(|i| i.size().width > 0.0),
                    alpha,
                )
            })
            .collect();
        (rows, bar.window.titlebarAccessoryViewControllers().count())
    })
}

/// Whether the microphone shows the listening tint, for self-checks.
pub fn mic_is_accent_for_selftest() -> bool {
    BAR.with(|cell| {
        cell.borrow().as_ref().is_some_and(|bar| {
            bar.mic
                .contentTintColor()
                .is_some_and(|c| std::ptr::eq(&*c, &*bar.accent))
        })
    })
}

/// Fades or wakes the buttons as typing / pointer movement would.
pub fn set_faded_for_selftest(faded: bool) {
    set_faded(faded);
}
