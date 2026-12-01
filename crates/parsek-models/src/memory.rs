//! Memory probing and the "will this model fit?" judgement.
//!
//! # How fit is decided
//!
//! A model needs RAM for its weights (the file size, since the file is memory
//! mapped or copied as-is) plus the key/value cache and compute buffers of the
//! context it is run with. The cache size depends on the architecture, which
//! the catalog does not carry; the estimate used here scales with the model
//! and is deliberately on the cautious side:
//!
//! ```text
//! context  = min(model's trained context, 8192 tokens)     (what Parsek runs)
//! required = size_bytes + size_bytes * context / 32768     (= +25 % at 8192)
//! ```
//!
//! The operating system and the user's other applications also need memory, so
//! a fixed reserve is kept free:
//!
//! | Verdict       | Condition                                                  |
//! |---------------|------------------------------------------------------------|
//! | `Comfortable` | `required <= total - max(4 GiB, total / 4)`                |
//! | `Tight`       | `required <= total - 2 GiB` (works, but expect pressure)   |
//! | `TooLarge`    | anything bigger                                            |
//! | `Unknown`     | total memory could not be determined                       |
//!
//! `recommended` picks, among catalog models that are `Comfortable` and whose
//! file is at most [`RECOMMENDED_CEILING_BYTES`], the one with the largest
//! file: within one quantization family a bigger file means more parameters,
//! which is the best capability proxy available offline.

use std::cmp::Reverse;

use crate::catalog::ModelSpec;

const GIB: u64 = 1 << 30;

/// Tokens of context Parsek runs models with; used for the cache estimate.
const WORKING_CONTEXT_TOKENS: u64 = 8192;
/// The cache estimate is `size * context / CACHE_DIVISOR`.
const CACHE_DIVISOR: u64 = 32_768;
/// Memory always left to the OS and other applications for a `Comfortable` fit.
const COMFORTABLE_RESERVE_MIN: u64 = 4 * GIB;
/// ... or this fraction of installed memory (1/4), whichever is larger.
const COMFORTABLE_RESERVE_DIVISOR: u64 = 4;
/// Memory left to the OS for a `Tight` fit.
const TIGHT_RESERVE: u64 = 2 * GIB;

/// Largest file (8 GiB) that is ever *recommended* as a first choice.
///
/// Invoice and bill extraction does not need the biggest model that fits: a
/// mid-size model is accurate enough, while an 18 GiB download and slow
/// generation make a poor first run, even on a 128 GB machine. The value sits
/// between the 6.5 GiB 12B model and the 13-18 GiB models of the current
/// catalog, so 8 GiB machines still get the 4B model, 16 GiB machines the 12B
/// model, and larger machines never get more than that. Bigger models stay
/// listed and selectable; they are just never the default.
pub const RECOMMENDED_CEILING_BYTES: u64 = 8 * GIB;

/// How well a model fits into this machine's memory. See the module
/// documentation for the formula.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// Fits with headroom to spare.
    Comfortable,
    /// Fits, but leaves little memory for anything else.
    Tight,
    /// Larger than the memory this machine can offer.
    TooLarge,
    /// Installed memory could not be determined.
    Unknown,
}

/// Physical memory installed in this machine, in bytes, or `None` when it
/// cannot be determined (an unsupported platform or a refused query).
///
/// Linux reads `/proc/meminfo`, macOS asks `sysctl hw.memsize` and Windows
/// calls `GlobalMemoryStatusEx`; none of them needs an extra dependency.
#[must_use]
pub fn total_memory() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        parse_meminfo(&std::fs::read_to_string("/proc/meminfo").ok()?)
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        crate::sys::physical_memory()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

/// Extracts `MemTotal` (reported in KiB) from the text of `/proc/meminfo`.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code, reason = "Linux only"))]
fn parse_meminfo(text: &str) -> Option<u64> {
    let line = text.lines().find_map(|line| line.strip_prefix("MemTotal:"))?;
    let mut fields = line.split_whitespace();
    let kib: u64 = fields.next()?.parse().ok()?;
    match fields.next() {
        Some(unit) if unit.eq_ignore_ascii_case("kb") => kib.checked_mul(1024).filter(|&b| b > 0),
        _ => None,
    }
}

