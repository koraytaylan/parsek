//! Lossless inspection of, and row appends to, XLSX workbooks.
//!
//! The user's workbook is precious. This crate does two things with it:
//!
//! 1. **Inspect** a worksheet to find, with zero configuration, *where* and
//!    *how* records are stored: the header row, the columns, each column's
//!    kind of data and formatting, how many records exist and where the next
//!    one goes ([`Workbook::table`]).
//! 2. **Append** rows ([`Workbook::append`]) so that the result is the
//!    original package with as little changed as possible: every ZIP entry
//!    that does not need to change is copied raw (same compressed bytes,
//!    CRC, timestamps and order), and the few XML parts that do change are
//!    streamed through with every untouched byte passed along verbatim.
//!    The file is replaced atomically, so it is never left half-written.
//!
//! # Design
//!
//! This is not a general spreadsheet library but a surgical Office Open
//! XML editor built on `zip` and `quick-xml` only:
//!
//! * **Streaming.** Worksheets are never loaded whole; inspection and
//!   appending each read a sheet in one pass, with memory bounded by the
//!   style sheet and shared strings, not by the number of rows.
//! * **Namespace-correct.** Elements are matched by namespace and local
//!   name (producers such as the .NET Open XML SDK write `<x:row>`), and new
//!   elements reuse the prefix the part already uses. Strict OOXML is read
//!   but never written.
//! * **Hostile-input safe.** Entry counts, decompressed part sizes, string
//!   lengths, XML depth and cell coordinates are bounded; DTDs are rejected
//!   outright (no entity expansion); nothing is extracted to disk.
//! * **Conservative.** Anything that cannot be done safely — content below
//!   the data, a changed layout, a workbook open in Excel — is an error with
//!   a message the user can act on, and the file stays untouched.
//!
//! Detection rules are documented in the `detect` module, the write-side
//! choices (inline strings, what is intentionally not updated) in the
//! `append` module; both are summarised on [`Workbook::table`] and
//! [`Workbook::append`].
//!
//! # Example
//!
//! ```
//! use parsek_xlsx::{Cell, ColumnKind, Date, Workbook};
//!
//! # fn main() -> Result<(), parsek_xlsx::Error> {
//! # let dir = std::env::temp_dir().join(format!("parsek-xlsx-doc-{}", std::process::id()));
//! # std::fs::create_dir_all(&dir).unwrap();
//! let path = dir.join("invoices.xlsx");
//! # let _ = std::fs::remove_file(&path);
//! let book = Workbook::create(&path, "Invoices", &["Date", "Vendor", "Total"])?;
//! let table = book.table("Invoices")?;
//! assert_eq!(table.header_row, 1);
//! assert_eq!(table.next_row, 2);
//!
//! let row = vec![
//!     Cell::Date(Date::new(2026, 3, 14).unwrap()),
//!     Cell::Text("ACME Corp".into()),
//!     Cell::Number(1234.5),
//! ];
//! let appended = book.append(&table, &[row])?;
//! assert_eq!(appended.first_row, 2);
//!
//! let table = book.table("Invoices")?;
//! assert_eq!(table.records, 1);
//! assert_eq!(table.columns[0].kind, ColumnKind::Date);
//! assert_eq!(table.columns[0].samples, ["2026-03-14"]);
//! # std::fs::remove_dir_all(&dir).unwrap();
//! # Ok(())
//! # }
//! ```

mod append;
mod book;
mod cellref;
mod create;
mod date;
mod detect;
mod error;
mod formula;
mod fsio;
mod inspect;
mod listobject;
mod model;
mod numfmt;
mod package;
mod parts;
mod refscan;
mod sheet;
mod sheet_writer;
mod sst;
mod styles;
#[cfg(test)]
mod test_support;
mod workbook;
mod xml;

pub use date::{Date, ParseDateError};
pub use error::Error;
pub use model::{Appended, Cell, Column, ColumnKind, Sheet, Table};
pub use workbook::Workbook;
