//! The blocking steps a document goes through, as plain functions.
//!
//! The [`Service`](crate::Service) is a scheduler around these steps; the
//! command-line tool calls them directly, and the tests exercise both, so every
//! front end runs exactly the same code:
//!
//! 1. [`read`] — the PDF's layout text and its [`Fingerprint`];
//! 2. [`open_target`] (or [`choose_sheet`] + [`usable_table`]) — the workbook
//!    table rows go to, re-detected from disk;
//! 3. [`extract`] — the table's columns as the [`Schema`], any
//!    [`Generator`] as the model, rows in canonical text form;
//! 4. [`to_cells`] — reviewed text rows back to typed cells, with every
//!    problem reported as a [`CellIssue`];
//! 5. [`append`] — the cells into the workbook, and [`Ledger::record`] to
//!    remember the document for duplicate detection.
//!
//! [`LlamaGenerator`] adapts a local llama.cpp model to [`Generator`].
//!
//! All functions block; long ones take a cancellation flag.

use std::fmt;
use std::fs::File;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use parsek_extract::{
    Document, Field, Free, GenerateRequest, Generated, Generator, GeneratorError, Kind, Picked,
    Schema, Stepper, Value,
};
use parsek_xlsx::{Cell, Column, Table, Workbook};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::api::{AppendSummary, CellIssue, ColumnKind, ColumnView, Granularity, TableView};
use crate::persist;

/// Why a pipeline step failed. The `Display` text is user-presentable.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The PDF could not be read.
    Pdf(parsek_pdf::Error),
    /// The workbook could not be inspected or written.
    Workbook(parsek_xlsx::Error),
    /// The workbook has no visible worksheet.
    NoWorksheet,
    /// The model could not be loaded.
    Model(parsek_llm::Error),
    /// Extraction failed.
    Extract(parsek_extract::Error),
    /// The cancellation flag was set.
    Cancelled,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // The contract has no password prompt (yet): say what to do instead.
            Self::Pdf(parsek_pdf::Error::Encrypted) => f.write_str(
                "This PDF is protected by a password. Save a copy without the password and add \
                 that file instead.",
            ),
            Self::Pdf(error) => error.fmt(f),
            Self::Workbook(error) => error.fmt(f),
            Self::NoWorksheet => f.write_str("The workbook has no visible worksheet."),
            Self::Model(error) => write!(f, "The model could not be loaded. {error}"),
            Self::Extract(error) => error.fmt(f),
            Self::Cancelled => f.write_str("Cancelled."),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Pdf(error) => Some(error),
            Self::Workbook(error) => Some(error),
            Self::Model(error) => Some(error),
            Self::Extract(error) => Some(error),
            Self::NoWorksheet | Self::Cancelled => None,
        }
    }
}

impl From<parsek_pdf::Error> for Error {
    fn from(error: parsek_pdf::Error) -> Self {
        match error {
            parsek_pdf::Error::Cancelled => Self::Cancelled,
            other => Self::Pdf(other),
        }
    }
}

impl From<parsek_xlsx::Error> for Error {
    fn from(error: parsek_xlsx::Error) -> Self {
        Self::Workbook(error)
    }
}

impl From<parsek_extract::Error> for Error {
    fn from(error: parsek_extract::Error) -> Self {
        match error {
            parsek_extract::Error::Cancelled
            | parsek_extract::Error::Generator(GeneratorError::Cancelled) => Self::Cancelled,
            other => Self::Extract(other),
        }
    }
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// SHA-256 of a document's bytes: identifies the same document under any name.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    /// The fingerprint of `bytes`.
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    /// Parses 64 hexadecimal digits.
    fn from_hex(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() != 64 {
            return None;
        }
        let mut out = [0u8; 32];
        for (byte, pair) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
            let pair = std::str::from_utf8(pair.as_slice()).ok()?;
            *byte = u8::from_str_radix(pair, 16).ok()?;
        }
        Some(Self(out))
    }
}

impl fmt::Display for Fingerprint {
    /// Lowercase hexadecimal.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fingerprint({self})")
    }
}

/// A document, read.
#[derive(Clone, Debug)]
pub struct Source {
    /// The file name, shown to the model and used for "source file" columns.
    pub name: String,
    /// The layout text of each page.
    pub pages: Vec<String>,
    /// The fingerprint of the file's bytes.
    pub fingerprint: Fingerprint,
}

impl Source {
    /// The text of all pages as the model sees it, pages separated by a line
    /// holding a form feed.
    pub fn text(&self) -> String {
        self.pages.join("\n\u{000C}\n")
    }
}

