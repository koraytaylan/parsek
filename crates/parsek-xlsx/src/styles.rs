//! The style sheet (`xl/styles.xml`): what each cell style's number format
//! is, and — for appends — adding a cloned cell style with a different
//! number format.
//!
//! Cells reference styles by index into `<cellXfs>`; each `<xf>` names a
//! number format by id, either built in or defined in `<numFmts>`. Reading
//! keeps, per style, its [`FormatClass`] and its raw XML (so a clone can be
//! derived without re-serialising anything else).

use std::collections::HashMap;
use std::io::{BufRead, Write};

use quick_xml::events::Event;

use crate::error::Error;
use crate::numfmt::{FormatClass, builtin_class, code_class};
use crate::xml::{StartTag, Tee, XmlReader, attr};

/// Most cell styles accepted (Excel's own limit is 65,490).
const MAX_CELL_STYLES: usize = 1 << 20;

/// Parsed style information.
#[derive(Debug, Default)]
pub(crate) struct Styles {
    /// Per `cellXfs` index: the number format id.
    num_fmt_ids: Vec<u32>,
    /// Per `cellXfs` index: the raw `<xf>…</xf>` text.
    raw_xfs: Vec<String>,
    /// Custom number format codes by id.
    custom: HashMap<u32, String>,
}

impl Styles {
    /// Parses `styles.xml`.
    pub(crate) fn parse(source: &mut dyn BufRead) -> Result<Styles, Error> {
        let mut styles = Styles::default();
        let mut reader = XmlReader::new(Tee::new(source));
        let mut in_cell_xfs = false;
        let mut in_num_fmts = false;
        // The level of the `<xf>` being captured and its text so far.
        let mut capturing: Option<(usize, String)> = None;
        loop {
            let (ns, level, event) = reader.next()?;
            let eof = matches!(event, Event::Eof);
            let (start, empty) = match &event {
                Event::Start(e) if ns.is_sheet() => (Some(e), false),
                Event::Empty(e) if ns.is_sheet() => (Some(e), true),
                _ => (None, false),
            };
            let mut opens_xf = false;
            if let Some(e) = start {
                match e.local_name().as_ref() {
                    "cellXfs" => in_cell_xfs = !empty,
                    "numFmts" => in_num_fmts = !empty,
                    "numFmt" if in_num_fmts => {
                        let id = attr(e, "numFmtId")?.and_then(|v| v.parse().ok());
                        if let (Some(id), Some(code)) = (id, attr(e, "formatCode")?) {
                            styles.custom.insert(id, code);
                        }
                    }
                    "xf" if in_cell_xfs && capturing.is_none() => {
                        let id = attr(e, "numFmtId")?.and_then(|v| v.parse().ok());
                        styles.num_fmt_ids.push(id.unwrap_or(0));
                        if styles.num_fmt_ids.len() > MAX_CELL_STYLES {
                            return Err(Error::TooLarge {
                                what: "the number of cell styles",
                                limit: MAX_CELL_STYLES as u64,
                            });
                        }
                        opens_xf = true;
                    }
                    _ => {}
                }
            }
            let closes = match &event {
                Event::End(e) => {
                    if ns.is_sheet() {
                        match e.local_name().as_ref() {
                            "cellXfs" => in_cell_xfs = false,
                            "numFmts" => in_num_fmts = false,
                            _ => {}
                        }
                    }
                    Some(level)
                }
                _ => None,
            };
            let tee = reader.source_mut();
            let bytes = String::from_utf8_lossy(tee.take()).into_owned();
            tee.clear();
            if opens_xf && empty {
                styles.raw_xfs.push(bytes);
            } else if opens_xf {
                capturing = Some((level, bytes));
            } else if let Some((open_level, raw)) = capturing.as_mut() {
                raw.push_str(&bytes);
                if closes == Some(*open_level)
                    && let Some((_, raw)) = capturing.take()
                {
                    styles.raw_xfs.push(raw);
                }
            }
            if eof {
                return Ok(styles);
            }
        }
    }

    /// Number of cell styles.
    pub(crate) fn len(&self) -> usize {
        self.num_fmt_ids.len()
    }

    /// The number format class of a cell style (`None` = default style 0).
    pub(crate) fn class(&self, style: Option<u32>) -> FormatClass {
        let index = style.unwrap_or(0) as usize;
        let Some(&id) = self.num_fmt_ids.get(index) else { return FormatClass::General };
        match self.custom.get(&id) {
            Some(code) => code_class(code),
            None => builtin_class(id).unwrap_or(FormatClass::General),
        }
    }

