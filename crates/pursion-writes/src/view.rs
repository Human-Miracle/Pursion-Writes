//! View features owned by the preview/stats/font-size work: the HTML
//! preview (⌘R), the stats overlay (⌥⌘I) and the font size (⌘= ⌘− ⌘0).
//!
//! [`ViewState`] is the one ivar the app delegate holds for all three; the
//! delegate's Objective-C actions and menu validation call the methods
//! below, so `delegate.rs` only gets thin hooks.

use std::cell::{Cell, OnceCell};

use objc2::runtime::Sel;
use objc2::{sel, MainThreadOnly};
use objc2_app_kit::{NSControlStateValueOff, NSControlStateValueOn, NSMenuItem};
use objc2_foundation::NSString;

mod selftest;

use crate::delegate::AppDelegate;
use crate::fonts;
use crate::fontsize;
use crate::preview::Preview;
use crate::stats::{self, StatsOverlay};
use crate::theme::Theme;

/// Per-window state of the view features.
#[derive(Default)]
pub struct ViewState {
    preview: OnceCell<Preview>,
    stats: OnceCell<StatsOverlay>,
    /// Current body size in points.
    font_size: Cell<f64>,
}

impl ViewState {
    /// Records the size the editor was built with.
    pub fn set_initial_size(&self, size: f64) {
        self.font_size.set(size);
    }
}

impl AppDelegate {
    pub fn preview(&self) -> Option<&Preview> {
        self.view_state().preview.get()
    }

    pub fn stats(&self) -> Option<&StatsOverlay> {
        self.view_state().stats.get()
    }

    /// Current body font size in points.
    pub fn font_size(&self) -> f64 {
        self.view_state().font_size.get()
    }

    /// Creates the preview and stats overlay on top of the editor. Call
    /// once, after the editor exists and the document is loaded.
    pub fn setup_view(&self, theme: &Theme) {
        let Some(editor) = self.editor() else { return };
        let state = self.view_state();
        // Preview first so the stats label stays above it.
        let _ = state
            .preview
            .set(Preview::new(self.mtm(), &editor.scroll_view, theme));
        let overlay = StatsOverlay::new(self.mtm(), &editor.scroll_view, &editor.text_view, theme);
        let _ = state.stats.set(overlay);
        if stats::initial_visible() {
            if let Some(overlay) = self.stats() {
                overlay.set_visible(true, || stats::current_summary(self));
            }
        }
        // Snapshots: `PURSION_FONT_SIZE=22` sets the size for this run only.
        if let Some(size) = std::env::var("PURSION_FONT_SIZE")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
        {
            self.set_font_size(size, false);
        }
        crate::preview::show_from_env(self);
        selftest::schedule();
    }

    /// ⌘R.
    pub fn toggle_preview(&self) {
        if let Some(preview) = self.preview() {
            preview.toggle(self);
        }
    }

    /// ⌥⌘I.
    pub fn toggle_stats(&self) {
        let Some(overlay) = self.stats() else { return };
        let on = !overlay.is_visible();
        stats::store_visible(on);
        overlay.set_visible(on, || stats::current_summary(self));
    }

    /// ⌘= (bigger).
    pub fn font_bigger(&self) {
        self.set_font_size(fontsize::bigger(self.font_size()), true);
    }

    /// ⌘− (smaller).
    pub fn font_smaller(&self) {
        self.set_font_size(fontsize::smaller(self.font_size()), true);
    }

    /// ⌘0 (actual size).
    pub fn font_actual(&self) {
        self.set_font_size(fonts::BODY_FONT_SIZE, true);
    }

    /// The single rebuild path for everything derived from the body font:
    /// layout (measure, gutter, line height, paragraph styles), the
    /// styler's faces, typing attributes, then a whole-document restyle.
    /// The scroll position is kept as a fraction of the document height.
    /// `persist` stores the size in the user defaults.
    pub fn set_font_size(&self, size: f64, persist: bool) {
        let size = fontsize::clamp(size);
        let (Some(editor), Some(styler)) = (self.editor(), self.styler()) else {
            return;
        };
        if size == self.font_size() {
            return;
        }
        self.view_state().font_size.set(size);
        if persist {
            fontsize::store(size);
        }
        let fraction = crate::preview::editor_fraction(&editor.text_view, &editor.scroll_view);
        let (font, _) = fonts::body_font(size);
        editor.set_font(&font);
        styler.set_font(&font, editor.layout());
        editor.set_body_attributes(styler.body_attributes());
        self.restyle_all();
        crate::preview::scroll_editor(&editor.text_view, &editor.scroll_view, fraction);
        // New line height: repaint the writing-mode overlays and re-centre
        // the caret line (typewriter insets were recomputed by `set_font`).
        crate::overlay::reset(false);
        if let Some(preview) = self.preview() {
            if preview.is_visible() {
                preview.show(self);
            }
        }
        eprintln!(
            "{}: font size {size} pt; measure {} pt, gutter {} pt",
            crate::APP_NAME,
            editor.layout().measure,
            editor.layout().gutter,
        );
    }

    /// Check marks, titles and enabled state for the view menu items.
    /// Returns `true` for every action it does not know.
    pub fn validate_view_item(&self, item: &NSMenuItem) -> bool {
        let Some(action) = item.action() else {
            return true;
        };
        let is = |wanted: Sel| action == wanted;
        if is(sel!(togglePreview:)) {
            let on = self.preview().is_some_and(Preview::is_visible);
            item.setState(if on {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        } else if is(sel!(toggleStats:)) {
            let on = self.stats().is_some_and(StatsOverlay::is_visible);
            item.setTitle(&NSString::from_str(if on {
                "Hide Stats"
            } else {
                "Show Stats"
            }));
        } else if is(sel!(fontBigger:)) {
            return self.font_size() < fontsize::MAX_SIZE;
        } else if is(sel!(fontSmaller:)) {
            return self.font_size() > fontsize::MIN_SIZE;
        } else if is(sel!(fontActual:)) {
            return self.font_size() != fonts::BODY_FONT_SIZE;
        }
        true
    }
}
