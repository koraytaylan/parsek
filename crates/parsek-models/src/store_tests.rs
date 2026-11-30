//! End-to-end tests of the store against the in-process test server.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr)]

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::catalog::ModelSpec;
use crate::download::{Phase, Progress};
use crate::error::Error;
use crate::store::{State, Store};
use crate::testing::{
    Fault, Resource, TempDir, TestServer, fast_config, gguf_body, sha256_hex, spec_for,
};

/// A server, a store directory and a store, torn down together.
struct Fixture {
    server: TestServer,
    dir: TempDir,
    store: Store,
}

fn fixture() -> Fixture {
    let server = TestServer::start();
    let dir = TempDir::new("store");
    let store = Store::open_with(dir.path(), fast_config()).unwrap();
    Fixture { server, dir, store }
}

impl Fixture {
    /// Serves `len` bytes of GGUF content at `/<id>.gguf` and describes them.
    fn publish(&self, id: &str, len: usize, seed: u64) -> (ModelSpec, Vec<u8>) {
        let body = gguf_body(len, seed);
        let path = format!("/{id}.gguf");
        self.server.add(&path, Resource::new(body.clone()).etag("\"v1\""));
        (spec_for(id, &self.server.url(&path), &body), body)
    }

    fn download(&self, spec: &ModelSpec) -> (Result<PathBuf, Error>, Vec<Progress>) {
        self.download_with(spec, &AtomicBool::new(false))
    }

    fn download_with(
        &self,
        spec: &ModelSpec,
        cancel: &AtomicBool,
    ) -> (Result<PathBuf, Error>, Vec<Progress>) {
        let mut reports = Vec::new();
        let result = self.store.download(spec, cancel, &mut |p| reports.push(p));
        (result, reports)
    }

    fn reopen(&mut self) {
        self.store = Store::open_with(self.dir.path(), fast_config()).unwrap();
    }

    fn leftovers(&self, id: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(id) && n.rsplit('.').next() != Some("lock"))
            .collect();
        names.sort();
        names
    }
}

fn assert_monotonic(reports: &[Progress]) {
    for pair in reports.windows(2) {
        assert!(
            pair[1].received_bytes >= pair[0].received_bytes,
            "progress went backwards: {pair:?}"
        );
        assert_eq!(pair[0].total_bytes, pair[1].total_bytes);
    }
}

/// A cancel flag that the server sets after `after` body bytes.
fn cancel_after(after: usize) -> (Arc<AtomicBool>, Fault) {
    let flag = Arc::new(AtomicBool::new(false));
    let setter = Arc::clone(&flag);
    (flag, Fault::Hook(after, Arc::new(move || setter.store(true, Ordering::SeqCst))))
}

const LEN: usize = 700_000;

#[test]
fn fresh_download_is_verified_and_published() {
    let fx = fixture();
    let (spec, body) = fx.publish("fresh", LEN, 1);
    assert_eq!(fx.store.state(&spec), State::Missing);

    let (result, reports) = fx.download(&spec);
    let path = result.unwrap();

    assert_eq!(path, fx.store.path(&spec));
    assert_eq!(fs::read(&path).unwrap(), body);
    assert_eq!(fx.store.state(&spec), State::Installed);
    assert_eq!(fx.leftovers("fresh"), ["fresh.gguf"]);

    assert_monotonic(&reports);
    let first = reports.first().unwrap();
    assert_eq!((first.received_bytes, first.phase), (0, Phase::Downloading));
    let last = reports.last().unwrap();
    assert_eq!((last.received_bytes, last.phase), (LEN as u64, Phase::Verifying));
    assert!(
        reports.iter().any(|p| p.phase == Phase::Downloading && p.received_bytes == LEN as u64)
    );
    assert!(reports.len() <= 20, "progress is throttled: {}", reports.len());
}

#[test]
fn requests_identify_only_as_parsek() {
    let fx = fixture();
    let (spec, _) = fx.publish("ua", 10_000, 1);
    fx.download(&spec).0.unwrap();
    let seen = fx.server.gets("/ua.gguf");
    assert_eq!(seen.len(), 1);
    let agent = seen[0].user_agent.as_deref().unwrap();
    assert_eq!(agent, concat!("parsek/", env!("CARGO_PKG_VERSION")));
    for (name, _) in &seen[0].headers {
        assert!(
            !matches!(
                name.as_str(),
                "authorization" | "cookie" | "referer" | "from" | "x-forwarded-for"
            ),
            "unexpected header {name}"
        );
    }
    assert!(seen[0].range.is_none() && seen[0].if_range.is_none());
}

#[test]
fn installed_models_are_not_downloaded_again() {
    let fx = fixture();
    let (spec, _) = fx.publish("again", 10_000, 1);
    fx.download(&spec).0.unwrap();
    let (result, reports) = fx.download(&spec);
    assert_eq!(result.unwrap(), fx.store.path(&spec));
    assert_eq!(fx.server.gets("/again.gguf").len(), 1);
    assert_eq!(reports.len(), 1);
}

