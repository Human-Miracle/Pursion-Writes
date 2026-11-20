//! `PURSION_SELFTEST=dictation` (with a scratch file argument): drives
//! dictation with a scripted [`FakeSource`] on a simulated clock, one
//! script step per timer fire (a word or a pause is one simulated second;
//! checks take none), and prints
//! `dictation-selftest: ...` lines (`FAIL` = failure).
//!
//! The fake behaves like the recognizer: words go to the current segment
//! as growing partials; `rotate` ends the segment (its final arrives on the
//! next step, like a real recognizer's latency) and starts the next one,
//! and words spoken after that go to the new segment. The script checks:
//! headings, fillers and spoken Markdown; a >60 s session that rotates on
//! pauses and before the task limit with every word written exactly once;
//! partials only in the capsule, never in the document; one undo step per
//! segment; Esc; a graceful stop that waits for the last final; late
//! results dropped; stopping on app deactivation, note switch and preview;
//! and finally a window close (the app quits) that must have committed and
//! saved the last words (the caller checks the file).
//!
//! `PURSION_DICTATION_SNAPSHOT=<png>` also renders the window with the
//! capsule showing partial words.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSMenuItem};
use objc2_foundation::{NSPoint, NSString, NSTimer};

use super::{deliver, with_dictation, Dictation, SourceEvent, State, TranscriptSource};
use crate::delegate::{with_app, AppDelegate};

const STEP_SECONDS: f64 = 0.05;
/// Words of the long continuous run (one per simulated second).
const LONG_RUN: usize = 58;
const SNAPSHOT_ENV: &str = "PURSION_DICTATION_SNAPSHOT";

/// The fake recognizer's state (main thread).
#[derive(Default)]
struct Fake {
    session: u64,
    next_id: u64,
    /// (id, began, words)
    current: Option<(u64, f64, Vec<String>)>,
    /// Segments told to end: their finals go out on the next step.
    ending: Vec<(u64, String)>,
    stopping: bool,
    cancelled: bool,
    /// Words spoken while no segment was listening.
    lost: usize,
    /// The oldest a segment got (simulated seconds).
    max_age: f64,
}

#[derive(Clone, Copy)]
enum Step {
    Say(&'static str),
    Pause,
    Do(fn(&AppDelegate, &Dictation)),
}

thread_local! {
    static FAKE: RefCell<Fake> = RefCell::new(Fake::default());
    static CLOCK: Cell<f64> = const { Cell::new(0.0) };
    static SCRIPT: RefCell<VecDeque<Step>> = const { RefCell::new(VecDeque::new()) };
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Document text after each commit.
    /// Document length when the current dictation started: partial words
    /// must leave it unchanged (so re-runs on the same file still pass).
    static START_LEN: Cell<usize> = const { Cell::new(0) };
    /// Occurrences of "w12" in the document when dictation started.
    static START_W12: Cell<usize> = const { Cell::new(0) };
    static COMMITS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// Document text when the long session started.
    static BASE: RefCell<String> = const { RefCell::new(String::new()) };
    static MARK: RefCell<String> = const { RefCell::new(String::new()) };
    static FAILURES: Cell<usize> = const { Cell::new(0) };
}

fn now() -> f64 {
    CLOCK.with(Cell::get)
}

fn check(ok: bool, what: &str) {
    if !ok {
        FAILURES.with(|f| f.set(f.get() + 1));
    }
    eprintln!(
        "dictation-selftest: {what}: {}",
        if ok { "ok" } else { "FAIL" }
    );
}

/// The scripted source used under the self-test.
pub struct FakeSource;

fn begin(f: &mut Fake) {
    f.next_id += 1;
    f.current = Some((f.next_id, now(), Vec::new()));
    deliver(f.session, SourceEvent::Began(f.next_id));
}

fn end_current(f: &mut Fake) {
    if let Some((id, began, words)) = f.current.take() {
        f.max_age = f.max_age.max(now() - began);
        f.ending.push((id, words.join(" ")));
    }
}

impl TranscriptSource for FakeSource {
    fn start(&mut self, session: u64) -> Result<(), String> {
        FAKE.with(|f| {
            let mut f = f.borrow_mut();
            f.session = session;
            f.stopping = false;
            f.cancelled = false;
            f.ending.clear();
            begin(&mut f);
        });
        Ok(())
    }