/// Reads the PDF at `path`: its bytes are fingerprinted and turned into
/// layout text with [`parsek_pdf`]'s default limits.
///
/// # Errors
///
/// [`Error::Pdf`] when the file cannot be read or is not a usable PDF
/// (encrypted, scanned, damaged, too large); [`Error::Cancelled`].
pub fn read(path: &Path, cancel: &AtomicBool) -> Result<Source, Error> {
    let options = parsek_pdf::Options::default();
    let io_error = |source| parsek_pdf::Error::Io { path: path.to_path_buf(), source };
    let file = File::open(path).map_err(io_error)?;
    let size = file.metadata().map_err(io_error)?.len();
    if size > options.max_bytes {
        return Err(parsek_pdf::Error::TooLarge { size, limit: options.max_bytes }.into());
    }
    let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
    file.take(options.max_bytes.saturating_add(1)).read_to_end(&mut bytes).map_err(io_error)?;
    let read = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if read > options.max_bytes {
        return Err(parsek_pdf::Error::TooLarge { size: read, limit: options.max_bytes }.into());
    }
    let fingerprint = Fingerprint::of(&bytes);
    let document = parsek_pdf::extract_bytes(&bytes, &options, cancel)?;
    let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    Ok(Source { name, pages: document.pages.into_iter().map(|p| p.text).collect(), fingerprint })
}

// ---------------------------------------------------------------------------
// Target
// ---------------------------------------------------------------------------

/// Column headers of a new invoice workbook, and of an empty sheet the user
/// asks to set up ([`Command::WriteDefaultHeaders`](crate::Command::WriteDefaultHeaders)).
///
/// One row per invoice: the dates, identifiers and amounts found on nearly
/// every invoice or bill, plus the source file name so every row can be
/// traced back to its document. Users rename, remove or add columns freely —
/// the headers are the extraction schema.
pub const DEFAULT_HEADERS: &[&str] = &[
    "Date",
    "Invoice No",
    "Vendor",
    "Description",
    "Net",
    "VAT",
    "Total",
    "Currency",
    "Due Date",
    "Source File",
];

/// Name of the sheet in a workbook created by [`create_workbook`].
pub const DEFAULT_SHEET: &str = "Invoices";

/// [`DEFAULT_HEADERS`] with the kind each column is formatted for.
///
/// The kinds are not a second table: each is [`parsek_extract::infer_kind`]
/// of the header, the same inference that types untyped columns
/// ([`column_kind`]), so a new template and an inferred one always agree.
pub fn default_columns() -> Vec<(&'static str, parsek_xlsx::ColumnKind)> {
    DEFAULT_HEADERS.iter().map(|h| (*h, xlsx_kind(parsek_extract::infer_kind(h)))).collect()
}

/// Creates a new workbook at `path` with one sheet holding
/// [`default_columns`], each column pre-formatted for its kind (short dates,
/// `#,##0.00` numbers, text).
///
/// # Errors
///
/// [`Error::Workbook`] with [`parsek_xlsx::Error::AlreadyExists`] when the
/// file exists, or an I/O error.
pub fn create_workbook(path: &Path) -> Result<Workbook, Error> {
    Ok(Workbook::create_typed(path, DEFAULT_SHEET, &default_columns())?)
}

/// Writes [`default_columns`] as the header row of the completely empty
/// `sheet`, formatting each column for its kind.
///
/// # Errors
///
/// [`Error::Workbook`] with [`parsek_xlsx::Error::SheetNotEmpty`] when the
/// sheet has content, and the errors of [`Workbook::write_typed_headers`].
pub fn write_default_headers(workbook: &Workbook, sheet: &str) -> Result<Table, Error> {
    Ok(workbook.write_typed_headers(sheet, &default_columns())?)
}

/// A worksheet table rows can be appended to.
#[derive(Debug)]
pub struct Target {
    /// The workbook.
    pub workbook: Workbook,
    /// The chosen worksheet.
    pub sheet: String,
    /// The detected table on that sheet.
    pub table: Table,
}

/// Opens the workbook at `path` and detects the table on `sheet` (or on the
/// sheet [`choose_sheet`] picks).
///
/// # Errors
///
/// [`Error::Workbook`] when the workbook cannot be opened or the sheet holds
/// no usable table (see [`usable_table`]); [`Error::NoWorksheet`].
pub fn open_target(path: &Path, sheet: Option<&str>) -> Result<Target, Error> {
    let workbook = Workbook::open(path)?;
    let sheet = choose_sheet(&workbook, sheet).ok_or(Error::NoWorksheet)?;
    let table = usable_table(&workbook, &sheet)?;
    Ok(Target { workbook, sheet, table })
}

/// The visible sheet named `preferred` if there is one, else the workbook's
/// [default sheet](Workbook::default_sheet); `None` when no sheet is visible.
pub fn choose_sheet(workbook: &Workbook, preferred: Option<&str>) -> Option<String> {
    preferred
        .filter(|name| workbook.sheets().iter().any(|s| s.visible && s.name == *name))
        .or_else(|| workbook.default_sheet())
        .map(str::to_owned)
}

/// Detects the table on `sheet` and checks that rows can be appended to it.
///
/// # Errors
///
/// The errors of [`Workbook::table`], and
/// [`parsek_xlsx::Error::TrailingContent`] when content below the data
/// (a free-form totals row or footer) would block every append — reported
/// now rather than after a document has been extracted.
pub fn usable_table(workbook: &Workbook, sheet: &str) -> Result<Table, parsek_xlsx::Error> {
    let table = workbook.table(sheet)?;
    match table.blocked_by {
        Some(row) => Err(parsek_xlsx::Error::TrailingContent { row }),
        None => Ok(table),
    }
}

