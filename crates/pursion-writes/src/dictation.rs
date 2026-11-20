//! In-app dictation ("speak and it writes"): Edit › Start Dictation
//! (Pursion) (⇧⌘D) listens through the microphone and writes what you say
//! at the caret, using Apple's speech recognition (on this Mac whenever the
//! language supports it).
//!
//! # Pieces
//!
//! * [`TranscriptSource`]: where recognized text comes from. The real one
//!   is [`engine::SpeechSource`] (`SFSpeechRecognizer` fed by an
//!   `AVAudioEngine` input tap); the self-test uses a scripted fake
//!   ([`selftest::FakeSource`]). A source reports [`SourceEvent`]s through
//!   [`deliver`], which always hops to the main queue.
//! * [`Transcript`]: pure bookkeeping of the source's *segments* (one
//!   recognition task each): their volatile text, which ones are final,
//!   and when to start the next one. Unit-tested without AppKit.
//! * [`Dictation`]: the main-thread controller (an Objective-C object, so it
//!   can be the target of its menu items and the language submenu's
//!   delegate). It asks for permissions, owns the source, commits final
//!   segments into the text view and drives the capsule.
//! * [`capsule::Capsule`]: the small floating capsule at the bottom centre
//!   of the editor: a softly pulsing caret-blue dot plus the words heard so
//!   far (greyed, at most two lines). Volatile text is shown there, and
//!   written into the document only as a fallback when a segment gets no
//!   final result in time or dictation is stopped at once.
//!
//! # Long sessions
//!
//! A recognition task is limited to about a minute and delivers one final
//! result at its end. Dictation therefore runs as a chain of segments on
//! one running audio engine: a segment is ended (its request gets
//! `endAudio`, its final result follows) after a pause of
//! [`PAUSE_SECONDS`] once it has text, at the first short pause after
//! [`SOFT_SEGMENT_SECONDS`], and at [`MAX_SEGMENT_SECONDS`] at the latest.
//! The next segment's request takes over the audio tap *before* the old
//! one is ended, so every audio buffer goes to exactly one request: no
//! words are lost or heard twice at a boundary. A segment the recognizer
//! ends by itself (a final result or an error) is followed by a new one.
//! Final texts are committed strictly in segment order.
//!
//! # Committing text
//!
//! Each final segment goes through
//! [`process_segment`](crate::dictation_text::process_segment) (spacing,
//! capitalisation, filler words, spoken Markdown; English only, other
//! languages get both options off) and is inserted with
//! `insertText:replacementRange:` at the end of the selection (a selection
//! is never replaced), so it takes the normal editing path: undo
//! registration, storage delegate -> `Document` -> highlighter -> autosave.
//! Segments are committed from the controller's timer, at most one per
//! tick, each in its own undo group with typing coalescing broken around
//! it, so every segment is its own undo step ("Undo Dictation"). Nothing
//! is committed while an input method has marked text.
//!
//! # Stopping
//!
//! ⇧⌘D again or Esc (editor focused, no composition) stop *gracefully*: the
//! audio stops, the last final results are awaited (up to
//! [`FINISH_TIMEOUT_SECONDS`]) and committed. Switching notes, closing the
//! window, quitting and showing the preview stop *at once*
//! ([`finish_now`], called before the save that precedes a switch or
//! close): the words heard so far are committed as they are, the source is
//! cancelled and late results are dropped.
//!
//! App deactivation also stops (gracefully). A dictation that kept writing
//! into the note while you talk to someone in another app would be a
//! surprise; macOS's own dictation stops the same way. Start again with
//! ⇧⌘D when you are back.
//!
//! # Settings
//!
//! `pursion.dictationLocale` (a locale identifier; absent = the system
//! language) and `pursion.dictationAllowServer` (set once the user agreed
//! to Apple's servers for a language without on-device support).
//! `PURSION_SELFTEST=dictation` runs [`selftest`].

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::time::Instant;

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSControlStateValueOff, NSControlStateValueOn, NSEvent, NSEventMask, NSEventModifierFlags,
    NSMenu, NSMenuDelegate, NSMenuItem, NSMenuItemValidation, NSTextInputClient,
    NSViewFrameDidChangeNotification, NSWorkspace,
};
use objc2_foundation::{
    NSLocale, NSNotification, NSNotificationCenter, NSObject, NSRange, NSString, NSTimer, NSURL,
};

use crate::delegate::{with_app, AppDelegate};
use crate::dictation_text::{process_segment, VoiceOptions};
use crate::text_view::PursionTextView;
use crate::theme::Theme;

mod capsule;
mod engine;
pub mod selftest;

/// A segment with text is ended after this much quiet (no new partial).
pub const PAUSE_SECONDS: f64 = 2.0;
/// From this age a segment is ended at the first short pause ...
pub const SOFT_SEGMENT_SECONDS: f64 = 45.0;
/// ... of this length ...
pub const SHORT_PAUSE_SECONDS: f64 = 0.6;
/// ... and at this age at the latest (tasks stop at about 60 s).
pub const MAX_SEGMENT_SECONDS: f64 = 50.0;
/// A segment told to end that has not delivered its final result after
/// this long keeps its last partial text (the recognizer went quiet).
pub const FINAL_TIMEOUT_SECONDS: f64 = 5.0;
/// How long a graceful stop waits for the last final results.
pub const FINISH_TIMEOUT_SECONDS: f64 = 2.0;
/// Rotation / commit / finish check interval while active.
const TICK_SECONDS: f64 = 0.25;
/// Document text before the caret handed to `process_segment`.
const BEFORE_CONTEXT_UNITS: usize = 200;
/// A segment that ends in an error this soon, without text, is a strike;
/// [`MAX_STRIKES`] in a row stop dictation (the recognizer keeps failing).
const QUICK_FAILURE_SECONDS: f64 = 1.0;
const MAX_STRIKES: u32 = 3;
/// Esc's virtual key code.
const ESCAPE_KEY_CODE: u16 = 53;

const KEY_LOCALE: &str = "pursion.dictationLocale";
const KEY_ALLOW_SERVER: &str = "pursion.dictationAllowServer";

/// "(Pursion)" tells it apart from the Start Dictation… item macOS adds to
/// every Edit menu (the system dictation, which still works as well).
pub const TITLE_START: &str = "Start Dictation (Pursion)";
pub const TITLE_STOP: &str = "Stop Dictation";

const SETTINGS_MICROPHONE: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";
const SETTINGS_SPEECH: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_SpeechRecognition";

// ----- Sources --------------------------------------------------------------

