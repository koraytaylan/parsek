//! Streaming worksheet reader.
//!
//! [`scan`] walks a worksheet part once, handing each `<row>` to a visitor
//! as a decoded [`Row`] and collecting the sheet-level facts (dimension,
//! column styles, filter, merged ranges, shared formula masters) on the
//! way. Rows are never accumulated here, so memory does not grow with the
//! sheet; the visitor decides what to keep.
//!
//! Rows and cells may omit their `r` attribute: their position is then the
//! previous row/cell plus one, as ECMA-376 specifies. Positions must be
//! strictly increasing, which Excel also requires.

use std::collections::HashMap;
use std::io::BufRead;

use quick_xml::events::{BytesStart, Event};

use crate::cellref::{CellRef, MAX_COLUMNS, MAX_ROWS, Range};
use crate::date::Date;
use crate::error::Error;
use crate::formula::{Shift, shift};
use crate::sst::SharedStrings;
use crate::xml::{Ns, XmlReader, attr, decode_xstring, each_attr, is_true};

/// Longest cell text accepted while reading.
const MAX_TEXT_BYTES: usize = 1 << 20;
/// Longest formula accepted (Excel's limit is 8,192 characters).
const MAX_FORMULA_BYTES: usize = 64 << 10;
/// Total text of shared formula masters kept for resolving followers.
const MAX_SHARED_FORMULA_BYTES: usize = 64 << 20;

/// A decoded cell value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Value {
    Empty,
    Number(f64),
    Text(String),
    Bool(bool),
    Error(String),
    /// An ISO 8601 date cell (`t="d"`, used by strict OOXML producers).
    Date(Date),
}

impl Value {
    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Value::Empty => true,
            Value::Text(t) => t.is_empty(),
            _ => false,
        }
    }
}

/// A cell formula as stored.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum FormulaText {
    /// Formula text relative to the cell itself.
    Own(String),
    /// A shared formula follower, resolved against its master on demand.
    Shared(u32),
}

/// A formula attached to a cell.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Formula {
    pub(crate) text: FormulaText,
    /// `t="array"`.
    pub(crate) array: bool,
    /// `t="dataTable"` (what-if tables, never replicated).
    pub(crate) data_table: bool,
    /// The cell's `cm` attribute (dynamic array metadata), copied verbatim.
    pub(crate) cell_metadata: Option<String>,
    /// Whether the formula refers to any cell, name or table (shared
    /// formula followers always do); see [`crate::formula::has_references`].
    pub(crate) references: bool,
}

/// One decoded cell.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Cell {
    /// 0-based column.
    pub(crate) col: u32,
    pub(crate) style: Option<u32>,
    pub(crate) value: Value,
    pub(crate) formula: Option<Formula>,
}

impl Cell {
    /// Holds a value or a formula: the cell must not be overwritten. A
    /// styled empty cell, or one with an empty `<v/>`, is free.
    ///
    /// This is the one predicate both detection and the writer use, so
    /// what inspection reports as free is what an append may fill.
    pub(crate) fn is_occupied(&self) -> bool {
        self.formula.is_some() || !self.value.is_empty()
    }

    /// Holds a formula that computes from other cells (as opposed to a
    /// constant expression such as `=100+20`, which is a typed value).
    pub(crate) fn is_computed(&self) -> bool {
        self.formula.as_ref().is_some_and(|f| f.references && !f.data_table)
    }

    /// Holds a value that is not computed from other cells: what makes a
    /// row a record.
    pub(crate) fn is_constant(&self) -> bool {
        !self.value.is_empty() && !self.is_computed()
    }
}

/// One decoded row.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Row {
    /// 1-based row number.
    pub(crate) r: u32,
    pub(crate) cells: Vec<Cell>,
    /// Row-level style (`s` with `customFormat="1"`).
    pub(crate) style: Option<u32>,
    /// Custom height (`ht` with `customHeight="1"`), verbatim.
    pub(crate) height: Option<String>,
}

impl Row {
    pub(crate) fn cell(&self, col: u32) -> Option<&Cell> {
        self.cells.binary_search_by_key(&col, |c| c.col).ok().and_then(|i| self.cells.get(i))
    }
}

/// A `<col>` range with a default style.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ColumnStyle {
    pub(crate) min: u32,
    pub(crate) max: u32,
    pub(crate) style: u32,
}