    fn rotate(&mut self) {
        FAKE.with(|f| {
            let mut f = f.borrow_mut();
            end_current(&mut f);
            begin(&mut f);
        });
    }

    fn segment_ended(&mut self, segment: u64) {
        FAKE.with(|f| {
            let mut f = f.borrow_mut();
            if f.current.as_ref().is_some_and(|c| c.0 == segment) {
                f.current = None;
                if !f.stopping {
                    begin(&mut f);
                }
            }
        });
    }

    fn stop(&mut self) {
        FAKE.with(|f| {
            let mut f = f.borrow_mut();
            f.stopping = true;
            end_current(&mut f);
        });
    }

    fn cancel(&mut self) {
        FAKE.with(|f| {
            let mut f = f.borrow_mut();
            f.cancelled = true;
            f.stopping = true;
            f.current = None;
            f.ending.clear();
        });
    }
}

/// A word reaches the current segment as a growing partial.
fn speak(word: &str) {
    FAKE.with(|f| {
        let mut f = f.borrow_mut();
        let session = f.session;
        let cancelled = f.cancelled;
        match f.current.as_mut() {
            Some((id, _, words)) if !cancelled => {
                words.push(word.to_owned());
                let partial = words.join(" ");
                let id = *id;
                deliver(session, SourceEvent::Partial(id, partial));
            }
            _ => f.lost += 1,
        }
    });
}

/// The finals of segments ended on the previous step.
fn deliver_finals() {
    FAKE.with(|f| {
        let mut f = f.borrow_mut();
        let session = f.session;
        for (id, text) in f.ending.drain(..) {
            deliver(session, SourceEvent::Final(id, text));
        }
    });
}

/// Called by the controller after each committed segment.
pub fn note_commit() {
    if !ACTIVE.with(Cell::get) {
        return;
    }
    with_app(|app| {
        let text = app.document_text().unwrap_or_default();
        COMMITS.with(|c| c.borrow_mut().push(text));
    });
}

/// Schedules the scenario under `PURSION_SELFTEST=dictation`.
pub fn schedule_from_env() {
    if !crate::selftest::dictation_only() {
        return;
    }
    ACTIVE.with(|a| a.set(true));
    SCRIPT.with(|s| *s.borrow_mut() = script());
    let block = RcBlock::new(|timer: NonNull<NSTimer>| {
        if MainThreadMarker::new().is_none() {
            return;
        }
        if !step() {
            // SAFETY: AppKit passes the firing timer.
            unsafe { timer.as_ref() }.invalidate();
        }
    });
    // SAFETY: the block captures nothing (Send); a scheduled timer fires
    // on the main run loop.
    let _timer = unsafe {
        NSTimer::scheduledTimerWithTimeInterval_repeats_block(STEP_SECONDS, true, &block)
    };
}

/// Runs one script step; false when the script is done.
fn step() -> bool {
    let Some(next) = SCRIPT.with(|s| s.borrow_mut().pop_front()) else {
        return false;
    };
    // Checks take no (simulated) time, so they never look like a pause.
    if !matches!(next, Step::Do(_)) {
        CLOCK.with(|c| c.set(c.get() + 1.0));
    }
    with_dictation(|d| d.set_clock(Some(now())));
    deliver_finals();
    match next {
        Step::Say(word) => speak(word),
        Step::Pause => {}
        Step::Do(f) => with_app(|app| with_dictation(|d| f(app, d))),
    }
    with_dictation(Dictation::tick);
    true
}

fn say(script: &mut VecDeque<Step>, words: &'static str) {
    for word in words.split_whitespace() {
        script.push_back(Step::Say(word));
    }
}

fn pause(script: &mut VecDeque<Step>, steps: usize) {
    script.extend(std::iter::repeat_n(Step::Pause, steps));
}

/// The long run's words, leaked once (the script holds `&'static str`).
fn long_words() -> &'static [String] {
    static WORDS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    WORDS.get_or_init(|| (1..=LONG_RUN).map(|i| format!("w{i}")).collect())
}

