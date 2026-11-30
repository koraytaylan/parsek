//! The control thread: all state, every decision.
//!
//! [`Control`] is owned by one thread and mutated only there, so no state is
//! shared and nothing is locked except the ledger (read here, written by the
//! workbook thread). Command handlers for settings, models and the workbook
//! slot live in this file; the job queue is in `jobs.rs`.

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use parsek_models::{ModelSpec, State, Store};

use super::downloads::{self, Ended};
use super::jobs::Job;
use super::worker::{self, Work, Worker};
use super::writer::{self, Task};
use super::{Downloader, Hooks, Msg, Sink};
use crate::api::{
    Command, Event, InstallState, JobId, JobStage, MAX_OWNER_CHARS, MemoryFit, ModelId, ModelView,
    Notice, NoticeLevel, RuntimeState, Settings, TargetProblem, WorkbookState,
};
use crate::config::ServiceConfig;
use crate::error::Error;
use crate::persist;
use crate::pipeline::Ledger;

/// A byte count as the desktop application shows it: binary units, one
/// decimal below 100 of a unit, whole units above, cut off rather than rounded.
pub(super) fn size_label(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut unit = 0;
    let mut tenths = u128::from(bytes) * 10;
    while tenths >= 10 * 1024 && unit + 1 < UNITS.len() {
        tenths /= 1024;
        unit += 1;
    }
    match unit {
        0 => format!("{bytes} B"),
        _ if tenths >= 1000 => format!("{} {}", tenths / 10, UNITS[unit]),
        _ => format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[unit]),
    }
}

/// The normalised form of an owner name: trimmed, at most
/// [`MAX_OWNER_CHARS`] characters, `None` when blank.
pub(super) fn normalize_owner(owner: Option<&str>) -> Option<String> {
    let trimmed = owner?.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(MAX_OWNER_CHARS).collect::<String>().trim_end().to_owned())
}

/// How long shutdown waits for downloads to notice their cancellation. A
/// download blocked on a silent server can take up to the store's idle
/// timeout; it is detached instead (it holds no model and keeps its partial).
const DOWNLOAD_SHUTDOWN_WAIT: Duration = Duration::from_secs(3);

/// A running download.
struct Download {
    cancel: Arc<AtomicBool>,
    state: InstallState,
    /// Delete the model once the download has stopped.
    remove_after: bool,
    thread: JoinHandle<()>,
}

/// All service state; lives on the control thread.
pub(crate) struct Control {
    sink: Sink,
    sender: Sender<Msg>,
    settings_path: PathBuf,
    pub(super) settings: Settings,
    store: Arc<Store>,
    downloader: Downloader,
    specs: Vec<ModelSpec>,
    memory: Option<u64>,
    downloads: HashMap<String, Download>,
    failures: HashMap<String, String>,
    /// Models the service must not download on its own (see `auto_download`).
    pub(super) no_auto_download: HashSet<String>,
    removing: HashSet<String>,
    pub(super) workbook: WorkbookState,
    /// Incremented whenever the workbook slot is pointed at another file.
    pub(super) generation: u64,
    /// Workbook inspections, creations and header writes in flight. While
    /// any is, the target is about to change and no job is started.
    pub(super) pending_target: usize,
    pub(super) jobs: Vec<Job>,
    pub(super) next_job: u64,
    /// The job the inference worker is busy with.
    pub(super) active: Option<JobId>,
    pub(super) ledger: Arc<Mutex<Ledger>>,
    pub(super) work: Sender<Work>,
    worker: Option<JoinHandle<()>>,
    pub(super) tasks: Sender<Task>,
    writer: Option<JoinHandle<()>>,
}

