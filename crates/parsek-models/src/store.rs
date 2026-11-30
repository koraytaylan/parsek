//! The on-disk model store.
//!
//! # Layout
//!
//! Everything lives flat in one directory:
//!
//! ```text
//! <root>/custom.json                 user-added models (atomic rewrites)
//! <root>/<id>.gguf                   an installed, verified model
//! <root>/<id>.gguf.part              an interrupted download
//! <root>/<id>.gguf.part.json         what is known about the .part (URL, ETag)
//! <root>/<id>.gguf.lock              advisory lock file (empty, only while busy)
//! ```
//!
//! File names are built only from validated identifiers (see
//! [`ModelSpec::id`]), never from URLs or other untrusted text, so no input can
//! escape the directory or hit a name Windows reserves.
//!
//! # Concurrency
//!
//! A model can be downloaded or removed by one caller at a time: the second
//! caller gets [`Error::Busy`]. Within a process this is a lock map keyed by
//! file path; across processes sharing the directory it is additionally an
//! advisory file lock (`flock`/`LockFileEx`) on `<id>.gguf.lock`, which the
//! operating system releases when its holder dies, so a crash never leaves a
//! stale lock. Where the file system does not support locks the cross-process
//! guard silently degrades to the in-process one. `custom.json` is protected
//! within the process only.

use std::collections::HashSet;
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::catalog::{ModelSpec, catalog, is_sha256_hex, is_valid_id};
use crate::config::Config;
use crate::custom;
use crate::download::{self, Paths, Phase, Progress, write_atomic};
use crate::error::Error;
use crate::http::Client;
use crate::url::{parse_model_url, parse_transport};

const CUSTOM_FILE: &str = "custom.json";
/// Name used by [`Store::path`] for models whose identifier is unusable.
const INVALID_PATH_NAME: &str = "invalid-model-id";

/// Where a model is on its way to disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Complete, verified and ready to use.
    Installed,
    /// An interrupted download can be resumed.
    Partial {
        /// Bytes already on disk.
        bytes: u64,
    },
    /// Nothing on disk.
    Missing,
}

/// Paths currently being downloaded or removed by this process.
static ACTIVE: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Exclusive right to download or remove one model. Released on drop.
struct ModelLock {
    key: PathBuf,
    file: Option<File>,
    lock_path: PathBuf,
}

impl ModelLock {
    fn acquire(paths: &Paths) -> Result<ModelLock, Error> {
        let key = paths.final_path.clone();
        if !lock_ignoring_poison(&ACTIVE).insert(key.clone()) {
            return Err(Error::Busy);
        }
        // From here on `Drop` releases the in-process claim on every exit path.
        let mut lock = ModelLock { key, file: None, lock_path: lock_path(&paths.final_path) };
        // The file lock is advisory and only matters across processes.
        match File::create(&lock.lock_path) {
            Ok(file) => match file.try_lock() {
                Ok(()) => lock.file = Some(file),
                Err(TryLockError::WouldBlock) => return Err(Error::Busy),
                Err(TryLockError::Error(error)) => {
                    log::debug!("file locks unavailable for {}: {error}", lock.lock_path.display());
                }
            },
            Err(error) => {
                log::debug!("cannot create {}: {error}", lock.lock_path.display());
            }
        }
        Ok(lock)
    }
}

impl Drop for ModelLock {
    fn drop(&mut self) {
        if self.file.take().is_some() {
            // Deleted while still locked so a competitor cannot lock the old
            // file; on Windows an open file cannot be deleted and stays behind
            // as an empty file.
            let _ = fs::remove_file(&self.lock_path);
        }
        lock_ignoring_poison(&ACTIVE).remove(&self.key);
    }
}

fn lock_path(final_path: &Path) -> PathBuf {
    let mut name = final_path.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

/// Locks a mutex whose protected data stays valid even if a holder panicked.
fn lock_ignoring_poison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Serialize, Deserialize, Default)]
struct CustomFile {
    models: Vec<ModelSpec>,
}

/// A directory of model files plus the catalog and the user's custom models.
///
/// All methods take `&self` and may be called from several threads; blocking
/// ones are meant to run on a worker thread.
pub struct Store {
    root: PathBuf,
    config: Config,
    client: Client,
    custom_lock: Mutex<()>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("root", &self.root).finish_non_exhaustive()
    }
}

impl Store {
    /// Opens (creating it if necessary) the store in `root`.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the directory cannot be created, [`Error::DiskFull`]
    /// when there is no space to create it.
    pub fn open(root: impl Into<PathBuf>) -> Result<Store, Error> {
        Store::open_with(root, Config::default())
    }

    pub(crate) fn open_with(root: impl Into<PathBuf>, config: Config) -> Result<Store, Error> {
        let root = root.into();
        fs::create_dir_all(&root).map_err(|e| Error::io(&root, e))?;
        let root = std::path::absolute(&root).unwrap_or(root);
        let client = Client::new(&config);
        Ok(Store { root, config, client, custom_lock: Mutex::new(()) })
    }