/// What a [`TranscriptSource`] reports (always handled on the main thread).
/// Every segment begins with `Began` and ends with a `Final` or `Ended`;
/// events of one segment arrive in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceEvent {
    /// A new segment (recognition task) started.
    Began(u64),
    /// Volatile text of a segment so far (replaces the previous partial).
    Partial(u64, String),
    /// The segment's final text.
    Final(u64, String),
    /// The segment ended without a final result (error or cancellation);
    /// its last partial text stands.
    Ended { segment: u64, error: Option<String> },
    /// The source cannot go on (audio engine failure etc.).
    Failed(String),
}

/// Where recognized speech comes from. Methods are called on the main
/// thread; events go through [`deliver`] with the session passed to
/// `start`.
pub trait TranscriptSource {
    /// Starts listening and the first segment.
    fn start(&mut self, session: u64) -> Result<(), String>;
    /// Ends the current segment (its final result follows) and starts the
    /// next one without interrupting the audio.
    fn rotate(&mut self);
    /// `segment` ended (final, error or given up on). The source releases
    /// it; if it was the current one, the next segment starts unless the
    /// source is stopping.
    fn segment_ended(&mut self, segment: u64);
    /// Stops the audio; the current segment's final result still follows.
    fn stop(&mut self);
    /// Stops everything at once; results that still arrive are ignored.
    fn cancel(&mut self);
    /// The audio hardware configuration changed (e.g. headphones).
    fn audio_changed(&mut self) {}
}

/// Hands `event` of `session` to the controller on the main queue. Safe to
/// call from any thread.
pub fn deliver(session: u64, event: SourceEvent) {
    DispatchQueue::main().exec_async(move || {
        with_dictation(|d| d.on_event(session, event));
    });
}

// ----- Transcript (pure) ----------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Segment {
    /// The latest partial (or the final) text.
    text: String,
    /// Text the recognizer dropped from its partials (see
    /// [`Transcript::partial`]), kept in front of `text`.
    kept: String,
    done: bool,
    began: f64,
    changed: f64,
    /// When the segment was told to end.
    ended_at: Option<f64>,
}

impl Segment {
    fn full(&self) -> String {
        join(&self.kept, &self.text)
    }
}

fn join(a: &str, b: &str) -> String {
    match (a.trim(), b.trim()) {
        ("", b) => b.to_owned(),
        (a, "") => a.to_owned(),
        (a, b) => format!("{a} {b}"),
    }
}

/// Lower-case letters and digits only, for loose comparisons.
fn letters(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Did the recognizer restart its hypothesis (`old` -> `new`)? Some
/// on-device recognizers drop the words before a pause from later
/// partials. Revisions change the last words; a restart changes the first
/// word and shrinks the text a lot.
fn is_restart(old: &str, new: &str) -> bool {
    let first = |s: &str| s.split_whitespace().next().map(letters);
    old.split_whitespace().count() >= 3
        && !new.trim().is_empty()
        && new.trim().len() * 2 < old.trim().len()
        && first(old) != first(new)
}

/// Why a segment should end now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rotation {
    /// A pause after some words.
    Pause,
    /// The segment is getting close to the task limit.
    Long,
}

/// Segments of one dictation session: volatile text, finished state and
/// rotation timing. Times are seconds on any monotonic clock.
#[derive(Debug, Default)]
pub struct Transcript {
    segments: BTreeMap<u64, Segment>,
    /// The segment receiving audio now (not ended, not rotated away).
    current: Option<u64>,
    /// Highest id already committed or drained. Late events for it (or
    /// anything older) must not bring a segment back to life.
    retired: Option<u64>,
}

impl Transcript {
    /// A segment started at `now`.
    pub fn began(&mut self, id: u64, now: f64) {
        if self.is_retired(id) {
            return;
        }
        self.segments.entry(id).or_insert(Segment {
            began: now,
            changed: now,
            ..Segment::default()
        });
        if self.current.is_none_or(|c| id > c) {
            self.current = Some(id);
        }
    }

    /// New volatile text; returns true when it changed anything. Empty
    /// partials are ignored; a restarted hypothesis keeps the dropped words.
    pub fn partial(&mut self, id: u64, text: &str, now: f64) -> bool {
        // Only `began` creates segments: a late event for one that was
        // already committed is dropped.
        let Some(seg) = self.segments.get_mut(&id) else {
            return false;
        };
        if seg.done || seg.text == text || text.trim().is_empty() {
            return false;
        }
        if is_restart(&seg.text, text) {
            seg.kept = join(&seg.kept, &seg.text);
        }
        seg.text = text.to_owned();
        seg.changed = now;
        true
    }

    /// The segment ended: with its final text, or (`None`) keeping its last
    /// partial. Returns false when it had already ended.
    pub fn finish(&mut self, id: u64, text: Option<&str>) -> bool {
        let Some(seg) = self.segments.get_mut(&id) else {
            return false;
        };
        if seg.done {
            return false;
        }
        if let Some(text) = text.filter(|t| !t.trim().is_empty()) {
            // A final that repeats the dropped words replaces them.
            if !seg.kept.is_empty() && letters(text).starts_with(&letters(&seg.kept)) {
                seg.kept.clear();
            }
            seg.text = text.to_owned();
        }
        seg.done = true;
        if self.current == Some(id) {
            self.current = None;
        }
        true
    }

    fn is_retired(&self, id: u64) -> bool {
        self.retired.is_some_and(|r| id <= r)
    }

    fn retire(&mut self, id: u64) {
        self.retired = Some(self.retired.map_or(id, |r| r.max(id)));
    }

    /// Text of a segment (self-checks, strikes).
    pub fn text_of(&self, id: u64) -> Option<String> {
        self.segments.get(&id).map(Segment::full)
    }

    /// When `id` began.
    fn began_at(&self, id: u64) -> Option<f64> {
        self.segments.get(&id).map(|s| s.began)
    }

    /// Removes and returns the oldest segment's text if it is final and
    /// nothing before it is still open (segments commit in order).
    pub fn take_ready(&mut self) -> Option<String> {
        let (&id, seg) = self.segments.iter().next()?;
        if !seg.done {
            return None;
        }
        let text = seg.full();
        self.segments.remove(&id);
        self.retire(id);
        Some(text)
    }

    /// Everything not committed yet, in order, final or not (finish now).
    pub fn drain_all(&mut self) -> Vec<String> {
        self.current = None;
        if let Some(&last) = self.segments.keys().next_back() {
            self.retire(last);
        }
        std::mem::take(&mut self.segments)
            .into_values()
            .map(|s| s.full())
            .filter(|t| !t.trim().is_empty())
            .collect()
    }

    /// The uncommitted text, for the capsule.
    pub fn pending_text(&self) -> String {
        self.segments
            .values()
            .fold(String::new(), |acc, s| join(&acc, &s.full()))
    }

