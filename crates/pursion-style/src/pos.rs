//! Parts-of-speech highlighting types.
//!
//! Tagging itself happens in the app crate with `NLTagger`
//! (`NLTagSchemeLexicalClass`) on a background queue; the app converts the
//! resulting `NSRange`s directly into [`PosSpan`]s (both are UTF-16).

use pursion_core::text::Utf16Range;

/// Word classes the syntax-highlight feature can colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PartOfSpeech {
    Adjective,
    Noun,
    Adverb,
    Verb,
    Conjunction,
}

impl PartOfSpeech {
    pub const ALL: [PartOfSpeech; 5] = [
        PartOfSpeech::Adjective,
        PartOfSpeech::Noun,
        PartOfSpeech::Adverb,
        PartOfSpeech::Verb,
        PartOfSpeech::Conjunction,
    ];

    /// Maps an `NLTag` raw string value (e.g. `"Noun"`) to a class. Tags we do
    /// not colour (pronouns, determiners, punctuation, …) return `None`.
    pub fn from_nl_tag(tag: &str) -> Option<Self> {
        match tag {
            "Adjective" => Some(Self::Adjective),
            "Noun" => Some(Self::Noun),
            "Adverb" => Some(Self::Adverb),
            "Verb" => Some(Self::Verb),
            "Conjunction" => Some(Self::Conjunction),
            _ => None,
        }
    }
}

/// One tagged word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PosSpan {
    pub range: Utf16Range,
    pub pos: PartOfSpeech,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_nl_tags() {
        assert_eq!(PartOfSpeech::from_nl_tag("Verb"), Some(PartOfSpeech::Verb));
        assert_eq!(PartOfSpeech::from_nl_tag("Pronoun"), None);
    }
}
