//! File-system safety: detecting a workbook open in another application,
//! and replacing a file atomically.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::error::Error;

/// Owner files are tiny; anything larger is not one.
const MAX_LOCK_FILE_BYTES: u64 = 64 << 10;

/// Fails with [`Error::Busy`] when a spreadsheet application holds the
/// workbook open, as revealed by its lock ("owner") file next to it:
///
/// * Microsoft Excel (all platforms) creates `~$` + the file name. Office's
///   owner-file naming drops leading characters of long names (Word replaces
///   the first one or two characters with `~$`), so all three variants are
///   checked.
/// * `LibreOffice` and `OpenOffice` create `.~lock.` + the file name + `#`.
pub(crate) fn check_not_busy(path: &Path) -> Result<(), Error> {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return Ok(()) };
    let dir = path.parent().unwrap_or_else(|| Path::new(""));
    let mut candidates = vec![(format!("~${name}"), "Microsoft Excel")];
    for skip in 1..=2 {
        if let Some((index, _)) = name.char_indices().nth(skip) {
            candidates.push((format!("~${}", &name[index..]), "Microsoft Excel"));
        }
    }
    candidates.push((format!(".~lock.{name}#"), "LibreOffice"));
    for (candidate, app) in candidates {
        let lock = dir.join(&candidate);
        if let Ok(meta) = fs::metadata(&lock)
            && meta.is_file()
            && meta.len() <= MAX_LOCK_FILE_BYTES
        {
            return Err(Error::Busy { app: Some(app), lock_file: Some(lock) });
        }
    }
    Ok(())
}

/// Fails with [`Error::ReadOnly`] when the file is marked read-only.
pub(crate) fn check_writable(path: &Path) -> Result<fs::Metadata, Error> {
    let meta = fs::metadata(path).map_err(|e| Error::io("opening the workbook", e))?;
    if meta.permissions().readonly() {
        return Err(Error::ReadOnly);
    }
    Ok(meta)
}

/// Removes the temporary file unless the replacement completed.
struct TempGuard {
    path: Option<PathBuf>,
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            // Best effort: the original is untouched either way.
            let _ = fs::remove_file(path);
        }
    }
}

/// Replaces `path` with the bytes `write` produces, atomically: the data
/// goes to a uniquely named temporary file in the same directory (same
/// permissions as the original), is flushed and synced, and is then renamed
/// over the original; on Unix the directory is synced too. If anything
/// fails, the temporary file is removed and the original is left exactly
/// as it was.
///
/// Right before the rename the file is checked against `original` (the
/// metadata taken before it was read, see [`Identity`]): if someone else
/// changed it meanwhile, nothing is replaced and `Ok(false)` is returned so
/// the caller can redo its work from a fresh read.
///
/// `before_commit` runs right before that check (tests inject failures and
/// concurrent changes there).
pub(crate) fn replace_atomically(
    path: &Path,
    original: &fs::Metadata,
    write: impl FnOnce(BufWriter<File>) -> Result<BufWriter<File>, Error>,
    before_commit: impl FnOnce() -> io::Result<()>,
) -> Result<bool, Error> {
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let (temp_path, file) = create_temp(&dir, path)?;
    let mut guard = TempGuard { path: Some(temp_path.clone()) };
    file.set_permissions(original.permissions())
        .map_err(|e| Error::io("saving the workbook", e))?;
    let writer = write(BufWriter::with_capacity(256 << 10, file))?;
    let file = writer.into_inner().map_err(|e| Error::io("saving the workbook", e.into_error()))?;
    file.sync_all().map_err(|e| Error::io("saving the workbook", e))?;
    drop(file);
    before_commit().map_err(|e| Error::io("saving the workbook", e))?;
    let current = fs::metadata(path).map_err(|e| Error::io("saving the workbook", e))?;
    if Identity::of(&current) != Identity::of(original) {
        return Ok(false);
    }
    fs::rename(&temp_path, path).map_err(|e| Error::io("saving the workbook", e))?;
    guard.path = None;
    sync_dir(&dir);
    Ok(true)
}

/// What identifies a version of a file well enough to notice that someone
/// else wrote it: length, modification time and, on Unix, the device and
/// inode (applications that save by replacing the file change the inode).
/// A foreign write within the file system's timestamp resolution that keeps
/// the length and the inode cannot be noticed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64),
}

impl Identity {
    pub(crate) fn of(meta: &fs::Metadata) -> Identity {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Identity {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            inode: (meta.dev(), meta.ino()),
        }
    }
}

/// Resolves symbolic links so the real file is replaced (and its folder
/// checked for lock files), not the link. Hard links cannot be preserved:
/// an atomic replace gives the path a new file, and other names of the old
/// one keep the old content.
pub(crate) fn real_path(path: &Path) -> Result<PathBuf, Error> {
    fs::canonicalize(path).map_err(|e| Error::io("opening the workbook", e))
}

