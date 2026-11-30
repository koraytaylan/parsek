//! Small streaming edits of package parts other than worksheets.

use std::fmt::Write as _;
use std::io::{BufRead, Write};

use quick_xml::events::Event;

use crate::cellref::{Range, column_letter};
use crate::error::Error;
use crate::xml::{StartTag, Tee, XmlReader, attr, escape_text, prefix_of};

/// `CT_Workbook` children that follow `<calcPr>` in schema order; a new
/// `<calcPr>` goes before the first of them.
const AFTER_CALC_PR: [&str; 9] = [
    "oleSize",
    "customWorkbookViews",
    "pivotCaches",
    "smartTagPr",
    "smartTagTypes",
    "webPublishing",
    "fileRecoveryPr",
    "webPublishObjects",
    "extLst",
];

/// A sheet's auto-filter range as recorded in the hidden defined name
/// `_xlnm._FilterDatabase` (which Excel keeps in step with the filter).
pub(crate) struct FilterName {
    /// The sheet's position in `<sheets>` (`localSheetId`).
    pub(crate) sheet_position: u32,
    pub(crate) range: Range,
}

/// Streams `workbook.xml` with the edits an append needs, copying every
/// other byte:
///
/// * `calc`: set `fullCalcOnLoad="1"` on `<calcPr>` (or insert
///   `<calcPr fullCalcOnLoad="1"/>` where the schema wants it), so
///   spreadsheet applications recalculate formulas whose cached values are
///   missing or stale;
/// * `filter`: update the sheet's `_xlnm._FilterDatabase` name, if any.
pub(crate) fn rewrite_workbook(
    source: &mut dyn BufRead,
    out: &mut dyn Write,
    calc: bool,
    filter: Option<&FilterName>,
) -> Result<(), Error> {
    let mut reader = XmlReader::new(Tee::new(source));
    let mut prefix = String::new();
    let mut done = !calc;
    loop {
        let (ns, level, event) = reader.next()?;
        let eof = matches!(event, Event::Eof);
        let (mut edit, mut insert_before, mut filter_name) = (false, false, None);
        match &event {
            Event::Start(e) | Event::Empty(e) if ns.is_sheet() => {
                let local = e.local_name();
                if level == 1 {
                    prefix = prefix_of(e);
                } else if !done && level == 2 && local.as_ref() == "calcPr" {
                    edit = true;
                } else if !done && level == 2 && AFTER_CALC_PR.contains(&local.as_ref()) {
                    insert_before = true;
                } else if matches!(event, Event::Start(_))
                    && local.as_ref() == "definedName"
                    && let Some(filter) = filter
                    && attr(e, "name")?.as_deref() == Some("_xlnm._FilterDatabase")
                    && attr(e, "localSheetId")?.and_then(|v| v.parse().ok())
                        == Some(filter.sheet_position)
                {
                    filter_name = Some((filter, prefix_of(e)));
                }
            }
            Event::End(_) if level == 1 && !done => insert_before = true,
            _ => {}
        }
        let tee = reader.source_mut();
        let bytes = String::from_utf8_lossy(tee.take()).into_owned();
        tee.clear();
        let mut text = String::new();
        if edit {
            let mut tag = StartTag::new(&bytes);
            tag.set("fullCalcOnLoad", "1");
            text.push_str(tag.as_str());
            done = true;
        } else {
            if insert_before {
                let _ = write!(text, "<{prefix}calcPr fullCalcOnLoad=\"1\"/>");
                done = true;
            }
            text.push_str(&bytes);
        }
        if let Some((filter, element_prefix)) = filter_name {
            let old = reader.read_text(level, 64 << 10)?;
            reader.source_mut().clear();
            let sheet = old.rfind('!').map_or("", |i| &old[..=i]);
            let range = filter.range;
            let new = format!(
                "{sheet}${}${}:${}${}",
                column_letter(range.first.col),
                range.first.row,
                column_letter(range.last.col),
                range.last.row
            );
            escape_text(&new, &mut text);
            let _ = write!(text, "</{element_prefix}definedName>");
        }
        out.write_all(text.as_bytes()).map_err(|e| Error::io("writing the workbook", e))?;
        if eof {
            return Ok(());
        }
    }
}

