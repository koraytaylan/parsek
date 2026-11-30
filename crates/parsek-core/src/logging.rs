//! Process-wide logging to standard error and a size-capped file in the log directory.
//!
//! Every line carries a UTC timestamp, the level and the target:
//!
//! ```text
//! 2026-03-14T09:26:53.589Z INFO  parsek_core::service: job #3 done: 2 rows in 4.1 s
//! ```
//!
//! * **Level.** `PARSEK_LOG` (`error`, `warn`, `info`, `debug`, `trace`;
//!   default `info`) sets the level of Parsek's own targets (`parsek*`).
//!   Third-party targets — notably `llama.cpp`, which is chatty — are held one
//!   level quieter unless the level is `trace`.
//! * **File.** `<log_dir>/parsek.log`, rotated to `parsek.log.old` (one
//!   generation) when it would exceed 2 MiB, so the logs never take more than
//!   about 4 MiB of disk.
//! * **Privacy.** Parsek logs metadata only — file names, counts, sizes,
//!   timings. Document text, extracted values and workbook cell contents are
//!   never logged above `trace`, so a log file attached to a bug report does
//!   not leak the user's invoices.
//! * **Robustness.** Logging never panics and never fails the caller: write
//!   errors are ignored (a full disk must not take the application down), a
//!   log directory that cannot be created leaves stderr logging in place.
//!
//! The timestamp is computed from [`SystemTime`] with the civil-from-days
//! algorithm by Howard Hinnant; no date/time crate is needed for UTC.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use log::{Level, LevelFilter, Log, Metadata, Record};

use crate::ServiceConfig;

/// Size at which the log file is rotated.
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
/// Name of the log file inside the log directory.
const LOG_FILE: &str = "parsek.log";

/// Installs the logger. Safe to call more than once; later calls are no-ops.
///
/// If another logger was installed first (by an embedding application), it is
/// left in place and this call does nothing.
pub fn init(config: &ServiceConfig) {
    static LOGGER: OnceLock<Logger> = OnceLock::new();
    let mut created = false;
    let logger = LOGGER.get_or_init(|| {
        created = true;
        let level = std::env::var("PARSEK_LOG").ok().and_then(|v| parse_level(&v));
        Logger::new(&config.log_dir, level.unwrap_or(LevelFilter::Info))
    });
    if created && log::set_logger(logger).is_ok() {
        log::set_max_level(logger.own_level);
    }
}

/// Parses a `PARSEK_LOG` value; `None` for anything unrecognised.
fn parse_level(value: &str) -> Option<LevelFilter> {
    match value.trim().to_ascii_lowercase().as_str() {
        "error" => Some(LevelFilter::Error),
        "warn" | "warning" => Some(LevelFilter::Warn),
        "info" => Some(LevelFilter::Info),
        "debug" => Some(LevelFilter::Debug),
        "trace" => Some(LevelFilter::Trace),
        "off" => Some(LevelFilter::Off),
        _ => None,
    }
}

/// The level applied to targets that are not Parsek's own.
fn third_party_level(own: LevelFilter) -> LevelFilter {
    match own {
        LevelFilter::Trace => LevelFilter::Trace,
        LevelFilter::Debug => LevelFilter::Info,
        LevelFilter::Info => LevelFilter::Warn,
        LevelFilter::Warn | LevelFilter::Error => LevelFilter::Error,
        LevelFilter::Off => LevelFilter::Off,
    }
}

struct Logger {
    own_level: LevelFilter,
    file: Mutex<Option<LogFile>>,
}

impl Logger {
    fn new(dir: &Path, own_level: LevelFilter) -> Self {
        let file = fs::create_dir_all(dir)
            .and_then(|()| LogFile::open(dir.join(LOG_FILE), MAX_LOG_BYTES))
            .map_err(|error| {
                let _ = writeln!(
                    io::stderr(),
                    "parsek: cannot write logs to {}: {error}",
                    dir.display()
                );
            })
            .ok();
        Self { own_level, file: Mutex::new(file) }
    }

    fn level_for(&self, target: &str) -> LevelFilter {
        if target.starts_with("parsek") {
            self.own_level
        } else {
            third_party_level(self.own_level)
        }
    }
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= self.level_for(metadata.target())
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format_line(SystemTime::now(), record.level(), record.target(), record.args());
        let _ = io::stderr().write_all(line.as_bytes());
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(file) = file.as_mut() {
            file.write(line.as_bytes());
        }
    }

    fn flush(&self) {
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(file) = file.as_mut() {
            let _ = file.file.flush();
        }
    }
}

/// One log line, terminated by a newline.
fn format_line(
    now: SystemTime,
    level: Level,
    target: &str,
    args: &std::fmt::Arguments<'_>,
) -> String {
    format!("{} {level:<5} {target}: {args}\n", timestamp(now))
}

