//! The format bar: a slim row of SF Symbol buttons docked under the title
//! bar (a bottom title-bar accessory) so the formatting tools are always in
//! sight while writing, as in Apple Notes: Aa (paragraph styles), bold,
//! italic, strikethrough, checklist, bulleted and numbered lists, quote,
//! code, table, text colour and indent / outdent.
//!
//! Plain buttons send `applyFormat:` down the responder chain (the text view
//! handles it, see `format_cmds.rs`); Aa and colour pop up a menu. Unlike
//! the title-bar buttons it never fades while typing. Format > Hide Format
//! Bar turns it off (remembered in `pursion.formatBar`).

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSAutoresizingMaskOptions, NSButton, NSImageScaling, NSLayoutAttribute,
    NSMenu, NSMenuItem, NSTitlebarAccessoryViewController, NSView, NSWindow,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};

use crate::delegate::AppDelegate;
use crate::format_cmds::*;
use crate::theme::Theme;

const BUTTON: f64 = 30.0;
const GROUP_GAP: f64 = 10.0;
const BAR_HEIGHT: f64 = 34.0;
const PREF: &str = "pursion.formatBar";

/// What a button does.
#[derive(Clone, Copy)]
enum Act {
    Format(isize),
    StyleMenu,
    ColorMenu,
    Image,
}

struct Spec {
    symbol: &'static str,
    label: &'static str,
    tooltip: &'static str,
    act: Act,
}

const fn spec(symbol: &'static str, label: &'static str, tooltip: &'static str, act: Act) -> Spec {
    Spec {
        symbol,
        label,
        tooltip,
        act,
    }
}

/// Button groups, separated by a wider gap.
fn groups() -> Vec<Vec<Spec>> {
    vec![
        vec![spec(
            "textformat",
            "Styles",
            "Paragraph Style",
            Act::StyleMenu,
        )],
        vec![
            spec("bold", "Bold", "Bold (⌘B)", Act::Format(TAG_BOLD)),
            spec("italic", "Italic", "Italic (⌘I)", Act::Format(TAG_ITALIC)),
            spec(
                "strikethrough",
                "Strikethrough",
                "Strikethrough (⇧⌘X)",
                Act::Format(TAG_STRIKE),
            ),
            spec(
                "chevron.left.forwardslash.chevron.right",
                "Code",
                "Code (⇧⌘E)",
                Act::Format(TAG_CODE),
            ),
            spec("paintpalette", "Text Color", "Text Color", Act::ColorMenu),
        ],
        vec![
            spec(
                "checklist",
                "Checklist",
                "Checklist (⇧⌘7)",
                Act::Format(TAG_CHECKLIST),
            ),
            spec(
                "list.bullet",
                "Bulleted List",
                "Bulleted List (⇧⌘8)",
                Act::Format(TAG_BULLETED),
            ),
            spec(
                "list.number",
                "Numbered List",
                "Numbered List (⇧⌘9)",
                Act::Format(TAG_NUMBERED),
            ),
            spec(
                "text.quote",
                "Block Quote",
                "Block Quote (⌘')",
                Act::Format(TAG_QUOTE),
            ),
        ],
        vec![
            spec("photo", "Insert Image", "Insert Image…", Act::Image),
            spec(
                "tablecells",
                "Table",
                "Insert Table (⌥⌘T)",
                Act::Format(TAG_TABLE),
            ),
            spec(
                "decrease.indent",
                "Outdent",
                "Outdent (⌘[)",
                Act::Format(TAG_OUTDENT),
            ),
            spec(
                "increase.indent",
                "Indent",
                "Indent (⌘])",
                Act::Format(TAG_INDENT),
            ),
        ],
    ]
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionFormatBarTarget"]
    pub struct Target;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Target {}

    impl Target {
        // SAFETY: action-method signatures `-(void)x:(id)sender`; the sender
        // of a button action is the NSButton.
        #[unsafe(method(formatBarStyles:))]
        fn styles(&self, sender: &NSButton) {
            let items = crate::menu::style_menu_items(self.mtm());
            pop_up(self.mtm(), sender, items);
        }

        #[unsafe(method(formatBarColors:))]
        fn colors(&self, sender: &NSButton) {
            let items = crate::menu::color_menu_items(self.mtm());
            pop_up(self.mtm(), sender, items);
        }

        #[unsafe(method(insertImage:))]
        fn insert_image(&self, _sender: Option<&AnyObject>) {
            crate::delegate::with_app(crate::format_cmds::insert_image_dialog);
        }

        #[unsafe(method(toggleFormatBar:))]
        fn toggle(&self, _sender: Option<&AnyObject>) {
            let on = !is_shown();
            crate::prefs::set_bool(PREF, on);
            apply_visibility();
        }
    }
);

/// Pops `items` up under `button`. Their actions have no target, so they
/// reach the text view through the responder chain.
fn pop_up(mtm: MainThreadMarker, button: &NSButton, items: Vec<Retained<NSMenuItem>>) {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));
    for i in &items {
        menu.addItem(i);
    }
    let at = NSPoint::new(0.0, button.bounds().size.height + 2.0);
    menu.popUpMenuPositioningItem_atLocation_inView(None, at, Some(button));
}

struct Bar {
    accessory: Retained<NSTitlebarAccessoryViewController>,
    _target: Retained<Target>,
}

thread_local! {
    static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) };
    static ITEM: RefCell<Option<Retained<NSMenuItem>>> = const { RefCell::new(None) };
    static TARGET: RefCell<Option<Retained<Target>>> = const { RefCell::new(None) };
}

fn target(mtm: MainThreadMarker) -> Retained<Target> {
    TARGET.with(|t| {
        t.borrow_mut()
            .get_or_insert_with(|| {
                // SAFETY: `-[NSObject init]` on a freshly allocated instance.
                unsafe { msg_send![Target::alloc(mtm), init] }
            })
            .clone()
    })
}

