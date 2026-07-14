//! UTF-16 ⇄ UTF-8 index conversion.
//!
//! The Android input-method framework speaks UTF-16 code units; the public API
//! speaks UTF-8 byte offsets. Every conversion in the crate goes through this
//! module (Risk #3 in the plan), so surrogate-pair and emoji edge cases are
//! testable in one place. Conversions never panic: out-of-range input clamps,
//! and an index that would land inside a code point floors to the nearest
//! boundary below (a buggy IME must not be able to corrupt state).

#![deny(unsafe_code)]

/// Length of `s` in UTF-16 code units.
pub(crate) fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// UTF-8 byte offset for a UTF-16 code-unit offset into `s`.
///
/// Clamps past-the-end offsets to `s.len()`; an offset landing between the two
/// units of a surrogate pair floors to the start of that character.
pub(crate) fn byte_for_utf16(s: &str, utf16_offset: usize) -> usize {
    let mut u16_pos = 0;
    for (byte_pos, c) in s.char_indices() {
        if u16_pos >= utf16_offset {
            return byte_pos;
        }
        u16_pos += c.len_utf16();
        // Landed inside this character's surrogate pair: floor.
        if u16_pos > utf16_offset {
            return byte_pos;
        }
    }
    s.len()
}

/// UTF-16 code-unit offset for a UTF-8 byte offset into `s`.
///
/// Clamps past-the-end offsets; a byte offset inside a code point floors to the
/// start of that character.
pub(crate) fn utf16_for_byte(s: &str, byte_offset: usize) -> usize {
    let mut u16_pos = 0;
    for (byte_pos, c) in s.char_indices() {
        if byte_pos + c.len_utf8() > byte_offset {
            return u16_pos;
        }
        u16_pos += c.len_utf16();
    }
    u16_pos
}

/// Floors `byte_offset` to a char boundary of `s` (and clamps to `s.len()`).
pub(crate) fn floor_char_boundary(s: &str, byte_offset: usize) -> usize {
    if byte_offset >= s.len() {
        return s.len();
    }
    let mut offset = byte_offset;
    while !s.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

#[cfg(test)]
mod tests {
    use super::*;

    // "a€😀b": a=1 byte/1 unit, €=3 bytes/1 unit, 😀=4 bytes/2 units, b=1/1.
    const MIXED: &str = "a€😀b";

    #[test]
    fn utf16_lengths() {
        assert_eq!(utf16_len(""), 0);
        assert_eq!(utf16_len("abc"), 3);
        assert_eq!(utf16_len("€"), 1);
        assert_eq!(utf16_len("😀"), 2);
        assert_eq!(utf16_len(MIXED), 5);
        // Family emoji: 4 scalars + 3 ZWJ = 7 code points, 11 UTF-16 units.
        assert_eq!(utf16_len("👨‍👩‍👧‍👦"), 11);
    }

    #[test]
    fn byte_for_utf16_walks_boundaries() {
        assert_eq!(byte_for_utf16(MIXED, 0), 0);
        assert_eq!(byte_for_utf16(MIXED, 1), 1); // after 'a'
        assert_eq!(byte_for_utf16(MIXED, 2), 4); // after '€'
        assert_eq!(byte_for_utf16(MIXED, 4), 8); // after '😀'
        assert_eq!(byte_for_utf16(MIXED, 5), 9); // after 'b'
    }

    #[test]
    fn byte_for_utf16_floors_inside_surrogate_pair() {
        // Offset 3 lands between the high and low surrogate of 😀.
        assert_eq!(byte_for_utf16(MIXED, 3), 4);
    }

    #[test]
    fn byte_for_utf16_clamps_past_end() {
        assert_eq!(byte_for_utf16(MIXED, 100), MIXED.len());
        assert_eq!(byte_for_utf16("", 3), 0);
    }

    #[test]
    fn utf16_for_byte_round_trips_boundaries() {
        for (bytes, units) in [(0, 0), (1, 1), (4, 2), (8, 4), (9, 5)] {
            assert_eq!(utf16_for_byte(MIXED, bytes), units);
            assert_eq!(byte_for_utf16(MIXED, units), bytes);
        }
    }

    #[test]
    fn utf16_for_byte_floors_and_clamps() {
        assert_eq!(utf16_for_byte(MIXED, 2), 1); // inside €
        assert_eq!(utf16_for_byte(MIXED, 6), 2); // inside 😀
        assert_eq!(utf16_for_byte(MIXED, 100), 5);
    }

    #[test]
    fn floor_char_boundary_behaviour() {
        assert_eq!(floor_char_boundary(MIXED, 0), 0);
        assert_eq!(floor_char_boundary(MIXED, 2), 1); // inside €
        assert_eq!(floor_char_boundary(MIXED, 4), 4);
        assert_eq!(floor_char_boundary(MIXED, 7), 4); // inside 😀
        assert_eq!(floor_char_boundary(MIXED, 100), MIXED.len());
    }
}
