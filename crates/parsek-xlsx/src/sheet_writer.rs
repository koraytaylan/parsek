//! Streaming worksheet rewriter: merges new rows into `<sheetData>`.
//!
//! The part is parsed once; every byte of every event that is not edited is
//! copied verbatim (via [`Tee`]). Edits are limited to:
//!
//! * the new `<row>` elements, inserted in row order — before the first
//!   existing row below them or before `</sheetData>` (a self-closing
//!   `<sheetData/>` is expanded);
//! * existing rows the new rows land on (pre-formatted empty rows, or rows
//!   holding cells outside the table's columns): their unoccupied cells in
//!   table columns are replaced, everything else is kept, and `spans` (an
//!   optional optimisation hint that could become wrong) is dropped;
//! * an Excel table's totals row, moved down below the new rows (its `r`
//!   attributes, and the `ref` of array formulas in it, are renumbered);
//! * `r` attributes added to rows after the insertion point that relied on
//!   implicit numbering;
//! * the `ref` of `<dimension>` and of a sheet-level `<autoFilter>`.
//!
//! Anything that would require overwriting an occupied cell aborts with
//! [`Error::TrailingContent`]; nothing is ever silently replaced.

use std::fmt::Write as _;
use std::io::{BufRead, Write};

use quick_xml::events::Event;

use crate::cellref::{CellRef, MAX_ROWS, Range};
use crate::error::Error;
use crate::sheet::{Cell, CellStart, SheetMeta, read_cell};
use crate::sst::SharedStrings;
use crate::xml::{StartTag, Tee, XmlReader, encode_xstring, escape_text, prefix_of};

/// A row to insert.
#[derive(Clone, Debug)]
pub(crate) struct NewRow {
    pub(crate) r: u32,
    /// Sorted by column.
    pub(crate) cells: Vec<NewCell>,
}

/// A cell to write.
#[derive(Clone, Debug)]
pub(crate) struct NewCell {
    pub(crate) col: u32,
    pub(crate) style: Option<u32>,
    pub(crate) body: Body,
}

/// A cell's content.
#[derive(Clone, Debug)]
pub(crate) enum Body {
    /// A styled empty cell (unstyled empty cells are not written at all).
    Empty,
    Number(f64),
    Bool(bool),
    Text(String),
    Formula {
        text: String,
        array: bool,
        cell_metadata: Option<String>,
    },
}

/// Everything the rewriter changes in one worksheet.
#[derive(Clone, Debug)]
pub(crate) struct SheetEdit {
    /// Rows to insert, ascending and distinct.
    pub(crate) rows: Vec<NewRow>,
    /// Row attributes for new rows (`s`/`customFormat`, `ht`/`customHeight`).
    pub(crate) row_attributes: Vec<(&'static str, String)>,
    /// Columns the new cells may claim in existing rows; `true` marks
    /// computed columns, whose existing formulas are kept.
    pub(crate) columns: Vec<(u32, bool)>,
    /// New `<dimension ref>`.
    pub(crate) dimension: Option<Range>,
    /// New sheet-level `<autoFilter ref>`.
    pub(crate) auto_filter: Option<Range>,
    /// An Excel table totals row whose cells move down.
    pub(crate) move_totals: Option<TotalsMove>,
    /// Default styles to give columns through `<cols>`.
    pub(crate) column_styles: Vec<ColumnStyleEdit>,
}

/// A column's default style (and width, if the column has no `<col>`
/// entry yet).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ColumnStyleEdit {
    /// 0-based column.
    pub(crate) col: u32,
    pub(crate) style: u32,
    pub(crate) width: f64,
}

/// Moving the cells of a table's totals row that lie in the table's
/// columns; cells outside them stay where they are, as when Excel grows a
/// table.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TotalsMove {
    pub(crate) from: u32,
    pub(crate) to: u32,
    pub(crate) span: (u32, u32),
}

/// A column new cells may claim, and whether it is computed.
type Claim = (u32, bool);

/// Row attributes that carry formatting; replaced when a totals row
/// becomes a data row.
const FORMAT_ATTRIBUTES: [&str; 4] = ["s", "customFormat", "ht", "customHeight"];

/// The totals cells lifted out of their row, waiting for their new row.
struct Held {
    tag: StartTag,
    cells: Vec<(u32, String)>,
}

