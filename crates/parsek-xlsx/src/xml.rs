//! Thin, hardened layer over `quick-xml`.
//!
//! * [`XmlReader`] resolves element namespaces (`SpreadsheetML` elements are
//!   matched by namespace + local name, never by literal tag text, because
//!   producers such as the .NET Open XML SDK write `<x:row>`), rejects DTDs
//!   (no entity expansion of any kind) and bounds nesting depth.
//! * [`Tee`] records the exact bytes the parser consumes, so a rewriter can
//!   pass every event it does not care about through byte-for-byte.
//! * [`StartTag`] edits attributes inside a raw start tag while leaving all
//!   other bytes (attribute order, quoting, whitespace) untouched.

use std::borrow::Cow;
use std::io::{self, BufRead, Read};

use quick_xml::XmlVersion;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::ResolveResult;
use quick_xml::reader::NsReader;

use crate::error::Error;

/// `SpreadsheetML` main namespace (transitional).
pub(crate) const NS_MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
/// `SpreadsheetML` main namespace (strict).
pub(crate) const NS_MAIN_STRICT: &str = "http://purl.oclc.org/ooxml/spreadsheetml/main";
/// OPC package relationships namespace.
pub(crate) const NS_PACKAGE_RELS: &str =
    "http://schemas.openxmlformats.org/package/2006/relationships";
/// OPC content types namespace.
pub(crate) const NS_CONTENT_TYPES: &str =
    "http://schemas.openxmlformats.org/package/2006/content-types";

/// Deepest element nesting accepted; real `SpreadsheetML` parts stay below 16.
const MAX_DEPTH: usize = 128;

/// The namespace an element resolved to, reduced to what the crate needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ns {
    /// `SpreadsheetML` (transitional).
    Main,
    /// `SpreadsheetML` (strict).
    Strict,
    /// OPC relationships or content types.
    Package,
    /// No namespace at all (lenient readers accept such parts).
    None,
    /// Anything else (extensions, markup compatibility, …).
    Other,
}

impl Ns {
    /// `SpreadsheetML` in either flavour, or unqualified.
    pub(crate) fn is_sheet(self) -> bool {
        matches!(self, Ns::Main | Ns::Strict | Ns::None)
    }

    fn classify(resolved: &ResolveResult<'_>) -> Ns {
        match resolved {
            ResolveResult::Bound(ns) => match ns.into_inner() {
                NS_MAIN => Ns::Main,
                NS_MAIN_STRICT => Ns::Strict,
                NS_PACKAGE_RELS | NS_CONTENT_TYPES => Ns::Package,
                _ => Ns::Other,
            },
            ResolveResult::Unbound => Ns::None,
            ResolveResult::Unknown(_) => Ns::Other,
        }
    }
}

/// A namespace-aware pull parser with the crate's safety rules applied.
pub(crate) struct XmlReader<R: BufRead> {
    inner: NsReader<R>,
    buf: Vec<u8>,
    depth: usize,
}

impl<R: BufRead> XmlReader<R> {
    pub(crate) fn new(source: R) -> XmlReader<R> {
        let mut inner = NsReader::from_reader(source);
        let config = inner.config_mut();
        config.check_end_names = true;
        config.expand_empty_elements = false;
        config.trim_text(false);
        XmlReader { inner, buf: Vec::with_capacity(4096), depth: 0 }
    }

