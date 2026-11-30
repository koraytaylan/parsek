//! A tolerant parser for embedded `CMaps`.
//!
//! Two kinds of `CMap` matter for text extraction and share one syntax:
//! `ToUnicode` `CMaps` (`bfchar` / `bfrange`: character code → Unicode text)
//! and the encoding `CMaps` of composite fonts (`codespacerange` to split a
//! byte string into codes, `cidchar` / `cidrange`: code → CID, which selects
//! the glyph width). Real-world `CMaps` are frequently sloppy — missing
//! `end…` keywords, odd-length hex strings, ranges that ignore the
//! "only the last byte varies" rule — so the parser works on a flat token
//! stream and accepts whatever it can make sense of.
//!
//! Incrementing ranges are stored as ranges, never expanded, so a `CMap` that
//! maps `<0000> <FFFF>` costs a few bytes. Explicit entries are capped at
//! [`MAX_ENTRIES`].

use std::collections::HashMap;

use crate::filters::hex_value;
use crate::font::encoding::push_glyph_name;
use crate::text::push_clean_char;

/// Cap on explicitly listed mappings (each costs memory).
const MAX_ENTRIES: usize = 1 << 18;
/// Cap on operands collected between two keywords.
const MAX_OPERANDS: usize = 1 << 16;

/// A byte range of valid codes of one length (`begincodespacerange`).
#[derive(Clone, Copy, Debug)]
struct CodeSpace {
    low: [u8; 4],
    high: [u8; 4],
    len: usize,
}

impl CodeSpace {
    fn contains(&self, bytes: &[u8]) -> bool {
        bytes.len() == self.len
            && bytes
                .iter()
                .zip(self.low.iter().zip(&self.high))
                .all(|(b, (lo, hi))| lo <= b && b <= hi)
    }
}

/// `low..=high` maps to `prefix` followed by `first + (code - low)`.
#[derive(Clone, Copy, Debug)]
struct UnicodeRange {
    low: u32,
    high: u32,
    prefix: (u32, u32),
    first: u32,
}

/// A parsed `CMap`.
#[derive(Debug, Default)]
pub(crate) struct CMap {
    codespaces: Vec<CodeSpace>,
    /// Code → byte range in `text`.
    unicode: HashMap<u32, (u32, u32)>,
    /// Sorted by `low`.
    unicode_ranges: Vec<UnicodeRange>,
    text: String,
    cids: HashMap<u32, u32>,
    /// `(low, high, first CID)`, sorted by `low`.
    cid_ranges: Vec<(u32, u32, u32)>,
}

impl CMap {
    /// Parses `CMap` source; never fails, unparseable parts are skipped.
    pub(crate) fn parse(data: &[u8]) -> Self {
        let mut cmap = Self::default();
        let mut operands: Vec<Token<'_>> = Vec::new();
        let mut section: Option<&[u8]> = None;
        let mut tokens = Tokenizer { data, pos: 0 };
        while let Some(token) = tokens.next() {
            match token {
                Token::Keyword(keyword) if keyword.starts_with(b"begin") => {
                    section = Some(keyword);
                    operands.clear();
                }
                Token::Keyword(keyword) if keyword.starts_with(b"end") => {
                    if let Some(begin) = section.take() {
                        cmap.apply(begin, &operands);
                    }
                    operands.clear();
                }
                Token::Keyword(_) if section.is_none() => operands.clear(),
                token => {
                    if operands.len() < MAX_OPERANDS {
                        operands.push(token);
                    }
                }
            }
        }
        if let Some(begin) = section {
            cmap.apply(begin, &operands);
        }
        cmap.unicode_ranges.sort_unstable_by_key(|r| r.low);
        cmap.cid_ranges.sort_unstable_by_key(|r| r.0);
        cmap
    }

