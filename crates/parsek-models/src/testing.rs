//! Test support: a hermetic HTTP/1.1 server, scripted faults and temp dirs.
//!
//! The server speaks just enough HTTP for the downloader: `GET`/`HEAD`,
//! `Range` and `If-Range`, `ETag`, redirects, and a queue of one-shot faults
//! per path (drop the connection after N bytes, answer 503, ignore `Range`,
//! start slowly, lie about the `ETag`, serve other bytes). One request per
//! connection; no keep-alive, which keeps the state machine trivial.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr)]

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::catalog::ModelSpec;
use crate::config::{Config, RetryPolicy};
use crate::download::to_hex;

/// A directory under the system temp dir, removed on drop.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(label: &str) -> TempDir {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = format!(
            "parsek-models-test-{label}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A configuration with tiny delays and loopback `http` enabled.
pub(crate) fn fast_config() -> Config {
    Config {
        allow_loopback_http: true,
        proxy_from_env: false,
        connect_timeout: Duration::from_secs(2),
        idle_timeout: Duration::from_millis(800),
        max_redirects: 4,
        retry: RetryPolicy {
            max_stalled_attempts: 3,
            progress_threshold: 64 * 1024,
            base_delay: Duration::from_millis(5),
            max_delay: Duration::from_millis(20),
            retry_after_cap: Duration::from_millis(400),
        },
    }
}

/// Deterministic "GGUF" file content of `len` bytes (`len >= 4`).
pub(crate) fn gguf_body(len: usize, seed: u64) -> Vec<u8> {
    let mut body = Vec::with_capacity(len);
    body.extend_from_slice(b"GGUF");
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    while body.len() < len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        body.push(state.to_le_bytes()[3]);
    }
    body.truncate(len);
    body
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    to_hex(&Sha256::digest(bytes))
}

/// A catalog-style spec for `body` served at `url`.
pub(crate) fn spec_for(id: &str, url: &str, body: &[u8]) -> ModelSpec {
    ModelSpec {
        id: id.to_owned(),
        name: id.to_owned(),
        description: "Test model.".to_owned(),
        parameters: "1B".to_owned(),
        quantization: "Q4_K_M".to_owned(),
        size_bytes: body.len() as u64,
        sha256: Some(sha256_hex(body)),
        url: url.to_owned(),
        license: "MIT".to_owned(),
        homepage: "https://example.com/".to_owned(),
        context_tokens: 8192,
        custom: false,
    }
}

/// What the server knows about one path.
#[derive(Clone, Default)]
pub(crate) struct Resource {
    pub(crate) body: Vec<u8>,
    pub(crate) etag: Option<String>,
    /// When `false` the server never sends `206` (it ignores `Range`).
    pub(crate) no_ranges: bool,
    /// Answer with a 302 to this location (plus `extra_headers`) instead.
    pub(crate) redirect_to: Option<String>,
    pub(crate) extra_headers: Vec<(String, String)>,
    /// Status for `HEAD` requests (default 200).
    pub(crate) head_status: Option<u16>,
}

impl Resource {
    pub(crate) fn new(body: Vec<u8>) -> Resource {
        Resource { body, ..Resource::default() }
    }

    pub(crate) fn etag(mut self, etag: &str) -> Resource {
        self.etag = Some(etag.to_owned());
        self
    }

    pub(crate) fn redirect(location: &str) -> Resource {
        Resource { redirect_to: Some(location.to_owned()), ..Resource::default() }
    }

