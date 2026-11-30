//! The crate's error type.
//!
//! Every message is written for the person using the app: it says what went
//! wrong in plain words and, where there is one, what to do about it. Front
//! ends show [`Error`]'s `Display` output verbatim and use
//! [`Error::retry_may_help`] to decide whether to offer a "Try again" button.

use std::error::Error as StdError;
use std::fmt;
use std::io;
use std::path::PathBuf;

type BoxedSource = Box<dyn StdError + Send + Sync + 'static>;

/// Everything that can go wrong while managing models.
///
/// The enum is `#[non_exhaustive]`: new failure kinds may be added.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// A file-system operation failed (other than running out of space, which
    /// is [`Error::DiskFull`]).
    Io {
        /// The file or directory involved.
        path: PathBuf,
        /// The underlying error.
        source: io::Error,
    },
    /// The server could not be reached or the connection broke: offline, DNS
    /// failure, TLS failure, timeout.
    Network {
        /// A complete, user-presentable sentence.
        message: String,
        /// `true` when the failure is likely to be transient, so trying again
        /// (the partial file is kept and resumed) may succeed.
        retry_may_help: bool,
        /// The underlying error, when there is one.
        source: Option<BoxedSource>,
    },
    /// The server answered with an error status.
    Http {
        /// The HTTP status code.
        status: u16,
    },
    /// The downloaded file's SHA-256 does not match the expected digest. The
    /// partial file has been deleted.
    ChecksumMismatch {
        /// The digest the catalog (or the model host) promised, lowercase hex.
        expected: String,
        /// The digest of what was received, lowercase hex.
        actual: String,
    },
    /// The file's size is not the promised size. The partial file has been
    /// deleted.
    SizeMismatch {
        /// The promised size in bytes.
        expected: u64,
        /// The size that was received or announced, in bytes.
        actual: u64,
    },
    /// The file does not start with the GGUF magic bytes: it is not a model.
    NotGguf,
    /// The address is not an acceptable model address. The text is a complete
    /// user-presentable sentence.
    InvalidUrl(String),
    /// The disk ran out of space.
    DiskFull,
    /// The caller asked to stop; the partial file was kept for resumption.
    Cancelled,
    /// The model description is not one this store can manage (for example
    /// its identifier is not a valid file-name stem).
    UnknownModel,
    /// This model is already being downloaded (or removed) right now.
    Busy,
}

impl Error {
    /// Whether trying the same operation again may succeed.
    ///
    /// `true` for transient network failures and for HTTP statuses that
    /// signal a temporary condition (408, 425, 429 and 5xx); `false` for
    /// everything else, which a retry cannot fix.
    #[must_use]
    pub fn retry_may_help(&self) -> bool {
        match self {
            Error::Network { retry_may_help, .. } => *retry_may_help,
            Error::Http { status } => matches!(status, 408 | 425 | 429 | 500..=599),
            _ => false,
        }
    }

    /// Wraps a file-system error, recognising out-of-space conditions.
    pub(crate) fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        if is_disk_full(&source) {
            Error::DiskFull
        } else {
            Error::Io { path: path.into(), source }
        }
    }

    pub(crate) fn network(
        message: impl Into<String>,
        retry_may_help: bool,
        source: Option<BoxedSource>,
    ) -> Self {
        Error::Network { message: message.into(), retry_may_help, source }
    }

    pub(crate) fn invalid_url(message: impl Into<String>) -> Self {
        Error::InvalidUrl(message.into())
    }
}

/// `true` when `error` means "no space left" (or a quota was hit).
pub(crate) fn is_disk_full(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded)
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => {
                write!(f, "Could not access {}: {source}.", path.display())
            }
            Error::Http { status } => match status {
                401 | 403 => write!(
                    f,
                    "The server refused to provide the model file (HTTP {status}). It may \
                     require signing in or accepting a licence first."
                ),
                404 | 410 => write!(
                    f,
                    "The model file was not found on the server (HTTP {status}). It may have \
                     been moved or removed."
                ),
                429 => f.write_str(
                    "The server is receiving too many requests (HTTP 429). Please try again later.",
                ),
                500..=599 => write!(
                    f,
                    "The download server is having problems (HTTP {status}). Please try again \
                     later."
                ),
                _ => write!(f, "The server could not provide the model file (HTTP {status})."),
            },
            Error::ChecksumMismatch { .. } => f.write_str(
                "The downloaded file is damaged: its SHA-256 checksum does not match the \
                 expected value. The partial download was deleted; please try again.",
            ),
            Error::SizeMismatch { expected, actual } => write!(
                f,
                "The model file has an unexpected size ({actual} bytes instead of {expected}). \
                 The partial download was deleted; please try again."
            ),
            Error::NotGguf => f.write_str(
                "The file is not a GGUF model (it does not start with the GGUF header). Check \
                 that the address points directly to a .gguf file.",
            ),
            Error::Network { message, .. } | Error::InvalidUrl(message) => f.write_str(message),
            Error::DiskFull => {
                f.write_str("There is not enough free disk space to store this model.")
            }
            Error::Cancelled => f.write_str("The download was cancelled."),
            Error::UnknownModel => f.write_str("This model is not known to the model store."),
            Error::Busy => f.write_str("This model is already being downloaded."),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            Error::Network { source: Some(source), .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_semantics() {
        assert!(Error::network("x", true, None).retry_may_help());
        assert!(!Error::network("x", false, None).retry_may_help());
        for status in [408, 425, 429, 500, 502, 503, 599] {
            assert!(Error::Http { status }.retry_may_help(), "{status}");
        }
        for status in [400, 401, 403, 404, 416] {
            assert!(!Error::Http { status }.retry_may_help(), "{status}");
        }
        assert!(!Error::NotGguf.retry_may_help());
        assert!(!Error::DiskFull.retry_may_help());
        assert!(!Error::Cancelled.retry_may_help());
    }

    #[test]
    fn disk_full_is_recognised() {
        let full = io::Error::from(io::ErrorKind::StorageFull);
        assert!(matches!(Error::io("/x", full), Error::DiskFull));
        let other = io::Error::from(io::ErrorKind::PermissionDenied);
        let error = Error::io("/x", other);
        assert!(matches!(error, Error::Io { .. }));
        assert!(error.source().is_some());
    }

    #[test]
    fn messages_are_sentences() {
        let samples = [
            Error::Http { status: 404 },
            Error::Http { status: 403 },
            Error::Http { status: 503 },
            Error::Http { status: 418 },
            Error::NotGguf,
            Error::DiskFull,
            Error::Cancelled,
            Error::Busy,
            Error::UnknownModel,
            Error::SizeMismatch { expected: 2, actual: 1 },
            Error::ChecksumMismatch { expected: "a".into(), actual: "b".into() },
        ];
        for error in samples {
            let text = error.to_string();
            assert!(text.ends_with('.'), "{text}");
            assert!(!text.contains("Error"), "{text}");
        }
    }
}
