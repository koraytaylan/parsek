//! Offline tests of the public API: catalog, fit, and a store that never
//! reaches the network.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use parsek_models::{Error, Fit, ModelSpec, State, Store, catalog, fit, recommended, total_memory};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> TempDir {
        let path =
            std::env::temp_dir().join(format!("parsek-models-it-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const GIB: u64 = 1 << 30;

#[test]
fn the_catalog_is_available_and_recommendations_fit() {
    let models = catalog();
    assert!(models.len() >= 5);
    for gib in [8, 16, 32, 64] {
        let pick = recommended(models, Some(gib * GIB)).unwrap();
        assert_eq!(fit(pick, Some(gib * GIB)), Fit::Comfortable);
    }
    assert_eq!(fit(&models[0], None), Fit::Unknown);
    if let Some(total) = total_memory() {
        assert!(total > 0);
    }
}

#[test]
fn a_new_store_lists_the_catalog_and_reports_missing_models() {
    let dir = TempDir::new("list");
    let store = Store::open(dir.0.join("models")).unwrap();
    let models = store.models();
    assert_eq!(models.as_slice(), catalog());
    for spec in &models {
        assert_eq!(store.state(spec), State::Missing);
        assert!(!store.path(spec).exists());
        assert!(store.path(spec).starts_with(store.root()));
    }
}

#[test]
fn removing_an_absent_model_succeeds() {
    let dir = TempDir::new("remove");
    let store = Store::open(&dir.0).unwrap();
    store.remove(&catalog()[0]).unwrap();
}

#[test]
fn bad_custom_addresses_are_rejected_without_network() {
    let dir = TempDir::new("custom");
    let store = Store::open(&dir.0).unwrap();
    for url in ["http://example.com/m.gguf", "https://a:b@example.com/m.gguf", "nonsense"] {
        let error = store.add_custom(url).unwrap_err();
        assert!(matches!(error, Error::InvalidUrl(_)), "{url}");
        assert!(!error.retry_may_help());
    }
}

#[test]
fn unknown_specs_are_refused() {
    let dir = TempDir::new("unknown");
    let store = Store::open(&dir.0).unwrap();
    let mut spec: ModelSpec = catalog()[0].clone();
    spec.id = "../escape".to_owned();
    let cancel = AtomicBool::new(false);
    assert!(matches!(store.download(&spec, &cancel, &mut |_| {}), Err(Error::UnknownModel)));
    assert!(matches!(store.remove(&spec), Err(Error::UnknownModel)));
}

#[test]
fn errors_are_user_presentable_and_chained() {
    use std::error::Error as _;
    let dir = TempDir::new("errors");
    let file = dir.0.join("file");
    fs::write(&file, b"x").unwrap();
    let error = Store::open(&file).unwrap_err();
    assert!(error.source().is_some());
    assert!(error.to_string().ends_with('.'));
}
