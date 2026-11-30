//! A small, strict JSON reader and string quoting.
//!
//! The crate reads JSON only to interpret model output, and needs two things
//! general-purpose parsers do not give without global feature switches:
//! number **literals** (so a number is validated at its written precision
//! instead of after a lossy `f64` conversion, and a number landing in a text
//! column keeps its exact digits) and objects as **ordered lists of
//! members** (so duplicate keys are visible and an exact key can win over a
//! loose match deterministically). The reader follows RFC 8259 strictly,
//! bounds nesting depth, and is linear in the input.

use std::fmt::{self, Write as _};

/// Deepest nesting accepted; model rows are two levels deep.
const MAX_DEPTH: usize = 64;

/// A JSON value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    /// The number literal exactly as written.
    Number(String),
    String(String),
    Array(Vec<Json>),
    /// Members in document order, duplicates kept.
    Object(Vec<(String, Json)>),
}

/// Why a text is not valid JSON.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct JsonError {
    message: &'static str,
    offset: usize,
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at byte {}", self.message, self.offset)
    }
}

/// Parses `text` as one JSON value, allowing surrounding whitespace.
pub(crate) fn parse(text: &str) -> Result<Json, JsonError> {
    let mut reader = Reader { bytes: text.as_bytes(), pos: 0 };
    reader.whitespace();
    let value = reader.value(0)?;
    reader.whitespace();
    if reader.pos != reader.bytes.len() {
        return reader.fail("trailing characters");
    }
    Ok(value)
}

/// Reads the elements of the array starting at byte `start` (which must be
/// `[`) until the first element that is incomplete or invalid, returning the
/// complete ones. Used to salvage an answer that was cut off.
pub(crate) fn array_prefix(text: &str, start: usize) -> Vec<Json> {
    let mut reader = Reader { bytes: text.as_bytes(), pos: start };
    let mut items = Vec::new();
    if reader.peek() != Some(b'[') {
        return items;
    }
    reader.pos += 1;
    loop {
        reader.whitespace();
        let Ok(item) = reader.value(1) else { return items };
        items.push(item);
        reader.whitespace();
        if reader.peek() != Some(b',') {
            return items;
        }
        reader.pos += 1;
    }
}

