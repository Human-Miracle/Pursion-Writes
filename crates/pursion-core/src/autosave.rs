//! Autosave policy: a pure state machine with an injected clock.
//!
//! The app owns one [`Autosaver`] per document, calls [`Autosaver::note_edit`]
//! on every edit, polls [`Autosaver::should_save`] from a repeating `NSTimer`
//! (e.g. every 250 ms), and calls [`Autosaver::note_saved`] after a successful
//! save. The app also saves unconditionally on window close, app deactivation
//! and quit.

use std::time::{Duration, Instant};

/// Tunables for autosave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutosavePolicy {
    /// Save after the user has been idle (no edits) this long.
    pub idle: Duration,
    /// Never let unsaved edits get older than this, even while typing.
    pub max_unsaved: Duration,
}

impl Default for AutosavePolicy {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(1),
            max_unsaved: Duration::from_secs(10),
        }
    }
}

/// Tracks pending edits for one document.
#[derive(Debug, Clone)]
pub struct Autosaver {
    policy: AutosavePolicy,
    first_unsaved_edit: Option<Instant>,
    last_edit: Option<Instant>,
}

impl Autosaver {
    pub fn new(policy: AutosavePolicy) -> Self {
        Self {
            policy,
            first_unsaved_edit: None,
            last_edit: None,
        }
    }

    /// Record an edit at `now`.
    pub fn note_edit(&mut self, now: Instant) {
        self.first_unsaved_edit.get_or_insert(now);
        self.last_edit = Some(now);
    }

    /// True if a save is due at `now`.
    pub fn should_save(&self, now: Instant) -> bool {
        let (Some(first), Some(last)) = (self.first_unsaved_edit, self.last_edit) else {
            return false;
        };
        now.saturating_duration_since(last) >= self.policy.idle
            || now.saturating_duration_since(first) >= self.policy.max_unsaved
    }

    /// Record a successful save; clears pending state.
    pub fn note_saved(&mut self) {
        self.first_unsaved_edit = None;
        self.last_edit = None;
    }

    /// True if edits are pending.
    pub fn has_pending(&self) -> bool {
        self.first_unsaved_edit.is_some()
    }
}

impl Default for Autosaver {
    fn default() -> Self {
        Self::new(AutosavePolicy::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_and_max_unsaved() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut a = Autosaver::new(AutosavePolicy {
            idle: ms(1000),
            max_unsaved: ms(5000),
        });
        assert!(!a.should_save(t0));
        a.note_edit(t0);
        assert!(!a.should_save(t0 + ms(500)));
        assert!(a.should_save(t0 + ms(1000)));

        // Continuous typing every 500 ms still saves at the 5 s cap.
        for i in 1..10 {
            a.note_edit(t0 + ms(500 * i));
        }
        assert!(a.should_save(t0 + ms(5000)));
        a.note_saved();
        assert!(!a.has_pending());
        assert!(!a.should_save(t0 + ms(9000)));
    }
}
