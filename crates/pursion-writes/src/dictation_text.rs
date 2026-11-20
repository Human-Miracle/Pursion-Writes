//! Turns recognized speech into the text that dictation inserts (pure Rust,
//! no AppKit).
//!
//! STUB: this branch only needs the contract to compile. The real
//! implementation (filler-word removal, spoken Markdown commands,
//! capitalisation) lands from the text-logic branch and replaces this file.

/// What dictation does to recognized text before inserting it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceOptions {
    /// Drop filler words ("um", "uh", …).
    pub remove_fillers: bool,
    /// Turn spoken commands ("new paragraph", "heading", …) into Markdown.
    pub spoken_markdown: bool,
}

impl Default for VoiceOptions {
    fn default() -> Self {
        Self {
            remove_fillers: true,
            spoken_markdown: true,
        }
    }
}

/// Turn one FINAL recognized segment into the text to insert at the caret.
/// before: up to ~200 chars of document text immediately before the caret (for spacing and capitalisation decisions).
pub fn process_segment(before: &str, raw: &str, opts: &VoiceOptions) -> String {
    let _ = opts;
    let text = raw.trim();
    if text.is_empty() {
        return String::new();
    }
    if before.is_empty() || before.ends_with(char::is_whitespace) {
        text.to_owned()
    } else {
        format!(" {text}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_trims_and_spaces() {
        let o = VoiceOptions::default();
        assert_eq!(process_segment("Hello", "  world ", &o), " world");
        assert_eq!(process_segment("Hello ", "world", &o), "world");
        assert_eq!(process_segment("", "world", &o), "world");
        assert_eq!(process_segment("x", "   ", &o), "");
    }
}
