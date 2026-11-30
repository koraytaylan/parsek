//! Public data types describing sheets, detected tables and cell values.

use crate::cellref::column_letter;
use crate::date::Date;

/// A worksheet of a workbook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sheet {
    /// The sheet's name as shown on its tab.
    pub name: String,
    /// `false` for hidden and "very hidden" sheets.
    pub visible: bool,
}

/// The kind of data a column holds, inferred from the sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColumnKind {
    /// Text.
    Text,
    /// Numbers (amounts, quantities, percentages, …).
    Number,
    /// Calendar dates (numbers displayed through a date format).
    Date,
    /// `TRUE`/`FALSE`.
    Boolean,
    /// Nothing to infer from: no data and no formatting.
    Any,
    /// Filled by a formula; appends replicate the formula.
    Computed,
}

/// One column of a detected [`Table`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    /// 0-based sheet column (`0` is column `A`).
    pub index: u32,
    /// Header text, trimmed, with runs of whitespace collapsed to a space.
    pub header: String,
    /// Inferred kind of the column's values.
    pub kind: ColumnKind,
    /// Up to five distinct recent values in canonical text form (ISO dates,
    /// shortest round-trip numbers, `TRUE`/`FALSE`, text cut to 80
    /// characters), most recent first.
    pub samples: Vec<String>,
}

impl Column {
    /// The column's letters, e.g. `"C"` or `"AB"`.
    pub fn letter(&self) -> String {
        column_letter(self.index)
    }
}

/// Where and how records are stored on a sheet.
///
/// Obtained from [`Workbook::table`](crate::Workbook::table) and passed back
/// to [`Workbook::append`](crate::Workbook::append), which checks that the
/// sheet still has this layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    /// The worksheet name.
    pub sheet: String,
    /// 1-based row number of the header row.
    pub header_row: u32,
    /// The columns, in sheet order. Header cells left empty inside the
    /// header range are not columns.
    pub columns: Vec<Column>,
    /// Number of non-blank data rows.
    pub records: u32,
    /// 1-based row number the next appended row lands on.
    pub next_row: u32,
    /// The row of content that leaves no room for even one new row — a
    /// free-form totals row or footer, a note below the data, content
    /// directly below an Excel table — if any; appends then fail with
    /// [`Error::TrailingContent`](crate::Error::TrailingContent). `None`
    /// guarantees that appending to the unchanged file does not fail with
    /// that error. When content further below an Excel table limits how
    /// many rows fit, larger appends fail with
    /// [`Error::NotEnoughRoom`](crate::Error::NotEnoughRoom) instead. An
    /// Excel table's own totals row is not reported here: appends move it
    /// down.
    pub blocked_by: Option<u32>,
}

/// A value to write into a cell.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    /// No value (the cell keeps the column's formatting).
    Empty,
    /// Text, stored as an inline string.
    Text(String),
    /// A finite number.
    Number(f64),
    /// A calendar date, stored as a serial number with a date format.
    Date(Date),
    /// `TRUE` or `FALSE`.
    Bool(bool),
}

/// Where appended rows ended up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Appended {
    /// 1-based row number of the first appended row.
    pub first_row: u32,
    /// Number of rows appended.
    pub rows: u32,
}
