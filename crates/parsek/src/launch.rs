//! Paths handed to the application from outside: command-line arguments and
//! the operating system's "open these files" requests.
//!
//! `parsek invoice.pdf workbook.xlsx` (and "Open with" on Windows and Linux,
//! which launches the executable with the files as arguments) queues the
//! arguments exactly as if they had been dropped on the window; on macOS the
//! same files arrive as `file://` URLs through the application delegate. Both
//! are turned into absolute paths here, as pure functions, and handed to the
//! service, which classifies them.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The paths named by command-line arguments (without the program name).
///
/// Arguments starting with `-` are options, which Parsek has none of, and are
/// ignored (macOS adds `-psn_…` when launched from older Finders) until a
/// `--` argument, after which every argument is a path. `file://` URLs are
/// accepted (Linux desktop environments pass them for `%U`). Relative paths
/// are resolved against `cwd`, because the service may resolve them later
/// from a different directory.
pub(crate) fn paths_from_args(
    args: impl IntoIterator<Item = OsString>,
    cwd: &Path,
) -> Vec<PathBuf> {
    let mut options_ended = false;
    let mut paths = Vec::new();
    for arg in args {
        if arg.is_empty() {
            continue;
        }
        if !options_ended {
            if arg == "--" {
                options_ended = true;
                continue;
            }
            if arg.to_string_lossy().starts_with('-') {
                continue;
            }
        }
        let path = match arg.to_str().filter(|text| text.starts_with("file://")) {
            Some(url) => match path_from_url(url) {
                Some(path) => path,
                None => continue,
            },
            None => PathBuf::from(arg),
        };
        paths.push(if path.is_absolute() { path } else { cwd.join(path) });
    }
    paths
}

/// The local path of a `file://` URL, or `None` for anything else (other
/// schemes, remote hosts, malformed percent-encoding).
pub(crate) fn path_from_url(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    // `file:///path` and `file://localhost/path` are local; other hosts are not.
    let path = if rest.starts_with('/') { rest } else { rest.strip_prefix("localhost")? };
    if !path.starts_with('/') {
        return None;
    }
    let bytes = percent_decode(path)?;
    bytes_to_path(bytes)
}

/// Decodes `%XX` escapes; `None` when an escape is malformed.
fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut input = text.bytes();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let high = hex_value(input.next()?)?;
            let low = hex_value(input.next()?)?;
            bytes.push(high << 4 | low);
        } else {
            bytes.push(byte);
        }
    }
    Some(bytes)
}

fn hex_value(digit: u8) -> Option<u8> {
    char::from(digit).to_digit(16).and_then(|value| u8::try_from(value).ok())
}

#[cfg(unix)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "same signature as the non-Unix variant, which can fail"
)]
fn bytes_to_path(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt as _;
    Some(PathBuf::from(OsString::from_vec(bytes)))
}

#[cfg(not(unix))]
fn bytes_to_path(bytes: Vec<u8>) -> Option<PathBuf> {
    let text = String::from_utf8(bytes).ok()?;
    // `file:///C:/x` names `C:/x`.
    let text = match text.as_bytes() {
        [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => text[1..].to_owned(),
        _ => text,
    };
    Some(PathBuf::from(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only the Unix tests below need it.
    #[cfg(unix)]
    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[cfg(unix)]
    #[test]
    fn arguments_become_absolute_paths() {
        let cwd = Path::new("/work");
        assert_eq!(
            paths_from_args(args(&["a.pdf", "/abs/b.xlsx", "dir/"]), cwd),
            [PathBuf::from("/work/a.pdf"), "/abs/b.xlsx".into(), "/work/dir/".into()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn options_are_ignored_until_double_dash() {
        let cwd = Path::new("/work");
        assert_eq!(
            paths_from_args(args(&["-psn_0_12345", "--verbose", "", "--", "-odd.pdf", "--"]), cwd),
            [PathBuf::from("/work/-odd.pdf"), "/work/--".into()]
        );
        assert!(paths_from_args(args(&[]), cwd).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn file_url_arguments_are_decoded() {
        let cwd = Path::new("/work");
        assert_eq!(
            paths_from_args(args(&["file:///tmp/My%20Bill.pdf", "file://example.com/x"]), cwd),
            [PathBuf::from("/tmp/My Bill.pdf")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn urls_decode_to_local_paths() {
        assert_eq!(path_from_url("file:///a/b.pdf"), Some("/a/b.pdf".into()));
        assert_eq!(path_from_url("file://localhost/a%2Fb.pdf"), Some("/a/b.pdf".into()));
        assert_eq!(
            path_from_url("file:///Users/x/Rechnung%20M%C3%A4rz.pdf"),
            Some("/Users/x/Rechnung März.pdf".into())
        );
    }

    #[test]
    fn non_local_or_malformed_urls_are_rejected() {
        assert_eq!(path_from_url("https://example.com/a.pdf"), None);
        assert_eq!(path_from_url("file://server/share/a.pdf"), None);
        assert_eq!(path_from_url("file://localhost"), None);
        assert_eq!(path_from_url("file:///a%2"), None);
        assert_eq!(path_from_url("file:///a%zz"), None);
        assert_eq!(path_from_url("/plain/path"), None);
    }
}