/// The rewriter's position inside `<sheetData>`.
struct State<'e> {
    edit: &'e SheetEdit,
    strings: Option<&'e SharedStrings>,
    prefix: String,
    next_new: usize,
    last_row: u32,
    held: Option<Held>,
    totals_placed: bool,
}

/// Streams the worksheet from `source` to `out` applying `edit`. `strings`
/// resolves shared strings so occupancy is judged exactly as the reader
/// judges it.
#[allow(clippy::too_many_lines, reason = "one event dispatch over the worksheet")]
pub(crate) fn rewrite_sheet(
    source: &mut dyn BufRead,
    out: &mut dyn Write,
    edit: &SheetEdit,
    strings: Option<&SharedStrings>,
) -> Result<(), Error> {
    let mut reader = XmlReader::new(Tee::new(source));
    let mut state = State {
        edit,
        strings,
        prefix: String::new(),
        next_new: 0,
        last_row: 0,
        held: None,
        totals_placed: edit.move_totals.is_none(),
    };
    let mut in_sheet_data = false;
    let mut cols_done = false;
    let mut checker = PositionCheck::default();
    let mut text = String::new();
    loop {
        let (ns, level, event) = reader.next()?;
        let eof = matches!(event, Event::Eof);
        let mut insert_cols = false;
        let action = match &event {
            Event::Start(e) | Event::Empty(e) if ns.is_sheet() => {
                let empty = matches!(event, Event::Empty(_));
                match (e.local_name().as_ref(), level) {
                    ("dimension", 2) => Action::SetRef(edit.dimension),
                    ("autoFilter", 2) => Action::SetRef(edit.auto_filter),
                    ("cols", 2) if !edit.column_styles.is_empty() => {
                        cols_done = true;
                        Action::Cols { empty, prefix: prefix_of(e) }
                    }
                    ("sheetData", 2) => {
                        state.prefix = prefix_of(e);
                        if !cols_done && !edit.column_styles.is_empty() {
                            cols_done = true;
                            insert_cols = true;
                        }
                        if empty { Action::ExpandSheetData } else { Action::EnterSheetData }
                    }
                    ("row", 3) if in_sheet_data => Action::Row { empty },
                    _ => Action::Copy,
                }
            }
            Event::End(e)
                if ns.is_sheet() && level == 2 && e.local_name().as_ref() == "sheetData" =>
            {
                Action::LeaveSheetData
            }
            _ => Action::Copy,
        };
        checker.check(&mut reader)?;
        if matches!(action, Action::Copy | Action::SetRef(None)) {
            // The hot path: pass the event's bytes through untouched.
            let tee = reader.source_mut();
            out.write_all(tee.take()).map_err(|e| Error::io("writing the workbook", e))?;
            tee.clear();
            if eof {
                break;
            }
            continue;
        }
        let bytes = captured_text(reader.source_mut())?;
        text.clear();
        if insert_cols {
            write_cols(&state.prefix, Vec::new(), &edit.column_styles, &mut text);
        }
        match action {
            Action::Copy | Action::SetRef(None) => {}
            Action::Cols { empty, prefix } => {
                let existing =
                    if empty { Vec::new() } else { capture_cols(&mut reader, &mut checker)? };
                write_cols(&prefix, existing, &edit.column_styles, &mut text);
            }
            Action::SetRef(Some(range)) => {
                let mut tag = StartTag::new(&bytes);
                tag.set("ref", &range.to_string());
                text.push_str(tag.as_str());
            }
            Action::EnterSheetData => {
                in_sheet_data = true;
                text.push_str(&bytes);
            }
            Action::ExpandSheetData => {
                let mut tag = StartTag::new(&bytes);
                tag.open();
                text.push_str(tag.as_str());
                state.flush_before(u32::MAX, &mut text);
                let _ = write!(text, "</{}sheetData>", state.prefix);
            }
            Action::LeaveSheetData => {
                in_sheet_data = false;
                state.flush_before(u32::MAX, &mut text);
                text.push_str(&bytes);
            }
            Action::Row { empty } => {
                state.row(&mut reader, &mut checker, StartTag::new(&bytes), empty, &mut text)?;
            }
        }
        out.write_all(text.as_bytes()).map_err(|e| Error::io("writing the workbook", e))?;
        if eof {
            break;
        }
    }
    if state.next_new < edit.rows.len() || !state.totals_placed {
        return Err(Error::malformed("the worksheet has no cell data section"));
    }
    Ok(())
}

