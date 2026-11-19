//! Writing modes (Focus, Typewriter, Syntax Highlight) and the one overlay
//! pass that colours text for them.
//!
//! # The overlay
//!
//! Focus dimming and parts-of-speech colours are TextKit 2 *rendering
//! attributes* (`NSTextLayoutManager` `add/removeRenderingAttribute` over
//! an `NSTextRange`), never text-storage attributes: they are not part of
//! the document, do not register undo, and do not fight the Markdown
//! styler. Only the foreground-colour key is ever touched (the text view
//! keeps its own rendering attributes for spell checking). One rule decides
//! the colour of every character ([`Overlay::paint`]):
//!
//! > dimmed if outside the focus range (focus on), else its POS colour (its
//! > class enabled), else no override (the styler's colour shows).
//!
//! Rendering attributes move with edits (TextKit shifts them), and new text
//! has none, so between two passes the screen is never far off; a pass runs
//! synchronously on every selection change (which follows every keystroke)
//! before the frame is drawn, so nothing flickers.
//!
//! # What a pass recomputes
//!
//! * Focus on: the focus range from the caret's paragraph only
//!   ([`crate::focus`]); everything else is dimmed with two range calls
//!   (TextKit stores rendering attributes as runs, so a 1 MB range costs the
//!   same as a short one). POS colours are tagged for the focus range only.
//! * Focus off, POS on: the paragraphs an edit touched, plus visible
//!   paragraphs not tagged yet (on scroll). `tagged` remembers painted
//!   ranges and is shifted on every edit.
//!
//! # Typewriter
//!
//! Typewriter centring is on when Typewriter Mode is on **or Focus Mode is
//! on** (as in iA Writer, focusing implies typewriter scrolling); turning
//! focus off returns to the Typewriter Mode setting.
//!
//! # Settings
//!
//! Persisted in NSUserDefaults: `pursion.focusMode`, `pursion.focusUnit`
//! (`sentence` / `paragraph`), `pursion.typewriterMode`,
//! `pursion.syntaxHighlight.<class>`. Env overrides for dev/snapshots (not
//! persisted): `PURSION_FOCUS=sentence|paragraph|0`, `PURSION_TYPEWRITER=1`,
//! `PURSION_POS=all|noun,verb,…`, `PURSION_CARET=<utf16 offset>` (start
//! selection), `PURSION_OVERLAY_TIMING=1` (log every pass) and
//! `PURSION_MODES_SELFTEST=1` (see [`selftest`]).

use std::cell::{Cell, OnceCell, RefCell};
use std::time::{Duration, Instant};

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, Sel};
use objc2::{
    define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly,
};
use objc2_app_kit::{
    NSColor, NSControlStateValueOff, NSControlStateValueOn, NSEvent,
    NSForegroundColorAttributeName, NSMenu, NSMenuItem, NSMenuItemValidation, NSScrollView,
    NSTextContentManager, NSTextElementProvider, NSTextLayoutManager, NSTextRange, NSTextStorage,
    NSTextStorageDidProcessEditingNotification, NSTextStorageEditActions, NSTextView,
    NSTextViewDidChangeSelectionNotification, NSViewBoundsDidChangeNotification,
    NSViewFrameDidChangeNotification,
};
use objc2_foundation::{
    NSCharacterSet, NSNotification, NSNotificationCenter, NSObject, NSRange, NSString,
    NSStringCompareOptions, NSUserDefaults,
};
use pursion_style::{FocusUnit, PartOfSpeech, PosSpan, Utf16Range};

use crate::editor::Editor;
use crate::pos::{PosColours, PosKinds, Tagger};
use crate::text_view::PursionTextView;
use crate::theme::{dynamic, srgb};

/// Focus-mode dimmed text (design token, light / dark).
const DIMMED: (u32, u32) = (0xC8C8C4, 0x464646);
/// Paragraphs up to this long are tagged whole; longer ones are tagged in
/// windows around what is visible.
const LONG_PARAGRAPH: usize = 16 * 1024;
/// Extra text tagged above and below the viewport (UTF-16 units).
const VIEWPORT_MARGIN: usize = 2048;
/// How far range edges move to reach a word boundary.
const SNAP_LIMIT: usize = 64;

const KEY_FOCUS: &str = "pursion.focusMode";
const KEY_FOCUS_UNIT: &str = "pursion.focusUnit";
const KEY_TYPEWRITER: &str = "pursion.typewriterMode";

// ----- Pure range helpers ---------------------------------------------------

/// `region` split by `focus` into (before, inside, after); empty parts are
/// empty ranges.
pub fn split(region: Utf16Range, focus: Utf16Range) -> [Utf16Range; 3] {
    let clamp = |x: usize| x.clamp(region.start, region.end);
    let (fs, fe) = (clamp(focus.start), clamp(focus.end.max(focus.start)));
    [
        Utf16Range::new(region.start, fs),
        Utf16Range::new(fs, fe),
        Utf16Range::new(fe, region.end),
    ]
}

/// `offset` (before an edit replacing `old` with `new_len` units) in the
/// text after it. Offsets inside the replaced range go to its start
/// (`to_end == false`) or to the end of the new text (`to_end`).
fn map_offset(offset: usize, old: Utf16Range, new_len: usize, to_end: bool) -> usize {
    if offset <= old.start && !(to_end && offset == old.start && old.is_empty()) {
        offset
    } else if offset >= old.end {
        offset - old.end + old.start + new_len
    } else if to_end {
        old.start + new_len
    } else {
        old.start
    }
}

/// The pending dirty range after another edit (`old` -> `new_len` units).
pub fn merge_dirty(dirty: Option<Utf16Range>, old: Utf16Range, new_len: usize) -> Utf16Range {
    let edit = Utf16Range::new(old.start, old.start + new_len);
    match dirty {
        None => edit,
        Some(d) => {
            let start = map_offset(d.start, old, new_len, false);
            let end = map_offset(d.end, old, new_len, true).max(start);
            Utf16Range::new(start.min(edit.start), end.max(edit.end))
        }
    }
}

/// Moves sorted, disjoint `ranges` through an edit (`old` -> `new_len`
/// units): parts before it stay, parts after it shift, the replaced part
/// is cut out.
pub fn shift_ranges(ranges: &mut Vec<Utf16Range>, old: Utf16Range, new_len: usize) {
    let new_end = old.start + new_len;
    let mut out = Vec::with_capacity(ranges.len() + 1);
    for r in ranges.drain(..) {
        if r.start < old.start {
            out.push(Utf16Range::new(r.start, r.end.min(old.start)));
        }
        if r.end > old.end {
            let start = r.start.max(old.end) - old.end + new_end;
            out.push(Utf16Range::new(start, r.end - old.end + new_end));
        }
    }
    out.retain(|r| !r.is_empty());
    *ranges = out;
}

