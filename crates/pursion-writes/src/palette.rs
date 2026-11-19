//! Shared widgets for the library UI: the custom-drawn [`RowList`] (used by
//! the sidebar and by the palette panels), a [`BoxView`] background, the
//! borderless [`Palette`] panel (a Spotlight-style search field over a result
//! list) and attributed-string helpers with highlighted characters.
//!
//! Everything here is main-thread AppKit; the quick switcher
//! (`switcher.rs`) and the library search (`search_panel.rs`) only decide
//! what the rows say and what Return does.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{
    define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly,
};
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing, NSAutoresizingMaskOptions, NSBackingStoreType, NSBezierPath,
    NSClipView, NSColor, NSControl, NSControlTextEditingDelegate, NSEvent, NSFocusRingType, NSFont,
    NSFontAttributeName, NSForegroundColorAttributeName, NSLineBreakMode, NSMutableParagraphStyle,
    NSPanel, NSParagraphStyleAttributeName, NSResponder, NSTextField, NSTextFieldDelegate,
    NSTextView, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    NSAttributedString, NSAttributedStringKey, NSDictionary, NSNotification, NSObject,
    NSObjectProtocol, NSPoint, NSRange, NSRect, NSSize, NSString,
};

use crate::fonts;

// ----- Attributed strings --------------------------------------------------

/// A regular and a bold face of the body family at one size.
#[derive(Clone)]
pub struct Faces {
    pub regular: Retained<NSFont>,
    pub bold: Retained<NSFont>,
}

impl Faces {
    pub fn new(size: f64) -> Self {
        let (regular, bundled) = fonts::body_font(size);
        let bold = bundled
            .then(|| {
                let name = regular.fontName().to_string().replace("-Regular", "-Bold");
                NSFont::fontWithName_size(&NSString::from_str(&name), size)
            })
            .flatten()
            .unwrap_or_else(|| NSFont::boldSystemFontOfSize(size));
        Self { regular, bold }
    }
}

/// Merges ascending single-unit `positions` into `(location, length)` runs.
pub fn runs(positions: &[usize]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for &p in positions {
        match out.last_mut() {
            Some((start, len)) if *start + *len == p => *len += 1,
            Some((start, len)) if p < *start + *len => {}
            _ => out.push((p, 1)),
        }
    }
    out
}

/// `text` in `font`/`color`, tail-truncated, with the UTF-16 `highlights`
/// `(location, length)` drawn in the bold face and `highlight_color`.
pub fn styled(
    text: &str,
    faces: &Faces,
    color: &NSColor,
    highlight_color: &NSColor,
    highlights: &[(usize, usize)],
) -> Retained<NSAttributedString> {
    let paragraph = NSMutableParagraphStyle::new();
    paragraph.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    // SAFETY: AppKit-exported constant attribute keys.
    let keys = unsafe {
        [
            NSFontAttributeName,
            NSForegroundColorAttributeName,
            NSParagraphStyleAttributeName,
        ]
    };
    let values: [&AnyObject; 3] = [&faces.regular, color, &paragraph];
    let base: Retained<NSDictionary<NSAttributedStringKey, AnyObject>> =
        NSDictionary::from_slices(&keys, &values);
    // SAFETY: keys map to an NSFont, NSColor and NSParagraphStyle.
    let string = unsafe {
        objc2_foundation::NSMutableAttributedString::initWithString_attributes(
            objc2_foundation::NSMutableAttributedString::alloc(),
            &NSString::from_str(text),
            Some(&base),
        )
    };
    if !highlights.is_empty() {
        let len = string.length();
        let hl_values: [&AnyObject; 2] = [&faces.bold, highlight_color];
        let hl: Retained<NSDictionary<NSAttributedStringKey, AnyObject>> =
            NSDictionary::from_slices(&keys[..2], &hl_values);
        for &(location, length) in highlights {
            if location + length <= len {
                // SAFETY: font and colour values for the font/colour keys;
                // the range is inside the string.
                unsafe { string.addAttributes_range(&hl, NSRange::new(location, length)) };
            }
        }
    }
    Retained::into_super(string)
}

// ----- RowList ---------------------------------------------------------------