/// Memory the model needs to run, in bytes (weights plus cache estimate).
fn required_bytes(spec: &ModelSpec) -> u64 {
    let context = match u64::from(spec.context_tokens) {
        0 => WORKING_CONTEXT_TOKENS,
        trained => trained.min(WORKING_CONTEXT_TOKENS),
    };
    let cache = u128::from(spec.size_bytes) * u128::from(context) / u128::from(CACHE_DIVISOR);
    spec.size_bytes.saturating_add(u64::try_from(cache).unwrap_or(u64::MAX))
}

/// How well `spec` fits into `total_memory` bytes of RAM (see
/// [`total_memory`]; `None` yields [`Fit::Unknown`]).
///
/// The thresholds are documented in the module docs and covered by tests.
#[must_use]
pub fn fit(spec: &ModelSpec, total_memory: Option<u64>) -> Fit {
    let Some(total) = total_memory else { return Fit::Unknown };
    let required = required_bytes(spec);
    let comfortable_reserve = COMFORTABLE_RESERVE_MIN.max(total / COMFORTABLE_RESERVE_DIVISOR);
    if required <= total.saturating_sub(comfortable_reserve) {
        Fit::Comfortable
    } else if required <= total.saturating_sub(TIGHT_RESERVE) {
        Fit::Tight
    } else {
        Fit::TooLarge
    }
}

