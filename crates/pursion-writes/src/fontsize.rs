//! Body font size (⌘= / ⌘+ bigger, ⌘− smaller, ⌘0 actual size).
//!
//! The size is an integer step in [`MIN_SIZE`]..=[`MAX_SIZE`] points,
//! persisted in `NSUserDefaults` (`pursion.fontSize`). Everything derived
//! from the font (measure, gutter, line height, paragraph styles, the
//! styler's faces) is rebuilt through one path, `AppDelegate::set_font_size`,
//! which calls [`Editor::set_font`](crate::editor::Editor::set_font),
//! [`Styler::set_font`](crate::styling::Styler::set_font) and then restyles
//! the whole document.
//!
//! Because [`TextLayout`](crate::layout::TextLayout) and the styler's face
//! set are handed out as plain `&` references, they are not replaced in
//! place. Instead each size has its own lazily built slot ([`Slots`]) and
//! "changing the size" selects another slot: references stay valid and
//! going back to a size already used costs nothing.

use std::cell::{Cell, OnceCell};

use objc2_foundation::{NSString, NSUserDefaults};

use crate::fonts::BODY_FONT_SIZE;

/// Smallest body size, in points.
pub const MIN_SIZE: f64 = 13.0;
/// Largest body size, in points.
pub const MAX_SIZE: f64 = 28.0;
/// ⌘= / ⌘− step, in points.
pub const STEP: f64 = 1.0;
/// Number of selectable sizes.
const COUNT: usize = (MAX_SIZE - MIN_SIZE + 1.0) as usize;
/// `NSUserDefaults` key.
const DEFAULTS_KEY: &str = "pursion.fontSize";

/// Snaps `size` to a whole point inside the supported range; non-finite
/// values give the default size.
pub fn clamp(size: f64) -> f64 {
    if size.is_finite() {
        size.round().clamp(MIN_SIZE, MAX_SIZE)
    } else {
        BODY_FONT_SIZE
    }
}

/// The next bigger size (unchanged at the maximum).
pub fn bigger(size: f64) -> f64 {
    clamp(size + STEP)
}

/// The next smaller size (unchanged at the minimum).
pub fn smaller(size: f64) -> f64 {
    clamp(size - STEP)
}

/// The persisted size, or the default 17 pt when none was saved.
pub fn stored() -> f64 {
    let defaults = NSUserDefaults::standardUserDefaults();
    let key = NSString::from_str(DEFAULTS_KEY);
    if defaults.objectForKey(&key).is_some() {
        clamp(defaults.doubleForKey(&key))
    } else {
        BODY_FONT_SIZE
    }
}

/// Persists `size`.
pub fn store(size: f64) {
    NSUserDefaults::standardUserDefaults()
        .setDouble_forKey(size, &NSString::from_str(DEFAULTS_KEY));
}

/// One lazily built `T` per font size, plus a "current" selection. All
/// access is from the main thread (interior mutability via `Cell`/`OnceCell`).
pub struct Slots<T> {
    /// The value the object was created with; also the fallback, so
    /// [`Slots::current`] never has to fail.
    initial: T,
    initial_index: usize,
    cells: [OnceCell<T>; COUNT],
    current: Cell<usize>,
}

fn index(size: f64) -> usize {
    // `clamp` keeps the offset within 0..COUNT.
    (clamp(size) - MIN_SIZE) as usize
}

impl<T> Slots<T> {
    /// A set of slots whose current size is `size`, holding `value`.
    pub fn new(size: f64, value: T) -> Self {
        let i = index(size);
        Self {
            initial: value,
            initial_index: i,
            cells: std::array::from_fn(|_| OnceCell::new()),
            current: Cell::new(i),
        }
    }

    /// The value for the selected size.
    pub fn current(&self) -> &T {
        self.cells[self.current.get()]
            .get()
            .unwrap_or(&self.initial)
    }

    /// Selects `size`, building its value with `build` the first time.
    pub fn select(&self, size: f64, build: impl FnOnce() -> T) {
        let i = index(size);
        if i != self.initial_index {
            self.cells[i].get_or_init(build);
        }
        self.current.set(i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_snaps_and_bounds() {
        assert_eq!(clamp(17.4), 17.0);
        assert_eq!(clamp(2.0), MIN_SIZE);
        assert_eq!(clamp(99.0), MAX_SIZE);
        assert_eq!(clamp(f64::NAN), BODY_FONT_SIZE);
    }

    #[test]
    fn steps_stop_at_the_ends() {
        assert_eq!(bigger(17.0), 18.0);
        assert_eq!(smaller(17.0), 16.0);
        assert_eq!(bigger(MAX_SIZE), MAX_SIZE);
        assert_eq!(smaller(MIN_SIZE), MIN_SIZE);
    }

    #[test]
    fn default_size_is_in_range() {
        assert_eq!(clamp(BODY_FONT_SIZE), BODY_FONT_SIZE);
    }

    #[test]
    fn slots_build_once_and_switch() {
        let slots = Slots::new(17.0, "seventeen".to_owned());
        assert_eq!(slots.current(), "seventeen");
        slots.select(20.0, || "twenty".to_owned());
        assert_eq!(slots.current(), "twenty");
        // Already built: the closure must not run again.
        slots.select(20.0, || unreachable!("slot already built"));
        slots.select(17.0, || unreachable!("initial slot needs no build"));
        assert_eq!(slots.current(), "seventeen");
        slots.select(20.0, || unreachable!("slot already built"));
        assert_eq!(slots.current(), "twenty");
    }

    #[test]
    fn slots_reference_survives_selection() {
        let slots = Slots::new(17.0, 17);
        let before = slots.current();
        slots.select(18.0, || 18);
        assert_eq!(*before, 17);
        assert_eq!(*slots.current(), 18);
    }
}
