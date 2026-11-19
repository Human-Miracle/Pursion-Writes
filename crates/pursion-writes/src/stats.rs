//! Stats overlay (⌥⌘I): a quiet label in the bottom-right corner with
//! words, characters and reading time of the document, or of the selection
//! while one exists. Hidden by default; the choice is persisted
//! (`pursion.showStats`). Updates are throttled to one per
//! [`THROTTLE_SECONDS`] while typing or moving the selection.
//!
//! The counting is plain Rust ([`count`], [`summary`]); the label is the
//! only AppKit part.

use std::cell::Cell;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSColor, NSScrollView, NSTextField,
    NSTextViewDidChangeSelectionNotification, NSView, NSViewFrameDidChangeNotification,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol, NSPoint, NSRect, NSString,
    NSTimer, NSUserDefaults,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::delegate::with_app;
use crate::fonts;
use crate::theme::Theme;

/// Average silent reading speed used for the reading time.
pub const WORDS_PER_MINUTE: f64 = 230.0;
/// Minimum time between two recounts while the text changes.
pub const THROTTLE_SECONDS: f64 = 0.15;
/// Fade duration of the overlay.
const FADE_SECONDS: f64 = 0.25;
/// Distance of the label from the window's right and bottom edges.
const MARGIN: f64 = 16.0;
/// Label size; the one deliberate exception to "one size", as it is chrome.
const LABEL_SIZE: f64 = 12.0;
/// `NSUserDefaults` key.
const DEFAULTS_KEY: &str = "pursion.showStats";
/// Env var (`1`) that shows the overlay at launch without persisting it.
const ENV_VAR: &str = "PURSION_STATS";

/// Word and character counts of a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stats {
    pub words: usize,
    /// Unicode scalar values, spaces and newlines included.
    pub characters: usize,
}

/// Counts words (Unicode word boundaries, so punctuation and Markdown
/// markers like `#`, `-` or `**` are not words) and characters.
pub fn count(text: &str) -> Stats {
    Stats {
        words: text.unicode_words().count(),
        characters: text.chars().count(),
    }
}

/// Reading time label: `0 min`, `< 1 min` or `N min` at
/// [`WORDS_PER_MINUTE`].
pub fn reading_time(words: usize) -> String {
    if words == 0 {
        return "0 min".to_owned();
    }
    let minutes = (words as f64 / WORDS_PER_MINUTE).round() as usize;
    if minutes == 0 {
        "< 1 min".to_owned()
    } else {
        format!("{minutes} min")
    }
}

/// `1,234` style digit grouping.
fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", grouped(n), if n == 1 { one } else { many })
}

/// The overlay text, e.g. `412 words · 2,389 characters · 2 min`.
pub fn summary(stats: Stats) -> String {
    format!(
        "{} · {} · {}",
        plural(stats.words, "word", "words"),
        plural(stats.characters, "character", "characters"),
        reading_time(stats.words),
    )
}

define_class!(
    // SAFETY:
    // - NSObject has no subclassing requirements.
    // - `StatsObserver` has no ivars and does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionStatsObserver"]
    struct StatsObserver;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for StatsObserver {}

    impl StatsObserver {
        // SAFETY: notification-observer signature `-(void)x:(NSNotification *)`.
        #[unsafe(method(selectionDidChange:))]
        fn selection_did_change(&self, _notification: &NSNotification) {
            with_app(|app| {
                if let Some(stats) = app.stats() {
                    stats.request_update();
                }
            });
        }

        // SAFETY: notification-observer signature, as above.
        #[unsafe(method(hostFrameDidChange:))]
        fn host_frame_did_change(&self, _notification: &NSNotification) {
            with_app(|app| {
                if let Some(stats) = app.stats() {
                    stats.reposition();
                }
            });
        }
    }
);

impl StatsObserver {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: `-[NSObject init]` takes no arguments and returns `self`.
        unsafe { msg_send![Self::alloc(mtm), init] }
    }
}

/// The label and its show/hide, update and throttle state.
pub struct StatsOverlay {
    label: Retained<NSTextField>,
    /// The scroll view hosting the label (the label overlays its corner).
    host: Retained<NSScrollView>,
    visible: Cell<bool>,
    /// A throttled update is already scheduled.
    pending: Cell<bool>,
    /// Keeps the selection observer alive (the centre holds it weakly).
    _observer: Retained<StatsObserver>,
}