fn script() -> VecDeque<Step> {
    let mut s = VecDeque::new();
    s.push_back(Step::Do(setup));
    s.push_back(Step::Do(start));
    pause(&mut s, 1);
    s.push_back(Step::Do(check_listening));
    say(&mut s, "heading one dictation test");
    pause(&mut s, 4);
    say(
        &mut s,
        "new paragraph um this is uh the first paragraph period",
    );
    pause(&mut s, 4);
    say(&mut s, "new paragraph");
    for (i, word) in long_words().iter().enumerate() {
        s.push_back(Step::Say(word.as_str()));
        if i == 11 {
            s.push_back(Step::Do(check_partial_in_capsule));
        }
        if i == 41 {
            s.push_back(Step::Do(snapshot_long_partial));
        }
    }
    pause(&mut s, 4);
    s.push_back(Step::Do(check_long_session));
    s.push_back(Step::Do(undo_once));
    s.push_back(Step::Do(undo_twice));
    s.push_back(Step::Do(redo_twice));
    // Esc stops.
    s.push_back(Step::Do(press_escape));
    pause(&mut s, 2);
    s.push_back(Step::Do(check_escape));
    s.push_back(Step::Do(check_unspaced_tail));
    // ⌘D is Focus Mode, not dictation.
    s.push_back(Step::Do(press_cmd_d));
    // ⇧⌘D starts; ⇧⌘D again stops gracefully (waits for the last final).
    s.push_back(Step::Do(press_start));
    say(&mut s, "graceful stop words");
    s.push_back(Step::Do(press_stop));
    s.push_back(Step::Do(check_finishing));
    pause(&mut s, 2);
    s.push_back(Step::Do(check_graceful));
    // A stopped session's late result is dropped.
    s.push_back(Step::Do(late_result));
    pause(&mut s, 1);
    s.push_back(Step::Do(check_late_dropped));
    // App deactivation stops (gracefully).
    s.push_back(Step::Do(start));
    say(&mut s, "before switching apps");
    s.push_back(Step::Do(deactivate));
    pause(&mut s, 2);
    s.push_back(Step::Do(check_deactivated));
    // Switching notes commits the words heard so far, into the old note.
    s.push_back(Step::Do(start));
    say(&mut s, "switching notes now");
    s.push_back(Step::Do(switch_note));
    s.push_back(Step::Do(check_switched));
    // Showing the preview commits and stops.
    s.push_back(Step::Do(start));
    say(&mut s, "before the preview");
    s.push_back(Step::Do(show_preview));
    s.push_back(Step::Do(check_preview));
    // Closing the window commits and saves (checked by the caller).
    s.push_back(Step::Do(start));
    say(&mut s, "closing words");
    s.push_back(Step::Do(close_window));
    s
}

// ----- Steps ----------------------------------------------------------------

fn doc(app: &AppDelegate) -> String {
    app.document_text().unwrap_or_default()
}

fn view_text(app: &AppDelegate) -> String {
    app.editor()
        .map(|e| e.text_view.string().to_string())
        .unwrap_or_default()
}

fn in_sync(app: &AppDelegate, what: &str) {
    check(
        doc(app) == view_text(app),
        &format!("{what}: document == view"),
    );
}

fn caret_to_end(app: &AppDelegate) {
    if let Some(editor) = app.editor() {
        let end = editor.text_view.string().length();
        editor
            .text_view
            .setSelectedRange(objc2_foundation::NSRange::new(end, 0));
    }
}

/// The Edit menu's dictation item.
fn toggle_item(app: &AppDelegate) -> Option<Retained<NSMenuItem>> {
    let main = NSApplication::sharedApplication(app.mtm()).mainMenu()?;
    let edit = main.itemWithTitle(&NSString::from_str("Edit"))?.submenu()?;
    edit.itemArray()
        .iter()
        .find(|i| i.action() == Some(sel!(toggleDictation:)))
}