    /// Interprets the operands of one `begin…`/`end…` section.
    fn apply(&mut self, section: &[u8], operands: &[Token<'_>]) {
        let mut items = operands.iter();
        match section {
            b"begincodespacerange" => {
                while let (Some(Token::Hex(low)), Some(Token::Hex(high))) =
                    (items.next(), items.next())
                {
                    let (low, high) = (hex_bytes(low), hex_bytes(high));
                    if (1..=4).contains(&low.len()) && low.len() == high.len() {
                        let mut space = CodeSpace { low: [0; 4], high: [0; 4], len: low.len() };
                        space.low[..low.len()].copy_from_slice(&low);
                        space.high[..high.len()].copy_from_slice(&high);
                        self.codespaces.push(space);
                    }
                }
            }
            b"beginbfchar" => {
                while let (Some(Token::Hex(code)), Some(target)) = (items.next(), items.next()) {
                    if let Some(code) = code_value(code) {
                        self.insert_unicode(code, target);
                    }
                }
            }
            b"beginbfrange" => {
                while let (Some(Token::Hex(low)), Some(Token::Hex(high))) =
                    (items.next(), items.next())
                {
                    let (Some(low), Some(high)) = (code_value(low), code_value(high)) else {
                        break;
                    };
                    match items.next() {
                        Some(Token::Hex(target)) if low <= high => {
                            self.insert_range(low, high, target);
                        }
                        Some(Token::ArrayStart) => {
                            let mut code = low;
                            for item in items.by_ref() {
                                match item {
                                    Token::ArrayEnd => break,
                                    target if code <= high => {
                                        self.insert_unicode(code, target);
                                        code = code.saturating_add(1);
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            b"begincidchar" => {
                while let (Some(Token::Hex(code)), Some(Token::Int(cid))) =
                    (items.next(), items.next())
                {
                    if let (Some(code), Ok(cid)) = (code_value(code), u32::try_from(*cid))
                        && self.cids.len() < MAX_ENTRIES
                    {
                        self.cids.insert(code, cid);
                    }
                }
            }
            b"begincidrange" => {
                while let (Some(Token::Hex(low)), Some(Token::Hex(high)), Some(Token::Int(cid))) =
                    (items.next(), items.next(), items.next())
                {
                    if let (Some(low), Some(high), Ok(cid)) =
                        (code_value(low), code_value(high), u32::try_from(*cid))
                        && low <= high
                        && self.cid_ranges.len() < MAX_ENTRIES
                    {
                        self.cid_ranges.push((low, high, cid));
                    }
                }
            }
            _ => {}
        }
    }

    /// Adds an explicit code → text mapping (hex UTF-16BE or a glyph name).
    fn insert_unicode(&mut self, code: u32, target: &Token<'_>) {
        if self.unicode.len() >= MAX_ENTRIES {
            return;
        }
        let mut raw = String::new();
        match target {
            Token::Hex(hex) => push_utf16(&hex_bytes(hex), &mut raw),
            Token::Name(name) => {
                push_glyph_name(name, &mut raw);
            }
            _ => return,
        }
        let start = self.text.len();
        raw.chars().for_each(|c| push_clean_char(&mut self.text, c));
        if let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(self.text.len())) {
            self.unicode.insert(code, (start, end));
        }
    }

    /// Adds an incrementing range: the last character of `target` counts up.
    fn insert_range(&mut self, low: u32, high: u32, target: &[u8]) {
        if self.unicode_ranges.len() >= MAX_ENTRIES {
            return;
        }
        let mut decoded = String::new();
        push_utf16(&hex_bytes(target), &mut decoded);
        let Some(last) = decoded.chars().next_back() else { return };
        let prefix_len = decoded.len() - last.len_utf8();
        let start = self.text.len();
        for c in decoded.get(..prefix_len).unwrap_or_default().chars() {
            push_clean_char(&mut self.text, c);
        }
        if let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(self.text.len())) {
            self.unicode_ranges.push(UnicodeRange {
                low,
                high,
                prefix: (start, end),
                first: u32::from(last),
            });
        }
    }

    /// Whether the `CMap` defines any Unicode mapping.
    pub(crate) fn has_unicode(&self) -> bool {
        !self.unicode.is_empty() || !self.unicode_ranges.is_empty()
    }

    /// Appends the Unicode text of `code` to `out`, cleaned by
    /// [`push_clean_char`]; returns `false` if the code is unmapped.
    pub(crate) fn push_unicode(&self, code: u32, out: &mut String) -> bool {
        if let Some(&(start, end)) = self.unicode.get(&code) {
            out.push_str(self.slice(start, end));
            return true;
        }
        let index = self.unicode_ranges.partition_point(|r| r.low <= code);
        let Some(range) = index.checked_sub(1).and_then(|i| self.unicode_ranges.get(i)) else {
            return false;
        };
        if code > range.high {
            return false;
        }
        let Some(c) = range.first.checked_add(code - range.low).and_then(char::from_u32) else {
            return false;
        };
        out.push_str(self.slice(range.prefix.0, range.prefix.1));
        push_clean_char(out, c);
        true
    }

    fn slice(&self, start: u32, end: u32) -> &str {
        let range = usize::try_from(start).unwrap_or(0)..usize::try_from(end).unwrap_or(0);
        self.text.get(range).unwrap_or_default()
    }

    /// The CID selected by `code`, if the `CMap` maps it.
    pub(crate) fn cid(&self, code: u32) -> Option<u32> {
        if let Some(&cid) = self.cids.get(&code) {
            return Some(cid);
        }
        let index = self.cid_ranges.partition_point(|r| r.0 <= code);
        let &(low, high, first) = self.cid_ranges.get(index.checked_sub(1)?)?;
        (code <= high).then(|| first.saturating_add(code - low))
    }

    /// Splits the next code off `bytes` according to the code space ranges:
    /// returns the code and its length in bytes (at least one, unless
    /// `bytes` is empty).
    ///
    /// Bytes that match no range are consumed with the shortest code length
    /// of the `CMap`, as PDF viewers do.
    pub(crate) fn next_code(&self, bytes: &[u8]) -> (u32, usize) {
        for len in 1..=4.min(bytes.len()) {
            let prefix = bytes.get(..len).unwrap_or_default();
            if self.codespaces.iter().any(|space| space.contains(prefix)) {
                return (be_value(prefix), len);
            }
        }
        let shortest = self.codespaces.iter().map(|s| s.len).min().unwrap_or(1);
        let len = shortest.min(bytes.len());
        (be_value(bytes.get(..len).unwrap_or_default()), len)
    }

    /// Whether code space ranges were declared.
    pub(crate) fn has_codespaces(&self) -> bool {
        !self.codespaces.is_empty()
    }
}

/// Big-endian value of up to four bytes.
fn be_value(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0, |acc, &b| acc << 8 | u32::from(b))
}

/// The code value of a hex string of one to four bytes.
fn code_value(hex: &[u8]) -> Option<u32> {
    let bytes = hex_bytes(hex);
    (!bytes.is_empty() && bytes.len() <= 4).then(|| be_value(&bytes))
}

/// Decodes the digits of a hex string (an odd final digit is padded with 0).
fn hex_bytes(hex: &[u8]) -> Vec<u8> {
    let digits: Vec<u8> = hex.iter().filter_map(|&b| hex_value(b)).collect();
    digits
        .chunks(2)
        .map(|pair| pair.iter().fold(0, |acc, d| acc << 4 | d) << (4 * (2 - pair.len())))
        .collect()
}

/// Appends UTF-16BE `bytes` to `out`; a single byte is taken as Latin-1 and
/// unpaired surrogates are dropped.
fn push_utf16(bytes: &[u8], out: &mut String) {
    if let [byte] = bytes {
        out.push(char::from(*byte));
        return;
    }
    let units = bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_be_bytes(*pair));
    out.extend(char::decode_utf16(units).filter_map(Result::ok));
}

/// A `CMap` token; strings and dictionaries are reduced to what parsing needs.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Token<'a> {
    /// The digits between `<` and `>`.
    Hex(&'a [u8]),
    /// A name without the leading `/`.
    Name(&'a [u8]),
    Int(i64),
    Keyword(&'a [u8]),
    ArrayStart,
    ArrayEnd,
    /// Anything else (literal strings, dictionary delimiters, reals).
    Other,
}

struct Tokenizer<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Tokenizer<'a> {
    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    /// Advances while `pred` holds and returns the consumed bytes.
    fn take_while(&mut self, pred: impl Fn(u8) -> bool) -> &'a [u8] {
        let start = self.pos;
        while self.peek().is_some_and(&pred) {
            self.pos += 1;
        }
        self.data.get(start..self.pos).unwrap_or_default()
    }

    fn next(&mut self) -> Option<Token<'a>> {
        loop {
            self.take_while(|b| b.is_ascii_whitespace() || b == 0);
            match self.peek()? {
                b'%' => {
                    self.take_while(|b| b != b'\n' && b != b'\r');
                }
                b'<' => {
                    self.pos += 1;
                    if self.peek() == Some(b'<') {
                        self.pos += 1;
                        return Some(Token::Other);
                    }
                    let digits = self.take_while(|b| b != b'>');
                    self.pos += 1;
                    return Some(Token::Hex(digits));
                }
                b'>' => {
                    self.take_while(|b| b == b'>');
                    return Some(Token::Other);
                }
                b'[' => {
                    self.pos += 1;
                    return Some(Token::ArrayStart);
                }
                b']' => {
                    self.pos += 1;
                    return Some(Token::ArrayEnd);
                }
                b'(' => {
                    self.skip_literal_string();
                    return Some(Token::Other);
                }
                b'/' => {
                    self.pos += 1;
                    return Some(Token::Name(self.take_while(is_regular)));
                }
                _ => {
                    let word = self.take_while(is_regular);
                    if word.is_empty() {
                        // A stray delimiter such as `{` or `)`.
                        self.pos += 1;
                        return Some(Token::Other);
                    }
                    let int = std::str::from_utf8(word).ok().and_then(|s| s.parse::<i64>().ok());
                    return Some(match int {
                        Some(value) => Token::Int(value),
                        None if word.first().is_some_and(u8::is_ascii_alphabetic) => {
                            Token::Keyword(word)
                        }
                        None => Token::Other,
                    });
                }
            }
        }
    }

    fn skip_literal_string(&mut self) {
        let mut depth = 0usize;
        while let Some(byte) = self.peek() {
            self.pos += 1;
            match byte {
                b'\\' => self.pos += 1,
                b'(' => depth += 1,
                b')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return;
                    }
                }
                _ => {}
            }
        }
    }
}

/// Whether `b` is a PDF regular character (not whitespace or a delimiter).
fn is_regular(b: u8) -> bool {
    !b.is_ascii_whitespace() && b != 0 && !b"()<>[]{}/%".contains(&b)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::float_cmp,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "tests"
)]
mod tests {
    use super::*;

