//! The running service: threads, messages and lifecycle.
//!
//! # Thread model
//!
//! * The **control thread** owns all state (settings, models, workbook slot,
//!   jobs). It processes front-end commands and worker reports from one
//!   `mpsc` channel, one message at a time, and is the only thread that calls
//!   the event sink after start-up. It holds no lock while doing so, so a
//!   sink may call [`Service::send`] re-entrantly.
//! * The **inference worker** owns the loaded model and runs one document at
//!   a time through reading and extraction. Loading happens lazily, an idle
//!   model is unloaded after ten minutes, and the model is always dropped on
//!   this thread (ggml's Metal backend aborts the process if a model outlives
//!   it).
//! * The **workbook thread** performs every workbook read and write
//!   (inspection, creation, header writing, appends) in order, which
//!   serialises appends and keeps file I/O off the control thread.
//! * Each **download** runs on its own thread with its own cancellation flag;
//!   adding a custom model probes the network on a short-lived thread.
//!
//! # When the service downloads on its own
//!
//! Only the *selected* model, and only when it is not installed, not
//! already downloading or verifying, and not being removed:
//!
//! 1. when the user selects it (`SelectModel`, also re-selecting it);
//! 2. whenever queued jobs wait for it (`Blocker::Model`) — documents
//!    added, a job retried, a model removed or a download ended.
//!
//! A download the user cancelled (`CancelDownload`) or that failed is not
//! started again by rule 2 — no retry loops, no overriding a "stop". An
//! explicit `DownloadModel`, a `SelectModel` of that model or a `RetryJob`
//! lifts this. Each automatic start emits one Info notice
//! ("Downloading *name* (*size*) so the documents can be processed.").
//! Without a selection nothing is downloaded — picking gigabytes is the
//! user's choice — and each batch of added documents emits one notice
//! ("Choose a model to process the documents."). When the download finishes,
//! the waiting jobs start.
//!
//! Workers never touch state: they send a message and the control thread
//! decides. Every worker root contains panics (`catch_unwind`) so a bug in a
//! document or a dependency fails one job, not the application.

mod control;
mod downloads;
mod intake;
mod jobs;
mod worker;
mod writer;

use std::fmt;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use parsek_extract::Generator;
use parsek_models::{Error as ModelsError, ModelSpec, Progress, Store};

use crate::api::{Command, Event};
use crate::config::ServiceConfig;
use crate::error::Error;

use control::Control;

/// How long an unused model stays in memory.
const IDLE_UNLOAD: Duration = Duration::from_mins(10);

/// The event sink shared by the service's threads.
pub(crate) type Sink = Arc<dyn Fn(Event) + Send + Sync>;

/// Turns a model file into a generator: the seam between the service and
/// llama.cpp, replaced by scripted engines in tests.
pub(crate) type Engine = Box<dyn Fn(&Path) -> Result<Box<dyn Generator + Send>, String> + Send>;

/// Fetches a model into the store: the seam between the service and the
/// network, replaced by scripted downloads in tests. Same contract as
/// [`parsek_models::Store::download`].
pub(crate) type Downloader = Arc<
    dyn Fn(&Store, &ModelSpec, &AtomicBool, &mut dyn FnMut(Progress)) -> Result<(), ModelsError>
        + Send
        + Sync,
>;

/// The replaceable parts of the service.
pub(crate) struct Hooks {
    pub(crate) engine: Engine,
    pub(crate) downloader: Downloader,
    pub(crate) idle_unload: Duration,
}

/// The real downloader: [`Store::download`].
fn network_downloader() -> Downloader {
    Arc::new(|store, spec, cancel, progress| store.download(spec, cancel, progress).map(|_| ()))
}

/// A message to the control thread.
pub(crate) enum Msg {
    /// A front-end command.
    Command(Command),
    /// A report from the inference worker.
    Worker(worker::Report),
    /// A report from the workbook thread.
    Writer(writer::Report),
    /// A report from a download or custom-model thread.
    Download(downloads::Report),
    /// Stop everything and exit.
    Shutdown,
}

/// Handle to the running service. Dropping it cancels in-flight work and joins the workers.
pub struct Service {
    sender: Sender<Msg>,
    control: Option<JoinHandle<()>>,
}

impl fmt::Debug for Service {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Service").finish_non_exhaustive()
    }
}

impl Service {
    /// Starts the service. `sink` is called from service threads for every [`Event`]; it must be
    /// cheap and must not block. The initial snapshot events are delivered before `start` returns.
    ///
    /// # Errors
    ///
    /// Returns an error when the configured directories cannot be created.
    #[allow(clippy::needless_pass_by_value, reason = "frozen front-end contract")]
    pub fn start(
        config: ServiceConfig,
        sink: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let engine: Engine = Box::new(|path: &Path| {
            crate::pipeline::LlamaGenerator::load(path)
                .map(|generator| Box::new(generator) as Box<dyn Generator + Send>)
                .map_err(|error| error.to_string())
        });
        let hooks = Hooks { engine, downloader: network_downloader(), idle_unload: IDLE_UNLOAD };
        Self::start_inner(&config, Arc::new(sink), hooks)
    }

