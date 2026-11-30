//! Process-wide llama.cpp backend.
//!
//! llama.cpp's backend (ggml device registry, Metal/Vulkan/CUDA state) is a
//! process global that must be initialised once and should live until exit.
//! It is created lazily on the first [`crate::Model::load`] and never freed;
//! models and contexts are freed when dropped, so loading, dropping and loading
//! again is supported. The log callback is installed first so that no native
//! message ever reaches stderr.
//!
//! On x86, llama.cpp is compiled for a fixed instruction-set level (see
//! `BUILD.md`). Running such a build on an older CPU would crash with an
//! illegal instruction the first time a kernel runs, so the compiled-in
//! extensions are compared with the processor's before anything else happens
//! and a clear error is returned instead.

use std::sync::OnceLock;

use llama_cpp_2::llama_backend::LlamaBackend;

use crate::Error;
use crate::ffi;

static BACKEND: OnceLock<Result<LlamaBackend, String>> = OnceLock::new();

/// Returns the process-wide backend, initialising it on first use.
///
/// # Errors
///
/// [`Error::Backend`] if the processor lacks instruction-set extensions this
/// build of llama.cpp requires, or if llama.cpp was already initialised by
/// other code in this process (through another binding).
pub(crate) fn get() -> Result<&'static LlamaBackend, Error> {
    BACKEND
        .get_or_init(|| {
            ffi::install_log_callback();
            check_cpu_support()?;
            LlamaBackend::init().map_err(|e| format!("llama.cpp could not be initialised ({e})"))
        })
        .as_ref()
        .map_err(|e| Error::Backend(e.clone()))
}

/// Fails if llama.cpp was compiled for instruction-set extensions this CPU
/// lacks.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn check_cpu_support() -> Result<(), String> {
    let missing: Vec<&str> = ffi::compiled_x86_features()
        .into_iter()
        .filter(|&(name, required)| required && !cpu_has(name))
        .map(|(name, _)| name)
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "this build requires a processor with {}, which this computer does not have; \
             a build for older processors is needed",
            missing.join(", ").to_uppercase()
        ))
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn cpu_has(feature: &str) -> bool {
    match feature {
        "avx" => std::arch::is_x86_feature_detected!("avx"),
        "avx2" => std::arch::is_x86_feature_detected!("avx2"),
        "fma" => std::arch::is_x86_feature_detected!("fma"),
        "f16c" => std::arch::is_x86_feature_detected!("f16c"),
        "bmi2" => std::arch::is_x86_feature_detected!("bmi2"),
        "avx512f" => std::arch::is_x86_feature_detected!("avx512f"),
        _ => false,
    }
}

#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
#[expect(clippy::unnecessary_wraps, reason = "same signature as the x86 version")]
fn check_cpu_support() -> Result<(), String> {
    Ok(())
}
