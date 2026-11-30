//! The inference worker: owns the model, reads and extracts one document at a time.
//!
//! The worker is a loop over a private channel. It holds the loaded model in
//! an `Option` and is the only place the model is created, used and dropped:
//!
//! * a job names the model file it needs; a different (or no) loaded model is
//!   dropped and the requested one loaded first, reporting
//!   [`RuntimeState::Loading`] then `Ready`/`Failed`;
//! * after [`IDLE_UNLOAD`](super::IDLE_UNLOAD) without work the model is
//!   dropped and the runtime reported `Idle`;
//! * model removal is routed through here so the file is deleted only after
//!   the model mapping it is gone (Windows cannot delete a mapped file);
//! * on shutdown the model is dropped before the thread exits.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use parsek_extract::Generator;
use parsek_models::{ModelSpec, Store};
use parsek_xlsx::{Table, Workbook};

use super::{Engine, INTERNAL_ERROR, Msg};
use crate::api::{JobId, RuntimeState};
use crate::pipeline::{self, ExtractOptions, Extracted, Fingerprint};

/// Minimum time between two progress reports of one job.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Work for the inference worker.
pub(crate) enum Work {
    /// Read and extract one document.
    Job(JobRequest),
    /// Drop the loaded model, if any.
    Unload,
    /// Unload the model if it is this one, then delete its files.
    Remove(Arc<Store>, ModelSpec),
    /// Drop the model and exit.
    Shutdown,
}

/// Everything the worker needs to process one document.
pub(crate) struct JobRequest {
    pub(crate) id: JobId,
    pub(crate) source: PathBuf,
    pub(crate) model: PathBuf,
    pub(crate) workbook: PathBuf,
    pub(crate) sheet: String,
    pub(crate) options: ExtractOptions,
    pub(crate) cancel: Arc<AtomicBool>,
}

/// What the worker tells the control thread.
pub(crate) enum Report {
    /// The runtime changed state.
    Runtime(RuntimeState),
    /// The document was read.
    Read { id: JobId, pages: u32, fingerprint: Fingerprint },
    /// Extraction progress in `0.0..=1.0` (the first report starts the stage).
    Progress { id: JobId, progress: f32 },
    /// The job left the worker.
    Finished { id: JobId, outcome: Outcome },
    /// A model removal finished.
    Removed { id: String, result: Result<(), String> },
}

/// How a job left the worker.
pub(crate) enum Outcome {
    /// Rows await review.
    Extracted { workbook: PathBuf, table: Table, extracted: Box<Extracted> },
    /// The target sheet is no longer usable; the job should wait for the workbook.
    TargetUnavailable(String),
    /// The cancellation flag was set.
    Cancelled,
    /// A user-presentable failure.
    Failed(String),
}

struct Loaded {
    path: PathBuf,
    generator: Box<dyn Generator + Send>,
}

/// The worker's state; lives on the worker thread only.
pub(crate) struct Worker {
    engine: Engine,
    loaded: Option<Loaded>,
    idle_unload: Duration,
    reports: Sender<Msg>,
}

impl Worker {
    pub(crate) fn new(engine: Engine, idle_unload: Duration, reports: Sender<Msg>) -> Self {
        Self { engine, loaded: None, idle_unload, reports }
    }

    fn report(&self, report: Report) {
        let _ = self.reports.send(Msg::Worker(report));
    }