impl Control {
    /// Prepares directories and state, starts the worker threads and emits
    /// the initial snapshots (on the caller's thread, before `start` returns).
    pub(crate) fn start(
        config: &ServiceConfig,
        sink: Sink,
        hooks: Hooks,
        sender: Sender<Msg>,
    ) -> Result<Self, Error> {
        let Hooks { engine, downloader, idle_unload } = hooks;
        let models_dir = config.models_dir();
        for dir in [&config.data_dir, &config.config_dir, &config.log_dir, &models_dir] {
            std::fs::create_dir_all(dir)
                .map_err(|source| Error::Directory { path: dir.clone(), source })?;
        }
        let store = Store::open(&models_dir).map_err(|e| Error::Io(std::io::Error::other(e)))?;
        let settings_path = config.config_dir.join("settings.json");
        let loaded: persist::Loaded<Settings> = persist::load(&settings_path, "settings");
        let ledger = Ledger::open(config.data_dir.join("ledger.json"));
        let mut settings = loaded.value;
        // A hand-edited file may hold anything; keep the documented form.
        settings.owner = normalize_owner(settings.owner.as_deref());
        let workbook = match &settings.workbook {
            Some(path) => writer::inspect(path, settings.sheet.as_deref()),
            None => WorkbookState::None,
        };

        let (work, work_receiver) = mpsc::channel();
        let worker_state = Worker::new(engine, idle_unload, sender.clone());
        let worker = thread::Builder::new()
            .name("parsek-inference".into())
            .spawn(move || worker_state.run(&work_receiver))
            .map_err(Error::Io)?;
        let ledger = Arc::new(Mutex::new(ledger));
        let (tasks, task_receiver) = mpsc::channel();
        let writer_ledger = Arc::clone(&ledger);
        let writer_reports = sender.clone();
        let writer = thread::Builder::new()
            .name("parsek-workbook".into())
            .spawn(move || writer::run(&task_receiver, &writer_ledger, &writer_reports))
            .map_err(Error::Io)?;

        let control = Self {
            sink,
            sender,
            settings_path,
            settings,
            specs: store.models(),
            store: Arc::new(store),
            downloader,
            memory: parsek_models::total_memory(),
            downloads: HashMap::new(),
            failures: HashMap::new(),
            no_auto_download: HashSet::new(),
            removing: HashSet::new(),
            workbook,
            generation: 0,
            pending_target: 0,
            jobs: Vec::new(),
            next_job: 1,
            active: None,
            ledger,
            work,
            worker: Some(worker),
            tasks,
            writer: Some(writer),
        };
        control.emit(Event::Settings(control.settings.clone()));
        control.emit_models();
        control.emit(Event::Runtime(RuntimeState::Idle));
        control.emit(Event::Workbook(control.workbook.clone()));
        if let Some(problem) = loaded.problem {
            control.notice(NoticeLevel::Warning, problem);
        }
        Ok(control)
    }

    /// Processes messages until shutdown, then stops every thread.
    pub(crate) fn run(mut self, receiver: &Receiver<Msg>) {
        while let Ok(message) = receiver.recv() {
            if matches!(message, Msg::Shutdown) {
                break;
            }
            if catch_unwind(AssertUnwindSafe(|| self.handle(message))).is_err() {
                log::error!("a message handler panicked; the service continues");
            }
        }
        self.shutdown(receiver);
    }

    fn handle(&mut self, message: Msg) {
        match message {
            Msg::Command(command) => self.command(command),
            Msg::Worker(report) => self.worker_report(report),
            Msg::Writer(report) => self.writer_report(report),
            Msg::Download(report) => self.download_report(report),
            Msg::Shutdown => {}
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::DownloadModel(id) => {
                self.no_auto_download.remove(id.as_str());
                if let Some(spec) = self.spec(&id).cloned() {
                    self.start_download(spec);
                } else {
                    self.notice(
                        NoticeLevel::Error,
                        format!("There is no model called \u{201c}{id}\u{201d}."),
                    );
                }
            }
            Command::CancelDownload(id) => {
                if let Some(download) = self.downloads.get(id.as_str()) {
                    download.cancel.store(true, Ordering::Relaxed);
                    // The user said no: do not start it again on our own.
                    self.no_auto_download.insert(id.as_str().to_owned());
                }
            }
            Command::RemoveModel(id) => self.remove_model(&id),
            Command::SelectModel(id) => self.select_model(&id),
            Command::AddCustomModel { url } => {
                downloads::add_custom(Arc::clone(&self.store), url, self.sender.clone());
            }
            Command::OpenWorkbook(path) => self.open_workbook(path),
            Command::CreateWorkbook(path) => {
                let path = std::path::absolute(&path).unwrap_or(path);
                self.pending_target += 1;
                self.send_task(Task::Create { path });
            }
            Command::CloseWorkbook => {
                self.point_at_workbook(None);
                self.set_workbook(WorkbookState::None);
            }
            Command::RefreshWorkbook => self.refresh_workbook(),
            Command::SelectSheet(sheet) => self.select_sheet(sheet),
            Command::WriteDefaultHeaders => self.write_default_headers(),
            Command::AddPaths(paths) => self.add_paths(paths),
            Command::CancelJob(id) => self.cancel_job(id),
            Command::RetryJob(id) => self.retry_job(id),
            Command::ApproveJob { id, rows } => self.approve_job(id, rows),
            Command::DismissJob(id) => self.dismiss_job(id),
            Command::ClearFinished => self.clear_finished(),
            Command::SetAutoAppend(on) => self.update_settings(|s| s.auto_append = on),
            Command::SetGranularity(granularity) => {
                self.update_settings(|s| s.granularity = granularity);
            }
            Command::SetTheme(theme) => self.update_settings(|s| s.theme = theme),
            Command::SetOwner(owner) => self.set_owner(owner.as_deref()),
        }
    }

