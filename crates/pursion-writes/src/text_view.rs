//! `PursionTextView`: an `NSTextView` subclass for the iA-style caret
//! ([`CARET_WIDTH`] points wide, in the caret colour) and for keeping the
//! input method's marked-text look through our restyling.
//!
//! Two drawing paths exist and both are handled:
//!
//! * **macOS 14+**: the caret is an `NSTextInsertionIndicator` subview that
//!   the text view positions itself. After every caret update / layout we
//!   widen each indicator's frame and set its colour.
//! * **macOS 13 (and any legacy fallback)**: AppKit calls
//!   `drawInsertionPointInRect:color:turnedOn:`. We widen the rect before
//!   forwarding to `super`, and widen invalidation rects by the same amount
//!   so no stale caret pixels survive.
//!
//! The class is resolved at runtime (`AnyClass::get`), so a missing
//! `NSTextInsertionIndicator` on macOS 13 just skips the first path.

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{define_class, msg_send, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSColor, NSEvent, NSEventModifierFlags, NSMenuItem, NSResponder, NSText, NSTextInputClient,
    NSTextInsertionIndicator, NSTextStorage, NSTextView, NSView,
};
use objc2_foundation::{NSObject, NSRange, NSRect};

/// Insertion point width in points (design token).
pub const CARET_WIDTH: f64 = 2.0;
/// How deep below the text view to look for insertion indicators.
const INDICATOR_SEARCH_DEPTH: usize = 3;

define_class!(
    // SAFETY:
    // - NSTextView is designed to be subclassed; every override below keeps
    //   the superclass signature and forwards to `super`.
    // - `PursionTextView` has no ivars and does not implement `Drop`.
    #[unsafe(super(NSTextView, NSText, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionTextView"]
    pub struct PursionTextView;

    impl PursionTextView {
        // SAFETY: matches `-mouseDown:(NSEvent *)`. A ⌘-click on a link
        // follows it instead of moving the caret; everything else goes to super.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let flags = event.modifierFlags();
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            if flags.contains(NSEventModifierFlags::Command) {
                let index = self.characterIndexForInsertionAtPoint(point);
                if crate::library::command_click(index) {
                    return;
                }
            } else if event.clickCount() == 1
                && !flags.intersects(NSEventModifierFlags::Shift | NSEventModifierFlags::Option)
            {
                // A click on a task's [ ] / [x] ticks it.
                let index = self.characterIndexForInsertionAtPoint(point);
                if crate::format_cmds::click_checkbox(self, index) {
                    return;
                }
            }
            // SAFETY: forwards the same selector and argument type to super.
            unsafe {
                let _: () = msg_send![super(self), mouseDown: event];
            }
        }

        // SAFETY: matches `-insertNewline:(id)`.
        #[unsafe(method(insertNewline:))]
        fn insert_newline(&self, sender: Option<&AnyObject>) {
            if crate::format_cmds::return_key(self) {
                return;
            }
            // SAFETY: forwards the same selector and argument type to super.
            unsafe {
                let _: () = msg_send![super(self), insertNewline: sender];
            }
        }

        // SAFETY: matches `-insertTab:(id)`.
        #[unsafe(method(insertTab:))]
        fn insert_tab(&self, sender: Option<&AnyObject>) {
            if crate::format_cmds::tab_key(self, false) {
                return;
            }
            // SAFETY: forwards the same selector and argument type to super.
            unsafe {
                let _: () = msg_send![super(self), insertTab: sender];
            }
        }

        // SAFETY: matches `-insertBacktab:(id)`.
        #[unsafe(method(insertBacktab:))]
        fn insert_backtab(&self, sender: Option<&AnyObject>) {
            if crate::format_cmds::tab_key(self, true) {
                return;
            }
            // SAFETY: forwards the same selector and argument type to super.
            unsafe {
                let _: () = msg_send![super(self), insertBacktab: sender];
            }
        }

        // SAFETY: matches `-paste:(id)`. Rich pasteboard content is turned
        // into Markdown first; anything else is AppKit's plain paste.
        #[unsafe(method(paste:))]
        fn paste(&self, sender: Option<&AnyObject>) {
            if crate::format_cmds::paste(self) {
                return;
            }
            // SAFETY: forwards the same selector and argument type to super.
            unsafe {
                let _: () = msg_send![super(self), paste: sender];
            }
        }

        // SAFETY: matches an action method taking the sending menu item.
        #[unsafe(method(applyFormat:))]
        fn apply_format(&self, sender: &NSMenuItem) {
            crate::format_cmds::run_format(self, sender.tag());
        }

        // SAFETY: matches an action method taking the sending menu item.
        #[unsafe(method(applyColor:))]
        fn apply_color(&self, sender: &NSMenuItem) {
            crate::format_cmds::run_color(self, sender.tag());
        }

        // SAFETY: matches `-drawInsertionPointInRect:(NSRect)
        // color:(NSColor *)turnedOn:(BOOL)`; `bool` is bridged to BOOL.
        #[unsafe(method(drawInsertionPointInRect:color:turnedOn:))]
        fn draw_insertion_point(&self, rect: NSRect, color: &NSColor, turned_on: bool) {
            let rect = widen(rect);
            // SAFETY: forwards the same selector and argument types to super.
            unsafe {
                let _: () = msg_send![
                    super(self),
                    drawInsertionPointInRect: rect,
                    color: color,
                    turnedOn: turned_on
                ];
            }
        }

        // SAFETY: matches `-setNeedsDisplayInRect:(NSRect)
        // avoidAdditionalLayout:(BOOL)`.
        #[unsafe(method(setNeedsDisplayInRect:avoidAdditionalLayout:))]
        fn set_needs_display_in_rect(&self, rect: NSRect, avoid_layout: bool) {
            let mut rect = rect;
            rect.size.width += CARET_WIDTH;
            // SAFETY: forwards the same selector and argument types to super.
            unsafe {
                let _: () = msg_send![
                    super(self),
                    setNeedsDisplayInRect: rect,
                    avoidAdditionalLayout: avoid_layout
                ];
            }
        }

        // SAFETY: matches `-updateInsertionPointStateAndRestartTimer:(BOOL)`.
        #[unsafe(method(updateInsertionPointStateAndRestartTimer:))]
        fn update_insertion_point(&self, restart: bool) {
            // SAFETY: forwards the same selector and argument type to super.
            unsafe {
                let _: () = msg_send![super(self), updateInsertionPointStateAndRestartTimer: restart];
            }
            self.style_insertion_indicators();
        }

        // SAFETY: matches `-setMarkedText:(id)string selectedRange:(NSRange)
        // replacementRange:(NSRange)` (NSTextInputClient).
        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked_text(&self, string: &AnyObject, selected: NSRange, replacement: NSRange) {
            // SAFETY: forwards the same selector and argument types to super.
            unsafe {
                let _: () = msg_send![
                    super(self),
                    setMarkedText: string,
                    selectedRange: selected,
                    replacementRange: replacement
                ];
            }
            // The storage delegate restyled the edited line while super was
            // still inserting, before `markedRange` covered the new
            // composition, so its underline was reset; restore it now.
            // SAFETY: plain getter; the storage is owned by the text view.
            if let Some(storage) = unsafe { self.textStorage() } {
                self.reapply_marked_attributes(&storage);
            }
        }

        // SAFETY: matches `-[NSView layout]`.
        #[unsafe(method(layout))]
        fn layout(&self) {
            // SAFETY: forwards the same selector to super.
            unsafe {
                let _: () = msg_send![super(self), layout];
            }
            self.style_insertion_indicators();
        }
    }
);