#[test]
fn a_dropped_connection_is_resumed_automatically() {
    let fx = fixture();
    let (spec, body) = fx.publish("drop", LEN, 2);
    fx.server.faults("/drop.gguf", vec![Fault::DropAfter(300_000)]);

    let (result, reports) = fx.download(&spec);
    assert_eq!(fs::read(result.unwrap()).unwrap(), body);

    let gets = fx.server.gets("/drop.gguf");
    assert_eq!(gets.len(), 2);
    let range = gets[1].range.as_deref().unwrap();
    let start: usize =
        range.strip_prefix("bytes=").unwrap().strip_suffix('-').unwrap().parse().unwrap();
    assert!(start > 0 && start <= 300_000, "resumed from {start}");
    assert_eq!(gets[1].if_range.as_deref(), Some("\"v1\""));
    assert_monotonic(&reports);
    assert!(
        reports.iter().all(|p| p.phase == Phase::Downloading || p.received_bytes == LEN as u64),
        "an in-process retry must not re-hash the file"
    );
}

#[test]
fn many_drops_succeed_while_progress_is_made() {
    let fx = fixture();
    let (spec, body) = fx.publish("flaky", LEN, 3);
    fx.server.faults("/flaky.gguf", vec![Fault::DropAfter(100_000); 6]);
    let (result, _) = fx.download(&spec);
    assert_eq!(fs::read(result.unwrap()).unwrap(), body);
    assert_eq!(fx.server.gets("/flaky.gguf").len(), 7);
}

#[test]
fn cancel_keeps_the_partial_and_a_later_run_resumes_it() {
    let mut fx = fixture();
    let (spec, body) = fx.publish("cancel", LEN, 4);
    let (flag, fault) = cancel_after(300_000);
    fx.server.faults("/cancel.gguf", vec![fault]);

    let (result, _) = fx.download_with(&spec, &flag);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    let State::Partial { bytes } = fx.store.state(&spec) else { panic!("expected a partial") };
    assert!(bytes > 0 && bytes < LEN as u64, "{bytes}");
    assert_eq!(fx.leftovers("cancel"), ["cancel.gguf.part", "cancel.gguf.part.json"]);
    assert!(!fx.store.path(&spec).exists());

    // A new process: the part is hashed first (Verifying), then completed.
    fx.reopen();
    let (result, reports) = fx.download(&spec);
    assert_eq!(fs::read(result.unwrap()).unwrap(), body);
    assert_monotonic(&reports);
    assert_eq!(reports[0].phase, Phase::Verifying);
    assert_eq!(reports[0].received_bytes, 0);
    let resumed_at = reports.iter().find(|p| p.phase == Phase::Downloading).unwrap().received_bytes;
    assert_eq!(resumed_at, bytes);
    let gets = fx.server.gets("/cancel.gguf");
    assert_eq!(gets[1].range, Some(format!("bytes={bytes}-")));
    assert_eq!(fx.leftovers("cancel"), ["cancel.gguf"]);
}

#[test]
fn cancel_before_the_first_request_sends_nothing() {
    let fx = fixture();
    let (spec, _) = fx.publish("early", 10_000, 1);
    let cancel = AtomicBool::new(true);
    let (result, _) = fx.download_with(&spec, &cancel);
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(fx.server.gets("/early.gguf").is_empty());

    // Cancelling from the progress callback also stops before any request.
    let cancel = AtomicBool::new(false);
    let result = fx.store.download(&spec, &cancel, &mut |_| cancel.store(true, Ordering::SeqCst));
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(fx.server.gets("/early.gguf").is_empty());
}

#[test]
fn cancel_interrupts_a_backoff_wait() {
    let fx = fixture();
    let (spec, _) = fx.publish("backoff", 10_000, 1);
    fx.server.faults("/backoff.gguf", vec![Fault::Status(503, None); 10]);
    let cancel = AtomicBool::new(false);
    let mut calls = 0;
    let result = fx.store.download(&spec, &cancel, &mut |_| {
        calls += 1;
        if calls == 2 {
            cancel.store(true, Ordering::SeqCst);
        }
    });
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
}