    // -----------------------------------------------------------------------
    // Events
    // -----------------------------------------------------------------------

    pub(super) fn emit(&self, event: Event) {
        (self.sink)(event);
    }

    pub(super) fn notice(&self, level: NoticeLevel, message: impl Into<String>) {
        self.emit(Event::Notice(Notice { level, message: message.into() }));
    }

    // -----------------------------------------------------------------------
    // Settings
    // -----------------------------------------------------------------------

    /// Applies `change`; saves and reports the settings if they changed.
    pub(super) fn update_settings(&mut self, change: impl FnOnce(&mut Settings)) {
        let before = self.settings.clone();
        change(&mut self.settings);
        if self.settings == before {
            return;
        }
        if let Err(error) = persist::save(&self.settings_path, &self.settings) {
            log::warn!("cannot save settings: {error}");
            self.notice(
                NoticeLevel::Warning,
                format!(
                    "Your settings could not be saved ({error}); they apply until Parsek quits."
                ),
            );
        }
        self.emit(Event::Settings(self.settings.clone()));
    }

    // -----------------------------------------------------------------------
    // Models
    // -----------------------------------------------------------------------

    /// `true` when `id` names a known model.
    pub(super) fn has_model(&self, id: &ModelId) -> bool {
        self.spec(id).is_some()
    }

    fn spec(&self, id: &ModelId) -> Option<&ModelSpec> {
        self.specs.iter().find(|s| s.id == id.as_str())
    }

    fn install_state(&self, spec: &ModelSpec) -> InstallState {
        if let Some(download) = self.downloads.get(&spec.id) {
            return download.state.clone();
        }
        match self.store.state(spec) {
            State::Installed => InstallState::Installed,
            other => match self.failures.get(&spec.id) {
                Some(message) => InstallState::Failed(message.clone()),
                None => InstallState::NotInstalled {
                    partial_bytes: match other {
                        State::Partial { bytes } => bytes,
                        _ => 0,
                    },
                },
            },
        }
    }

    pub(super) fn emit_models(&self) {
        let recommended = parsek_models::recommended(&self.specs, self.memory).map(|s| &s.id);
        let views = self
            .specs
            .iter()
            .map(|spec| ModelView {
                id: ModelId::new(spec.id.as_str()),
                name: spec.name.clone(),
                description: spec.description.clone(),
                parameters: spec.parameters.clone(),
                quantization: spec.quantization.clone(),
                size_bytes: spec.size_bytes,
                license: spec.license.clone(),
                homepage: spec.homepage.clone(),
                custom: spec.custom,
                recommended: recommended == Some(&spec.id),
                fit: match parsek_models::fit(spec, self.memory) {
                    parsek_models::Fit::Comfortable => MemoryFit::Comfortable,
                    parsek_models::Fit::Tight => MemoryFit::Tight,
                    parsek_models::Fit::TooLarge => MemoryFit::TooLarge,
                    parsek_models::Fit::Unknown => MemoryFit::Unknown,
                },
                install: self.install_state(spec),
                selected: self.settings.model.as_ref().is_some_and(|m| m.as_str() == spec.id),
            })
            .collect();
        self.emit(Event::Models(views));
    }