/// Cuts `hole` out of sorted, disjoint `ranges`.
pub fn cut(ranges: &mut Vec<Utf16Range>, hole: Utf16Range) {
    if hole.is_empty() {
        return;
    }
    shift_ranges(ranges, hole, hole.len());
    ranges.retain(|r| r.end <= hole.start || r.start >= hole.end);
}

/// Inserts `new` into sorted, disjoint `ranges`, merging overlaps.
pub fn insert_range(ranges: &mut Vec<Utf16Range>, new: Utf16Range) {
    if new.is_empty() {
        return;
    }
    let (mut start, mut end) = (new.start, new.end);
    ranges.retain(|r| {
        if r.end < start || r.start > end {
            true
        } else {
            start = start.min(r.start);
            end = end.max(r.end);
            false
        }
    });
    let at = ranges.partition_point(|r| r.start < start);
    ranges.insert(at, Utf16Range::new(start, end));
}

/// The parts of `want` not covered by sorted, disjoint `ranges`.
pub fn gaps(ranges: &[Utf16Range], want: Utf16Range) -> Vec<Utf16Range> {
    let mut out = Vec::new();
    let mut at = want.start;
    let first = ranges.partition_point(|r| r.end <= want.start);
    for r in &ranges[first..] {
        if r.start >= want.end {
            break;
        }
        if r.start > at {
            out.push(Utf16Range::new(at, r.start));
        }
        at = at.max(r.end);
    }
    if at < want.end {
        out.push(Utf16Range::new(at, want.end));
    }
    out
}

fn ns(r: Utf16Range) -> NSRange {
    NSRange::new(r.start, r.len())
}

fn utf16(r: NSRange) -> Utf16Range {
    Utf16Range::from_location_length(r.location, r.length)
}

// ----- The overlay pass -----------------------------------------------------

/// Applies foreground-colour rendering attributes. Owns the only code that
/// writes them.
pub struct Overlay {
    tlm: Retained<NSTextLayoutManager>,
    content: Retained<NSTextContentManager>,
    dimmed: Retained<NSColor>,
    pos: PosColours,
}

impl Overlay {
    pub fn new(text_view: &NSTextView) -> Option<Self> {
        let tlm = text_view.textLayoutManager()?;
        let content = tlm.textContentManager()?;
        Some(Self {
            tlm,
            content,
            dimmed: dynamic(srgb(DIMMED.0, 1.0), srgb(DIMMED.1, 1.0)),
            pos: PosColours::new(),
        })
    }

    pub fn dimmed(&self) -> &NSColor {
        &self.dimmed
    }

    fn text_range(&self, r: Utf16Range) -> Option<Retained<NSTextRange>> {
        let base = self.content.documentRange().location();
        let start = self
            .content
            .locationFromLocation_withOffset(&base, r.start as isize)?;
        let end = self
            .content
            .locationFromLocation_withOffset(&base, r.end as isize)?;
        NSTextRange::initWithLocation_endLocation(NSTextRange::alloc(), &start, Some(&end))
    }

    /// Sets (or with `None` removes) the foreground override over `r`.
    fn set(&self, r: Utf16Range, colour: Option<&NSColor>) {
        if r.is_empty() {
            return;
        }
        let Some(range) = self.text_range(r) else {
            return;
        };
        // SAFETY: AppKit-exported constant attribute key.
        let key = unsafe { NSForegroundColorAttributeName };
        match colour {
            // SAFETY: the foreground key maps to an NSColor, as documented.
            Some(colour) => unsafe {
                self.tlm
                    .addRenderingAttribute_value_forTextRange(key, Some(colour), &range);
            },
            None => self.tlm.removeRenderingAttribute_forTextRange(key, &range),
        }
    }

    /// Paints `region` by the overlay rule: outside `focus` (when given)
    /// dimmed; inside it (or everywhere without focus) the colour of each
    /// span in `spans` (already filtered to enabled classes), and no
    /// override elsewhere.
    pub fn paint(&self, region: Utf16Range, focus: Option<Utf16Range>, spans: &[PosSpan]) {
        let lit = match focus {
            Some(focus) => {
                let [before, inside, after] = split(region, focus);
                self.set(before, Some(&self.dimmed));
                self.set(after, Some(&self.dimmed));
                inside
            }
            None => region,
        };
        self.set(lit, None);
        for span in spans {
            let (start, end) = (span.range.start.max(lit.start), span.range.end.min(lit.end));
            if start < end {
                self.set(Utf16Range::new(start, end), Some(self.pos.get(span.pos)));
            }
        }
    }

    /// The override at `offset` (self-checks).
    pub fn colour_at(&self, offset: usize) -> Option<Retained<NSColor>> {
        let range = self.text_range(Utf16Range::new(offset, offset))?;
        let found: RefCell<Option<Retained<NSColor>>> = RefCell::new(None);
        let content = &self.content;
        let block = block2::RcBlock::new(
            |_m: std::ptr::NonNull<NSTextLayoutManager>,
             attrs: std::ptr::NonNull<
                objc2_foundation::NSDictionary<objc2_foundation::NSAttributedStringKey, AnyObject>,
            >,
             run: std::ptr::NonNull<NSTextRange>|
             -> objc2::runtime::Bool {
                // SAFETY: AppKit passes valid objects for the call's duration.
                let (attrs, run) = unsafe { (attrs.as_ref(), run.as_ref()) };
                let base = content.documentRange().location();
                let start = content.offsetFromLocation_toLocation(&base, &run.location());
                let end = content.offsetFromLocation_toLocation(&base, &run.endLocation());
                if (start as usize) <= offset && offset < end as usize {
                    // SAFETY: AppKit-exported constant attribute key.
                    let key = unsafe { NSForegroundColorAttributeName };
                    *found.borrow_mut() = attrs
                        .objectForKey(key)
                        .and_then(|c| c.downcast::<NSColor>().ok());
                }
                objc2::runtime::Bool::NO
            },
        );
        self.tlm
            .enumerateRenderingAttributesFromLocation_reverse_usingBlock(
                &range.location(),
                false,
                &block,
            );
        drop(block);
        found.into_inner()
    }
}