    /// The next event with its element namespace and nesting level; `Eof`
    /// at the end.
    ///
    /// The level is that of the element a `Start`, `Empty` or `End` event
    /// belongs to (the root element is level 1); for other events it is the
    /// level of the enclosing element.
    ///
    /// # Errors
    ///
    /// Malformed XML, a DTD, excessive nesting, or an I/O error from the
    /// source.
    pub(crate) fn next(&mut self) -> Result<(Ns, usize, Event<'_>), Error> {
        self.buf.clear();
        let (resolved, event) = self.inner.read_resolved_event_into(&mut self.buf)?;
        let ns = Ns::classify(&resolved);
        let level = match &event {
            Event::Start(_) => {
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return Err(Error::malformed("XML nesting is too deep"));
                }
                self.depth
            }
            Event::Empty(_) => self.depth + 1,
            Event::End(_) => {
                let level = self.depth;
                self.depth = self.depth.saturating_sub(1);
                level
            }
            Event::DocType(_) => {
                return Err(Error::malformed("XML document type declarations are not allowed"));
            }
            _ => self.depth,
        };
        Ok((ns, level, event))
    }

    /// Bytes consumed by the parser so far.
    pub(crate) fn position(&self) -> u64 {
        self.inner.buffer_position()
    }

    pub(crate) fn source_mut(&mut self) -> &mut R {
        self.inner.get_mut()
    }

    /// Reads the text content of the element whose start tag (at `level`)
    /// was just read, up to its end tag. Nested elements are skipped, their
    /// text ignored. The text is EOL-normalized with references resolved.
    pub(crate) fn read_text(&mut self, level: usize, limit: usize) -> Result<String, Error> {
        let mut text = String::new();
        loop {
            match self.next()? {
                (_, l, Event::Text(t)) if l == level => {
                    push_limited(&mut text, &t.xml10_content(), limit)?;
                }
                (_, l, Event::CData(t)) if l == level => {
                    push_limited(&mut text, &t.xml10_content(), limit)?;
                }
                (_, l, Event::GeneralRef(r)) if l == level => {
                    push_limited(&mut text, &resolve_ref(&r)?, limit)?;
                }
                (_, l, Event::End(_)) if l == level => return Ok(text),
                (_, _, Event::Eof) => return Err(Error::malformed("unexpected end of XML")),
                _ => {}
            }
        }
    }

    /// Skips to the end of the element whose start tag (at `level`) was
    /// just read.
    pub(crate) fn skip_element(&mut self, level: usize) -> Result<(), Error> {
        loop {
            match self.next()? {
                (_, l, Event::End(_)) if l == level => return Ok(()),
                (_, _, Event::Eof) => return Err(Error::malformed("unexpected end of XML")),
                _ => {}
            }
        }
    }
}

fn push_limited(text: &mut String, piece: &str, limit: usize) -> Result<(), Error> {
    if text.len() + piece.len() > limit {
        return Err(Error::TooLarge { what: "a text value", limit: limit as u64 });
    }
    text.push_str(piece);
    Ok(())
}

/// Resolves a predefined entity or character reference (`amp`, `#x41`).
pub(crate) fn resolve_ref(reference: &str) -> Result<Cow<'static, str>, Error> {
    let resolved = match reference {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        _ => {
            let number = reference
                .strip_prefix('#')
                .ok_or_else(|| Error::malformed(format!("unknown XML entity &{reference};")))?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16),
                None => number.parse(),
            }
            .map_err(|_| Error::malformed("invalid XML character reference"))?;
            let c = char::from_u32(code)
                .ok_or_else(|| Error::malformed("invalid XML character reference"))?;
            return Ok(Cow::Owned(c.to_string()));
        }
    };
    Ok(Cow::Borrowed(resolved))
}

/// The unescaped value of an attribute matched by its unprefixed name.
pub(crate) fn attr(start: &BytesStart<'_>, name: &str) -> Result<Option<String>, Error> {
    for attribute in start.attributes().with_checks(false) {
        let attribute =
            attribute.map_err(|e| Error::malformed(format!("invalid XML attribute ({e})")))?;
        if attribute.key.as_ref() == name {
            let value = attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(|e| Error::malformed(format!("invalid XML attribute ({e})")))?;
            return Ok(Some(value.into_owned()));
        }
    }
    Ok(None)
}

/// Calls `visit` with each unprefixed-or-not attribute's raw name and its
/// value; values are unescaped only when they contain a reference, so the
/// common case allocates nothing.
pub(crate) fn each_attr(
    start: &BytesStart<'_>,
    mut visit: impl FnMut(&str, &str),
) -> Result<(), Error> {
    for attribute in start.attributes().with_checks(false) {
        let attribute =
            attribute.map_err(|e| Error::malformed(format!("invalid XML attribute ({e})")))?;
        if attribute.value.contains('&') {
            let value = attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(|e| Error::malformed(format!("invalid XML attribute ({e})")))?;
            visit(attribute.key.as_ref(), &value);
        } else {
            visit(attribute.key.as_ref(), &attribute.value);
        }
    }
    Ok(())
}

