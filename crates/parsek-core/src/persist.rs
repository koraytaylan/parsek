//! Crash-safe JSON files: atomic replacement on save, quarantine on corruption.
//!
//! The settings file and the append ledger are small documents rewritten as a
//! whole. Writing them in place would leave a truncated file behind if the
//! process died mid-write, so every save goes to a temporary sibling that is
//! flushed to disk and then renamed over the original (atomic on every
//! supported platform when both live in the same directory).
//!
//! A file that exists but cannot be parsed is never silently overwritten: it is
//! renamed to `<name>.bad` (replacing an older `.bad`) so the user's data can
//! still be recovered by hand, and the caller starts from defaults.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

/// Files larger than this are treated as corrupt instead of being parsed.
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// The outcome of [`load`].
#[derive(Debug)]
pub(crate) struct Loaded<T> {
    /// The parsed value, or the default.
    pub(crate) value: T,
    /// Set when the file existed but could not be used; user-presentable.
    pub(crate) problem: Option<String>,
}

/// Reads and parses `path`. A missing file yields the default silently; an
/// unreadable or unparsable one yields the default plus a problem description
/// (and, if it could be parsed but not read as `T`, is moved to `.bad`).
pub(crate) fn load<T: DeserializeOwned + Default>(path: &Path, what: &str) -> Loaded<T> {
    let bytes = match read_bounded(path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Loaded { value: T::default(), problem: None },
        Err(error) => {
            return Loaded {
                value: T::default(),
                problem: Some(format!("The {what} could not be read ({error}); using defaults.")),
            };
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => Loaded { value, problem: None },
        Err(error) => {
            let backup = sibling(path, ".bad");
            let kept = match fs::rename(path, &backup) {
                Ok(()) => format!(" The damaged file was kept as {}.", backup.display()),
                Err(_) => String::new(),
            };
            log::warn!("{} is not valid ({error})", path.display());
            Loaded {
                value: T::default(),
                problem: Some(format!("The {what} file was damaged and has been reset.{kept}")),
            }
        }
    }
}

/// Reads at most [`MAX_FILE_BYTES`]; `Ok(None)` when the file does not exist.
fn read_bounded(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::metadata(path) {
        Ok(meta) if meta.len() > MAX_FILE_BYTES => {
            Err(io::Error::new(io::ErrorKind::InvalidData, "the file is unreasonably large"))
        }
        Ok(_) => fs::read(path).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Serialises `value` as pretty JSON and atomically replaces `path` with it.
pub(crate) fn save<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    write_atomic(path, &bytes)
}

/// Atomically replaces `path` with `bytes` (temporary sibling, `sync_all`, rename).
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = sibling(path, &format!(".{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// `path` with `suffix` appended to its file name.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name: OsString = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    #[derive(Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Doc {
        n: u32,
    }

    #[test]
    fn round_trip_and_missing_file() {
        let dir = TempDir::new("persist");
        let path = dir.path().join("sub").join("doc.json");
        let loaded: Loaded<Doc> = load(&path, "doc");
        assert_eq!((loaded.value, loaded.problem), (Doc::default(), None));
        save(&path, &Doc { n: 7 }).unwrap();
        let loaded: Loaded<Doc> = load(&path, "doc");
        assert_eq!(loaded.value, Doc { n: 7 });
        assert!(loaded.problem.is_none());
        // No temporary files are left behind.
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn corrupt_file_is_quarantined() {
        let dir = TempDir::new("persist-bad");
        let path = dir.path().join("doc.json");
        fs::write(&path, b"{ not json").unwrap();
        let loaded: Loaded<Doc> = load(&path, "doc");
        assert_eq!(loaded.value, Doc::default());
        assert!(loaded.problem.unwrap().contains("damaged"));
        assert!(!path.exists());
        assert_eq!(fs::read(dir.path().join("doc.json.bad")).unwrap(), b"{ not json");
    }
}
