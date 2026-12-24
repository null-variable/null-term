//! Programs that write another encoding than UTF-8, which is the only one that `term` reads.

use encoding_rs::{Decoder, Encoding, UTF_8};
use std::borrow::Cow;

/// Between a program and its terminal.
pub struct Coding {
    /// Chosen for this pane only.
    own: Option<&'static Encoding>,
    /// From the user's settings.
    default: &'static Encoding,
    /// Keeps the start of a character whose end has yet to arrive. `None` for UTF-8.
    decoder: Option<Decoder>,
}

/// Finds an encoding that leaves ASCII, and so escape sequences, as they are.
pub fn find(name: &str) -> Option<&'static Encoding> {
    Encoding::for_label(name.as_bytes()).filter(|encoding| encoding.is_ascii_compatible())
}

impl Coding {
    pub fn new(own: Option<&'static Encoding>, default: &'static Encoding) -> Self {
        let mut coding = Self {
            own,
            default,
            decoder: None,
        };
        coding.start();
        coding
    }

    pub fn own(&self) -> Option<&'static Encoding> {
        self.own
    }

    #[cfg(unix)]
    pub fn default(&self) -> &'static Encoding {
        self.default
    }

    pub fn set_own(&mut self, own: Option<&'static Encoding>) {
        *self = Self::new(own, self.default);
    }

    pub fn set_default(&mut self, default: &'static Encoding) {
        if self.default != default {
            *self = Self::new(self.own, default);
        }
    }

    fn current(&self) -> &'static Encoding {
        self.own.unwrap_or(self.default)
    }

    fn start(&mut self) {
        let current = self.current();
        self.decoder = (current != UTF_8).then(|| current.new_decoder_without_bom_handling());
    }

    pub fn decode<'a>(&mut self, bytes: &'a [u8]) -> Cow<'a, [u8]> {
        let Some(decoder) = &mut self.decoder else {
            return bytes.into();
        };
        let most = decoder.max_utf8_buffer_length(bytes.len());
        let mut text = String::with_capacity(most.expect("a read is far smaller than memory"));
        let _ = decoder.decode_to_string(bytes, &mut text, false);
        text.into_bytes().into()
    }

    /// Characters that the encoding lacks become question marks.
    pub fn encode(&self, data: Vec<u8>) -> Vec<u8> {
        if self.decoder.is_none() || data.is_ascii() {
            return data;
        }
        // Mouse reports can be other bytes than text.
        let Ok(text) = std::str::from_utf8(&data) else {
            return data;
        };
        let current = self.current();
        let mut encoded = Vec::with_capacity(data.len());
        let mut buffer = [0; 4];
        for char in text.chars() {
            let (bytes, _, is_missing) = current.encode(char.encode_utf8(&mut buffer));
            encoded.extend_from_slice(if is_missing { b"?" } else { &bytes });
        }
        encoded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_translated_both_ways() {
        let mut coding = Coding::new(None, UTF_8);
        assert_eq!(*coding.decode(b"\xff"), *b"\xff");
        coding.set_default(find("euc-kr").unwrap());
        // Cut inside of a character.
        assert_eq!(*coding.decode(b"\x1b[1m\xc7"), *b"\x1b[1m");
        assert_eq!(*coding.decode(b"\xd1a"), *"한a".as_bytes());
        assert_eq!(coding.encode("한🦀a".into()), b"\xc7\xd1?a");
        assert_eq!(coding.encode(vec![0x1b, 0xff]), [0x1b, 0xff]);

        coding.set_own(find("shift_jis"));
        coding.set_default(UTF_8);
        assert_eq!(coding.encode("あ".into()), b"\x82\xa0");
        coding.set_own(None);
        assert_eq!(coding.encode("あ".into()), "あ".as_bytes());
    }

    #[test]
    fn encodings_that_change_ascii_are_refused() {
        assert!(find("utf-16le").is_none());
        assert!(find("iso-2022-jp").is_none());
        assert!(find("nonsense").is_none());
    }
}