/// How long to wait for another append to the same workbook to finish.
pub(crate) const LOCK_WAIT: Duration = Duration::from_secs(15);

/// Exclusive access to a workbook for one read-modify-replace cycle.
///
/// Two levels: within this process, a registry of workbooks being written
/// (threads wait for each other); across processes, a lock on a sidecar
/// file next to the workbook (`.<name>.parsek-lock`), held for the cycle
/// and removed afterwards. On Unix the sidecar carries an advisory
/// `flock`; since the file is removed on release, a waiter that locked the
/// removed file notices that the path now names a different (or no) file
/// and tries again. On Windows the sidecar is opened exclusively and
/// deleted on close, which needs no advisory lock at all.
///
/// Applications that do not take part (Excel, `LibreOffice`) are covered by
/// their own lock files ([`check_not_busy`]) and by the identity check in
/// [`replace_atomically`].
pub(crate) struct WorkbookLock {
    path: PathBuf,
    sidecar: Option<(PathBuf, File)>,
}

static HELD: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static RELEASED: Condvar = Condvar::new();

impl WorkbookLock {
    /// Takes the lock for the workbook at `path` (a resolved path), waiting
    /// at most `wait`.
    ///
    /// # Errors
    ///
    /// [`Error::Busy`] after waiting in vain; [`Error::ReadOnly`] when the
    /// sidecar cannot be created.
    pub(crate) fn acquire(path: &Path, wait: Duration) -> Result<WorkbookLock, Error> {
        let deadline = Instant::now() + wait;
        let busy = || Error::Busy { app: None, lock_file: None };
        {
            let mut held = HELD.lock().map_err(|_| busy())?;
            while held.iter().any(|p| p == path) {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(busy());
                }
                held = RELEASED.wait_timeout(held, left).map_err(|_| busy())?.0;
            }
            held.push(path.to_path_buf());
        }
        let mut lock = WorkbookLock { path: path.to_path_buf(), sidecar: None };
        let sidecar = sidecar_path(path);
        loop {
            if let Some(file) = try_sidecar(&sidecar)? {
                lock.sidecar = Some((sidecar, file));
                return Ok(lock);
            }
            if Instant::now() >= deadline {
                return Err(busy());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for WorkbookLock {
    fn drop(&mut self) {
        if let Some((sidecar, file)) = self.sidecar.take() {
            // Removed while still locked, so nobody can lock this file and
            // believe it is current.
            if cfg!(unix) {
                let _ = fs::remove_file(&sidecar);
            }
            drop(file);
        }
        if let Ok(mut held) = HELD.lock() {
            held.retain(|p| p != &self.path);
        }
        RELEASED.notify_all();
    }
}

fn sidecar_path(path: &Path) -> PathBuf {
    let mut name = OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(".parsek-lock");
    path.with_file_name(name)
}

/// One attempt at the sidecar lock: `Ok(None)` when someone else holds it.
#[cfg(unix)]
fn try_sidecar(sidecar: &Path) -> Result<Option<File>, Error> {
    use std::os::unix::fs::MetadataExt as _;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(sidecar)
        .map_err(|e| Error::io("locking the workbook", e))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(e)) => return Err(Error::io("locking the workbook", e)),
    }
    // The previous holder may have removed the file after we opened it.
    let ours = file.metadata().map_err(|e| Error::io("locking the workbook", e))?;
    let current = fs::metadata(sidecar).ok();
    let same = current.is_some_and(|c| (c.dev(), c.ino()) == (ours.dev(), ours.ino()));
    Ok(same.then_some(file))
}

#[cfg(windows)]
fn try_sidecar(sidecar: &Path) -> Result<Option<File>, Error> {
    use std::os::windows::fs::OpenOptionsExt as _;
    /// `FILE_FLAG_DELETE_ON_CLOSE`.
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    match fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(DELETE_ON_CLOSE)
        .open(sidecar)
    {
        Ok(file) => Ok(Some(file)),
        // Sharing violation (held) or access denied (being deleted).
        Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) => Ok(None),
        Err(e) => Err(Error::io("locking the workbook", e)),
    }
}

fn create_temp(dir: &Path, path: &Path) -> Result<(PathBuf, File), Error> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let base = path.file_name().map(OsString::from).unwrap_or_default();
    for _ in 0..16 {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut name = OsString::from(".");
        name.push(&base);
        name.push(format!(".{}-{n}.parsek-tmp", std::process::id()));
        let candidate = dir.join(name);
        match fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(Error::io("saving the workbook", e)),
        }
    }
    Err(Error::io("saving the workbook", io::Error::other("no free temporary file name")))
}

/// Makes the rename durable. Failure only weakens durability after a power
/// loss, never consistency, so it is not reported.
#[cfg(unix)]
fn sync_dir(dir: &Path) {
    if let Ok(dir) = File::open(dir) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_: &Path) {}