// ----- Settings -------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub focus: bool,
    pub unit: FocusUnit,
    pub typewriter: bool,
    pub pos: PosKinds,
}

impl Settings {
    fn load() -> Self {
        let defaults = NSUserDefaults::standardUserDefaults();
        let get = |key: &str| defaults.boolForKey(&NSString::from_str(key));
        let unit = defaults
            .stringForKey(&NSString::from_str(KEY_FOCUS_UNIT))
            .map(|s| s.to_string());
        let pos = (0..PartOfSpeech::ALL.len())
            .map(crate::pos::class)
            .fold(PosKinds::default(), |kinds, pos| {
                kinds.with(pos, get(&crate::pos::defaults_key(pos)))
            });
        Self {
            focus: get(KEY_FOCUS),
            unit: parse_unit(unit.as_deref()).unwrap_or_default(),
            typewriter: get(KEY_TYPEWRITER),
            pos,
        }
    }

    fn save(&self) {
        let defaults = NSUserDefaults::standardUserDefaults();
        let set = |key: &str, on: bool| defaults.setBool_forKey(on, &NSString::from_str(key));
        set(KEY_FOCUS, self.focus);
        set(KEY_TYPEWRITER, self.typewriter);
        let unit = NSString::from_str(match self.unit {
            FocusUnit::Sentence => "sentence",
            FocusUnit::Paragraph => "paragraph",
        });
        // SAFETY: an NSString value is a valid property-list object.
        unsafe { defaults.setObject_forKey(Some(&unit), &NSString::from_str(KEY_FOCUS_UNIT)) };
        for pos in PartOfSpeech::ALL {
            set(&crate::pos::defaults_key(pos), self.pos.contains(pos));
        }
    }

    /// Dev/snapshot overrides from the environment (never persisted).
    fn with_env(mut self) -> Self {
        if let Ok(v) = std::env::var("PURSION_FOCUS") {
            match parse_unit(Some(&v)) {
                Some(unit) => {
                    self.focus = true;
                    self.unit = unit;
                }
                None => self.focus = matches!(v.as_str(), "1" | "yes" | "on"),
            }
        }
        if let Ok(v) = std::env::var("PURSION_TYPEWRITER") {
            self.typewriter = matches!(v.as_str(), "1" | "yes" | "on");
        }
        if let Ok(v) = std::env::var("PURSION_POS") {
            self.pos = PosKinds::parse(&v);
        }
        self
    }

    /// Typewriter centring: its own toggle, or implied by Focus Mode.
    pub fn typewriter_active(&self) -> bool {
        self.typewriter || self.focus
    }
}

fn parse_unit(s: Option<&str>) -> Option<FocusUnit> {
    match s?.trim().to_lowercase().as_str() {
        "sentence" => Some(FocusUnit::Sentence),
        "paragraph" => Some(FocusUnit::Paragraph),
        _ => None,
    }
}

// ----- The controller -------------------------------------------------------

/// The editor parts the modes work on (set by [`install`]).
struct View {
    text_view: Retained<PursionTextView>,
    scroll_view: Retained<NSScrollView>,
    storage: Retained<NSTextStorage>,
    overlay: Overlay,
}

#[derive(Default)]
struct State {
    /// Focus range of the last focus-mode pass.
    painted_focus: Option<Utf16Range>,
    /// POS-painted ranges (focus off), sorted and disjoint.
    tagged: Vec<Utf16Range>,
    /// Text changed here since the last pass (current coordinates).
    dirty: Option<Utf16Range>,
    /// Settings changed: clear every override and paint from scratch.
    repaint_all: bool,
    flush_queued: bool,
    tagger: Option<Tagger>,
    /// Text length the language was guessed from (`None`: guess again).
    language_sample: Option<usize>,
    spans: Vec<PosSpan>,
    stats: Stats,
}

/// Overlay pass timings (self-checks and `PURSION_OVERLAY_TIMING`).
#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    pub passes: u32,
    pub total: Duration,
    pub max: Duration,
}

pub struct ModesIvars {
    settings: Cell<Settings>,
    view: OnceCell<View>,
    state: RefCell<State>,
    /// Repaint everything on the next pass: set on attach, and when an
    /// edit or settings change found the state busy.
    repaint_next: Cell<bool>,
    log_timing: bool,
}

define_class!(
    // SAFETY:
    // - NSObject has no subclassing requirements.
    // - `Modes` does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PursionModes"]
    #[ivars = ModesIvars]
    pub struct Modes;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Modes {}

    // SAFETY: NSMenuItemValidation has no safety requirements.
    unsafe impl NSMenuItemValidation for Modes {
        // SAFETY: signature matches `-validateMenuItem:` (NSMenuItem*) -> BOOL.
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            let s = self.ivars().settings.get();
            let on = match item.action() {
                Some(a) if a == sel!(toggleFocusMode:) => s.focus,
                Some(a) if a == sel!(focusOnSentence:) => s.unit == FocusUnit::Sentence,
                Some(a) if a == sel!(focusOnParagraph:) => s.unit == FocusUnit::Paragraph,
                Some(a) if a == sel!(toggleTypewriterMode:) => s.typewriter,
                Some(a) if a == sel!(toggleSyntaxHighlight:) => {
                    let index = usize::try_from(item.tag()).unwrap_or(0);
                    s.pos.contains(crate::pos::class(index))
                }
                _ => false,
            };
            item.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
            true
        }
    }

    impl Modes {
        // SAFETY (all actions below): action signature `-(void)x:(id)sender`.
        #[unsafe(method(toggleFocusMode:))]
        fn toggle_focus_mode(&self, _sender: Option<&AnyObject>) {
            self.change(|s| s.focus = !s.focus);
        }

        #[unsafe(method(focusOnSentence:))]
        fn focus_on_sentence(&self, _sender: Option<&AnyObject>) {
            self.change(|s| s.unit = FocusUnit::Sentence);
        }

        #[unsafe(method(focusOnParagraph:))]
        fn focus_on_paragraph(&self, _sender: Option<&AnyObject>) {
            self.change(|s| s.unit = FocusUnit::Paragraph);
        }

        #[unsafe(method(toggleTypewriterMode:))]
        fn toggle_typewriter_mode(&self, _sender: Option<&AnyObject>) {
            self.change(|s| s.typewriter = !s.typewriter);
        }

        #[unsafe(method(toggleSyntaxHighlight:))]
        fn toggle_syntax_highlight(&self, sender: Option<&AnyObject>) {
            let index = sender
                .and_then(|s| s.downcast_ref::<NSMenuItem>())
                .map_or(0, |item| usize::try_from(item.tag()).unwrap_or(0));
            let pos = crate::pos::class(index);
            self.change(|s| s.pos = s.pos.with(pos, !s.pos.contains(pos)));
        }

        // SAFETY (all observers below): `-(void)x:(NSNotification *)`.
        #[unsafe(method(textViewDidChangeSelection:))]
        fn text_view_did_change_selection(&self, _n: &NSNotification) {
            self.refresh(Viewport::AsLaidOut);
            self.centre_if_typing();
        }

        #[unsafe(method(textStorageDidProcessEditing:))]
        fn text_storage_did_process_editing(&self, _n: &NSNotification) {
            self.note_edit();
        }

        #[unsafe(method(clipViewBoundsDidChange:))]
        fn clip_view_bounds_did_change(&self, _n: &NSNotification) {
            // Scrolling: tag paragraphs coming into view (focus off).
            let s = self.ivars().settings.get();
            if !s.focus && !s.pos.is_empty() {
                self.refresh(Viewport::LayOut);
            }
        }

        #[unsafe(method(clipViewFrameDidChange:))]
        fn clip_view_frame_did_change(&self, _n: &NSNotification) {
            // The app delegate re-applies the insets on the same
            // notification; centre once that (and layout) happened.
            if self.ivars().settings.get().typewriter_active() {
                DispatchQueue::main().exec_async(|| with_modes(|m| { m.centre(false); }));
            }
        }
    }
);

