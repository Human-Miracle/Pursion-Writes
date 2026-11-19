//! The writing surface: an overlay-scroller `NSScrollView` hosting a
//! TextKit 2 `NSTextView`, configured per the design tokens.
//!
//! TextKit 2 note: never call `-[NSTextView layoutManager]` on this view.
//! Doing so silently and permanently switches it to TextKit 1
//! compatibility mode. Use `textLayoutManager` / `textContentStorage`.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackgroundColorAttributeName, NSBorderType, NSFont,
    NSFontAttributeName, NSForegroundColorAttributeName, NSMutableParagraphStyle,
    NSParagraphStyleAttributeName, NSScrollView, NSScrollerStyle, NSStringDrawing, NSTextView,
};
use objc2_foundation::{
    NSAttributedString, NSAttributedStringKey, NSDictionary, NSPoint, NSRect, NSSize, NSString,
};

use crate::theme::Theme;

/// Characters per line (design token).
const MEASURE_CHARS: f64 = 64.0;
/// Line height as a multiple of the font's natural line height.
const LINE_HEIGHT_MULTIPLE: f64 = 1.5;
/// Minimum side margin; also leaves room for hanging `#` markers.
const MIN_SIDE_MARGIN: f64 = 32.0;
/// Top/bottom breathing room inside the text view.
const VERTICAL_INSET: f64 = 48.0;
/// `FLT_MAX`, the conventional "unbounded" text container height.
const UNBOUNDED: f64 = f32::MAX as f64;

type Attributes = NSDictionary<NSAttributedStringKey, AnyObject>;

pub struct Editor {
    pub scroll_view: Retained<NSScrollView>,
    pub text_view: Retained<NSTextView>,
    /// Width of the text column in points (64 x advance of `0`).
    measure: f64,
}

impl Editor {
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        font: &NSFont,
        theme: &Theme,
        text: &str,
    ) -> Self {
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
        let content = scroll_view.contentSize();

        // Explicit TextKit 2 (macOS 12+). `initWithFrame:` is also TK2 on
        // macOS 13+, but being explicit documents intent.
        let text_view = NSTextView::initUsingTextLayoutManager(NSTextView::alloc(mtm), true);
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
            container.setContainerSize(NSSize::new(content.width, UNBOUNDED));
            container.setWidthTracksTextView(true);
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
        let paragraph = NSMutableParagraphStyle::new();
        paragraph.setLineHeightMultiple(LINE_HEIGHT_MULTIPLE);
        let attributes = body_attributes(font, &paragraph, theme);
        text_view.setFont(Some(font));
        text_view.setTextColor(Some(&theme.text));
        text_view.setBackgroundColor(&theme.background);
        text_view.setDrawsBackground(true);
        text_view.setInsertionPointColor(Some(&theme.caret));
        text_view.setDefaultParagraphStyle(Some(&paragraph));
        set_typing_attributes(&text_view, &attributes);
        set_selection_background(&text_view, theme);
        set_text(&text_view, text, &attributes);

        scroll_view.setDocumentView(Some(&text_view));

        let editor = Self {
            scroll_view,
            text_view,
            measure: measure_width(font),
        };
        editor.update_insets();
        editor
    }

    /// True when the view runs on TextKit 2 (no TextKit 1 fallback).
    pub fn is_textkit2(&self) -> bool {
        self.text_view.textLayoutManager().is_some()
    }

    /// Re-centres the 64-character column. Call whenever the scroll view's
    /// width changes (window resize, full screen, sidebar toggle).
    pub fn update_insets(&self) {
        let width = self.scroll_view.contentSize().width;
        let side = ((width - self.measure) / 2.0).max(MIN_SIDE_MARGIN).floor();
        let inset = NSSize::new(side, VERTICAL_INSET);
        if self.text_view.textContainerInset() != inset {
            self.text_view.setTextContainerInset(inset);
        }
    }
}

/// 64 x the advance of `0` in `font`.
fn measure_width(font: &NSFont) -> f64 {
    // SAFETY: AppKit-exported constant attribute key.
    let key = unsafe { NSFontAttributeName };
    let attrs: Retained<Attributes> = NSDictionary::from_slices(&[key], &[font as &AnyObject]);
    // SAFETY: `attrs` maps an NSAttributedStringKey to an NSFont, as required.
    let zero = unsafe { NSString::from_str("0").sizeWithAttributes(Some(&attrs)) };
    (zero.width * MEASURE_CHARS).ceil()
}

fn body_attributes(
    font: &NSFont,
    paragraph: &NSMutableParagraphStyle,
    theme: &Theme,
) -> Retained<Attributes> {
    // SAFETY: AppKit-exported constant attribute keys.
    let keys = unsafe {
        [
            NSFontAttributeName,
            NSParagraphStyleAttributeName,
            NSForegroundColorAttributeName,
        ]
    };
    let values: [&AnyObject; 3] = [font, paragraph, &theme.text];
    NSDictionary::from_slices(&keys, &values)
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

/// Replaces the whole text with `text` in body attributes, without
/// registering an undo action.
fn set_text(text_view: &NSTextView, text: &str, attributes: &Attributes) {
    let string = NSString::from_str(text);
    // SAFETY: `attributes` holds attribute keys with correctly typed values.
    let attributed = unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &string,
            Some(attributes),
        )
    };
    // SAFETY: plain getter; under TextKit 2 this is the content storage's
    // backing store, which is the supported way to edit text in bulk.
    match unsafe { text_view.textStorage() } {
        Some(storage) => storage.setAttributedString(&attributed),
        None => text_view.setString(&string),
    }
}
