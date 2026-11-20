//! The dictation capsule: a small rounded panel floating at the bottom
//! centre of the editor while dictation is on. A caret-blue dot pulses
//! softly (steady under Reduce Motion); next to it, in the body font and
//! greyed, the words heard but not yet written (at most two lines, the
//! latest words win), or "Listening…". It takes no clicks.

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSBezierPath, NSColor, NSLineBreakMode,
    NSScrollView, NSTextField, NSView, NSWorkspace,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, NSTimer};

use crate::fonts;
use crate::theme::Theme;

/// Distance from the editor's bottom edge.
const MARGIN_BOTTOM: f64 = 20.0;
/// Minimum distance from the editor's side edges.
const MARGIN_SIDE: f64 = 16.0;
const PAD_X: f64 = 16.0;
const PAD_Y: f64 = 8.0;
const DOT: f64 = 8.0;
const DOT_GAP: f64 = 10.0;
/// One pulse half-period (dim -> bright or back).
const PULSE_SECONDS: f64 = 0.9;
const PULSE_DIM: f64 = 0.3;
const IDLE_TEXT: &str = "Listening…";

pub struct DrawIvars {
    fill: Retained<NSColor>,
    stroke: Option<Retained<NSColor>>,
    /// Corner radius; `None` draws an oval.
    radius: Cell<Option<f64>>,
}

define_class!(
    // SAFETY: NSView may be subclassed; only drawing and hit-testing are
    // overridden.
    #[unsafe(super(NSView, objc2_app_kit::NSResponder, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionDictationShape"]
    #[ivars = DrawIvars]
    struct Shape;

    impl Shape {
        // SAFETY: matches `-drawRect:`.
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let iv = self.ivars();
            let b = self.bounds();
            let rect = NSRect::new(
                NSPoint::new(b.origin.x + 0.5, b.origin.y + 0.5),
                NSSize::new(b.size.width - 1.0, b.size.height - 1.0),
            );
            let path = match iv.radius.get() {
                Some(r) => NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, r, r),
                None => NSBezierPath::bezierPathWithOvalInRect(b),
            };
            iv.fill.setFill();
            path.fill();
            if let Some(stroke) = &iv.stroke {
                stroke.setStroke();
                path.setLineWidth(1.0);
                path.stroke();
            }
        }

        // SAFETY: matches `-hitTest:(NSPoint) -> NSView *`; returning nil
        // lets clicks reach the text underneath.
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }
    }
);

impl Shape {
    fn new(
        mtm: MainThreadMarker,
        fill: Retained<NSColor>,
        stroke: Option<Retained<NSColor>>,
        radius: Option<f64>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DrawIvars {
            fill,
            stroke,
            radius: Cell::new(radius),
        });
        // SAFETY: `-[NSView initWithFrame:]` with a valid rect.
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }
}

pub struct Capsule {
    panel: Retained<Shape>,
    dot: Retained<Shape>,
    label: Retained<NSTextField>,
    host: Retained<NSScrollView>,
    /// The words shown (empty: "Listening…").
    text: RefCell<String>,
    font_size: Cell<f64>,
    /// The editor's measure (the capsule's maximum width).
    measure: Cell<Option<f64>>,
    pulse: RefCell<Option<Retained<NSTimer>>>,
    bright: Cell<bool>,
}

impl Capsule {
    /// Adds the (hidden) capsule on top of `host`.
    pub fn new(mtm: MainThreadMarker, host: &NSScrollView, theme: &Theme) -> Self {
        let panel = Shape::new(
            mtm,
            theme.background.clone(),
            Some(crate::theme::dynamic(
                crate::theme::srgb(0x000000, 0.10),
                crate::theme::srgb(0xFFFFFF, 0.10),
            )),
            Some(0.0),
        );
        let dot = Shape::new(mtm, theme.caret.clone(), None, None);
        let label = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
        label.setTextColor(Some(&theme.syntax));
        label.setBackgroundColor(Some(&NSColor::clearColor()));
        label.setDrawsBackground(false);
        label.setSelectable(false);
        // Unlimited, so measuring sees overflow; `fitting_tail` keeps it to two.
        label.setMaximumNumberOfLines(0);
        label.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
        panel.addSubview(&dot);
        panel.addSubview(&label);
        panel.setHidden(true);
        host.addSubview(&panel);
        Self {
            panel,
            dot,
            label,
            host: host.retain(),
            text: RefCell::new(String::new()),
            font_size: Cell::new(0.0),
            measure: Cell::new(None),
            pulse: RefCell::new(None),
            bright: Cell::new(true),
        }
    }

    pub fn is_visible(&self) -> bool {
        !self.panel.isHidden()
    }

    /// The words shown (self-checks).
    pub fn text(&self) -> String {
        self.text.borrow().clone()
    }

    /// What the label shows after fitting (self-checks).
    pub fn shown_text(&self) -> String {
        self.label.stringValue().to_string()
    }

    /// Shows `text` (the latest words that fit in two lines) at the body
    /// `font_size`, at most `measure` wide.
    pub fn show(&self, text: &str, font_size: f64, measure: Option<f64>) {
        if self.font_size.replace(font_size) != font_size {
            let (font, _) = fonts::body_font(font_size);
            self.label.setFont(Some(&font));
            *self.text.borrow_mut() = String::from("\u{0}"); // Force a relayout.
        }
        let was_visible = self.is_visible();
        if *self.text.borrow() == text && was_visible && self.measure.get() == measure {
            return;
        }
        *self.text.borrow_mut() = text.to_owned();
        self.measure.set(measure);
        self.layout(text);
        if !was_visible {
            self.panel.setAlphaValue(0.0);
            self.panel.setHidden(false);
            self.panel.animator().setAlphaValue(1.0);
            self.start_pulse();
        }
    }