thread_local! {
    static MODES: OnceCell<Retained<Modes>> = const { OnceCell::new() };
}

/// The app-wide modes controller (created on first use).
pub fn shared(mtm: MainThreadMarker) -> Retained<Modes> {
    MODES.with(|cell| cell.get_or_init(|| Modes::new(mtm)).clone())
}

/// Runs `f` with the controller, if it exists (main thread only).
fn with_modes(f: impl FnOnce(&Modes)) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    if let Some(modes) = MODES.with(|cell| cell.get().cloned()) {
        f(&modes);
    }
}

/// Attaches the modes to the editor: observes selection, edits and
/// scrolling, applies the saved settings and the env overrides.
pub fn install(editor: &Editor) {
    let mtm = MainThreadMarker::from(&*editor.text_view);
    let modes = shared(mtm);
    modes.attach(editor);
}

/// The editor shows a different document (`new_document`), or the same one
/// re-laid out (font size): forget what was painted and tagged, repaint
/// from scratch (guessing the language again for a new document) and
/// re-centre the caret line once layout caught up (typewriter).
pub fn reset(new_document: bool) {
    with_modes(|m| {
        match m.ivars().state.try_borrow_mut() {
            Ok(mut state) => {
                state.repaint_all = true;
                if new_document {
                    state.language_sample = None;
                }
            }
            Err(_) => m.ivars().repaint_next.set(true),
        }
        m.refresh(Viewport::LayOut);
        DispatchQueue::main().exec_async(|| {
            with_modes(|m| {
                m.centre(false);
            })
        });
    });
}

/// The current mode settings (self-checks; `None` before the controller
/// exists).
pub fn current_settings() -> Option<Settings> {
    MODES.with(|cell| cell.get().map(|m| m.settings()))
}

/// The overlay colour at `offset`: `Some(true)` dimmed, `Some(false)`
/// another override (a POS colour), `None` no override (self-checks).
pub fn override_at(offset: usize) -> Option<bool> {
    let modes = MODES.with(|cell| cell.get().cloned())?;
    let view = modes.ivars().view.get()?;
    let colour = view.overlay.colour_at(offset)?;
    Some(std::ptr::eq(&*colour, view.overlay.dimmed()))
}

/// Switches the modes without persisting them (self-checks).
pub fn apply_for_selftest(f: impl FnOnce(&mut Settings)) {
    with_modes(|m| {
        let mut s = m.settings();
        f(&mut s);
        m.apply(s, false);
    });
}

/// View menu items for the modes (targets: the shared controller).
pub fn view_menu_items(mtm: MainThreadMarker) -> Vec<Retained<NSMenuItem>> {
    let modes = shared(mtm);
    let item = |title: &str, action: Sel, key: &str, tag: isize| {
        // SAFETY: `modes` implements `action`; menu items hold their target
        // weakly and the controller lives for the whole process.
        let item = unsafe {
            let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            );
            item.setTarget(Some(&modes));
            item
        };
        item.setTag(tag);
        item
    };
    let submenu = |title: &str, items: Vec<Retained<NSMenuItem>>| {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
        for i in &items {
            menu.addItem(i);
        }
        let top = NSMenuItem::new(mtm);
        top.setTitle(&NSString::from_str(title));
        top.setSubmenu(Some(&menu));
        top
    };
    let focus_on = submenu(
        "Focus On",
        vec![
            item("Sentence", sel!(focusOnSentence:), "", 0),
            item("Paragraph", sel!(focusOnParagraph:), "", 0),
        ],
    );
    let classes = (0..PartOfSpeech::ALL.len())
        .map(|i| {
            let title = crate::pos::title(crate::pos::class(i));
            item(title, sel!(toggleSyntaxHighlight:), "", i as isize)
        })
        .collect();
    let syntax = submenu("Syntax Highlight", classes);
    // Key equivalents are ⌘-only by default: ⌘D, ⌘T.
    vec![
        item("Focus Mode", sel!(toggleFocusMode:), "d", 0),
        focus_on,
        item("Typewriter Mode", sel!(toggleTypewriterMode:), "t", 0),
        NSMenuItem::separatorItem(mtm),
        syntax,
    ]
}