/// Takes the bytes of the last event(s) as text.
fn captured_text<R: BufRead>(tee: &mut Tee<R>) -> Result<String, Error> {
    let text = std::str::from_utf8(tee.take())
        .map_err(|_| Error::malformed("a worksheet is not valid UTF-8"))?
        .to_owned();
    tee.clear();
    Ok(text)
}

enum Action {
    Copy,
    Cols { empty: bool, prefix: String },
    SetRef(Option<Range>),
    EnterSheetData,
    ExpandSheetData,
    LeaveSheetData,
    Row { empty: bool },
}

/// Reads the `<col>` entries of a `<cols>` element whose start tag was just
/// read, through its end tag; each as a self-closing tag.
fn capture_cols<R: BufRead>(
    reader: &mut XmlReader<Tee<R>>,
    checker: &mut PositionCheck,
) -> Result<Vec<StartTag>, Error> {
    let mut cols = Vec::new();
    loop {
        let (ns, level, event) = reader.next()?;
        let (is_col, end) = match &event {
            Event::Start(e) | Event::Empty(e) => {
                (ns.is_sheet() && level == 3 && e.local_name().as_ref() == "col", false)
            }
            Event::End(_) => (false, level == 2),
            Event::Eof => return Err(Error::malformed("unexpected end of a worksheet")),
            _ => (false, false),
        };
        checker.check(reader)?;
        let bytes = captured_text(reader.source_mut())?;
        if is_col {
            let mut tag = StartTag::new(&bytes);
            tag.close();
            cols.push(tag);
        }
        if end {
            return Ok(cols);
        }
    }
}

/// Writes a `<cols>` element: the `existing` entries, split where needed so
/// each styled column gets its own entry with its style (keeping the width
/// and other attributes it had), plus new entries for styled columns not
/// covered before.
fn write_cols(prefix: &str, existing: Vec<StartTag>, styles: &[ColumnStyleEdit], out: &mut String) {
    // (min, max, tag), 1-based inclusive.
    let mut entries: Vec<(u32, u32, StartTag)> = existing
        .into_iter()
        .filter_map(|tag| {
            let first = tag.get("min")?.parse().ok()?;
            let last = tag.get("max")?.parse().ok()?;
            Some((first, last, tag))
        })
        .collect();
    for edit in styles {
        let n = edit.col + 1;
        let piece = |tag: &StartTag, min: u32, max: u32| {
            let mut tag = tag.clone();
            tag.set("min", &min.to_string());
            tag.set("max", &max.to_string());
            tag
        };
        if let Some(i) = entries.iter().position(|(low, high, _)| (*low..=*high).contains(&n)) {
            let (low, high, tag) = entries.remove(i);
            let mut own = piece(&tag, n, n);
            own.set("style", &edit.style.to_string());
            if n < high {
                entries.push((n + 1, high, piece(&tag, n + 1, high)));
            }
            entries.push((n, n, own));
            if low < n {
                entries.push((low, n - 1, piece(&tag, low, n - 1)));
            }
        } else {
            let tag = StartTag::new(&format!(
                r#"<{prefix}col min="{n}" max="{n}" width="{}" style="{}" customWidth="1"/>"#,
                edit.width, edit.style
            ));
            entries.push((n, n, tag));
        }
    }
    entries.sort_by_key(|(min, ..)| *min);
    let _ = write!(out, "<{prefix}cols>");
    for (.., tag) in entries {
        out.push_str(tag.as_str());
    }
    let _ = write!(out, "</{prefix}cols>");
}

/// Cross-checks the bytes captured by the [`Tee`] against the parser's
/// position, so a disagreement can never produce a corrupt part.
#[derive(Default)]
struct PositionCheck {
    offset: Option<u64>,
}

impl PositionCheck {
    fn check<R: BufRead>(&mut self, reader: &mut XmlReader<Tee<R>>) -> Result<(), Error> {
        let consumed = reader.source_mut().total();
        let position = reader.position();
        let offset = *self.offset.get_or_insert(consumed.wrapping_sub(position));
        if consumed.wrapping_sub(position) != offset || offset > 3 {
            return Err(Error::malformed("the worksheet could not be copied faithfully"));
        }
        Ok(())
    }
}