impl PursionTextView {
    /// A TextKit 2 text view (`initUsingTextLayoutManager:YES`).
    pub fn new_textkit2(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: `-[NSTextView initUsingTextLayoutManager:]` (macOS 12+)
        // takes a BOOL and returns an initialised instance of the receiver's
        // class; the subclass adds no ivars that would need initialising.
        unsafe { msg_send![Self::alloc(mtm), initUsingTextLayoutManager: true] }
    }

    /// Re-applies `markedTextAttributes` (the composition underline) over
    /// the marked range, e.g. after a restyle reset that range to body
    /// attributes. Attribute-only, so the storage delegate ignores it.
    pub fn reapply_marked_attributes(&self, storage: &NSTextStorage) {
        if !self.hasMarkedText() {
            return;
        }
        let Some(attributes) = self.markedTextAttributes() else {
            return;
        };
        let marked = self.markedRange();
        let in_bounds = marked
            .location
            .checked_add(marked.length)
            .is_some_and(|end| end <= storage.length());
        if marked.length == 0 || !in_bounds {
            return;
        }
        // SAFETY: AppKit's own marked-text attribute dictionary (attribute
        // keys with correctly typed values); the range is inside the storage.
        unsafe { storage.addAttributes_range(&attributes, marked) };
    }

    /// The macOS 14+ caret views currently attached below this text view.
    pub fn insertion_indicators(&self) -> Vec<Retained<NSTextInsertionIndicator>> {
        let mut found = Vec::new();
        if AnyClass::get(c"NSTextInsertionIndicator").is_some() {
            collect_indicators(self, INDICATOR_SEARCH_DEPTH, &mut found);
        }
        found
    }

    /// Widens and colours every system insertion indicator. Cheap: it only
    /// touches a frame when the width differs.
    fn style_insertion_indicators(&self) {
        let indicators = self.insertion_indicators();
        if indicators.is_empty() {
            return;
        }
        let color = self.insertionPointColor();
        for indicator in indicators {
            let frame = indicator.frame();
            if frame.size.width != CARET_WIDTH {
                indicator.setFrame(widen(frame));
            }
            indicator.setColor(Some(&color));
        }
    }
}

/// `rect` with the caret width (left edge unchanged).
fn widen(mut rect: NSRect) -> NSRect {
    rect.size.width = CARET_WIDTH;
    rect
}

fn collect_indicators(
    view: &NSView,
    depth: usize,
    out: &mut Vec<Retained<NSTextInsertionIndicator>>,
) {
    if depth == 0 {
        return;
    }
    for sub in view.subviews() {
        if let Ok(indicator) = sub.clone().downcast::<NSTextInsertionIndicator>() {
            out.push(indicator);
        } else {
            collect_indicators(&sub, depth - 1, out);
        }
    }
}