fn title_after_validation(app: &AppDelegate, d: &Dictation) -> String {
    toggle_item(app).map_or_else(String::new, |item| {
        d.validate(&item);
        item.title().to_string()
    })
}

fn setup(app: &AppDelegate, d: &Dictation) {
    d.set_fake(true);
    if let Some(window) = app.window() {
        window.makeKeyAndOrderFront(None);
        if let Some(editor) = app.editor() {
            window.makeFirstResponder(Some(&editor.text_view));
        }
    }
    caret_to_end(app);
    BASE.with(|b| *b.borrow_mut() = doc(app));
    check(
        title_after_validation(app, d) == super::TITLE_START,
        "menu says Start Dictation (Pursion)",
    );
    check_language_menu(app, d);
}

/// Edit › Dictation Language lists the recognizer's locales, with a check
/// mark on the chosen one.
fn check_language_menu(app: &AppDelegate, d: &Dictation) {
    let menu = NSApplication::sharedApplication(app.mtm())
        .mainMenu()
        .and_then(|m| m.itemWithTitle(&NSString::from_str("Edit")))
        .and_then(|i| i.submenu())
        .and_then(|m| m.itemWithTitle(&NSString::from_str("Dictation Language")))
        .and_then(|i| i.submenu());
    let Some(menu) = menu else {
        check(false, "Dictation Language submenu");
        return;
    };
    super::fill_language_menu(d, &menu);
    let items = menu.itemArray();
    let titles: Vec<String> = items.iter().map(|i| i.title().to_string()).collect();
    eprintln!(
        "dictation-selftest: {} languages, e.g. {:?}",
        titles.len().saturating_sub(2),
        titles.iter().skip(2).take(4).collect::<Vec<_>>()
    );
    // The real recognizer needs no permission to be created (listening
    // does, and this test cannot grant it).
    match super::engine::Recognizer::new(Some("en-US")) {
        Ok(r) => eprintln!(
            "dictation-selftest: recognizer {} (English {}, on this Mac {})",
            r.locale_id(),
            r.is_english(),
            r.supports_on_device()
        ),
        Err(why) => eprintln!("dictation-selftest: no en-US recognizer: {why}"),
    }
    eprintln!(
        "dictation-selftest: usage descriptions in this bundle: {}",
        super::engine::usage_descriptions_present()
    );
    let chosen = super::stored_locale();
    let checked: Vec<String> = items
        .iter()
        .filter(|i| {
            d.validate(i);
            i.state() == objc2_app_kit::NSControlStateValueOn
        })
        .map(|i| i.title().to_string())
        .collect();
    check(
        titles.len() > 10 && titles.iter().any(|t| t.starts_with("English")),
        "Dictation Language lists the supported languages",
    );
    check(
        checked.len() == 1 && (chosen.is_some() || checked[0] == "System Language"),
        &format!("one language checked ({checked:?})"),
    );
}

fn start(app: &AppDelegate, d: &Dictation) {
    caret_to_end(app);
    MARK.with(|m| *m.borrow_mut() = doc(app));
    START_LEN.with(|l| l.set(doc(app).len()));
    START_W12.with(|l| l.set(doc(app).to_lowercase().matches("w12").count()));
    d.toggle();
}

fn check_listening(app: &AppDelegate, d: &Dictation) {
    check(d.state() == State::Listening, "listening");
    check(
        title_after_validation(app, d) == super::TITLE_STOP,
        "menu title flips to Stop Dictation",
    );
    let (visible, text) = d.capsule_state();
    check(
        visible && text.is_empty(),
        "capsule shown (listening, no words yet)",
    );
}

fn check_partial_in_capsule(app: &AppDelegate, d: &Dictation) {
    let (visible, text) = d.capsule_state();
    check(
        visible && text.contains("w12"),
        "partial words in the capsule",
    );
    check(
        doc(app).to_lowercase().matches("w12").count() == START_W12.with(Cell::get),
        "partial words not in the document",
    );
    snapshot(app, "");
}

