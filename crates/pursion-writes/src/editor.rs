//! The writing surface: an overlay-scroller `NSScrollView` hosting a
//! TextKit 2 `PursionTextView`, configured per the design tokens.
//!
//! Geometry (measure, hanging-marker gutter, typewriter insets) lives in
//! [`crate::layout`]; see its module docs for the container layout.
//!
//! TextKit 2 note: never call `-[NSTextView layoutManager]` on this view.
//! Doing so silently and permanently switches it to TextKit 1
//! compatibility mode. Use `textLayoutManager` / `textContentStorage`.

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackgroundColorAttributeName, NSBorderType, NSClipView, NSFont,
    NSScrollView, NSScrollerStyle, NSTextInputClient, NSTextStorage, NSTextView,
};
use objc2_foundation::{
    NSAttributedString, NSDictionary, NSPoint, NSRange, NSRect, NSSize, NSString,
};

use crate::fontsize::Slots;
use crate::layout::TextLayout;
use crate::styling::{body_attributes, Attributes};
use crate::text_view::PursionTextView;
use crate::theme::Theme;

/// `FLT_MAX`, the conventional "unbounded" text container height.
const UNBOUNDED: f64 = f32::MAX as f64;

pub struct Editor {
    pub scroll_view: Retained<NSScrollView>,
    pub text_view: Retained<PursionTextView>,
    /// Measure, gutter, line height and the shared paragraph styles, one
    /// per font size (see [`crate::fontsize`]).
    layout: Slots<TextLayout>,
    /// Typewriter mode: caret line kept at 50% of the visible height.
    typewriter: Cell<bool>,
}

impl Editor {
    pub fn new(mtm: MainThreadMarker, frame: NSRect, font: &NSFont, theme: &Theme) -> Self {
        let scroll_view = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
        scroll_view.setHasVerticalScroller(true);
        scroll_view.setHasHorizontalScroller(false);
        scroll_view.setAutohidesScrollers(true);
        scroll_view.setScrollerStyle(NSScrollerStyle::Overlay);
        scroll_view.setBorderType(NSBorderType::NoBorder);
        scroll_view.setDrawsBackground(false);
        scroll_view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        // The app delegate re-applies the insets on this view's frame changes.
        scroll_view
            .contentView()
            .setPostsFrameChangedNotifications(true);
        let content = scroll_view.contentSize();
        let layout = Slots::new(font.pointSize(), TextLayout::new(font));
        let layout_now = layout.current();

        // Explicit TextKit 2 (macOS 12+). `initWithFrame:` is also TK2 on
        // macOS 13+, but being explicit documents intent.
        let text_view = PursionTextView::new_textkit2(mtm);
        if text_view.textLayoutManager().is_none() {
            eprintln!("editor: TextKit 2 unavailable, running on TextKit 1");
        }
        text_view.setFrame(NSRect::new(NSPoint::ZERO, content));
        text_view.setMinSize(NSSize::new(0.0, content.height));
        text_view.setMaxSize(NSSize::new(UNBOUNDED, UNBOUNDED));
        text_view.setVerticallyResizable(true);
        text_view.setHorizontallyResizable(false);
        text_view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        // SAFETY: plain getter; the container is owned by the text view.
        if let Some(container) = unsafe { text_view.textContainer() } {
            // Fixed width (measure + gutter), maintained by `update_insets`;
            // tracking the view would make the column as wide as the window.
            container.setWidthTracksTextView(false);
            container.setContainerSize(NSSize::new(
                layout_now.column(content.width).container_width,
                UNBOUNDED,
            ));
            // Measure is exact: no extra padding inside the column.
            container.setLineFragmentPadding(0.0);
        }

        // Behaviour.
        text_view.setRichText(false);
        text_view.setImportsGraphics(false);
        text_view.setAllowsUndo(true);
        text_view.setAutomaticQuoteSubstitutionEnabled(false);
        text_view.setAutomaticDashSubstitutionEnabled(false);
        text_view.setContinuousSpellCheckingEnabled(true);
        text_view.setUsesFindBar(true);

        // Look.
        let paragraph = layout_now.body_paragraph_style();
        let attributes = body_attributes(font, paragraph, theme);
        text_view.setFont(Some(font));
        text_view.setTextColor(Some(&theme.text));
        text_view.setBackgroundColor(&theme.background);
        text_view.setDrawsBackground(true);
        text_view.setInsertionPointColor(Some(&theme.caret));
        text_view.setDefaultParagraphStyle(Some(paragraph));
        set_typing_attributes(&text_view, &attributes);
        set_selection_background(&text_view, theme);

        scroll_view.setDocumentView(Some(&text_view));

        let editor = Self {
            scroll_view,
            text_view,
            layout,
            typewriter: Cell::new(false),
        };
        editor.refresh_insets();
        editor
    }

    /// True when the view runs on TextKit 2 (no TextKit 1 fallback).
    pub fn is_textkit2(&self) -> bool {
        self.text_view.textLayoutManager().is_some()
    }