/// The value of a prefixed attribute matched by local name only (`r:id`).
pub(crate) fn prefixed_attr(start: &BytesStart<'_>, local: &str) -> Result<Option<String>, Error> {
    for attribute in start.attributes().with_checks(false) {
        let attribute =
            attribute.map_err(|e| Error::malformed(format!("invalid XML attribute ({e})")))?;
        if attribute.key.prefix().is_some() && attribute.key.local_name().as_ref() == local {
            let value = attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(|e| Error::malformed(format!("invalid XML attribute ({e})")))?;
            return Ok(Some(value.into_owned()));
        }
    }
    Ok(None)
}

/// Whether an `xsd:boolean` attribute value is true.
pub(crate) fn is_true(value: Option<&str>) -> bool {
    matches!(value, Some("1" | "true"))
}

/// The prefix (with its colon) of a qualified element name: `"x:"` or `""`.
pub(crate) fn prefix_of(start: &BytesStart<'_>) -> String {
    start.name().prefix().map(|p| format!("{}:", p.into_inner())).unwrap_or_default()
}

/// A `BufRead` adapter that captures every byte the parser consumes.
///
/// `quick-xml` consumes exactly the bytes of each event it returns (text
/// stops before `<`, markup ends after `>`), so after each event the capture
/// holds precisely that event's source text. [`Tee::take`] hands it out.
/// Callers cross-check the running total against the parser's position.
pub(crate) struct Tee<R: BufRead> {
    inner: R,
    captured: Vec<u8>,
    total: u64,
}

impl<R: BufRead> Tee<R> {
    pub(crate) fn new(inner: R) -> Tee<R> {
        Tee { inner, captured: Vec::with_capacity(4096), total: 0 }
    }

    /// The bytes consumed since the last call.
    pub(crate) fn take(&mut self) -> &[u8] {
        &self.captured
    }

    pub(crate) fn clear(&mut self) {
        self.captured.clear();
    }

    /// Total bytes consumed so far.
    pub(crate) fn total(&self) -> u64 {
        self.total
    }
}

impl<R: BufRead> Read for Tee<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let available = self.fill_buf()?;
        let n = available.len().min(out.len());
        out[..n].copy_from_slice(&available[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl<R: BufRead> BufRead for Tee<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.inner.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        // `consume` follows a `fill_buf` that returned at least `amount`
        // bytes, so this second `fill_buf` returns the same buffered data
        // without touching the underlying reader.
        if let Ok(available) = self.inner.fill_buf() {
            let n = amount.min(available.len());
            self.captured.extend_from_slice(&available[..n]);
        }
        self.total += amount as u64;
        self.inner.consume(amount);
    }
}

/// Raw start-tag text (`<x:row r="5" spans="1:3">` or the self-closing
/// form) with attribute edits that preserve every untouched byte.
#[derive(Clone, Debug)]
pub(crate) struct StartTag {
    text: String,
}

impl StartTag {
    pub(crate) fn new(raw: &str) -> StartTag {
        StartTag { text: raw.to_owned() }
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

    /// Byte spans of each attribute: (name, whole `name="value"` span,
    /// value span).
    fn attributes(&self) -> Vec<(String, std::ops::Range<usize>, std::ops::Range<usize>)> {
        let bytes = self.text.as_bytes();
        let mut spans = Vec::new();
        // Skip `<` and the element name.
        let mut i = 1;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        loop {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() || bytes[i] == b'>' || bytes[i] == b'/' {
                return spans;
            }
            let name_start = i;
            while i < bytes.len() && bytes[i] != b'=' && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let name = self.text[name_start..i].to_owned();
            while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'=') {
                i += 1;
            }
            let Some(&quote) = bytes.get(i) else { return spans };
            let value_start = i + 1;
            let Some(len) = bytes[value_start..].iter().position(|&b| b == quote) else {
                return spans;
            };
            let value_end = value_start + len;
            spans.push((name, name_start..value_end + 1, value_start..value_end));
            i = value_end + 1;
        }
    }

