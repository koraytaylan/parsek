//! The shared string table (`xl/sharedStrings.xml`).
//!
//! Strings are stored back to back in one buffer with an end-offset table,
//! which keeps memory close to the text size even for millions of entries.
//! Rich-text runs (`<r><t>`) are concatenated; phonetic guides (`<rPh>`)
//! are ignored, as spreadsheet applications do when displaying values.

use std::io::BufRead;

use quick_xml::events::Event;

use crate::error::Error;
use crate::xml::{XmlReader, decode_xstring};

/// Most shared strings accepted.
const MAX_STRINGS: usize = 16 << 20;
/// Longest single string accepted while reading (Excel's cell limit is
/// 32,767 characters; other producers sometimes exceed it).
const MAX_STRING_BYTES: usize = 1 << 20;

/// An immutable shared string table.
#[derive(Debug, Default)]
pub(crate) struct SharedStrings {
    text: String,
    ends: Vec<usize>,
}

impl SharedStrings {
    pub(crate) fn parse(source: &mut dyn BufRead) -> Result<SharedStrings, Error> {
        let mut table = SharedStrings::default();
        let mut reader = XmlReader::new(source);
        let mut in_si = false;
        // Level of an open `<rPh>`: its text is a reading aid, not content.
        let mut phonetic: Option<usize> = None;
        let mut current = String::new();
        loop {
            let (ns, level, event) = reader.next()?;
            match event {
                Event::Start(e) if ns.is_sheet() => match e.local_name().as_ref() {
                    "si" => {
                        in_si = true;
                        current.clear();
                    }
                    "rPh" => phonetic = phonetic.or(Some(level)),
                    "t" if in_si && phonetic.is_none() => {
                        let piece = reader.read_text(level, MAX_STRING_BYTES)?;
                        if current.len() + piece.len() > MAX_STRING_BYTES {
                            return Err(Error::TooLarge {
                                what: "a shared string",
                                limit: MAX_STRING_BYTES as u64,
                            });
                        }
                        current.push_str(&piece);
                    }
                    _ => {}
                },
                Event::Empty(e) if ns.is_sheet() && e.local_name().as_ref() == "si" => {
                    table.push("")?;
                }
                Event::End(e) if ns.is_sheet() => match e.local_name().as_ref() {
                    "si" if in_si => {
                        in_si = false;
                        let decoded = decode_xstring(&current).into_owned();
                        table.push(&decoded)?;
                    }
                    "rPh" if phonetic == Some(level) => phonetic = None,
                    _ => {}
                },
                Event::Eof => return Ok(table),
                _ => {}
            }
        }
    }

    fn push(&mut self, s: &str) -> Result<(), Error> {
        if self.ends.len() >= MAX_STRINGS {
            return Err(Error::TooLarge {
                what: "the number of shared strings",
                limit: MAX_STRINGS as u64,
            });
        }
        self.text.push_str(s);
        self.ends.push(self.text.len());
        Ok(())
    }

    /// The string at `index`, if any.
    pub(crate) fn get(&self, index: usize) -> Option<&str> {
        let end = *self.ends.get(index)?;
        let start = if index == 0 { 0 } else { *self.ends.get(index - 1)? };
        self.text.get(start..end)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.ends.len()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    #[test]
    fn plain_rich_and_phonetic() {
        let xml = r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="4" uniqueCount="4">
<si><t>Plain</t></si>
<si><r><rPr><b/></rPr><t>Ri</t></r><r><t xml:space="preserve">ch &amp; more </t></r></si>
<si><t>漢字</t><rPh sb="0" eb="2"><t>カンジ</t></rPh><phoneticPr fontId="1"/></si>
<si/>
<si><t>line_x000D_
two</t></si>
</sst>"#;
        let table = SharedStrings::parse(&mut xml.as_bytes()).unwrap();
        assert_eq!(table.len(), 5);
        assert_eq!(table.get(0), Some("Plain"));
        assert_eq!(table.get(1), Some("Rich & more "));
        assert_eq!(table.get(2), Some("漢字"));
        assert_eq!(table.get(3), Some(""));
        assert_eq!(table.get(4), Some("line\r\ntwo"));
        assert_eq!(table.get(5), None);
    }

    #[test]
    fn prefixed_elements() {
        let xml = r#"<x:sst xmlns:x="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><x:si><x:t>A</x:t></x:si></x:sst>"#;
        let table = SharedStrings::parse(&mut xml.as_bytes()).unwrap();
        assert_eq!(table.get(0), Some("A"));
    }
}
