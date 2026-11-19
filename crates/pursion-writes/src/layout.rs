//! Column geometry and paragraph styles: the 64-character measure, the
//! hanging-marker gutter and the typewriter-mode insets.
//!
//! AppKit cannot draw text left of a paragraph's container edge (a negative
//! `firstLineHeadIndent` is clamped to 0), so heading `#` marks cannot hang
//! "outside" the column. Instead the text container is widened by a
//! **gutter** on the left:
//!
//! ```text
//!  | inset_x |<-- gutter -->|<------------- measure ------------->|
//!  |         |###### Title  |                                     |
//!  |         |      Body text starts here, at headIndent = gutter |
//!  |         |<- container width = measure + gutter ------------->|
//! ```
//!
//! * gutter = width of `"###### "` in the body font,
//! * container width = measure + gutter (fixed, not tracking the view),
//! * `textContainerInset.width` = side − gutter, where side is the centred
//!   margin left of the body text (side ≥ gutter + [`MIN_OUTER_MARGIN`]),
//! * body paragraphs: `headIndent = firstLineHeadIndent = gutter`,
//! * a heading of level N: `firstLineHeadIndent = gutter − width("#"×N + " ")`
//!   and `headIndent = gutter`, so the marker sits in the gutter and the
//!   heading text starts exactly where body text does.
//!
//! The pure geometry lives in plain functions so it can be unit-tested.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSFont, NSFontAttributeName, NSMutableParagraphStyle, NSParagraphStyle, NSStringDrawing,
};
use objc2_foundation::{NSAttributedStringKey, NSDictionary, NSString};

/// Characters per line (design token).
pub const MEASURE_CHARS: f64 = 64.0;
/// Line height as a multiple of the font's natural line height.
pub const LINE_HEIGHT_MULTIPLE: f64 = 1.5;
/// The widest heading marker; its width defines the gutter.
pub const GUTTER_SAMPLE: &str = "###### ";
/// Minimum space between the window edge and the gutter (left), and
/// between the column and the window edge (right).
pub const MIN_OUTER_MARGIN: f64 = 24.0;
/// Top/bottom breathing room when typewriter mode is off.
pub const VERTICAL_INSET: f64 = 48.0;
/// Narrowest text column we lay out, so tiny windows never get a zero or
/// negative container width.
const MIN_COLUMN: f64 = 80.0;

/// Where the text container sits inside the text view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Column {
    /// `textContainerInset.width` (applied on both sides by AppKit; only the
    /// left value matters because the container width is fixed).
    pub inset_x: f64,
    /// `NSTextContainer` width = body column + gutter.
    pub container_width: f64,
}

/// Centres a `measure`-wide body column in `content_width`, reserving
/// `gutter` points left of it for hanging markers. The column shrinks when
/// the view is too narrow to keep `gutter + MIN_OUTER_MARGIN` on each side.
pub fn column_geometry(content_width: f64, measure: f64, gutter: f64) -> Column {
    let min_side = gutter + MIN_OUTER_MARGIN;
    let side = ((content_width - measure) / 2.0).floor().max(min_side);
    let column = measure.min(content_width - 2.0 * side).max(MIN_COLUMN);
    Column {
        inset_x: side - gutter,
        container_width: (column + gutter).ceil(),
    }
}

/// `textContainerInset.height`. In typewriter mode the first and last
/// lines can scroll to the vertical centre: `visible/2 − line/2`.
pub fn vertical_inset(visible_height: f64, line_height: f64, typewriter: bool) -> f64 {
    if typewriter {
        ((visible_height - line_height) / 2.0).max(0.0).floor()
    } else {
        VERTICAL_INSET
    }
}

/// `firstLineHeadIndent` for a paragraph whose first `marker_width` points
/// (a heading or list marker) should hang in the gutter. Never negative:
/// a marker wider than the gutter starts at the container edge instead.
pub fn hanging_first_line_indent(gutter: f64, marker_width: f64) -> f64 {
    (gutter - marker_width).max(0.0)
}

/// The heading marker for `level` (clamped to 1..=6): `"#"×N + " "`.
pub fn heading_marker(level: u8) -> String {
    let level = usize::from(level.clamp(1, 6));
    let mut marker = "#".repeat(level);
    marker.push(' ');
    marker
}

/// Rendered width of `text` in `font` (no kerning across the boundary).
pub fn text_width(text: &str, font: &NSFont) -> f64 {
    // SAFETY: AppKit-exported constant attribute key.
    let key = unsafe { NSFontAttributeName };
    let attrs: Retained<NSDictionary<NSAttributedStringKey, AnyObject>> =
        NSDictionary::from_slices(&[key], &[font as &AnyObject]);
    // SAFETY: `attrs` maps an NSAttributedStringKey to an NSFont, as required.
    unsafe { NSString::from_str(text).sizeWithAttributes(Some(&attrs)) }.width
}

/// Font-dependent text metrics plus the shared paragraph styles. Rebuild
/// it when the body font or size changes (⌘+ / ⌘−).
pub struct TextLayout {
    /// Point size of the body font this layout was measured with.
    pub font_size: f64,
    /// Body column width: 64 × advance of `0`.
    pub measure: f64,
    /// Reserved space left of the body column for hanging markers.
    pub gutter: f64,
    /// Height of one laid-out line (natural line height × 1.5).
    pub line_height: f64,
    body: Retained<NSParagraphStyle>,
    #[allow(dead_code)] // Read by the style integration (Phase 1).
    headings: [Retained<NSParagraphStyle>; 6],
}

