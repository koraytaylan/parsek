//! The crate's error type.

use std::fmt;
use std::io;
use std::path::PathBuf;

/// Everything that can go wrong while inspecting or appending to a workbook.
///
/// The [`Display`](fmt::Display) messages are written for the end user: they
/// say what happened and, where there is something to do, what to do.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Reading or writing a file failed.
    Io {
        /// What was being done, e.g. `"reading the workbook"`.
        action: &'static str,
        /// The underlying error.
        source: io::Error,
    },
    /// The file is not an XLSX workbook; `hint` says what it appears to be
    /// and what to do about it.
    NotXlsx {
        /// User-presentable description and advice.
        hint: &'static str,
    },
    /// The workbook is password-protected (encrypted OOXML is stored in an
    /// OLE compound file, not a ZIP package).
    Encrypted,
    /// Another application has the workbook open or locked.
    Busy {
        /// The application holding the file, when known.
        app: Option<&'static str>,
        /// The lock file that revealed it, if any.
        lock_file: Option<PathBuf>,
    },
    /// The workbook or its folder cannot be written to.
    ReadOnly,
    /// No worksheet has this name.
    SheetNotFound(String),
    /// The worksheet contains no cells at all.
    EmptySheet,
    /// The worksheet has content but no recognisable header row.
    NoHeaderRow,
    /// Something below the data (a totals row, a footer, a note) is in the
    /// way of new rows.
    TrailingContent {
        /// 1-based row number of the first obstructing row.
        row: u32,
    },
    /// The worksheet changed since it was inspected; inspect it again.
    LayoutChanged,
    /// A row to append does not have one entry per table column.
    ShapeMismatch {
        /// 0-based index of the offending row in the appended rows.
        row: usize,
        /// Number of table columns.
        expected: usize,
        /// Number of entries in the row.
        found: usize,
    },
    /// A value cannot be stored in a cell.
    InvalidValue {
        /// 0-based index of the offending row in the appended rows.
        row: usize,
        /// 0-based index of the offending column in the table's columns.
        column: usize,
        /// Why the value was rejected.
        reason: &'static str,
    },
    /// The new rows would not fit below the sheet's last row (1,048,576).
    SheetFull,
    /// A part of the workbook exceeds a safety limit.
    TooLarge {
        /// What exceeded the limit.
        what: &'static str,
        /// The limit.
        limit: u64,
    },
    /// The workbook is damaged or uses a construct this crate cannot read.
    Malformed(String),
    /// The workbook uses a feature that cannot be modified safely.
    Unsupported(&'static str),
    /// The file to be created already exists.
    AlreadyExists,
    /// Headers can only be written to a sheet without any content.
    SheetNotEmpty,
    /// A sheet name Excel would not accept.
    InvalidSheetName {
        /// What is wrong with it.
        reason: &'static str,
    },
    /// Header texts that cannot form a table.
    InvalidHeaders {
        /// What is wrong with them.
        reason: &'static str,
    },
    /// Fewer rows fit below the table than were to be appended: content
    /// further down (for example another table) is in the way.
    NotEnoughRoom {
        /// 1-based row number of the obstructing content.
        row: u32,
        /// How many rows still fit above it.
        available: u32,
    },
    /// Something refers to an Excel table's totals row, which appending
    /// would have to move.
    TotalsRowReferenced {
        /// What refers to it, e.g. `The formula in Summary!B1`.
        location: String,
    },
}

impl Error {
    /// Wraps an I/O error, mapping the conditions users can act on (sharing
    /// violations, missing permissions) to their dedicated variants.
    pub(crate) fn io(action: &'static str, source: io::Error) -> Error {
        if is_sharing_violation(&source) {
            return Error::Busy { app: None, lock_file: None };
        }
        if source.kind() == io::ErrorKind::PermissionDenied
            || source.kind() == io::ErrorKind::ReadOnlyFilesystem
        {
            return Error::ReadOnly;
        }
        Error::Io { action, source }
    }

    pub(crate) fn malformed(what: impl Into<String>) -> Error {
        Error::Malformed(what.into())
    }
}

/// `ERROR_SHARING_VIOLATION` (32) and `ERROR_LOCK_VIOLATION` (33): Windows'
/// way of saying another process holds the file open.
#[cfg(windows)]
fn is_sharing_violation(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}