    /// No segment is open or uncommitted.
    pub fn is_settled(&self) -> bool {
        self.segments.is_empty()
    }

    /// Is a segment still waiting for its final result?
    pub fn has_open(&self) -> bool {
        self.segments.values().any(|s| !s.done)
    }

    /// Should the current segment end now, and why?
    pub fn rotation_due(&self, now: f64) -> Option<Rotation> {
        let seg = self.current.and_then(|id| self.segments.get(&id))?;
        let age = now - seg.began;
        let quiet = now - seg.changed;
        let has_text = !seg.full().trim().is_empty();
        if age >= MAX_SEGMENT_SECONDS
            || (age >= SOFT_SEGMENT_SECONDS && has_text && quiet >= SHORT_PAUSE_SECONDS)
        {
            Some(Rotation::Long)
        } else if has_text && quiet >= PAUSE_SECONDS {
            Some(Rotation::Pause)
        } else {
            None
        }
    }

    /// The current segment was told to end at `now`; no rotation until the
    /// next one begins.
    pub fn rotated(&mut self, now: f64) {
        if let Some(seg) = self.current.and_then(|id| self.segments.get_mut(&id)) {
            seg.ended_at = Some(now);
        }
        self.current = None;
    }

    /// Segments told to end more than `timeout` ago without a final
    /// result: they keep their last partial. Returns their ids.
    pub fn expire(&mut self, now: f64, timeout: f64) -> Vec<u64> {
        let mut expired = Vec::new();
        for (&id, seg) in &mut self.segments {
            if !seg.done && seg.ended_at.is_some_and(|at| now - at >= timeout) {
                seg.done = true;
                expired.push(id);
            }
        }
        expired
    }
}

// ----- Controller -----------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    /// Waiting for permission replies.
    Authorizing,
    Listening,
    /// Audio stopped; waiting for the last final results.
    Finishing,
}

/// Counters for self-checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub pause_rotations: u32,
    pub long_rotations: u32,
    pub committed: u32,
}

pub struct Ivars {
    state: Cell<State>,
    /// Bumped on every start and stop; events of other sessions are dropped.
    session: Cell<u64>,
    source: RefCell<Option<Box<dyn TranscriptSource>>>,
    transcript: RefCell<Transcript>,
    capsule: OnceCell<capsule::Capsule>,
    timer: RefCell<Option<Retained<NSTimer>>>,
    escape_monitor: RefCell<Option<Retained<AnyObject>>>,
    finish_deadline: Cell<f64>,
    strikes: Cell<u32>,
    counters: Cell<Counters>,
    /// The recognizer's language is English: clean fillers, spoken Markdown.
    english: Cell<bool>,
    /// Self-test: simulated time instead of the monotonic clock.
    clock: Cell<Option<f64>>,
    /// Self-test: use the scripted source, skip permissions and the timer
    /// (the script ticks).
    fake: Cell<bool>,
}

define_class!(
    // SAFETY:
    // - NSObject has no subclassing requirements.
    // - `Dictation` does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionDictation"]
    #[ivars = Ivars]
    pub struct Dictation;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Dictation {}

    // SAFETY: `validateMenuItem:` has the documented signature.
    unsafe impl NSMenuItemValidation for Dictation {
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            self.validate(item)
        }
    }

    // SAFETY: NSMenuDelegate has no safety requirements.
    unsafe impl NSMenuDelegate for Dictation {
        // SAFETY: matches `-menuNeedsUpdate:(NSMenu *)`.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            fill_language_menu(self, menu);
        }
    }

    impl Dictation {
        // SAFETY: action-method signature `-(void)x:(id)sender`.
        #[unsafe(method(toggleDictation:))]
        fn toggle_action(&self, _sender: Option<&AnyObject>) {
            self.toggle();
        }

        // SAFETY: action-method signature, as above. The item's
        // representedObject is the locale identifier (nil for the system
        // language).
        #[unsafe(method(chooseDictationLanguage:))]
        fn choose_language_action(&self, sender: Option<&NSMenuItem>) {
            let id = sender
                .and_then(|item| item.representedObject())
                .and_then(|o| o.downcast::<NSString>().ok())
                .map(|s| s.to_string());
            self.set_language(id);
        }

        // SAFETY: notification-observer signature `-(void)x:(NSNotification *)`.
        #[unsafe(method(hostFrameDidChange:))]
        fn host_frame_did_change(&self, _notification: &NSNotification) {
            if let Some(capsule) = self.ivars().capsule.get() {
                capsule.reposition();
            }
        }
    }
);

thread_local! {
    /// The app-wide controller. Main thread only by construction.
    static DICTATION: OnceCell<Retained<Dictation>> = const { OnceCell::new() };
}

/// The app-wide controller (created on first use; main thread).
fn shared(mtm: MainThreadMarker) -> Retained<Dictation> {
    DICTATION.with(|cell| cell.get_or_init(|| Dictation::new(mtm)).clone())
}

/// Runs `f` with the controller, if it exists (main thread only).
pub fn with_dictation(f: impl FnOnce(&Dictation)) {
    if MainThreadMarker::new().is_none() {
        eprintln!("dictation: with_dictation called off the main thread");
        return;
    }
    if let Some(d) = DICTATION.with(|cell| cell.get().cloned()) {
        f(&d);
    }
}

/// Seconds on the process's monotonic clock.
fn monotonic() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Edit menu items: Start Dictation (Pursion) (⇧⌘D) and Dictation
/// Language ▸. Their target is the shared controller.
pub fn menu_items(mtm: MainThreadMarker) -> Vec<Retained<NSMenuItem>> {
    let d = shared(mtm);
    let new_item = |title: &str, action: Sel, key: &str| {
        // SAFETY: `d` implements `action`; menu items hold their target
        // weakly and the controller lives for the whole process.
        unsafe {
            let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            );
            item.setTarget(Some(&d));
            item
        }
    };
    // ⇧⌘D as an upper-case "D" with ⌘ (Shift implied): "d" with ⇧⌘ would
    // also take a plain ⌘D (Focus Mode, later in the menu bar).
    let toggle = new_item(TITLE_START, sel!(toggleDictation:), "D");

    // Filled when first opened (`menuNeedsUpdate:`): asking the recognizer
    // for its locales loads the Speech framework, which launch does not need.
    let languages = NSMenu::initWithTitle(
        NSMenu::alloc(mtm),
        &NSString::from_str("Dictation Language"),
    );
    languages.setDelegate(Some(ProtocolObject::from_ref(&*d)));
    let language_item = NSMenuItem::new(mtm);
    language_item.setTitle(&NSString::from_str("Dictation Language"));
    language_item.setSubmenu(Some(&languages));
    vec![toggle, language_item]
}