    /// The directory this store keeps its files in.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The catalog models followed by the user's custom models, in the order
    /// they were added.
    ///
    /// Entries of `custom.json` that are malformed, unsafe or collide with a
    /// catalog identifier are skipped (and logged) rather than failing the call.
    #[must_use]
    pub fn models(&self) -> Vec<ModelSpec> {
        let mut models = catalog().to_vec();
        let _guard = lock_ignoring_poison(&self.custom_lock);
        match self.read_custom() {
            Ok(custom) => models.extend(custom),
            Err(error) => log::warn!("ignoring {CUSTOM_FILE}: {error}"),
        }
        models
    }

    /// Adds a custom model from a direct link to a single `.gguf` file.
    ///
    /// Hugging Face file-page addresses (`.../blob/<revision>/<file>.gguf`) are
    /// accepted and rewritten to the raw-file form; a floating revision such as
    /// `main` is pinned to the commit the server reports. The server is asked
    /// for the file's size (and, on Hugging Face, its SHA-256) and the first four
    /// bytes are checked for the GGUF header, so a wrong link is refused before
    /// anything is stored. The result is saved in `custom.json`; adding an
    /// address that is already known (a catalog model or an earlier custom
    /// model, after pinning) returns the existing entry. Nothing is downloaded.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidUrl`] for an unacceptable address (not https, credentials,
    /// not a `.gguf`, a multi-part split, no size reported); [`Error::NotGguf`]
    /// when the file is not a GGUF model; [`Error::Http`] and [`Error::Network`]
    /// when the server cannot be asked; [`Error::Io`] / [`Error::DiskFull`] when
    /// `custom.json` cannot be written.
    pub fn add_custom(&self, url: &str) -> Result<ModelSpec, Error> {
        let mut parsed = parse_model_url(url, self.config.allow_loopback_http)?;
        let file_name = parsed.file_name().ok_or_else(|| {
            Error::invalid_url("The web address must point to a .gguf model file.")
        })?;
        if let Some(existing) = self.models().into_iter().find(|m| m.url == parsed.to_url()) {
            return Ok(existing);
        }
        let probe = custom::probe(&self.client, &parsed.to_url())?;
        if let Some(commit) = &probe.commit {
            custom::pin_revision(&mut parsed, commit);
        }

        let _guard = lock_ignoring_poison(&self.custom_lock);
        let mut index = self.read_custom_or_quarantine()?;
        let pinned = parsed.to_url();
        if let Some(existing) = catalog().iter().chain(&index).find(|m| m.url == pinned) {
            return Ok(existing.clone());
        }
        let base = custom::derive_id(&file_name);
        let id = custom::unique_id(&base, |candidate| {
            catalog().iter().chain(&index).any(|m| m.id == candidate)
        });
        let spec = custom::make_spec(id, &parsed, &file_name, &probe);
        index.push(spec.clone());
        self.write_custom(&index)?;
        Ok(spec)
    }

    /// Where `spec` is on its way to disk.
    ///
    /// [`State::Installed`] means the final file exists and has the promised
    /// size; its content was verified before it was given that name and is not
    /// hashed again.
    #[must_use]
    pub fn state(&self, spec: &ModelSpec) -> State {
        let Some(paths) = self.paths(spec) else { return State::Missing };
        let installed = fs::metadata(&paths.final_path)
            .is_ok_and(|m| m.is_file() && m.len() == spec.size_bytes);
        if installed {
            return State::Installed;
        }
        match fs::metadata(&paths.part) {
            Ok(m) if m.is_file() && m.len() > 0 => State::Partial { bytes: m.len() },
            _ => State::Missing,
        }
    }

    /// The path of the model's final file; it exists exactly when
    /// [`state`](Store::state) is [`State::Installed`].
    ///
    /// For a spec whose identifier is not a valid file-name stem the path is a
    /// name inside the store that never exists, never a path derived from it.
    #[must_use]
    pub fn path(&self, spec: &ModelSpec) -> PathBuf {
        self.paths(spec).map_or_else(|| self.root.join(INVALID_PATH_NAME), |paths| paths.final_path)
    }