/// Two lines at most: the latest words win.
fn snapshot_long_partial(app: &AppDelegate, _d: &Dictation) {
    snapshot(app, "-long");
}

/// Renders the window to the `PURSION_DICTATION_SNAPSHOT` path (`suffix`
/// before the extension).
fn snapshot(app: &AppDelegate, suffix: &str) {
    let Some(path) = std::env::var_os(SNAPSHOT_ENV).map(PathBuf::from) else {
        return;
    };
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let path = path.with_file_name(format!("{stem}{suffix}.png"));
    if let Some(view) = app.window().and_then(|w| w.contentView()) {
        crate::snapshot::write_png(&view, &path);
    }
}

fn check_long_session(app: &AppDelegate, d: &Dictation) {
    let base = BASE.with(|b| b.borrow().clone());
    let text = doc(app);
    let added = text.strip_prefix(base.as_str()).unwrap_or("");
    eprintln!("dictation-selftest: dictated {added:?}");
    check(text.starts_with(&base), "text added at the end");
    check(
        format!("\n{added}")
            .to_lowercase()
            .contains("\n# dictation test\n"),
        "spoken heading",
    );
    check(
        added.contains("\n\nThis is the first paragraph."),
        "fillers removed, spoken period",
    );
    let lower: Vec<String> = added
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .collect();
    check(
        !lower.iter().any(|w| w == "um" || w == "uh"),
        "no filler words",
    );
    let ws: Vec<&String> = lower
        .iter()
        .filter(|w| w.starts_with('w') && w[1..].chars().all(|c| c.is_ascii_digit()) && w.len() > 1)
        .collect();
    let expected: Vec<String> = long_words().to_vec();
    check(
        ws.len() == expected.len() && ws.iter().zip(&expected).all(|(a, b)| *a == b),
        &format!(
            "{} words across segment boundaries, none lost or doubled ({} found)",
            expected.len(),
            ws.len()
        ),
    );
    check(
        added.contains("\n\nW1 ") || added.contains("\n\nw1 "),
        "spoken new paragraph",
    );
    let c = d.counters();
    let (lost, max_age) = FAKE.with(|f| (f.borrow().lost, f.borrow().max_age));
    eprintln!(
        "dictation-selftest: simulated {:.0} s, {} pause + {} long rotations, {} commits, longest segment {max_age:.0} s",
        now(),
        c.pause_rotations,
        c.long_rotations,
        c.committed
    );
    check(now() > 60.0, "session longer than 60 s");
    check(c.long_rotations >= 1, "rotated a long segment");
    check(c.pause_rotations >= 2, "rotated on pauses");
    check(max_age < 60.0, "no segment reached the 60 s task limit");
    check(lost == 0, "no word spoken into a gap");
    let commits = COMMITS.with(|c| c.borrow().len());
    check(commits >= 4, &format!("{commits} segments committed"));
    let (visible, words) = d.capsule_state();
    check(
        d.state() == State::Listening && visible && words.is_empty(),
        "still listening, capsule empty",
    );
    in_sync(app, "after the long session");
}

fn nth_from_end(n: usize) -> Option<String> {
    COMMITS.with(|c| {
        let c = c.borrow();
        c.len().checked_sub(n).and_then(|i| c.get(i).cloned())
    })
}

fn undo_manager(app: &AppDelegate) -> Option<Retained<objc2_foundation::NSUndoManager>> {
    app.editor().and_then(|e| e.text_view.undoManager())
}

fn undo_once(app: &AppDelegate, _d: &Dictation) {
    if let Some(undo) = undo_manager(app) {
        check(
            undo.undoActionName().to_string() == "Dictation",
            "Edit menu says Undo Dictation",
        );
        undo.undo();
    }
    let lens: Vec<usize> = COMMITS.with(|c| c.borrow().iter().map(String::len).collect());
    eprintln!(
        "dictation-selftest: text length after each commit {lens:?}; after undo {}",
        doc(app).len()
    );
    check(
        Some(doc(app)) == nth_from_end(2),
        "undo removes exactly the last segment",
    );
    in_sync(app, "after undo");
}