#[test]
fn a_changed_remote_file_restarts_cleanly() {
    let mut fx = fixture();
    let (spec, _) = fx.publish("changed", LEN, 5);
    let (flag, fault) = cancel_after(300_000);
    fx.server.faults("/changed.gguf", vec![fault]);
    assert!(matches!(fx.download_with(&spec, &flag).0, Err(Error::Cancelled)));

    // The publisher replaces the file: new bytes, new ETag, same size.
    let new_body = gguf_body(LEN, 6);
    fx.server.add("/changed.gguf", Resource::new(new_body.clone()).etag("\"v2\""));
    let new_spec = spec_for("changed", &spec.url, &new_body);

    fx.reopen();
    let (result, _) = fx.download(&new_spec);
    assert_eq!(fs::read(result.unwrap()).unwrap(), new_body);
    let gets = fx.server.gets("/changed.gguf");
    // The ranged request was answered with the whole new file (If-Range failed).
    assert_eq!(gets.len(), 2);
    assert!(gets[1].range.is_some() && gets[1].if_range.as_deref() == Some("\"v1\""));
    assert_eq!(fx.leftovers("changed"), ["changed.gguf"]);
}

#[test]
fn a_206_with_another_etag_restarts() {
    let mut fx = fixture();
    let (spec, body) = fx.publish("etag", LEN, 7);
    let (flag, fault) = cancel_after(300_000);
    fx.server.faults("/etag.gguf", vec![fault]);
    assert!(matches!(fx.download_with(&spec, &flag).0, Err(Error::Cancelled)));

    // A server that honours the range but names a different entity.
    fx.server.faults("/etag.gguf", vec![Fault::Etag("\"other\"".into())]);
    fx.reopen();
    let (result, _) = fx.download(&spec);
    assert_eq!(fs::read(result.unwrap()).unwrap(), body);
    let gets = fx.server.gets("/etag.gguf");
    assert_eq!(gets.len(), 3);
    assert!(gets[1].range.is_some());
    assert!(gets[2].range.is_none(), "the restart must not ask for a range");
}

#[test]
fn a_server_that_ignores_ranges_restarts_without_a_second_request() {
    let mut fx = fixture();
    let (spec, body) = fx.publish("norange", LEN, 8);
    let (flag, fault) = cancel_after(300_000);
    fx.server.faults("/norange.gguf", vec![fault]);
    assert!(matches!(fx.download_with(&spec, &flag).0, Err(Error::Cancelled)));

    fx.server.faults("/norange.gguf", vec![Fault::IgnoreRange]);
    fx.reopen();
    let (result, reports) = fx.download(&spec);
    assert_eq!(fs::read(result.unwrap()).unwrap(), body);
    assert_eq!(fx.server.gets("/norange.gguf").len(), 2);
    assert!(reports.iter().any(|p| p.phase == Phase::Downloading && p.received_bytes == 0));
}

#[test]
fn a_misplaced_content_range_restarts() {
    let mut fx = fixture();
    let (spec, body) = fx.publish("badrange", LEN, 9);
    let (flag, fault) = cancel_after(300_000);
    fx.server.faults("/badrange.gguf", vec![fault]);
    assert!(matches!(fx.download_with(&spec, &flag).0, Err(Error::Cancelled)));

    fx.server.faults("/badrange.gguf", vec![Fault::BadContentRange]);
    fx.reopen();
    assert_eq!(fs::read(fx.download(&spec).0.unwrap()).unwrap(), body);
}

