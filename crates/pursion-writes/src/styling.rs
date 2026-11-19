//! Turns a [`Restyle`] from `pursion-style` into `NSTextStorage` attributes.
//!
//! The highlighter says what a range is; this module decides how it looks,
//! using the design tokens: one font family and size, weight/slant as the
//! only typographic variation, Markdown syntax greyed, heading and list
//! markers hung in the gutter (see [`crate::layout`]).
//!
//! Applying a restyle: reset `restyle.range` (whole lines) to the body
//! attributes, then apply each span in order. Spans are sorted outer-first,
//! so a nested span (e.g. `Emphasis` inside `Heading`) combines with what
//! the outer one set.

use std::cell::RefCell;
use std::collections::HashMap;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, Message};
use objc2_app_kit::{
    NSColor, NSFont, NSFontAttributeName, NSFontManager, NSFontTraitMask,
    NSForegroundColorAttributeName, NSParagraphStyle, NSParagraphStyleAttributeName,
    NSStrikethroughStyleAttributeName, NSTextStorage, NSUnderlineStyle,
};
use objc2_foundation::{NSAttributedStringKey, NSDictionary, NSNumber, NSRange, NSString};
use pursion_core::text::{utf16_range_to_bytes, Utf16Range};
use pursion_style::{Restyle, SpanKind};

use crate::layout::{heading_marker, TextLayout};
use crate::theme::Theme;

pub type Attributes = NSDictionary<NSAttributedStringKey, AnyObject>;

/// Index into [`Styler::fonts`]: bit 0 = bold, bit 1 = italic.
const BOLD: usize = 1;
const ITALIC: usize = 2;

pub struct Styler {
    /// Body font + body paragraph style + text colour.
    body: Retained<Attributes>,
    /// Regular, bold, italic, bold italic faces of the body family.
    fonts: [Retained<NSFont>; 4],
    syntax: Retained<NSColor>,
    strike: Retained<NSNumber>,
    /// Hanging paragraph styles for non-canonical markers (`- `, `12. `,
    /// `  ## `), keyed by the marker text. Markers repeat, so this stays small.
    hanging: RefCell<HashMap<String, Retained<NSParagraphStyle>>>,
}

impl Styler {
    pub fn new(mtm: MainThreadMarker, font: &NSFont, layout: &TextLayout, theme: &Theme) -> Self {
        let manager = NSFontManager::sharedFontManager(mtm);
        let bold = face(&manager, font, "Bold", NSFontTraitMask::BoldFontMask);
        let italic = face(&manager, font, "Italic", NSFontTraitMask::ItalicFontMask);
        let bold_italic = face(
            &manager,
            font,
            "BoldItalic",
            NSFontTraitMask::BoldFontMask | NSFontTraitMask::ItalicFontMask,
        );
        Self {
            body: body_attributes(font, layout.body_paragraph_style(), theme),
            fonts: [font.retain(), bold, italic, bold_italic],
            syntax: theme.syntax.clone(),
            strike: NSNumber::new_isize(NSUnderlineStyle::Single.0),
            hanging: RefCell::new(HashMap::new()),
        }
    }

    /// Body attributes, also used as the text view's typing attributes.
    pub fn body_attributes(&self) -> &Attributes {
        &self.body
    }

    /// Applies `restyle` to `storage`, whose string must equal `text`.
    /// Attribute-only: never changes characters.
    pub fn apply(
        &self,
        storage: &NSTextStorage,
        text: &str,
        restyle: &Restyle,
        layout: &TextLayout,
    ) {
        let string = storage.string();
        let total = string.length();
        let clamp = |r: Utf16Range| {
            let start = r.start.min(total);
            NSRange::new(start, r.end.min(total) - start)
        };
        // SAFETY: `body` maps attribute keys to correctly typed values.
        unsafe { storage.setAttributes_range(Some(&self.body), clamp(restyle.range)) };

        for span in &restyle.spans {
            let range = clamp(span.range);
            if range.length == 0 {
                continue;
            }
            match span.kind {
                SpanKind::Syntax | SpanKind::LinkUrl | SpanKind::HorizontalRule => {
                    self.grey(storage, range);
                }
                SpanKind::HeadingMarker { level } => {
                    self.grey(storage, range);
                    let marker = marker_text(text, span.range);
                    let paragraph = string.paragraphRangeForRange(range);
                    if marker == heading_marker(level) {
                        set_paragraph(storage, layout.heading_paragraph_style(level), paragraph);
                    } else {
                        let style = self.hanging_style(marker, layout);
                        set_paragraph(storage, &style, paragraph);
                    }
                }
                SpanKind::ListMarker => {
                    self.grey(storage, range);
                    let paragraph = string.paragraphRangeForRange(range);
                    // Only top-level markers hang; indented (nested) ones
                    // keep their indentation inside the column.
                    if paragraph.location == range.location {
                        let style = self.hanging_style(marker_text(text, span.range), layout);
                        set_paragraph(storage, &style, paragraph);
                    }
                }
                SpanKind::Heading { .. } | SpanKind::Strong => {
                    self.add_font_trait(storage, range, BOLD);
                }
                SpanKind::Emphasis => self.add_font_trait(storage, range, ITALIC),
                SpanKind::Strikethrough => {
                    // SAFETY: AppKit-exported key; the value is an NSNumber
                    // holding an NSUnderlineStyle, as documented.
                    unsafe {
                        storage.addAttribute_value_range(
                            NSStrikethroughStyleAttributeName,
                            &self.strike,
                            range,
                        );
                    }
                }
                // Same font, same colour: the greyed delimiters around them
                // are what sets these apart (design token: no code/quote
                // background).
                SpanKind::InlineCode
                | SpanKind::CodeBlock
                | SpanKind::BlockQuote
                | SpanKind::LinkText => {}
            }
        }
    }