/// The log file with size-capped rotation.
struct LogFile {
    path: PathBuf,
    file: File,
    size: u64,
    limit: u64,
}

impl LogFile {
    fn open(path: PathBuf, limit: u64) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let size = file.metadata()?.len();
        Ok(Self { path, file, size, limit })
    }

    /// Appends `bytes`, rotating first if the file would grow past the limit.
    /// Errors are swallowed: logging must never fail the application.
    fn write(&mut self, bytes: &[u8]) {
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if self.size > 0 && self.size.saturating_add(len) > self.limit {
            self.rotate();
        }
        if self.file.write_all(bytes).is_ok() {
            self.size = self.size.saturating_add(len);
        }
    }

    fn rotate(&mut self) {
        let mut old = self.path.clone().into_os_string();
        old.push(".old");
        // On Windows an open file cannot be renamed: release it first.
        if let Ok(placeholder) = null_file() {
            let previous = std::mem::replace(&mut self.file, placeholder);
            drop(previous);
        }
        let _ = fs::rename(&self.path, PathBuf::from(old));
        if let Ok(reopened) = Self::open(self.path.clone(), self.limit) {
            *self = reopened;
        }
    }
}

/// A file handle to park in [`LogFile::file`] while the real one is renamed.
fn null_file() -> io::Result<File> {
    if cfg!(windows) { File::open("NUL") } else { File::open("/dev/null") }
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` in UTC.
fn timestamp(now: SystemTime) -> String {
    let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs();
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        since.subsec_millis()
    )
}

/// Days since 1970-01-01 to a proleptic Gregorian `(year, month, day)`
/// (Howard Hinnant, `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, u32::try_from(month).unwrap_or(1), u32::try_from(day).unwrap_or(1))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn timestamps_are_utc_civil_dates() {
        assert_eq!(timestamp(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        // 2024-02-29 12:34:56.789 UTC (a leap day).
        let t = UNIX_EPOCH + Duration::from_millis(1_709_210_096_789);
        assert_eq!(timestamp(t), "2024-02-29T12:34:56.789Z");
        // 2000-03-01 (after a 400-year leap day).
        assert_eq!(civil_from_days(11_017), (2000, 3, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }

    #[test]
    fn levels() {
        assert_eq!(parse_level(" DEBUG "), Some(LevelFilter::Debug));
        assert_eq!(parse_level("loud"), None);
        assert_eq!(third_party_level(LevelFilter::Info), LevelFilter::Warn);
        assert_eq!(third_party_level(LevelFilter::Trace), LevelFilter::Trace);
        let dir = TempDir::new("log-levels");
        let logger = Logger::new(dir.path(), LevelFilter::Info);
        assert_eq!(logger.level_for("parsek_core::service"), LevelFilter::Info);
        assert_eq!(logger.level_for("llama.cpp"), LevelFilter::Warn);
    }

    #[test]
    fn line_format() {
        let line = format_line(UNIX_EPOCH, Level::Warn, "parsek_core", &format_args!("x {}", 1));
        assert_eq!(line, "1970-01-01T00:00:00.000Z WARN  parsek_core: x 1\n");
    }

    #[test]
    fn rotation_keeps_one_old_generation() {
        let dir = TempDir::new("log-rotate");
        let path = dir.path().join(LOG_FILE);
        let mut file = LogFile::open(path.clone(), 100).unwrap();
        file.write(&[b'a'; 60]);
        file.write(&[b'b'; 60]);
        assert_eq!(fs::read(&path).unwrap(), [b'b'; 60]);
        let old = dir.path().join("parsek.log.old");
        assert_eq!(fs::read(&old).unwrap(), [b'a'; 60]);
        file.write(&[b'c'; 60]);
        assert_eq!(fs::read(&old).unwrap(), [b'b'; 60]);
        assert_eq!(fs::read(&path).unwrap(), [b'c'; 60]);
        // A single oversized line still goes into a fresh file.
        file.write(&[b'd'; 300]);
        assert_eq!(fs::read(&path).unwrap().len(), 300);
    }

    #[test]
    fn logger_writes_to_file() {
        let dir = TempDir::new("log-file");
        let logger = Logger::new(dir.path(), LevelFilter::Info);
        logger.log(
            &Record::builder()
                .level(Level::Info)
                .target("parsek_core")
                .args(format_args!("hello"))
                .build(),
        );
        logger.log(
            &Record::builder()
                .level(Level::Info)
                .target("llama.cpp")
                .args(format_args!("x"))
                .build(),
        );
        logger.flush();
        let text = fs::read_to_string(dir.path().join(LOG_FILE)).unwrap();
        assert!(text.ends_with("INFO  parsek_core: hello\n"), "{text}");
        assert_eq!(text.lines().count(), 1);
    }
}
