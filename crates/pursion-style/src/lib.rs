//! Markdown styling logic for Pursion Writes (pure Rust, no AppKit).
//!
//! * [`highlight`] — incremental Markdown highlighting into [`StyleSpan`]s.
//! * [`focus`] — sentence / paragraph ranges for focus mode.
//! * [`pos`] — parts-of-speech span types (tagging runs in the app via NLTagger).
//! * [`html`] — Markdown -> HTML for the preview.
//!
//! All public ranges are [`Utf16Range`] (UTF-16 code units), ready to become
//! `NSRange`s. See `pursion_core::text` for the convention.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod focus;
pub mod highlight;
pub mod html;
pub mod pos;
pub mod span;

pub use focus::{focus_range, FocusUnit};
pub use highlight::{Highlighter, Restyle};
pub use html::to_html;
pub use pos::{PartOfSpeech, PosSpan};
pub use pursion_core::text::{TextEdit, Utf16Range};
pub use span::{SpanKind, StyleSpan};