fn undo_twice(app: &AppDelegate, _d: &Dictation) {
    if let Some(undo) = undo_manager(app) {
        undo.undo();
    }
    check(
        Some(doc(app)) == nth_from_end(3),
        "second undo removes the segment before",
    );
}

fn redo_twice(app: &AppDelegate, _d: &Dictation) {
    if let Some(undo) = undo_manager(app) {
        undo.redo();
        undo.redo();
    }
    check(Some(doc(app)) == nth_from_end(1), "redo brings both back");
    in_sync(app, "after redo");
    caret_to_end(app);
}

fn press_escape(app: &AppDelegate, d: &Dictation) {
    let Some(window) = app.window() else { return };
    if !window.isKeyWindow() {
        eprintln!("dictation-selftest: window not key (app in background); stopping with ⇧⌘D instead of Esc");
        d.toggle();
        return;
    }
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        NSPoint::ZERO,
        NSEventModifierFlags::empty(),
        0.0,
        window.windowNumber(),
        None,
        &NSString::from_str("\u{1b}"),
        &NSString::from_str("\u{1b}"),
        false,
        super::ESCAPE_KEY_CODE,
    );
    if let Some(event) = event {
        NSApplication::sharedApplication(app.mtm()).postEvent_atStart(&event, false);
    }
}

fn check_escape(app: &AppDelegate, d: &Dictation) {
    check(d.state() == State::Idle, "Esc stopped dictation");
    check(!d.capsule_state().0, "capsule hidden after stop");
    check(
        title_after_validation(app, d) == super::TITLE_START,
        "menu title back to Start Dictation (Pursion)",
    );
}

/// Text without spaces (Japanese) is cut by characters: the latest ones
/// show, after "…".
fn check_unspaced_tail(app: &AppDelegate, d: &Dictation) {
    let Some(capsule) = d.capsule() else { return };
    let text: String = "これは長い日本語の文です".repeat(30) + "終わり";
    let measure = app.editor().map(|e| e.layout().measure);
    capsule.show(&text, app.font_size(), measure);
    let shown = capsule.shown_text();
    check(
        shown.starts_with('…') && shown.ends_with("終わり") && shown.chars().count() < 200,
        &format!(
            "unspaced text keeps its tail ({} of 363 characters)",
            shown.chars().count()
        ),
    );
    capsule.hide();
}

/// D's virtual key code.
const D_KEY_CODE: u16 = 2;

/// ⇧⌘D through the menu bar (the path a real keystroke takes).
fn press_shift_cmd_d(app: &AppDelegate) -> bool {
    let flags = NSEventModifierFlags::Command | NSEventModifierFlags::Shift;
    crate::menu_selftest::press(app.mtm(), "D", flags, D_KEY_CODE)
}

fn press_cmd_d(app: &AppDelegate, d: &Dictation) {
    let mtm = app.mtm();
    let cmd = NSEventModifierFlags::Command;
    let taken = crate::menu_selftest::press(mtm, "d", cmd, D_KEY_CODE);
    check(
        taken && d.state() == State::Idle,
        "⌘D does not start dictation",
    );
    crate::menu_selftest::press(mtm, "d", cmd, D_KEY_CODE); // Focus Mode back off.
}

fn press_start(app: &AppDelegate, d: &Dictation) {
    caret_to_end(app);
    MARK.with(|m| *m.borrow_mut() = doc(app));
    check(
        press_shift_cmd_d(app) && d.state() == State::Listening,
        "⇧⌘D starts dictation",
    );
}

fn press_stop(app: &AppDelegate, d: &Dictation) {
    check(
        press_shift_cmd_d(app) && d.state() == State::Finishing,
        "⇧⌘D stops dictation",
    );
}

fn check_finishing(app: &AppDelegate, d: &Dictation) {
    let mark = MARK.with(|m| m.borrow().clone());
    check(
        d.state() == State::Finishing && doc(app) == mark,
        "stopping waits for the final result",
    );
}