impl Modes {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ModesIvars {
            settings: Cell::new(Settings::load().with_env()),
            view: OnceCell::new(),
            state: RefCell::new(State {
                tagger: Tagger::new(),
                ..State::default()
            }),
            repaint_next: Cell::new(false),
            log_timing: std::env::var_os("PURSION_OVERLAY_TIMING").is_some(),
        });
        // SAFETY: `-[NSObject init]` takes no arguments and returns `self`.
        unsafe { msg_send![super(this), init] }
    }

    pub fn settings(&self) -> Settings {
        self.ivars().settings.get()
    }

    pub fn stats(&self) -> Stats {
        self.ivars()
            .state
            .try_borrow()
            .map(|s| s.stats)
            .unwrap_or_default()
    }

    pub fn reset_stats(&self) {
        if let Ok(mut state) = self.ivars().state.try_borrow_mut() {
            state.stats = Stats::default();
        }
    }

    fn attach(&self, editor: &Editor) {
        let Some(storage) = editor.storage() else {
            return;
        };
        let Some(overlay) = Overlay::new(&editor.text_view) else {
            eprintln!("modes: no TextKit 2 layout manager; writing modes disabled");
            return;
        };
        let clip = editor.clip_view();
        let center = NSNotificationCenter::defaultCenter();
        let observe = |selector: Sel, name: &NSString, object: &AnyObject| {
            // SAFETY: `self` implements `selector` with the observer
            // signature; the centre holds observers weakly and the
            // controller lives for the whole process.
            unsafe {
                center.addObserver_selector_name_object(self, selector, Some(name), Some(object));
            }
        };
        // SAFETY: AppKit-exported notification names.
        unsafe {
            observe(
                sel!(textViewDidChangeSelection:),
                NSTextViewDidChangeSelectionNotification,
                &editor.text_view,
            );
            observe(
                sel!(textStorageDidProcessEditing:),
                NSTextStorageDidProcessEditingNotification,
                &storage,
            );
            observe(
                sel!(clipViewBoundsDidChange:),
                NSViewBoundsDidChangeNotification,
                &clip,
            );
            observe(
                sel!(clipViewFrameDidChange:),
                NSViewFrameDidChangeNotification,
                &clip,
            );
        }
        clip.setPostsBoundsChangedNotifications(true);
        let _ = self.ivars().view.set(View {
            text_view: editor.text_view.clone(),
            scroll_view: editor.scroll_view.clone(),
            storage,
            overlay,
        });
        editor.set_typewriter(self.settings().typewriter_active());
        if let Some(caret) = std::env::var("PURSION_CARET")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
        {
            let len = editor.text_view.string().length();
            editor
                .text_view
                .setSelectedRange(NSRange::new(caret.min(len), 0));
        }
        self.ivars().repaint_next.set(true);
        self.refresh(Viewport::LayOut);
        // After the first layout: centre without animation.
        DispatchQueue::main().exec_async(|| {
            with_modes(|m| {
                m.centre(false);
            })
        });
        if std::env::var_os(selftest::ENV_VAR).is_some() {
            selftest::schedule();
        }
    }

    /// Applies a settings change from the menu: persist, repaint, and
    /// switch typewriter centring if Focus/Typewriter changed it.
    fn change(&self, f: impl FnOnce(&mut Settings)) {
        let mut new = self.settings();
        f(&mut new);
        self.apply(new, true);
    }

    /// Switches to `new` settings (persisting them with `persist`).
    fn apply(&self, new: Settings, persist: bool) {
        let old = self.settings();
        if new == old {
            return;
        }
        if persist {
            new.save();
        }
        self.ivars().settings.set(new);
        if new.focus != old.focus || new.pos != old.pos || new.unit != old.unit {
            match self.ivars().state.try_borrow_mut() {
                Ok(mut state) => state.repaint_all = true,
                Err(_) => self.ivars().repaint_next.set(true),
            }
            self.refresh(Viewport::LayOut);
        }
        if new.typewriter_active() != old.typewriter_active() {
            let on = new.typewriter_active();
            crate::delegate::with_app(|app| {
                if let Some(editor) = app.editor() {
                    editor.set_typewriter(on);
                }
            });
            if on {
                // Insets changed; centre once layout caught up.
                DispatchQueue::main().exec_async(|| {
                    with_modes(|m| {
                        m.centre(true);
                    })
                });
            }
        }
    }

    /// Text storage finished an edit (characters): remember where, move the
    /// painted bookkeeping with it, and make sure a pass follows even if no
    /// selection change does (e.g. Replace All).
    fn note_edit(&self) {
        let Some(view) = self.ivars().view.get() else {
            return;
        };
        let storage = &view.storage;
        if !storage
            .editedMask()
            .contains(NSTextStorageEditActions::EditedCharacters)
        {
            return;
        }
        let edited = storage.editedRange();
        let Some(old_len) = edited.length.checked_add_signed(-storage.changeInLength()) else {
            return;
        };
        let old = Utf16Range::from_location_length(edited.location, old_len);
        let Ok(mut state) = self.ivars().state.try_borrow_mut() else {
            self.ivars().repaint_next.set(true);
            return;
        };
        state.dirty = Some(merge_dirty(state.dirty, old, edited.length));
        shift_ranges(&mut state.tagged, old, edited.length);
        if !state.flush_queued {
            state.flush_queued = true;
            DispatchQueue::main().exec_async(|| {
                with_modes(|m| {
                    if let Ok(mut state) = m.ivars().state.try_borrow_mut() {
                        state.flush_queued = false;
                    }
                    m.refresh(Viewport::LayOut);
                });
            });
        }
    }

    /// The overlay pass (see the module docs).
    pub fn refresh(&self, viewport: Viewport) {
        let Some(view) = self.ivars().view.get() else {
            return;
        };
        if !view.storage.editedMask().is_empty() {
            // Mid-edit (inside processEditing): the queued flush will run.
            return;
        }
        let Ok(mut guard) = self.ivars().state.try_borrow_mut() else {
            return;
        };
        let state = &mut *guard;
        let settings = self.settings();
        let started = Instant::now();
        let string = view.storage.string();
        let len = string.length();
        let all = Utf16Range::new(0, len);
        // Clamped: never hand NSString an out-of-range offset.
        let dirty = state
            .dirty
            .take()
            .map(|d| Utf16Range::new(d.start.min(len), d.end.min(len)));
        let mut repaint_all =
            std::mem::take(&mut state.repaint_all) | self.ivars().repaint_next.replace(false);
        if dirty.is_some_and(|d| d.len() * 2 > len) {
            // A load / reload / select-all paste: start over.
            repaint_all = true;
            state.language_sample = None;
        }
        if repaint_all {
            view.overlay.paint(all, None, &[]);
            state.tagged.clear();
            state.painted_focus = None;
        }
        // Guess the language again while the text is still growing from
        // a very short start (a guess from a few words is unreliable).
        let guess = state
            .language_sample
            .is_none_or(|sample| sample < crate::pos::LANGUAGE_SAMPLE && len >= sample * 2 + 64);
        if !settings.pos.is_empty() && guess {
            if let Some(tagger) = state.tagger.as_mut() {
                tagger.detect_language(&string);
            }
            state.language_sample = Some(len.min(crate::pos::LANGUAGE_SAMPLE));
        }
        let mut spans = std::mem::take(&mut state.spans);
        spans.clear();
        let mut work = false;
        if settings.focus {
            let selection = view.text_view.selectedRange();
            let focus = utf16(crate::focus::focus_for_selection(
                &string,
                selection,
                settings.unit,
            ));
            if state.painted_focus != Some(focus) || dirty.is_some() || repaint_all {
                if let Some(tagger) = state.tagger.as_ref() {
                    let range = tag_range_for(&string, focus);
                    tagger.tag(&view.storage, ns(range), settings.pos, &mut spans);
                }
                view.overlay.paint(all, Some(focus), &spans);
                state.painted_focus = Some(focus);
                state.tagged.clear();
                work = true;
            }
        } else if !settings.pos.is_empty() {
            state.painted_focus = None;
            if let Some(d) = dirty {
                let paragraphs = utf16(string.paragraphRangeForRange(ns(d)));
                cut(&mut state.tagged, paragraphs);
                if paragraphs.len() <= LONG_PARAGRAPH {
                    // Tag what was typed into now, visible or not: it is
                    // where the caret is.
                    self.tag_and_paint(view, state, &string, paragraphs, &mut spans);
                }
                work = true;
            }
            if let Some(visible) = visible_range(view, viewport) {
                let want = expand_to_paragraphs(&string, visible);
                for gap in gaps(&state.tagged, want) {
                    self.tag_and_paint(view, state, &string, gap, &mut spans);
                    work = true;
                }
            }
        } else {
            state.painted_focus = None;
            state.tagged.clear();
        }
        state.spans = spans;
        if work || repaint_all {
            let elapsed = started.elapsed();
            let stats = &mut state.stats;
            stats.passes += 1;
            stats.total += elapsed;
            stats.max = stats.max.max(elapsed);
            if self.ivars().log_timing {
                eprintln!(
                    "modes: overlay pass {:.2} ms ({len} units, focus {}, pos {})",
                    elapsed.as_secs_f64() * 1e3,
                    settings.focus,
                    !settings.pos.is_empty()
                );
            }
        }
    }

    /// Tags `range` (snapped to word edges), paints it and records it.
    fn tag_and_paint(
        &self,
        view: &View,
        state: &mut State,
        string: &NSString,
        range: Utf16Range,
        spans: &mut Vec<PosSpan>,
    ) {
        let range = snap_to_words(string, range);
        if range.is_empty() {
            return;
        }
        spans.clear();
        if let Some(tagger) = state.tagger.as_ref() {
            tagger.tag(&view.storage, ns(range), self.settings().pos, spans);
        }
        view.overlay.paint(range, None, spans);
        insert_range(&mut state.tagged, range);
    }

    /// Typewriter centring after a selection change (typing, arrows).
    /// Skipped for range selections and while a mouse button is down, so
    /// drag-selecting never scrolls under the pointer.
    fn centre_if_typing(&self) {
        let Some(view) = self.ivars().view.get() else {
            return;
        };
        if !self.settings().typewriter_active()
            || view.text_view.selectedRange().length != 0
            || NSEvent::pressedMouseButtons() != 0
        {
            return;
        }
        if view.storage.editedMask().is_empty() {
            self.centre(true);
        } else {
            DispatchQueue::main().exec_async(|| {
                with_modes(|m| {
                    m.centre(true);
                })
            });
        }
    }

    /// Centres the caret line now (typewriter mode only).
    pub fn centre(&self, animate: bool) -> Option<objc2_foundation::NSRect> {
        let view = self.ivars().view.get()?;
        if !self.settings().typewriter_active() {
            return None;
        }
        let mtm = MainThreadMarker::from(self);
        crate::typewriter::centre_caret(mtm, &view.text_view, &view.scroll_view, animate)
    }
}