    pub fn hide(&self) {
        if !self.is_visible() {
            return;
        }
        self.panel.setHidden(true);
        self.text.borrow_mut().clear();
        self.stop_pulse();
    }

    /// Keeps the capsule at the bottom centre as the editor resizes.
    pub fn reposition(&self) {
        if self.is_visible() {
            let text = self.text.borrow().clone();
            self.layout(&text);
        }
    }

    /// Height of `s` in the label at `width`.
    fn height_of(&self, s: &str, width: f64) -> f64 {
        self.label.setStringValue(&NSString::from_str(s));
        self.label.sizeThatFits(NSSize::new(width, f64::MAX)).height
    }

    fn natural_width(&self, s: &str) -> f64 {
        self.label.setStringValue(&NSString::from_str(s));
        self.label
            .sizeThatFits(NSSize::new(f64::MAX, f64::MAX))
            .width
    }

    /// The tail of `text` that fits in two lines of `width` ("…" in front
    /// when words were dropped). Text without spaces (Chinese, Japanese)
    /// is cut by characters.
    fn fitting_tail(&self, text: &str, width: f64, two_lines: f64) -> String {
        if self.height_of(text, width) <= two_lines {
            return text.to_owned();
        }
        let words: Vec<&str> = text.split_whitespace().collect();
        let (units, sep): (Vec<&str>, &str) = if words.len() > 1 {
            (words, " ")
        } else {
            let chars = text.char_indices().map(|(i, c)| &text[i..i + c.len_utf8()]);
            (chars.collect(), "")
        };
        let last = units.len().saturating_sub(1);
        let tail = |from: usize| format!("…{}", units[from.min(last)..].join(sep));
        // Smallest `from` whose tail fits (fitting is monotonic in `from`).
        let (mut lo, mut hi) = (1, last.max(1));
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.height_of(&tail(mid), width) <= two_lines {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        tail(lo)
    }

    fn layout(&self, text: &str) {
        let shown = if text.trim().is_empty() {
            IDLE_TEXT
        } else {
            text
        };
        let host = self.host.bounds().size;
        let max_panel = self
            .measure
            .get()
            .unwrap_or(560.0)
            .min(host.width - 2.0 * MARGIN_SIDE)
            .max(160.0);
        let max_text = max_panel - 2.0 * PAD_X - DOT - DOT_GAP;
        let one_line = self.height_of("Xg", max_text).ceil();
        let two_lines = one_line * 2.0 + 1.0;
        let fitted = self.fitting_tail(shown, max_text, two_lines);
        let text_width = self.natural_width(&fitted).ceil().min(max_text);
        let text_height = self.height_of(&fitted, max_text).ceil().min(two_lines);
        self.label.setStringValue(&NSString::from_str(&fitted));

        let width = (text_width + 2.0 * PAD_X + DOT + DOT_GAP).ceil();
        let height = (text_height + 2.0 * PAD_Y).ceil();
        let x = ((host.width - width) / 2.0).floor();
        let y = if self.host.isFlipped() {
            host.height - height - MARGIN_BOTTOM
        } else {
            MARGIN_BOTTOM
        };
        self.panel.setFrame(NSRect::new(
            NSPoint::new(x, y.floor()),
            NSSize::new(width, height),
        ));
        // A pill: the end caps of a one-line capsule, kept for two lines.
        self.panel
            .ivars()
            .radius
            .set(Some(((one_line + 2.0 * PAD_Y) / 2.0).floor()));
        self.panel.setNeedsDisplay(true);
        // Inside the panel (not flipped): dot centred on the first line.
        let first_line_mid = height - PAD_Y - one_line / 2.0;
        self.dot.setFrame(NSRect::new(
            NSPoint::new(PAD_X, (first_line_mid - DOT / 2.0).round()),
            NSSize::new(DOT, DOT),
        ));
        self.label.setFrame(NSRect::new(
            NSPoint::new(PAD_X + DOT + DOT_GAP, PAD_Y),
            NSSize::new(text_width, text_height),
        ));
    }

    fn start_pulse(&self) {
        self.stop_pulse();
        self.dot.setAlphaValue(1.0);
        self.bright.set(true);
        if NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion() {
            return;
        }
        let block = RcBlock::new(|_timer: NonNull<NSTimer>| {
            super::with_dictation(|d| {
                if let Some(capsule) = d.ivars().capsule.get() {
                    capsule.pulse_step();
                }
            });
        });
        // SAFETY: the block captures nothing (Send); a scheduled timer fires
        // on the main run loop. `stop_pulse` invalidates it.
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_repeats_block(PULSE_SECONDS, true, &block)
        };
        *self.pulse.borrow_mut() = Some(timer);
    }

    fn pulse_step(&self) {
        let bright = !self.bright.get();
        self.bright.set(bright);
        NSAnimationContext::beginGrouping();
        NSAnimationContext::currentContext().setDuration(PULSE_SECONDS);
        self.dot
            .animator()
            .setAlphaValue(if bright { 1.0 } else { PULSE_DIM });
        NSAnimationContext::endGrouping();
    }

    fn stop_pulse(&self) {
        if let Some(timer) = self.pulse.borrow_mut().take() {
            timer.invalidate();
        }
    }
}