    pub(crate) fn header(mut self, name: &str, value: &str) -> Resource {
        self.extra_headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

/// A one-shot misbehaviour applied to the next `GET` of a path.
#[derive(Clone)]
pub(crate) enum Fault {
    /// Send headers and `n` body bytes, then close the connection.
    DropAfter(usize),
    /// Answer with this status and an optional `Retry-After`, no body.
    Status(u16, Option<u32>),
    /// Reply `200` with the whole file even though a range was requested.
    IgnoreRange,
    /// Sleep before answering.
    SlowStart(Duration),
    /// Announce this `ETag` (while still evaluating `If-Range` against the
    /// resource's real one).
    Etag(String),
    /// Serve these bytes instead of the resource's (same headers).
    Body(Vec<u8>),
    /// After `n` body bytes run the hook, pause briefly, then continue.
    Hook(usize, Arc<dyn Fn() + Send + Sync>),
    /// Announce a wrong `Content-Range` start on `206`.
    BadContentRange,
}

/// A request as the server saw it.
#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) range: Option<String>,
    pub(crate) if_range: Option<String>,
    pub(crate) user_agent: Option<String>,
    pub(crate) headers: Vec<(String, String)>,
}

#[derive(Default)]
struct Shared {
    resources: Mutex<HashMap<String, Resource>>,
    faults: Mutex<HashMap<String, VecDeque<Fault>>>,
    seen: Mutex<Vec<Seen>>,
    stop: AtomicBool,
}

pub(crate) struct TestServer {
    addr: SocketAddr,
    shared: Arc<Shared>,
}

impl TestServer {
    pub(crate) fn start() -> TestServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let shared = Arc::new(Shared::default());
        let for_thread = Arc::clone(&shared);
        thread::spawn(move || {
            for stream in listener.incoming() {
                if for_thread.stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let shared = Arc::clone(&for_thread);
                thread::spawn(move || {
                    let _ = handle(stream, &shared);
                });
            }
        });
        TestServer { addr, shared }
    }

    pub(crate) fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    pub(crate) fn add(&self, path: &str, resource: Resource) {
        self.shared.resources.lock().unwrap().insert(path.to_owned(), resource);
    }

    pub(crate) fn faults(&self, path: &str, faults: Vec<Fault>) {
        self.shared.faults.lock().unwrap().insert(path.to_owned(), faults.into());
    }

    pub(crate) fn seen(&self) -> Vec<Seen> {
        self.shared.seen.lock().unwrap().clone()
    }

