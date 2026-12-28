//! A configuration file as text, also with bytes in it that are no UTF-8, and back.
//!
//! git does not look at the encoding. Each such byte is one private character in the text, so
//! that it is the same byte again when the text is written.

const FIRST: u32 = 0x10_FF00;

fn stand_in(byte: u8) -> char {
    char::from_u32(FIRST + u32::from(byte)).unwrap_or(char::REPLACEMENT_CHARACTER)
}

/// The byte that `c` stands for. Only bytes from 0x80 on can be no UTF-8.
fn byte_of(c: char) -> Option<u8> {
    let byte = u8::try_from(u32::from(c).checked_sub(FIRST)?).ok()?;
    (byte >= 0x80).then_some(byte)
}

pub(crate) fn to_text(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match byte_of(c) {
                // The character itself: its bytes one by one.
                Some(_) => text.extend(c.encode_utf8(&mut [0; 4]).bytes().map(stand_in)),
                None => text.push(c),
            }
        }
        text.extend(chunk.invalid().iter().map(|byte| stand_in(*byte)));
    }
    text
}

pub(crate) fn to_bytes(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    for c in text.chars() {
        match byte_of(c) {
            Some(byte) => bytes.push(byte),
            None => bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_byte_comes_back() {
        let all: Vec<u8> = (0..=255).collect();
        let private = "a\u{10FF80}\u{10FFFF}\u{10FF41}\u{e9}".as_bytes();
        for bytes in [&all[..], private, b"caf\xe9\n", b"\xef\xbb\xbf[a]", b""] {
            assert_eq!(to_bytes(&to_text(bytes)), bytes);
        }
        assert_eq!(to_text("caf\u{e9}".as_bytes()), "caf\u{e9}");
    }
}
