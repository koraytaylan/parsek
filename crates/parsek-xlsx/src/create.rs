//! Creating a new, minimal workbook with a header row.
//!
//! The package holds exactly the parts Excel requires — content types,
//! package and workbook relationships, the workbook, one worksheet and a
//! style sheet — so every spreadsheet application opens it without repair.
//! The header row is bold (cell style 1), the pane is frozen below it and
//! columns are sized to their header text. Typed columns get a default
//! cell style through `<cols>` ([`column_format`]): styles 2–4 are the
//! short date, `#,##0.00` and text formats, so inspection reports the
//! intended kinds before any data exists and appended cells inherit them.

use std::fmt::Write as _;
use std::io::{Seek, Write};
use std::path::Path;

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::cellref::{CellRef, MAX_COLUMNS, Range};
use crate::error::Error;
use crate::fsio::create_new;
use crate::model::ColumnKind;
use crate::sheet_writer::{Body, NewCell, render_cell};
use crate::xml::{escape_attr, is_xml_char};

const CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/></Types>"#;

const ROOT_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;

const WORKBOOK_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;

const STYLES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="2"><font><sz val="11"/><name val="Calibri"/><family val="2"/></font><font><b/><sz val="11"/><name val="Calibri"/><family val="2"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="5"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0" applyFont="1"/><xf numFmtId="14" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="4" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="49" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/></cellXfs><cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#;

/// Characters Excel forbids in sheet names.
const FORBIDDEN_IN_SHEET_NAMES: [char; 7] = ['\\', '/', '?', '*', '[', ']', ':'];

/// Checks a sheet name against Excel's rules.
pub(crate) fn validate_sheet_name(name: &str) -> Result<(), Error> {
    let invalid = |reason| Err(Error::InvalidSheetName { reason });
    let length = name.encode_utf16().count();
    if length == 0 || name.trim().is_empty() {
        return invalid("it is empty");
    }
    if length > 31 {
        return invalid("it is longer than 31 characters");
    }
    if name.contains(FORBIDDEN_IN_SHEET_NAMES) {
        return invalid("it contains one of \\ / ? * [ ] :");
    }
    if name.starts_with('\'') || name.ends_with('\'') {
        return invalid("it starts or ends with an apostrophe");
    }
    if name.chars().any(|c| c.is_control() || !is_xml_char(c)) {
        return invalid("it contains control characters");
    }
    if name.eq_ignore_ascii_case("History") {
        return invalid("\"History\" is reserved by Excel");
    }
    Ok(())
}

/// The built-in number format a column of `kind` is pre-formatted with:
/// short date (14), `#,##0.00` (4) or text `@` (49); `None` for General.
pub(crate) fn column_format(kind: ColumnKind) -> Result<Option<u32>, Error> {
    Ok(match kind {
        ColumnKind::Date => Some(14),
        ColumnKind::Number => Some(4),
        ColumnKind::Text => Some(49),
        ColumnKind::Boolean | ColumnKind::Any => None,
        ColumnKind::Computed => {
            return Err(Error::InvalidHeaders {
                reason: "a column cannot be created as computed; it needs a formula",
            });
        }
    })
}

/// The cell style `create` defines for a number format.
fn create_style(format: Option<u32>) -> Option<u32> {
    match format {
        Some(14) => Some(2),
        Some(4) => Some(3),
        Some(49) => Some(4),
        _ => None,
    }
}

/// A sensible width for a column: room for its header (bold) or a typical
/// value, whichever is wider.
pub(crate) fn column_width(header: &str, format: Option<u32>) -> f64 {
    let minimum = if format.is_some() { 12 } else { 8 };
    let chars = header.chars().count().clamp(minimum, 60);
    #[allow(clippy::cast_precision_loss, reason = "small integer")]
    let width = chars as f64 + 4.0;
    width
}

/// Checks header texts: at least one, at most one per column, none empty.
pub(crate) fn validate_headers(headers: &[&str]) -> Result<(), Error> {
    let invalid = |reason| Err(Error::InvalidHeaders { reason });
    if headers.is_empty() {
        return invalid("at least one header is needed");
    }
    if headers.len() > MAX_COLUMNS as usize {
        return invalid("a sheet has at most 16,384 columns");
    }
    // What a cell would show: characters XML cannot carry are dropped.
    let shown = |h: &str| h.chars().filter(|&c| is_xml_char(c)).collect::<String>();
    if headers.iter().any(|h| shown(h).trim().is_empty()) {
        return invalid("a header is empty");
    }
    if headers.iter().any(|h| h.encode_utf16().count() > 32_767) {
        return invalid("a header is longer than 32,767 characters");
    }
    Ok(())
}