/// One row of a [`RowList`].
pub struct Row {
    /// Indent in points (sidebar nesting).
    pub indent: f64,
    /// Disclosure marker drawn in the glyph column.
    pub glyph: Option<Retained<NSAttributedString>>,
    pub primary: Retained<NSAttributedString>,
    /// Single-line lists: right-aligned detail. Two-line lists: second line.
    pub secondary: Option<Retained<NSAttributedString>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStyle {
    SingleLine,
    TwoLine,
}

/// Width of the disclosure column in lists that have one.
const GLYPH_WIDTH: f64 = 14.0;
const PAD_X: f64 = 14.0;

type ClickHandler = Rc<dyn Fn(usize, isize)>;

pub struct ListIvars {
    rows: RefCell<Vec<Row>>,
    selected: Cell<Option<usize>>,
    scroll_top: Cell<usize>,
    max_visible: Cell<usize>,
    style: Cell<RowStyle>,
    glyph_column: Cell<bool>,
    row_height: Cell<f64>,
    selection: Retained<NSColor>,
    on_click: RefCell<Option<ClickHandler>>,
}

define_class!(
    // SAFETY: NSView is designed to be subclassed; the overrides keep the
    // superclass signatures. `RowList` does not implement `Drop`.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionRowList"]
    #[ivars = ListIvars]
    pub struct RowList;

    impl RowList {
        // SAFETY: matches `-isFlipped`.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        // SAFETY: matches `-acceptsFirstMouse:`; clicks work without
        // first focusing the window.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        // SAFETY: matches `-mouseDown:`.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            let iv = self.ivars();
            let slot = (point.y / iv.row_height.get()).floor();
            if slot < 0.0 {
                return;
            }
            // `slot` is a small non-negative whole number here.
            let index = iv.scroll_top.get() + slot as usize;
            let handler = iv.on_click.borrow().clone();
            if index < iv.rows.borrow().len() {
                if let Some(handler) = handler {
                    handler(index, event.clickCount());
                }
            }
        }

        // SAFETY: matches `-drawRect:`.
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            self.draw_rows(dirty);
        }
    }
);