/// The columns extraction fills: every column except computed ones, in
/// sheet order.
pub fn extractable_columns(table: &Table) -> impl Iterator<Item = &Column> {
    table.columns.iter().filter(|c| c.kind != parsek_xlsx::ColumnKind::Computed)
}

/// The front-end view of a column.
pub fn column_view(column: &Column) -> ColumnView {
    ColumnView { header: column.header.clone(), letter: column.letter(), kind: column_kind(column) }
}

/// The front-end view of a table.
pub fn table_view(table: &Table) -> TableView {
    TableView {
        columns: table.columns.iter().map(column_view).collect(),
        header_row: table.header_row,
        records: u64::from(table.records),
        next_row: table.next_row,
    }
}

/// The kind of data `column` is treated as holding — the one rule behind the
/// column views, the extraction schema and the parsing of reviewed cells.
///
/// The sheet's evidence (cell values and formats) wins. A column without any
/// ([`parsek_xlsx::ColumnKind::Any`], e.g. in a header-only template) gets the
/// kind its header implies ([`parsek_extract::infer_kind`]): `Due Date` is a
/// date, `Total` a number, `Invoice No` text; unrecognised headers stay `Any`
/// and are typed per value.
pub fn column_kind(column: &Column) -> ColumnKind {
    match column.kind {
        parsek_xlsx::ColumnKind::Text => ColumnKind::Text,
        parsek_xlsx::ColumnKind::Number => ColumnKind::Number,
        parsek_xlsx::ColumnKind::Date => ColumnKind::Date,
        parsek_xlsx::ColumnKind::Boolean => ColumnKind::Boolean,
        parsek_xlsx::ColumnKind::Computed => ColumnKind::Computed,
        parsek_xlsx::ColumnKind::Any => match parsek_extract::infer_kind(&column.header) {
            Kind::Text => ColumnKind::Text,
            Kind::Number => ColumnKind::Number,
            Kind::Date => ColumnKind::Date,
            Kind::Boolean => ColumnKind::Boolean,
            Kind::Any => ColumnKind::Any,
        },
    }
}

/// The extraction kind of an extractable column ([`column_kind`]).
fn field_kind(column: &Column) -> Kind {
    match column_kind(column) {
        ColumnKind::Text => Kind::Text,
        ColumnKind::Number => Kind::Number,
        ColumnKind::Date => Kind::Date,
        ColumnKind::Boolean => Kind::Boolean,
        ColumnKind::Any | ColumnKind::Computed => Kind::Any,
    }
}

/// The workbook format matching an extraction kind.
fn xlsx_kind(kind: Kind) -> parsek_xlsx::ColumnKind {
    match kind {
        Kind::Text => parsek_xlsx::ColumnKind::Text,
        Kind::Number => parsek_xlsx::ColumnKind::Number,
        Kind::Date => parsek_xlsx::ColumnKind::Date,
        Kind::Boolean => parsek_xlsx::ColumnKind::Boolean,
        Kind::Any => parsek_xlsx::ColumnKind::Any,
    }
}

// ---------------------------------------------------------------------------
// Extraction
// ---------------------------------------------------------------------------

/// The extraction schema of `table`: one field per [extractable
/// column](extractable_columns), the column's recent values as examples.
pub fn schema(table: &Table, granularity: Granularity) -> Schema {
    Schema {
        fields: extractable_columns(table)
            .map(|c| Field {
                name: c.header.clone(),
                kind: field_kind(c),
                examples: c.samples.clone(),
            })
            .collect(),
        granularity: match granularity {
            Granularity::Auto => parsek_extract::Granularity::Auto,
            Granularity::PerDocument => parsek_extract::Granularity::PerDocument,
            Granularity::PerLineItem => parsek_extract::Granularity::PerLineItem,
        },
    }
}

/// Extracted rows awaiting review.
#[derive(Clone, Debug, PartialEq)]
pub struct Extracted {
    /// The extractable columns the rows are aligned with.
    pub columns: Vec<Column>,
    /// One row per record, one canonical string per column
    /// ([`parsek_extract::canonical`]; `""` for no value).
    pub rows: Vec<Vec<String>>,
    /// User-presentable findings to review before appending.
    pub warnings: Vec<String>,
    /// The granularity that was used (never `Auto`).
    pub granularity: parsek_extract::Granularity,
    /// The schema the extraction was made with.
    pub schema: Schema,
    /// The extraction itself, kept so that owner-dependent columns can be
    /// recomputed without the model ([`apply_owner`]).
    pub extraction: parsek_extract::Extraction,
}

impl Extracted {
    fn from_extraction(
        columns: Vec<Column>,
        schema: Schema,
        extraction: parsek_extract::Extraction,
    ) -> Self {
        Self {
            columns,
            rows: canonical_rows(&extraction),
            warnings: extraction.warnings.iter().map(|w| w.message.clone()).collect(),
            granularity: extraction.granularity,
            schema,
            extraction,
        }
    }

    /// `true` when the owner decides some of the columns (a counterparty or
    /// direction column; see [`parsek_extract::depends_on_owner`]).
    pub fn depends_on_owner(&self) -> bool {
        parsek_extract::depends_on_owner(&self.schema)
    }
}