    /// The selected model's file, when it is installed and not being changed.
    pub(super) fn ready_model(&self) -> Option<PathBuf> {
        let spec = self.spec(self.settings.model.as_ref()?)?;
        let busy = self.downloads.contains_key(&spec.id) || self.removing.contains(&spec.id);
        (!busy && self.store.state(spec) == State::Installed).then(|| self.store.path(spec))
    }

    /// Starts downloading `spec` unless it is installed, already downloading
    /// or being removed. Returns whether a download started.
    fn start_download(&mut self, spec: ModelSpec) -> bool {
        if self.downloads.contains_key(&spec.id) || self.removing.contains(&spec.id) {
            return false;
        }
        let partial = match self.store.state(&spec) {
            State::Installed => return false,
            State::Partial { bytes } => bytes,
            State::Missing => 0,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        match downloads::spawn(
            Arc::clone(&self.downloader),
            Arc::clone(&self.store),
            spec.clone(),
            Arc::clone(&cancel),
            self.sender.clone(),
        ) {
            Ok(thread) => {
                log::info!("downloading model {}", spec.id);
                self.failures.remove(&spec.id);
                let state = InstallState::Downloading {
                    received_bytes: partial,
                    total_bytes: spec.size_bytes,
                    bytes_per_second: 0,
                };
                self.downloads
                    .insert(spec.id, Download { cancel, state, remove_after: false, thread });
                self.emit_models();
                true
            }
            Err(error) => {
                self.notice(NoticeLevel::Error, format!("The download could not start: {error}."));
                false
            }
        }
    }

    /// Downloads the selected model on the service's own initiative.
    ///
    /// The service downloads on its own only the model the user *selected*,
    /// and only when it is not installed, not already downloading or being
    /// removed, and not suppressed. It is suppressed after the user cancels
    /// its download and after a download of it fails, so neither a
    /// cancellation nor a failure is ever followed by an automatic restart;
    /// `DownloadModel`, `SelectModel` of that model and `RetryJob` lift the
    /// suppression. Triggers: selecting the model, and any scheduling pass
    /// in which queued jobs wait for it. Without a selection nothing is
    /// downloaded: choosing gigabytes is the user's decision.
    pub(super) fn auto_download(&mut self) {
        let Some(spec) = self.settings.model.as_ref().and_then(|id| self.spec(id)).cloned() else {
            return;
        };
        if self.no_auto_download.contains(&spec.id) {
            return;
        }
        let (name, size) = (spec.name.clone(), size_label(spec.size_bytes));
        if self.start_download(spec) {
            let waiting = self.jobs.iter().any(|j| j.view.stage == JobStage::Queued);
            let message = if waiting {
                format!("Downloading {name} ({size}) so the documents can be processed.")
            } else {
                format!("Downloading {name} ({size}).")
            };
            self.notice(NoticeLevel::Info, message);
        }
    }

    fn download_report(&mut self, report: downloads::Report) {
        match report {
            downloads::Report::Progress { id, state } => {
                if let Some(download) = self.downloads.get_mut(&id) {
                    download.state = state;
                    self.emit_models();
                }
            }
            downloads::Report::Finished { id, ended } => self.download_finished(&id, ended),
            downloads::Report::CustomAdded(Ok(spec)) => {
                self.specs = self.store.models();
                self.emit_models();
                self.notice(NoticeLevel::Success, format!("Added \u{201c}{}\u{201d}.", spec.name));
            }
            downloads::Report::CustomAdded(Err(message)) => {
                self.notice(NoticeLevel::Error, format!("The model could not be added. {message}"));
            }
        }
    }

    fn download_finished(&mut self, id: &str, ended: Ended) {
        let Some(download) = self.downloads.remove(id) else { return };
        let _ = download.thread.join();
        let name =
            self.specs.iter().find(|s| s.id == id).map_or(id, |s| s.name.as_str()).to_owned();
        if download.remove_after {
            self.start_removal(id);
            return;
        }
        match ended {
            Ended::Installed => {
                log::info!("model {id} installed");
                self.notice(NoticeLevel::Success, format!("\u{201c}{name}\u{201d} is ready."));
                if self.settings.model.is_none() {
                    let installed: Vec<&ModelSpec> = self
                        .specs
                        .iter()
                        .filter(|s| self.store.state(s) == State::Installed)
                        .collect();
                    if let [only] = installed.as_slice() {
                        let only = ModelId::new(only.id.as_str());
                        self.update_settings(|s| s.model = Some(only));
                    }
                }
            }
            Ended::Cancelled => log::info!("download of {id} cancelled"),
            Ended::Failed(message) => {
                log::warn!("download of {id} failed: {message}");
                self.no_auto_download.insert(id.to_owned());
                self.notice(
                    NoticeLevel::Error,
                    format!("Downloading \u{201c}{name}\u{201d} failed. {message}"),
                );
                self.failures.insert(id.to_owned(), message);
            }
        }
        self.emit_models();
        self.schedule();
    }

    fn remove_model(&mut self, id: &ModelId) {
        if self.spec(id).is_none() {
            return;
        }
        if self.settings.model.as_ref() == Some(id) {
            self.update_settings(|s| s.model = None);
        }
        self.failures.remove(id.as_str());
        if let Some(download) = self.downloads.get_mut(id.as_str()) {
            download.cancel.store(true, Ordering::Relaxed);
            download.remove_after = true;
        } else {
            self.start_removal(id.as_str());
        }
        self.emit_models();
        self.schedule();
    }

    /// Hands the removal to the inference worker, which unloads the model first.
    fn start_removal(&mut self, id: &str) {
        let Some(spec) = self.specs.iter().find(|s| s.id == id).cloned() else { return };
        self.removing.insert(spec.id.clone());
        let _ = self.work.send(Work::Remove(Arc::clone(&self.store), spec));
    }

    fn removed(&mut self, id: &str, result: Result<(), String>) {
        self.removing.remove(id);
        if let Err(message) = result {
            self.notice(NoticeLevel::Error, format!("The model could not be removed. {message}"));
        }
        self.specs = self.store.models();
        self.emit_models();
        self.schedule();
    }

    fn select_model(&mut self, id: &ModelId) {
        if self.spec(id).is_none() {
            self.notice(
                NoticeLevel::Error,
                format!("There is no model called \u{201c}{id}\u{201d}."),
            );
            return;
        }
        // Selecting is the statement of intent: lift any suppression.
        self.no_auto_download.remove(id.as_str());
        if self.settings.model.as_ref() != Some(id) {
            let id = id.clone();
            self.update_settings(|s| s.model = Some(id));
            // Give the old model's memory back now; the new one loads with the next job.
            let _ = self.work.send(Work::Unload);
            self.emit_models();
        }
        self.auto_download();
        self.schedule();
    }

    fn worker_report(&mut self, report: worker::Report) {
        match report {
            worker::Report::Runtime(state) => self.emit(Event::Runtime(state)),
            worker::Report::Removed { id, result } => self.removed(&id, result),
            worker::Report::Read { id, pages, fingerprint } => {
                self.job_read(id, pages, fingerprint);
            }
            worker::Report::Progress { id, progress } => self.job_progress(id, progress),
            worker::Report::Finished { id, outcome } => self.job_finished(id, outcome),
        }
    }

    // -----------------------------------------------------------------------
    // Workbook
    // -----------------------------------------------------------------------

    pub(super) fn send_task(&self, task: Task) {
        if self.tasks.send(task).is_err() {
            log::error!("the workbook thread has stopped");
        }
    }

    pub(super) fn open_workbook(&mut self, path: PathBuf) {
        let path = std::path::absolute(&path).unwrap_or(path);
        self.point_at_workbook(Some(path.clone()));
        self.inspect(path, None);
    }

    /// Points the slot at another workbook (or none), forgetting the sheet choice.
    fn point_at_workbook(&mut self, path: Option<PathBuf>) {
        self.generation += 1;
        self.update_settings(|s| {
            s.workbook = path;
            s.sheet = None;
        });
    }

    fn inspect(&mut self, path: PathBuf, sheet: Option<String>) {
        self.pending_target += 1;
        self.send_task(Task::Inspect { generation: self.generation, path, sheet });
    }

    pub(super) fn refresh_workbook(&mut self) {
        if let Some(path) = self.settings.workbook.clone() {
            self.inspect(path, self.settings.sheet.clone());
        }
    }

    fn set_workbook(&mut self, state: WorkbookState) {
        if state != self.workbook {
            self.workbook = state.clone();
            self.emit(Event::Workbook(state));
        }
        self.retarget_jobs();
        self.schedule();
    }

    fn select_sheet(&mut self, sheet: String) {
        let WorkbookState::Open(view) = &self.workbook else {
            self.notice(NoticeLevel::Warning, "Choose a workbook first.");
            return;
        };
        if !view.sheets.contains(&sheet) {
            self.notice(
                NoticeLevel::Error,
                format!("The workbook has no sheet named \u{201c}{sheet}\u{201d}."),
            );
            return;
        }
        self.update_settings(|s| s.sheet = Some(sheet));
        self.refresh_workbook();
    }

    fn write_default_headers(&mut self) {
        match &self.workbook {
            WorkbookState::Open(view) if view.target == Err(TargetProblem::EmptySheet) => {
                let task = Task::WriteHeaders {
                    generation: self.generation,
                    path: view.path.clone(),
                    sheet: view.sheet.clone(),
                };
                self.pending_target += 1;
                self.send_task(task);
            }
            _ => self.notice(
                NoticeLevel::Warning,
                "Column headers can only be written to an empty sheet.",
            ),
        }
    }

    fn writer_report(&mut self, report: writer::Report) {
        match report {
            writer::Report::State { generation, path, state, requested } => {
                if requested {
                    self.pending_target = self.pending_target.saturating_sub(1);
                }
                if generation == self.generation && self.settings.workbook.as_ref() == Some(&path) {
                    self.set_workbook(state);
                } else {
                    self.schedule();
                }
            }
            writer::Report::Created { path, result: Ok(state) } => {
                self.pending_target = self.pending_target.saturating_sub(1);
                self.point_at_workbook(Some(path));
                self.notice(NoticeLevel::Success, "The new workbook was created.");
                self.set_workbook(state);
            }
            writer::Report::Created { path, result: Err(message) } => {
                self.pending_target = self.pending_target.saturating_sub(1);
                self.schedule();
                self.notice(
                    NoticeLevel::Error,
                    format!("\u{201c}{}\u{201d} could not be created. {message}", path.display()),
                );
            }
            writer::Report::HeadersFailed(message) => {
                self.notice(
                    NoticeLevel::Error,
                    format!("The headers could not be written. {message}"),
                );
            }
            writer::Report::Appended { id, result } => self.job_appended(id, result),
        }
    }

    // -----------------------------------------------------------------------
    // Shutdown
    // -----------------------------------------------------------------------

    fn shutdown(&mut self, receiver: &Receiver<Msg>) {
        log::info!("shutting down");
        for job in &self.jobs {
            job.cancel.store(true, Ordering::Relaxed);
        }
        for download in self.downloads.values() {
            download.cancel.store(true, Ordering::Relaxed);
        }
        let _ = self.work.send(Work::Shutdown);
        let _ = self.tasks.send(Task::Shutdown);
        for handle in [self.worker.take(), self.writer.take()].into_iter().flatten() {
            if handle.join().is_err() {
                log::error!("a worker thread panicked");
            }
        }
        let deadline = Instant::now() + DOWNLOAD_SHUTDOWN_WAIT;
        while !self.downloads.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            match receiver.recv_timeout(left) {
                Ok(Msg::Download(downloads::Report::Finished { id, .. })) => {
                    if let Some(download) = self.downloads.remove(&id) {
                        let _ = download.thread.join();
                    }
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                    log::warn!(
                        "{} download(s) did not stop in time; detaching",
                        self.downloads.len()
                    );
                    break;
                }
            }
        }
        log::info!("stopped");
    }
}

#[cfg(test)]
mod tests {
    use super::size_label;

    #[test]
    fn sizes_match_the_desktop_rule() {
        assert_eq!(size_label(512), "512 B");
        assert_eq!(size_label(1536), "1.5 KiB");
        assert_eq!(size_label(2_222_651_392), "2.0 GiB");
        assert_eq!(size_label(639_446_688), "609 MiB");
    }
}