/// Sheet-level facts gathered during a scan.
#[derive(Debug, Default)]
pub(crate) struct SheetMeta {
    pub(crate) namespace: Option<Ns>,
    pub(crate) dimension: Option<Range>,
    pub(crate) column_styles: Vec<ColumnStyle>,
    pub(crate) auto_filter: Option<Range>,
    pub(crate) merges: Vec<Range>,
    pub(crate) has_formulas: bool,
    shared_masters: HashMap<u32, (String, CellRef)>,
    shared_bytes: usize,
}

impl SheetMeta {
    /// The text of a formula as it applies to the cell at (`col`, `row`).
    pub(crate) fn formula_text(&self, formula: &Formula, col: u32, row: u32) -> Option<String> {
        match &formula.text {
            FormulaText::Own(text) => Some(text.clone()),
            FormulaText::Shared(si) => {
                let (text, master) = self.shared_masters.get(si)?;
                let delta = Shift {
                    rows: i64::from(row) - i64::from(master.row),
                    cols: i64::from(col) - i64::from(master.col),
                };
                Some(shift(text, delta))
            }
        }
    }

    /// The style `<cols>` assigns to a column.
    pub(crate) fn column_style(&self, col: u32) -> Option<u32> {
        // `min`/`max` are 1-based.
        self.column_styles.iter().find(|c| c.min <= col + 1 && col < c.max).map(|c| c.style)
    }
}