impl State<'_> {
    /// The row the moved totals cells go to, while they are still pending.
    fn pending_totals(&self) -> Option<u32> {
        if self.totals_placed { None } else { self.edit.move_totals.map(|m| m.to) }
    }

    /// Emits pending new rows (and the moved totals cells) numbered below
    /// `limit`.
    fn flush_before(&mut self, limit: u32, out: &mut String) {
        loop {
            let new = self.edit.rows.get(self.next_new).filter(|r| r.r < limit);
            let totals = self.pending_totals().filter(|&to| to < limit);
            match (new, totals) {
                (Some(row), t) if t.is_none_or(|t| row.r < t) => {
                    render_row(&self.prefix, row, &self.edit.row_attributes, out);
                    self.next_new += 1;
                }
                (_, Some(_)) => {
                    if let Some(held) = self.held.take() {
                        let mut tag = held.tag;
                        tag.open();
                        out.push_str(tag.as_str());
                        for (_, cell) in held.cells {
                            out.push_str(&cell);
                        }
                        let _ = write!(out, "</{}row>", self.prefix);
                    }
                    self.totals_placed = true;
                }
                _ => return,
            }
        }
    }

    /// Handles a `<row>` whose start tag (`tag`) was just read.
    fn row<R: BufRead>(
        &mut self,
        reader: &mut XmlReader<Tee<R>>,
        checker: &mut PositionCheck,
        mut tag: StartTag,
        empty: bool,
        out: &mut String,
    ) -> Result<(), Error> {
        let r = match tag.get("r") {
            Some(r) => r.parse::<u32>().map_err(|_| Error::malformed("invalid row number"))?,
            None => self.last_row + 1,
        };
        if r <= self.last_row || r > MAX_ROWS {
            return Err(Error::malformed(format!("row {r} is out of order or out of range")));
        }
        self.last_row = r;
        let inserting = self.edit.rows.first().is_some_and(|first| r >= first.r);
        self.flush_before(r, out);
        let new = self.edit.rows.get(self.next_new).filter(|n| n.r == r);
        let moving_from = self.edit.move_totals.filter(|m| m.from == r);
        let moving_to = self.pending_totals().filter(|&to| to == r);
        if new.is_none() && moving_from.is_none() && moving_to.is_none() {
            if inserting && tag.get("r").is_none() {
                tag.set("r", &r.to_string());
            }
            out.push_str(tag.as_str());
            return Ok(());
        }
        let mut existing =
            if empty { Vec::new() } else { capture_row(reader, checker, r, self.strings)? };
        let other = existing.iter().position(|c| c.cell.is_none()).map(|i| existing.remove(i));
        if let Some(totals) = moving_from {
            // Lift the totals cells in the table's columns out of this row.
            let (moved, kept): (Vec<Captured>, Vec<Captured>) = existing
                .into_iter()
                .partition(|c| (totals.span.0..=totals.span.1).contains(&c.col));
            existing = kept;
            let mut held_tag = tag.clone();
            held_tag.remove("spans");
            held_tag.set("r", &totals.to.to_string());
            let cells = moved
                .into_iter()
                .map(|c| Ok((c.col, c.moved(totals.to - totals.from, &self.prefix)?)))
                .collect::<Result<_, Error>>()?;
            self.held = Some(Held { tag: held_tag, cells });
            for attribute in FORMAT_ATTRIBUTES {
                tag.remove(attribute);
            }
            for (name, value) in &self.edit.row_attributes {
                tag.set(name, value);
            }
        }
        let (incoming, claimed): (Vec<(u32, String)>, &[Claim]) = if let Some(new) = new {
            self.next_new += 1;
            let cells = new
                .cells
                .iter()
                .map(|c| {
                    let mut xml = String::new();
                    render_cell(&self.prefix, c, r, &mut xml);
                    (c.col, xml)
                })
                .collect();
            (cells, &self.edit.columns)
        } else if moving_to.is_some() {
            self.totals_placed = true;
            let held = self.held.take().map(|h| h.cells).unwrap_or_default();
            (held, &[])
        } else {
            (Vec::new(), &[])
        };
        let incoming_columns: Vec<(u32, bool)> = if claimed.is_empty() {
            incoming.iter().map(|(col, _)| (*col, false)).collect()
        } else {
            claimed.to_vec()
        };
        tag.remove("spans");
        tag.set("r", &r.to_string());
        tag.open();
        out.push_str(tag.as_str());
        merge_cells(r, existing, incoming, &incoming_columns, out)?;
        if let Some(other) = other {
            out.push_str(&other.rest);
        }
        let _ = write!(out, "</{}row>", self.prefix);
        Ok(())
    }
}