/// Writes a new file that must not exist yet; removes it again if writing
/// fails.
pub(crate) fn create_new(
    path: &Path,
    write: impl FnOnce(BufWriter<File>) -> Result<BufWriter<File>, Error>,
) -> Result<(), Error> {
    let file = match fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(Error::AlreadyExists),
        Err(e) => return Err(Error::io("creating the workbook", e)),
    };
    let mut guard = TempGuard { path: Some(path.to_path_buf()) };
    let mut writer = write(BufWriter::new(file))?;
    writer.flush().map_err(|e| Error::io("creating the workbook", e))?;
    let file =
        writer.into_inner().map_err(|e| Error::io("creating the workbook", e.into_error()))?;
    file.sync_all().map_err(|e| Error::io("creating the workbook", e))?;
    guard.path = None;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        sync_dir(dir);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn detects_lock_files() {
        let dir = TempDir::new("locks");
        let book = dir.path().join("Invoices.xlsx");
        fs::write(&book, b"x").unwrap();
        assert!(check_not_busy(&book).is_ok());
        for (lock, app) in [
            ("~$Invoices.xlsx", "Microsoft Excel"),
            ("~$voices.xlsx", "Microsoft Excel"),
            (".~lock.Invoices.xlsx#", "LibreOffice"),
        ] {
            let lock_path = dir.path().join(lock);
            fs::write(&lock_path, b"owner").unwrap();
            match check_not_busy(&book) {
                Err(Error::Busy { app: Some(found), lock_file: Some(file) }) => {
                    assert_eq!(found, app);
                    assert_eq!(file, lock_path);
                }
                other => panic!("{lock}: {other:?}"),
            }
            fs::remove_file(lock_path).unwrap();
        }
    }

    #[test]
    fn atomic_replace_keeps_original_on_failure() {
        let dir = TempDir::new("atomic");
        let path = dir.path().join("book.xlsx");
        fs::write(&path, b"original").unwrap();
        let meta = fs::metadata(&path).unwrap();
        let result = replace_atomically(
            &path,
            &meta,
            |mut w| {
                w.write_all(b"new").unwrap();
                Ok(w)
            },
            || Err(io::Error::other("injected")),
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        // Someone else writes the file meanwhile: nothing is replaced.
        let result = replace_atomically(
            &path,
            &meta,
            |mut w| {
                w.write_all(b"new").unwrap();
                Ok(w)
            },
            || fs::write(&path, b"theirs!!"),
        );
        assert!(matches!(result, Ok(false)));
        assert_eq!(fs::read(&path).unwrap(), b"theirs!!");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        fs::write(&path, b"original").unwrap();
        let meta = fs::metadata(&path).unwrap();

        let result = replace_atomically(&path, &meta, |_| Err(Error::LayoutChanged), || Ok(()));
        assert!(matches!(result, Err(Error::LayoutChanged)));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

        let replaced = replace_atomically(
            &path,
            &meta,
            |mut w| {
                w.write_all(b"new").unwrap();
                Ok(w)
            },
            || Ok(()),
        )
        .unwrap();
        assert!(replaced);
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn workbook_locks_exclude_each_other_and_clean_up() {
        let dir = TempDir::new("lock");
        let path = dir.path().join("book.xlsx");
        fs::write(&path, b"x").unwrap();
        let lock = WorkbookLock::acquire(&path, Duration::from_millis(50)).unwrap();
        let other = path.clone();
        let waited = std::thread::spawn(move || {
            WorkbookLock::acquire(&other, Duration::from_millis(100)).map(|_| ())
        })
        .join()
        .unwrap();
        assert!(matches!(waited, Err(Error::Busy { .. })));
        // Another process is simulated by holding only the sidecar lock.
        drop(lock);
        let sidecar = sidecar_path(&path);
        assert!(!sidecar.exists());
        let foreign =
            fs::OpenOptions::new().create(true).truncate(false).write(true).open(&sidecar).unwrap();
        foreign.lock().unwrap();
        assert!(matches!(
            WorkbookLock::acquire(&path, Duration::from_millis(100)),
            Err(Error::Busy { .. })
        ));
        drop(foreign);
        let _ = fs::remove_file(&sidecar);
        drop(WorkbookLock::acquire(&path, Duration::from_millis(100)).unwrap());
        let names: Vec<_> =
            fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["book.xlsx"]);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_resolve_to_their_target() {
        let dir = TempDir::new("symlink");
        let real = dir.path().join("real.xlsx");
        fs::write(&real, b"x").unwrap();
        let link = dir.path().join("link.xlsx");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(real_path(&link).unwrap(), fs::canonicalize(&real).unwrap());
    }

    #[test]
    fn create_new_refuses_existing() {
        let dir = TempDir::new("create");
        let path = dir.path().join("a.xlsx");
        create_new(&path, Ok).unwrap();
        assert!(matches!(create_new(&path, Ok), Err(Error::AlreadyExists)));
        let other = dir.path().join("b.xlsx");
        assert!(create_new(&other, |_| Err(Error::LayoutChanged)).is_err());
        assert!(!other.exists());
    }
}
