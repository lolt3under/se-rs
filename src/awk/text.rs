//! Character positions in byte strings.
//!
//! awk's string functions count characters. A byte that is not part of a valid
//! UTF-8 sequence counts as one character, so any input has a length.

/// Byte length of the character at the start of `text`; zero if empty.
#[inline]
fn first_char(text: &[u8]) -> usize {
    let expected = match text.first() {
        None => return 0,
        Some(0xC2..=0xDF) => 2,
        Some(0xE0..=0xEF) => 3,
        Some(0xF0..=0xF4) => 4,
        Some(_) => return 1,
    };
    match text.get(..expected) {
        Some(bytes) if std::str::from_utf8(bytes).is_ok() => expected,
        _ => 1,
    }
}

/// The characters of `text`, as byte slices.
pub fn chars(mut text: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        let (first, rest) = text.split_at(first_char(text));
        text = rest;
        (!first.is_empty()).then_some(first)
    })
}

/// Number of characters.
pub fn char_len(text: &[u8]) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        chars(text).count()
    }
}

/// Byte offset of character `n` (0-based), or the length if there are fewer.
pub fn char_at(text: &[u8], n: usize) -> usize {
    if text.is_ascii() {
        n.min(text.len())
    } else {
        chars(text).take(n).map(<[u8]>::len).sum()
    }
}

/// Convert case, leaving invalid UTF-8 untouched.
pub fn convert(text: &[u8], ascii: fn(&u8) -> u8, unicode: fn(&str) -> String) -> Vec<u8> {
    if text.is_ascii() {
        return text.iter().map(ascii).collect();
    }
    let mut out = Vec::with_capacity(text.len());
    for chunk in text.utf8_chunks() {
        out.extend_from_slice(unicode(chunk.valid()).as_bytes());
        out.extend_from_slice(chunk.invalid());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_with_invalid_bytes() {
        let text = b"a\xc3\xa9\xff\xe2\x82"; // a, é, stray byte, truncated €
        assert_eq!(char_len(text), 5);
        assert_eq!(char_at(text, 0), 0);
        assert_eq!(char_at(text, 2), 3);
        assert_eq!(char_at(text, 99), text.len());
        assert_eq!(chars(text).nth(1), Some("é".as_bytes()));
    }
}