fn canonical_rows(extraction: &parsek_extract::Extraction) -> Vec<Vec<String>> {
    extraction
        .records
        .iter()
        .map(|r| r.values.iter().map(parsek_extract::canonical).collect())
        .collect()
}

/// Recomputes the owner-dependent columns of `extracted` (counterparty,
/// direction) and its owner warning for `owner`, without the model: the
/// model only read the issuer's and recipient's names, the columns are
/// derived from them in code ([`parsek_extract::apply_owner`]). `rows` and
/// `warnings` are rebuilt; nothing else changes.
pub fn apply_owner(extracted: &mut Extracted, owner: Option<&str>) {
    parsek_extract::apply_owner(&mut extracted.extraction, &extracted.schema, owner);
    extracted.rows = canonical_rows(&extracted.extraction);
    extracted.warnings = extracted.extraction.warnings.iter().map(|w| w.message.clone()).collect();
}

/// How to extract, beyond the table's columns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtractOptions {
    /// Row granularity policy.
    pub granularity: Granularity,
    /// Whose ledger the workbook is ([`Settings::owner`](crate::Settings::owner));
    /// `None` assumes documents are received from their issuer.
    pub owner: Option<String>,
}

impl ExtractOptions {
    fn to_extract(&self) -> parsek_extract::Options {
        parsek_extract::Options { owner: self.owner.clone(), ..parsek_extract::Options::default() }
    }
}