/// Streams the worksheet in `source`, calling `visit` for every row.
pub(crate) fn scan(
    source: &mut dyn BufRead,
    strings: Option<&SharedStrings>,
    mut visit: impl FnMut(Row) -> Result<(), Error>,
) -> Result<SheetMeta, Error> {
    let mut meta = SheetMeta::default();
    let mut reader = XmlReader::new(source);
    let mut last_row = 0u32;
    let mut in_sheet_data = false;
    loop {
        let (ns, level, event) = reader.next()?;
        let (e, empty) = match event {
            Event::Start(e) if ns.is_sheet() => (e, false),
            Event::Empty(e) if ns.is_sheet() => (e, true),
            Event::End(e) if ns.is_sheet() && e.local_name().as_ref() == "sheetData" => {
                in_sheet_data = false;
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        match e.local_name().as_ref() {
            "worksheet" if meta.namespace.is_none() => meta.namespace = Some(ns),
            "dimension" => meta.dimension = attr(&e, "ref")?.as_deref().and_then(Range::parse),
            "col" => {
                let parse = |name| -> Result<Option<u32>, Error> {
                    Ok(attr(&e, name)?.and_then(|v| v.parse().ok()))
                };
                if let (Some(min), Some(max), Some(style)) =
                    (parse("min")?, parse("max")?, parse("style")?)
                {
                    meta.column_styles.push(ColumnStyle { min, max, style });
                }
            }
            "sheetData" => in_sheet_data = !empty,
            "row" if in_sheet_data => {
                let header = RowStart::parse(&e, last_row)?;
                let row = if empty {
                    header.into_row(Vec::new())
                } else {
                    let cells = read_cells(&mut reader, level, header.r, strings, &mut meta)?;
                    header.into_row(cells)
                };
                last_row = row.r;
                visit(row)?;
            }
            "autoFilter" if level == 2 => {
                meta.auto_filter = attr(&e, "ref")?.as_deref().and_then(Range::parse);
            }
            "mergeCell" => {
                if let Some(range) = attr(&e, "ref")?.as_deref().and_then(Range::parse) {
                    meta.merges.push(range);
                }
            }
            _ => {}
        }
    }
    if meta.namespace.is_none() {
        return Err(Error::malformed("a worksheet part has no worksheet element"));
    }
    Ok(meta)
}

/// The attributes of a `<row>` start tag.
struct RowStart {
    r: u32,
    style: Option<u32>,
    height: Option<String>,
}

impl RowStart {
    fn parse(e: &BytesStart<'_>, previous: u32) -> Result<RowStart, Error> {
        let (mut r, mut s, mut custom_format, mut ht, mut custom_height) =
            (None, None, false, None, false);
        each_attr(e, |key, value| match key {
            "r" => r = Some(value.to_owned()),
            "s" => s = value.parse().ok(),
            "customFormat" => custom_format = is_true(Some(value)),
            "ht" => ht = Some(value.to_owned()),
            "customHeight" => custom_height = is_true(Some(value)),
            _ => {}
        })?;
        let r = match r {
            Some(r) => r.parse::<u32>().map_err(|_| Error::malformed("invalid row number"))?,
            None => previous + 1,
        };
        if r <= previous || r > MAX_ROWS {
            return Err(Error::malformed(format!("row {r} is out of order or out of range")));
        }
        Ok(RowStart { r, style: s.filter(|_| custom_format), height: ht.filter(|_| custom_height) })
    }

    fn into_row(self, cells: Vec<Cell>) -> Row {
        Row { r: self.r, cells, style: self.style, height: self.height }
    }
}

/// Reads the cells of a row whose start tag was just consumed, through the
/// row's end tag.
fn read_cells<R: BufRead>(
    reader: &mut XmlReader<R>,
    row_level: usize,
    row: u32,
    strings: Option<&SharedStrings>,
    meta: &mut SheetMeta,
) -> Result<Vec<Cell>, Error> {
    let mut cells: Vec<Cell> = Vec::new();
    loop {
        let (ns, level, event) = reader.next()?;
        let (e, empty) = match event {
            Event::Start(e) if ns.is_sheet() => (e, false),
            Event::Empty(e) if ns.is_sheet() => (e, true),
            Event::Start(_) => {
                reader.skip_element(level)?;
                continue;
            }
            Event::End(_) if level == row_level => return Ok(cells),
            Event::Eof => return Err(Error::malformed("unexpected end of a worksheet")),
            _ => continue,
        };
        if e.local_name().as_ref() != "c" {
            if !empty {
                reader.skip_element(level)?;
            }
            continue;
        }
        let previous = cells.last().map(|c| c.col);
        let start = CellStart::parse(&e, previous)?;
        let cell = if empty {
            start.empty_cell()
        } else {
            read_cell(reader, level, &start, row, strings, meta)?
        };
        cells.push(cell);
    }
}

/// The attributes of a `<c>` start tag.
pub(crate) struct CellStart {
    pub(crate) col: u32,
    style: Option<u32>,
    kind: Option<String>,
    cell_metadata: Option<String>,
}

impl CellStart {
    /// The cell a self-closing `<c/>` with these attributes is.
    pub(crate) fn empty_cell(&self) -> Cell {
        Cell { col: self.col, style: self.style, value: Value::Empty, formula: None }
    }

    pub(crate) fn parse(e: &BytesStart<'_>, previous: Option<u32>) -> Result<CellStart, Error> {
        let mut start = CellStart { col: 0, style: None, kind: None, cell_metadata: None };
        let mut reference = None;
        each_attr(e, |key, value| match key {
            "r" => reference = Some(CellRef::parse(value.as_bytes()).map(|c| c.col)),
            "s" => start.style = value.parse().ok(),
            "t" => start.kind = Some(value.to_owned()),
            "cm" => start.cell_metadata = Some(value.to_owned()),
            _ => {}
        })?;
        start.col = match reference {
            Some(Some(col)) => col,
            Some(None) => return Err(Error::malformed("invalid cell reference")),
            None => previous.map_or(0, |p| p + 1),
        };
        if start.col >= MAX_COLUMNS || previous.is_some_and(|p| start.col <= p) {
            return Err(Error::malformed("cells are out of order or out of range"));
        }
        Ok(start)
    }
}

/// Reads a cell's children (`<v>`, `<f>`, `<is>`) through its end tag.
pub(crate) fn read_cell<R: BufRead>(
    reader: &mut XmlReader<R>,
    cell_level: usize,
    start: &CellStart,
    row: u32,
    strings: Option<&SharedStrings>,
    meta: &mut SheetMeta,
) -> Result<Cell, Error> {
    let mut raw_value: Option<String> = None;
    let mut inline: Option<String> = None;
    let mut formula = None;
    loop {
        let (ns, level, event) = reader.next()?;
        let (e, empty) = match event {
            Event::Start(e) if ns.is_sheet() => (e, false),
            Event::Empty(e) if ns.is_sheet() => (e, true),
            Event::Start(_) => {
                reader.skip_element(level)?;
                continue;
            }
            Event::End(_) if level == cell_level => break,
            Event::Eof => return Err(Error::malformed("unexpected end of a worksheet")),
            _ => continue,
        };
        match e.local_name().as_ref() {
            "v" if !empty => raw_value = Some(reader.read_text(level, MAX_TEXT_BYTES)?),
            "f" => {
                let kind = attr(&e, "t")?;
                let si = attr(&e, "si")?.and_then(|s| s.parse::<u32>().ok());
                let has_ref = attr(&e, "ref")?.is_some();
                let text = if empty {
                    String::new()
                } else {
                    reader.read_text(level, MAX_FORMULA_BYTES)?
                };
                let text = match (kind.as_deref(), si) {
                    (Some("shared"), Some(si)) if text.is_empty() => FormulaText::Shared(si),
                    (Some("shared"), Some(si)) if has_ref => {
                        meta.remember_master(si, &text, CellRef { col: start.col, row })?;
                        FormulaText::Own(text)
                    }
                    _ => FormulaText::Own(text),
                };
                let references = match &text {
                    FormulaText::Own(text) => crate::formula::has_references(text),
                    FormulaText::Shared(_) => true,
                };
                meta.has_formulas = true;
                formula = Some(Formula {
                    text,
                    array: kind.as_deref() == Some("array"),
                    data_table: kind.as_deref() == Some("dataTable"),
                    cell_metadata: start.cell_metadata.clone(),
                    references,
                });
            }
            "is" if !empty => inline = Some(read_inline(reader, level)?),
            _ if !empty => reader.skip_element(level)?,
            _ => {}
        }
    }
    let value = decode_value(start.kind.as_deref(), raw_value, inline, strings)?;
    Ok(Cell { col: start.col, style: start.style, value, formula })
}

impl SheetMeta {
    fn remember_master(&mut self, si: u32, text: &str, at: CellRef) -> Result<(), Error> {
        self.shared_bytes += text.len();
        if self.shared_bytes > MAX_SHARED_FORMULA_BYTES {
            return Err(Error::TooLarge {
                what: "the shared formulas",
                limit: MAX_SHARED_FORMULA_BYTES as u64,
            });
        }
        self.shared_masters.insert(si, (text.to_owned(), at));
        Ok(())
    }
}

/// Collects the text of an `<is>` element: `<t>` directly or inside rich
/// text runs, never inside phonetic runs.
fn read_inline<R: BufRead>(reader: &mut XmlReader<R>, is_level: usize) -> Result<String, Error> {
    let mut text = String::new();
    loop {
        let (ns, level, event) = reader.next()?;
        match event {
            Event::Start(e) if ns.is_sheet() => match e.local_name().as_ref() {
                "t" => {
                    let piece = reader.read_text(level, MAX_TEXT_BYTES)?;
                    if text.len() + piece.len() > MAX_TEXT_BYTES {
                        return Err(Error::TooLarge {
                            what: "a cell's text",
                            limit: MAX_TEXT_BYTES as u64,
                        });
                    }
                    text.push_str(&piece);
                }
                "r" => {}
                _ => reader.skip_element(level)?,
            },
            Event::Start(_) => reader.skip_element(level)?,
            Event::End(_) if level == is_level => return Ok(text),
            Event::Eof => return Err(Error::malformed("unexpected end of a worksheet")),
            _ => {}
        }
    }
}

pub(crate) fn decode_value(
    kind: Option<&str>,
    raw: Option<String>,
    inline: Option<String>,
    strings: Option<&SharedStrings>,
) -> Result<Value, Error> {
    let text = |s: String| Value::Text(decode_xstring(&s).into_owned());
    Ok(match kind {
        Some("inlineStr") => inline.map_or(Value::Empty, text),
        Some("s") => {
            let Some(raw) = raw else { return Ok(Value::Empty) };
            let index: usize =
                raw.trim().parse().map_err(|_| Error::malformed("invalid shared string index"))?;
            let s = strings
                .and_then(|s| s.get(index))
                .ok_or_else(|| Error::malformed("a shared string index is out of range"))?;
            Value::Text(s.to_owned())
        }
        Some("str") => raw.map_or(Value::Empty, text),
        Some("b") => match raw.as_deref().map(str::trim) {
            Some("1" | "true") => Value::Bool(true),
            Some("0" | "false") => Value::Bool(false),
            _ => Value::Empty,
        },
        Some("e") => raw.map_or(Value::Empty, Value::Error),
        Some("d") => match raw {
            Some(raw) => raw
                .get(..10)
                .and_then(|d| d.parse::<Date>().ok())
                .map_or_else(|| Value::Text(raw.clone()), Value::Date),
            None => Value::Empty,
        },
        _ => match raw.as_deref().map(str::trim) {
            None | Some("") => Value::Empty,
            Some(number) => Value::Number(
                number.parse().map_err(|_| Error::malformed(format!("invalid number {number}")))?,
            ),
        },
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    fn scan_all(xml: &str) -> (Vec<Row>, SheetMeta) {
        let mut rows = Vec::new();
        let meta = scan(&mut xml.as_bytes(), None, |row| {
            rows.push(row);
            Ok(())
        })
        .unwrap();
        (rows, meta)
    }

    #[test]
    fn implicit_positions_and_values() {
        let xml = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:C3"/><cols><col min="2" max="3" width="9" style="4"/></cols><sheetData>
<row><c t="inlineStr"><is><t>a</t></is></c><c><v>1.5</v></c><c t="b"><v>1</v></c></row>
<row r="3" s="2" customFormat="1" ht="20" customHeight="1"><c r="B3" s="1"/><c t="e"><v>#N/A</v></c></row>
<row/>
</sheetData><autoFilter ref="A1:C3"/><mergeCells><mergeCell ref="A5:C5"/></mergeCells></worksheet>"#;
        let (rows, meta) = scan_all(xml);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].r, 1);
        assert_eq!(rows[0].cells[0].value, Value::Text("a".into()));
        assert_eq!(rows[0].cells[1].value, Value::Number(1.5));
        assert_eq!(rows[0].cells[2].value, Value::Bool(true));
        assert_eq!(rows[0].cells[2].col, 2);
        assert_eq!(rows[1].r, 3);
        assert_eq!(rows[1].style, Some(2));
        assert_eq!(rows[1].height.as_deref(), Some("20"));
        assert_eq!(rows[1].cells[0].col, 1);
        assert_eq!(rows[1].cells[0].style, Some(1));
        assert!(!rows[1].cells[0].is_occupied());
        assert_eq!(rows[1].cells[1].col, 2);
        assert_eq!(rows[1].cells[1].value, Value::Error("#N/A".into()));
        assert_eq!(rows[2].r, 4);
        assert_eq!(meta.dimension.unwrap().to_string(), "A1:C3");
        assert_eq!(meta.auto_filter.unwrap().to_string(), "A1:C3");
        assert_eq!(meta.merges.len(), 1);
        assert_eq!(meta.column_style(0), None);
        assert_eq!(meta.column_style(1), Some(4));
        assert_eq!(meta.column_style(2), Some(4));
        assert_eq!(meta.column_style(3), None);
        assert_eq!(meta.namespace, Some(Ns::Main));
    }

    #[test]
    fn shared_formulas_resolve() {
        let xml = r#"<x:worksheet xmlns:x="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><x:sheetData>
<x:row r="2"><x:c r="C2"><x:f t="shared" ref="C2:D4" si="0">A2*B$1</x:f><x:v>1</x:v></x:c></x:row>
<x:row r="4"><x:c r="D4"><x:f t="shared" si="0"/><x:v>2</x:v></x:c></x:row>
</x:sheetData></x:worksheet>"#;
        let (rows, meta) = scan_all(xml);
        let follower = rows[1].cells[0].formula.as_ref().unwrap();
        assert_eq!(follower.text, FormulaText::Shared(0));
        assert_eq!(meta.formula_text(follower, 3, 4).unwrap(), "B4*C$1");
        assert!(meta.has_formulas);
    }

    #[test]
    fn rejects_disorder() {
        for xml in [
            r#"<worksheet><sheetData><row r="2"/><row r="1"/></sheetData></worksheet>"#,
            r#"<worksheet><sheetData><row r="1"><c r="B1"/><c r="A1"/></row></sheetData></worksheet>"#,
            r#"<worksheet><sheetData><row r="1048577"/></sheetData></worksheet>"#,
            r#"<worksheet><sheetData><row r="1"><c r="XFE1"/></row></sheetData></worksheet>"#,
            r#"<worksheet><sheetData><row r="1"><c><v>abc</v></c></row></sheetData></worksheet>"#,
            r#"<worksheet><sheetData><row r="1"><c t="s"><v>0</v></c></row></sheetData></worksheet>"#,
        ] {
            let result = scan(&mut xml.as_bytes(), None, |_| Ok(()));
            assert!(matches!(result, Err(Error::Malformed(_))), "{xml}");
        }
    }
}