/// Writes a new workbook to `path`, which must not exist.
pub(crate) fn create(
    path: &Path,
    sheet_name: &str,
    columns: &[(&str, ColumnKind)],
) -> Result<(), Error> {
    validate_sheet_name(sheet_name)?;
    let headers: Vec<&str> = columns.iter().map(|(h, _)| *h).collect();
    validate_headers(&headers)?;
    let formats =
        columns.iter().map(|(_, kind)| column_format(*kind)).collect::<Result<Vec<_>, _>>()?;
    let workbook = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><bookViews><workbookView/></bookViews><sheets><sheet name="{}" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        escape_attr(sheet_name)
    );
    let sheet = worksheet(&headers, &formats);
    let parts: [(&str, &str); 6] = [
        ("[Content_Types].xml", CONTENT_TYPES),
        ("_rels/.rels", ROOT_RELS),
        ("xl/workbook.xml", &workbook),
        ("xl/_rels/workbook.xml.rels", WORKBOOK_RELS),
        ("xl/styles.xml", STYLES),
        ("xl/worksheets/sheet1.xml", &sheet),
    ];
    create_new(path, |out| write_zip(out, &parts))
}

fn write_zip<W: Write + Seek>(out: W, parts: &[(&str, &str)]) -> Result<W, Error> {
    let error = |e: zip::result::ZipError| match e {
        zip::result::ZipError::Io(io) => Error::io("creating the workbook", io),
        other => Error::malformed(format!("cannot write the package ({other})")),
    };
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let mut zip = ZipWriter::new(out);
    for (name, content) in parts {
        zip.start_file(*name, options).map_err(error)?;
        zip.write_all(content.as_bytes()).map_err(|e| Error::io("creating the workbook", e))?;
    }
    zip.finish().map_err(error)
}

/// The worksheet: frozen header row, sized and formatted columns, bold
/// header cells.
fn worksheet(headers: &[&str], formats: &[Option<u32>]) -> String {
    let last_col = u32::try_from(headers.len()).unwrap_or(1) - 1;
    let range =
        Range { first: CellRef { col: 0, row: 1 }, last: CellRef { col: last_col, row: 1 } };
    let mut xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><dimension ref="{range}"/><sheetViews><sheetView tabSelected="1" workbookViewId="0"><pane ySplit="1" topLeftCell="A2" activePane="bottomLeft" state="frozen"/><selection pane="bottomLeft" activeCell="A2" sqref="A2"/></sheetView></sheetViews><sheetFormatPr defaultRowHeight="15"/><cols>"#
    );
    for ((header, format), col) in headers.iter().zip(formats).zip(1u32..) {
        let width = column_width(header, *format);
        let _ = write!(xml, r#"<col min="{col}" max="{col}" width="{width}""#);
        if let Some(style) = create_style(*format) {
            let _ = write!(xml, r#" style="{style}""#);
        }
        xml.push_str(r#" customWidth="1"/>"#);
    }
    xml.push_str(r#"</cols><sheetData><row r="1">"#);
    for (header, col) in headers.iter().zip(0u32..) {
        let cell = NewCell { col, style: Some(1), body: Body::Text((*header).to_owned()) };
        render_cell("", &cell, 1, &mut xml);
    }
    xml.push_str("</row></sheetData></worksheet>");
    xml
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sheet_names() {
        for good in ["Invoices", "Faturalar 2026", "A", "x".repeat(31).as_str(), "It's"] {
            assert!(validate_sheet_name(good).is_ok(), "{good}");
        }
        for bad in
            ["", " ", "a/b", "a[1]", "'quoted'", "history", "x".repeat(32).as_str(), "a\u{1}"]
        {
            assert!(validate_sheet_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn headers() {
        assert!(validate_headers(&["A", "B"]).is_ok());
        assert!(validate_headers(&[]).is_err());
        assert!(validate_headers(&["A", " "]).is_err());
        assert!(validate_headers(&["A", "\u{1}"]).is_err());
        assert!(validate_headers(&["\u{1}B"]).is_ok());
    }
}