/// The range to tag for a focus range: its paragraph, but at most
/// `VIEWPORT_MARGIN` units on either side of the focus range.
fn tag_range_for(string: &NSString, focus: Utf16Range) -> Utf16Range {
    let paragraph = utf16(string.paragraphRangeForRange(ns(focus)));
    let start = paragraph
        .start
        .max(focus.start.saturating_sub(VIEWPORT_MARGIN));
    let end = paragraph.end.min(focus.end + VIEWPORT_MARGIN);
    snap_to_words(string, Utf16Range::new(start, end.max(start)))
}

/// Whether a pass may lay out the viewport to learn what is visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Viewport {
    /// Use the last viewport layout. On a keystroke the edited paragraph
    /// is handled as dirty text and the viewport has not moved, so this
    /// skips a layout pass the display cycle is about to do anyway.
    AsLaidOut,
    /// Lay out the viewport for the current scroll position first
    /// (scrolling, settings changes, queued passes).
    LayOut,
}

/// The text range TextKit 2 lays out for the visible area.
fn visible_range(view: &View, viewport: Viewport) -> Option<Utf16Range> {
    let tlm = view.text_view.textLayoutManager()?;
    let controller = tlm.textViewportLayoutController();
    if viewport == Viewport::LayOut {
        controller.layoutViewport();
    }
    let range = controller.viewportRange()?;
    let content = tlm.textContentManager()?;
    let base = content.documentRange().location();
    let start = content.offsetFromLocation_toLocation(&base, &range.location());
    let end = content.offsetFromLocation_toLocation(&base, &range.endLocation());
    let start = usize::try_from(start).ok()?;
    let end = usize::try_from(end).ok()?.max(start);
    Some(Utf16Range::new(start, end))
}

/// `visible` plus a margin, grown to whole paragraphs unless a paragraph
/// is very long.
fn expand_to_paragraphs(string: &NSString, visible: Utf16Range) -> Utf16Range {
    let len = string.length();
    let start = visible.start.saturating_sub(VIEWPORT_MARGIN).min(len);
    let end = (visible.end + VIEWPORT_MARGIN).min(len);
    let first = utf16(string.paragraphRangeForRange(NSRange::new(start, 0)));
    let last = utf16(string.paragraphRangeForRange(NSRange::new(end, 0)));
    let start = if first.len() <= LONG_PARAGRAPH {
        first.start
    } else {
        start
    };
    let end = if last.len() <= LONG_PARAGRAPH {
        last.end
    } else {
        end
    };
    Utf16Range::new(start, end.max(start))
}