    /// The raw (still escaped) value of an attribute.
    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.attributes().into_iter().find(|(n, ..)| n == name).map(|(_, _, v)| &self.text[v])
    }

    /// Sets an attribute to an already-escaped value, appending it when
    /// absent.
    pub(crate) fn set(&mut self, name: &str, value: &str) {
        if let Some((_, _, span)) = self.attributes().into_iter().find(|(n, ..)| n == name) {
            self.text.replace_range(span, value);
            return;
        }
        let insert_at = if self.text.ends_with("/>") {
            self.text.len() - 2
        } else {
            self.text.len().saturating_sub(1)
        };
        self.text.insert_str(insert_at, &format!(" {name}=\"{value}\""));
    }

    /// Removes an attribute if present.
    pub(crate) fn remove(&mut self, name: &str) {
        if let Some((_, span, _)) = self.attributes().into_iter().find(|(n, ..)| n == name) {
            let mut start = span.start;
            while start > 0 && self.text.as_bytes()[start - 1].is_ascii_whitespace() {
                start -= 1;
            }
            self.text.replace_range(start..span.end, "");
        }
    }

    /// Turns `<a ...>` into `<a .../>`.
    pub(crate) fn close(&mut self) {
        if !self.text.ends_with("/>") && self.text.ends_with('>') {
            let len = self.text.len();
            self.text.replace_range(len - 1.., "/>");
        }
    }

    /// Turns `<a .../>` into `<a ...>`.
    pub(crate) fn open(&mut self) {
        if self.text.ends_with("/>") {
            let len = self.text.len();
            self.text.replace_range(len - 2.., ">");
            let trimmed = self.text[..self.text.len() - 1].trim_end().len();
            self.text.replace_range(trimmed..self.text.len() - 1, "");
        }
    }
}

/// Escapes text for element content.
pub(crate) fn escape_text(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
}

/// Escapes text for a double-quoted attribute value.
pub(crate) fn escape_attr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            _ => out.push(c),
        }
    }
    out
}

/// Whether a character may appear in an XML 1.0 document.
pub(crate) fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..)
}

