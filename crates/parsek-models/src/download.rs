//! Resumable, verified download of one model file.
//!
//! # Guarantees
//!
//! * **The final file is never half-written.** Bytes go to `<file>.part`; only
//!   a file whose size, GGUF header and SHA-256 all check out is renamed to its
//!   final name (an atomic rename on the same directory, after `sync_all`).
//!   A crash or kill at any point leaves either no final file or a complete,
//!   verified one, plus at worst a resumable `.part`.
//! * **Resumption is safe.** `<file>.part.json` records the URL, the promised
//!   size and the `ETag` of the bytes in the `.part`. A resumed request sends
//!   `Range: bytes=N-` guarded by `If-Range: <etag>`; the response is checked
//!   again (the CDN in front of Hugging Face is observed to answer `206` even to
//!   a wrong `If-Range`, so its `ETag` and `Content-Range` are compared
//!   explicitly). Anything inconsistent — a `200` to a range request, another
//!   `ETag`, a `Content-Range` that does not start at `N`, a `416` that does
//!   not mean "already complete" — discards the partial and starts over.
//!   Without a validator (no `ETag` and no known digest) resuming is not
//!   attempted at all.
//! * **The digest is computed while downloading.** On resume the bytes already
//!   on disk are hashed first (reported as [`Phase::Verifying`]); after the
//!   last byte only the size, the header and the digest comparison remain.
//! * **Bounded retries.** Connection resets, timeouts, 5xx and 429 are retried
//!   with exponential backoff (a server's `Retry-After` is honoured up to a
//!   cap), each time resuming from the bytes on disk. Retries are counted per
//!   run of consecutive failures; an attempt that downloads at least a
//!   threshold of new bytes resets the count, so a flaky but progressing
//!   transfer of many gigabytes completes while a dead one fails promptly.
//! * **Cancellation** is checked before every request, between chunks
//!   (256 KiB at most), while hashing and during backoff sleeps. The partial
//!   file is kept. When the server is completely silent the latency is bounded
//!   by the idle timeout instead.
//!
//! # Progress
//!
//! The callback is called at the start, at most about ten times per second
//! while data flows, when the last byte has arrived, and when verification
//! starts. Within a run `received_bytes` never decreases, with one exception:
//! when the server forces a restart from scratch the counter returns to zero.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ureq::http::Method;

use crate::catalog::ModelSpec;
use crate::config::Config;
use crate::error::Error;
use crate::http::{Client, Reply, map_read_error};

/// The first four bytes of every GGUF file.
const GGUF_MAGIC: &[u8; 4] = b"GGUF";
/// Size of the buffer between network and disk; also the cancellation granularity.
const CHUNK: usize = 256 * 1024;
/// Minimum time between two throttled progress calls.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// Granularity of cancellable sleeps.
const SLEEP_SLICE: Duration = Duration::from_millis(50);

/// What a [`Progress`] report is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Bytes are being received (or, at the very start of a resumed download,
    /// the count of bytes already on disk).
    Downloading,
    /// Bytes already on disk are being hashed, or the finished file is being
    /// checked.
    Verifying,
}

/// A progress report passed to the callback of
/// [`Store::download`](crate::Store::download).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    /// Bytes of the file that are on disk and, in the verifying phase of a
    /// resume, hashed so far.
    pub received_bytes: u64,
    /// The complete size of the file.
    pub total_bytes: u64,
    /// What is happening.
    pub phase: Phase,
}

/// The paths a download works with, all next to each other.
#[derive(Clone, Debug)]
pub(crate) struct Paths {
    pub(crate) final_path: PathBuf,
    pub(crate) part: PathBuf,
    pub(crate) sidecar: PathBuf,
}

impl Paths {
    pub(crate) fn new(root: &Path, id: &str) -> Paths {
        let file = format!("{id}.gguf");
        Paths {
            final_path: root.join(&file),
            part: root.join(format!("{file}.part")),
            sidecar: root.join(format!("{file}.part.json")),
        }
    }
}

/// What is known about the bytes in the `.part` file.
#[derive(Debug, Serialize, Deserialize)]
struct PartMeta {
    url: String,
    size: u64,
    etag: Option<String>,
}

/// Downloads `spec` into `paths`, resuming and verifying.
///
/// The caller holds the per-model lock.
pub(crate) fn download(
    client: &Client,
    config: &Config,
    spec: &ModelSpec,
    paths: &Paths,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
) -> Result<(), Error> {
    let mut job = Job {
        client,
        config,
        spec,
        paths,
        cancel,
        progress,
        last_report: None,
        retry_after: None,
        live: None,
    };
    job.run()
}

