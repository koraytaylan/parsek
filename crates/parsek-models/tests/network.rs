//! Live checks against Hugging Face. Ignored by default (they need the
//! internet); run them after refreshing the catalog:
//!
//! ```text
//! cargo test -p parsek-models --test network -- --ignored --nocapture
//! ```

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use parsek_models::{Store, catalog};
use ureq::Agent;
use ureq::config::Config;
use ureq::tls::{RootCerts, TlsConfig};

fn agent() -> Agent {
    let tls = TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build();
    let config: Config = Agent::config_builder()
        .user_agent(concat!("parsek/", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        .max_redirects(0)
        .tls_config(tls)
        .build();
    config.into()
}

/// `HEAD`s every catalog URL (not following the redirect: Hugging Face puts the
/// LFS digest and size on the first response) and compares them with the
/// catalog.
#[test]
#[ignore = "needs the internet"]
fn every_catalog_url_exists_with_the_cataloged_size_and_digest() {
    let agent = agent();
    for spec in catalog() {
        let response = agent.head(&spec.url).call().unwrap();
        let status = response.status().as_u16();
        assert!(matches!(status, 200 | 302), "{}: HTTP {status}", spec.id);
        let header = |name: &str| {
            response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned)
        };
        let size: u64 = header("x-linked-size").expect("x-linked-size").parse().unwrap();
        let digest = header("x-linked-etag").expect("x-linked-etag").trim_matches('"').to_owned();
        assert_eq!(size, spec.size_bytes, "{}: size", spec.id);
        assert_eq!(Some(digest.as_str()), spec.sha256.as_deref(), "{}: digest", spec.id);
        println!("ok {} {} bytes sha256 {}", spec.id, size, digest);
    }
}

/// Adds the smallest catalog model through its file-page ("blob") address on a
/// floating revision and checks that the probe learns the cataloged facts and
/// pins the revision to a commit.
#[test]
#[ignore = "needs the internet"]
fn a_blob_page_url_is_probed_like_the_catalog_entry() {
    let spec = catalog().iter().min_by_key(|s| s.size_bytes).unwrap();
    let (repo, file) = spec.url.split_once("/resolve/").unwrap();
    let file = file.split_once('/').unwrap().1;
    let page = format!("{repo}/blob/main/{file}");
    let dir = std::env::temp_dir().join(format!("parsek-models-net-{}", std::process::id()));
    let store = Store::open(&dir).unwrap();
    let probed = store.add_custom(&page).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let pinned = probed.url.strip_prefix(&format!("{repo}/resolve/")).unwrap();
    let commit = pinned.split_once('/').unwrap().0;
    assert_eq!(commit.len(), 40, "the floating revision is pinned: {}", probed.url);
    assert!(pinned.ends_with(file));
    assert_eq!(probed.size_bytes, spec.size_bytes);
    assert_eq!(probed.sha256, spec.sha256);
}

/// Downloads the smallest catalog model for real: stop after ~64 MiB, resume
/// in a "new process" (a new `Store`), and let the downloader verify the
/// SHA-256 from the catalog. Several minutes on a slow link and about 2 GB of
/// disk space.
#[test]
#[ignore = "needs the internet and downloads gigabytes"]
fn the_smallest_model_downloads_resumes_and_verifies() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use parsek_models::{Error, Phase, State};

    let spec = catalog().iter().min_by_key(|s| s.size_bytes).unwrap();
    let dir = std::env::temp_dir().join(format!("parsek-models-dl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let store = Store::open(&dir).unwrap();
    let cancel = AtomicBool::new(false);
    let result = store.download(spec, &cancel, &mut |p| {
        if p.received_bytes >= 64 << 20 {
            cancel.store(true, Ordering::SeqCst);
        }
    });
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    let State::Partial { bytes } = store.state(spec) else { panic!("no partial kept") };
    println!("cancelled with {bytes} bytes on disk");

    let store = Store::open(&dir).unwrap();
    let mut last_phase = Phase::Downloading;
    let mut first = None;
    let path = store
        .download(spec, &AtomicBool::new(false), &mut |p| {
            first.get_or_insert(p);
            last_phase = p.phase;
        })
        .unwrap();
    println!("first report of the resume: {first:?}");
    assert_eq!(last_phase, Phase::Verifying);
    assert_eq!(store.state(spec), State::Installed);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), spec.size_bytes);
    store.remove(spec).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