    /// The `<xf>` a clone of `style` with number format `num_fmt_id` would
    /// be, or `None` when the style does not exist.
    pub(crate) fn clone_xf(&self, style: Option<u32>, num_fmt_id: u32) -> Option<String> {
        let raw = self.raw_xfs.get(style.unwrap_or(0) as usize)?;
        let tag_end = raw.find('>')? + 1;
        let mut tag = StartTag::new(&raw[..tag_end]);
        tag.set("numFmtId", &num_fmt_id.to_string());
        tag.set("applyNumberFormat", "1");
        Some(format!("{}{}", tag.as_str(), &raw[tag_end..]))
    }

    /// Index of an existing style whose XML equals `xf`, so repeated appends
    /// reuse the clone created the first time.
    pub(crate) fn find_xf(&self, xf: &str) -> Option<u32> {
        self.raw_xfs.iter().position(|raw| raw == xf).and_then(|i| u32::try_from(i).ok())
    }
}

/// Streams `styles.xml` to `out`, appending `new_xfs` to `<cellXfs>` and
/// updating its `count`. Every other byte is copied unchanged.
pub(crate) fn append_cell_xfs(
    source: &mut dyn BufRead,
    out: &mut dyn Write,
    new_xfs: &[String],
    total: usize,
) -> Result<(), Error> {
    let mut reader = XmlReader::new(Tee::new(source));
    let mut done_xfs = false;
    loop {
        let (ns, _, event) = reader.next()?;
        let eof = matches!(event, Event::Eof);
        let (is_open, is_close) = match (&event, ns.is_sheet()) {
            (Event::Start(e), true) => (e.local_name().as_ref() == "cellXfs", false),
            (Event::End(e), true) => (false, e.local_name().as_ref() == "cellXfs" && !done_xfs),
            _ => (false, false),
        };
        let tee = reader.source_mut();
        let bytes = tee.take();
        if is_open {
            let mut tag = StartTag::new(&String::from_utf8_lossy(bytes));
            tag.set("count", &total.to_string());
            out.write_all(tag.as_str().as_bytes()).map_err(write_error)?;
        } else {
            if is_close {
                done_xfs = true;
                for xf in new_xfs {
                    out.write_all(xf.as_bytes()).map_err(write_error)?;
                }
            }
            out.write_all(bytes).map_err(write_error)?;
        }
        tee.clear();
        if eof {
            break;
        }
    }
    if done_xfs { Ok(()) } else { Err(Error::malformed("the style sheet has no cell styles")) }
}

fn write_error(error: std::io::Error) -> Error {
    Error::io("writing the workbook", error)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    const STYLES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><numFmts count="2"><numFmt numFmtId="164" formatCode="yyyy\-mm\-dd"/><numFmt numFmtId="165" formatCode="&quot;€&quot;#,##0.00"/></numFmts><fonts count="1"><font/></fonts><cellStyleXfs count="1"><xf numFmtId="0"/></cellStyleXfs><cellXfs count="4"><xf numFmtId="0" fontId="0"/><xf numFmtId="164" fontId="0" applyNumberFormat="1"/><xf numFmtId="165"><alignment horizontal="right"/></xf><xf numFmtId="14"/></cellXfs></styleSheet>"#;

    #[test]
    fn classifies_styles() {
        let styles = Styles::parse(&mut STYLES.as_bytes()).unwrap();
        assert_eq!(styles.len(), 4);
        assert_eq!(styles.class(None), FormatClass::General);
        assert_eq!(styles.class(Some(1)), FormatClass::Date);
        assert_eq!(styles.class(Some(2)), FormatClass::Number);
        assert_eq!(styles.class(Some(3)), FormatClass::Date);
        assert_eq!(styles.class(Some(99)), FormatClass::General);
        assert_eq!(
            styles.raw_xfs[2],
            "<xf numFmtId=\"165\"><alignment horizontal=\"right\"/></xf>"
        );
    }

    #[test]
    fn clones_and_appends() {
        let styles = Styles::parse(&mut STYLES.as_bytes()).unwrap();
        let clone = styles.clone_xf(Some(2), 14).unwrap();
        assert_eq!(
            clone,
            "<xf numFmtId=\"14\" applyNumberFormat=\"1\"><alignment horizontal=\"right\"/></xf>"
        );
        assert_eq!(styles.find_xf(&clone), None);
        let mut out = Vec::new();
        append_cell_xfs(&mut STYLES.as_bytes(), &mut out, std::slice::from_ref(&clone), 5).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert_eq!(
            out,
            STYLES
                .replace("<cellXfs count=\"4\">", "<cellXfs count=\"5\">")
                .replace("</cellXfs>", &format!("{clone}</cellXfs>"))
        );
        let again = Styles::parse(&mut out.as_bytes()).unwrap();
        assert_eq!(again.find_xf(&clone), Some(4));
        assert_eq!(again.class(Some(4)), FormatClass::Date);
    }
}