    pub(crate) fn gets(&self, path: &str) -> Vec<Seen> {
        self.seen().into_iter().filter(|s| s.method == "GET" && s.path == path).collect()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Seen> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut raw = Vec::new();
    let mut byte = [0u8; 1];
    while !raw.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).ok()? == 0 || raw.len() > 16 * 1024 {
            return None;
        }
        raw.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_owned();
    let path = first.next()?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let find = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
    Some(Seen {
        method,
        path,
        range: find("range"),
        if_range: find("if-range"),
        user_agent: find("user-agent"),
        headers,
    })
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        206 => "Partial Content",
        302 => "Found",
        404 => "Not Found",
        416 => "Range Not Satisfiable",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

fn send_head(
    stream: &mut TcpStream,
    status: u16,
    headers: &[(String, String)],
) -> std::io::Result<()> {
    let mut out = format!("HTTP/1.1 {status} {}\r\n", reason(status));
    for (name, value) in headers {
        let _ = write!(out, "{name}: {value}\r\n");
    }
    out.push_str("Connection: close\r\n\r\n");
    stream.write_all(out.as_bytes())
}

/// Parses `bytes=a-` / `bytes=a-b`.
fn parse_range(value: &str, len: usize) -> Option<(usize, usize)> {
    let spec = value.strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    let start: usize = start.parse().ok()?;
    let end: usize = if end.is_empty() { len.checked_sub(1)? } else { end.parse().ok()? };
    Some((start, end.min(len.saturating_sub(1))))
}

fn handle(mut stream: TcpStream, shared: &Shared) -> std::io::Result<()> {
    let Some(request) = read_request(&mut stream) else { return Ok(()) };
    shared.seen.lock().unwrap().push(request.clone());
    let resource = shared.resources.lock().unwrap().get(&request.path).cloned();
    let Some(resource) = resource else {
        send_head(&mut stream, 404, &[("Content-Length".into(), "0".into())])?;
        return Ok(());
    };
    if let Some(location) = &resource.redirect_to {
        let mut headers =
            vec![("Location".to_owned(), location.clone()), ("Content-Length".into(), "0".into())];
        headers.extend(resource.extra_headers.clone());
        return send_head(&mut stream, 302, &headers);
    }
    let is_head = request.method == "HEAD";
    let fault = if is_head {
        None
    } else {
        shared.faults.lock().unwrap().get_mut(&request.path).and_then(VecDeque::pop_front)
    };
    let mut body = resource.body.clone();
    let etag = resource.etag.clone();
    let mut announced_etag = resource.etag.clone();
    let mut ignore_range = resource.no_ranges;
    let mut drop_after = None;
    let mut hook = None;
    let mut bad_range = false;
    match fault {
        Some(Fault::Status(status, retry_after)) => {
            let mut headers = vec![("Content-Length".to_owned(), "0".to_owned())];
            if let Some(seconds) = retry_after {
                headers.push(("Retry-After".into(), seconds.to_string()));
            }
            return send_head(&mut stream, status, &headers);
        }
        Some(Fault::SlowStart(delay)) => thread::sleep(delay),
        Some(Fault::IgnoreRange) => ignore_range = true,
        Some(Fault::Etag(other)) => announced_etag = Some(other),
        Some(Fault::Body(other)) => body = other,
        Some(Fault::DropAfter(n)) => drop_after = Some(n),
        Some(Fault::Hook(n, f)) => hook = Some((n, f)),
        Some(Fault::BadContentRange) => bad_range = true,
        None => {}
    }

    let len = body.len();
    let mut headers: Vec<(String, String)> = resource.extra_headers.clone();
    headers
        .push(("Accept-Ranges".into(), if resource.no_ranges { "none" } else { "bytes" }.into()));
    if let Some(shown) = &announced_etag {
        headers.push(("ETag".into(), shown.clone()));
    }
    let if_range_ok = match (&request.if_range, &etag) {
        (Some(wanted), Some(current)) => wanted == current,
        (Some(_), None) => false,
        (None, _) => true,
    };
    let mut status = if is_head { resource.head_status.unwrap_or(200) } else { 200 };
    let mut slice = &body[..];
    if let (false, Some(range)) = (is_head || ignore_range || !if_range_ok, &request.range) {
        match parse_range(range, len) {
            Some((start, end)) if start < len && start <= end => {
                status = 206;
                slice = &body[start..=end];
                let announced = if bad_range { start + 1 } else { start };
                headers.push(("Content-Range".into(), format!("bytes {announced}-{end}/{len}")));
            }
            _ => {
                headers.push(("Content-Range".into(), format!("bytes */{len}")));
                headers.push(("Content-Length".into(), "0".into()));
                return send_head(&mut stream, 416, &headers);
            }
        }
    }
    headers.push(("Content-Length".into(), slice.len().to_string()));
    send_head(&mut stream, status, &headers)?;
    if is_head {
        return Ok(());
    }
    let mut sent = 0;
    if let Some((after, hook)) = hook {
        let after = after.min(slice.len());
        stream.write_all(&slice[..after])?;
        stream.flush()?;
        sent = after;
        // Let the client consume what was sent before the hook fires.
        thread::sleep(Duration::from_millis(100));
        hook();
        thread::sleep(Duration::from_millis(100));
    }
    let end = drop_after.map_or(slice.len(), |n| n.min(slice.len()));
    for chunk in slice[sent..end].chunks(32 * 1024) {
        stream.write_all(chunk)?;
    }
    stream.flush()?;
    if drop_after.is_some() {
        let _ = stream.shutdown(Shutdown::Both);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies_are_deterministic_gguf() {
        let a = gguf_body(1000, 1);
        assert_eq!(a, gguf_body(1000, 1));
        assert_ne!(a, gguf_body(1000, 2));
        assert_eq!(&a[..4], b"GGUF");
        assert_eq!(gguf_body(4, 1), b"GGUF");
    }

    #[test]
    fn range_parsing() {
        assert_eq!(parse_range("bytes=10-", 100), Some((10, 99)));
        assert_eq!(parse_range("bytes=0-3", 100), Some((0, 3)));
        assert_eq!(parse_range("bytes=90-200", 100), Some((90, 99)));
        assert_eq!(parse_range("items=1-2", 100), None);
    }
}