#[cfg(not(windows))]
fn is_sharing_violation(_: &io::Error) -> bool {
    false
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { action, source } => write!(f, "Error {action}: {source}"),
            Error::NotXlsx { hint } => f.write_str(hint),
            Error::Encrypted => f.write_str(
                "The workbook is password-protected. Remove the password in your spreadsheet \
                 application (or save an unprotected copy) and choose that file.",
            ),
            Error::Busy { app, lock_file } => {
                match app {
                    Some(app) => write!(f, "The workbook is open in {app}. ")?,
                    None => f.write_str("The workbook is open in another application. ")?,
                }
                f.write_str("Close it there and try again.")?;
                if let Some(lock) = lock_file.as_deref().and_then(|p| p.file_name()) {
                    write!(
                        f,
                        " If it is not open anywhere, delete the leftover lock file \"{}\" next \
                         to it.",
                        lock.to_string_lossy()
                    )?;
                }
                Ok(())
            }
            Error::ReadOnly => f.write_str(
                "The workbook cannot be modified: the file or its folder is read-only. Check its \
                 permissions or choose a copy in a writable folder.",
            ),
            Error::SheetNotFound(name) => write!(f, "The workbook has no sheet named \"{name}\"."),
            Error::EmptySheet => f.write_str("The sheet is empty: it has no column headers yet."),
            Error::NoHeaderRow => f.write_str(
                "No header row was found on the sheet. Put the column names in a single row above \
                 the data.",
            ),
            Error::TrailingContent { row } => write!(
                f,
                "Row {row} below the data (for example a totals row or a note) is in the way: rows \
                 cannot yet be inserted above existing content. Move that content elsewhere or \
                 into an Excel table's totals row, then try again."
            ),
            Error::LayoutChanged => f.write_str(
                "The sheet's layout changed since it was inspected (header row or columns differ). \
                 Review the columns and try again.",
            ),
            Error::ShapeMismatch { row, expected, found } => write!(
                f,
                "Row {} has {found} values, but the table has {expected} columns.",
                row + 1
            ),
            Error::InvalidValue { row, column, reason } => {
                write!(f, "Row {}, column {}: {reason}.", row + 1, column + 1)
            }
            Error::SheetFull => {
                f.write_str("The sheet is full: Excel sheets hold at most 1,048,576 rows.")
            }
            Error::TooLarge { what, limit } => {
                write!(f, "The workbook is too large to process safely: {what} exceeds {limit}.")
            }
            Error::Malformed(detail) => write!(f, "The workbook appears to be damaged: {detail}."),
            Error::Unsupported(what) => {
                write!(f, "The workbook cannot be modified safely: {what}.")
            }
            Error::AlreadyExists => f.write_str("A file with that name already exists."),
            Error::SheetNotEmpty => f.write_str(
                "The sheet already has content; column headers can only be written to an empty \
                 sheet.",
            ),
            Error::InvalidSheetName { reason } => write!(f, "Invalid sheet name: {reason}."),
            Error::InvalidHeaders { reason } => write!(f, "Invalid column headers: {reason}."),
            Error::NotEnoughRoom { row, available } => write!(
                f,
                "Only {available} more row(s) fit below the table before the content in row \
                 {row}. Append fewer rows, or move that content further down."
            ),
            Error::TotalsRowReferenced { location } => write!(
                f,
                "{location} refers to the totals row of the table, so rows cannot be inserted \
                 above it. Point that reference elsewhere (for example to the table's totals \
                 with a structured reference such as Table1[[#Totals],[Amount]]) and try again."
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<quick_xml::Error> for Error {
    fn from(error: quick_xml::Error) -> Error {
        match error {
            quick_xml::Error::Io(io) => match std::sync::Arc::try_unwrap(io) {
                Ok(io) => Error::from_read(io),
                Err(shared) => Error::from_read(io::Error::new(shared.kind(), shared.to_string())),
            },
            other => Error::Malformed(format!("invalid XML ({other})")),
        }
    }
}

impl Error {
    /// Maps errors surfacing from a (decompressing) reader: limit and
    /// corruption errors are tunnelled through `io::Error`.
    pub(crate) fn from_read(error: io::Error) -> Error {
        if error.get_ref().is_some_and(
            <dyn std::error::Error + std::marker::Send + std::marker::Sync + 'static>::is::<
                LimitExceeded,
            >,
        ) {
            let limit = error
                .into_inner()
                .and_then(|inner| inner.downcast::<LimitExceeded>().ok())
                .map_or(LimitExceeded { what: "a part", limit: 0 }, |b| *b);
            return Error::TooLarge { what: limit.what, limit: limit.limit };
        }
        match error.kind() {
            io::ErrorKind::InvalidData
            | io::ErrorKind::InvalidInput
            | io::ErrorKind::UnexpectedEof => {
                Error::Malformed(format!("corrupt compressed data ({error})"))
            }
            _ => Error::io("reading the workbook", error),
        }
    }
}

/// A size limit tripped inside a reader; travels through `io::Error`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LimitExceeded {
    pub(crate) what: &'static str,
    pub(crate) limit: u64,
}

impl fmt::Display for LimitExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} exceeds {} bytes", self.what, self.limit)
    }
}

impl std::error::Error for LimitExceeded {}