    /// Downloads the model, resuming an earlier partial download, and returns
    /// the path of the verified file. Blocks until done.
    ///
    /// Already installed models return immediately. The download is resumable
    /// and verified end to end, retries transient failures by itself and can be
    /// stopped by setting `cancel`; see the [`download`](crate::download)
    /// module documentation for the exact guarantees.
    ///
    /// `progress` is called at the start, about ten times per second while
    /// bytes arrive, when the last byte has arrived and when the final checks
    /// start.
    ///
    /// # Errors
    ///
    /// [`Error::Busy`] if this model is already being downloaded;
    /// [`Error::UnknownModel`] if `spec` is not a usable description;
    /// [`Error::InvalidUrl`], [`Error::Network`], [`Error::Http`] for transport
    /// problems; [`Error::SizeMismatch`], [`Error::ChecksumMismatch`] and
    /// [`Error::NotGguf`] when the received file is wrong (the partial file is
    /// deleted); [`Error::DiskFull`] and [`Error::Io`] for disk problems;
    /// [`Error::Cancelled`] when `cancel` was set (the partial file is kept).
    pub fn download(
        &self,
        spec: &ModelSpec,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<PathBuf, Error> {
        let paths = self.paths(spec).ok_or(Error::UnknownModel)?;
        self.check_downloadable(spec)?;
        let _lock = ModelLock::acquire(&paths)?;
        if self.state(spec) == State::Installed {
            progress(Progress {
                received_bytes: spec.size_bytes,
                total_bytes: spec.size_bytes,
                phase: Phase::Downloading,
            });
            return Ok(paths.final_path);
        }
        download::download(&self.client, &self.config, spec, &paths, cancel, progress)?;
        Ok(paths.final_path)
    }

    /// Deletes the model's final and partial files and, for a custom model,
    /// forgets it. Removing something that is not there succeeds.
    ///
    /// # Errors
    ///
    /// [`Error::Busy`] while the model is being downloaded;
    /// [`Error::UnknownModel`] for an unusable `spec`; [`Error::Io`] when a
    /// file cannot be deleted (for instance because another program has it
    /// open on Windows).
    pub fn remove(&self, spec: &ModelSpec) -> Result<(), Error> {
        let paths = self.paths(spec).ok_or(Error::UnknownModel)?;
        let _lock = ModelLock::acquire(&paths)?;
        let sidecar_tmp = {
            let mut name = paths.sidecar.as_os_str().to_owned();
            name.push(".tmp");
            PathBuf::from(name)
        };
        for path in [&paths.final_path, &paths.part, &paths.sidecar, &sidecar_tmp] {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(Error::io(path, error)),
            }
        }
        if spec.custom {
            let _guard = lock_ignoring_poison(&self.custom_lock);
            let mut index = self.read_custom_or_quarantine()?;
            let before = index.len();
            index.retain(|m| m.id != spec.id);
            if index.len() != before {
                self.write_custom(&index)?;
            }
        }
        Ok(())
    }

    fn paths(&self, spec: &ModelSpec) -> Option<Paths> {
        is_valid_id(&spec.id).then(|| Paths::new(&self.root, &spec.id))
    }

    /// Rejects descriptions that could not be downloaded safely.
    fn check_downloadable(&self, spec: &ModelSpec) -> Result<(), Error> {
        let digest_ok = spec.sha256.as_deref().is_none_or(is_sha256_hex);
        if spec.size_bytes == 0 || !digest_ok {
            return Err(Error::UnknownModel);
        }
        parse_transport(&spec.url, self.config.allow_loopback_http)?;
        Ok(())
    }

    fn custom_path(&self) -> PathBuf {
        self.root.join(CUSTOM_FILE)
    }

    /// Reads `custom.json`, dropping entries that fail validation.
    fn read_custom(&self) -> Result<Vec<ModelSpec>, io::Error> {
        let bytes = match fs::read(self.custom_path()) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let file: CustomFile = serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let mut seen = HashSet::new();
        let models = file
            .models
            .into_iter()
            .filter_map(|mut spec| {
                spec.custom = true;
                let reason = self.custom_entry_problem(&spec, &mut seen);
                if let Some(reason) = reason {
                    log::warn!("skipping custom model {:?}: {reason}", spec.id);
                    None
                } else {
                    Some(spec)
                }
            })
            .collect();
        Ok(models)
    }

    fn custom_entry_problem(
        &self,
        spec: &ModelSpec,
        seen: &mut HashSet<String>,
    ) -> Option<&'static str> {
        if !is_valid_id(&spec.id) {
            Some("invalid identifier")
        } else if catalog().iter().any(|m| m.id == spec.id) || !seen.insert(spec.id.clone()) {
            Some("duplicate identifier")
        } else if spec.size_bytes == 0 {
            Some("zero size")
        } else if !spec.sha256.as_deref().is_none_or(is_sha256_hex) {
            Some("malformed digest")
        } else if parse_transport(&spec.url, self.config.allow_loopback_http).is_err() {
            Some("unacceptable URL")
        } else {
            None
        }
    }

    /// Like [`read_custom`](Store::read_custom) for callers about to rewrite the
    /// file: an unreadable `custom.json` is moved aside to `custom.json.bad`
    /// (so the user's entries are not destroyed) and an empty list returned.
    fn read_custom_or_quarantine(&self) -> Result<Vec<ModelSpec>, Error> {
        match self.read_custom() {
            Ok(models) => Ok(models),
            Err(error) if error.kind() != io::ErrorKind::InvalidData => {
                Err(Error::io(self.custom_path(), error))
            }
            Err(error) => {
                log::warn!("moving unreadable {CUSTOM_FILE} aside: {error}");
                let backup = self.root.join(format!("{CUSTOM_FILE}.bad"));
                fs::rename(self.custom_path(), &backup)
                    .map_err(|e| Error::io(self.custom_path(), e))?;
                Ok(Vec::new())
            }
        }
    }

    fn write_custom(&self, models: &[ModelSpec]) -> Result<(), Error> {
        let file = CustomFile { models: models.to_vec() };
        let bytes = serde_json::to_vec_pretty(&file)
            .map_err(|e| Error::io(self.custom_path(), io::Error::other(e)))?;
        write_atomic(&self.custom_path(), &bytes)
    }
}