struct Job<'a> {
    client: &'a Client,
    config: &'a Config,
    spec: &'a ModelSpec,
    paths: &'a Paths,
    cancel: &'a AtomicBool,
    progress: &'a mut dyn FnMut(Progress),
    last_report: Option<Instant>,
    /// Set by an attempt that failed with a status carrying `Retry-After`.
    retry_after: Option<Duration>,
    /// Hash of the bytes this run has written to the `.part`.
    live: Option<Live>,
}

/// The digest state of the first `len` bytes of the `.part`.
struct Live {
    hasher: Sha256,
    len: u64,
}

/// Collects the first bytes of a stream and checks them against the GGUF magic.
struct MagicCheck {
    matched: usize,
}

impl MagicCheck {
    /// Feeds bytes; `false` as soon as one differs from the magic.
    fn feed(&mut self, bytes: &[u8]) -> bool {
        for &byte in bytes {
            if self.matched == GGUF_MAGIC.len() {
                return true;
            }
            if byte != GGUF_MAGIC[self.matched] {
                return false;
            }
            self.matched += 1;
        }
        true
    }
}

impl Job<'_> {
    fn expected(&self) -> u64 {
        self.spec.size_bytes
    }

    fn run(&mut self) -> Result<(), Error> {
        let policy = &self.config.retry;
        let mut failures = 0u32;
        loop {
            self.check_cancel()?;
            let before = part_len(&self.paths.part);
            let error = match self.attempt() {
                Ok(()) => return Ok(()),
                Err(error) => error,
            };
            if !error.retry_may_help() {
                return Err(error);
            }
            let gained = part_len(&self.paths.part).saturating_sub(before);
            if gained >= policy.progress_threshold {
                failures = 0;
            }
            failures += 1;
            if failures > policy.max_stalled_attempts {
                return Err(error);
            }
            let delay = match self.retry_after.take() {
                Some(requested) if requested > policy.retry_after_cap => return Err(error),
                Some(requested) => requested,
                None => policy.backoff(failures),
            };
            log::info!("download of {} failed ({error}); retrying in {delay:?}", self.spec.id);
            self.sleep(delay)?;
        }
    }

    /// One pass: prepare, request, stream, verify, publish.
    fn attempt(&mut self) -> Result<(), Error> {
        self.retry_after = None;
        let mut meta = self.load_meta();
        let on_disk = self.resumable_len(meta.as_ref());
        // Within one run the hash of what this process wrote is still valid, so
        // a retry does not re-read gigabytes; a fresh process hashes the part.
        let mut live = match self.live.take() {
            Some(live) if live.len == on_disk => live,
            _ => {
                let mut hasher = Sha256::new();
                let len = if on_disk > 0 { self.rehash_part(&mut hasher, on_disk)? } else { 0 };
                Live { hasher, len }
            }
        };
        if live.len == 0 {
            meta = None;
        }
        self.report_now(live.len, Phase::Downloading);
        let outcome = self.exchange(&mut live, meta);
        self.live = Some(live);
        outcome
    }

    /// Requests the bytes after `live.len`, streams them to the `.part`, then
    /// verifies and publishes the file.
    fn exchange(&mut self, live: &mut Live, mut meta: Option<PartMeta>) -> Result<(), Error> {
        let total = self.expected();
        let mut restarts = 0;
        let mut reply = loop {
            self.check_cancel()?;
            let reply = self.request(live.len, meta.as_ref())?;
            match self.classify(&reply, live.len, meta.as_ref())? {
                Next::Stream => break reply,
                Next::StreamFromStart => {
                    log::info!("restarting download of {} from the beginning", self.spec.id);
                    self.discard();
                    *live = Live { hasher: Sha256::new(), len: 0 };
                    self.report_now(0, Phase::Downloading);
                    break reply;
                }
                Next::Complete => return self.finish(live.hasher.clone(), total),
                Next::Restart => {
                    restarts += 1;
                    if restarts > 1 {
                        return Err(Error::network(
                            "The file on the server keeps changing while it is downloaded. \
                             Please try again later.",
                            true,
                            None,
                        ));
                    }
                    log::info!("restarting download of {} from the beginning", self.spec.id);
                    self.discard();
                    *live = Live { hasher: Sha256::new(), len: 0 };
                    meta = None;
                    self.report_now(0, Phase::Downloading);
                }
            }
        };

        let fresh = live.len == 0;
        if fresh {
            let etag = reply.header("etag").map(str::to_owned);
            self.store_meta(&PartMeta { url: self.spec.url.clone(), size: total, etag })?;
        }
        let mut file = self.open_part(live.len)?;
        let magic = MagicCheck { matched: if fresh { 0 } else { GGUF_MAGIC.len() } };
        self.stream(&mut reply, &mut file, live, magic)?;
        file.sync_all().map_err(|e| Error::io(&self.paths.part, e))?;
        drop(file);
        self.finish(live.hasher.clone(), total)
    }

    /// Copies the response body to `file`, hashing and counting as it goes.
    fn stream(
        &mut self,
        reply: &mut Reply,
        file: &mut File,
        live: &mut Live,
        mut magic: MagicCheck,
    ) -> Result<(), Error> {
        let total = self.expected();
        let mut buffer = vec![0u8; CHUNK];
        let mut body = reply.response.body_mut().as_reader();
        loop {
            self.check_cancel()?;
            let read = match body.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(map_read_error(error)),
            };
            let chunk = &buffer[..read];
            if !magic.feed(chunk) {
                self.discard();
                return Err(Error::NotGguf);
            }
            let new_len = live.len.saturating_add(read as u64);
            if new_len > total {
                self.discard();
                return Err(Error::SizeMismatch { expected: total, actual: new_len });
            }
            file.write_all(chunk).map_err(|e| Error::io(&self.paths.part, e))?;
            live.hasher.update(chunk);
            live.len = new_len;
            self.report_throttled(new_len, Phase::Downloading);
        }
        if live.len < total {
            return Err(Error::network(
                "The connection to the download server closed before the download finished. \
                 Check your internet connection and try again.",
                true,
                None,
            ));
        }
        Ok(())
    }

    /// Sends the (possibly ranged) GET request.
    fn request(&self, offset: u64, meta: Option<&PartMeta>) -> Result<Reply, Error> {
        let range = format!("bytes={offset}-");
        let mut headers: Vec<(&str, &str)> = Vec::with_capacity(2);
        if offset > 0 {
            headers.push(("Range", &range));
            if let Some(etag) = meta.and_then(|m| m.etag.as_deref()).filter(|e| is_strong(e)) {
                headers.push(("If-Range", etag));
            }
        }
        self.client.send(&Method::GET, &self.spec.url, &headers)
    }

    /// Decides what a response means.
    fn classify(
        &mut self,
        reply: &Reply,
        offset: u64,
        meta: Option<&PartMeta>,
    ) -> Result<Next, Error> {
        let total = self.expected();
        match reply.status() {
            200 => {
                if let Some(length) =
                    reply.header("content-length").and_then(|v| v.trim().parse::<u64>().ok())
                    && length != total
                {
                    self.discard();
                    return Err(Error::SizeMismatch { expected: total, actual: length });
                }
                if offset > 0 {
                    log::info!("server ignored the range request for {}", self.spec.id);
                    Ok(Next::StreamFromStart)
                } else {
                    Ok(Next::Stream)
                }
            }
            206 => {
                let Some(range) = reply.header("content-range").and_then(parse_content_range)
                else {
                    return Ok(Next::Restart);
                };
                let consistent = range.start == offset
                    && range.total.is_none_or(|t| t == total)
                    && range.end.checked_add(1) == Some(total);
                let same_file = match (meta.and_then(|m| m.etag.as_deref()), reply.header("etag")) {
                    (Some(saved), Some(current)) => saved == current,
                    _ => true,
                };
                if consistent && same_file { Ok(Next::Stream) } else { Ok(Next::Restart) }
            }
            416 => {
                let remote_total = reply.header("content-range").and_then(parse_unsatisfied_total);
                if offset == total && remote_total.is_none_or(|t| t == total) {
                    Ok(Next::Complete)
                } else {
                    Ok(Next::Restart)
                }
            }
            status => {
                if matches!(status, 429 | 503) {
                    self.retry_after = reply
                        .header("retry-after")
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .map(Duration::from_secs);
                }
                Err(Error::Http { status })
            }
        }
    }

    /// Checks size, header and digest of the finished `.part` and publishes it.
    fn finish(&mut self, hasher: Sha256, total: u64) -> Result<(), Error> {
        self.report_now(total, Phase::Downloading);
        self.report_now(total, Phase::Verifying);

        let actual_len = part_len(&self.paths.part);
        if actual_len != total {
            self.discard();
            return Err(Error::SizeMismatch { expected: total, actual: actual_len });
        }
        let mut head = [0u8; 4];
        let head_ok = File::open(&self.paths.part)
            .and_then(|mut f| f.read_exact(&mut head))
            .map_err(|e| Error::io(&self.paths.part, e))
            .map(|()| &head == GGUF_MAGIC);
        if !head_ok? {
            self.discard();
            return Err(Error::NotGguf);
        }
        if let Some(expected) = &self.spec.sha256 {
            let actual = to_hex(&hasher.finalize());
            if actual != *expected {
                self.discard();
                return Err(Error::ChecksumMismatch { expected: expected.clone(), actual });
            }
        }
        fs::rename(&self.paths.part, &self.paths.final_path)
            .map_err(|e| Error::io(&self.paths.final_path, e))?;
        sync_parent(&self.paths.final_path);
        remove_if_exists(&self.paths.sidecar);
        Ok(())
    }

    /// Hashes the first `offset` bytes of the `.part`, reporting progress.
    ///
    /// Returns how many bytes were actually hashed (fewer than `offset` if the
    /// file turned out shorter), or discards the partial when it does not start
    /// with the GGUF magic.
    fn rehash_part(&mut self, hasher: &mut Sha256, offset: u64) -> Result<u64, Error> {
        self.report_now(0, Phase::Verifying);
        let mut file = File::open(&self.paths.part).map_err(|e| Error::io(&self.paths.part, e))?;
        let mut buffer = vec![0u8; 1 << 20];
        let mut magic = MagicCheck { matched: 0 };
        let mut done = 0u64;
        while done < offset {
            self.check_cancel()?;
            let want = usize::try_from(offset - done).unwrap_or(usize::MAX).min(buffer.len());
            let read = match file.read(&mut buffer[..want]) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(Error::io(&self.paths.part, error)),
            };
            if !magic.feed(&buffer[..read]) {
                self.discard();
                return Ok(0);
            }
            hasher.update(&buffer[..read]);
            done += read as u64;
            self.report_throttled(done, Phase::Verifying);
        }
        if done < offset {
            log::warn!("partial file of {} is shorter than expected", self.spec.id);
        }
        Ok(done)
    }

    /// Length of the `.part` that may be resumed, or 0 when it must be discarded.
    fn resumable_len(&self, meta: Option<&PartMeta>) -> u64 {
        let len = part_len(&self.paths.part);
        if len == 0 {
            return 0;
        }
        let usable = meta.is_some_and(|m| {
            m.url == self.spec.url
                && m.size == self.expected()
                && (m.etag.is_some() || self.spec.sha256.is_some())
        }) && len <= self.expected();
        if usable {
            len
        } else {
            self.discard();
            0
        }
    }

    fn open_part(&self, offset: u64) -> Result<File, Error> {
        let io = |e| Error::io(&self.paths.part, e);
        if offset == 0 {
            return File::create(&self.paths.part).map_err(io);
        }
        let mut file = OpenOptions::new().write(true).open(&self.paths.part).map_err(io)?;
        file.set_len(offset).map_err(io)?;
        file.seek(SeekFrom::Start(offset)).map_err(io)?;
        Ok(file)
    }

    fn load_meta(&self) -> Option<PartMeta> {
        serde_json::from_slice(&fs::read(&self.paths.sidecar).ok()?).ok()
    }

    fn store_meta(&self, meta: &PartMeta) -> Result<(), Error> {
        let bytes = serde_json::to_vec(meta)
            .map_err(|e| Error::io(&self.paths.sidecar, io::Error::other(e)))?;
        write_atomic(&self.paths.sidecar, &bytes)
    }

    /// Deletes the partial file and its sidecar.
    fn discard(&self) {
        remove_if_exists(&self.paths.part);
        remove_if_exists(&self.paths.sidecar);
    }

    fn check_cancel(&self) -> Result<(), Error> {
        if self.cancel.load(Ordering::Relaxed) { Err(Error::Cancelled) } else { Ok(()) }
    }

    /// Sleeps for `duration`, waking early (with `Cancelled`) on cancellation.
    fn sleep(&self, duration: Duration) -> Result<(), Error> {
        let end = Instant::now() + duration;
        loop {
            self.check_cancel()?;
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            thread::sleep(left.min(SLEEP_SLICE));
        }
    }

    fn report_now(&mut self, received: u64, phase: Phase) {
        self.last_report = Some(Instant::now());
        let total_bytes = self.expected();
        (self.progress)(Progress { received_bytes: received, total_bytes, phase });
    }

    fn report_throttled(&mut self, received: u64, phase: Phase) {
        if self.last_report.is_none_or(|at| at.elapsed() >= PROGRESS_INTERVAL) {
            self.report_now(received, phase);
        }
    }
}