/// Grows `r` outward to whitespace (at most `SNAP_LIMIT` units each way),
/// so tagging never starts or ends inside a word.
fn snap_to_words(string: &NSString, r: Utf16Range) -> Utf16Range {
    let len = string.length();
    let r = Utf16Range::new(r.start.min(len), r.end.min(len));
    let space = NSCharacterSet::whitespaceAndNewlineCharacterSet();
    let start = if r.start == 0 {
        0
    } else {
        let lo = r.start.saturating_sub(SNAP_LIMIT);
        let hit = string.rangeOfCharacterFromSet_options_range(
            &space,
            NSStringCompareOptions::BackwardsSearch,
            NSRange::new(lo, r.start - lo),
        );
        if hit.location == objc2_foundation::NSNotFound as usize {
            r.start
        } else {
            hit.location + hit.length
        }
    };
    let end = if r.end >= len {
        len
    } else {
        let hi = (r.end + SNAP_LIMIT).min(len);
        let hit = string.rangeOfCharacterFromSet_options_range(
            &space,
            NSStringCompareOptions::empty(),
            NSRange::new(r.end, hi - r.end),
        );
        if hit.location == objc2_foundation::NSNotFound as usize {
            r.end
        } else {
            hit.location
        }
    };
    Utf16Range::new(start, end.max(start))
}

// ----- Self-check -----------------------------------------------------------

/// `PURSION_MODES_SELFTEST=1`: checks the overlay rule on the live view,
/// that overlays never touch the text storage or undo, times overlay passes
/// on simulated keystrokes (run it on a 1 MB file for the perf budget) and
/// reports typewriter centring. Lines start with `modes-selftest:`; lines
/// ending in `FAIL` are failures. Typing is real: use a scratch file.
pub mod selftest {
    use std::ptr::NonNull;

    use block2::RcBlock;
    use objc2::runtime::AnyObject;
    use objc2::DefinedClass;
    use objc2_app_kit::{NSColor, NSForegroundColorAttributeName, NSTextInputClient};
    use objc2_foundation::{NSNotFound, NSRange, NSString, NSTimer};
    use pursion_style::{FocusUnit, Utf16Range};

    use super::{utf16, with_modes, Modes, PosKinds, Settings};

    pub const ENV_VAR: &str = "PURSION_MODES_SELFTEST";
    /// Keystrokes timed per mode.
    const KEYSTROKES: usize = 40;
    /// Per-keystroke budget for the overlay pass.
    const BUDGET_MS: f64 = 8.0;

    fn check(ok: bool, what: &str) {
        eprintln!("modes-selftest: {what}: {}", if ok { "ok" } else { "FAIL" });
    }