#[test]
fn a_complete_partial_is_verified_via_416() {
    let fx = fixture();
    let (spec, body) = fx.publish("complete", 50_000, 1);
    let paths = crate::download::Paths::new(fx.store.root(), "complete");
    fs::write(&paths.part, &body).unwrap();
    fs::write(
        &paths.sidecar,
        format!(r#"{{"url":"{}","size":{},"etag":"\"v1\""}}"#, spec.url, body.len()),
    )
    .unwrap();
    assert_eq!(fx.store.state(&spec), State::Partial { bytes: 50_000 });

    let (result, _) = fx.download(&spec);
    assert_eq!(fs::read(result.unwrap()).unwrap(), body);
    let gets = fx.server.gets("/complete.gguf");
    assert_eq!(gets.len(), 1);
    assert_eq!(gets[0].range.as_deref(), Some("bytes=50000-"));
}

#[test]
fn a_complete_but_corrupt_partial_is_rejected_and_removed() {
    let fx = fixture();
    let (spec, mut body) = fx.publish("corrupt", 50_000, 1);
    body[40_000] ^= 0xff;
    let paths = crate::download::Paths::new(fx.store.root(), "corrupt");
    fs::write(&paths.part, &body).unwrap();
    fs::write(
        &paths.sidecar,
        format!(r#"{{"url":"{}","size":{},"etag":"\"v1\""}}"#, spec.url, body.len()),
    )
    .unwrap();
    let (result, _) = fx.download(&spec);
    assert!(matches!(result, Err(Error::ChecksumMismatch { .. })), "{result:?}");
    assert!(fx.leftovers("corrupt").is_empty());
}

#[test]
fn an_unrelated_partial_without_a_sidecar_is_discarded() {
    let fx = fixture();
    let (spec, body) = fx.publish("orphan", LEN, 1);
    let paths = crate::download::Paths::new(fx.store.root(), "orphan");
    fs::write(&paths.part, b"GGUFjunk-from-somewhere-else").unwrap();
    let (result, _) = fx.download(&spec);
    assert_eq!(fs::read(result.unwrap()).unwrap(), body);
    assert!(fx.server.gets("/orphan.gguf")[0].range.is_none());
}

#[test]
fn wrong_content_fails_the_checksum_and_deletes_the_partial() {
    let fx = fixture();
    let (spec, _) = fx.publish("badsum", LEN, 1);
    fx.server.faults("/badsum.gguf", vec![Fault::Body(gguf_body(LEN, 99))]);
    let (result, reports) = fx.download(&spec);
    let Err(Error::ChecksumMismatch { expected, actual }) = result else { panic!("{result:?}") };
    assert_eq!(Some(expected), spec.sha256);
    assert_eq!(actual, sha256_hex(&gguf_body(LEN, 99)));
    assert!(fx.leftovers("badsum").is_empty());
    assert_eq!(fx.store.state(&spec), State::Missing);
    assert_eq!(fx.server.gets("/badsum.gguf").len(), 1, "a corrupt file is not retried");
    assert_eq!(reports.last().unwrap().phase, Phase::Verifying);
}

#[test]
fn announced_size_must_match_the_catalog() {
    let fx = fixture();
    let (mut spec, _) = fx.publish("size", LEN, 1);
    spec.size_bytes -= 10;
    let (result, _) = fx.download(&spec);
    let Err(Error::SizeMismatch { expected, actual }) = result else { panic!("{result:?}") };
    assert_eq!((expected, actual), (LEN as u64 - 10, LEN as u64));
    assert!(fx.leftovers("size").is_empty());
}

#[test]
fn a_body_longer_than_announced_is_cut_off() {
    let fx = fixture();
    let (spec, _) = fx.publish("long", LEN, 1);
    let mut longer = gguf_body(LEN, 1);
    longer.extend_from_slice(&[0; 5_000]);
    // Same headers as the resource, but more bytes than the catalog promised.
    let mut long_spec = spec.clone();
    long_spec.size_bytes = LEN as u64;
    fx.server
        .add("/long.gguf", Resource::new(longer).header("Transfer-Encoding", "identity-ignored"));
    let (result, _) = fx.download(&long_spec);
    assert!(matches!(result, Err(Error::SizeMismatch { .. })), "{result:?}");
    assert!(fx.leftovers("long").is_empty());
}

#[test]
fn something_that_is_not_gguf_is_refused_early() {
    let fx = fixture();
    let html = b"<html><body>Please sign in to download this file.</body></html>".repeat(2_000);
    fx.server.add("/page.gguf", Resource::new(html.clone()).etag("\"h\""));
    let spec = spec_for("page", &fx.server.url("/page.gguf"), &html);
    let (result, reports) = fx.download(&spec);
    assert!(matches!(result, Err(Error::NotGguf)), "{result:?}");
    assert!(fx.leftovers("page").is_empty());
    assert!(reports.iter().all(|p| p.received_bytes == 0), "refused at the first chunk");
}

#[test]
fn transient_http_errors_are_retried_but_boundedly() {
    let fx = fixture();
    let (spec, body) = fx.publish("flaky503", 20_000, 1);
    fx.server.faults("/flaky503.gguf", vec![Fault::Status(503, None); 2]);
    let started = Instant::now();
    assert_eq!(fs::read(fx.download(&spec).0.unwrap()).unwrap(), body);
    assert_eq!(fx.server.gets("/flaky503.gguf").len(), 3);
    assert!(started.elapsed() < Duration::from_secs(2));

    // fast_config allows 3 retries: 4 requests in total, then the error.
    let (spec, _) = fx.publish("dead503", 20_000, 1);
    fx.server.faults("/dead503.gguf", vec![Fault::Status(503, None); 20]);
    let (result, _) = fx.download(&spec);
    assert!(matches!(result, Err(Error::Http { status: 503 })), "{result:?}");
    assert_eq!(fx.server.gets("/dead503.gguf").len(), 4);
    assert!(result.unwrap_err().retry_may_help());
}

#[test]
fn permanent_http_errors_are_not_retried() {
    let fx = fixture();
    let spec = spec_for("missing", &fx.server.url("/nothing-here.gguf"), &gguf_body(100, 1));
    let (result, _) = fx.download(&spec);
    let error = result.unwrap_err();
    assert!(matches!(error, Error::Http { status: 404 }));
    assert!(!error.retry_may_help());
    assert_eq!(fx.server.gets("/nothing-here.gguf").len(), 1);
}

#[test]
fn retry_after_is_honoured_within_its_cap() {
    let fx = fixture();
    let (spec, body) = fx.publish("slow429", 20_000, 1);
    fx.server.faults("/slow429.gguf", vec![Fault::Status(429, Some(0))]);
    assert_eq!(fs::read(fx.download(&spec).0.unwrap()).unwrap(), body);

    // Asking for a minute exceeds the 400 ms cap of the test configuration.
    let (spec, _) = fx.publish("long429", 20_000, 1);
    fx.server
        .faults("/long429.gguf", vec![Fault::Status(429, Some(60)), Fault::Status(429, Some(60))]);
    let started = Instant::now();
    let (result, _) = fx.download(&spec);
    assert!(matches!(result, Err(Error::Http { status: 429 })), "{result:?}");
    assert_eq!(fx.server.gets("/long429.gguf").len(), 1);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn a_silent_server_times_out_and_the_retry_succeeds() {
    let fx = fixture();
    let (spec, body) = fx.publish("silent", 20_000, 1);
    // fast_config has an idle timeout of 800 ms.
    fx.server.faults("/silent.gguf", vec![Fault::SlowStart(Duration::from_millis(1_500))]);
    assert_eq!(fs::read(fx.download(&spec).0.unwrap()).unwrap(), body);
    assert_eq!(fx.server.gets("/silent.gguf").len(), 2);
}

#[test]
fn an_unreachable_server_is_a_retryable_network_error() {
    let fx = fixture();
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let spec = spec_for("offline", &format!("http://127.0.0.1:{port}/m.gguf"), &gguf_body(100, 1));
    let (result, _) = fx.download(&spec);
    let error = result.unwrap_err();
    assert!(matches!(error, Error::Network { retry_may_help: true, .. }), "{error:?}");
    assert!(error.to_string().contains("connect"), "{error}");
}

#[test]
fn redirects_are_followed_with_the_range_header() {
    let mut fx = fixture();
    let (spec, body) = fx.publish("cdn", LEN, 1);
    fx.server.add("/cdn.gguf", Resource::new(body.clone()).etag("\"v1\""));
    fx.server.add("/start.gguf", Resource::redirect("/hop.gguf"));
    fx.server.add("/hop.gguf", Resource::redirect(&fx.server.url("/cdn.gguf")));
    let mut via = spec.clone();
    via.url = fx.server.url("/start.gguf");
    let (flag, fault) = cancel_after(300_000);
    fx.server.faults("/cdn.gguf", vec![fault]);
    assert!(matches!(fx.download_with(&via, &flag).0, Err(Error::Cancelled)));
    fx.reopen();
    assert_eq!(fs::read(fx.download(&via).0.unwrap()).unwrap(), body);
    let resumed = fx.server.gets("/cdn.gguf");
    assert!(resumed.last().unwrap().range.is_some(), "the range survives redirects");
}

#[test]
fn redirect_loops_and_downgrades_are_refused() {
    let fx = fixture();
    fx.server.add("/a.gguf", Resource::redirect("/b.gguf"));
    fx.server.add("/b.gguf", Resource::redirect("/a.gguf"));
    let spec = spec_for("loop", &fx.server.url("/a.gguf"), &gguf_body(100, 1));
    let error = fx.download(&spec).0.unwrap_err();
    assert!(matches!(error, Error::Network { retry_may_help: false, .. }), "{error:?}");
    assert!(error.to_string().contains("too many times"));

    fx.server.add("/down.gguf", Resource::redirect("http://example.com/m.gguf"));
    let spec = spec_for("down", &fx.server.url("/down.gguf"), &gguf_body(100, 1));
    let error = fx.download(&spec).0.unwrap_err();
    assert!(matches!(error, Error::Network { retry_may_help: false, .. }), "{error:?}");
    assert!(error.to_string().contains("not secure"));
}

#[test]
fn the_same_model_cannot_be_downloaded_twice_at_once() {
    let fx = Arc::new(fixture());
    let (spec, body) = fx.publish("busy", 20_000, 1);
    fx.server.faults("/busy.gguf", vec![Fault::SlowStart(Duration::from_millis(500))]);

    let worker = {
        let fx = Arc::clone(&fx);
        let spec = spec.clone();
        thread::spawn(move || fx.download(&spec).0)
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while fx.server.gets("/busy.gguf").is_empty() {
        assert!(Instant::now() < deadline, "the first download never started");
        thread::sleep(Duration::from_millis(5));
    }
    let (second, reports) = fx.download(&spec);
    assert!(matches!(second, Err(Error::Busy)), "{second:?}");
    assert!(reports.is_empty());
    assert!(matches!(fx.store.remove(&spec), Err(Error::Busy)));

    assert_eq!(fs::read(worker.join().unwrap().unwrap()).unwrap(), body);
    // The lock is released afterwards.
    fx.store.remove(&spec).unwrap();
}

#[test]
fn two_stores_on_one_directory_share_the_lock() {
    let fx = Arc::new(fixture());
    let other = Store::open_with(fx.dir.path(), fast_config()).unwrap();
    let (spec, _) = fx.publish("shared", 20_000, 1);
    fx.server.faults("/shared.gguf", vec![Fault::SlowStart(Duration::from_millis(500))]);
    let worker = {
        let fx = Arc::clone(&fx);
        let spec = spec.clone();
        thread::spawn(move || fx.download(&spec).0)
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while fx.server.gets("/shared.gguf").is_empty() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    let result = other.download(&spec, &AtomicBool::new(false), &mut |_| {});
    assert!(matches!(result, Err(Error::Busy)), "{result:?}");
    worker.join().unwrap().unwrap();
}

#[test]
fn another_process_holding_the_file_lock_makes_the_model_busy() {
    let fx = fixture();
    let (spec, body) = fx.publish("foreign", 20_000, 1);
    // What a second process does: lock `<id>.gguf.lock` and keep it.
    let lock_file = fx.dir.path().join("foreign.gguf.lock");
    let foreign = fs::File::create(&lock_file).unwrap();
    foreign.lock().unwrap();

    assert!(matches!(fx.download(&spec).0, Err(Error::Busy)));
    assert!(matches!(fx.store.remove(&spec), Err(Error::Busy)));
    assert!(fx.server.gets("/foreign.gguf").is_empty());

    // The in-process claim was released again, and a crashed holder (its lock
    // vanishes with it) does not block anyone.
    drop(foreign);
    assert_eq!(fs::read(fx.download(&spec).0.unwrap()).unwrap(), body);
    assert!(!lock_file.exists() || cfg!(windows), "lock files do not pile up");
}

#[test]
fn state_follows_the_download_lifecycle() {
    let fx = fixture();
    let (spec, _) = fx.publish("life", LEN, 1);
    assert_eq!(fx.store.state(&spec), State::Missing);
    let (flag, fault) = cancel_after(300_000);
    fx.server.faults("/life.gguf", vec![fault]);
    let _ = fx.download_with(&spec, &flag);
    assert!(matches!(fx.store.state(&spec), State::Partial { bytes } if bytes > 0));
    fx.download(&spec).0.unwrap();
    assert_eq!(fx.store.state(&spec), State::Installed);
    fx.store.remove(&spec).unwrap();
    assert_eq!(fx.store.state(&spec), State::Missing);
    assert!(fx.leftovers("life").is_empty());
}

#[test]
fn a_final_file_of_the_wrong_size_is_not_installed() {
    let fx = fixture();
    let (spec, body) = fx.publish("stale", 20_000, 1);
    fs::write(fx.store.path(&spec), b"GGUF-truncated").unwrap();
    assert_eq!(fx.store.state(&spec), State::Missing);
    // Downloading replaces the stale file atomically.
    assert_eq!(fs::read(fx.download(&spec).0.unwrap()).unwrap(), body);
    assert_eq!(fx.store.state(&spec), State::Installed);
}

#[test]
fn remove_deletes_everything_and_tolerates_absence() {
    let fx = fixture();
    let (spec, _) = fx.publish("rm", LEN, 1);
    fx.store.remove(&spec).unwrap();
    let (flag, fault) = cancel_after(300_000);
    fx.server.faults("/rm.gguf", vec![fault]);
    let _ = fx.download_with(&spec, &flag);
    assert!(!fx.leftovers("rm").is_empty());
    fx.store.remove(&spec).unwrap();
    assert!(fx.leftovers("rm").is_empty());
}

#[test]
fn hostile_specs_never_touch_paths_outside_the_store() {
    let fx = fixture();
    let body = gguf_body(100, 1);
    let ids = [
        "../evil",
        "..",
        "a/b",
        "a\\b",
        "",
        "CON",
        "nul",
        "com1",
        "/etc/passwd",
        "C:\\x",
        "a\0b",
        "UPPER",
        ".hidden",
        "trailing.",
    ];
    for id in ids {
        let spec = spec_for(id, &fx.server.url("/x.gguf"), &body);
        assert_eq!(fx.store.state(&spec), State::Missing, "{id:?}");
        let path = fx.store.path(&spec);
        assert_eq!(path.parent(), Some(fx.store.root()), "{id:?}");
        assert!(!path.exists());
        assert!(matches!(fx.download(&spec).0, Err(Error::UnknownModel)), "{id:?}");
        assert!(matches!(fx.store.remove(&spec), Err(Error::UnknownModel)), "{id:?}");
    }
    assert!(fs::read_dir(fx.dir.path()).unwrap().next().is_none());
}

#[test]
fn unusable_download_descriptions_are_rejected() {
    let fx = fixture();
    let body = gguf_body(100, 1);
    let mut zero = spec_for("zero", &fx.server.url("/x.gguf"), &body);
    zero.size_bytes = 0;
    assert!(matches!(fx.download(&zero).0, Err(Error::UnknownModel)));
    let mut bad_digest = spec_for("digest", &fx.server.url("/x.gguf"), &body);
    bad_digest.sha256 = Some("xyz".into());
    assert!(matches!(fx.download(&bad_digest).0, Err(Error::UnknownModel)));
    for url in
        ["http://example.com/x.gguf", "ftp://example.com/x.gguf", "https://u:p@example.com/x"]
    {
        let spec = spec_for("badurl", url, &body);
        assert!(matches!(fx.download(&spec).0, Err(Error::InvalidUrl(_))), "{url}");
    }
}

#[test]
fn open_creates_nested_directories_and_rejects_files() {
    let dir = TempDir::new("open");
    let nested = dir.path().join("a").join("b");
    let store = Store::open_with(&nested, fast_config()).unwrap();
    assert!(nested.is_dir());
    assert!(store.root().ends_with("b"));
    let file = dir.path().join("file");
    fs::write(&file, b"x").unwrap();
    assert!(matches!(Store::open_with(&file, fast_config()), Err(Error::Io { .. })));
}

// --- custom models --------------------------------------------------------

/// Serves a Hugging Face–style file: a 302 carrying the LFS digest, then a CDN.
fn publish_hf_style(fx: &Fixture, name: &str, body: &[u8], digest: &str) -> String {
    let cdn = format!("/cdn/{name}");
    fx.server.add(&cdn, Resource::new(body.to_vec()).etag("\"xet-hash\""));
    let resolve = format!("/o/r/resolve/main/{name}");
    fx.server.add(
        &resolve,
        Resource::redirect(&fx.server.url(&cdn))
            .header("X-Linked-Size", &body.len().to_string())
            .header("X-Linked-ETag", &format!("\"{digest}\""))
            .header("X-Repo-Commit", &"c".repeat(40)),
    );
    fx.server.url(&resolve)
}

#[test]
fn custom_models_are_probed_persisted_downloaded_and_forgotten() {
    let mut fx = fixture();
    let body = gguf_body(LEN, 11);
    let digest = sha256_hex(&body);
    let url = publish_hf_style(&fx, "My-Model-7B-Q4_K_M.gguf", &body, &digest);

    let spec = fx.store.add_custom(&url).unwrap();
    assert!(spec.custom);
    assert_eq!(spec.id, "my-model-7b-q4_k_m");
    assert_eq!(spec.name, "My-Model-7B-Q4_K_M");
    assert_eq!(spec.parameters, "7B");
    assert_eq!(spec.quantization, "Q4_K_M");
    assert_eq!(spec.size_bytes, LEN as u64);
    assert_eq!(spec.sha256.as_deref(), Some(digest.as_str()));
    assert_eq!(spec.url, url);

    // Adding it again is idempotent.
    assert_eq!(fx.store.add_custom(&url).unwrap(), spec);
    assert_eq!(fx.store.models().iter().filter(|m| m.custom).count(), 1);

    // It survives a restart, after the catalog entries.
    fx.reopen();
    let models = fx.store.models();
    assert_eq!(models.last().unwrap(), &spec);
    assert_eq!(models.len(), crate::catalog::catalog().len() + 1);

    // And downloads with the digest learned from the host.
    assert_eq!(fs::read(fx.download(&spec).0.unwrap()).unwrap(), body);
    assert_eq!(fx.store.state(&spec), State::Installed);

    fx.store.remove(&spec).unwrap();
    assert_eq!(fx.store.state(&spec), State::Missing);
    assert!(fx.store.models().iter().all(|m| !m.custom));
    fx.reopen();
    assert!(fx.store.models().iter().all(|m| !m.custom));
}

#[test]
fn a_digest_from_the_host_catches_a_corrupt_custom_download() {
    let fx = fixture();
    let body = gguf_body(20_000, 12);
    let url = publish_hf_style(&fx, "tampered.gguf", &body, &"0".repeat(64));
    let spec = fx.store.add_custom(&url).unwrap();
    let (result, _) = fx.download(&spec);
    assert!(matches!(result, Err(Error::ChecksumMismatch { .. })), "{result:?}");
}

#[test]
fn custom_models_without_a_digest_are_verified_by_size_and_header() {
    let fx = fixture();
    let body = gguf_body(30_000, 13);
    fx.server.add("/plain/Plain-Q8_0.gguf", Resource::new(body.clone()).etag("\"p\""));
    let spec = fx.store.add_custom(&fx.server.url("/plain/Plain-Q8_0.gguf")).unwrap();
    assert_eq!(spec.sha256, None);
    assert_eq!(spec.size_bytes, 30_000);
    assert_eq!(spec.quantization, "Q8_0");
    assert_eq!(fs::read(fx.download(&spec).0.unwrap()).unwrap(), body);
}

#[test]
fn custom_ids_never_collide() {
    let fx = fixture();
    let body = gguf_body(1_000, 14);
    fx.server.add("/one/m.gguf", Resource::new(body.clone()));
    fx.server.add("/two/m.gguf", Resource::new(body.clone()));
    fx.server.add("/three/Qwen3.5-4B-Q4_K_M.gguf", Resource::new(body));
    let first = fx.store.add_custom(&fx.server.url("/one/m.gguf")).unwrap();
    let second = fx.store.add_custom(&fx.server.url("/two/m.gguf")).unwrap();
    assert_eq!((first.id.as_str(), second.id.as_str()), ("m", "m-2"));
    let clash = fx.store.add_custom(&fx.server.url("/three/Qwen3.5-4B-Q4_K_M.gguf")).unwrap();
    assert_eq!(clash.id, "qwen3.5-4b-q4_k_m-2");
}

#[test]
fn custom_urls_are_validated_before_any_request() {
    let fx = fixture();
    let cases = [
        "",
        "not a url",
        "http://example.com/m.gguf",
        "ftp://example.com/m.gguf",
        "https://user:pw@example.com/m.gguf",
        "https://example.com/model.bin",
        "https://example.com/model-00001-of-00003.gguf",
        "file:///tmp/m.gguf",
    ];
    for url in cases {
        let error = fx.store.add_custom(url).unwrap_err();
        assert!(matches!(error, Error::InvalidUrl(_)), "{url}: {error:?}");
        assert!(!error.to_string().is_empty());
    }
    assert!(fx.server.seen().is_empty());
}

#[test]
fn bad_custom_targets_are_reported() {
    let fx = fixture();
    let html = b"<!doctype html><html>Sign in</html>".repeat(100);
    fx.server.add("/page/x.gguf", Resource::new(html));
    assert!(matches!(fx.store.add_custom(&fx.server.url("/page/x.gguf")), Err(Error::NotGguf)));
    assert!(matches!(
        fx.store.add_custom(&fx.server.url("/absent/x.gguf")),
        Err(Error::Http { status: 404 })
    ));
    assert!(fx.store.models().iter().all(|m| !m.custom));
    assert!(!fx.dir.path().join("custom.json").exists());
}

#[test]
fn a_damaged_custom_index_is_ignored_then_set_aside() {
    let fx = fixture();
    let index = fx.dir.path().join("custom.json");
    fs::write(&index, b"{ this is not json").unwrap();
    assert_eq!(fx.store.models().len(), crate::catalog::catalog().len());

    let body = gguf_body(1_000, 15);
    fx.server.add("/fresh.gguf", Resource::new(body));
    let spec = fx.store.add_custom(&fx.server.url("/fresh.gguf")).unwrap();
    assert!(fx.dir.path().join("custom.json.bad").exists(), "the damaged file is kept");
    assert_eq!(fx.store.models().last().unwrap(), &spec);
}

#[test]
fn hostile_index_entries_are_skipped() {
    let fx = fixture();
    let good = serde_json::json!({
        "id": "good", "name": "Good", "description": "d.", "parameters": "1B",
        "quantization": "Q4_0", "size_bytes": 10, "sha256": null,
        "url": "https://example.com/good.gguf", "license": "MIT",
        "homepage": "https://example.com/", "context_tokens": 0, "custom": true
    });
    let with = |overrides: serde_json::Value| {
        let mut entry = good.clone();
        for (key, value) in overrides.as_object().unwrap() {
            entry[key] = value.clone();
        }
        entry
    };
    let catalog_id = crate::catalog::catalog()[0].id.clone();
    let entries = vec![
        with(serde_json::json!({ "id": "../evil" })),
        with(serde_json::json!({ "id": "bad-url", "url": "http://example.com/x.gguf" })),
        with(serde_json::json!({ "id": "zero", "size_bytes": 0 })),
        with(serde_json::json!({ "id": "digest", "sha256": "nothex" })),
        with(serde_json::json!({ "id": catalog_id })),
        good.clone(),
        good,
    ];
    let index = serde_json::json!({ "models": entries });
    fs::write(fx.dir.path().join("custom.json"), index.to_string()).unwrap();
    let custom: Vec<ModelSpec> = fx.store.models().into_iter().filter(|m| m.custom).collect();
    assert_eq!(custom.len(), 1);
    assert_eq!(custom[0].id, "good");
}

#[test]
fn the_index_is_replaced_atomically() {
    let fx = fixture();
    fx.server.add("/a.gguf", Resource::new(gguf_body(1_000, 1)));
    fx.store.add_custom(&fx.server.url("/a.gguf")).unwrap();
    let names: Vec<String> = fs::read_dir(fx.dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["custom.json"], "no temporary files are left behind");
}