/// The model to suggest on first run: the most capable non-custom model in
/// `specs` that fits comfortably and whose file is at most
/// [`RECOMMENDED_CEILING_BYTES`] (see there for why), or `None` when memory is
/// unknown or nothing qualifies.
///
/// "Most capable" is the largest file, ties broken by identifier so the answer
/// is deterministic.
#[must_use]
pub fn recommended(specs: &[ModelSpec], total_memory: Option<u64>) -> Option<&ModelSpec> {
    specs
        .iter()
        .filter(|spec| {
            !spec.custom
                && spec.size_bytes <= RECOMMENDED_CEILING_BYTES
                && fit(spec, total_memory) == Fit::Comfortable
        })
        .min_by_key(|spec| (Reverse(spec.size_bytes), &spec.id))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::catalog::catalog;

    fn spec(id: &str, size: u64, context: u32) -> ModelSpec {
        ModelSpec {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            parameters: String::new(),
            quantization: String::new(),
            size_bytes: size,
            sha256: None,
            url: "https://example.com/m.gguf".into(),
            license: String::new(),
            homepage: String::new(),
            context_tokens: context,
            custom: false,
        }
    }

    #[test]
    fn meminfo_parsing() {
        let text = "MemTotal:       16314476 kB\nMemFree:  1 kB\n";
        assert_eq!(parse_meminfo(text), Some(16_314_476 * 1024));
        assert_eq!(parse_meminfo("MemFree: 1 kB\n"), None);
        assert_eq!(parse_meminfo("MemTotal: lots kB\n"), None);
        assert_eq!(parse_meminfo("MemTotal: 5 MB\n"), None);
        assert_eq!(parse_meminfo("MemTotal: 0 kB\n"), None);
        assert_eq!(parse_meminfo("MemTotal: 18446744073709551615 kB\n"), None);
        assert_eq!(parse_meminfo(""), None);
    }

    #[test]
    fn this_machine_reports_memory() {
        if cfg!(any(target_os = "linux", target_os = "macos", windows)) {
            let total = total_memory().expect("a supported platform reports its memory");
            assert!(total >= 256 << 20, "{total}");
        }
    }

    #[test]
    fn required_memory_adds_a_cache_estimate() {
        // 8192 / 32768 = a quarter of the weights at the working context.
        assert_eq!(required_bytes(&spec("a", 4 * GIB, 262_144)), 5 * GIB);
        // A model trained for a shorter context needs proportionally less.
        assert_eq!(required_bytes(&spec("a", 4 * GIB, 4096)), 4 * GIB + GIB / 2);
        // Unknown context is treated as the working context.
        assert_eq!(required_bytes(&spec("a", 4 * GIB, 0)), 5 * GIB);
        // No overflow on absurd input.
        assert_eq!(required_bytes(&spec("a", u64::MAX, u32::MAX)), u64::MAX);
    }

    #[test]
    fn fit_thresholds_at_the_boundaries() {
        // required = 1.25 * size. A 16 GiB machine keeps 4 GiB free for
        // Comfortable: required must be <= 12 GiB, i.e. size <= 9.6 GiB.
        let total = Some(16 * GIB);
        let comfortable_max = 12 * GIB * 4 / 5;
        assert_eq!(fit(&spec("a", comfortable_max, 8192), total), Fit::Comfortable);
        assert_eq!(fit(&spec("a", comfortable_max + 1024, 8192), total), Fit::Tight);
        // Tight: required <= 14 GiB, i.e. size <= 11.2 GiB.
        let tight_max = 14 * GIB * 4 / 5;
        assert_eq!(fit(&spec("a", tight_max, 8192), total), Fit::Tight);
        assert_eq!(fit(&spec("a", tight_max + 1024, 8192), total), Fit::TooLarge);
    }

    #[test]
    fn reserve_scales_on_large_machines() {
        // 64 GiB keeps a quarter (16 GiB) free: required <= 48 GiB.
        let total = Some(64 * GIB);
        let comfortable_max = 48 * GIB * 4 / 5;
        assert_eq!(fit(&spec("a", comfortable_max, 8192), total), Fit::Comfortable);
        assert_eq!(fit(&spec("a", comfortable_max + 1024, 8192), total), Fit::Tight);
    }

    #[test]
    fn tiny_machines_and_unknown_memory() {
        let model = spec("a", GIB, 8192);
        assert_eq!(fit(&model, Some(GIB)), Fit::TooLarge);
        assert_eq!(fit(&model, Some(0)), Fit::TooLarge);
        assert_eq!(fit(&model, None), Fit::Unknown);
    }

    #[test]
    fn recommendation_picks_the_largest_comfortable_model_under_the_ceiling() {
        let specs = vec![
            spec("small", 2 * GIB, 8192),
            spec("mid", 6 * GIB, 8192),
            spec("big", 20 * GIB, 8192),
        ];
        assert_eq!(recommended(&specs, Some(8 * GIB)).unwrap().id, "small");
        assert_eq!(recommended(&specs, Some(16 * GIB)).unwrap().id, "mid");
        // "big" fits a 64 GiB machine comfortably but is above the ceiling.
        assert_eq!(recommended(&specs, Some(64 * GIB)).unwrap().id, "mid");
        assert!(recommended(&specs, Some(2 * GIB)).is_none());
        assert!(recommended(&specs, None).is_none());
        assert!(recommended(&[], Some(64 * GIB)).is_none());
        let only_big = vec![spec("big", 20 * GIB, 8192)];
        assert!(recommended(&only_big, Some(128 * GIB)).is_none());
        let at_ceiling = vec![spec("edge", RECOMMENDED_CEILING_BYTES, 8192)];
        assert!(recommended(&at_ceiling, Some(128 * GIB)).is_some());
    }

    #[test]
    fn recommendation_ignores_custom_models_and_breaks_ties_by_id() {
        let mut custom = spec("custom-huge", 3 * GIB, 8192);
        custom.custom = true;
        let specs = vec![spec("b", 2 * GIB, 8192), custom, spec("a", 2 * GIB, 8192)];
        assert_eq!(recommended(&specs, Some(16 * GIB)).unwrap().id, "a");
    }

    #[test]
    fn real_catalog_recommendations() {
        let specs = catalog();
        let table: [(Option<u64>, Option<&str>); 9] = [
            (Some(4 * GIB), None),
            (Some(5 * GIB), Some("qwen3.5-0.8b-q4_k_m")),
            (Some(6 * GIB), Some("qwen3.5-2b-q4_k_m")),
            (Some(8 * GIB), Some("qwen3.5-4b-q4_k_m")),
            (Some(16 * GIB), Some("gemma-4-12b-it-qat-q4_0")),
            (Some(32 * GIB), Some("gemma-4-12b-it-qat-q4_0")),
            (Some(64 * GIB), Some("gemma-4-12b-it-qat-q4_0")),
            (Some(128 * GIB), Some("gemma-4-12b-it-qat-q4_0")),
            (None, None),
        ];
        for (memory, expected) in table {
            let pick = recommended(specs, memory);
            assert_eq!(pick.map(|m| m.id.as_str()), expected, "{memory:?}");
            if let Some(pick) = pick {
                assert_eq!(fit(pick, memory), Fit::Comfortable);
                assert!(pick.size_bytes <= RECOMMENDED_CEILING_BYTES);
            }
        }
    }
}
