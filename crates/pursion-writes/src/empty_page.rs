//! The calm page shown when no note is open (an empty library, or the open
//! note was moved to the Trash): the page colour, one quiet line and a
//! "New Note ⌘N" button, instead of an editable untitled document that
//! would float outside the library. It covers the editor (a subview of its
//! scroll view, above the text) and the text view is not editable while it
//! shows; loading any document hides it again.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::{sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSButton, NSScrollView, NSTextAlignment, NSTextField, NSView,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

use crate::delegate::AppDelegate;
use crate::palette::{styled, BoxKind, BoxView, Faces};
use crate::theme::Theme;

const LINE_HEIGHT: f64 = 26.0;
const WIDTH: f64 = 360.0;

struct Page {
    host: Retained<NSScrollView>,
    view: Retained<BoxView>,
    button: Retained<NSButton>,
}

thread_local! {
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

/// Creates the (hidden) page over the editor. Call once.
pub fn install(mtm: MainThreadMarker, host: &NSScrollView, theme: &Theme, font_size: f64) {
    let bounds = host.bounds();
    let bg = theme.background.clone();
    let view = BoxView::new(mtm, bounds, BoxKind::RightEdge, bg.clone(), bg.clone(), bg);
    view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    view.setHidden(true);

    let faces = Faces::new(font_size);
    let dim = theme.text.colorWithAlphaComponent(0.55);
    // A centred group (two lines), kept centred by flexible margins.
    let group_height = LINE_HEIGHT * 2.0 + 8.0;
    let group = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(
            NSPoint::new(
                ((bounds.size.width - WIDTH) / 2.0).max(0.0),
                ((bounds.size.height - group_height) / 2.0).max(0.0),
            ),
            NSSize::new(WIDTH, group_height),
        ),
    );
    group.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewMinXMargin
            | NSAutoresizingMaskOptions::ViewMaxXMargin
            | NSAutoresizingMaskOptions::ViewMinYMargin
            | NSAutoresizingMaskOptions::ViewMaxYMargin,
    );

    let label = NSTextField::labelWithString(&NSString::from_str("No note is open."), mtm);
    label.setFont(Some(&faces.regular));
    label.setTextColor(Some(&dim));
    label.setAlignment(NSTextAlignment::Center);
    label.setFrame(NSRect::new(
        NSPoint::new(0.0, LINE_HEIGHT + 8.0),
        NSSize::new(WIDTH, LINE_HEIGHT),
    ));
    group.addSubview(&label);

    // SAFETY: `newNote:` is implemented by the library controller, which
    // lives for the whole process.
    let button = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str("New Note"),
            Some(&*crate::library::controller(mtm)),
            Some(sel!(newNote:)),
            mtm,
        )
    };
    button.setBordered(false);
    // "New Note" in the ink colour, the shortcut greyed like Markdown syntax.
    let title = styled(
        "New Note  ⌘N",
        &faces,
        &theme.syntax,
        &theme.text,
        &[(0, "New Note".encode_utf16().count())],
    );
    button.setAttributedTitle(&title);
    button.setToolTip(Some(&NSString::from_str("New Note (⌘N)")));
    // The attributed title is left-aligned: size the button to it and
    // centre the button instead.
    button.sizeToFit();
    let width = button.frame().size.width.min(WIDTH);
    button.setFrame(NSRect::new(
        NSPoint::new(((WIDTH - width) / 2.0).round(), 0.0),
        NSSize::new(width, LINE_HEIGHT),
    ));
    group.addSubview(&button);
    view.addSubview(&group);
    host.addSubview(&view);
    PAGE.with(|p| {
        *p.borrow_mut() = Some(Page {
            host: objc2::Message::retain(host),
            view,
            button,
        })
    });
}

/// Covers the editor; focus goes to the sidebar when it is showing.
pub fn show(app: &AppDelegate) {
    let shown = PAGE.with(|p| {
        p.borrow().as_ref().map(|page| {
            page.view.setFrame(page.host.bounds());
            page.view.setHidden(false);
        })
    });
    if shown.is_none() {
        return;
    }
    if let (Some(editor), Some(window)) = (app.editor(), app.window()) {
        editor.text_view.setEditable(false);
        let list = crate::library::chrome()
            .filter(|_| crate::library::sidebar_visible())
            .map(|c| c.list.clone());
        match list {
            Some(list) => window.makeFirstResponder(Some(&list)),
            None => window.makeFirstResponder(None),
        };
    }
}

/// Uncovers the editor (a document is being loaded).
pub fn hide(app: &AppDelegate) {
    let was_shown = PAGE.with(|p| {
        p.borrow().as_ref().is_some_and(|page| {
            let shown = !page.view.isHidden();
            page.view.setHidden(true);
            shown
        })
    });
    if was_shown {
        if let Some(editor) = app.editor() {
            editor.text_view.setEditable(true);
        }
    }
}

pub fn is_shown() -> bool {
    PAGE.with(|p| {
        p.borrow()
            .as_ref()
            .is_some_and(|page| !page.view.isHidden())
    })
}

/// The button's title, for self-checks.
pub fn button_title() -> Option<String> {
    PAGE.with(|p| {
        p.borrow()
            .as_ref()
            .map(|page| page.button.attributedTitle().string().to_string())
    })
}