    fn text(cmap: &CMap, code: u32) -> Option<String> {
        let mut out = String::new();
        cmap.push_unicode(code, &mut out).then_some(out)
    }

    const TO_UNICODE: &[u8] = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap
        /CMapName /Adobe-Identity-UCS def /CMapType 2 def
        1 begincodespacerange <0000> <FFFF> endcodespacerange
        3 beginbfchar <0003> <0020> <011E> <011F> <0050> <FB01> endbfchar
        2 beginbfrange <0010> <0012> <0041> <0100> <0102> [<0130> <0131> <015F>] endbfrange
        1 beginbfchar <0060> /Euro endbfchar
        1 beginbfrange <0200> <0201> <D83DDE00> endbfrange
        endcmap CMapName currentdict /CMap defineresource pop end end";

    #[test]
    fn parses_to_unicode_cmaps() {
        let cmap = CMap::parse(TO_UNICODE);
        assert!(cmap.has_unicode());
        assert_eq!(text(&cmap, 3).as_deref(), Some(" "));
        assert_eq!(text(&cmap, 0x11E).as_deref(), Some("\u{11F}"));
        assert_eq!(text(&cmap, 0x50).as_deref(), Some("fi"));
        assert_eq!(text(&cmap, 0x10).as_deref(), Some("A"));
        assert_eq!(text(&cmap, 0x12).as_deref(), Some("C"));
        assert_eq!(text(&cmap, 0x13), None);
        assert_eq!(text(&cmap, 0x101).as_deref(), Some("\u{131}"));
        assert_eq!(text(&cmap, 0x102).as_deref(), Some("\u{15F}"));
        assert_eq!(text(&cmap, 0x60).as_deref(), Some("\u{20AC}"));
        assert_eq!(text(&cmap, 0x201).as_deref(), Some("\u{1F601}"));
        assert_eq!(cmap.next_code(&[0x01, 0x1E, 0x00]), (0x11E, 2));
    }

