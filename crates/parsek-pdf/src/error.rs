//! The crate's error type.
//!
//! Every message is written for the end user: the application shows
//! [`Error`]'s `Display` output verbatim, so messages are complete sentences
//! without internal jargon.

use std::fmt;
use std::path::PathBuf;

/// Why a PDF could not be turned into text.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The file could not be read from disk.
    Io {
        /// The file that was being read.
        path: PathBuf,
        /// The underlying operating-system error.
        source: std::io::Error,
    },
    /// The input is not a PDF document (for example a ZIP or XLSX file, an
    /// image, or an empty file).
    NotPdf,
    /// The document is encrypted and needs a password, or the password that
    /// was given is wrong.
    ///
    /// Documents encrypted with an *empty* user password (common for bank
    /// and utility bills) are opened transparently and never produce this.
    Encrypted,
    /// The document is damaged or uses a structure this crate cannot read.
    /// The string is a short, user-presentable detail.
    Malformed(String),
    /// The document has pages but (almost) no extractable text: it is most
    /// likely a scan, which would need OCR.
    NoText {
        /// Number of pages in the document.
        pages: u32,
    },
    /// The input is larger than [`Options::max_bytes`](crate::Options::max_bytes).
    TooLarge {
        /// Size of the input in bytes.
        size: u64,
        /// The configured limit in bytes.
        limit: u64,
    },
    /// The document has more pages than
    /// [`Options::max_pages`](crate::Options::max_pages).
    TooManyPages {
        /// Number of pages in the document.
        pages: usize,
        /// The configured limit.
        limit: usize,
    },
    /// The caller set the cancellation flag.
    Cancelled,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "Could not read \u{201c}{}\u{201d}: {source}.", path.display())
            }
            Self::NotPdf => f.write_str("This file is not a PDF document."),
            Self::Encrypted => f.write_str(
                "This PDF is protected by a password. Enter the correct password to read it.",
            ),
            Self::Malformed(detail) => {
                write!(f, "This PDF is damaged or uses an unsupported structure ({detail}).")
            }
            Self::NoText { .. } => f.write_str(
                "This PDF contains only images (a scan). \
                 Text recognition (OCR) is not supported yet.",
            ),
            Self::TooLarge { size, limit } => write!(
                f,
                "This PDF is too large ({} MiB; the limit is {} MiB).",
                mebibytes(*size),
                mebibytes(*limit)
            ),
            Self::TooManyPages { pages, limit } => {
                write!(f, "This PDF has {pages} pages; at most {limit} pages can be read.")
            }
            Self::Cancelled => f.write_str("Reading the PDF was cancelled."),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Formats a byte count as mebibytes with one decimal, rounding up so that a
/// size just over the limit never prints as equal to it.
fn mebibytes(bytes: u64) -> String {
    let tenths = (u128::from(bytes) * 10).div_ceil(1024 * 1024);
    format!("{}.{}", tenths / 10, tenths % 10)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::float_cmp,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "tests"
)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_user_presentable() {
        let too_large = Error::TooLarge { size: 300 * 1024 * 1024 + 1, limit: 256 * 1024 * 1024 };
        assert_eq!(
            too_large.to_string(),
            "This PDF is too large (300.1 MiB; the limit is 256.0 MiB)."
        );
        assert_eq!(
            Error::NoText { pages: 2 }.to_string(),
            "This PDF contains only images (a scan). Text recognition (OCR) is not supported yet."
        );
        assert_eq!(
            Error::TooManyPages { pages: 300, limit: 200 }.to_string(),
            "This PDF has 300 pages; at most 200 pages can be read."
        );
        assert!(Error::Malformed("no pages".into()).to_string().contains("(no pages)"));
    }

    #[test]
    fn io_error_is_chained() {
        let error = Error::Io {
            path: PathBuf::from("bill.pdf"),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "missing"),
        };
        assert!(std::error::Error::source(&error).is_some());
        assert!(error.to_string().contains("bill.pdf"));
        assert!(std::error::Error::source(&Error::NotPdf).is_none());
    }
}
