//! Typewriter mode: keep the caret line at the vertical centre of the
//! visible area while typing and moving.
//!
//! The vertical inset that lets the first and last lines reach the centre
//! is the shell's ([`crate::editor::Editor::set_typewriter`], see
//! `layout::vertical_inset`); this module only scrolls. Scrolling animates
//! the clip view's bounds origin briefly (ease-out), so a line wrap glides
//! up one line instead of jumping.
//!
//! The caret rect comes from TextKit 2 (`enumerateTextSegmentsInRange:`),
//! in text-container coordinates; the text view's `textContainerOrigin`
//! turns it into view coordinates (the text view is flipped).

use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSScrollView, NSTextElementProvider,
    NSTextLayoutManagerSegmentOptions, NSTextLayoutManagerSegmentType, NSTextRange, NSTextView,
};
use objc2_core_foundation::CGRect;
use objc2_foundation::{NSPoint, NSRange, NSRect};
use std::cell::Cell;

/// Scroll animation length in seconds: subtle, finishes between keystrokes.
const ANIMATION_SECONDS: f64 = 0.12;
/// Ignore sub-pixel differences (no scroll, no animation).
const TOLERANCE: f64 = 0.5;

/// The clip view's bounds origin y that puts `caret_mid_y` (view
/// coordinates) at the centre of a `visible_height`-tall viewport, clamped
/// to the scrollable range of a `document_height`-tall view.
pub fn centred_origin_y(caret_mid_y: f64, visible_height: f64, document_height: f64) -> f64 {
    let max = (document_height - visible_height).max(0.0);
    (caret_mid_y - visible_height / 2.0).clamp(0.0, max).round()
}

/// The caret's line rect in text-view coordinates (`None` before layout).
pub fn caret_line_rect(text_view: &NSTextView, caret: usize) -> Option<NSRect> {
    let tlm = text_view.textLayoutManager()?;
    let content = tlm.textContentManager()?;
    let base = content.documentRange().location();
    let location = content.locationFromLocation_withOffset(&base, caret as isize)?;
    let range = NSTextRange::initWithLocation_endLocation(NSTextRange::alloc(), &location, None)?;
    let found: Cell<Option<CGRect>> = Cell::new(None);
    let block = block2::RcBlock::new(
        |_range: *mut NSTextRange, frame: CGRect, _baseline: f64, _container| -> Bool {
            found.set(Some(frame));
            Bool::NO
        },
    );
    tlm.enumerateTextSegmentsInRange_type_options_usingBlock(
        &range,
        NSTextLayoutManagerSegmentType::Selection,
        NSTextLayoutManagerSegmentOptions::RangeNotRequired,
        &block,
    );
    let frame = found.get()?;
    let origin = text_view.textContainerOrigin();
    Some(NSRect::new(
        NSPoint::new(frame.origin.x + origin.x, frame.origin.y + origin.y),
        frame.size,
    ))
}

/// Scrolls so the line holding the selection's caret end is vertically
/// centred. Returns the caret line rect it centred (for self-checks).
pub fn centre_caret(
    mtm: MainThreadMarker,
    text_view: &NSTextView,
    scroll_view: &NSScrollView,
    animate: bool,
) -> Option<NSRect> {
    // Brings the view's frame up to date (TextKit 2 sizes the text view
    // when it lays out the viewport), e.g. right after the typewriter
    // insets changed or an edit grew the text.
    if let Some(tlm) = text_view.textLayoutManager() {
        tlm.textViewportLayoutController().layoutViewport();
    }
    let selection: NSRange = text_view.selectedRange();
    let caret = selection.location + selection.length;
    let line = caret_line_rect(text_view, caret)?;
    let clip = scroll_view.contentView();
    let bounds = clip.bounds();
    let mid = line.origin.y + line.size.height / 2.0;
    let y = centred_origin_y(mid, bounds.size.height, text_view.frame().size.height);
    if (y - bounds.origin.y).abs() < TOLERANCE {
        return Some(line);
    }
    let target = NSPoint::new(bounds.origin.x, y);
    if animate {
        NSAnimationContext::beginGrouping();
        let context = NSAnimationContext::currentContext();
        context.setDuration(ANIMATION_SECONDS);
        animator(mtm, &clip).setBoundsOrigin(target);
        NSAnimationContext::endGrouping();
    } else {
        clip.setBoundsOrigin(target);
    }
    scroll_view.reflectScrolledClipView(&clip);
    Some(line)
}

/// `[clip animator]`: property changes through it animate.
fn animator(
    _mtm: MainThreadMarker,
    clip: &objc2_app_kit::NSClipView,
) -> Retained<objc2_app_kit::NSClipView> {
    clip.animator()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centres_and_clamps() {
        // Caret line centred in a 600 pt viewport of a 5000 pt document.
        assert_eq!(centred_origin_y(1000.0, 600.0, 5000.0), 700.0);
        // Near the top / bottom the origin is clamped to the scroll range.
        assert_eq!(centred_origin_y(100.0, 600.0, 5000.0), 0.0);
        assert_eq!(centred_origin_y(4900.0, 600.0, 5000.0), 4400.0);
        // Short document: no scrolling.
        assert_eq!(centred_origin_y(200.0, 600.0, 400.0), 0.0);
    }
}