impl RowList {
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        style: RowStyle,
        row_height: f64,
        selection: Retained<NSColor>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ListIvars {
            rows: RefCell::new(Vec::new()),
            selected: Cell::new(None),
            scroll_top: Cell::new(0),
            max_visible: Cell::new(usize::MAX),
            style: Cell::new(style),
            glyph_column: Cell::new(false),
            row_height: Cell::new(row_height),
            selection,
            on_click: RefCell::new(None),
        });
        // SAFETY: `-[NSView initWithFrame:]` is the designated initialiser.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// `f(row index, click count)` runs on mouse-down inside a row.
    pub fn set_on_click(&self, f: impl Fn(usize, isize) + 'static) {
        *self.ivars().on_click.borrow_mut() = Some(Rc::new(f));
    }

    pub fn set_glyph_column(&self, on: bool) {
        self.ivars().glyph_column.set(on);
    }

    /// Palette lists show at most `n` rows and scroll with the selection.
    pub fn set_max_visible(&self, n: usize) {
        self.ivars().max_visible.set(n.max(1));
    }

    pub fn row_height(&self) -> f64 {
        self.ivars().row_height.get()
    }

    pub fn row_count(&self) -> usize {
        self.ivars().rows.borrow().len()
    }

    pub fn selected(&self) -> Option<usize> {
        self.ivars().selected.get()
    }

    /// Number of rows currently drawn (after the `max_visible` cap).
    pub fn visible_rows(&self) -> usize {
        self.row_count().min(self.ivars().max_visible.get())
    }

    pub fn set_rows(&self, rows: Vec<Row>, selected: Option<usize>) {
        let iv = self.ivars();
        *iv.rows.borrow_mut() = rows;
        iv.scroll_top.set(0);
        self.select(selected);
    }

    /// Selects row `index` (clamped) and scrolls it into the visible window.
    pub fn select(&self, index: Option<usize>) {
        let iv = self.ivars();
        let count = iv.rows.borrow().len();
        let index = index.filter(|_| count > 0).map(|i| i.min(count - 1));
        iv.selected.set(index);
        if let Some(i) = index {
            let visible = iv.max_visible.get();
            let top = iv.scroll_top.get();
            if i < top {
                iv.scroll_top.set(i);
            } else if visible != usize::MAX && i >= top + visible {
                iv.scroll_top.set(i + 1 - visible);
            }
        }
        self.setNeedsDisplay(true);
    }

    /// Moves the selection by `delta` rows, clamped.
    pub fn move_selection(&self, delta: isize) {
        let count = self.row_count();
        if count == 0 {
            return;
        }
        let current = self.selected().unwrap_or(0);
        self.select(Some(current.saturating_add_signed(delta).min(count - 1)));
    }

    /// Scrolls an enclosing scroll view so `index` is visible.
    pub fn reveal(&self, index: usize) {
        let h = self.row_height();
        let rect = NSRect::new(
            NSPoint::new(0.0, index as f64 * h),
            NSSize::new(self.bounds().size.width, h),
        );
        self.scrollRectToVisible(rect);
    }

    /// Draws only the rows intersecting `dirty` (in a large sidebar the
    /// view is the whole document, rows × height, and AppKit asks for the
    /// visible strip), so a draw costs the visible rows, not the library.
    fn draw_rows(&self, dirty: NSRect) {
        let iv = self.ivars();
        let rows = iv.rows.borrow();
        let h = iv.row_height.get();
        if h <= 0.0 {
            return;
        }
        let bounds = self.bounds();
        let two_line = iv.style.get() == RowStyle::TwoLine;
        let column = iv.glyph_column.get();
        let top = iv.scroll_top.get();
        let min_y = dirty.origin.y.max(0.0);
        let max_y = (dirty.origin.y + dirty.size.height).min(bounds.size.height);
        if max_y <= min_y {
            return;
        }
        // Both are small non-negative whole numbers (row slots).
        let first = (min_y / h).floor() as usize;
        let last = (max_y / h).ceil() as usize;
        for (slot, row) in rows
            .iter()
            .enumerate()
            .skip(top + first)
            .take(last.saturating_sub(first))
            .map(|(i, r)| (i - top, r))
        {
            let y = slot as f64 * h;
            if y >= bounds.size.height {
                break;
            }
            if iv.selected.get() == Some(top + slot) {
                iv.selection.setFill();
                let rect = NSRect::new(
                    NSPoint::new(6.0, y + 1.0),
                    NSSize::new(bounds.size.width - 12.0, h - 2.0),
                );
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, 6.0, 6.0).fill();
            }
            let x0 = PAD_X + row.indent;
            let text_x = if column { x0 + GLYPH_WIDTH } else { x0 };
            let right = bounds.size.width - PAD_X;
            if let Some(glyph) = &row.glyph {
                let gh = glyph.size().height;
                glyph.drawAtPoint(NSPoint::new(x0, y + (h - gh) / 2.0));
            }
            if two_line {
                let ph = row.primary.size().height;
                let sh = row.secondary.as_ref().map_or(0.0, |s| s.size().height);
                let gap = 1.0;
                let block = ph + sh + gap;
                let ty = y + (h - block) / 2.0;
                let width = (right - text_x).max(0.0);
                row.primary.drawInRect(NSRect::new(
                    NSPoint::new(text_x, ty),
                    NSSize::new(width, ph),
                ));
                if let Some(second) = &row.secondary {
                    second.drawInRect(NSRect::new(
                        NSPoint::new(text_x, ty + ph + gap),
                        NSSize::new(width, sh),
                    ));
                }
            } else {
                let ph = row.primary.size().height;
                let mut primary_width = (right - text_x).max(0.0);
                if let Some(detail) = &row.secondary {
                    let size = detail.size();
                    let width = size.width.ceil().min(primary_width * 0.4);
                    let dx = right - width;
                    detail.drawInRect(NSRect::new(
                        NSPoint::new(dx, y + (h - size.height) / 2.0),
                        NSSize::new(width, size.height),
                    ));
                    primary_width = (dx - 12.0 - text_x).max(0.0);
                }
                row.primary.drawInRect(NSRect::new(
                    NSPoint::new(text_x, y + (h - ph) / 2.0),
                    NSSize::new(primary_width, ph),
                ));
            }
        }
    }
}

// ----- Clip view and background ----------------------------------------------