/// Streams a part, dropping every element named `local` whose attribute
/// `key` satisfies `matches` (used to unregister a removed part from
/// relationships and content types).
pub(crate) fn remove_elements(
    source: &mut dyn BufRead,
    out: &mut dyn Write,
    local: &str,
    key: &str,
    matches: &dyn Fn(&str) -> bool,
) -> Result<(), Error> {
    let mut reader = XmlReader::new(Tee::new(source));
    // Level of an element being dropped together with its content.
    let mut dropping: Option<usize> = None;
    loop {
        let (_, level, event) = reader.next()?;
        let eof = matches!(event, Event::Eof);
        let mut drop_this = dropping.is_some();
        match &event {
            Event::Start(e) | Event::Empty(e) if dropping.is_none() => {
                if e.local_name().as_ref() == local
                    && attr(e, key)?.is_some_and(|value| matches(&value))
                {
                    drop_this = true;
                    if matches!(event, Event::Start(_)) {
                        dropping = Some(level);
                    }
                }
            }
            Event::End(_) if dropping == Some(level) => dropping = None,
            _ => {}
        }
        let tee = reader.source_mut();
        if !drop_this {
            out.write_all(tee.take()).map_err(|e| Error::io("writing the workbook", e))?;
        }
        tee.clear();
        if eof {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    fn calc(xml: &str) -> String {
        let mut out = Vec::new();
        rewrite_workbook(&mut xml.as_bytes(), &mut out, true, None).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn updates_the_filter_database_name() {
        let xml = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets/><definedNames><definedName name="_xlnm._FilterDatabase" localSheetId="0" hidden="1">Data!$A$1:$C$3</definedName><definedName name="_xlnm._FilterDatabase" localSheetId="1" hidden="1">Other!$A$1:$B$2</definedName></definedNames></workbook>"#;
        let filter = FilterName { sheet_position: 0, range: Range::parse("A1:C9").unwrap() };
        let mut out = Vec::new();
        rewrite_workbook(&mut xml.as_bytes(), &mut out, false, Some(&filter)).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            xml.replace("Data!$A$1:$C$3", "Data!$A$1:$C$9")
        );
    }

    #[test]
    fn amends_or_inserts_calc_pr() {
        let ns = "xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"";
        assert_eq!(
            calc(&format!("<workbook {ns}><sheets/><calcPr calcId=\"191029\"/></workbook>")),
            format!(
                "<workbook {ns}><sheets/><calcPr calcId=\"191029\" fullCalcOnLoad=\"1\"/></workbook>"
            )
        );
        assert_eq!(
            calc(&format!(
                "<workbook {ns}><sheets/><calcPr fullCalcOnLoad=\"0\"></calcPr></workbook>"
            )),
            format!("<workbook {ns}><sheets/><calcPr fullCalcOnLoad=\"1\"></calcPr></workbook>")
        );
        assert_eq!(
            calc(&format!("<workbook {ns}><sheets/><definedNames/><extLst/></workbook>")),
            format!(
                "<workbook {ns}><sheets/><definedNames/><calcPr fullCalcOnLoad=\"1\"/><extLst/></workbook>"
            )
        );
        let x = "xmlns:x=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"";
        assert_eq!(
            calc(&format!("<x:workbook {x}><x:sheets/></x:workbook>")),
            format!("<x:workbook {x}><x:sheets/><x:calcPr fullCalcOnLoad=\"1\"/></x:workbook>")
        );
    }

    #[test]
    fn removes_matching_elements() {
        let xml = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="x/worksheet" Target="a"/><Relationship Id="rId2" Type="x/calcChain" Target="calcChain.xml"></Relationship></Relationships>"#;
        let mut out = Vec::new();
        remove_elements(&mut xml.as_bytes(), &mut out, "Relationship", "Type", &|t| {
            t.ends_with("/calcChain")
        })
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="x/worksheet" Target="a"/></Relationships>"#
        );
    }
}
