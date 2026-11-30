//! The public entry point.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::append;
use crate::book::BookInfo;
use crate::create;
use crate::error::Error;
use crate::inspect::Snapshot;
use crate::model::{Appended, Cell, ColumnKind, Sheet, Table};
use crate::package::Package;

/// An XLSX workbook on disk.
///
/// `Workbook` holds the path and the sheet list read when it was opened.
/// Every other operation reads the file afresh, so results always reflect
/// what is on disk — the user may edit the workbook between calls.
#[derive(Debug)]
pub struct Workbook {
    path: PathBuf,
    sheets: Vec<Sheet>,
    default_sheet: OnceLock<Option<usize>>,
}

impl Workbook {
    /// Opens an existing workbook and reads its sheet list.
    ///
    /// # Errors
    ///
    /// [`Error::NotXlsx`] (with a hint naming the actual format) for legacy
    /// `.xls`, `OpenDocument`, Numbers, CSV and other files;
    /// [`Error::Encrypted`] for password-protected workbooks; I/O errors;
    /// [`Error::Malformed`] or [`Error::TooLarge`] for damaged or hostile
    /// packages.
    pub fn open(path: &Path) -> Result<Workbook, Error> {
        let mut package = Package::open(path)?;
        let sheets = BookInfo::read(&mut package)?
            .sheets
            .iter()
            .map(|s| Sheet { name: s.name.clone(), visible: s.visible })
            .collect();
        Ok(Workbook { path: path.to_path_buf(), sheets, default_sheet: OnceLock::new() })
    }

    /// Creates a new workbook with one sheet holding `headers` in a bold,
    /// frozen first row, then opens it. Every column is of kind
    /// [`ColumnKind::Any`]; see [`Workbook::create_typed`].
    ///
    /// # Errors
    ///
    /// [`Error::AlreadyExists`] if `path` exists; [`Error::InvalidSheetName`]
    /// or [`Error::InvalidHeaders`] for unusable input; I/O errors.
    pub fn create(path: &Path, sheet_name: &str, headers: &[&str]) -> Result<Workbook, Error> {
        let columns: Vec<(&str, ColumnKind)> =
            headers.iter().map(|h| (*h, ColumnKind::Any)).collect();
        Workbook::create_typed(path, sheet_name, &columns)
    }

    /// Creates a new workbook like [`Workbook::create`], giving each column
    /// a default cell format for its kind so that [`Workbook::table`]
    /// reports the kinds before any data exists and appended values look
    /// right: [`ColumnKind::Date`] → short date, [`ColumnKind::Number`] →
    /// `#,##0.00`, [`ColumnKind::Text`] → text (`@`, so values such as
    /// `007` typed later stay text), [`ColumnKind::Boolean`] and
    /// [`ColumnKind::Any`] → General.
    ///
    /// A boolean column has no format of its own, so it is reported as
    /// [`ColumnKind::Any`] until it holds values.
    ///
    /// # Errors
    ///
    /// As [`Workbook::create`]; [`Error::InvalidHeaders`] for a
    /// [`ColumnKind::Computed`] column (it would need a formula).
    pub fn create_typed(
        path: &Path,
        sheet_name: &str,
        columns: &[(&str, ColumnKind)],
    ) -> Result<Workbook, Error> {
        create::create(path, sheet_name, columns)?;
        Workbook::open(path)
    }

    /// The workbook's location.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The worksheets in workbook order (chartsheets, dialog sheets and
    /// macro sheets are not listed).
    pub fn sheets(&self) -> &[Sheet] {
        &self.sheets
    }

    /// The sheet to use when the user has not chosen one: the first visible
    /// sheet on which [`Workbook::table`] succeeds, else the first visible
    /// sheet. Computed once per `Workbook`.
    pub fn default_sheet(&self) -> Option<&str> {
        let index = *self.default_sheet.get_or_init(|| {
            let visible = || self.sheets.iter().enumerate().filter(|(_, s)| s.visible);
            visible()
                .find(|(_, s)| self.table(&s.name).is_ok())
                .or_else(|| visible().next())
                .map(|(i, _)| i)
        });
        index.and_then(|i| self.sheets.get(i)).map(|s| s.name.as_str())
    }