impl StatsOverlay {
    /// Adds the (initially transparent) label to `host`'s bottom-right
    /// corner and starts observing `text_view` selection changes.
    pub fn new(
        mtm: MainThreadMarker,
        host: &NSScrollView,
        text_view: &NSView,
        theme: &Theme,
    ) -> Self {
        let label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        let (font, _) = fonts::body_font(LABEL_SIZE);
        label.setFont(Some(&font));
        label.setTextColor(Some(&theme.syntax));
        label.setBackgroundColor(Some(&NSColor::clearColor()));
        label.setSelectable(false);
        label.setAlphaValue(0.0);
        label.setHidden(true);
        host.addSubview(&label);

        let observer = StatsObserver::new(mtm);
        // Stays in the bottom-right corner as the window resizes.
        host.setPostsFrameChangedNotifications(true);
        // SAFETY: `observer` implements `hostFrameDidChange:` with the
        // observer signature; the name is an AppKit-exported constant.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &observer,
                sel!(hostFrameDidChange:),
                Some(NSViewFrameDidChangeNotification),
                Some(host),
            );
        }
        // SAFETY: `observer` implements `selectionDidChange:` with the
        // observer signature; the name is an AppKit-exported constant and
        // the object is the text view that posts it.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &observer,
                sel!(selectionDidChange:),
                Some(NSTextViewDidChangeSelectionNotification),
                Some(text_view),
            );
        }
        Self {
            label,
            host: host.retain(),
            visible: Cell::new(false),
            pending: Cell::new(false),
            _observer: observer,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible.get()
    }

    /// Shows or hides the overlay with a fade. `text` is called to get the
    /// current counts when showing.
    pub fn set_visible(&self, on: bool, text: impl FnOnce() -> String) {
        self.visible.set(on);
        if on {
            self.label.setHidden(false);
            self.show(&text());
            self.label.animator().setAlphaValue(1.0);
        } else {
            self.label.animator().setAlphaValue(0.0);
            // Hidden views take no clicks; wait for the fade to finish.
            let block = RcBlock::new(move |_timer: NonNull<NSTimer>| {
                with_app(|app| {
                    if let Some(stats) = app.stats() {
                        if !stats.visible.get() {
                            stats.label.setHidden(true);
                        }
                    }
                });
            });
            // SAFETY: the block captures nothing; it re-enters through
            // `with_app` on the main run loop, where the timer fires.
            let _timer = unsafe {
                NSTimer::scheduledTimerWithTimeInterval_repeats_block(
                    FADE_SECONDS + 0.05,
                    false,
                    &block,
                )
            };
        }
    }

    /// Asks for a recount; coalesces calls within [`THROTTLE_SECONDS`].
    pub fn request_update(&self) {
        if !self.visible.get() || self.pending.replace(true) {
            return;
        }
        let block = RcBlock::new(move |_timer: NonNull<NSTimer>| {
            with_app(|app| {
                if let Some(stats) = app.stats() {
                    stats.pending.set(false);
                    stats.update_now(app);
                }
            });
        });
        // SAFETY: as above, the block only calls back via `with_app`.
        let _timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_repeats_block(THROTTLE_SECONDS, false, &block)
        };
    }

    /// Recounts immediately (when visible) from the text view's contents.
    pub fn update_now(&self, app: &crate::delegate::AppDelegate) {
        if self.visible.get() {
            self.show(&current_summary(app));
        }
    }

    fn show(&self, text: &str) {
        self.label.setStringValue(&NSString::from_str(text));
        self.label.sizeToFit();
        self.reposition();
    }

    /// Puts the label in the host's bottom-right corner (also when the
    /// host's coordinate system is flipped, as the scroll view's is).
    fn reposition(&self) {
        let host = self.host.bounds();
        let size = self.label.frame().size;
        let y = if self.host.isFlipped() {
            host.size.height - size.height - MARGIN
        } else {
            MARGIN
        };
        let origin = NSPoint::new((host.size.width - size.width - MARGIN).floor(), y.floor());
        let frame = NSRect::new(origin, size);
        if self.label.frame() != frame {
            self.label.setFrame(frame);
        }
    }

    /// The label text, for self-checks.
    pub fn label_text(&self) -> String {
        self.label.stringValue().to_string()
    }
}

/// Counts for the selection if there is one, else the whole text.
pub fn current_summary(app: &crate::delegate::AppDelegate) -> String {
    let Some(editor) = app.editor() else {
        return summary(Stats::default());
    };
    let string = editor.text_view.string();
    let selection = editor.text_view.selectedRange();
    if selection.length > 0 {
        let selected = string.substringWithRange(selection).to_string();
        format!("Selection · {}", summary(count(&selected)))
    } else {
        summary(count(&string.to_string()))
    }
}

/// The persisted choice (hidden by default); `PURSION_STATS=1` forces it
/// on for this run, for snapshots.
pub fn initial_visible() -> bool {
    if std::env::var(ENV_VAR).is_ok_and(|v| v == "1") {
        return true;
    }
    NSUserDefaults::standardUserDefaults().boolForKey(&NSString::from_str(DEFAULTS_KEY))
}

/// Persists the choice.
pub fn store_visible(on: bool) {
    NSUserDefaults::standardUserDefaults().setBool_forKey(on, &NSString::from_str(DEFAULTS_KEY));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_words_and_characters() {
        let stats = count("# Title\n\nHello, **brave** new world — it's fine.");
        assert_eq!(stats.words, 7);
        assert_eq!(stats.characters, 48);
    }

    #[test]
    fn markers_are_not_words() {
        assert_eq!(count("- [ ] ---\n> ***\n").words, 0);
        assert_eq!(count("").words, 0);
        assert_eq!(count("").characters, 0);
    }

    #[test]
    fn characters_are_scalars_not_bytes() {
        assert_eq!(count("héllo 😀").characters, 7);
        assert_eq!(count("héllo 😀").words, 1);
    }

    #[test]
    fn reading_time_uses_230_wpm() {
        assert_eq!(reading_time(0), "0 min");
        assert_eq!(reading_time(10), "< 1 min");
        assert_eq!(reading_time(115), "1 min");
        assert_eq!(reading_time(230), "1 min");
        assert_eq!(reading_time(460), "2 min");
        assert_eq!(reading_time(2300), "10 min");
    }

    #[test]
    fn summary_groups_digits_and_pluralises() {
        assert_eq!(
            summary(Stats {
                words: 1,
                characters: 4
            }),
            "1 word · 4 characters · < 1 min"
        );
        assert_eq!(
            summary(Stats {
                words: 1234,
                characters: 1_234_567
            }),
            "1,234 words · 1,234,567 characters · 5 min"
        );
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1000), "1,000");
    }
}