/// An element of an existing row, captured verbatim: a cell (decoded with
/// the reader's own code, for the shared occupancy predicate) or, with
/// `cell == None`, all of the row's non-cell content.
struct Captured {
    col: u32,
    tag: StartTag,
    rest: String,
    cell: Option<Cell>,
}

impl Captured {
    fn occupied(&self) -> bool {
        self.cell.as_ref().is_some_and(Cell::is_occupied)
    }

    fn has_formula(&self) -> bool {
        self.cell.as_ref().is_some_and(|c| c.formula.is_some())
    }

    fn render(mut self, row: u32, out: &mut String) {
        if self.tag.get("r").is_none() {
            self.tag.set("r", &CellRef { col: self.col, row }.to_string());
        }
        out.push_str(self.tag.as_str());
        out.push_str(&self.rest);
    }

    /// The cell renumbered `offset` rows down (its `r`, and the `ref` of an
    /// array formula in it).
    fn moved(mut self, offset: u32, prefix: &str) -> Result<String, Error> {
        let row = |r: u32| r.checked_add(offset).filter(|&r| r <= MAX_ROWS).ok_or(Error::SheetFull);
        if let Some(reference) = self.tag.get("r").and_then(|r| CellRef::parse(r.as_bytes())) {
            let moved = CellRef { col: reference.col, row: row(reference.row)? };
            self.tag.set("r", &moved.to_string());
        }
        let open = format!("<{prefix}f");
        if let Some(start) = self.rest.find(&open) {
            let end = self.rest[start..].find('>').map_or(self.rest.len(), |e| start + e + 1);
            let mut formula = StartTag::new(&self.rest[start..end]);
            if let Some(range) = formula.get("ref").and_then(Range::parse) {
                let moved = Range {
                    first: CellRef { col: range.first.col, row: row(range.first.row)? },
                    last: CellRef { col: range.last.col, row: row(range.last.row)? },
                };
                formula.set("ref", &moved.to_string());
                self.rest.replace_range(start..end, formula.as_str());
            }
        }
        Ok(format!("{}{}", self.tag.as_str(), self.rest))
    }
}

/// Reads the rest of row `r`, returning its cells verbatim (each decoded
/// with the reader's code) followed by one entry holding any other content.
fn capture_row<R: BufRead>(
    reader: &mut XmlReader<Tee<R>>,
    checker: &mut PositionCheck,
    r: u32,
    strings: Option<&SharedStrings>,
) -> Result<Vec<Captured>, Error> {
    let mut cells: Vec<Captured> = Vec::new();
    let mut other = String::new();
    let mut meta = SheetMeta::default();
    loop {
        let (ns, level, event) = reader.next()?;
        let start = match &event {
            Event::Start(e) | Event::Empty(e)
                if ns.is_sheet() && level == 4 && e.local_name().as_ref() == "c" =>
            {
                let previous = cells.last().map(|c| c.col);
                Some((CellStart::parse(e, previous)?, matches!(event, Event::Empty(_))))
            }
            Event::End(_) if level == 3 => {
                checker.check(reader)?;
                reader.source_mut().clear();
                if !other.is_empty() {
                    cells.push(Captured {
                        col: u32::MAX,
                        tag: StartTag::new(""),
                        rest: other,
                        cell: None,
                    });
                }
                return Ok(cells);
            }
            Event::Eof => return Err(Error::malformed("unexpected end of a worksheet")),
            _ => None,
        };
        checker.check(reader)?;
        let bytes = captured_text(reader.source_mut())?;
        let Some((start, empty)) = start else {
            if !bytes.trim().is_empty() {
                other.push_str(&bytes);
            }
            continue;
        };
        let cell = if empty {
            start.empty_cell()
        } else {
            let cell = read_cell(reader, level, &start, r, strings, &mut meta)?;
            checker.check(reader)?;
            cell
        };
        let rest = if empty { String::new() } else { captured_text(reader.source_mut())? };
        cells.push(Captured { col: start.col, tag: StartTag::new(&bytes), rest, cell: Some(cell) });
    }
}