    /// Detects where and how records are stored on `sheet`: header row,
    /// columns with their kinds and sample values, the number of records
    /// and the row the next record goes to. See the crate documentation for
    /// the detection rules.
    ///
    /// # Errors
    ///
    /// [`Error::SheetNotFound`], [`Error::EmptySheet`],
    /// [`Error::NoHeaderRow`], and the errors of [`Workbook::open`].
    pub fn table(&self, sheet: &str) -> Result<Table, Error> {
        Snapshot::open(&self.path)?.detect(sheet).map(|d| d.table)
    }

    /// Appends `rows` (one [`Cell`] per table column, in column order) below
    /// the table's data, atomically and losslessly.
    ///
    /// The file is re-read and the table re-detected first; the rows go to
    /// the *current* next row. New cells inherit the formatting of the last
    /// data row, computed columns get their formula filled down (the
    /// entries given for them are ignored), and an Excel table grows to
    /// include the rows. Every part of the package that does not need to
    /// change is copied byte for byte.
    ///
    /// A value whose type differs from its column's kind is written as its
    /// own type; converting is the caller's job.
    ///
    /// # Errors
    ///
    /// * [`Error::ShapeMismatch`] — a row does not have one entry per column;
    /// * [`Error::InvalidValue`] — a non-finite number, text over 32,767
    ///   characters, a date before the workbook's epoch;
    /// * [`Error::Busy`] — the workbook is open in Excel or `LibreOffice`;
    /// * [`Error::ReadOnly`] — the file or folder is not writable;
    /// * [`Error::LayoutChanged`] — the sheet no longer matches `table`;
    /// * [`Error::TrailingContent`] — content below the data is in the way
    ///   (see [`Table::blocked_by`]);
    /// * [`Error::NotEnoughRoom`] — fewer rows fit above content below an
    ///   Excel table than were given;
    /// * [`Error::TotalsRowReferenced`] — the table's totals row would have
    ///   to move, but something in the workbook refers to it;
    /// * [`Error::SheetFull`] — the rows would pass row 1,048,576;
    /// * [`Error::Unsupported`] — strict Open XML workbooks;
    /// * the errors of [`Workbook::open`].
    ///
    /// Appends to the same file are serialised, within this process and
    /// across processes using this crate; a change made by another program
    /// while an append is in flight is detected before the file is
    /// replaced, and the append is redone on top of it. A symbolic link is
    /// followed and its target updated; other hard links to the file keep
    /// the old content (an atomic replace creates a new file).
    ///
    /// On any error the file on disk is unchanged.
    pub fn append(&self, table: &Table, rows: &[Vec<Cell>]) -> Result<Appended, Error> {
        append::append(&self.path, table, rows, || Ok(()))
    }

    /// Writes `headers` into the first row of a completely empty sheet and
    /// returns the resulting table. Every column is of kind
    /// [`ColumnKind::Any`]; see [`Workbook::write_typed_headers`].
    ///
    /// # Errors
    ///
    /// [`Error::SheetNotEmpty`] if the sheet has any content,
    /// [`Error::InvalidHeaders`], and the errors of [`Workbook::append`].
    pub fn write_headers(&self, sheet: &str, headers: &[&str]) -> Result<Table, Error> {
        let columns: Vec<(&str, ColumnKind)> =
            headers.iter().map(|h| (*h, ColumnKind::Any)).collect();
        self.write_typed_headers(sheet, &columns)
    }

    /// Writes header cells like [`Workbook::write_headers`] and gives each
    /// typed column a default cell format through the sheet's column
    /// settings, as [`Workbook::create_typed`] does (cell styles are reused
    /// from the style sheet when an identical one exists).
    ///
    /// # Errors
    ///
    /// As [`Workbook::write_headers`]; [`Error::InvalidHeaders`] for a
    /// [`ColumnKind::Computed`] column.
    pub fn write_typed_headers(
        &self,
        sheet: &str,
        columns: &[(&str, ColumnKind)],
    ) -> Result<Table, Error> {
        let headers: Vec<&str> = columns.iter().map(|(h, _)| *h).collect();
        create::validate_headers(&headers)?;
        append::write_headers(&self.path, sheet, columns)?;
        self.table(sheet)
    }
}
