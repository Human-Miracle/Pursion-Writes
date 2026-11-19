//! The offset convention for the whole project.
//!
//! # Offset convention (read this)
//!
//! * Text is stored in Rust as UTF-8 `String`/`&str`.
//! * **Every range that crosses into the app crate (and therefore into
//!   `NSString` / `NSTextStorage` / `NSRange`) is a [`Utf16Range`] measured in
//!   UTF-16 code units.** This includes style spans, focus ranges, POS spans,
//!   search-hit ranges, fuzzy-match highlight positions and edit ranges coming
//!   *from* `NSTextView`.
//! * Byte offsets (`usize` / `Range<usize>`) are allowed only *inside* the pure
//!   crates as an implementation detail. They never appear in a public API
//!   that the app crate consumes, except where a function name explicitly says
//!   `byte` (the conversion helpers below).
//!
//! Conversion helpers here are O(n) in the prefix length; callers that convert
//! many offsets in one pass should walk the text once (see [`Utf16Cursor`]).

use crate::error::{CoreError, Result};

/// A half-open range `[start, end)` in UTF-16 code units.
///
/// Maps 1:1 to `NSRange { location: start, length: end - start }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
pub struct Utf16Range {
    pub start: usize,
    pub end: usize,
}

impl Utf16Range {
    /// Creates `[start, end)`. Panics in debug builds if `end < start`.
    pub fn new(start: usize, end: usize) -> Self {
        debug_assert!(start <= end, "Utf16Range end before start");
        Self { start, end }
    }

    /// Builds a range from `NSRange`-style `location`/`length`.
    pub fn from_location_length(location: usize, length: usize) -> Self {
        Self {
            start: location,
            end: location + length,
        }
    }

    /// Length in UTF-16 code units (`NSRange.length`).
    pub fn len(&self) -> usize {
        self.end - self.start
    }

    /// True when `start == end`.
    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }

    /// True if `offset` lies in `[start, end)`.
    pub fn contains(&self, offset: usize) -> bool {
        self.start <= offset && offset < self.end
    }

    /// True if the two ranges share at least one code unit.
    pub fn intersects(&self, other: &Utf16Range) -> bool {
        self.start < other.end && other.start < self.end
    }
}

/// Describes one edit, in UTF-16 units, relative to the text *before* the edit.
///
/// `old` is the replaced range in the old text; `new_len` is the UTF-16 length
/// of the inserted replacement. This is exactly what an
/// `NSTextStorageDelegate` reports (`editedRange` + `changeInLength`), and what
/// `pursion_style::Highlighter::apply_edit` consumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextEdit {
    pub old: Utf16Range,
    pub new_len: usize,
}

impl TextEdit {
    /// The range the replacement occupies in the *new* text.
    pub fn new_range(&self) -> Utf16Range {
        Utf16Range::new(self.old.start, self.old.start + self.new_len)
    }

    /// Signed change in total length (`NSTextStorage.changeInLength`).
    pub fn delta(&self) -> isize {
        self.new_len as isize - self.old.len() as isize
    }
}

/// Total length of `text` in UTF-16 code units (`NSString.length`).
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// Converts a UTF-8 byte offset to a UTF-16 offset.
///
/// Errors if `byte` is past the end or not on a char boundary.
pub fn byte_to_utf16(text: &str, byte: usize) -> Result<usize> {
    if byte > text.len() || !text.is_char_boundary(byte) {
        return Err(CoreError::InvalidRange {
            start: byte,
            end: byte,
            len: utf16_len(text),
        });
    }
    Ok(utf16_len(&text[..byte]))
}

/// Converts a UTF-16 offset to a UTF-8 byte offset.
///
/// Errors if `offset` is past the end or falls in the middle of a surrogate pair.
pub fn utf16_to_byte(text: &str, offset: usize) -> Result<usize> {
    let mut u16_pos = 0usize;
    for (byte, ch) in text.char_indices() {
        if u16_pos == offset {
            return Ok(byte);
        }
        u16_pos += ch.len_utf16();
        if u16_pos > offset {
            break; // offset is inside a surrogate pair
        }
    }
    if u16_pos == offset {
        return Ok(text.len());
    }
    Err(CoreError::InvalidRange {
        start: offset,
        end: offset,
        len: utf16_len(text),
    })
}

/// Converts a [`Utf16Range`] to a byte range in `text`.
pub fn utf16_range_to_bytes(text: &str, range: Utf16Range) -> Result<std::ops::Range<usize>> {
    let invalid = || CoreError::InvalidRange {
        start: range.start,
        end: range.end,
        len: utf16_len(text),
    };
    if range.end < range.start {
        return Err(invalid());
    }
    let start = utf16_to_byte(text, range.start).map_err(|_| invalid())?;
    let end = start + utf16_to_byte(&text[start..], range.len()).map_err(|_| invalid())?;
    Ok(start..end)
}