fn is_shown() -> bool {
    crate::prefs::bool(PREF).unwrap_or(true)
}

/// The Format > Insert Image… item.
pub fn image_item(mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let t = target(mtm);
    // SAFETY: `Target` implements `insertImage:`; the target lives for the
    // whole process and menu items hold it weakly.
    unsafe {
        let item = NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str("Insert Image…"),
            Some(sel!(insertImage:)),
            &NSString::from_str(""),
        );
        item.setTarget(Some(&t));
        item
    }
}

/// The Format > Hide / Show Format Bar item.
pub fn toggle_item(mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let t = target(mtm);
    // SAFETY: `Target` implements `toggleFormatBar:`; menu items hold their
    // target weakly and the target lives for the whole process.
    let item = unsafe {
        let item = NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title(is_shown())),
            Some(sel!(toggleFormatBar:)),
            &NSString::from_str(""),
        );
        item.setTarget(Some(&t));
        item
    };
    ITEM.with(|i| *i.borrow_mut() = Some(item.clone()));
    item
}

fn title(shown: bool) -> &'static str {
    if shown {
        "Hide Format Bar"
    } else {
        "Show Format Bar"
    }
}

fn apply_visibility() {
    let shown = is_shown();
    BAR.with(|b| {
        if let Some(bar) = b.borrow().as_ref() {
            bar.accessory.setHidden(!shown);
        }
    });
    ITEM.with(|i| {
        if let Some(item) = i.borrow().as_ref() {
            item.setTitle(&NSString::from_str(title(shown)));
        }
    });
}

fn make_button(
    mtm: MainThreadMarker,
    s: &Spec,
    target: &Target,
    tint: &objc2_app_kit::NSColor,
    x: f64,
) -> Retained<NSButton> {
    let image = crate::titlebar::symbol(s.symbol, s.label).unwrap_or_default();
    let (action, tag): (Sel, isize) = match s.act {
        Act::Format(tag) => (sel!(applyFormat:), tag),
        Act::StyleMenu => (sel!(formatBarStyles:), 0),
        Act::ColorMenu => (sel!(formatBarColors:), 0),
        Act::Image => (sel!(insertImage:), 0),
    };
    // Plain format buttons have no target: the action goes to the text view
    // through the responder chain. Menu buttons target `Target`.
    let target_obj: Option<&AnyObject> = match s.act {
        Act::Format(_) => None,
        _ => Some(target),
    };
    // SAFETY: the target (when given) implements `action` and outlives the bar.
    let button =
        unsafe { NSButton::buttonWithImage_target_action(&image, target_obj, Some(action), mtm) };
    button.setTag(tag);
    button.setBordered(false);
    button.setImageScaling(NSImageScaling::ScaleNone);
    button.setContentTintColor(Some(tint));
    button.setToolTip(Some(&NSString::from_str(s.tooltip)));
    button.setRefusesFirstResponder(true);
    button.setFrame(NSRect::new(
        NSPoint::new(x, (BAR_HEIGHT - BUTTON) / 2.0),
        NSSize::new(BUTTON, BUTTON),
    ));
    button
}

/// Docks the bar under `window`'s title bar. Call once, after the editor
/// exists.
pub fn install(app: &AppDelegate, window: &NSWindow, theme: &Theme) {
    use objc2::MainThreadOnly as _;
    let mtm = app.mtm();
    let t = target(mtm);
    let tint = theme.text.colorWithAlphaComponent(0.6);
    let all = groups();
    let count: usize = all.iter().map(Vec::len).sum();
    let width = count as f64 * BUTTON + (all.len() - 1) as f64 * GROUP_GAP;
    let inner = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(width, BAR_HEIGHT)),
    );
    // Centred in the full-width strip AppKit gives a bottom accessory.
    inner.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewMaxXMargin,
    );
    let mut x = 0.0;
    for (g, group) in all.iter().enumerate() {
        if g > 0 {
            x += GROUP_GAP;
        }
        for s in group {
            inner.addSubview(&make_button(mtm, s, &t, &tint, x));
            x += BUTTON;
        }
    }
    let strip = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(width + 40.0, BAR_HEIGHT)),
    );
    inner.setFrameOrigin(NSPoint::new(20.0, 0.0));
    strip.addSubview(&inner);
    let accessory = NSTitlebarAccessoryViewController::new(mtm);
    accessory.setView(&strip);
    accessory.setLayoutAttribute(NSLayoutAttribute::Bottom);
    window.addTitlebarAccessoryViewController(&accessory);
    BAR.with(|b| {
        *b.borrow_mut() = Some(Bar {
            accessory,
            _target: t,
        });
    });
    apply_visibility();
}

/// `(symbol, tooltip, has image)` per button and whether the bar is
/// visible, for self-checks.
pub fn buttons_for_selftest() -> (Vec<(String, String, bool)>, bool) {
    BAR.with(|b| {
        let guard = b.borrow();
        let Some(bar) = guard.as_ref() else {
            return (Vec::new(), false);
        };
        let mut rows = Vec::new();
        let view = bar.accessory.view();
        for strip_child in view.subviews().iter() {
            for v in strip_child.subviews().iter() {
                if let Ok(button) = v.downcast::<NSButton>() {
                    rows.push((
                        button
                            .accessibilityLabel()
                            .map(|l| l.to_string())
                            .unwrap_or_default(),
                        button.toolTip().map(|t| t.to_string()).unwrap_or_default(),
                        button.image().is_some_and(|i| i.size().width > 0.0),
                    ));
                }
            }
        }
        (rows, !bar.accessory.isHidden())
    })
}