define_class!(
    // SAFETY: NSClipView may be subclassed; only `isFlipped` is overridden.
    #[unsafe(super(NSClipView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionFlippedClipView"]
    pub struct FlippedClipView;

    impl FlippedClipView {
        // SAFETY: matches `-isFlipped`; a short flipped document view then
        // sits at the top of the scroll view instead of the bottom.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

impl FlippedClipView {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: `-[NSView init]` on a freshly allocated instance.
        unsafe { msg_send![Self::alloc(mtm), init] }
    }
}

/// How a [`BoxView`] paints itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BoxKind {
    /// A rounded rectangle with a hairline outline (palette panels).
    Rounded(f64),
    /// A flat fill with a hairline on the right edge (the sidebar).
    RightEdge,
}

pub struct BoxIvars {
    /// Opaque colour under a translucent `fill` (so the look does not
    /// depend on what is behind the view).
    base: Retained<NSColor>,
    fill: Retained<NSColor>,
    stroke: Retained<NSColor>,
    kind: BoxKind,
}

define_class!(
    // SAFETY: NSView may be subclassed; only `drawRect:` is overridden.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionBoxView"]
    #[ivars = BoxIvars]
    pub struct BoxView;

    impl BoxView {
        // SAFETY: matches `-drawRect:`.
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let iv = self.ivars();
            let bounds = self.bounds();
            match iv.kind {
                BoxKind::Rounded(radius) => {
                    let inset = NSRect::new(
                        NSPoint::new(bounds.origin.x + 0.5, bounds.origin.y + 0.5),
                        NSSize::new(bounds.size.width - 1.0, bounds.size.height - 1.0),
                    );
                    let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                        inset, radius, radius,
                    );
                    iv.fill.setFill();
                    path.fill();
                    iv.stroke.setStroke();
                    path.setLineWidth(1.0);
                    path.stroke();
                }
                BoxKind::RightEdge => {
                    iv.base.setFill();
                    NSBezierPath::fillRect(bounds);
                    iv.fill.setFill();
                    NSBezierPath::fillRect(bounds);
                    iv.stroke.setFill();
                    NSBezierPath::fillRect(NSRect::new(
                        NSPoint::new(bounds.origin.x + bounds.size.width - 1.0, bounds.origin.y),
                        NSSize::new(1.0, bounds.size.height),
                    ));
                }
            }
        }
    }
);

impl BoxView {
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        kind: BoxKind,
        base: Retained<NSColor>,
        fill: Retained<NSColor>,
        stroke: Retained<NSColor>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(BoxIvars {
            base,
            fill,
            stroke,
            kind,
        });
        // SAFETY: `-[NSView initWithFrame:]` is the designated initialiser.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }
}

// ----- Panel -------------------------------------------------------------------

define_class!(
    // SAFETY: NSPanel may be subclassed; the overrides only widen what the
    // borderless panel can do (become key so the text field can type).
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionPalettePanel"]
    pub struct PalettePanel;

    impl PalettePanel {
        // SAFETY: matches `-canBecomeKeyWindow`.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        // SAFETY: matches `-canBecomeMainWindow`.
        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool {
            false
        }
    }
);

impl PalettePanel {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        // SAFETY: designated initialiser with a valid rect, style and backing.
        let panel: Retained<Self> = unsafe {
            msg_send![
                Self::alloc(mtm),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless,
                backing: NSBackingStoreType::Buffered,
                defer: false
            ]
        };
        // SAFETY: we own the panel through `Retained`; AppKit must not also
        // release it on close.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel
    }
}

/// Keys the palette field turns into commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    PageUp,
    PageDown,
    Return,
    Escape,
}

pub struct Handlers {
    pub on_change: Box<dyn Fn(String)>,
    pub on_key: Box<dyn Fn(Key)>,
    pub on_resign: Box<dyn Fn()>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionPaletteDelegate"]
    #[ivars = Handlers]
    pub struct PaletteDelegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for PaletteDelegate {}

