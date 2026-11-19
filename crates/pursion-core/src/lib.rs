//! Core, platform-independent model for Pursion Writes.
//!
//! * [`text`] — the offset convention ([`Utf16Range`]) and UTF-8 <-> UTF-16 conversion.
//! * [`document`] — the in-memory buffer for one Markdown file.
//! * [`save`] — atomic writes to disk.
//! * [`autosave`] — a pure, clock-injected autosave policy.
//! * [`vault`] — a library folder of Markdown files.
//! * [`watch`] — background file watching (via `notify`).
//!
//! This crate never touches AppKit and never uses `unsafe`.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod autosave;
pub mod document;
pub mod error;
pub mod save;
pub mod text;
pub mod vault;
pub mod watch;

pub use autosave::{AutosavePolicy, Autosaver};
pub use document::{conflict_copy_path, DiskState, Document, ExternalChange};
pub use error::{CoreError, Result};
pub use save::atomic_write;
pub use text::{TextEdit, Utf16Range};
pub use vault::{validate_name, FolderEntry, Vault, VaultEntry, MAX_NAME_BYTES};
pub use watch::{RecursiveMode, VaultEvent, VaultWatcher};