/// What to do with a response.
enum Next {
    /// The body carries the bytes from the current offset on.
    Stream,
    /// The server ignored the range and sends the whole file: drop the partial
    /// and use this very response.
    StreamFromStart,
    /// The partial file is already complete; go straight to verification.
    Complete,
    /// The partial file cannot be used; start again without a range.
    Restart,
}

/// A parsed `Content-Range: bytes start-end/total` header.
struct ContentRange {
    start: u64,
    end: u64,
    total: Option<u64>,
}

fn parse_content_range(value: &str) -> Option<ContentRange> {
    let rest = value.trim().strip_prefix("bytes")?.trim_start();
    let (span, total) = rest.split_once('/')?;
    let (start, end) = span.split_once('-')?;
    let total = match total.trim() {
        "*" => None,
        number => Some(number.parse().ok()?),
    };
    Some(ContentRange { start: start.trim().parse().ok()?, end: end.trim().parse().ok()?, total })
}

/// Reads the complete length out of the `bytes */total` form sent with a 416.
fn parse_unsatisfied_total(value: &str) -> Option<u64> {
    value.trim().strip_prefix("bytes")?.trim_start().strip_prefix("*/")?.trim().parse().ok()
}

/// `true` for an entity tag usable in `If-Range` (weak tags are not).
fn is_strong(etag: &str) -> bool {
    !etag.starts_with("W/") && !etag.is_empty()
}