/// Decodes OOXML's `_xHHHH_` escapes (ECMA-376 `ST_Xstring`), which
/// producers use for characters XML cannot carry (such as `_x000D_` for a
/// carriage return) and for a literal `_x` sequence (`_x005F_`).
pub(crate) fn decode_xstring(text: &str) -> Cow<'_, str> {
    if !text.contains("_x") {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("_x") {
        out.push_str(&rest[..at]);
        let candidate = &rest[at..];
        let decoded = candidate
            .get(2..6)
            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .filter(|_| candidate.as_bytes().get(6) == Some(&b'_'))
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .and_then(char::from_u32);
        if let Some(c) = decoded {
            out.push(c);
            rest = &candidate[7..];
        } else {
            out.push_str("_x");
            rest = &candidate[2..];
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Encodes text for a `SpreadsheetML` string: drops characters XML 1.0
/// cannot carry, writes carriage returns as `_x000D_` (XML parsers would
/// normalise a literal one away) and protects literal `_xHHHH_` sequences.
pub(crate) fn encode_xstring(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (i, c) in text.char_indices() {
        match c {
            '\r' => out.push_str("_x000D_"),
            '_' if looks_like_escape(&text[i..]) => out.push_str("_x005F_"),
            c if is_xml_char(c) => out.push(c),
            _ => {}
        }
    }
    out
}

fn looks_like_escape(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() >= 7 && b[1] == b'x' && b[2..6].iter().all(u8::is_ascii_hexdigit) && b[6] == b'_'
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    #[test]
    fn tee_captures_exact_event_bytes() {
        let xml =
            "\u{feff}<?xml version=\"1.0\"?>\r\n<a  x='1'>t&amp;u<!--c--><b/><![CDATA[z]]></a >";
        let mut reader = XmlReader::new(Tee::new(io::BufReader::with_capacity(3, xml.as_bytes())));
        let mut pieces = Vec::new();
        loop {
            let eof = matches!(reader.next().unwrap().2, Event::Eof);
            let tee = reader.source_mut();
            pieces.push(String::from_utf8(tee.take().to_vec()).unwrap());
            tee.clear();
            if eof {
                break;
            }
        }
        assert_eq!(pieces.concat(), xml);
        assert_eq!(pieces[1], "\r\n");
        assert_eq!(pieces[2], "<a  x='1'>");
        assert_eq!(pieces[4], "&amp;");
        assert_eq!(pieces.last().unwrap(), "");
    }

    #[test]
    fn rejects_doctype_and_deep_nesting() {
        let xml = "<!DOCTYPE a [<!ENTITY e \"x\">]><a>&e;</a>";
        let mut reader = XmlReader::new(xml.as_bytes());
        assert!(matches!(reader.next(), Err(Error::Malformed(_))));

        let deep = "<a>".repeat(MAX_DEPTH + 1);
        let mut reader = XmlReader::new(deep.as_bytes());
        let mut result = Ok(());
        for _ in 0..=MAX_DEPTH {
            if let Err(e) = reader.next() {
                result = Err(e);
                break;
            }
        }
        assert!(matches!(result, Err(Error::Malformed(_))));
    }

    #[test]
    fn unknown_entities_are_errors() {
        assert!(resolve_ref("e").is_err());
        assert_eq!(resolve_ref("#x41").unwrap(), "A");
        assert_eq!(resolve_ref("#65").unwrap(), "A");
        assert!(resolve_ref("#xD800").is_err());
        assert!(resolve_ref("#x").is_err());
    }

    #[test]
    fn namespaces_are_resolved() {
        let xml = format!("<x:a xmlns:x=\"{NS_MAIN}\"><x:b/><c/></x:a>");
        let mut reader = XmlReader::new(xml.as_bytes());
        let (ns, level, _) = reader.next().unwrap();
        assert_eq!((ns, level), (Ns::Main, 1));
        let (ns, level, _) = reader.next().unwrap();
        assert_eq!((ns, level), (Ns::Main, 2));
        let (ns, level, _) = reader.next().unwrap();
        assert_eq!((ns, level), (Ns::None, 2));
        let (_, level, _) = reader.next().unwrap();
        assert_eq!(level, 1);
    }

    #[test]
    fn start_tag_edits() {
        let mut tag = StartTag::new("<x:row r=\"5\"  spans='1:3' s=\"2\"/>");
        assert_eq!(tag.get("spans"), Some("1:3"));
        tag.remove("spans");
        tag.set("r", "7");
        tag.set("ht", "15");
        assert_eq!(tag.as_str(), "<x:row r=\"7\" s=\"2\" ht=\"15\"/>");
        tag.open();
        assert_eq!(tag.as_str(), "<x:row r=\"7\" s=\"2\" ht=\"15\">");
        let mut tag = StartTag::new("<row>");
        tag.set("r", "1");
        assert_eq!(tag.as_str(), "<row r=\"1\">");
        let mut tag = StartTag::new("<row />");
        tag.open();
        assert_eq!(tag.as_str(), "<row>");
    }

    #[test]
    fn xstrings() {
        assert_eq!(decode_xstring("a_x000D_b"), "a\rb");
        assert_eq!(decode_xstring("_x005F_x0041_"), "_x0041_");
        assert_eq!(decode_xstring("_x00_ _xZZZZ_"), "_x00_ _xZZZZ_");
        assert_eq!(encode_xstring("a\rb\u{1}c_x0041_"), "a_x000D_bc_x005F_x0041_");
        let original = "x_x0041_\r\n";
        assert_eq!(decode_xstring(&encode_xstring(original)), original);
    }
}