    /// Processes work until told to stop or the channel closes; the model is
    /// dropped on this thread before returning.
    pub(crate) fn run(mut self, work: &Receiver<Work>) {
        loop {
            let next = if self.loaded.is_some() {
                match work.recv_timeout(self.idle_unload) {
                    Ok(item) => Some(item),
                    Err(RecvTimeoutError::Timeout) => {
                        log::info!("unloading the model after {:?} without work", self.idle_unload);
                        self.unload();
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => None,
                }
            } else {
                work.recv().ok()
            };
            match next {
                Some(Work::Job(request)) => {
                    let id = request.id;
                    let outcome = catch_unwind(AssertUnwindSafe(|| self.process(&request)))
                        .unwrap_or_else(|_| {
                            log::error!("job {id} panicked; dropping the model to be safe");
                            self.unload();
                            Outcome::Failed(INTERNAL_ERROR.to_owned())
                        });
                    self.report(Report::Finished { id, outcome });
                }
                Some(Work::Unload) => self.unload(),
                Some(Work::Remove(store, spec)) => {
                    if self.loaded.as_ref().is_some_and(|l| l.path == store.path(&spec)) {
                        self.unload();
                    }
                    let result = catch_unwind(AssertUnwindSafe(|| store.remove(&spec)))
                        .map_err(|_| INTERNAL_ERROR.to_owned())
                        .and_then(|r| r.map_err(|e| e.to_string()));
                    self.report(Report::Removed { id: spec.id, result });
                }
                Some(Work::Shutdown) | None => break,
            }
        }
        if let Some(loaded) = self.loaded.take() {
            drop(loaded);
            log::info!("model unloaded for shutdown");
        }
    }

    fn unload(&mut self) {
        if self.loaded.take().is_some() {
            self.report(Report::Runtime(RuntimeState::Idle));
        }
    }

    fn process(&mut self, request: &JobRequest) -> Outcome {
        let started = Instant::now();
        let cancel = request.cancel.as_ref();
        let source = match pipeline::read(&request.source, cancel) {
            Ok(source) => source,
            Err(pipeline::Error::Cancelled) => return Outcome::Cancelled,
            Err(error) => return Outcome::Failed(error.to_string()),
        };
        self.report(Report::Read {
            id: request.id,
            pages: u32::try_from(source.pages.len()).unwrap_or(u32::MAX),
            fingerprint: source.fingerprint,
        });
        // The workbook may have changed since it was last shown: use what is on disk now.
        let table = match Workbook::open(&request.workbook)
            .and_then(|book| pipeline::usable_table(&book, &request.sheet))
        {
            Ok(table) => table,
            Err(error) => return Outcome::TargetUnavailable(error.to_string()),
        };
        if cancel.load(Ordering::Relaxed) {
            return Outcome::Cancelled;
        }
        let reports = self.reports.clone();
        let generator = match self.ensure_model(&request.model) {
            Ok(generator) => generator,
            Err(message) => return Outcome::Failed(message),
        };
        let id = request.id;
        let _ = reports.send(Msg::Worker(Report::Progress { id, progress: 0.0 }));
        let mut last = Instant::now();
        let mut progress = |value: f32| {
            if last.elapsed() >= PROGRESS_INTERVAL {
                last = Instant::now();
                let _ = reports.send(Msg::Worker(Report::Progress { id, progress: value }));
            }
        };
        let result = pipeline::extract_with(
            &source,
            &table,
            &request.options,
            generator,
            cancel,
            &mut progress,
        );
        match result {
            Ok(extracted) => {
                log::info!(
                    "job {id}: {} rows, {} warnings in {:.1} s",
                    extracted.rows.len(),
                    extracted.warnings.len(),
                    started.elapsed().as_secs_f32()
                );
                Outcome::Extracted {
                    workbook: request.workbook.clone(),
                    table,
                    extracted: Box::new(extracted),
                }
            }
            Err(pipeline::Error::Cancelled) => Outcome::Cancelled,
            Err(error) => Outcome::Failed(error.to_string()),
        }
    }

    /// The generator for `path`, loading it (and dropping another) if needed.
    fn ensure_model(&mut self, path: &Path) -> Result<&mut (dyn Generator + Send), String> {
        if self.loaded.as_ref().is_some_and(|l| l.path != path) {
            self.loaded = None;
        }
        if self.loaded.is_none() {
            self.report(Report::Runtime(RuntimeState::Loading));
            let started = Instant::now();
            match catch_unwind(AssertUnwindSafe(|| (self.engine)(path))) {
                Ok(Ok(generator)) => {
                    log::info!("model loaded in {:.1} s", started.elapsed().as_secs_f32());
                    self.loaded = Some(Loaded { path: path.to_path_buf(), generator });
                    self.report(Report::Runtime(RuntimeState::Ready));
                }
                Ok(Err(message)) => {
                    log::warn!("model load failed: {message}");
                    self.report(Report::Runtime(RuntimeState::Failed(message.clone())));
                    return Err(message);
                }
                Err(_) => {
                    self.report(Report::Runtime(RuntimeState::Failed(INTERNAL_ERROR.to_owned())));
                    return Err(INTERNAL_ERROR.to_owned());
                }
            }
        }
        match self.loaded.as_mut() {
            Some(loaded) => Ok(loaded.generator.as_mut()),
            None => Err(INTERNAL_ERROR.to_owned()),
        }
    }
}
