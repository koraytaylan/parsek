//! Embeds the application icon and version information into the Windows
//! executable; does nothing for other targets.
//!
//! The decision is made on the *target* (`CARGO_CFG_TARGET_OS`), because a
//! build script is compiled for, and runs on, the host. The resource compiler
//! comes from `winresource`, which is a build-dependency on Windows hosts
//! only; cross-compiling to Windows from another host therefore builds an
//! executable without an icon, with a warning.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let icon = icon_path();
    println!("cargo:rerun-if-changed={}", icon.display());
    assert!(
        icon.is_file(),
        "the Windows application icon is missing: expected {} (generate it with \
         packaging/icon/generate.py)",
        icon.display()
    );
    embed_resources(&icon);
}

/// `packaging/windows/parsek.ico`, relative to the workspace root.
fn icon_path() -> PathBuf {
    let manifest_dir =
        std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from).unwrap_or_default();
    manifest_dir.join("../../packaging/windows/parsek.ico")
}

#[cfg(windows)]
fn embed_resources(icon: &Path) {
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon(&icon.to_string_lossy())
        .set("ProductName", "Parsek")
        .set("FileDescription", "Parsek")
        .set("CompanyName", "Parsek contributors")
        .set("LegalCopyright", "Parsek contributors. Licensed under MIT OR Apache-2.0.")
        .set("InternalName", "parsek")
        .set("OriginalFilename", "parsek.exe");
    if let Err(error) = resource.compile() {
        panic!("embedding the Windows resources (icon, version information) failed: {error}");
    }
}

#[cfg(not(windows))]
fn embed_resources(icon: &Path) {
    println!(
        "cargo:warning=cross-compiling for Windows: {} and the version information are not \
         embedded (winresource only builds on Windows hosts)",
        icon.display()
    );
}
