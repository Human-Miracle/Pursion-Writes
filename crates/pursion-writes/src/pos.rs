//! Syntax highlight: parts-of-speech colouring with `NLTagger`
//! (`NLTagSchemeLexicalClass`).
//!
//! # Threading: main thread, on demand
//!
//! Tagging runs on the main thread, and only ever for small ranges: the
//! paragraph(s) just edited, the focus sentence / paragraph, and paragraphs
//! scrolling into view (see [`crate::overlay`]). A paragraph of prose tags
//! in well under a millisecond, a screenful in a few. Doing it on a GCD
//! queue would mean snapshotting text, carrying `Document::generation()`
//! and dropping results that are stale on arrival — which, while typing,
//! is *every* result, so the edited paragraph would flash uncoloured until
//! the user pauses. On-demand main-thread tagging has no staleness at all
//! and never tags text nobody looks at, so a 1 MB document costs nothing
//! until it is scrolled through.
//!
//! Tagger ranges are `NSRange`s into a substring of the text storage, so
//! they are UTF-16 already; adding the substring's offset gives document
//! offsets ([`PosSpan`] ranges are `Utf16Range`s, the same units).
//!
//! Code spans, code blocks and URLs are never coloured: the styler's
//! [`Restyle`] marks them in the text storage with [`SKIP_ATTRIBUTE`]
//! ([`mark_skipped`]), which moves with edits like any attribute.

use std::cell::RefCell;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::AnyThread;
use objc2_app_kit::{NSColor, NSTextStorage};
use objc2_foundation::{NSNumber, NSRange, NSString};
use objc2_natural_language::{
    NLLanguage, NLTag, NLTagAdjective, NLTagAdverb, NLTagConjunction, NLTagNoun,
    NLTagSchemeLexicalClass, NLTagVerb, NLTagger, NLTaggerOptions, NLTokenUnit,
};
use pursion_style::{PartOfSpeech, PosSpan, Restyle, SpanKind, Utf16Range};

use crate::theme::{dynamic, srgb};

/// Storage attribute (value: `@YES`) on text the tagger must skip.
pub const SKIP_ATTRIBUTE: &str = "PursionSkipPartsOfSpeech";
/// How much text the dominant language is guessed from.
pub const LANGUAGE_SAMPLE: usize = 16 * 1024;

/// Menu order, titles and colour tokens (light, dark) of the classes.
const CLASSES: [(PartOfSpeech, &str, (u32, u32)); 5] = [
    (PartOfSpeech::Adjective, "Adjectives", (0xB47B0D, 0xD9A441)),
    (PartOfSpeech::Noun, "Nouns", (0xC74A2A, 0xE87054)),
    (PartOfSpeech::Adverb, "Adverbs", (0xB23CA4, 0xD772CA)),
    (PartOfSpeech::Verb, "Verbs", (0x1F7FBF, 0x55A9E6)),
    (
        PartOfSpeech::Conjunction,
        "Conjunctions",
        (0x14905A, 0x4CC28A),
    ),
];

/// Position of `pos` in menu order (also its bit in [`PosKinds`]).
pub fn index(pos: PartOfSpeech) -> usize {
    CLASSES.iter().position(|(p, ..)| *p == pos).unwrap_or(0)
}

/// The class at menu position `i` (clamped).
pub fn class(i: usize) -> PartOfSpeech {
    CLASSES[i.min(CLASSES.len() - 1)].0
}

/// Menu title, e.g. "Nouns".
pub fn title(pos: PartOfSpeech) -> &'static str {
    CLASSES[index(pos)].1
}

/// NSUserDefaults key, e.g. `pursion.syntaxHighlight.nouns`.
pub fn defaults_key(pos: PartOfSpeech) -> String {
    format!("pursion.syntaxHighlight.{}", title(pos).to_lowercase())
}

/// The set of enabled word classes (none by default).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PosKinds(u8);

impl PosKinds {
    pub fn all() -> Self {
        Self((1 << CLASSES.len()) - 1)
    }

    pub fn contains(self, pos: PartOfSpeech) -> bool {
        self.0 & (1 << index(pos)) != 0
    }

    pub fn with(self, pos: PartOfSpeech, on: bool) -> Self {
        let bit = 1 << index(pos);
        Self(if on { self.0 | bit } else { self.0 & !bit })
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// `"all"`, `"none"` or a comma list like `"noun,verbs"` (singular or
    /// plural, any case). Unknown names are ignored.
    pub fn parse(spec: &str) -> Self {
        let spec = spec.trim().to_lowercase();
        if spec == "all" || spec == "1" {
            return Self::all();
        }
        spec.split(',')
            .map(str::trim)
            .fold(Self::default(), |kinds, name| {
                match CLASSES.iter().find(|(_, t, _)| {
                    let t = t.to_lowercase();
                    t == name || t.strip_suffix('s') == Some(name)
                }) {
                    Some((pos, ..)) => kinds.with(*pos, true),
                    None => kinds,
                }
            })
    }
}

/// The five POS colours, appearance-dynamic.
pub struct PosColours([Retained<NSColor>; 5]);

impl PosColours {
    pub fn new() -> Self {
        Self(CLASSES.map(|(_, _, (light, dark))| dynamic(srgb(light, 1.0), srgb(dark, 1.0))))
    }

