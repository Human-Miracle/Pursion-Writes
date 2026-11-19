//! Search for Pursion Writes (pure Rust, no AppKit).
//!
//! * [`fuzzy`] — fuzzy matching of note paths for the ⌘O quick switcher.
//! * [`index`] — in-memory full-text index for ⌘⇧F.
//! * [`links`] — outgoing links and backlinks between notes.
//! * [`worker`] — a background thread that owns the index and link graph.
//!
//! All ranges handed to the app are UTF-16 ([`Utf16Range`]).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod fuzzy;
pub mod index;
pub mod links;
pub mod worker;

pub use fuzzy::{FuzzyHit, FuzzyMatcher};
pub use index::{SearchHit, SearchIndex};
pub use links::{Backlink, Link, LinkGraph, LinkTarget};
pub use pursion_core::text::Utf16Range;
pub use worker::{IndexRequest, IndexWorker};