fn added_since_mark(app: &AppDelegate) -> String {
    let mark = MARK.with(|m| m.borrow().clone());
    doc(app)
        .strip_prefix(mark.as_str())
        .unwrap_or("")
        .to_owned()
}

fn check_graceful(app: &AppDelegate, d: &Dictation) {
    let added = added_since_mark(app);
    check(
        d.state() == State::Idle && added.trim_start().to_lowercase() == "graceful stop words",
        &format!("final result committed after stop ({added:?})"),
    );
    check(!d.capsule_state().0, "capsule hidden");
}

fn late_result(app: &AppDelegate, d: &Dictation) {
    MARK.with(|m| *m.borrow_mut() = doc(app));
    // The last session's id, a segment that never ended.
    deliver(
        d.session() - 1,
        SourceEvent::Final(999, "late words".into()),
    );
    deliver(d.session(), SourceEvent::Final(999, "late words".into()));
}

fn check_late_dropped(app: &AppDelegate, _d: &Dictation) {
    check(added_since_mark(app).is_empty(), "late results dropped");
}

fn deactivate(_app: &AppDelegate, d: &Dictation) {
    d.resigned();
}

fn check_deactivated(app: &AppDelegate, d: &Dictation) {
    let added = added_since_mark(app);
    check(
        d.state() == State::Idle && added.to_lowercase().contains("before switching apps"),
        "app deactivation stops and commits",
    );
}

fn other_path(app: &AppDelegate) -> Option<PathBuf> {
    let path = app.document_path()?;
    Some(path.with_file_name("dict-other.md"))
}

fn switch_note(app: &AppDelegate, _d: &Dictation) {
    let (Some(first), Some(other)) = (app.document_path(), other_path(app)) else {
        check(false, "a scratch file is open");
        return;
    };
    MARK.with(|m| *m.borrow_mut() = first.to_string_lossy().into_owned());
    if std::fs::write(&other, "Other note\n").is_err() {
        check(false, "write the other note");
        return;
    }
    // The words are still partial: nothing was committed yet.
    check(
        doc(app).len() == START_LEN.with(Cell::get),
        "words still partial",
    );
    check(app.open_path(&other), "opened the other note");
}

fn check_switched(app: &AppDelegate, d: &Dictation) {
    let first = PathBuf::from(MARK.with(|m| m.borrow().clone()));
    let on_disk = std::fs::read_to_string(&first).unwrap_or_default();
    check(d.state() == State::Idle, "note switch stopped dictation");
    check(!d.capsule_state().0, "capsule hidden after the switch");
    check(
        on_disk.to_lowercase().contains("switching notes now"),
        "words committed and saved into the old note",
    );
    check(
        doc(app) == "Other note\n",
        "nothing written into the new note",
    );
    in_sync(app, "after the switch");
}

fn show_preview(app: &AppDelegate, _d: &Dictation) {
    MARK.with(|m| *m.borrow_mut() = String::from("Other note\n"));
    check(
        doc(app).len() == START_LEN.with(Cell::get),
        "words still partial",
    );
    app.toggle_preview();
}

fn check_preview(app: &AppDelegate, d: &Dictation) {
    check(d.state() == State::Idle, "preview stopped dictation");
    check(
        doc(app).to_lowercase().contains("before the preview"),
        "words committed before the preview",
    );
    let rendered = app.preview().map(|p| p.rendered().0).unwrap_or_default();
    check(
        rendered.to_lowercase().contains("before the preview"),
        "preview shows the committed words",
    );
    check(
        title_after_validation(app, d) == super::TITLE_START
            && toggle_item(app).is_some_and(|i| !d.validate(&i)),
        "Start Dictation disabled while previewing",
    );
    app.toggle_preview();
}

fn close_window(app: &AppDelegate, d: &Dictation) {
    check(d.state() == State::Listening, "listening before close");
    let failures = FAILURES.with(Cell::get);
    eprintln!("dictation-selftest: done before close ({failures} failure(s)); closing the window");
    if let Some(window) = app.window() {
        window.performClose(None);
    }
}