fn part_len(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |m| m.len())
}

fn remove_if_exists(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => log::warn!("could not delete {}: {error}", path.display()),
    }
}

/// Writes `bytes` to `path` so that readers see the old or the new content,
/// never a mixture: temporary sibling, flush to disk, rename over.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    let result = File::create(&temporary)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temporary, path));
    if let Err(error) = result {
        remove_if_exists(&temporary);
        return Err(Error::io(path, error));
    }
    sync_parent(path);
    Ok(())
}

/// Makes a rename durable on platforms where directories can be synced.
/// Best effort: failure only weakens durability across power loss.
fn sync_parent(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent()
        && let Err(error) = File::open(parent).and_then(|dir| dir.sync_all())
    {
        log::debug!("could not sync {}: {error}", parent.display());
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Lowercase hexadecimal rendering of a digest.
pub(crate) fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn content_range_parsing() {
        let range = parse_content_range("bytes 100-199/1000").unwrap();
        assert_eq!((range.start, range.end, range.total), (100, 199, Some(1000)));
        let range = parse_content_range("bytes 0-9/*").unwrap();
        assert_eq!(range.total, None);
        for bad in
            ["", "bytes", "bytes */10", "items 0-1/2", "bytes a-b/c", "bytes 1-2", "bytes 1/2"]
        {
            assert!(parse_content_range(bad).is_none(), "{bad}");
        }
        assert_eq!(parse_unsatisfied_total("bytes */1234"), Some(1234));
        assert_eq!(parse_unsatisfied_total("bytes 0-1/5"), None);
        assert_eq!(parse_unsatisfied_total("garbage"), None);
    }

    #[test]
    fn magic_is_checked_across_chunk_boundaries() {
        let mut check = MagicCheck { matched: 0 };
        assert!(check.feed(b"GG"));
        assert!(check.feed(b"U"));
        assert!(check.feed(b"F and the rest"));
        assert!(check.feed(b"anything"));
        let mut check = MagicCheck { matched: 0 };
        assert!(check.feed(b"GG"));
        assert!(!check.feed(b"X"));
        let mut check = MagicCheck { matched: 0 };
        assert!(!check.feed(b"<html>"));
    }

    #[test]
    fn strong_etags() {
        assert!(is_strong("\"abc\""));
        assert!(!is_strong("W/\"abc\""));
        assert!(!is_strong(""));
    }

    #[test]
    fn hex_rendering() {
        assert_eq!(to_hex(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
        assert_eq!(to_hex(&[]), "");
    }
}