    pub fn get(&self, pos: PartOfSpeech) -> &NSColor {
        &self.0[index(pos)]
    }
}

thread_local! {
    static SKIP_KEY: Retained<NSString> = NSString::from_str(SKIP_ATTRIBUTE);
    static YES: Retained<NSNumber> = NSNumber::new_bool(true);
}

/// Marks the code spans, code blocks and URLs of `restyle` in `storage`
/// with [`SKIP_ATTRIBUTE`]. Call right after the styler applied
/// `restyle` (which reset `restyle.range`, clearing old marks).
/// Attribute-only.
pub fn mark_skipped(storage: &NSTextStorage, restyle: &Restyle) {
    let total = storage.length();
    SKIP_KEY.with(|key| {
        YES.with(|yes| {
            for span in &restyle.spans {
                if !matches!(
                    span.kind,
                    SpanKind::InlineCode | SpanKind::CodeBlock | SpanKind::LinkUrl
                ) {
                    continue;
                }
                let start = span.range.start.min(total);
                let end = span.range.end.min(total);
                if end > start {
                    // SAFETY: a string key with an NSNumber value; the
                    // range is clamped to the storage.
                    unsafe {
                        storage.addAttribute_value_range(
                            key,
                            yes as &AnyObject,
                            NSRange::new(start, end - start),
                        );
                    }
                }
            }
        });
    });
}

/// Runs of [`SKIP_ATTRIBUTE`] inside `range`, ascending.
fn skipped_ranges(storage: &NSTextStorage, range: NSRange) -> Vec<NSRange> {
    let end = (range.location + range.length).min(storage.length());
    let mut out = Vec::new();
    let mut at = range.location;
    SKIP_KEY.with(|key| {
        while at < end {
            let mut run = NSRange::new(at, 0);
            let limit = NSRange::new(at, end - at);
            // SAFETY: `at` < length; `run` is a valid out-pointer; `limit`
            // lies inside the storage.
            let value = unsafe {
                storage.attribute_atIndex_longestEffectiveRange_inRange(key, at, &mut run, limit)
            };
            let run_end = (run.location + run.length).clamp(at + 1, end);
            if value.is_some() {
                out.push(NSRange::new(at, run_end - at));
            }
            at = run_end;
        }
    });
    out
}

/// One reusable `NLTagger` plus the document's dominant language.
pub struct Tagger {
    tagger: Retained<NLTagger>,
    language: Option<Retained<NLLanguage>>,
}

impl Tagger {
    /// `None` if NaturalLanguage lacks the lexical-class scheme.
    pub fn new() -> Option<Self> {
        // SAFETY: framework-exported constant.
        let scheme = unsafe { NLTagSchemeLexicalClass }?;
        let schemes = objc2_foundation::NSArray::from_slice(&[scheme]);
        // SAFETY: designated initialiser with an array of tag schemes.
        let tagger = unsafe { NLTagger::initWithTagSchemes(NLTagger::alloc(), &schemes) };
        Some(Self {
            tagger,
            language: None,
        })
    }

    /// Guesses the dominant language from the start of `string`, so short
    /// paragraphs (a heading, one line) are tagged in the right language.
    pub fn detect_language(&mut self, string: &NSString) {
        let sample = NSRange::new(0, string.length().min(LANGUAGE_SAMPLE));
        let sample = string.rangeOfComposedCharacterSequencesForRange(sample);
        // SAFETY: plain setter/getter on a tagger used on this thread only.
        let language = unsafe {
            self.tagger
                .setString(Some(&string.substringWithRange(sample)));
            self.tagger.dominantLanguage()
        };
        self.language = language.filter(|l| l.to_string() != "und");
    }