/// Creates the capsule over the editor. Call once, after the editor exists.
pub fn install(app: &AppDelegate, theme: &Theme) {
    let Some(editor) = app.editor() else { return };
    let d = shared(app.mtm());
    let capsule = capsule::Capsule::new(app.mtm(), &editor.scroll_view, theme);
    editor.scroll_view.setPostsFrameChangedNotifications(true);
    // SAFETY: `d` implements `hostFrameDidChange:` with the observer
    // signature; the centre holds observers weakly and `d` lives for the
    // process. The name is an AppKit-exported constant.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &d,
            sel!(hostFrameDidChange:),
            Some(NSViewFrameDidChangeNotification),
            Some(&editor.scroll_view),
        );
    }
    let _ = d.ivars().capsule.set(capsule);
    selftest::schedule_from_env();
}

/// Before the note is switched, the window closes or the app quits:
/// commits the words heard so far and stops at once.
pub fn finish_now() {
    with_dictation(Dictation::finish_now);
}

/// A document is being loaded: stop without committing (a switch already
/// went through [`finish_now`]; this covers loads that did not).
pub fn cancel() {
    with_dictation(|d| {
        if d.state() != State::Idle {
            d.drain_and_reset(false);
        }
    });
}

/// The app is being deactivated: stop gracefully (see the module docs).
/// Not while authorizing: the system's permission prompt itself
/// deactivates the app.
pub fn app_resigned() {
    with_dictation(|d| {
        // The self-test simulates deactivation itself (a real one while it
        // runs in the background must not end its sessions).
        if !d.ivars().fake.get() {
            d.resigned();
        }
    });
}

/// The preview is about to cover the editor: commit and stop.
pub fn preview_will_show() {
    with_dictation(Dictation::finish_now);
}

/// The audio hardware changed (main thread).
fn audio_changed() {
    with_dictation(|d| {
        if d.state() == State::Listening {
            d.with_source(|s| s.audio_changed());
        }
    });
}

