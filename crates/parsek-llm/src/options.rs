//! Load-time options and the pure rules that turn them into llama.cpp settings.

use std::path::PathBuf;

/// Context window requested when the caller does not choose one.
pub const DEFAULT_CONTEXT_TOKENS: u32 = 8192;
/// Smallest context window that will be allocated; anything smaller cannot
/// hold a realistic extraction prompt.
pub const MIN_CONTEXT_TOKENS: u32 = 512;
/// Largest logical batch submitted to llama.cpp while processing a prompt.
const MAX_BATCH_TOKENS: u32 = 2048;
/// Largest physical batch (one compute graph); llama.cpp's default.
const MAX_UBATCH_TOKENS: u32 = 512;

/// How a model is loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelOptions {
    /// Path of the `.gguf` file.
    pub path: PathBuf,
    /// Requested context window in tokens (prompt + output). It is clamped to
    /// at least [`MIN_CONTEXT_TOKENS`] and at most the window the model was
    /// trained with; see [`crate::ModelInfo::context_tokens`] for the result.
    pub context_tokens: u32,
    /// GPU offloading policy.
    pub gpu: Gpu,
    /// CPU threads for generation *and* prompt processing (clamped to
    /// `1..=512`).
    ///
    /// `None` uses all logical CPUs available to the process for prompt
    /// processing and the physical *performance* cores for generation, which
    /// is memory-bound and slowed down by efficiency cores and SMT siblings:
    /// `hw.perflevel0.physicalcpu` on macOS, distinct SMT sibling groups
    /// (P-cores only on Intel hybrid CPUs) from sysfs on Linux, and elsewhere
    /// half the logical CPUs on x86 with at least four of them (assumed 2-way
    /// SMT) or all of them on other architectures.
    pub threads: Option<u32>,
}

impl ModelOptions {
    /// Options with the defaults: [`DEFAULT_CONTEXT_TOKENS`], [`Gpu::Auto`],
    /// automatic thread counts.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            context_tokens: DEFAULT_CONTEXT_TOKENS,
            gpu: Gpu::Auto,
            threads: None,
        }
    }
}

/// GPU offloading policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Gpu {
    /// Offload every layer to the GPU when a GPU backend is compiled in and a
    /// device is present (Metal on Apple Silicon; Vulkan/CUDA/ROCm with the
    /// matching cargo feature). Means CPU on Intel Macs and wherever no GPU
    /// backend exists.
    #[default]
    Auto,
    /// Run entirely on the CPU; no GPU device is touched.
    Disabled,
    /// Offload at most this many layers (the rest run on the CPU). `0` is the
    /// same as [`Gpu::Disabled`].
    Layers(u32),
}

/// What llama.cpp is told about GPU usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GpuPlan {
    /// Layers to offload (`u32::MAX` = all).
    pub(crate) layers: u32,
    /// Hide all GPU devices from llama.cpp.
    pub(crate) cpu_only: bool,
}

impl Gpu {
    pub(crate) fn plan(self) -> GpuPlan {
        // Intel Macs: ggml's Metal backend runs on their AMD/Intel GPUs but is
        // usually slower than the CPU and less tested; keep them on the CPU.
        let gpu_by_default = !cfg!(all(target_os = "macos", target_arch = "x86_64"));
        match self {
            Self::Auto if gpu_by_default => GpuPlan { layers: u32::MAX, cpu_only: false },
            Self::Auto | Self::Disabled | Self::Layers(0) => GpuPlan { layers: 0, cpu_only: true },
            Self::Layers(n) => GpuPlan { layers: n, cpu_only: false },
        }
    }
}

/// The context window that will actually be allocated.
pub(crate) fn effective_context(requested: u32, trained: u32) -> u32 {
    let requested = requested.max(MIN_CONTEXT_TOKENS);
    // Some converters leave the trained length at 0 (unknown): trust the request.
    if trained == 0 { requested } else { requested.min(trained) }
}

/// `(n_batch, n_ubatch)` for a context window.
pub(crate) fn batch_sizes(context: u32) -> (u32, u32) {
    let batch = context.clamp(1, MAX_BATCH_TOKENS);
    (batch, batch.min(MAX_UBATCH_TOKENS))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]
mod tests {
    use super::*;

    #[test]
    fn context_is_clamped_to_model_and_minimum() {
        assert_eq!(effective_context(8192, 40_960), 8192);
        assert_eq!(effective_context(32_768, 4096), 4096);
        assert_eq!(effective_context(0, 4096), MIN_CONTEXT_TOKENS);
        assert_eq!(effective_context(8192, 0), 8192);
        // A model trained on less than the minimum still gets its own window.
        assert_eq!(effective_context(8192, 256), 256);
    }

    #[test]
    fn batches_are_bounded_by_the_context() {
        assert_eq!(batch_sizes(8192), (2048, 512));
        assert_eq!(batch_sizes(1024), (1024, 512));
        assert_eq!(batch_sizes(256), (256, 256));
    }

    #[test]
    fn gpu_policy_maps_to_layers() {
        assert_eq!(Gpu::Disabled.plan(), GpuPlan { layers: 0, cpu_only: true });
        assert_eq!(Gpu::Layers(0).plan(), GpuPlan { layers: 0, cpu_only: true });
        assert_eq!(Gpu::Layers(12).plan(), GpuPlan { layers: 12, cpu_only: false });
        let auto = Gpu::Auto.plan();
        if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
            assert!(auto.cpu_only);
        } else {
            assert_eq!(auto, GpuPlan { layers: u32::MAX, cpu_only: false });
        }
    }

    #[test]
    fn defaults() {
        let options = ModelOptions::new("m.gguf");
        assert_eq!(options.context_tokens, DEFAULT_CONTEXT_TOKENS);
        assert_eq!(options.gpu, Gpu::Auto);
        assert_eq!(options.threads, None);
    }
}