/// Writes the cells of existing row `r` merged with `incoming` ones
/// (sorted by column). An incoming cell replaces an existing cell in its
/// column only if that cell is free by [`Cell::is_occupied`]; an occupied
/// cell in a claimed column is an error, except an existing formula in a
/// computed column (`true`), which is kept. Cells in other columns are kept.
fn merge_cells(
    r: u32,
    existing: Vec<Captured>,
    incoming: Vec<(u32, String)>,
    claimed: &[(u32, bool)],
    out: &mut String,
) -> Result<(), Error> {
    let mut incoming = incoming.into_iter().peekable();
    let mut existing = existing.into_iter().peekable();
    loop {
        let take_new = match (incoming.peek(), existing.peek()) {
            (None, None) => return Ok(()),
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (Some(n), Some(e)) => n.0 < e.col,
        };
        if take_new {
            if let Some((_, xml)) = incoming.next() {
                out.push_str(&xml);
            }
            continue;
        }
        let Some(cell) = existing.next() else { return Ok(()) };
        let column = claimed.iter().find(|(col, _)| *col == cell.col);
        let replacement = incoming.next_if(|n| n.0 == cell.col);
        match (column, replacement) {
            (_, None) => cell.render(r, out),
            (Some(&(_, computed)), Some((_, xml))) => {
                if !cell.occupied() {
                    out.push_str(&xml);
                } else if computed && cell.has_formula() {
                    cell.render(r, out);
                } else {
                    return Err(Error::TrailingContent { row: r });
                }
            }
            (None, Some((_, xml))) => {
                if cell.occupied() {
                    return Err(Error::TrailingContent { row: r });
                }
                out.push_str(&xml);
            }
        }
    }
}

fn render_row(prefix: &str, row: &NewRow, attributes: &[(&str, String)], out: &mut String) {
    let _ = write!(out, "<{prefix}row r=\"{}\"", row.r);
    for (name, value) in attributes {
        let _ = write!(out, " {name}=\"{}\"", crate::xml::escape_attr(value));
    }
    out.push('>');
    for cell in &row.cells {
        render_cell(prefix, cell, row.r, out);
    }
    let _ = write!(out, "</{prefix}row>");
}

/// Writes one new cell.
pub(crate) fn render_cell(p: &str, cell: &NewCell, row: u32, out: &mut String) {
    let reference = CellRef { col: cell.col, row };
    let _ = write!(out, "<{p}c r=\"{reference}\"");
    if let Some(style) = cell.style {
        let _ = write!(out, " s=\"{style}\"");
    }
    match &cell.body {
        Body::Empty => out.push_str("/>"),
        Body::Number(n) => {
            let _ = write!(out, "><{p}v>{n}</{p}v></{p}c>");
        }
        Body::Bool(b) => {
            let _ = write!(out, " t=\"b\"><{p}v>{}</{p}v></{p}c>", u8::from(*b));
        }
        Body::Text(text) => {
            let encoded = encode_xstring(text);
            let space = if needs_space_preserve(&encoded) { " xml:space=\"preserve\"" } else { "" };
            let _ = write!(out, " t=\"inlineStr\"><{p}is><{p}t{space}>");
            escape_text(&encoded, out);
            let _ = write!(out, "</{p}t></{p}is></{p}c>");
        }
        Body::Formula { text, array, cell_metadata } => {
            if let Some(cm) = cell_metadata {
                let _ = write!(out, " cm=\"{}\"", crate::xml::escape_attr(cm));
            }
            let _ = write!(out, "><{p}f");
            if *array {
                let _ = write!(out, " t=\"array\" ref=\"{reference}\"");
            }
            out.push('>');
            escape_text(text, out);
            let _ = write!(out, "</{p}f></{p}c>");
        }
    }
}

fn needs_space_preserve(text: &str) -> bool {
    text.starts_with(char::is_whitespace)
        || text.ends_with(char::is_whitespace)
        || text.contains(['\n', '\t'])
        || text.contains("  ")
}