/// The chosen locale identifier (`None`: the system language).
pub fn stored_locale() -> Option<String> {
    crate::prefs::defaults()
        .stringForKey(&NSString::from_str(KEY_LOCALE))
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

impl Dictation {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            state: Cell::new(State::Idle),
            session: Cell::new(0),
            source: RefCell::new(None),
            transcript: RefCell::new(Transcript::default()),
            capsule: OnceCell::new(),
            timer: RefCell::new(None),
            escape_monitor: RefCell::new(None),
            finish_deadline: Cell::new(0.0),
            strikes: Cell::new(0),
            counters: Cell::new(Counters::default()),
            english: Cell::new(true),
            clock: Cell::new(None),
            fake: Cell::new(false),
        });
        // SAFETY: `-[NSObject init]` takes no arguments and returns `self`.
        unsafe { msg_send![super(this), init] }
    }

    pub fn state(&self) -> State {
        self.ivars().state.get()
    }

    /// Every state change goes through here, so the title-bar microphone
    /// shows when dictation is listening.
    fn set_state(&self, state: State) {
        let was = self.ivars().state.replace(state);
        if (was == State::Listening) != (state == State::Listening) {
            crate::titlebar::set_listening(state == State::Listening);
        }
    }

    pub fn counters(&self) -> Counters {
        self.ivars().counters.get()
    }

    pub fn session(&self) -> u64 {
        self.ivars().session.get()
    }

    fn capsule(&self) -> Option<&capsule::Capsule> {
        self.ivars().capsule.get()
    }

    fn now(&self) -> f64 {
        self.ivars().clock.get().unwrap_or_else(monotonic)
    }

    /// Runs `f` with the source, unless it is busy (re-entrancy) or gone.
    fn with_source(&self, f: impl FnOnce(&mut dyn TranscriptSource)) {
        if let Ok(mut source) = self.ivars().source.try_borrow_mut() {
            if let Some(source) = source.as_mut() {
                f(source.as_mut());
            }
        }
    }

    // ----- Start ------------------------------------------------------------

    /// ⇧⌘D / the menu item.
    pub fn toggle(&self) {
        match self.state() {
            State::Idle => self.start(),
            State::Listening => self.stop_gracefully(),
            // A second press while finishing or asking: stop right away.
            State::Finishing | State::Authorizing => self.finish_now(),
        }
    }

    fn start(&self) {
        if self.state() != State::Idle {
            return;
        }
        let mut blocked = false;
        with_app(|app| {
            // The empty page has no note to write into (the text view is
            // not editable there), so dictation would listen to nothing.
            blocked = app.editor().is_none()
                || app.preview().is_some_and(|p| p.is_visible())
                || crate::empty_page::is_shown();
        });
        if blocked {
            return;
        }
        self.ivars().session.set(self.session() + 1);
        self.set_state(State::Authorizing);
        if self.ivars().fake.get() {
            self.ivars().english.set(true);
            self.begin_listening(Box::new(selftest::FakeSource));
            return;
        }
        if !engine::usage_descriptions_present() {
            self.set_state(State::Idle);
            self.alert(
                "Dictation needs the Pursion Writes app.",
                "This copy runs outside the app bundle, so macOS cannot ask for \
                 the microphone. Build the app with scripts/bundle.sh and open it.",
                &["OK"],
            );
            return;
        }
        self.authorize(0);
    }

    /// Permission steps; re-entered on the main queue after each system
    /// prompt (`asked` counts the prompts answered so far).
    fn authorize(&self, asked: u8) {
        if self.state() != State::Authorizing {
            return; // Stopped meanwhile.
        }
        let session = self.session();
        let again = move || {
            // Permission replies arrive on arbitrary threads.
            DispatchQueue::main().exec_async(move || {
                with_dictation(|d| {
                    if d.session() == session {
                        d.authorize(asked + 1);
                    }
                });
            });
        };
        let steps = [
            (
                engine::speech_permission(),
                "Pursion Writes isn’t allowed to use speech recognition.",
                "To dictate, turn on Pursion Writes in System Settings › Privacy & \
                 Security › Speech Recognition.",
                SETTINGS_SPEECH,
            ),
            (
                engine::microphone_permission(),
                "Pursion Writes isn’t allowed to use the microphone.",
                "To dictate, turn on Pursion Writes in System Settings › Privacy & \
                 Security › Microphone.",
                SETTINGS_MICROPHONE,
            ),
        ];
        for (i, (permission, message, info, url)) in steps.into_iter().enumerate() {
            match permission {
                engine::Permission::Granted => {}
                engine::Permission::Undetermined if asked < 4 => {
                    if i == 0 {
                        engine::request_speech_permission(again);
                    } else {
                        engine::request_microphone_permission(again);
                    }
                    return;
                }
                _ => {
                    self.set_state(State::Idle);
                    self.denied(message, info, url);
                    return;
                }
            }
        }
        self.open_recognizer();
    }

    /// Permissions granted: pick the recognizer, ask about Apple's servers
    /// if this language cannot be recognized on this Mac, then listen.
    fn open_recognizer(&self) {
        let recognizer = match engine::Recognizer::new(stored_locale().as_deref()) {
            Ok(r) => r,
            Err(why) => {
                self.set_state(State::Idle);
                self.alert("Dictation isn’t available.", &why, &["OK"]);
                return;
            }
        };
        let on_device = recognizer.supports_on_device();
        if !on_device && !self.allow_server(&recognizer.language_name()) {
            self.set_state(State::Idle);
            return;
        }
        if self.state() != State::Authorizing {
            return; // Stopped while the question was up.
        }
        self.ivars().english.set(recognizer.is_english());
        eprintln!(
            "dictation: recognizer {} ({})",
            recognizer.locale_id(),
            if on_device {
                "on this Mac"
            } else {
                "Apple's servers"
            }
        );
        self.begin_listening(Box::new(engine::SpeechSource::new(recognizer, on_device)));
    }

    /// Asks once whether speech may go to Apple's servers (remembered when
    /// the user agrees).
    fn allow_server(&self, language: &str) -> bool {
        let defaults = crate::prefs::defaults();
        if defaults.boolForKey(&NSString::from_str(KEY_ALLOW_SERVER)) {
            return true;
        }
        let answer = self.alert(
            &format!("{language} can’t be recognized on this Mac."),
            "To dictate in this language, what you say is sent to Apple to be \
             transcribed. Your notes are never sent. You’ll only be asked once.",
            &["Use Apple’s Servers", "Cancel"],
        );
        if answer == 0 {
            defaults.setBool_forKey(true, &NSString::from_str(KEY_ALLOW_SERVER));
            true
        } else {
            false
        }
    }

    fn begin_listening(&self, mut source: Box<dyn TranscriptSource>) {
        let session = self.session();
        *self.ivars().transcript.borrow_mut() = Transcript::default();
        self.ivars().strikes.set(0);
        if let Err(why) = source.start(session) {
            source.cancel();
            self.set_state(State::Idle);
            self.alert("Dictation couldn’t start.", &why, &["OK"]);
            return;
        }
        *self.ivars().source.borrow_mut() = Some(source);
        self.set_state(State::Listening);
        self.start_timer();
        self.install_escape_monitor();
        self.refresh_capsule();
        eprintln!("dictation: listening (session {session})");
    }

    // ----- Events -----------------------------------------------------------

    pub fn on_event(&self, session: u64, event: SourceEvent) {
        let state = self.state();
        if session != self.session() || !matches!(state, State::Listening | State::Finishing) {
            return; // A stopped session's late result.
        }
        let now = self.now();
        let mut ended = None;
        {
            let mut t = self.ivars().transcript.borrow_mut();
            match &event {
                SourceEvent::Began(id) => t.began(*id, now),
                SourceEvent::Partial(id, text) => {
                    if t.partial(*id, text, now) {
                        self.ivars().strikes.set(0);
                    }
                }
                SourceEvent::Final(id, text) => {
                    if t.finish(*id, Some(text)) {
                        ended = Some(*id);
                    }
                }
                SourceEvent::Ended { segment, error } => {
                    let quick = t
                        .began_at(*segment)
                        .is_some_and(|b| now - b < QUICK_FAILURE_SECONDS)
                        && t.text_of(*segment).is_none_or(|s| s.trim().is_empty());
                    if t.finish(*segment, None) {
                        ended = Some(*segment);
                        if let Some(error) = error {
                            eprintln!("dictation: segment {segment} ended: {error}");
                            if quick && state == State::Listening {
                                self.ivars().strikes.set(self.ivars().strikes.get() + 1);
                            }
                        }
                    }
                }
                SourceEvent::Failed(_) => {}
            }
        }
        if let SourceEvent::Failed(why) = event {
            self.finish_now();
            self.alert("Dictation stopped.", &why, &["OK"]);
            return;
        }
        if self.ivars().strikes.get() >= MAX_STRIKES {
            let last = match &event {
                SourceEvent::Ended { error: Some(e), .. } => e.clone(),
                _ => String::new(),
            };
            self.finish_now();
            self.alert(
                "Dictation stopped.",
                &format!("Speech recognition keeps failing. {last}"),
                &["OK"],
            );
            return;
        }
        if let Some(id) = ended {
            self.with_source(|s| s.segment_ended(id));
        }
        // Commits happen on the tick (one per run-loop pass = one undo step).
        self.refresh_capsule();
    }

    /// The periodic check: rotate, give up on silent segments, commit one
    /// final segment, finish.
    pub fn tick(&self) {
        let now = self.now();
        if self.state() == State::Listening {
            let due = {
                let mut t = self.ivars().transcript.borrow_mut();
                let due = t.rotation_due(now);
                if due.is_some() {
                    t.rotated(now);
                }
                due
            };
            if let Some(why) = due {
                let mut c = self.counters();
                match why {
                    Rotation::Pause => c.pause_rotations += 1,
                    Rotation::Long => c.long_rotations += 1,
                }
                self.ivars().counters.set(c);
                self.with_source(|s| s.rotate());
            }
        }
        let expired = self
            .ivars()
            .transcript
            .borrow_mut()
            .expire(now, FINAL_TIMEOUT_SECONDS);
        for id in expired {
            eprintln!("dictation: segment {id} gave no final result; keeping its words");
            self.with_source(|s| s.segment_ended(id));
        }
        self.commit_ready();
        self.maybe_finished();
        if self.state() == State::Finishing && now >= self.ivars().finish_deadline.get() {
            eprintln!("dictation: final result timed out; keeping the last words");
            self.drain_and_reset(true);
            return;
        }
        self.refresh_capsule();
    }

    /// Simulated time (self-test).
    pub fn set_clock(&self, now: Option<f64>) {
        self.ivars().clock.set(now);
    }

    /// Use the scripted source (self-test).
    pub fn set_fake(&self, on: bool) {
        self.ivars().fake.set(on);
    }

    // ----- Committing -------------------------------------------------------

    /// Commits the oldest final segment, if one is ready.
    fn commit_ready(&self) {
        if editor_composing() {
            return; // Try again on the next tick.
        }
        let ready = self.ivars().transcript.borrow_mut().take_ready();
        if let Some(raw) = ready {
            self.insert(&raw);
        }
    }

    fn voice_options(&self) -> VoiceOptions {
        if self.ivars().english.get() {
            VoiceOptions::default()
        } else {
            VoiceOptions {
                remove_fillers: false,
                spoken_markdown: false,
            }
        }
    }

    fn insert(&self, raw: &str) {
        if raw.trim().is_empty() {
            return;
        }
        let opts = self.voice_options();
        let mut inserted = false;
        with_app(|app| {
            if let Some(editor) = app.editor() {
                inserted = insert_segment(&editor.text_view, raw, &opts);
            }
        });
        if inserted {
            let mut c = self.counters();
            c.committed += 1;
            self.ivars().counters.set(c);
            selftest::note_commit();
        }
    }

    // ----- Stopping ---------------------------------------------------------

    /// The app was deactivated.
    pub fn resigned(&self) {
        if self.state() == State::Listening {
            eprintln!("dictation: app deactivated; stopping");
            self.stop_gracefully();
        }
    }

    /// Stops the audio and waits (briefly) for the last final results.
    pub fn stop_gracefully(&self) {
        if self.state() != State::Listening {
            return;
        }
        self.set_state(State::Finishing);
        self.ivars()
            .finish_deadline
            .set(self.now() + FINISH_TIMEOUT_SECONDS);
        self.remove_escape_monitor();
        self.with_source(|s| s.stop());
        eprintln!("dictation: stopping");
        self.maybe_finished();
        self.refresh_capsule();
    }

    /// Commits whatever was heard so far and stops at once.
    pub fn finish_now(&self) {
        if self.state() == State::Idle {
            return;
        }
        self.drain_and_reset(true);
    }

    /// Ends the session: optionally commits all uncommitted text (in one
    /// pass), cancels the source, hides the capsule.
    fn drain_and_reset(&self, commit: bool) {
        let state = self.state();
        self.set_state(State::Idle);
        // Late events of this session are dropped from now on.
        self.ivars().session.set(self.session() + 1);
        let source = self
            .ivars()
            .source
            .try_borrow_mut()
            .ok()
            .and_then(|mut s| s.take());
        if let Some(mut source) = source {
            source.cancel();
        }
        let texts = self.ivars().transcript.borrow_mut().drain_all();
        if commit && matches!(state, State::Listening | State::Finishing) {
            if editor_composing() {
                with_app(|app| {
                    if let Some(editor) = app.editor() {
                        editor.text_view.unmarkText();
                    }
                });
            }
            for raw in texts {
                self.insert(&raw);
            }
        }
        self.stop_timer();
        self.remove_escape_monitor();
        if let Some(capsule) = self.capsule() {
            capsule.hide();
        }
        if state != State::Idle {
            eprintln!("dictation: stopped");
        }
    }

    /// Finishing and nothing left to wait for: done.
    fn maybe_finished(&self) {
        if self.state() != State::Finishing {
            return;
        }
        let settled = {
            let t = self.ivars().transcript.borrow();
            t.is_settled() || (!t.has_open() && editor_composing())
        };
        if settled {
            self.drain_and_reset(true);
        }
    }

    // ----- UI ---------------------------------------------------------------

    fn refresh_capsule(&self) {
        let Some(capsule) = self.capsule() else {
            return;
        };
        match self.state() {
            State::Listening | State::Finishing => {
                let text = self.ivars().transcript.borrow().pending_text();
                let mut font_size = crate::fonts::BODY_FONT_SIZE;
                let mut measure = None;
                with_app(|app| {
                    font_size = app.font_size();
                    measure = app.editor().map(|e| e.layout().measure);
                });
                capsule.show(&text, font_size, measure);
            }
            State::Idle | State::Authorizing => capsule.hide(),
        }
    }

    /// The capsule's state, for self-checks: (visible, text shown).
    pub fn capsule_state(&self) -> (bool, String) {
        self.capsule()
            .map(|c| (c.is_visible(), c.text()))
            .unwrap_or_default()
    }

    fn start_timer(&self) {
        self.stop_timer();
        if self.ivars().fake.get() {
            return; // The self-test script ticks on its own (simulated) clock.
        }
        let block = RcBlock::new(|_timer: NonNull<NSTimer>| with_dictation(Dictation::tick));
        // SAFETY: the block captures nothing (Send); a scheduled timer
        // fires on the current (main) run loop. The run loop and our ivar
        // retain it until `stop_timer` invalidates it.
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_repeats_block(TICK_SECONDS, true, &block)
        };
        *self.ivars().timer.borrow_mut() = Some(timer);
    }

    fn stop_timer(&self) {
        if let Some(timer) = self.ivars().timer.borrow_mut().take() {
            timer.invalidate();
        }
    }

    /// Esc stops dictation while the editor has focus (and no input method
    /// composition, which Esc cancels instead).
    fn install_escape_monitor(&self) {
        self.remove_escape_monitor();
        let block = RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: AppKit passes a valid event for the duration of the call.
            let e = unsafe { event.as_ref() };
            let plain = !e.modifierFlags().intersects(
                NSEventModifierFlags::Command
                    | NSEventModifierFlags::Option
                    | NSEventModifierFlags::Control
                    | NSEventModifierFlags::Shift,
            );
            if e.keyCode() == ESCAPE_KEY_CODE && plain && escape_stops() {
                with_dictation(Dictation::stop_gracefully);
                return std::ptr::null_mut();
            }
            event.as_ptr()
        });
        // SAFETY: the handler returns the event it was given or nil, as
        // documented; a local monitor runs on the main thread.
        let monitor = unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &block)
        };
        *self.ivars().escape_monitor.borrow_mut() = monitor;
    }

    fn remove_escape_monitor(&self) {
        if let Some(monitor) = self.ivars().escape_monitor.borrow_mut().take() {
            // SAFETY: `monitor` was returned by `addLocalMonitor…` and is
            // removed once.
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
    }

    fn set_language(&self, id: Option<String>) {
        let defaults = crate::prefs::defaults();
        let key = NSString::from_str(KEY_LOCALE);
        match &id {
            Some(id) => {
                // SAFETY: an NSString is a valid property-list value.
                unsafe { defaults.setObject_forKey(Some(&NSString::from_str(id)), &key) };
            }
            None => defaults.removeObjectForKey(&key),
        }
        eprintln!(
            "dictation: language {}",
            id.as_deref().unwrap_or("system default")
        );
        // A running session switches over: keep what was said, restart.
        if self.state() != State::Idle {
            self.finish_now();
            self.start();
        }
    }

    fn validate(&self, item: &NSMenuItem) -> bool {
        let Some(action) = item.action() else {
            return true;
        };
        if action == sel!(toggleDictation:) {
            let active = self.state() != State::Idle;
            item.setTitle(&NSString::from_str(if active {
                TITLE_STOP
            } else {
                TITLE_START
            }));
            if active {
                return true;
            }
            let mut ok = false;
            with_app(|app| {
                ok = app.editor().is_some() && !app.preview().is_some_and(|p| p.is_visible());
            });
            return ok;
        }
        if action == sel!(chooseDictationLanguage:) {
            let id = item
                .representedObject()
                .and_then(|o| o.downcast::<NSString>().ok())
                .map(|s| s.to_string());
            item.setState(if id == stored_locale() {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
        true
    }

    /// Alert through the app delegate (scripted under the self-tests).
    fn alert(&self, message: &str, info: &str, buttons: &[&str]) -> usize {
        let mut answer = buttons.len().saturating_sub(1);
        with_app(|app| answer = app.alert(message, info, buttons, 0));
        answer
    }

    /// Permission denied: explain, offer System Settings.
    fn denied(&self, message: &str, info: &str, settings_url: &str) {
        if self.alert(message, info, &["Open System Settings", "Cancel"]) == 0 {
            if let Some(url) = NSURL::URLWithString(&NSString::from_str(settings_url)) {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
        }
    }
}

/// Is an input method composing in the editor?
fn editor_composing() -> bool {
    let mut composing = false;
    with_app(|app| {
        composing = app.editor().is_some_and(|e| e.text_view.hasMarkedText());
    });
    composing
}

/// Esc stops dictation only when the editor is the key window's first
/// responder (not the find bar) and nothing is being composed.
fn escape_stops() -> bool {
    let mut ok = false;
    with_app(|app| {
        let (Some(editor), Some(window)) = (app.editor(), app.window()) else {
            return;
        };
        let is_editor = window.firstResponder().is_some_and(|r| {
            std::ptr::eq(
                &*r as *const _ as *const AnyObject,
                &*editor.text_view as *const PursionTextView as *const AnyObject,
            )
        });
        ok = window.isKeyWindow() && is_editor && !editor.text_view.hasMarkedText();
    });
    ok
}

/// Inserts one final segment at the end of the selection as its own undo
/// step. Returns false when nothing was inserted.
pub fn insert_segment(view: &PursionTextView, raw: &str, opts: &VoiceOptions) -> bool {
    let string = view.string();
    let len = string.length();
    let selection = view.selectedRange();
    let at = (selection.location + selection.length).min(len);
    let start = at.saturating_sub(BEFORE_CONTEXT_UNITS);
    // Never start the context inside a surrogate pair or a composed
    // character sequence.
    let start = if start > 0 {
        string
            .rangeOfComposedCharacterSequenceAtIndex(start)
            .location
            .min(at)
    } else {
        0
    };
    let before = string
        .substringWithRange(NSRange::new(start, at - start))
        .to_string();
    let text = process_segment(&before, raw, opts);
    if text.is_empty() {
        return false;
    }
    // Its own top-level undo group. With `groupsByEvent`, a group begun at
    // level 0 would nest inside an automatic group that only closes after
    // the next *event*; while you just talk there are none, so every
    // segment would pile into one undo step. Inside a group that is already
    // open (typing in the same pass) the segment joins it.
    let undo = view.undoManager();
    let own_group = undo.as_ref().filter(|u| u.groupingLevel() == 0);
    let by_event = own_group.is_some_and(|u| u.groupsByEvent());
    if let Some(undo) = own_group {
        undo.setGroupsByEvent(false);
        undo.beginUndoGrouping();
    }
    view.breakUndoCoalescing();
    // SAFETY: the inserted object is an NSString, as the protocol expects;
    // the replacement range is an empty range inside the text.
    unsafe {
        view.insertText_replacementRange(&NSString::from_str(&text), NSRange::new(at, 0));
    }
    view.breakUndoCoalescing();
    if let Some(undo) = &undo {
        undo.setActionName(&NSString::from_str("Dictation"));
    }
    if let Some(undo) = own_group {
        undo.endUndoGrouping();
        undo.setGroupsByEvent(by_event);
    }
    true
}

/// Fills Edit › Dictation Language: the system language, then every locale
/// the recognizer supports, by name. Built once; check marks come from
/// validation.
fn fill_language_menu(d: &Dictation, menu: &NSMenu) {
    if menu.numberOfItems() > 0 {
        return;
    }
    let mtm = d.mtm();
    let add = |title: &str, id: Option<&str>| {
        // SAFETY: `d` implements the action; the item holds it weakly and
        // the controller lives for the process.
        let item = unsafe {
            let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(sel!(chooseDictationLanguage:)),
                &NSString::from_str(""),
            );
            item.setTarget(Some(d));
            item
        };
        if let Some(id) = id {
            // SAFETY: any object may be represented; an NSString is immutable.
            unsafe { item.setRepresentedObject(Some(&NSString::from_str(id))) };
        }
        menu.addItem(&item);
    };
    add("System Language", None);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    let current = NSLocale::currentLocale();
    let mut locales: Vec<(String, String)> = engine::supported_locale_ids()
        .into_iter()
        .map(|id| {
            let name = current
                .localizedStringForLocaleIdentifier(&NSString::from_str(&id))
                .to_string();
            // A locale macOS has no name for shows its identifier.
            let name = if name.trim().is_empty() {
                id.clone()
            } else {
                name
            };
            (name, id)
        })
        .collect();
    locales.sort();
    for (name, id) in &locales {
        add(name, Some(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_commit_in_order() {
        let mut t = Transcript::default();
        t.began(1, 0.0);
        t.partial(1, "alpha", 0.5);
        t.began(2, 1.0);
        t.partial(2, "beta", 1.2);
        assert!(t.finish(2, Some("Beta.")));
        assert_eq!(t.take_ready(), None, "segment 1 is still open");
        assert_eq!(t.pending_text(), "alpha Beta.");
        assert!(t.finish(1, Some("Alpha.")));
        assert_eq!(t.take_ready().as_deref(), Some("Alpha."));
        assert_eq!(t.take_ready().as_deref(), Some("Beta."));
        assert_eq!(t.take_ready(), None);
        assert!(t.is_settled());
    }

    #[test]
    fn ended_keeps_last_partial_and_finishes_once() {
        let mut t = Transcript::default();
        t.began(1, 0.0);
        t.partial(1, "half a sentence", 1.0);
        assert!(t.finish(1, None));
        assert!(!t.finish(1, Some("ignored")), "a segment ends once");
        assert!(!t.partial(1, "late", 2.0));
        assert_eq!(t.take_ready().as_deref(), Some("half a sentence"));
    }

    #[test]
    fn empty_final_keeps_the_partial() {
        let mut t = Transcript::default();
        t.began(1, 0.0);
        t.partial(1, "keep me", 1.0);
        assert!(!t.partial(1, "", 1.5), "empty partials are ignored");
        t.finish(1, Some(""));
        assert_eq!(t.take_ready().as_deref(), Some("keep me"));
    }

    #[test]
    fn rotates_after_a_pause_with_text_only() {
        let mut t = Transcript::default();
        t.began(1, 0.0);
        assert_eq!(t.rotation_due(10.0), None, "silence alone does not rotate");
        t.partial(1, "hello", 10.0);
        assert_eq!(t.rotation_due(10.0 + PAUSE_SECONDS - 0.1), None);
        assert_eq!(t.rotation_due(10.0 + PAUSE_SECONDS), Some(Rotation::Pause));
        t.rotated(12.0);
        assert_eq!(
            t.rotation_due(100.0),
            None,
            "no rotation until the next begins"
        );
    }

    #[test]
    fn long_segments_end_at_a_short_pause_or_the_limit() {
        let mut t = Transcript::default();
        t.began(1, 0.0);
        t.partial(1, "talking", SOFT_SEGMENT_SECONDS);
        assert_eq!(t.rotation_due(SOFT_SEGMENT_SECONDS + 0.1), None);
        assert_eq!(
            t.rotation_due(SOFT_SEGMENT_SECONDS + SHORT_PAUSE_SECONDS),
            Some(Rotation::Long)
        );
        let mut t = Transcript::default();
        t.began(1, 0.0);
        assert_eq!(
            t.rotation_due(MAX_SEGMENT_SECONDS),
            Some(Rotation::Long),
            "even silent"
        );
    }

    #[test]
    fn long_session_rotates_before_the_task_limit() {
        // 130 s of continuous speech (a partial every second, never a
        // pause): segments end at MAX_SEGMENT_SECONDS, well before the
        // ~60 s limit, and every word is committed exactly once.
        let mut t = Transcript::default();
        let mut next = 1;
        t.began(next, 0.0);
        let mut current = next;
        let mut rotations = 0;
        let mut words: Vec<String> = Vec::new();
        let mut seg_words: Vec<String> = Vec::new();
        let mut committed = Vec::new();
        for s in 1..=130 {
            let now = f64::from(s);
            seg_words.push(format!("w{s}"));
            words.push(format!("w{s}"));
            t.partial(current, &seg_words.join(" "), now);
            if let Some(why) = t.rotation_due(now) {
                assert_eq!(why, Rotation::Long);
                let began = t.began_at(current).unwrap_or(0.0);
                assert!(now - began < 60.0, "rotated before the limit");
                t.rotated(now);
                t.finish(current, Some(&seg_words.join(" ")));
                seg_words.clear();
                rotations += 1;
                next += 1;
                current = next;
                t.began(current, now);
            }
            while let Some(text) = t.take_ready() {
                committed.push(text);
            }
        }
        t.finish(current, Some(&seg_words.join(" ")));
        while let Some(text) = t.take_ready() {
            committed.push(text);
        }
        assert_eq!(rotations, 2);
        assert_eq!(committed.join(" "), words.join(" "));
    }

    #[test]
    fn restarted_hypothesis_keeps_the_dropped_words() {
        let mut t = Transcript::default();
        t.began(1, 0.0);
        t.partial(1, "The first sentence is here.", 1.0);
        t.partial(1, "And", 3.0);
        t.partial(1, "And then", 3.5);
        assert_eq!(t.pending_text(), "The first sentence is here. And then");
        t.finish(1, Some("And then more."));
        assert_eq!(
            t.take_ready().as_deref(),
            Some("The first sentence is here. And then more.")
        );
        // A final that repeats everything replaces the kept words.
        t.began(2, 4.0);
        t.partial(2, "One two three four.", 5.0);
        t.partial(2, "Five", 7.0);
        t.finish(2, Some("One two three four. Five six."));
        assert_eq!(
            t.take_ready().as_deref(),
            Some("One two three four. Five six.")
        );
    }

    #[test]
    fn revisions_are_not_restarts() {
        assert!(!is_restart("I scream for", "Ice cream for"));
        assert!(!is_restart("the quick brown fox", "the quick"));
        assert!(!is_restart("one two", "x"));
        assert!(is_restart("the quick brown fox jumps", "over"));
    }

    #[test]
    fn silent_rotated_segments_expire() {
        let mut t = Transcript::default();
        t.began(1, 0.0);
        t.partial(1, "words", 1.0);
        t.rotated(3.0);
        t.began(2, 3.0);
        assert!(t
            .expire(3.0 + FINAL_TIMEOUT_SECONDS - 0.1, FINAL_TIMEOUT_SECONDS)
            .is_empty());
        assert_eq!(
            t.expire(3.0 + FINAL_TIMEOUT_SECONDS, FINAL_TIMEOUT_SECONDS),
            vec![1]
        );
        assert_eq!(t.take_ready().as_deref(), Some("words"));
        assert!(
            t.expire(100.0, FINAL_TIMEOUT_SECONDS).is_empty(),
            "the current one never expires"
        );
    }

    #[test]
    fn drain_all_returns_everything_in_order() {
        let mut t = Transcript::default();
        t.began(3, 0.0);
        t.partial(3, "three", 0.0);
        t.began(4, 0.0);
        t.partial(4, "  ", 0.0);
        t.began(5, 0.0);
        t.finish(5, Some("five"));
        assert_eq!(t.drain_all(), vec!["three", "five"]);
        assert!(t.is_settled());
    }

    #[test]
    fn late_events_for_committed_segments_are_ignored() {
        let mut t = Transcript::default();
        t.began(1, 0.0);
        t.partial(1, "hello world", 1.0);
        t.rotated(2.0);
        t.began(2, 2.0);
        t.partial(2, "Next words.", 3.0);
        // No final for segment 1 in time: it expires and commits.
        t.expire(2.0 + FINAL_TIMEOUT_SECONDS, FINAL_TIMEOUT_SECONDS);
        assert_eq!(t.take_ready().as_deref(), Some("hello world"));
        // A final and a partial the recognizer had already queued.
        assert!(!t.finish(1, Some("hello world.")), "late final");
        assert!(!t.partial(1, "hello", 8.0), "late partial");
        t.began(1, 8.0);
        assert!(!t.finish(1, None), "late began cannot reopen it either");
        assert!(t.finish(2, Some("Next words.")));
        assert_eq!(t.take_ready().as_deref(), Some("Next words."));
        assert!(!t.has_open());
        assert!(t.is_settled());
    }

    #[test]
    fn events_for_unknown_segments_are_ignored() {
        let mut t = Transcript::default();
        assert!(!t.partial(7, "orphan", 0.0));
        assert!(!t.finish(7, Some("orphan")));
        assert!(t.is_settled());
    }
}
