//! Lenient string decoding for the on-disk session format.
//!
//! Zig's `std.json.Stringify` writes a `[]const u8` as a JSON string but a
//! mutable `[]u8` as an **array of byte values**. Real `~/.atelier` session
//! files therefore contain both encodings, sometimes within the same log:
//!
//! ```json
//! { "content": "read — src/screens/session.zig" }
//! { "content": [114, 101, 97, 100, 32, 226, 128, 148, ...] }
//! ```
//!
//! Zig's parser round-trips both, so ours must too or it silently drops the
//! whole session file. We always *write* the string form, which Zig reads back
//! without complaint.

use std::fmt;

use serde::de::{Deserializer, SeqAccess, Visitor};

struct FlexString;

impl<'de> Visitor<'de> for FlexString {
    type Value = String;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string, null, or an array of UTF-8 byte values")
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<String, E> {
        Ok(v.to_string())
    }

    fn visit_string<E: serde::de::Error>(self, v: String) -> Result<String, E> {
        Ok(v)
    }

    fn visit_none<E: serde::de::Error>(self) -> Result<String, E> {
        Ok(String::new())
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<String, E> {
        Ok(String::new())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<String, A::Error> {
        let mut bytes: Vec<u8> = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(b) = seq.next_element::<u8>()? {
            bytes.push(b);
        }
        // Lossy: a malformed byte run should degrade to U+FFFD rather than
        // discard the surrounding session.
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

pub fn string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    d.deserialize_any(FlexString)
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Holder {
        #[serde(default, deserialize_with = "super::string")]
        content: String,
    }

    fn content(raw: &str) -> String {
        serde_json::from_str::<Holder>(raw).unwrap().content
    }

    #[test]
    fn accepts_a_plain_string() {
        assert_eq!(content(r#"{"content":"read — x.zig"}"#), "read — x.zig");
    }

    #[test]
    fn accepts_an_array_of_utf8_bytes() {
        // "read —" as written by Zig for a mutable []u8.
        assert_eq!(
            content(r#"{"content":[114,101,97,100,32,226,128,148]}"#),
            "read —"
        );
    }

    #[test]
    fn accepts_null_and_missing() {
        assert_eq!(content(r#"{"content":null}"#), "");
        assert_eq!(content(r#"{}"#), "");
    }

    #[test]
    fn empty_array_is_an_empty_string() {
        assert_eq!(content(r#"{"content":[]}"#), "");
    }

    #[test]
    fn invalid_utf8_bytes_degrade_rather_than_fail() {
        assert_eq!(content(r#"{"content":[0xff]}"#.replace("0xff", "255").as_str()), "\u{fffd}");
    }
}
