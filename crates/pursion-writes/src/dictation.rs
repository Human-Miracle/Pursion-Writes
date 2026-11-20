//! In-app dictation ("speak and it writes"): Edit › Start Voice Dictation
//! (⇧⌘D) listens through the microphone and writes what you say at the
//! caret, using Apple's speech recognition (on this Mac when the language
//! supports it).
//!
//! # Pieces
//!
//! * [`TranscriptSource`]: where recognized text comes from. The real one
//!   is [`engine::SpeechSource`] (`SFSpeechRecognizer` fed by an
//!   `AVAudioEngine` input tap); the self-test uses a scripted fake
//!   ([`selftest`]). A source delivers [`SourceEvent`]s through
//!   [`deliver`], which always hops to the main queue.
//! * [`Transcript`]: pure bookkeeping of the source's *segments* (one
//!   recognition task each): their volatile text, which ones are final,
//!   and when to start the next one. Unit-tested without AppKit.
//! * [`Dictation`]: the main-thread controller (an Objective-C object, so it
//!   can be the target of its menu items and the language submenu's
//!   delegate). It asks for permissions, owns the source, commits final
//!   segments into the text view and drives the capsule.
//! * [`capsule::Capsule`]: the small floating capsule at the bottom centre of
//!   the editor: a softly pulsing caret-blue dot plus, while you speak, the
//!   words recognized so far (greyed, at most two lines). Volatile text is
//!   only ever shown there, never written into the document.
//!
//! # Long sessions
//!
//! A recognition task is limited to about a minute, and it delivers one
//! final result at its end. Dictation therefore runs as a chain of
//! segments on one audio engine: a segment is ended (its request gets
//! `endAudio`, its final result follows) after a pause of
//! [`PAUSE_SECONDS`] once it has text, or when it is [`MAX_SEGMENT_SECONDS`]
//! old, and the next segment's request takes over the audio tap first, so
//! no audio is lost. A segment the recognizer ends by itself (a final
//! result or an error) is followed by a new one too. Final texts are
//! committed strictly in segment order.
//!
//! # Committing text
//!
//! Each final segment goes through
//! [`process_segment`](crate::dictation_text::process_segment) (spacing,
//! capitalisation, filler words, spoken Markdown) and is inserted with
//! `insertText:replacementRange:` at the end of the selection (a selection
//! is never replaced), so it takes the normal path: undo registration,
//! storage delegate -> `Document` -> highlighter -> autosave. Undo
//! coalescing is broken around every insertion and at most one segment is
//! committed per run-loop pass, so each segment is its own undo step.
//! Nothing is committed while an input method has marked text.
//!
//! # Stopping
//!
//! ⇧⌘D again, Esc (when the editor has focus and no composition is in
//! progress), switching to another app and showing the preview stop
//! *gracefully*: the audio stops, the last final result is awaited (up to
//! [`FINISH_TIMEOUT_SECONDS`]) and committed. Switching notes, closing the
//! window and quitting stop *immediately* (`finish_now`, called before the
//! save that precedes the switch): the words recognized so far are
//! committed as they are, then the source is cancelled and any late
//! result is dropped. We stop when the app is deactivated on purpose: a
//! conversation held while working in another app must not end up in the
//! note.
//!
//! # Settings
//!
//! `pursion.dictationLocale` (a locale identifier; absent = the system
//! dictation language), `pursion.dictationAllowServer` (set once the user
//! agreed to Apple's servers for a language without on-device support),
//! `pursion.dictationRemoveFillers` and `pursion.dictationSpokenMarkdown`
//! (both on by default). `PURSION_DICTATION_SELFTEST=1` runs [`selftest`].

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::time::Instant;

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly, Message,
};
use objc2_app_kit::{
    NSApplication, NSControlStateValueOff, NSControlStateValueOn, NSEvent, NSEventMask,
    NSEventModifierFlags, NSMenu, NSMenuDelegate, NSMenuItem, NSMenuItemValidation,
    NSTextInputClient, NSViewFrameDidChangeNotification, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSLocale, NSNotFound, NSNotification, NSNotificationCenter, NSObject, NSRange,
    NSString, NSTimer, NSURL, NSUserDefaults,
};