impl TextLayout {
    /// Measures `body_font` (the regular face that also draws the greyed
    /// markers) and builds the body and heading paragraph styles.
    pub fn new(body_font: &NSFont) -> Self {
        let measure = (text_width("0", body_font) * MEASURE_CHARS).ceil();
        let gutter = text_width(GUTTER_SAMPLE, body_font).ceil();
        let natural = body_font.ascender() - body_font.descender() + body_font.leading();
        let headings = [1u8, 2, 3, 4, 5, 6].map(|level| {
            let marker = text_width(&heading_marker(level), body_font);
            paragraph_style(hanging_first_line_indent(gutter, marker), gutter)
        });
        Self {
            font_size: body_font.pointSize(),
            measure,
            gutter,
            line_height: (natural * LINE_HEIGHT_MULTIPLE).ceil(),
            body: paragraph_style(gutter, gutter),
            headings,
        }
    }

    /// Paragraph style for ordinary text: both indents = gutter.
    pub fn body_paragraph_style(&self) -> &NSParagraphStyle {
        &self.body
    }

    /// Paragraph style for an ATX heading of `level` (clamped to 1..=6)
    /// whose marker is exactly `"#"×N + " "` in the body font. Apply it to
    /// the whole heading paragraph (marker included).
    #[allow(dead_code)] // Called by the style integration (Phase 1).
    pub fn heading_paragraph_style(&self, level: u8) -> &NSParagraphStyle {
        let index = usize::from(level.clamp(1, 6)) - 1;
        &self.headings[index]
    }

    /// Paragraph style hanging an arbitrary marker (`"##  "`, `"- "`,
    /// `"12. "`) drawn in `marker_font` into the gutter. Use it when the
    /// marker is not the canonical `"#"×N + " "` form.
    #[allow(dead_code)] // Called by the style integration (Phase 1).
    pub fn hanging_paragraph_style(
        &self,
        marker: &str,
        marker_font: &NSFont,
    ) -> Retained<NSParagraphStyle> {
        let width = text_width(marker, marker_font);
        paragraph_style(hanging_first_line_indent(self.gutter, width), self.gutter)
    }

    /// Container placement for a text view `content_width` points wide.
    pub fn column(&self, content_width: f64) -> Column {
        column_geometry(content_width, self.measure, self.gutter)
    }

    /// `textContainerInset.height` for a `visible_height`-tall viewport.
    pub fn vertical_inset(&self, visible_height: f64, typewriter: bool) -> f64 {
        vertical_inset(visible_height, self.line_height, typewriter)
    }
}

/// An immutable paragraph style with the design-token line height.
fn paragraph_style(first_line_head_indent: f64, head_indent: f64) -> Retained<NSParagraphStyle> {
    let style = NSMutableParagraphStyle::new();
    style.setLineHeightMultiple(LINE_HEIGHT_MULTIPLE);
    style.setParagraphSpacing(0.0);
    style.setFirstLineHeadIndent(first_line_head_indent);
    style.setHeadIndent(head_indent);
    // `NSMutableParagraphStyle` is a subclass; hand out the immutable view.
    Retained::into_super(style)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEASURE: f64 = 640.0;
    const GUTTER: f64 = 70.0;

    #[test]
    fn wide_view_centres_body_column() {
        let c = column_geometry(1200.0, MEASURE, GUTTER);
        let body_left = c.inset_x + GUTTER;
        let body_right = c.inset_x + c.container_width;
        assert_eq!(c.container_width, MEASURE + GUTTER);
        assert_eq!(body_left, 280.0);
        assert_eq!(1200.0 - body_right, 280.0);
    }

    #[test]
    fn narrow_view_keeps_gutter_and_margin() {
        let c = column_geometry(500.0, MEASURE, GUTTER);
        assert_eq!(c.inset_x, MIN_OUTER_MARGIN);
        // Column shrinks so the right margin equals the left side.
        let side = GUTTER + MIN_OUTER_MARGIN;
        assert_eq!(c.container_width, 500.0 - 2.0 * side + GUTTER);
    }

    #[test]
    fn tiny_view_never_collapses_column() {
        let c = column_geometry(100.0, MEASURE, GUTTER);
        assert_eq!(c.container_width, MIN_COLUMN + GUTTER);
        assert!(c.inset_x >= 0.0);
    }

    #[test]
    fn vertical_inset_centres_line_in_typewriter_mode() {
        assert_eq!(vertical_inset(700.0, 38.0, false), VERTICAL_INSET);
        assert_eq!(vertical_inset(700.0, 38.0, true), 331.0);
        assert_eq!(vertical_inset(20.0, 38.0, true), 0.0);
    }

    #[test]
    fn hanging_indent_aligns_text_after_marker() {
        assert_eq!(hanging_first_line_indent(GUTTER, 20.0), 50.0);
        assert_eq!(hanging_first_line_indent(GUTTER, GUTTER), 0.0);
        assert_eq!(hanging_first_line_indent(GUTTER, 90.0), 0.0);
    }

    #[test]
    fn heading_marker_is_clamped() {
        assert_eq!(heading_marker(0), "# ");
        assert_eq!(heading_marker(2), "## ");
        assert_eq!(heading_marker(9), "###### ");
        assert_eq!(heading_marker(6), GUTTER_SAMPLE);
    }
}