    fn grey(&self, storage: &NSTextStorage, range: NSRange) {
        // SAFETY: AppKit-exported key mapped to an NSColor.
        unsafe {
            storage.addAttribute_value_range(NSForegroundColorAttributeName, &self.syntax, range);
        }
    }

    /// ORs `trait_bit` into the font of every attribute run in `range`, so
    /// nested spans combine (bold heading + emphasis = bold italic).
    fn add_font_trait(&self, storage: &NSTextStorage, range: NSRange, trait_bit: usize) {
        let end = range.location + range.length;
        let mut at = range.location;
        while at < end {
            let mut run = NSRange::new(at, 0);
            // SAFETY: `at` < length (callers clamp ranges); `run` is a valid
            // out-pointer. The key is an AppKit-exported constant.
            let current = unsafe {
                storage.attribute_atIndex_effectiveRange(NSFontAttributeName, at, &mut run)
            };
            let run_end = (run.location + run.length).clamp(at + 1, end);
            let index = self.font_index(current.as_deref()) | trait_bit;
            // SAFETY: AppKit-exported key mapped to an NSFont.
            unsafe {
                storage.addAttribute_value_range(
                    NSFontAttributeName,
                    &self.fonts[index],
                    NSRange::new(at, run_end - at),
                );
            }
            at = run_end;
        }
    }

    /// For self-checks: is `color` the syntax colour object we apply?
    pub fn is_syntax_colour(&self, color: Option<&AnyObject>) -> bool {
        color.is_some_and(|c| std::ptr::eq(c, (&*self.syntax as &NSColor).as_ref()))
    }

    /// For self-checks: is `font` one of our bold faces?
    pub fn is_bold(&self, font: Option<&AnyObject>) -> bool {
        self.font_index(font) & BOLD != 0
    }

    /// Which of our four faces `font` is (unknown fonts count as regular).
    fn font_index(&self, font: Option<&AnyObject>) -> usize {
        let Some(font) = font else { return 0 };
        self.fonts
            .iter()
            .position(|f| std::ptr::eq(font, (&**f as &NSFont).as_ref()))
            .unwrap_or(0)
    }

    fn hanging_style(&self, marker: &str, layout: &TextLayout) -> Retained<NSParagraphStyle> {
        let mut cache = self.hanging.borrow_mut();
        cache
            .entry(marker.to_owned())
            .or_insert_with(|| layout.hanging_paragraph_style(marker, &self.fonts[0]))
            .clone()
    }
}

pub fn body_attributes(
    font: &NSFont,
    paragraph: &NSParagraphStyle,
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

/// The `style` face of `font`'s family. Faces named `<Family>-Regular`
/// (the bundled fonts) are looked up as `<Family>-<style>` first, because
/// `NSFontManager` does not find iA Writer Quattro S Bold by trait.
fn face(
    manager: &NSFontManager,
    font: &NSFont,
    style: &str,
    traits: NSFontTraitMask,
) -> Retained<NSFont> {
    let name = font.fontName().to_string();
    let by_name = name.strip_suffix("-Regular").and_then(|family| {
        NSFont::fontWithName_size(
            &NSString::from_str(&format!("{family}-{style}")),
            font.pointSize(),
        )
    });
    by_name.unwrap_or_else(|| manager.convertFont_toHaveTrait(font, traits))
}

fn set_paragraph(storage: &NSTextStorage, style: &NSParagraphStyle, paragraph: NSRange) {
    // SAFETY: AppKit-exported key mapped to an NSParagraphStyle.
    unsafe {
        storage.addAttribute_value_range(NSParagraphStyleAttributeName, style, paragraph);
    }
}

/// The source text of a marker span (empty if the range is stale).
fn marker_text(text: &str, range: Utf16Range) -> &str {
    utf16_range_to_bytes(text, range)
        .ok()
        .and_then(|bytes| text.get(bytes))
        .unwrap_or("")
}