/// Extracts rows for `table` from `source` with `generator`, without a
/// known owner; see [`extract_with`].
///
/// # Errors
///
/// As [`extract_with`].
pub fn extract(
    source: &Source,
    table: &Table,
    granularity: Granularity,
    generator: &mut dyn Generator,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<Extracted, Error> {
    let options = ExtractOptions { granularity, owner: None };
    extract_with(source, table, &options, generator, cancel, progress)
}

/// Extracts rows for `table` from `source` with `generator`.
///
/// `progress` receives non-decreasing values in `0.0..=1.0`.
///
/// # Errors
///
/// [`Error::Extract`] (no columns, no text, document too large, model failure,
/// unusable answer, nothing found) and [`Error::Cancelled`].
pub fn extract_with(
    source: &Source,
    table: &Table,
    options: &ExtractOptions,
    generator: &mut dyn Generator,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<Extracted, Error> {
    let schema = schema(table, options.granularity);
    let document = Document { name: &source.name, pages: &source.pages };
    let extraction = parsek_extract::extract(
        &document,
        &schema,
        generator,
        &options.to_extract(),
        cancel,
        progress,
    )?;
    Ok(Extracted::from_extraction(
        extractable_columns(table).cloned().collect(),
        schema,
        extraction,
    ))
}

// ---------------------------------------------------------------------------
// Review and append
// ---------------------------------------------------------------------------

/// Excel's limit on characters in a cell.
const MAX_CELL_CHARS: usize = 32_767;

/// Converts reviewed rows (one string per [extractable
/// column](extractable_columns)) into cells for [`append`] (one per table
/// column, computed columns as placeholders).
///
/// Each string is parsed with [`parsek_extract::parse_canonical`] for its
/// column's kind, so human formats such as `31.01.2026` or `1.234,50` are
/// accepted; an empty string is an empty cell, and columns of kind `Any` take
/// the type of their value.
///
/// # Errors
///
/// Every problem found, as [`CellIssue`]s indexing `rows` and the extractable
/// columns. A row of the wrong length is reported once, on its first column.
pub fn to_cells(table: &Table, rows: &[Vec<String>]) -> Result<Vec<Vec<Cell>>, Vec<CellIssue>> {
    let kinds: Vec<_> = extractable_columns(table).map(field_kind).collect();
    let mut issues = Vec::new();
    let mut cells = Vec::with_capacity(rows.len());
    for (r, row) in rows.iter().enumerate() {
        if row.len() != kinds.len() {
            issues.push(CellIssue {
                row: r,
                column: 0,
                message: format!(
                    "This row has {} values, but the table has {} columns to fill.",
                    row.len(),
                    kinds.len()
                ),
            });
            continue;
        }
        let mut parsed = row.iter().zip(&kinds).enumerate().map(|(c, (text, kind))| {
            parse_cell(*kind, text)
                .map_err(|message| issues.push(CellIssue { row: r, column: c, message }))
                .unwrap_or(Cell::Empty)
        });
        let full: Vec<Cell> = table
            .columns
            .iter()
            .map(|column| {
                if column.kind == parsek_xlsx::ColumnKind::Computed {
                    Cell::Empty
                } else {
                    parsed.next().unwrap_or(Cell::Empty)
                }
            })
            .collect();
        cells.push(full);
    }
    if issues.is_empty() { Ok(cells) } else { Err(issues) }
}

fn parse_cell(kind: Kind, text: &str) -> Result<Cell, String> {
    let value = parsek_extract::parse_canonical(kind, text).map_err(|e| e.to_string())?;
    Ok(match value {
        Value::Null => Cell::Empty,
        Value::Text(text) if text.chars().count() > MAX_CELL_CHARS => {
            return Err(format!("This text is longer than {MAX_CELL_CHARS} characters."));
        }
        Value::Text(text) => Cell::Text(text),
        Value::Number(n) => Cell::Number(n),
        Value::Bool(b) => Cell::Bool(b),
        Value::Date(d) => Cell::Date(
            parsek_xlsx::Date::new(i32::from(d.year()), u32::from(d.month()), u32::from(d.day()))
                .ok_or_else(|| "This date cannot be stored in a workbook.".to_owned())?,
        ),
    })
}

/// Maps a rejected value reported by [`parsek_xlsx::Workbook::append`] back
/// to the reviewed cell it came from.
pub(crate) fn issue_for(error: &parsek_xlsx::Error, table: &Table) -> Option<CellIssue> {
    let parsek_xlsx::Error::InvalidValue { row, column, reason } = error else { return None };
    let index = table.columns.get(*column)?.index;
    let column = extractable_columns(table).position(|c| c.index == index)?;
    let mut chars = reason.chars();
    let message: String =
        chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default();
    Some(CellIssue { row: *row, column, message: format!("{message}.") })
}

/// Appends `cells` (from [`to_cells`]) below `table` in the workbook at `path`.
///
/// The workbook re-detects the table and refuses with
/// [`parsek_xlsx::Error::LayoutChanged`] if the sheet no longer matches it.
///
/// # Errors
///
/// [`Error::Workbook`] with the errors of [`Workbook::append`]; the file is
/// unchanged on error.
pub fn append(path: &Path, table: &Table, cells: &[Vec<Cell>]) -> Result<AppendSummary, Error> {
    let workbook = Workbook::open(path)?;
    let appended = workbook.append(table, cells)?;
    Ok(AppendSummary {
        workbook: path.to_path_buf(),
        sheet: table.sheet.clone(),
        first_row: appended.first_row,
        rows: appended.rows,
    })
}

// ---------------------------------------------------------------------------
// Ledger
// ---------------------------------------------------------------------------

/// Entries kept in the ledger; older ones are forgotten.
const LEDGER_CAPACITY: usize = 10_000;

/// Which documents were appended where: the duplicate-detection memory.
///
/// One entry per (document fingerprint, workbook) pair — the last append of
/// that document to that workbook — newest last, at most 10,000 entries. The
/// file is replaced atomically on every change; a damaged file is kept as
/// `.bad` and the ledger starts empty.
#[derive(Debug)]
pub struct Ledger {
    path: PathBuf,
    entries: Vec<LedgerEntry>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct LedgerFile {
    entries: Vec<LedgerEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LedgerEntry {
    sha256: String,
    workbook: PathBuf,
    sheet: String,
    first_row: u32,
    rows: u32,
}

impl Ledger {
    /// Loads the ledger stored at `path` (empty when the file is missing or damaged).
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let loaded: persist::Loaded<LedgerFile> = persist::load(&path, "append history");
        if let Some(problem) = loaded.problem {
            log::warn!("{problem}");
        }
        let mut entries = loaded.value.entries;
        entries.retain(|e| Fingerprint::from_hex(&e.sha256).is_some());
        let excess = entries.len().saturating_sub(LEDGER_CAPACITY);
        entries.drain(..excess);
        Self { path, entries }
    }

    /// The last append of the document with `fingerprint` to the workbook at `workbook`.
    pub fn find(&self, fingerprint: &Fingerprint, workbook: &Path) -> Option<AppendSummary> {
        let hex = fingerprint.to_string();
        self.entries.iter().rev().find(|e| e.sha256 == hex && e.workbook == workbook).map(|e| {
            AppendSummary {
                workbook: e.workbook.clone(),
                sheet: e.sheet.clone(),
                first_row: e.first_row,
                rows: e.rows,
            }
        })
    }

    /// Remembers that the document with `fingerprint` was appended as
    /// `summary`, and saves the ledger.
    ///
    /// # Errors
    ///
    /// When the file cannot be written; the entry is kept in memory regardless.
    pub fn record(&mut self, fingerprint: &Fingerprint, summary: &AppendSummary) -> io::Result<()> {
        let hex = fingerprint.to_string();
        self.entries.retain(|e| !(e.sha256 == hex && e.workbook == summary.workbook));
        self.entries.push(LedgerEntry {
            sha256: hex,
            workbook: summary.workbook.clone(),
            sheet: summary.sheet.clone(),
            first_row: summary.first_row,
            rows: summary.rows,
        });
        let excess = self.entries.len().saturating_sub(LEDGER_CAPACITY);
        self.entries.drain(..excess);
        persist::save(&self.path, &LedgerFile { entries: self.entries.clone() })
    }
}

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

const GIB: u64 = 1 << 30;
/// The context window every machine gets.
const BASE_CONTEXT_TOKENS: u32 = 8192;
/// The context window machines with enough memory get.
const LARGE_CONTEXT_TOKENS: u32 = 16_384;
/// Machines below this never get the large window.
const LARGE_CONTEXT_MIN_MEMORY: u64 = 16 * GIB;

/// The context window to run a model of `model_bytes` with on a machine with
/// `total_memory` bytes of RAM.
///
/// [`parsek_models::fit`] judges models at an 8192-token window, estimating
/// the memory need as `size + size × context / 32768` (+25 % at 8192) and
/// keeping `max(4 GiB, total / 4)` free for a comfortable fit. This policy
/// reuses that estimate: 16,384 tokens (+50 %) when the machine has at least
/// 16 GiB and the model still fits *comfortably* at that size, else 8192.
/// Long multi-page invoices benefit; small machines are not pushed into swap.
/// The model itself clamps the window to the length it was trained for.
pub fn context_window(model_bytes: u64, total_memory: Option<u64>) -> u32 {
    let Some(total) = total_memory.filter(|&t| t >= LARGE_CONTEXT_MIN_MEMORY) else {
        return BASE_CONTEXT_TOKENS;
    };
    let cache = u128::from(model_bytes) * u128::from(LARGE_CONTEXT_TOKENS) / 32_768;
    let required = model_bytes.saturating_add(u64::try_from(cache).unwrap_or(u64::MAX));
    let reserve = (4 * GIB).max(total / 4);
    if required <= total.saturating_sub(reserve) {
        LARGE_CONTEXT_TOKENS
    } else {
        BASE_CONTEXT_TOKENS
    }
}

/// Seed passed to the sampler; irrelevant at temperature 0, fixed for reproducibility.
const SEED: u32 = 0x5eed;

/// A llama.cpp model as an extraction [`Generator`]: greedy decoding
/// (temperature 0, fixed seed), so the same document always gives the same
/// answer.
pub struct LlamaGenerator {
    model: parsek_llm::Model,
    /// Whether answers are written stepwise (see [`Generator::steps`]).
    stepwise: bool,
}

/// Environment variable that turns stepwise answers off when set to `0`:
/// the model then writes every answer in full, as it did before.
pub const STEPWISE_VARIABLE: &str = "PARSEK_STEPWISE";

impl fmt::Debug for LlamaGenerator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LlamaGenerator")
            .field("model", self.model.description())
            .field("stepwise", &self.stepwise)
            .finish()
    }
}

impl LlamaGenerator {
    /// Loads the GGUF model at `path` with the [`context_window`] this
    /// machine affords.
    ///
    /// # Errors
    ///
    /// [`Error::Model`] when the file is missing, not a usable model, or does
    /// not fit into memory.
    pub fn load(path: &Path) -> Result<Self, Error> {
        let size = std::fs::metadata(path)
            .map_err(|source| {
                Error::Model(if source.kind() == io::ErrorKind::NotFound {
                    parsek_llm::Error::ModelNotFound(path.into())
                } else {
                    parsek_llm::Error::Io { path: path.into(), source }
                })
            })?
            .len();
        let mut options = parsek_llm::ModelOptions::new(path);
        options.context_tokens = context_window(size, parsek_models::total_memory());
        let model = parsek_llm::Model::load(&options).map_err(Error::Model)?;
        let info = model.description();
        log::info!(
            "loaded {} ({}, {} context tokens, {} of {} layers on {})",
            path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(),
            info.architecture,
            info.context_tokens,
            info.offloaded_layers,
            info.total_layers,
            info.backend
        );
        let stepwise = std::env::var_os(STEPWISE_VARIABLE).is_none_or(|value| value != "0");
        Ok(Self { model, stepwise })
    }

    /// Facts about the loaded model.
    pub fn info(&self) -> &parsek_llm::ModelInfo {
        self.model.description()
    }
}

impl Generator for LlamaGenerator {
    fn context_tokens(&self) -> usize {
        usize::try_from(self.model.context_tokens()).unwrap_or(usize::MAX)
    }

    fn prompt_tokens(&mut self, system: &str, user: &str) -> Result<usize, GeneratorError> {
        self.model
            .prompt_tokens(system, user)
            .map_err(|e| GeneratorError::with_source(e.to_string(), e))
    }

    fn generate(
        &mut self,
        request: &GenerateRequest<'_>,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<Generated, GeneratorError> {
        let request = parsek_llm::Request {
            system: request.system,
            user: request.user,
            grammar: Some(request.grammar),
            max_tokens: request.max_tokens,
            temperature: 0.0,
            seed: SEED,
        };
        let response = self
            .model
            .generate(&request, cancel, on_text)
            .map_err(|e| GeneratorError::with_source(e.to_string(), e))?;
        log::debug!(
            "generated {} tokens ({} prompt, {} cached) in {:.1} s",
            response.completion_tokens,
            response.prompt_tokens,
            response.cached_prompt_tokens,
            response.elapsed.as_secs_f32()
        );
        match response.finish {
            parsek_llm::Finish::Cancelled => Err(GeneratorError::Cancelled),
            _ if cancel.load(Ordering::Relaxed) => Err(GeneratorError::Cancelled),
            parsek_llm::Finish::Length => Ok(Generated { text: response.text, truncated: true }),
            parsek_llm::Finish::Stop => Ok(Generated { text: response.text, truncated: false }),
        }
    }

    fn steps<'a>(
        &'a mut self,
        system: &str,
        user: &str,
    ) -> Result<Option<Box<dyn Stepper + 'a>>, GeneratorError> {
        if !self.stepwise {
            return Ok(None);
        }
        let steps = self.model.steps(system, user).map_err(step_error)?;
        Ok(Some(Box::new(LlamaStepper(steps))))
    }
}