    // SAFETY: the methods match the NSControlTextEditingDelegate protocol.
    unsafe impl NSControlTextEditingDelegate for PaletteDelegate {
        // SAFETY: `-controlTextDidChange:(NSNotification *)`.
        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, notification: &NSNotification) {
            let text = notification
                .object()
                .and_then(|object| object.downcast::<NSTextField>().ok())
                .map(|field| field.stringValue().to_string())
                .unwrap_or_default();
            (self.ivars().on_change)(text);
        }

        // SAFETY: `-control:textView:doCommandBySelector:` -> BOOL.
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn do_command(&self, _control: &NSControl, _text_view: &NSTextView, command: Sel) -> bool {
            let key = if command == sel!(moveUp:) {
                Some(Key::Up)
            } else if command == sel!(moveDown:) {
                Some(Key::Down)
            } else if command == sel!(pageUp:) || command == sel!(scrollPageUp:) {
                Some(Key::PageUp)
            } else if command == sel!(pageDown:) || command == sel!(scrollPageDown:) {
                Some(Key::PageDown)
            } else if command == sel!(insertNewline:) {
                Some(Key::Return)
            } else if command == sel!(cancelOperation:) {
                Some(Key::Escape)
            } else {
                None
            };
            match key {
                Some(key) => {
                    (self.ivars().on_key)(key);
                    true
                }
                None => false,
            }
        }
    }

    // SAFETY: NSTextFieldDelegate has no required methods.
    unsafe impl NSTextFieldDelegate for PaletteDelegate {}

    // SAFETY: NSWindowDelegate has no safety requirements.
    unsafe impl NSWindowDelegate for PaletteDelegate {
        // SAFETY: matches `-windowDidResignKey:`.
        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _notification: &NSNotification) {
            (self.ivars().on_resign)();
        }
    }
);

impl PaletteDelegate {
    fn new(mtm: MainThreadMarker, handlers: Handlers) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(handlers);
        // SAFETY: `-[NSObject init]` takes no arguments and returns `self`.
        unsafe { msg_send![super(this), init] }
    }
}

/// Palette geometry (points).
const PANEL_WIDTH: f64 = 640.0;
const FIELD_HEIGHT: f64 = 52.0;
const LIST_PAD: f64 = 6.0;
const PANEL_RADIUS: f64 = 12.0;
/// Distance from the top of the main window to the panel's top edge.
const TOP_OFFSET: f64 = 90.0;

/// Colours a palette needs; all appearance-dynamic.
#[derive(Clone)]
pub struct PaletteColors {
    pub background: Retained<NSColor>,
    pub text: Retained<NSColor>,
    /// Secondary text (folders, snippets).
    pub dim: Retained<NSColor>,
    /// Hairlines and outlines.
    pub line: Retained<NSColor>,
    pub caret: Retained<NSColor>,
    pub selection: Retained<NSColor>,
}

/// A borderless floating panel: search field on top, rows below.
pub struct Palette {
    pub panel: Retained<PalettePanel>,
    field: Retained<NSTextField>,
    list: Retained<RowList>,
    colors: PaletteColors,
    /// Distance (points) from the top of the panel that stays fixed while
    /// the row count (and so the height) changes.
    _delegate: Retained<PaletteDelegate>,
    /// Row height of the list, to size the panel.
    row_height: f64,
    visible: Cell<bool>,
    /// Test harnesses keep the panel up when the app is not frontmost.
    keep_open: Cell<bool>,
}

impl Palette {
    pub fn new(
        mtm: MainThreadMarker,
        placeholder: &str,
        style: RowStyle,
        row_height: f64,
        max_rows: usize,
        colors: PaletteColors,
        handlers: Handlers,
    ) -> Self {
        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(PANEL_WIDTH, FIELD_HEIGHT));
        let panel = PalettePanel::new(mtm, frame);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(true);
        panel.setFloatingPanel(true);
        panel.setHidesOnDeactivate(true);

        let stroke = colors.line.colorWithAlphaComponent(0.7);
        let background = BoxView::new(
            mtm,
            frame,
            BoxKind::Rounded(PANEL_RADIUS),
            colors.background.clone(),
            colors.background.clone(),
            stroke,
        );
        panel.setContentView(Some(&background));