    /// Tags `range` of `storage` and appends the words of an enabled class
    /// in `kinds` (document offsets, ascending), skipping marked code/URLs.
    pub fn tag(
        &self,
        storage: &NSTextStorage,
        range: NSRange,
        kinds: PosKinds,
        out: &mut Vec<PosSpan>,
    ) {
        if kinds.is_empty() || range.length == 0 {
            return;
        }
        // SAFETY: framework-exported constants.
        let (Some(scheme), classes) = (unsafe { NLTagSchemeLexicalClass }, unsafe {
            [
                (NLTagAdjective, PartOfSpeech::Adjective),
                (NLTagNoun, PartOfSpeech::Noun),
                (NLTagAdverb, PartOfSpeech::Adverb),
                (NLTagVerb, PartOfSpeech::Verb),
                (NLTagConjunction, PartOfSpeech::Conjunction),
            ]
        }) else {
            return;
        };
        let classes: Vec<(&NLTag, PartOfSpeech)> = classes
            .into_iter()
            .filter_map(|(tag, pos)| Some((tag?, pos)))
            .filter(|(_, pos)| kinds.contains(*pos))
            .collect();
        let sub = storage.string().substringWithRange(range);
        let local = NSRange::new(0, sub.length());
        // SAFETY: plain setters on a tagger used on this thread only.
        unsafe {
            self.tagger.setString(Some(&sub));
            if let Some(language) = &self.language {
                self.tagger.setLanguage_range(language, local);
            }
        }
        let skipped = skipped_ranges(storage, range);
        let base = range.location;
        let found = RefCell::new((out, 0usize));
        let block = RcBlock::new(|tag: *mut NLTag, token: NSRange, _stop: NonNull<Bool>| {
            // SAFETY: NaturalLanguage passes a valid NLTag or nil.
            let Some(tag) = (unsafe { tag.as_ref() }) else {
                return;
            };
            let Some(pos) = classes
                .iter()
                .find(|(t, _)| tag.isEqualToString(t))
                .map(|(_, p)| *p)
            else {
                return;
            };
            let start = base + token.location;
            let end = start + token.length;
            let mut found = found.borrow_mut();
            let (out, skip_at) = &mut *found;
            // Tokens arrive in order: advance past skip runs that end
            // before this token, then test for overlap with the next one.
            while skipped
                .get(*skip_at)
                .is_some_and(|s| s.location + s.length <= start)
            {
                *skip_at += 1;
            }
            if skipped.get(*skip_at).is_some_and(|s| s.location < end) {
                return;
            }
            out.push(PosSpan {
                range: Utf16Range::new(start, end),
                pos,
            });
        });
        let options = NLTaggerOptions::OmitWhitespace
            | NLTaggerOptions::OmitPunctuation
            | NLTaggerOptions::OmitOther;
        // SAFETY: `local` is inside the tagger's string; the block matches
        // the documented `(NLTag, NSRange, BOOL *stop)` signature and does
        // not outlive this call.
        unsafe {
            self.tagger
                .enumerateTagsInRange_unit_scheme_options_usingBlock(
                    local,
                    NLTokenUnit::Word,
                    scheme,
                    options,
                    &block,
                );
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn kinds_parse_and_toggle() {
        assert!(PosKinds::default().is_empty());
        assert_eq!(PosKinds::parse("all"), PosKinds::all());
        let k = PosKinds::parse("Noun, verbs, bogus");
        assert!(k.contains(PartOfSpeech::Noun) && k.contains(PartOfSpeech::Verb));
        assert!(!k.contains(PartOfSpeech::Adverb));
        let k = k.with(PartOfSpeech::Noun, false);
        assert!(!k.contains(PartOfSpeech::Noun));
        assert_eq!(class(index(PartOfSpeech::Adverb)), PartOfSpeech::Adverb);
        assert_eq!(
            defaults_key(PartOfSpeech::Conjunction),
            "pursion.syntaxHighlight.conjunctions"
        );
    }

    #[test]
    fn tags_words_and_skips_code() {
        let Some(tagger) = Tagger::new() else { return };
        let text = "The quick fox runs `fast code` and jumps happily.";
        let storage = NSTextStorage::new();
        storage.replaceCharactersInRange_withString(NSRange::new(0, 0), &NSString::from_str(text));
        let code = text.find('`').unwrap();
        let restyle = Restyle {
            range: Utf16Range::new(0, text.len()),
            spans: vec![pursion_style::StyleSpan::new(
                Utf16Range::new(code + 1, code + 10),
                SpanKind::InlineCode,
            )],
        };
        mark_skipped(&storage, &restyle);
        let mut spans = Vec::new();
        tagger.tag(
            &storage,
            NSRange::new(0, text.len()),
            PosKinds::all(),
            &mut spans,
        );
        let word = |s: &PosSpan| &text[s.range.start..s.range.end];
        let words: Vec<_> = spans.iter().map(|s| (word(s), s.pos)).collect();
        assert!(words.contains(&("fox", PartOfSpeech::Noun)), "{words:?}");
        assert!(words.contains(&("runs", PartOfSpeech::Verb)), "{words:?}");
        assert!(
            words.contains(&("and", PartOfSpeech::Conjunction)),
            "{words:?}"
        );
        assert!(words.iter().all(|(w, _)| *w != "fast" && *w != "code"));
    }
}