    /// The text storage (TextKit 2 content storage's backing store).
    pub fn storage(&self) -> Option<Retained<NSTextStorage>> {
        // SAFETY: plain getter; the storage is owned by the text view.
        unsafe { self.text_view.textStorage() }
    }

    /// Discards any marked (input method) text, replaces the whole text
    /// with `text` in body attributes, lets
    /// `restyle` add styling in the same editing batch, clears undo (the
    /// old actions refer to text that no longer exists) and clamps the
    /// selection to the new text.
    pub fn replace_all(
        &self,
        text: &str,
        attributes: &Attributes,
        restyle: impl FnOnce(&NSTextStorage),
    ) {
        // An input method composition in progress belongs to the old text:
        // drop it, or it would commit into the new one.
        if self.text_view.hasMarkedText() {
            if let Some(context) = self.text_view.inputContext() {
                context.discardMarkedText();
            }
            self.text_view.unmarkText();
        }
        let selection = self.text_view.selectedRange();
        match self.storage() {
            Some(storage) => {
                storage.beginEditing();
                storage.setAttributedString(&attributed(text, attributes));
                restyle(&storage);
                storage.endEditing();
            }
            None => self.text_view.setString(&NSString::from_str(text)),
        }
        set_typing_attributes(&self.text_view, attributes);
        if let Some(undo) = self.text_view.undoManager() {
            undo.removeAllActions();
        }
        let len = self.text_view.string().length();
        self.text_view
            .setSelectedRange(NSRange::new(selection.location.min(len), 0));
    }

    /// Measure, gutter and paragraph styles, for applying `StyleSpan`s
    /// (e.g. `editor.layout().heading_paragraph_style(level)`).
    pub fn layout(&self) -> &TextLayout {
        self.layout.current()
    }

    /// Switches to the layout for `font`'s size (building it on first use)
    /// and re-applies everything that depends on it: default paragraph
    /// style, container width and insets. The caller restyles the text and
    /// sets the typing attributes ([`Editor::set_body_attributes`]).
    pub fn set_font(&self, font: &NSFont) {
        self.layout
            .select(font.pointSize(), || TextLayout::new(font));
        self.text_view
            .setDefaultParagraphStyle(Some(self.layout().body_paragraph_style()));
        self.refresh_insets();
    }

    /// Typing attributes for new text (the body font, style and colour).
    pub fn set_body_attributes(&self, attributes: &Attributes) {
        set_typing_attributes(&self.text_view, attributes);
    }

    /// The scroll view's clip view; its frame-change notifications drive
    /// [`Editor::refresh_insets`].
    pub fn clip_view(&self) -> Retained<NSClipView> {
        self.scroll_view.contentView()
    }

    #[allow(dead_code)] // Read by the typewriter-scroll integration.
    pub fn typewriter(&self) -> bool {
        self.typewriter.get()
    }

    /// Turns typewriter mode on/off and re-applies the insets.
    #[allow(dead_code)] // Wired to a menu item by the integration.
    pub fn set_typewriter(&self, on: bool) {
        self.typewriter.set(on);
        self.refresh_insets();
    }

    /// [`Editor::update_insets`] with the current typewriter flag.
    pub fn refresh_insets(&self) {
        self.update_insets(self.typewriter.get());
    }

    /// Re-centres the body column (gutter to its left) and sets the
    /// vertical inset. With `typewriter` the vertical inset is half the
    /// visible height minus half a line, so the first and last lines can
    /// scroll to 50%. Call whenever the clip view's size changes (window
    /// resize, full screen, sidebar toggle); only changed values are set.
    pub fn update_insets(&self, typewriter: bool) {
        let visible = self.scroll_view.contentSize();
        let column = self.layout().column(visible.width);
        // SAFETY: plain getter; the container is owned by the text view.
        if let Some(container) = unsafe { self.text_view.textContainer() } {
            if container.size().width != column.container_width {
                container.setContainerSize(NSSize::new(column.container_width, UNBOUNDED));
            }
        }
        let inset = NSSize::new(
            column.inset_x,
            self.layout().vertical_inset(visible.height, typewriter),
        );
        if self.text_view.textContainerInset() != inset {
            self.text_view.setTextContainerInset(inset);
        }
    }
}

fn set_typing_attributes(text_view: &NSTextView, attributes: &Attributes) {
    // SAFETY: keys are attribute names with values of the documented types
    // (NSFont, NSParagraphStyle, NSColor).
    unsafe { text_view.setTypingAttributes(attributes) };
}

fn set_selection_background(text_view: &NSTextView, theme: &Theme) {
    // SAFETY: AppKit-exported constant attribute key.
    let key = unsafe { NSBackgroundColorAttributeName };
    let attrs: Retained<Attributes> =
        NSDictionary::from_slices(&[key], &[&*theme.selection as &AnyObject]);
    // SAFETY: background colour key maps to an NSColor, as documented.
    unsafe { text_view.setSelectedTextAttributes(&attrs) };
}

/// `text` as an attributed string in `attributes`.
fn attributed(text: &str, attributes: &Attributes) -> Retained<NSAttributedString> {
    // SAFETY: `attributes` holds attribute keys with correctly typed values.
    unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(text),
            Some(attributes),
        )
    }
}