/// `s` as a JSON string literal; control characters are escaped, everything
/// else (including non-ASCII) is written as is.
pub(crate) fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn fail<T>(&self, message: &'static str) -> Result<T, JsonError> {
        Err(JsonError { message, offset: self.pos })
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn keyword(&mut self, word: &'static str, value: Json) -> Result<Json, JsonError> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(value)
        } else {
            self.fail("invalid literal")
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json, JsonError> {
        if depth > MAX_DEPTH {
            return self.fail("nesting too deep");
        }
        match self.peek() {
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => self.string().map(Json::String),
            Some(b't') => self.keyword("true", Json::Bool(true)),
            Some(b'f') => self.keyword("false", Json::Bool(false)),
            Some(b'n') => self.keyword("null", Json::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => self.fail("unexpected character"),
            None => self.fail("unexpected end"),
        }
    }

    fn object(&mut self, depth: usize) -> Result<Json, JsonError> {
        self.pos += 1;
        let mut members = Vec::new();
        self.whitespace();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(members));
        }
        loop {
            self.whitespace();
            if self.peek() != Some(b'"') {
                return self.fail("expected a key");
            }
            let key = self.string()?;
            self.whitespace();
            if self.peek() != Some(b':') {
                return self.fail("expected ':'");
            }
            self.pos += 1;
            self.whitespace();
            members.push((key, self.value(depth + 1)?));
            self.whitespace();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Object(members));
                }
                Some(_) => return self.fail("expected ',' or '}'"),
                None => return self.fail("unexpected end"),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Json, JsonError> {
        self.pos += 1;
        let mut items = Vec::new();
        self.whitespace();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(items));
        }
        loop {
            self.whitespace();
            items.push(self.value(depth + 1)?);
            self.whitespace();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                Some(_) => return self.fail("expected ',' or ']'"),
                None => return self.fail("unexpected end"),
            }
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        self.pos - start
    }

    fn number(&mut self) -> Result<Json, JsonError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.digits();
            }
            _ => return self.fail("invalid number"),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if self.digits() == 0 {
                return self.fail("invalid number");
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if self.digits() == 0 {
                return self.fail("invalid number");
            }
        }
        let literal = String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned();
        Ok(Json::Number(literal))
    }

    fn hex4(&mut self) -> Result<u32, JsonError> {
        let digits = self.bytes.get(self.pos..self.pos + 4).unwrap_or_default();
        let text = std::str::from_utf8(digits).unwrap_or_default();
        match u32::from_str_radix(text, 16) {
            Ok(value) if text.len() == 4 && text.bytes().all(|b| b.is_ascii_hexdigit()) => {
                self.pos += 4;
                Ok(value)
            }
            _ => self.fail("invalid \\u escape"),
        }
    }

    fn string(&mut self) -> Result<String, JsonError> {
        self.pos += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(byte) = self.peek() else { return self.fail("unterminated string") };
            self.pos += 1;
            match byte {
                b'"' => break,
                b'\\' => {
                    let Some(escape) = self.peek() else { return self.fail("unterminated string") };
                    self.pos += 1;
                    let c = match escape {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => self.unicode_escape()?,
                        _ => return self.fail("invalid escape"),
                    };
                    let mut buffer = [0; 4];
                    out.extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
                }
                0x00..=0x1f => return self.fail("control character in string"),
                _ => out.push(byte),
            }
        }
        // The input is a `str` and escapes are encoded as UTF-8, so the bytes
        // are valid UTF-8; the fallback is never taken.
        String::from_utf8(out).map_or_else(|_| self.fail("invalid UTF-8"), Ok)
    }

    fn unicode_escape(&mut self) -> Result<char, JsonError> {
        let first = self.hex4()?;
        let code = if (0xd800..0xdc00).contains(&first) {
            if !self.bytes[self.pos..].starts_with(b"\\u") {
                return self.fail("unpaired surrogate");
            }
            self.pos += 2;
            let second = self.hex4()?;
            if !(0xdc00..0xe000).contains(&second) {
                return self.fail("unpaired surrogate");
            }
            0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00)
        } else {
            first
        };
        char::from_u32(code).map_or_else(|| self.fail("unpaired surrogate"), Ok)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    fn obj(members: &[(&str, Json)]) -> Json {
        Json::Object(members.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect())
    }

    #[test]
    fn parses_values_and_keeps_literals_and_order() {
        let json = parse(
            " {\"b\":1.50,\"a\":[true,false,null],\"b\":-0,\"e\":1E+3,\"s\":\"x\\\"\\u00e9\\ud83d\\ude00\\n/\"} ",
        )
        .unwrap();
        assert_eq!(
            json,
            obj(&[
                ("b", Json::Number("1.50".into())),
                ("a", Json::Array(vec![Json::Bool(true), Json::Bool(false), Json::Null])),
                ("b", Json::Number("-0".into())),
                ("e", Json::Number("1E+3".into())),
                ("s", Json::String("x\"é😀\n/".into())),
            ])
        );
        assert_eq!(parse("\"Açıklama\"").unwrap(), Json::String("Açıklama".into()));
        assert_eq!(parse("{}").unwrap(), obj(&[]));
        assert_eq!(parse("[ ]").unwrap(), Json::Array(Vec::new()));
    }

    #[test]
    fn rejects_invalid_json() {
        for bad in [
            "",
            "{",
            "{\"a\"}",
            "{\"a\":1,}",
            "[1,]",
            "01",
            "1.",
            ".5",
            "+1",
            "1e",
            "-",
            "tru",
            "nul",
            "\"a",
            "\"\\x\"",
            "\"\\ud800\"",
            "\"\\udc00\"",
            "\"a\nb\"",
            "{a:1}",
            "[1] 2",
            "'x'",
            "NaN",
            "\"\\u12g4\"",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        let deep = "[".repeat(100) + &"]".repeat(100);
        assert!(parse(&deep).is_err());
        let ok = "[".repeat(60) + &"]".repeat(60);
        assert!(parse(&ok).is_ok());
    }

    #[test]
    fn salvages_complete_array_items() {
        let text = r#"{"rows":[{"a":"x]},{"},{"a":2} , {"a":"#;
        let start = text.find('[').unwrap();
        let items = array_prefix(text, start);
        assert_eq!(
            items,
            [obj(&[("a", Json::String("x]},{".into()))]), obj(&[("a", Json::Number("2".into()))])]
        );
        assert!(array_prefix("{", 0).is_empty());
    }

    #[test]
    fn quotes_strings() {
        assert_eq!(quote("a\"b\\c\nd\u{1}é"), "\"a\\\"b\\\\c\\nd\\u0001é\"");
        assert_eq!(parse(&quote("x\"\\\u{7}y ü")).unwrap(), Json::String("x\"\\\u{7}y ü".into()));
    }
}