    fn after(seconds: f64, f: fn(&Modes)) {
        let block = RcBlock::new(move |_t: NonNull<NSTimer>| with_modes(f));
        // SAFETY: the block captures only a fn pointer (Send); a scheduled
        // timer fires on the current (main) run loop.
        let _ = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_repeats_block(seconds, false, &block)
        };
    }

    pub fn schedule() {
        after(0.6, rule_step);
        after(1.0, |m| typing_step(m, true, PosKinds::default(), "focus"));
        after(1.6, |m| typing_step(m, true, PosKinds::all(), "focus+pos"));
        after(2.2, |m| typing_step(m, false, PosKinds::all(), "pos"));
        after(2.8, typewriter_on_step);
        after(3.3, typewriter_check_step);
    }

    /// Switches modes without persisting them.
    fn set(m: &Modes, f: impl FnOnce(&mut Settings)) {
        let mut s = m.settings();
        f(&mut s);
        m.apply(s, false);
    }

    fn same(object: &AnyObject, colour: &NSColor) -> bool {
        std::ptr::eq(
            object as *const AnyObject as *const u8,
            colour as *const NSColor as *const u8,
        )
    }

    /// Checks the visible area against the overlay rule, and that the
    /// overlay never touches the storage or undo.
    fn rule_step(m: &Modes) {
        let Some(view) = m.ivars().view.get() else {
            check(false, "attached");
            return;
        };
        let saved = m.settings();
        let undo_before = view.text_view.undoManager().is_some_and(|u| u.canUndo());
        set(m, |s| {
            s.focus = true;
            s.unit = FocusUnit::Sentence;
            s.pos = PosKinds::all();
        });
        // Focus implies typewriter: bring the caret (and focus) into view.
        m.centre(false);
        let string = view.storage.string();
        let len = string.length();
        let focus = utf16(crate::focus::focus_for_selection(
            &string,
            view.text_view.selectedRange(),
            FocusUnit::Sentence,
        ));
        let visible =
            super::visible_range(view, super::Viewport::LayOut).unwrap_or(Utf16Range::new(0, 0));
        let visible = Utf16Range::new(visible.start.min(len), visible.end.min(len));
        let dimmed = view.overlay.dimmed();
        let (mut dim_ok, mut lit_ok, mut coloured, mut checked) = (true, true, 0, 0);
        let mut outside = None;
        for at in (visible.start..visible.end).step_by(3) {
            let colour = view.overlay.colour_at(at);
            let is_dim = colour.as_deref().is_some_and(|c| std::ptr::eq(c, dimmed));
            checked += 1;
            if focus.contains(at) {
                lit_ok &= !is_dim;
                coloured += usize::from(colour.is_some());
            } else {
                outside.get_or_insert(at);
                dim_ok &= is_dim;
            }
        }
        eprintln!(
            "modes-selftest: focus {focus:?}, visible {visible:?}, {checked} offsets \
             checked, {coloured} POS-coloured in focus"
        );
        check(dim_ok, "outside focus is dimmed");
        check(lit_ok, "inside focus is not dimmed");
        let mut expected = Vec::new();
        if let Ok(state) = m.ivars().state.try_borrow() {
            if let Some(tagger) = state.tagger.as_ref() {
                tagger.tag(
                    &view.storage,
                    super::ns(focus),
                    PosKinds::all(),
                    &mut expected,
                );
            }
        }
        eprintln!(
            "modes-selftest: tagger finds {} words in focus",
            expected.len()
        );
        check(
            (coloured > 0) == !expected.is_empty() || !focus.intersects(&visible),
            "POS colours inside focus",
        );
        if let Some(at) = outside {
            // SAFETY: `at` < length; a null effective-range pointer is
            // allowed; AppKit-exported key.
            let fg = unsafe {
                view.storage.attribute_atIndex_effectiveRange(
                    NSForegroundColorAttributeName,
                    at,
                    std::ptr::null_mut(),
                )
            };
            check(
                !fg.is_some_and(|c| same(&c, dimmed)),
                "text storage keeps the styler's colour",
            );
        }
        let undo_after = view.text_view.undoManager().is_some_and(|u| u.canUndo());
        check(undo_before == undo_after, "no undo registered");
        set(m, |s| {
            s.focus = false;
            s.pos = PosKinds::default();
        });
        let left = (visible.start..visible.end)
            .step_by(7)
            .filter(|&at| view.overlay.colour_at(at).is_some())
            .count();
        check(left == 0, "modes off leave no overrides");
        m.apply(saved, false);
    }

    /// Types `KEYSTROKES` characters at the caret and times the passes.
    fn typing_step(m: &Modes, focus: bool, pos: PosKinds, label: &str) {
        let Some(view) = m.ivars().view.get() else {
            return;
        };
        let saved = m.settings();
        set(m, |s| {
            s.focus = focus;
            s.unit = FocusUnit::Sentence;
            s.pos = pos;
        });
        let caret = view.text_view.selectedRange().location;
        view.text_view.setSelectedRange(NSRange::new(caret, 0));
        m.reset_stats();
        for ch in "Quick brown words. ".chars().cycle().take(KEYSTROKES) {
            // SAFETY: an NSString argument; NSNotFound replaces the selection.
            unsafe {
                view.text_view.insertText_replacementRange(
                    &NSString::from_str(&ch.to_string()),
                    NSRange::new(NSNotFound as usize, 0),
                );
            }
        }
        let stats = m.stats();
        let avg = if stats.passes == 0 {
            0.0
        } else {
            stats.total.as_secs_f64() * 1e3 / f64::from(stats.passes)
        };
        let max = stats.max.as_secs_f64() * 1e3;
        eprintln!(
            "modes-selftest: {label}: {} passes for {KEYSTROKES} keystrokes in {} units: \
             avg {avg:.2} ms, max {max:.2} ms",
            stats.passes,
            view.storage.length()
        );
        check(
            stats.passes as usize >= KEYSTROKES,
            &format!("{label}: a pass per keystroke"),
        );
        check(
            max < BUDGET_MS,
            &format!("{label}: max pass under {BUDGET_MS} ms"),
        );
        m.apply(saved, false);
    }

    /// Turns typewriter mode on and types, so the caret line is centred
    /// (animated) the way it is while writing.
    fn typewriter_on_step(m: &Modes) {
        let Some(view) = m.ivars().view.get() else {
            return;
        };
        set(m, |s| s.typewriter = true);
        // SAFETY: an NSString argument; NSNotFound replaces the selection.
        unsafe {
            view.text_view.insertText_replacementRange(
                &NSString::from_str("x"),
                NSRange::new(NSNotFound as usize, 0),
            );
        }
    }

    /// After the scroll animation: compares the caret line with the
    /// viewport centre.
    fn typewriter_check_step(m: &Modes) {
        let Some(view) = m.ivars().view.get() else {
            return;
        };
        let selection = view.text_view.selectedRange();
        let line = crate::typewriter::caret_line_rect(&view.text_view, selection.location);
        let clip = view.scroll_view.contentView().bounds();
        match line {
            Some(line) => {
                let mid = line.origin.y + line.size.height / 2.0;
                let centre = clip.origin.y + clip.size.height / 2.0;
                eprintln!(
                    "modes-selftest: typewriter caret line mid {mid:.1}, \
                     viewport centre {centre:.1} (scrolled to {:.1})",
                    clip.origin.y
                );
                check((mid - centre).abs() <= 1.0, "typewriter caret line centred");
            }
            None => check(false, "typewriter caret rect"),
        }
        eprintln!("modes-selftest: done");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(start: usize, end: usize) -> Utf16Range {
        Utf16Range::new(start, end)
    }

    #[test]
    fn split_by_focus() {
        assert_eq!(
            split(r(0, 100), r(10, 20)),
            [r(0, 10), r(10, 20), r(20, 100)]
        );
        assert_eq!(
            split(r(30, 50), r(10, 20)),
            [r(30, 30), r(30, 30), r(30, 50)]
        );
        assert_eq!(split(r(0, 15), r(10, 20)), [r(0, 10), r(10, 15), r(15, 15)]);
    }

    #[test]
    fn dirty_merges_through_edits() {
        // Typing two characters at 10.
        let d = merge_dirty(None, r(10, 10), 1);
        assert_eq!(d, r(10, 11));
        let d = merge_dirty(Some(d), r(11, 11), 1);
        assert_eq!(d, r(10, 12));
        // An edit before the dirty range shifts it.
        let d = merge_dirty(Some(r(10, 12)), r(0, 4), 0);
        assert_eq!(d, r(0, 8));
        // Deleting across it.
        let d = merge_dirty(Some(r(10, 12)), r(5, 11), 0);
        assert_eq!(d, r(5, 6));
    }

    #[test]
    fn shifting_cuts_the_edit() {
        let mut v = vec![r(0, 10), r(20, 30), r(40, 50)];
        shift_ranges(&mut v, r(25, 27), 5);
        assert_eq!(v, vec![r(0, 10), r(20, 25), r(30, 33), r(43, 53)]);
        let mut v = vec![r(0, 10), r(20, 30)];
        shift_ranges(&mut v, r(15, 15), 2);
        assert_eq!(v, vec![r(0, 10), r(22, 32)]);
        let mut v = vec![r(0, 100)];
        shift_ranges(&mut v, r(10, 90), 0);
        assert_eq!(v, vec![r(0, 10), r(10, 20)]);
    }

    #[test]
    fn ranges_insert_and_gaps() {
        let mut v = Vec::new();
        insert_range(&mut v, r(10, 20));
        insert_range(&mut v, r(30, 40));
        insert_range(&mut v, r(18, 32));
        insert_range(&mut v, r(50, 60));
        assert_eq!(v, vec![r(10, 40), r(50, 60)]);
        assert_eq!(gaps(&v, r(0, 70)), vec![r(0, 10), r(40, 50), r(60, 70)]);
        assert_eq!(gaps(&v, r(12, 38)), Vec::<Utf16Range>::new());
        cut(&mut v, r(35, 55));
        assert_eq!(v, vec![r(10, 35), r(55, 60)]);
    }
}