    #[test]
    fn parses_encoding_cmaps_with_mixed_code_lengths() {
        let cmap = CMap::parse(
            b"2 begincodespacerange <00> <80> <8140> <FFFC> endcodespacerange
              1 begincidrange <8140> <817F> 633 endcidrange
              1 begincidchar <41> 34 endcidchar",
        );
        assert!(cmap.has_codespaces());
        assert_eq!(cmap.next_code(b"A\x81\x41"), (0x41, 1));
        assert_eq!(cmap.next_code(b"\x81\x41"), (0x8141, 2));
        assert_eq!(cmap.next_code(b"\xFF"), (0xFF, 1));
        assert_eq!(cmap.cid(0x41), Some(34));
        assert_eq!(cmap.cid(0x8141), Some(634));
        assert_eq!(cmap.cid(0x8180), None);
        assert_eq!(CMap::default().next_code(b"\x12\x34"), (0x12, 1));
        assert_eq!(CMap::default().next_code(b""), (0, 0));
    }

    #[test]
    fn tolerates_garbage() {
        let cmap =
            CMap::parse(b"beginbfrange <00> <01> [ (x) <0041> ] <05 <> endbfrange ) ] >> begin");
        assert_eq!(text(&cmap, 1).as_deref(), Some("A"));
        let cmap = CMap::parse(b"1 beginbfchar <41> <0042");
        assert_eq!(text(&cmap, 0x41).as_deref(), Some("B"));
        for len in 0..TO_UNICODE.len() {
            let _ = CMap::parse(&TO_UNICODE[..len]);
        }
        assert_eq!(hex_bytes(b"4 1 4"), vec![0x41, 0x40]);
    }
}