use crate::delegate::{with_app, AppDelegate};
use crate::dictation_text::{process_segment, VoiceOptions};
use crate::text_view::PursionTextView;
use crate::theme::Theme;

mod capsule;
mod engine;
pub mod selftest;

/// A segment with text is ended after this much quiet (no new partial).
pub const PAUSE_SECONDS: f64 = 1.5;
/// A segment is ended at this age at the latest (tasks stop at ~60 s).
pub const MAX_SEGMENT_SECONDS: f64 = 50.0;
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
const KEY_REMOVE_FILLERS: &str = "pursion.dictationRemoveFillers";
const KEY_SPOKEN_MARKDOWN: &str = "pursion.dictationSpokenMarkdown";

const TITLE_START: &str = "Start Voice Dictation";
const TITLE_STOP: &str = "Stop Voice Dictation";

const SETTINGS_MICROPHONE: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";
const SETTINGS_SPEECH: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_SpeechRecognition";

// ----- Sources --------------------------------------------------------------

/// What a [`TranscriptSource`] reports (always handled on the main thread).
/// Every segment begins with `Began` and ends with exactly one `Final` or
/// `Ended`; events of one segment arrive in order.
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
    /// `segment` ended (final or error). If it was the current one, the
    /// source starts the next segment unless it is stopping.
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
    text: String,
    done: bool,
    began: f64,
    changed: f64,
}

/// Segments of one dictation session: volatile text, finished state and
/// rotation timing. Times are seconds on any monotonic clock.
#[derive(Debug, Default)]
pub struct Transcript {
    segments: BTreeMap<u64, Segment>,
    /// The segment receiving audio now (not ended, not rotated away).
    current: Option<u64>,
}

impl Transcript {
    /// A segment started at `now`.
    pub fn began(&mut self, id: u64, now: f64) {
        self.segments.entry(id).or_insert(Segment {
            began: now,
            changed: now,
            ..Segment::default()
        });
        if self.current.is_none_or(|c| id > c) {
            self.current = Some(id);
        }
    }

    /// New volatile text; returns true when it changed anything.
    pub fn partial(&mut self, id: u64, text: &str, now: f64) -> bool {
        let seg = self.segments.entry(id).or_insert(Segment {
            began: now,
            ..Segment::default()
        });
        if seg.done || seg.text == text {
            return false;
        }
        seg.text = text.to_owned();
        seg.changed = now;
        true
    }

    /// The segment ended: with its final text, or (`None`) keeping its last
    /// partial. Returns false when it had already ended.
    pub fn finish(&mut self, id: u64, text: Option<&str>) -> bool {
        let seg = self.segments.entry(id).or_default();
        if seg.done {
            return false;
        }
        if let Some(text) = text {
            seg.text = text.to_owned();
        }
        seg.done = true;
        if self.current == Some(id) {
            self.current = None;
        }
        true
    }

    /// Text of a segment (self-checks, strikes).
    pub fn text_of(&self, id: u64) -> Option<&str> {
        self.segments.get(&id).map(|s| s.text.as_str())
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
        let text = seg.text.clone();
        self.segments.remove(&id);
        Some(text)
    }

    /// Everything not committed yet, in order, final or not (finish now).
    pub fn drain_all(&mut self) -> Vec<String> {
        self.current = None;
        std::mem::take(&mut self.segments)
            .into_values()
            .map(|s| s.text)
            .filter(|t| !t.trim().is_empty())
            .collect()
    }

    /// The uncommitted text, for the capsule.
    pub fn pending_text(&self) -> String {
        let parts: Vec<&str> = self
            .segments
            .values()
            .map(|s| s.text.trim())
            .filter(|t| !t.is_empty())
            .collect();
        parts.join(" ")
    }

    /// No segment is open or uncommitted.
    pub fn is_settled(&self) -> bool {
        self.segments.is_empty()
    }

