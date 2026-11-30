//! Excel tables ("`ListObjects`", `xl/tables/tableN.xml`): reading their
//! layout and extending their range after an append.

use std::io::{BufRead, Write};

use quick_xml::events::Event;

use crate::cellref::Range;
use crate::error::Error;
use crate::package::{MAX_PART_BYTES, Package, rel_type};
use crate::xml::{StartTag, Tee, XmlReader, attr};

/// Most tables considered per sheet.
const MAX_TABLES: usize = 1024;

/// An Excel table on a worksheet.
#[derive(Clone, Debug)]
pub(crate) struct ListObject {
    pub(crate) part: String,
    pub(crate) range: Range,
    pub(crate) header_rows: u32,
    pub(crate) totals_rows: u32,
    pub(crate) columns: Vec<TableColumn>,
}

/// One column of an Excel table.
#[derive(Clone, Debug, Default)]
pub(crate) struct TableColumn {
    pub(crate) name: String,
    /// `<calculatedColumnFormula>`, the formula Excel fills new rows with.
    pub(crate) calculated: Option<String>,
}

impl ListObject {
    /// The row holding the totals, if the table shows one.
    pub(crate) fn totals_row(&self) -> Option<u32> {
        (self.totals_rows > 0).then_some(self.range.last.row)
    }
}

/// Reads the tables related to a worksheet part, topmost (then leftmost)
/// first.
pub(crate) fn read_list_objects(
    package: &mut Package,
    sheet_part: &str,
) -> Result<Vec<ListObject>, Error> {
    let rels = package.relationships(sheet_part)?;
    let mut tables = Vec::new();
    for rel in rels.iter().filter(|r| r.kind == rel_type::TABLE && !r.external) {
        if !package.contains(&rel.target) {
            continue;
        }
        if tables.len() >= MAX_TABLES {
            return Err(Error::TooLarge { what: "the number of tables", limit: MAX_TABLES as u64 });
        }
        let part = rel.target.clone();
        if let Some(table) = package.read_part(&part, MAX_PART_BYTES, |r| parse_table(r, &part))? {
            tables.push(table);
        }
    }
    tables.sort_by_key(|t| (t.range.first.row, t.range.first.col));
    Ok(tables)
}

fn parse_table(source: &mut dyn BufRead, part: &str) -> Result<Option<ListObject>, Error> {
    let mut reader = XmlReader::new(source);
    let mut table: Option<ListObject> = None;
    loop {
        let (ns, level, event) = reader.next()?;
        let (e, empty) = match event {
            Event::Start(e) if ns.is_sheet() => (e, false),
            Event::Empty(e) if ns.is_sheet() => (e, true),
            Event::Eof => return Ok(table),
            _ => continue,
        };
        match e.local_name().as_ref() {
            "table" if table.is_none() => {
                let Some(range) = attr(&e, "ref")?.as_deref().and_then(Range::parse) else {
                    return Ok(None);
                };
                let count = |name| -> Result<u32, Error> {
                    Ok(attr(&e, name)?.and_then(|v| v.parse().ok()).unwrap_or(0))
                };
                let header_rows =
                    attr(&e, "headerRowCount")?.and_then(|v| v.parse().ok()).unwrap_or(1);
                table = Some(ListObject {
                    part: part.to_owned(),
                    range,
                    header_rows,
                    totals_rows: count("totalsRowCount")?,
                    columns: Vec::new(),
                });
            }
            "tableColumn" => {
                let name = attr(&e, "name")?.unwrap_or_default();
                if let Some(table) = table.as_mut() {
                    table.columns.push(TableColumn { name, calculated: None });
                }
            }
            "calculatedColumnFormula" if !empty => {
                let text = reader.read_text(level, 64 << 10)?;
                if let Some(column) = table.as_mut().and_then(|t| t.columns.last_mut()) {
                    column.calculated = Some(text);
                }
            }
            _ => {}
        }
    }
}

/// Streams a table part to `out` with the table's `ref` set to `range` and
/// its auto-filter's `ref` set to `filter`. Every other byte is unchanged.
pub(crate) fn rewrite_table(
    source: &mut dyn BufRead,
    out: &mut dyn Write,
    range: Range,
    filter: Range,
) -> Result<(), Error> {
    let mut reader = XmlReader::new(Tee::new(source));
    loop {
        let (ns, level, event) = reader.next()?;
        let eof = matches!(event, Event::Eof);
        let target = match &event {
            Event::Start(e) | Event::Empty(e) if ns.is_sheet() => match e.local_name().as_ref() {
                "table" => Some(range),
                "autoFilter" if level == 2 => Some(filter),
                _ => None,
            },
            _ => None,
        };
        let tee = reader.source_mut();
        let bytes = tee.take();
        let result = match target {
            Some(new_ref) => {
                let mut tag = StartTag::new(&String::from_utf8_lossy(bytes));
                tag.set("ref", &new_ref.to_string());
                out.write_all(tag.as_str().as_bytes())
            }
            None => out.write_all(bytes),
        };
        result.map_err(|e| Error::io("writing the workbook", e))?;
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

    const TABLE: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" id="1" name="Table1" displayName="Table1" ref="B2:D6" totalsRowCount="1"><autoFilter ref="B2:D5"/><tableColumns count="3"><tableColumn id="1" name="Item" totalsRowLabel="Total"/><tableColumn id="2" name="Net"/><tableColumn id="3" name="Gross" totalsRowFunction="sum"><calculatedColumnFormula>Table1[[#This Row],[Net]]*1.2</calculatedColumnFormula></tableColumn></tableColumns><tableStyleInfo name="TableStyleMedium2" showRowStripes="1"/></table>"#;

    #[test]
    fn parses_tables() {
        let table = parse_table(&mut TABLE.as_bytes(), "xl/tables/table1.xml").unwrap().unwrap();
        assert_eq!(table.range.to_string(), "B2:D6");
        assert_eq!(table.header_rows, 1);
        assert_eq!(table.totals_row(), Some(6));
        assert_eq!(table.columns.len(), 3);
        assert_eq!(table.columns[2].calculated.as_deref(), Some("Table1[[#This Row],[Net]]*1.2"));
    }

    #[test]
    fn rewrites_refs_only() {
        let mut out = Vec::new();
        let range = Range::parse("B2:D8").unwrap();
        let filter = Range::parse("B2:D7").unwrap();
        rewrite_table(&mut TABLE.as_bytes(), &mut out, range, filter).unwrap();
        let expected = TABLE
            .replace("ref=\"B2:D6\"", "ref=\"B2:D8\"")
            .replace("ref=\"B2:D5\"", "ref=\"B2:D7\"");
        assert_eq!(String::from_utf8(out).unwrap(), expected);
    }
}