/// A stepwise answer of a llama.cpp model.
struct LlamaStepper<'m>(parsek_llm::Steps<'m>);

impl Stepper for LlamaStepper<'_> {
    fn fixed(&mut self, text: &str) {
        self.0.fixed(text);
    }

    fn choose(
        &mut self,
        options: &[&str],
        min_listed: f32,
        cancel: &AtomicBool,
    ) -> Result<Picked, GeneratorError> {
        match self.0.choose(options, min_listed, cancel).map_err(step_error)? {
            parsek_llm::Choice::Listed { index, .. } => Ok(Picked::Listed(index)),
            parsek_llm::Choice::Unlisted { written } => Ok(Picked::Unlisted { written }),
        }
    }

    fn write(
        &mut self,
        free: Free,
        max_chars: usize,
        cancel: &AtomicBool,
    ) -> Result<String, GeneratorError> {
        let free = match free {
            Free::Text => parsek_llm::Free::Text,
            Free::Number => parsek_llm::Free::Number,
        };
        self.0.write(free, max_chars, cancel).map_err(step_error)
    }
}

impl Drop for LlamaStepper<'_> {
    fn drop(&mut self) {
        log::debug!(
            "stepwise answer: {} prompt tokens, {} model calls",
            self.0.prompt_tokens(),
            self.0.decode_calls()
        );
    }
}