    /// Is a segment still waiting for its final result?
    pub fn has_open(&self) -> bool {
        self.segments.values().any(|s| !s.done)
    }

    /// Should the current segment end now? After a pause once it has text,
    /// or at [`MAX_SEGMENT_SECONDS`].
    pub fn should_rotate(&self, now: f64) -> bool {
        let Some(seg) = self.current.and_then(|id| self.segments.get(&id)) else {
            return false;
        };
        now - seg.began >= MAX_SEGMENT_SECONDS
            || (!seg.text.trim().is_empty() && now - seg.changed >= PAUSE_SECONDS)
    }

    /// The current segment was told to end; no rotation until the next one
    /// begins.
    pub fn rotated(&mut self) {
        self.current = None;
    }
}

// ----- Controller -----------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    /// Waiting for permission replies or the server question.
    Authorizing,
    Listening,
    /// Audio stopped; waiting for the last final results.
    Finishing,
}

/// Counters for self-checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub rotations: u32,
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
    /// Self-test: simulated time instead of the monotonic clock.
    clock: Cell<Option<f64>>,
    /// Self-test: use the scripted source and skip permissions.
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
        // representedObject is the locale identifier (or nil for the system
        // default).
        #[unsafe(method(chooseDictationLanguage:))]
        fn choose_language_action(&self, sender: Option<&NSMenuItem>) {
            let id = sender
                .and_then(|item| item.representedObject())
                .and_then(|o| o.downcast::<NSString>().ok())
                .map(|s| s.to_string());
            self.set_language(id);
        }

        // SAFETY: action-method signature, as above.
        #[unsafe(method(toggleRemoveFillers:))]
        fn toggle_remove_fillers(&self, _sender: Option<&AnyObject>) {
            let on = !voice_options().remove_fillers;
            store_bool(KEY_REMOVE_FILLERS, on);
        }

        // SAFETY: action-method signature, as above.
        #[unsafe(method(toggleSpokenMarkdown:))]
        fn toggle_spoken_markdown(&self, _sender: Option<&AnyObject>) {
            let on = !voice_options().spoken_markdown;
            store_bool(KEY_SPOKEN_MARKDOWN, on);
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

/// Edit menu items: Start Voice Dictation (⇧⌘D), Dictation Language ▸,
/// Remove Filler Words, Spoken Markdown. Targets: the shared controller.
pub fn menu_items(mtm: MainThreadMarker) -> Vec<Retained<NSMenuItem>> {
    let d = shared(mtm);
    let item = |title: &str, action: Sel, key: &str| {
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
    let toggle = item(TITLE_START, sel!(toggleDictation:), "d");
    toggle.setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Shift);

    // Filled on open (`menuNeedsUpdate:`): asking the recognizer for its
    // locales loads the Speech framework, which launch does not need.
    let languages = NSMenu::initWithTitle(
        NSMenu::alloc(mtm),
        &NSString::from_str("Dictation Language"),
    );
    languages.setDelegate(Some(ProtocolObject::from_ref(&*d)));
    let language_item = NSMenuItem::new(mtm);
    language_item.setTitle(&NSString::from_str("Dictation Language"));
    language_item.setSubmenu(Some(&languages));

    vec![
        toggle,
        language_item,
        item("Remove Filler Words", sel!(toggleRemoveFillers:), ""),
        item("Spoken Markdown", sel!(toggleSpokenMarkdown:), ""),
    ]
}

/// Creates the capsule over the editor and wires the editor-related
/// pieces. Call once, after the editor exists.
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
/// commits the words recognized so far and stops at once.
pub fn finish_now() {
    with_dictation(Dictation::finish_now);
}

/// A new document is being shown: stop without committing anything (the
/// switch already went through [`finish_now`]).
pub fn cancel() {
    with_dictation(|d| {
        if d.state() != State::Idle {
            d.drain_and_reset(false);
        }
    });
}

/// The app is being deactivated: stop gracefully (see the module docs).
pub fn app_resigned() {
    with_dictation(|d| {
        if d.state() == State::Listening {
            eprintln!("dictation: app deactivated; stopping");
            d.stop_gracefully();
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
            if let Ok(mut source) = d.ivars().source.try_borrow_mut() {
                if let Some(source) = source.as_mut() {
                    source.audio_changed();
                }
            }
        }
    });
}

/// The persisted voice options.
pub fn voice_options() -> VoiceOptions {
    let defaults = NSUserDefaults::standardUserDefaults();
    let flag = |key: &str, default: bool| {
        let key = NSString::from_str(key);
        if defaults.objectForKey(&key).is_some() {
            defaults.boolForKey(&key)
        } else {
            default
        }
    };
    let base = VoiceOptions::default();
    VoiceOptions {
        remove_fillers: flag(KEY_REMOVE_FILLERS, base.remove_fillers),
        spoken_markdown: flag(KEY_SPOKEN_MARKDOWN, base.spoken_markdown),
    }
}

fn store_bool(key: &str, on: bool) {
    NSUserDefaults::standardUserDefaults().setBool_forKey(on, &NSString::from_str(key));
}

/// The chosen locale identifier (`None`: the system dictation language).
pub fn stored_locale() -> Option<String> {
    NSUserDefaults::standardUserDefaults()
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
            clock: Cell::new(None),
            fake: Cell::new(false),
        });
        // SAFETY: `-[NSObject init]` takes no arguments and returns `self`.
        unsafe { msg_send![super(this), init] }
    }

    pub fn state(&self) -> State {
        self.ivars().state.get()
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
            blocked = app.editor().is_none() || app.preview().is_some_and(|p| p.is_visible());
        });
        if blocked {
            return;
        }
        self.ivars().session.set(self.session() + 1);
        self.ivars().state.set(State::Authorizing);
        if self.ivars().fake.get() {
            self.begin_listening(Box::new(selftest::FakeSource));
            return;
        }
        if !engine::usage_descriptions_present() {
            self.ivars().state.set(State::Idle);
            self.alert(
                "Dictation needs the Pursion Writes app.",
                "This copy runs without the app bundle, so macOS cannot ask for the \
                 microphone. Build it with scripts/bundle.sh and open the app.",
                &["OK"],
            );
            return;
        }
        self.authorize(false);
    }

    /// Permission steps; re-entered on the main queue after each system
    /// prompt (`asked` = a prompt for the step just answered).
    fn authorize(&self, asked: bool) {
        if self.state() != State::Authorizing {
            return; // Stopped meanwhile.
        }
        let session = self.session();
        let again = move || {
            DispatchQueue::main().exec_async(move || {
                with_dictation(|d| {
                    if d.session() == session {
                        d.authorize(true);
                    }
                });
            });
        };
        match engine::speech_permission() {
            engine::Permission::Granted => {}
            engine::Permission::Undetermined if !asked => {
                engine::request_speech_permission(again);
                return;
            }
            _ => {
                self.ivars().state.set(State::Idle);
                self.denied(
                    "Pursion Writes isn't allowed to use speech recognition.",
                    "To dictate, allow Pursion Writes in System Settings › Privacy & \
                     Security › Speech Recognition.",
                    SETTINGS_SPEECH,
                );
                return;
            }
        }
        match engine::microphone_permission() {
            engine::Permission::Granted => {}
            engine::Permission::Undetermined if !asked => {
                engine::request_microphone_permission(again);
                return;
            }
            engine::Permission::Undetermined => {
                // The speech prompt was just answered; now ask for the mic.
                engine::request_microphone_permission(move || {
                    DispatchQueue::main().exec_async(move || {
                        with_dictation(|d| {
                            if d.session() == session {
                                d.after_microphone_prompt();
                            }
                        });
                    });
                });
                return;
            }
            _ => {
                self.ivars().state.set(State::Idle);
                self.denied(
                    "Pursion Writes isn't allowed to use the microphone.",
                    "To dictate, allow Pursion Writes in System Settings › Privacy & \
                     Security › Microphone.",
                    SETTINGS_MICROPHONE,
                );
                return;
            }
        }
        self.open_recognizer();
    }

    fn after_microphone_prompt(&self) {
        if self.state() != State::Authorizing {
            return;
        }
        if engine::microphone_permission() == engine::Permission::Granted {
            self.open_recognizer();
        } else {
            self.ivars().state.set(State::Idle);
            self.denied(
                "Pursion Writes isn't allowed to use the microphone.",
                "To dictate, allow Pursion Writes in System Settings › Privacy & \
                 Security › Microphone.",
                SETTINGS_MICROPHONE,
            );
        }
    }

    /// Permissions granted: pick the recognizer, ask about Apple's servers
    /// if this language cannot be recognized on this Mac, then listen.
    fn open_recognizer(&self) {
        let locale = stored_locale();
        let recognizer = match engine::Recognizer::new(locale.as_deref()) {
            Ok(r) => r,
            Err(why) => {
                self.ivars().state.set(State::Idle);
                self.alert("Dictation isn't available.", &why, &["OK"]);
                return;
            }
        };
        let on_device = recognizer.supports_on_device();
        if !on_device && !self.allow_server(&recognizer.language_name()) {
            self.ivars().state.set(State::Idle);
            return;
        }
        if self.state() != State::Authorizing {
            return; // Stopped while the question was up.
        }
        self.begin_listening(Box::new(engine::SpeechSource::new(recognizer, on_device)));
    }

    /// Asks once whether speech may go to Apple's servers (remembered when
    /// the user agrees).
    fn allow_server(&self, language: &str) -> bool {
        let defaults = NSUserDefaults::standardUserDefaults();
        if defaults.boolForKey(&NSString::from_str(KEY_ALLOW_SERVER)) {
            return true;
        }
        let answer = self.alert(
            &format!("{language} can't be recognized on this Mac."),
            "To dictate in this language, Pursion Writes sends what you say to Apple \
             to be transcribed. Your notes themselves are never sent.",
            &["Use Apple's Servers", "Cancel"],
        );
        if answer == 0 {
            store_bool(KEY_ALLOW_SERVER, true);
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
            self.ivars().state.set(State::Idle);
            self.alert("Dictation couldn't start.", &why, &["OK"]);
            return;
        }
        *self.ivars().source.borrow_mut() = Some(source);
        self.ivars().state.set(State::Listening);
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
                    if t.partial(*id, text, now) && !text.trim().is_empty() {
                        self.ivars().strikes.set(0);
                    }
                }
                SourceEvent::Final(id, text) => {
                    if t.finish(*id, Some(text)) {
                        ended = Some(*id);
                    }
                }
                SourceEvent::Ended { segment, error } => {
                    let quick = t.began_at(*segment).is_some_and(|b| now - b < QUICK_FAILURE_SECONDS)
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
            if let Ok(mut source) = self.ivars().source.try_borrow_mut() {
                if let Some(source) = source.as_mut() {
                    source.segment_ended(id);
                }
            }
        }
        self.commit_ready();
        self.maybe_finished();
        self.refresh_capsule();
    }

    /// The periodic check: rotate, commit, finish.
    pub fn tick(&self) {
        let now = self.now();
        if self.state() == State::Listening {
            let rotate = {
                let mut t = self.ivars().transcript.borrow_mut();
                let due = t.should_rotate(now);
                if due {
                    t.rotated();
                }
                due
            };
            if rotate {
                let mut c = self.counters();
                c.rotations += 1;
                self.ivars().counters.set(c);
                if let Ok(mut source) = self.ivars().source.try_borrow_mut() {
                    if let Some(source) = source.as_mut() {
                        source.rotate();
                    }
                }
            }
        }
        self.commit_ready();
        if self.state() == State::Finishing && now >= self.ivars().finish_deadline.get() {
            eprintln!("dictation: final result timed out; keeping the last words");
            self.drain_and_reset(true);
            return;
        }
        self.maybe_finished();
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

    /// Commits the oldest final segment, if one is ready (one per pass, so
    /// each is its own undo step).
    fn commit_ready(&self) {
        if editor_composing() {
            return; // Try again on the next tick.
        }
        let ready = self.ivars().transcript.borrow_mut().take_ready();
        if let Some(raw) = ready {
            self.insert(&raw);
        }
    }

    fn insert(&self, raw: &str) {
        if raw.trim().is_empty() {
            return;
        }
        let mut inserted = false;
        with_app(|app| {
            if let Some(editor) = app.editor() {
                inserted = insert_segment(&editor.text_view, raw, &voice_options());
            }
        });
        if inserted {
            let mut c = self.counters();
            c.committed += 1;
            self.ivars().counters.set(c);
        }
    }

    // ----- Stopping ---------------------------------------------------------

    /// Stops the audio and waits (briefly) for the last final results.
    pub fn stop_gracefully(&self) {
        if self.state() != State::Listening {
            return;
        }
        self.ivars().state.set(State::Finishing);
        self.ivars()
            .finish_deadline
            .set(self.now() + FINISH_TIMEOUT_SECONDS);
        self.remove_escape_monitor();
        if let Ok(mut source) = self.ivars().source.try_borrow_mut() {
            if let Some(source) = source.as_mut() {
                source.stop();
            }
        }
        eprintln!("dictation: stopping");
        self.maybe_finished();
        self.refresh_capsule();
    }

    /// Commits whatever was recognized so far and stops at once.
    pub fn finish_now(&self) {
        if self.state() == State::Idle {
            return;
        }
        self.drain_and_reset(true);
    }

    /// Ends the session: optionally commits all uncommitted text (in one
    /// go), cancels the source, hides the capsule.
    fn drain_and_reset(&self, commit: bool) {
        let state = self.state();
        self.ivars().state.set(State::Idle);
        // Late events of this session are dropped from now on.
        self.ivars().session.set(self.session() + 1);
        let source = self.ivars().source.try_borrow_mut().ok().and_then(|mut s| s.take());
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
            t.is_settled() || !t.has_open() && editor_composing()
        };
        if settled {
            self.drain_and_reset(true);
        }
    }

    // ----- UI ---------------------------------------------------------------

    fn refresh_capsule(&self) {
        let Some(capsule) = self.capsule() else { return };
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
        // documented; it only runs on the main thread (local monitor).
        let monitor =
            unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &block) };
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
        let defaults = NSUserDefaults::standardUserDefaults();
        let key = NSString::from_str(KEY_LOCALE);
        match &id {
            Some(id) => {
                // SAFETY: an NSString is a valid property-list value.
                unsafe { defaults.setObject_forKey(Some(&NSString::from_str(id)), &key) };
            }
            None => defaults.removeObjectForKey(&key),
        }
        eprintln!("dictation: language {}", id.as_deref().unwrap_or("system default"));
        // A running session switches over: keep what was said, restart.
        if self.state() != State::Idle {
            self.finish_now();
            self.start();
        }
    }

    fn validate(&self, item: &NSMenuItem) -> bool {
        let Some(action) = item.action() else { return true };
        let state = |on: bool| {
            item.setState(if on {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            })
        };
        if action == sel!(toggleDictation:) {
            let active = matches!(self.state(), State::Listening | State::Authorizing);
            item.setTitle(&NSString::from_str(if active { TITLE_STOP } else { TITLE_START }));
            if active {
                return true;
            }
            let mut ok = false;
            with_app(|app| {
                ok = app.editor().is_some() && !app.preview().is_some_and(|p| p.is_visible());
            });
            return ok;
        }
        if action == sel!(toggleRemoveFillers:) {
            state(voice_options().remove_fillers);
        } else if action == sel!(toggleSpokenMarkdown:) {
            state(voice_options().spoken_markdown);
        } else if action == sel!(chooseDictationLanguage:) {
            let chosen = stored_locale();
            let id = item
                .representedObject()
                .and_then(|o| o.downcast::<NSString>().ok())
                .map(|s| s.to_string());
            state(id == chosen);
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
        let first = window.firstResponder();
        let is_editor = first.is_some_and(|r| {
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
    let composed = string.rangeOfComposedCharacterSequencesForRange(NSRange::new(start, 0));
    let start = composed.location.min(at);
    let before = string
        .substringWithRange(NSRange::new(start, at - start))
        .to_string();
    let text = process_segment(&before, raw, opts);
    if text.is_empty() {
        return false;
    }
    view.breakUndoCoalescing();
    // SAFETY: the inserted object is an NSString, as the protocol expects;
    // the replacement range is an empty range inside the text.
    unsafe {
        view.insertText_replacementRange(&NSString::from_str(&text), NSRange::new(at, 0));
    }
    view.breakUndoCoalescing();
    if let Some(undo) = view.undoManager() {
        undo.setActionName(&NSString::from_str("Dictation"));
    }
    true
}

/// Fills Edit › Dictation Language: the system default, then every locale
/// the recognizer supports, by name.
fn fill_language_menu(d: &Dictation, menu: &NSMenu) {
    if menu.numberOfItems() > 0 {
        // Built once; check marks come from validation.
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
            item.setRepresentedObject(Some(&NSString::from_str(id)));
        }
        menu.addItem(&item);
    };
    add("System Default", None);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    let current = NSLocale::currentLocale();
    let mut locales: Vec<(String, String)> = engine::supported_locale_ids()
        .into_iter()
        .map(|id| {
            let name = current
                .localizedStringForLocaleIdentifier(&NSString::from_str(&id))
                .to_string();
            (name, id)
        })
        .collect();
    locales.sort();
    for (name, id) in &locales {
        add(name, Some(id));
    }
}

/// The locale identifiers of `ids`, as an NSArray (helper for engine).
#[allow(dead_code)]
fn ns_strings(ids: &[&str]) -> Retained<NSArray<NSString>> {
    let strings: Vec<Retained<NSString>> = ids.iter().map(|s| NSString::from_str(s)).collect();
    NSArray::from_retained_slice(&strings)
}

/// A key-down event for `chars` with `flags` (self-test).
fn key_event(mtm: MainThreadMarker, chars: &str, code: u16) -> Option<Retained<NSEvent>> {
    let window = NSApplication::sharedApplication(mtm)
        .keyWindow()
        .map_or(0, |w| w.windowNumber());
    NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        objc2_app_kit::NSEventType::KeyDown,
        objc2_foundation::NSPoint::ZERO,
        NSEventModifierFlags::empty(),
        0.0,
        window,
        None,
        &NSString::from_str(chars),
        &NSString::from_str(chars),
        false,
        code,
    )
}

#[allow(dead_code)]
const _: usize = NSNotFound as usize;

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
    fn rotates_after_a_pause_with_text_only() {
        let mut t = Transcript::default();
        t.began(1, 0.0);
        assert!(!t.should_rotate(10.0), "silence alone does not rotate");
        t.partial(1, "hello", 10.0);
        assert!(!t.should_rotate(10.0 + PAUSE_SECONDS - 0.1));
        assert!(t.should_rotate(10.0 + PAUSE_SECONDS));
        t.rotated();
        assert!(!t.should_rotate(100.0), "no rotation until the next begins");
    }

    #[test]
    fn long_session_rotates_before_the_task_limit() {
        // 70 s of continuous speech (a partial every second, never a pause):
        // segments end at MAX_SEGMENT_SECONDS, well before the ~60 s limit.
        let mut t = Transcript::default();
        let mut next = 1;
        t.began(next, 0.0);
        let mut current = next;
        let mut rotations = 0;
        let mut words: Vec<String> = Vec::new();
        let mut seg_words: Vec<String> = Vec::new();
        let mut committed = Vec::new();
        for s in 1..=70 {
            let now = f64::from(s);
            seg_words.push(format!("w{s}"));
            words.push(format!("w{s}"));
            t.partial(current, &seg_words.join(" "), now);
            if t.should_rotate(now) {
                let began = t.began_at(current).unwrap_or(0.0);
                assert!(now - began < 60.0, "rotated before the limit");
                t.rotated();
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
        assert_eq!(rotations, 1);
        assert_eq!(committed.join(" "), words.join(" "));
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
}
