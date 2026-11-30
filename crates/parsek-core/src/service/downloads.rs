//! Download and custom-model threads.
//!
//! A download runs [`Store::download`] on its own thread so several can run
//! at once; its progress is throttled here to at most ten reports per second
//! (phase changes and completion always go through) and carries a smoothed
//! transfer rate. Cancellation keeps the partial file, which the store
//! resumes on the next attempt.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use parsek_models::{ModelSpec, Phase, Progress, Store};

use super::{Downloader, INTERNAL_ERROR, Msg};
use crate::api::InstallState;

/// Minimum time between two progress reports of one download.
const REPORT_INTERVAL: Duration = Duration::from_millis(100);
/// Weight of the newest sample in the exponentially smoothed rate.
const RATE_SMOOTHING: f64 = 0.3;

/// What download threads tell the control thread.
pub(crate) enum Report {
    /// New progress of a running download.
    Progress { id: String, state: InstallState },
    /// A download ended.
    Finished { id: String, ended: Ended },
    /// A custom model was registered (or could not be).
    CustomAdded(Result<ModelSpec, String>),
}

/// How a download ended.
pub(crate) enum Ended {
    /// The model is on disk and verified.
    Installed,
    /// Cancelled; the partial file is kept.
    Cancelled,
    /// A user-presentable failure.
    Failed(String),
}

/// Starts downloading `spec` on a new thread.
///
/// # Errors
///
/// When the thread cannot be spawned.
pub(crate) fn spawn(
    downloader: Downloader,
    store: Arc<Store>,
    spec: ModelSpec,
    cancel: Arc<AtomicBool>,
    reports: Sender<Msg>,
) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new().name("parsek-download".into()).spawn(move || {
        let id = spec.id.clone();
        let mut throttle = Throttle::default();
        let progress_reports = reports.clone();
        let mut on_progress = |progress: Progress| {
            if let Some(state) = throttle.update(progress, Instant::now()) {
                let report = Report::Progress { id: id.clone(), state };
                let _ = progress_reports.send(Msg::Download(report));
            }
        };
        let ended = match catch_unwind(AssertUnwindSafe(|| {
            downloader(&store, &spec, &cancel, &mut on_progress)
        })) {
            Ok(Ok(())) => Ended::Installed,
            Ok(Err(parsek_models::Error::Cancelled)) => Ended::Cancelled,
            Ok(Err(error)) => Ended::Failed(error.to_string()),
            Err(_) => Ended::Failed(INTERNAL_ERROR.to_owned()),
        };
        let _ = reports.send(Msg::Download(Report::Finished { id: spec.id, ended }));
    })
}

/// Registers a custom model on a new, detached thread (the network probe
/// cannot be cancelled; the thread holds nothing that needs cleaning up).
pub(crate) fn add_custom(store: Arc<Store>, url: String, reports: Sender<Msg>) {
    let spawned = thread::Builder::new().name("parsek-add-model".into()).spawn(move || {
        let result = catch_unwind(AssertUnwindSafe(|| store.add_custom(&url)))
            .unwrap_or_else(|_| Err(parsek_models::Error::InvalidUrl(INTERNAL_ERROR.to_owned())))
            .map_err(|e| e.to_string());
        let _ = reports.send(Msg::Download(Report::CustomAdded(result)));
    });
    if let Err(error) = spawned {
        log::error!("cannot start a thread to add a model: {error}");
    }
}

/// Turns raw progress callbacks into throttled install states.
#[derive(Debug, Default)]
struct Throttle {
    last_report: Option<Instant>,
    last_phase: Option<Phase>,
    sample: Option<(Instant, u64)>,
    rate: f64,
}

impl Throttle {
    fn update(&mut self, progress: Progress, now: Instant) -> Option<InstallState> {
        if let Some((then, bytes)) = self.sample {
            let elapsed = now.duration_since(then).as_secs_f64();
            if elapsed >= 0.05 && progress.received_bytes >= bytes {
                #[allow(clippy::cast_precision_loss, reason = "a rate needs no precision")]
                let current = (progress.received_bytes - bytes) as f64 / elapsed;
                self.rate = if self.rate == 0.0 {
                    current
                } else {
                    RATE_SMOOTHING * current + (1.0 - RATE_SMOOTHING) * self.rate
                };
                self.sample = Some((now, progress.received_bytes));
            } else if progress.received_bytes < bytes {
                // The server forced a restart from zero.
                self.sample = Some((now, progress.received_bytes));
            }
        } else {
            self.sample = Some((now, progress.received_bytes));
        }
        let due = self.last_report.is_none_or(|t| now.duration_since(t) >= REPORT_INTERVAL)
            || self.last_phase != Some(progress.phase)
            || progress.received_bytes >= progress.total_bytes;
        if !due {
            return None;
        }
        self.last_report = Some(now);
        self.last_phase = Some(progress.phase);
        Some(match progress.phase {
            Phase::Verifying => InstallState::Verifying,
            Phase::Downloading => InstallState::Downloading {
                received_bytes: progress.received_bytes,
                total_bytes: progress.total_bytes,
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "a non-negative rate far below u64::MAX"
                )]
                bytes_per_second: self.rate.max(0.0) as u64,
            },
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::*;

    fn progress(received: u64, phase: Phase) -> Progress {
        Progress { received_bytes: received, total_bytes: 1000, phase }
    }

    #[test]
    fn throttles_to_ten_per_second_and_smooths_the_rate() {
        let mut throttle = Throttle::default();
        let t0 = Instant::now();
        assert!(throttle.update(progress(0, Phase::Downloading), t0).is_some());
        let mut reports = 0;
        for ms in 1..=1000u64 {
            let at = t0 + Duration::from_millis(ms);
            if throttle.update(progress(ms / 2, Phase::Downloading), at).is_some() {
                reports += 1;
            }
        }
        assert!((9..=11).contains(&reports), "{reports}");
        let Some(InstallState::Downloading { bytes_per_second, .. }) =
            throttle.update(progress(600, Phase::Downloading), t0 + Duration::from_millis(1200))
        else {
            panic!("expected a report");
        };
        assert!((400..=700).contains(&bytes_per_second), "{bytes_per_second}");
    }

    #[test]
    fn phase_changes_and_completion_always_report() {
        let mut throttle = Throttle::default();
        let t0 = Instant::now();
        throttle.update(progress(10, Phase::Downloading), t0);
        assert!(throttle.update(progress(20, Phase::Downloading), t0).is_none());
        assert!(throttle.update(progress(1000, Phase::Downloading), t0).is_some());
        assert_eq!(
            throttle.update(progress(1000, Phase::Verifying), t0),
            Some(InstallState::Verifying)
        );
    }
}