    /// Starts the service with a custom model engine and idle-unload delay.
    ///
    /// Not part of the stable API: integration tests use it to run the whole
    /// service without llama.cpp. `engine` turns a model file path into a
    /// generator (or a user-presentable error message).
    ///
    /// # Errors
    ///
    /// As [`Service::start`].
    #[doc(hidden)]
    #[allow(clippy::needless_pass_by_value, reason = "mirrors `Service::start`")]
    pub fn start_with_engine(
        config: ServiceConfig,
        sink: impl Fn(Event) + Send + Sync + 'static,
        engine: impl Fn(&Path) -> Result<Box<dyn Generator + Send>, String> + Send + 'static,
        idle_unload: Duration,
    ) -> Result<Self, Error> {
        let hooks =
            Hooks { engine: Box::new(engine), downloader: network_downloader(), idle_unload };
        Self::start_inner(&config, Arc::new(sink), hooks)
    }

    /// Like [`Service::start_with_engine`], with model downloads also
    /// replaced: `download` must behave like [`parsek_models::Store::download`]
    /// (report progress, honour the cancellation flag with
    /// [`parsek_models::Error::Cancelled`], leave the model installed in the
    /// store on success).
    ///
    /// Not part of the stable API: integration tests use it to script
    /// downloads without the network.
    ///
    /// # Errors
    ///
    /// As [`Service::start`].
    #[doc(hidden)]
    #[allow(clippy::needless_pass_by_value, reason = "mirrors `Service::start`")]
    pub fn start_with_hooks(
        config: ServiceConfig,
        sink: impl Fn(Event) + Send + Sync + 'static,
        engine: impl Fn(&Path) -> Result<Box<dyn Generator + Send>, String> + Send + 'static,
        download: impl Fn(
            &Store,
            &ModelSpec,
            &AtomicBool,
            &mut dyn FnMut(Progress),
        ) -> Result<(), ModelsError>
        + Send
        + Sync
        + 'static,
        idle_unload: Duration,
    ) -> Result<Self, Error> {
        let hooks = Hooks { engine: Box::new(engine), downloader: Arc::new(download), idle_unload };
        Self::start_inner(&config, Arc::new(sink), hooks)
    }

    fn start_inner(config: &ServiceConfig, sink: Sink, hooks: Hooks) -> Result<Self, Error> {
        let (sender, receiver) = mpsc::channel();
        let control = Control::start(config, sink, hooks, sender.clone())?;
        let handle = thread::Builder::new()
            .name("parsek-control".into())
            .spawn(move || control.run(&receiver))
            .map_err(Error::Io)?;
        Ok(Self { sender, control: Some(handle) })
    }

    /// Queues a command. Never blocks; outcomes are reported through events.
    pub fn send(&self, command: Command) {
        log::debug!("command: {}", command_name(&command));
        if self.sender.send(Msg::Command(command)).is_err() {
            log::warn!("command dropped: the service has stopped");
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.sender.send(Msg::Shutdown);
        if let Some(handle) = self.control.take()
            && handle.join().is_err()
        {
            log::error!("the control thread panicked during shutdown");
        }
    }
}

/// The command's name, for logs that must not contain user data.
fn command_name(command: &Command) -> &'static str {
    match command {
        Command::DownloadModel(_) => "DownloadModel",
        Command::CancelDownload(_) => "CancelDownload",
        Command::RemoveModel(_) => "RemoveModel",
        Command::SelectModel(_) => "SelectModel",
        Command::AddCustomModel { .. } => "AddCustomModel",
        Command::OpenWorkbook(_) => "OpenWorkbook",
        Command::CreateWorkbook(_) => "CreateWorkbook",
        Command::CloseWorkbook => "CloseWorkbook",
        Command::RefreshWorkbook => "RefreshWorkbook",
        Command::SelectSheet(_) => "SelectSheet",
        Command::WriteDefaultHeaders => "WriteDefaultHeaders",
        Command::AddPaths(_) => "AddPaths",
        Command::CancelJob(_) => "CancelJob",
        Command::RetryJob(_) => "RetryJob",
        Command::ApproveJob { .. } => "ApproveJob",
        Command::DismissJob(_) => "DismissJob",
        Command::ClearFinished => "ClearFinished",
        Command::SetAutoAppend(_) => "SetAutoAppend",
        Command::SetGranularity(_) => "SetGranularity",
        Command::SetTheme(_) => "SetTheme",
        Command::SetOwner(_) => "SetOwner",
    }
}

/// Locks a mutex whose data stays consistent even if a holder panicked, so
/// one contained panic does not poison the rest of the service.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A user-presentable message for a contained panic.
pub(crate) const INTERNAL_ERROR: &str = "An unexpected internal error occurred. Please try again; if it keeps happening, report it \
     with the log file attached.";
