//! The error returned when the service cannot start.

use std::fmt;
use std::path::PathBuf;

/// Failure to start the service.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The platform's per-user directories could not be determined.
    NoHomeDirectory,
    /// A directory or file the service needs could not be created or read.
    Io(std::io::Error),
    /// A directory the service needs could not be created.
    Directory {
        /// The directory.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHomeDirectory => {
                f.write_str("the user's home directory could not be determined")
            }
            Self::Io(error) => write!(f, "{error}"),
            Self::Directory { path, source } => {
                write!(f, "the folder {} could not be created: {source}", path.display())
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NoHomeDirectory => None,
            Self::Io(source) | Self::Directory { source, .. } => Some(source),
        }
    }
}
