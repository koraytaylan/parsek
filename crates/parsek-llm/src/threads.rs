//! CPU thread-count heuristics.
//!
//! Token generation is memory-bandwidth bound: once every *performance* core
//! is busy, adding efficiency cores or SMT siblings makes each step wait for
//! the slowest thread and usually lowers throughput. Prompt processing is
//! compute bound and scales with every logical CPU. Hence two numbers:
//!
//! * **generation threads** = physical performance cores, detected as
//!   - macOS: `sysctl hw.perflevel0.physicalcpu` (Apple Silicon P-cores),
//!     falling back to `hw.physicalcpu` (Intel Macs: physical cores, no SMT);
//!   - Linux: distinct SMT sibling groups from
//!     `/sys/devices/system/cpu/cpu*/topology/thread_siblings_list`, restricted
//!     to the P-cores listed in `/sys/devices/cpu_core/cpus` on Intel hybrid
//!     CPUs;
//!   - elsewhere (Windows, BSDs): half the logical CPUs on x86/x86-64 when
//!     there are at least four (assumes 2-way SMT, which nearly all x86
//!     desktop and laptop CPUs with ≥ 4 threads have), all logical CPUs on
//!     other architectures (ARM has no SMT);
//!
//!   always clamped to the logical CPUs this process may use (cgroup quotas
//!   and affinity masks are honoured through
//!   [`std::thread::available_parallelism`]);
//! * **batch threads** = all logical CPUs available to the process.
//!
//! An explicit [`crate::ModelOptions::threads`] overrides both.

use std::num::NonZeroUsize;

/// Upper bound for an explicit thread request; llama.cpp gains nothing past
/// this and absurd values would only waste memory on thread stacks.
const MAX_THREADS: u32 = 512;

/// Thread counts handed to llama.cpp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Threads {
    /// Threads used while generating one token at a time.
    pub(crate) generation: u32,
    /// Threads used while processing prompt batches.
    pub(crate) batch: u32,
}

/// Resolves the thread counts for this machine, honouring an explicit request.
pub(crate) fn resolve(requested: Option<u32>) -> Threads {
    let logical = logical_cpus();
    choose(requested, logical, physical_performance_cores())
}

/// Pure decision logic behind [`resolve`].
fn choose(requested: Option<u32>, logical: u32, detected_physical: Option<u32>) -> Threads {
    if let Some(requested) = requested {
        let n = requested.clamp(1, MAX_THREADS);
        return Threads { generation: n, batch: n };
    }
    let logical = logical.max(1);
    let physical = detected_physical.unwrap_or_else(|| fallback_physical(logical));
    Threads { generation: physical.clamp(1, logical), batch: logical }
}

/// Physical-core estimate when the platform offers no topology information.
fn fallback_physical(logical: u32) -> u32 {
    if cfg!(any(target_arch = "x86", target_arch = "x86_64")) && logical >= 4 {
        logical / 2
    } else {
        logical
    }
}

fn logical_cpus() -> u32 {
    std::thread::available_parallelism()
        .map_or(1, NonZeroUsize::get)
        .try_into()
        .unwrap_or(MAX_THREADS)
}

#[cfg(target_os = "macos")]
fn physical_performance_cores() -> Option<u32> {
    crate::ffi::sysctl_u32(c"hw.perflevel0.physicalcpu")
        .or_else(|| crate::ffi::sysctl_u32(c"hw.physicalcpu"))
        .filter(|&n| n > 0)
}

#[cfg(target_os = "linux")]
fn physical_performance_cores() -> Option<u32> {
    use std::collections::BTreeSet;

    let performance_cpus = std::fs::read_to_string("/sys/devices/cpu_core/cpus")
        .ok()
        .and_then(|list| parse_cpu_list(&list));
    let mut cores = BTreeSet::new();
    for entry in std::fs::read_dir("/sys/devices/system/cpu").ok()?.flatten() {
        let name = entry.file_name();
        let Some(index) = name.to_str().and_then(|n| n.strip_prefix("cpu")) else {
            continue;
        };
        let Ok(index) = index.parse::<u32>() else {
            continue;
        };
        if performance_cpus.as_ref().is_some_and(|p| !p.contains(&index)) {
            continue;
        }
        if let Ok(siblings) =
            std::fs::read_to_string(entry.path().join("topology/thread_siblings_list"))
        {
            cores.insert(siblings.trim().to_owned());
        }
    }
    u32::try_from(cores.len()).ok().filter(|&n| n > 0)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn physical_performance_cores() -> Option<u32> {
    None
}

/// Parses a Linux CPU list such as `"0-3,8,10-11"`.
///
/// Returns `None` for malformed input or lists describing more than 65 536
/// CPUs (hostile or corrupt sysfs content must not cause huge allocations).
#[cfg_attr(not(target_os = "linux"), allow(dead_code, reason = "only Linux reads CPU lists"))]
fn parse_cpu_list(list: &str) -> Option<Vec<u32>> {
    const MAX_CPUS: usize = 65_536;
    let mut cpus = Vec::new();
    for part in list.trim().split(',').filter(|p| !p.is_empty()) {
        let (start, end) = part.split_once('-').unwrap_or((part, part));
        let start = start.trim().parse::<u32>().ok()?;
        let end = end.trim().parse::<u32>().ok()?;
        if end < start || cpus.len() + (end - start) as usize >= MAX_CPUS {
            return None;
        }
        cpus.extend(start..=end);
    }
    Some(cpus)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]
mod tests {
    use super::*;

    #[test]
    fn explicit_request_overrides_both_and_is_clamped() {
        assert_eq!(choose(Some(6), 16, Some(12)), Threads { generation: 6, batch: 6 });
        assert_eq!(choose(Some(0), 16, Some(12)), Threads { generation: 1, batch: 1 });
        assert_eq!(choose(Some(100_000), 16, None).generation, MAX_THREADS);
    }

    #[test]
    fn detected_performance_cores_drive_generation() {
        // Apple M3 Max: 12 P-cores, 16 logical CPUs.
        assert_eq!(choose(None, 16, Some(12)), Threads { generation: 12, batch: 16 });
    }

    #[test]
    fn detection_is_clamped_to_usable_cpus() {
        // A container limited to 4 CPUs on a 32-core host.
        assert_eq!(choose(None, 4, Some(32)), Threads { generation: 4, batch: 4 });
    }

    #[test]
    fn fallback_halves_smt_on_x86_only() {
        let threads = choose(None, 16, None);
        if cfg!(any(target_arch = "x86", target_arch = "x86_64")) {
            assert_eq!(threads.generation, 8);
        } else {
            assert_eq!(threads.generation, 16);
        }
        assert_eq!(choose(None, 2, None).generation, 2);
        assert_eq!(choose(None, 0, None), Threads { generation: 1, batch: 1 });
    }

    #[test]
    fn resolve_yields_sane_values_on_this_machine() {
        let threads = resolve(None);
        assert!(threads.generation >= 1);
        assert!(threads.generation <= threads.batch);
    }

    #[test]
    fn parses_cpu_lists() {
        assert_eq!(parse_cpu_list("0-3,8,10-11\n"), Some(vec![0, 1, 2, 3, 8, 10, 11]));
        assert_eq!(parse_cpu_list(""), Some(vec![]));
        assert_eq!(parse_cpu_list("3-1"), None);
        assert_eq!(parse_cpu_list("a"), None);
        assert_eq!(parse_cpu_list("0-4000000000"), None);
    }
}