/// Converts a byte range in `text` to a [`Utf16Range`].
pub fn byte_range_to_utf16(text: &str, range: std::ops::Range<usize>) -> Result<Utf16Range> {
    let start = byte_to_utf16(text, range.start)?;
    let end = byte_to_utf16(text, range.end)?;
    if end < start {
        return Err(CoreError::InvalidRange {
            start,
            end,
            len: utf16_len(text),
        });
    }
    Ok(Utf16Range::new(start, end))
}

/// Forward-only cursor for converting many *ascending* byte offsets to UTF-16
/// in a single pass (used by highlighters that emit spans in order).
#[derive(Debug, Clone)]
pub struct Utf16Cursor<'a> {
    text: &'a str,
    byte: usize,
    utf16: usize,
}

impl<'a> Utf16Cursor<'a> {
    pub fn new(text: &'a str) -> Self {
        Self {
            text,
            byte: 0,
            utf16: 0,
        }
    }

    /// Returns the UTF-16 offset of `byte`. `byte` must be a char boundary and
    /// `>=` every byte passed previously; otherwise an error is returned.
    pub fn to_utf16(&mut self, byte: usize) -> Result<usize> {
        if byte < self.byte || byte > self.text.len() || !self.text.is_char_boundary(byte) {
            return Err(CoreError::InvalidRange {
                start: byte,
                end: byte,
                len: utf16_len(self.text),
            });
        }
        self.utf16 += utf16_len(&self.text[self.byte..byte]);
        self.byte = byte;
        Ok(self.utf16)
    }

    /// Returns the byte offset of UTF-16 offset `utf16`. `utf16` must be
    /// `>=` the cursor's current UTF-16 position (calls to this and
    /// [`Utf16Cursor::to_utf16`] may be mixed) and must not split a
    /// surrogate pair; otherwise an error is returned and the cursor does
    /// not move.
    pub fn to_byte(&mut self, utf16: usize) -> Result<usize> {
        let invalid = || CoreError::InvalidRange {
            start: utf16,
            end: utf16,
            len: utf16_len(self.text),
        };
        if utf16 < self.utf16 {
            return Err(invalid());
        }
        let (mut byte, mut pos) = (self.byte, self.utf16);
        let mut chars = self.text[self.byte..].chars();
        while pos < utf16 {
            let ch = chars.next().ok_or_else(invalid)?;
            pos += ch.len_utf16();
            byte += ch.len_utf8();
        }
        if pos != utf16 {
            return Err(invalid()); // inside a surrogate pair
        }
        self.byte = byte;
        self.utf16 = pos;
        Ok(byte)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // "a" (1) + "é" (1) + "😀" (2 UTF-16, 4 bytes) + "b" (1)
    const S: &str = "aé😀b";

    #[test]
    fn utf16_length_counts_surrogates() {
        assert_eq!(utf16_len(S), 5);
    }

    #[test]
    fn round_trip_offsets() {
        assert_eq!(utf16_to_byte(S, 0).unwrap(), 0);
        assert_eq!(utf16_to_byte(S, 2).unwrap(), 3);
        assert_eq!(utf16_to_byte(S, 4).unwrap(), 7);
        assert_eq!(utf16_to_byte(S, 5).unwrap(), 8);
        assert_eq!(byte_to_utf16(S, 7).unwrap(), 4);
        assert!(utf16_to_byte(S, 3).is_err(), "middle of surrogate pair");
        assert!(utf16_to_byte(S, 6).is_err(), "past end");
        assert!(byte_to_utf16(S, 2).is_err(), "not a char boundary");
    }

    #[test]
    fn range_conversion() {
        let r = Utf16Range::new(2, 4);
        assert_eq!(utf16_range_to_bytes(S, r).unwrap(), 3..7);
        assert_eq!(byte_range_to_utf16(S, 3..7).unwrap(), r);
    }

    #[test]
    fn cursor_is_monotonic() {
        let mut c = Utf16Cursor::new(S);
        assert_eq!(c.to_utf16(3).unwrap(), 2);
        assert_eq!(c.to_utf16(8).unwrap(), 5);
        assert!(c.to_utf16(1).is_err());
    }

    #[test]
    fn cursor_maps_utf16_to_bytes_forward() {
        let mut c = Utf16Cursor::new(S);
        assert_eq!(c.to_byte(0).unwrap(), 0);
        assert_eq!(c.to_byte(2).unwrap(), 3);
        assert!(c.to_byte(3).is_err(), "middle of surrogate pair");
        // A failed call does not move the cursor.
        assert_eq!(c.to_byte(4).unwrap(), 7);
        assert_eq!(c.to_utf16(8).unwrap(), 5);
        assert_eq!(c.to_byte(5).unwrap(), 8);
        assert!(c.to_byte(6).is_err(), "past end");
        assert!(c.to_byte(1).is_err(), "backwards");
    }

    #[test]
    fn edit_delta() {
        let e = TextEdit {
            old: Utf16Range::new(3, 5),
            new_len: 5,
        };
        assert_eq!(e.delta(), 3);
        assert_eq!(e.new_range(), Utf16Range::new(3, 8));
    }
}