fn step_error(error: parsek_llm::Error) -> GeneratorError {
    match error {
        parsek_llm::Error::Cancelled => GeneratorError::Cancelled,
        other => GeneratorError::with_source(other.to_string(), other),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    fn column(index: u32, header: &str, kind: parsek_xlsx::ColumnKind) -> Column {
        Column { index, header: header.into(), kind, samples: Vec::new() }
    }

    fn table() -> Table {
        use parsek_xlsx::ColumnKind as K;
        Table {
            sheet: "S".into(),
            header_row: 1,
            columns: vec![
                column(0, "Date", K::Date),
                column(1, "Net", K::Number),
                column(2, "Gross", K::Computed),
                column(3, "Paid", K::Boolean),
                column(5, "Note", K::Any),
            ],
            records: 0,
            next_row: 2,
            blocked_by: None,
        }
    }

    fn row(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| (*v).to_owned()).collect()
    }

    #[test]
    fn untyped_columns_take_the_kind_their_header_implies() {
        use parsek_xlsx::ColumnKind as X;
        let table = [
            ("Date", X::Any, ColumnKind::Date),
            ("Due Date", X::Any, ColumnKind::Date),
            ("Invoice No", X::Any, ColumnKind::Text),
            ("Total", X::Any, ColumnKind::Number),
            ("Betrag (EUR)", X::Any, ColumnKind::Number),
            ("Start time", X::Any, ColumnKind::Any),
            ("Notes", X::Any, ColumnKind::Any),
            // Evidence from the sheet wins over the header.
            ("Total", X::Text, ColumnKind::Text),
            ("Date", X::Number, ColumnKind::Number),
            ("Total", X::Computed, ColumnKind::Computed),
        ];
        for (header, kind, expected) in table {
            assert_eq!(column_kind(&column(0, header, kind)), expected, "{header} {kind:?}");
        }
    }

    #[test]
    fn default_headers_are_all_recognised() {
        let columns = default_columns();
        assert_eq!(columns.len(), DEFAULT_HEADERS.len());
        for (header, kind) in columns {
            assert_ne!(kind, parsek_xlsx::ColumnKind::Any, "{header} is not recognised");
        }
    }

    #[test]
    fn human_edits_parse_in_inferred_columns() {
        use parsek_xlsx::ColumnKind as K;
        let table = Table {
            columns: vec![
                column(0, "Date", K::Any),
                column(1, "Invoice No", K::Any),
                column(2, "Total", K::Any),
                column(3, "Notes", K::Any),
            ],
            ..table()
        };
        let cells = to_cells(&table, &[row(&["31.01.2026", "007", "1.234,50", "1.5"])]).unwrap();
        assert_eq!(
            cells[0],
            [
                Cell::Date(parsek_xlsx::Date::new(2026, 1, 31).unwrap()),
                Cell::Text("007".into()),
                Cell::Number(1234.5),
                Cell::Number(1.5),
            ]
        );
        let schema = schema(&table, Granularity::Auto);
        let kinds: Vec<_> = schema.fields.iter().map(|f| f.kind).collect();
        assert_eq!(kinds, [Kind::Date, Kind::Text, Kind::Number, Kind::Any]);
    }

    #[test]
    fn schema_skips_computed_columns() {
        let schema = schema(&table(), Granularity::PerLineItem);
        let names: Vec<_> = schema.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Date", "Net", "Paid", "Note"]);
        assert_eq!(schema.fields[0].kind, Kind::Date);
        assert_eq!(schema.fields[3].kind, Kind::Any);
        assert_eq!(schema.granularity, parsek_extract::Granularity::PerLineItem);
    }

    #[test]
    fn cells_are_typed_and_positioned() {
        let cells = to_cells(&table(), &[row(&["31.01.2026", "1.234,50", "yes", "007"])]).unwrap();
        assert_eq!(
            cells,
            [vec![
                Cell::Date(parsek_xlsx::Date::new(2026, 1, 31).unwrap()),
                Cell::Number(1234.5),
                Cell::Empty,
                Cell::Bool(true),
                Cell::Text("007".into()),
            ]]
        );
        let cells = to_cells(&table(), &[row(&["", "", "", "12.5"])]).unwrap();
        assert_eq!(cells[0][0], Cell::Empty);
        assert_eq!(cells[0][4], Cell::Number(12.5));
    }

    #[test]
    fn every_issue_is_reported() {
        let issues = to_cells(
            &table(),
            &[row(&["01/02/2026", "abc", "", ""]), row(&["x"]), row(&["", "1", "maybe", ""])],
        )
        .unwrap_err();
        let at: Vec<_> = issues.iter().map(|i| (i.row, i.column)).collect();
        assert_eq!(at, [(0, 0), (0, 1), (1, 0), (2, 2)]);
        assert!(issues.iter().all(|i| !i.message.is_empty()));
        let long = "x".repeat(MAX_CELL_CHARS + 1);
        let issues = to_cells(&table(), &[row(&["", "", "", &long])]).unwrap_err();
        assert_eq!((issues[0].row, issues[0].column), (0, 3));
    }

    #[test]
    fn invalid_values_map_back_to_review_columns() {
        let error = parsek_xlsx::Error::InvalidValue { row: 1, column: 3, reason: "bad value" };
        let issue = issue_for(&error, &table()).unwrap();
        assert_eq!((issue.row, issue.column, issue.message.as_str()), (1, 2, "Bad value."));
        assert!(issue_for(&parsek_xlsx::Error::LayoutChanged, &table()).is_none());
    }

    #[test]
    fn context_window_policy() {
        assert_eq!(context_window(GIB, None), 8192);
        assert_eq!(context_window(GIB, Some(8 * GIB)), 8192);
        assert_eq!(context_window(GIB, Some(16 * GIB)), 16_384);
        // 8 GiB model needs 12 GiB at 16k; 16 GiB machine keeps 4 GiB free → 12 GiB: fits.
        assert_eq!(context_window(8 * GIB, Some(16 * GIB)), 16_384);
        assert_eq!(context_window(9 * GIB, Some(16 * GIB)), 8192);
        assert_eq!(context_window(20 * GIB, Some(32 * GIB)), 8192);
    }

    #[test]
    fn fingerprint_hex_round_trip() {
        let fp = Fingerprint::of(b"abc");
        let hex = fp.to_string();
        assert_eq!(hex, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(Fingerprint::from_hex(&hex), Some(fp));
        assert_eq!(Fingerprint::from_hex("zz"), None);
    }

    #[test]
    fn ledger_persists_and_is_bounded() {
        let dir = TempDir::new("ledger");
        let path = dir.path().join("ledger.json");
        let book = dir.path().join("a.xlsx");
        let summary =
            AppendSummary { workbook: book.clone(), sheet: "S".into(), first_row: 2, rows: 1 };
        let fp = Fingerprint::of(b"doc");
        let mut ledger = Ledger::open(&path);
        assert!(ledger.find(&fp, &book).is_none());
        ledger.record(&fp, &summary).unwrap();
        let again = AppendSummary { first_row: 3, ..summary.clone() };
        ledger.record(&fp, &again).unwrap();
        let ledger = Ledger::open(&path);
        assert_eq!(ledger.entries.len(), 1);
        assert_eq!(ledger.find(&fp, &book), Some(again));
        assert!(ledger.find(&fp, &dir.path().join("b.xlsx")).is_none());

        let mut ledger = Ledger::open(&path);
        for n in 0..LEDGER_CAPACITY + 5 {
            ledger.entries.push(LedgerEntry {
                sha256: Fingerprint::of(&n.to_le_bytes()).to_string(),
                workbook: book.clone(),
                sheet: "S".into(),
                first_row: 1,
                rows: 1,
            });
        }
        ledger.record(&Fingerprint::of(b"new"), &summary).unwrap();
        let ledger = Ledger::open(&path);
        assert_eq!(ledger.entries.len(), LEDGER_CAPACITY);
        assert!(ledger.find(&fp, &book).is_none(), "the oldest entry was dropped");
        assert!(ledger.find(&Fingerprint::of(b"new"), &book).is_some());
    }

    #[test]
    fn damaged_ledger_starts_empty() {
        let dir = TempDir::new("ledger-bad");
        let path = dir.path().join("ledger.json");
        std::fs::write(&path, "[").unwrap();
        let ledger = Ledger::open(&path);
        assert!(ledger.entries.is_empty());
        assert!(dir.path().join("ledger.json.bad").exists());
    }

    #[test]
    fn encrypted_pdf_message_says_what_to_do() {
        let message = Error::from(parsek_pdf::Error::Encrypted).to_string();
        assert!(message.contains("without the password"));
        assert!(matches!(Error::from(parsek_pdf::Error::Cancelled), Error::Cancelled));
    }
}