        let faces = Faces::new(17.0);
        let field = NSTextField::initWithFrame(
            NSTextField::alloc(mtm),
            NSRect::new(
                NSPoint::new(20.0, 0.0),
                NSSize::new(PANEL_WIDTH - 40.0, FIELD_HEIGHT - 16.0),
            ),
        );
        field.setBordered(false);
        field.setDrawsBackground(false);
        field.setFocusRingType(NSFocusRingType::None);
        field.setFont(Some(&faces.regular));
        field.setTextColor(Some(&colors.text));
        field.setPlaceholderString(Some(&NSString::from_str(placeholder)));
        field.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
        background.addSubview(&field);

        let list = RowList::new(
            mtm,
            NSRect::new(
                NSPoint::new(0.0, LIST_PAD),
                NSSize::new(PANEL_WIDTH, row_height),
            ),
            style,
            row_height,
            colors.selection.clone(),
        );
        list.set_max_visible(max_rows);
        background.addSubview(&list);

        let delegate = PaletteDelegate::new(mtm, handlers);
        // SAFETY: the delegate is kept alive by the palette for as long as
        // the field exists.
        unsafe { field.setDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
        panel.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

        let palette = Self {
            panel,
            field,
            list,
            colors,
            _delegate: delegate,
            row_height,
            visible: Cell::new(false),
            keep_open: Cell::new(false),
        };
        palette.relayout();
        palette
    }

    pub fn colors(&self) -> &PaletteColors {
        &self.colors
    }

    pub fn list(&self) -> &RowList {
        &self.list
    }

    pub fn set_keep_open(&self, keep: bool) {
        self.keep_open.set(keep);
    }

    pub fn keep_open(&self) -> bool {
        self.keep_open.get()
    }

    pub fn is_visible(&self) -> bool {
        self.visible.get()
    }

    pub fn query(&self) -> String {
        self.field.stringValue().to_string()
    }

    /// Opens the panel over `over` (the main window) with `query` in the
    /// field and the caret at its end. Rows are set by the caller.
    pub fn show(&self, over: Option<&NSWindow>, query: &str) {
        self.field.setStringValue(&NSString::from_str(query));
        self.relayout();
        let size = self.panel.frame().size;
        let origin = match over {
            Some(window) => {
                let wf = window.frame();
                NSPoint::new(
                    wf.origin.x + (wf.size.width - size.width) / 2.0,
                    wf.origin.y + wf.size.height - TOP_OFFSET - size.height,
                )
            }
            None => self.panel.frame().origin,
        };
        self.panel.setFrameOrigin(origin);
        self.visible.set(true);
        self.panel.makeKeyAndOrderFront(None);
        self.panel.makeFirstResponder(Some(&self.field));
        if let Some(editor) = self.field.currentEditor() {
            if let Ok(text_view) = editor.downcast::<NSTextView>() {
                text_view.setInsertionPointColor(Some(&self.colors.caret));
                let end = self.field.stringValue().length();
                text_view.setSelectedRange(NSRange::new(end, 0));
            }
        }
    }

    pub fn hide(&self) {
        if self.visible.replace(false) {
            self.panel.orderOut(None);
        }
    }

    pub fn set_rows(&self, rows: Vec<Row>, selected: Option<usize>) {
        self.list.set_rows(rows, selected);
        self.relayout();
    }

    /// Resizes the panel to its rows, keeping the top edge in place, and
    /// positions the field above the list.
    fn relayout(&self) {
        let list_height = self.list.visible_rows() as f64 * self.row_height;
        let padding = if list_height > 0.0 {
            LIST_PAD * 2.0
        } else {
            0.0
        };
        let height = FIELD_HEIGHT + list_height + padding;
        let frame = self.panel.frame();
        let top = frame.origin.y + frame.size.height;
        let new = NSRect::new(
            NSPoint::new(frame.origin.x, top - height),
            NSSize::new(PANEL_WIDTH, height),
        );
        if frame.size.height != height {
            self.panel.setFrame_display(new, true);
        }
        let base = padding / 2.0;
        self.list.setFrame(NSRect::new(
            NSPoint::new(0.0, base),
            NSSize::new(PANEL_WIDTH, list_height),
        ));
        self.field.setFrame(NSRect::new(
            NSPoint::new(20.0, base + list_height + 8.0),
            NSSize::new(PANEL_WIDTH - 40.0, FIELD_HEIGHT - 16.0),
        ));
    }
}
