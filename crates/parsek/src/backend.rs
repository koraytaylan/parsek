//! Ownership of the service and the hop of its events onto the UI thread.
//!
//! The service calls its event sink from its own threads. The sink only pushes
//! the event into an unbounded channel (cheap and non-blocking, as the service
//! requires); one foreground task drains the channel in batches and applies
//! each batch to the [`AppState`](crate::state::AppState) entity at once, so a
//! burst of download-progress events costs a single re-render.
//!
//! [`Backend`] is a GPUI global: any view can send a command with
//! [`Backend::send`] without threading a handle through every constructor.
//! Removing the global drops the service, which cancels and joins its workers.

use std::fmt;

use gpui_kit::base::async_util::{Receiver, unbounded};
use gpui_kit::{App, Global};
use parsek_core::{Command, Event};

use parsek_core::{Service, ServiceConfig};

/// The running service.
pub(crate) struct Backend {
    service: Service,
}

impl Global for Backend {}

/// Receiving end of the service's events.
pub(crate) struct Events {
    receiver: Receiver<Event>,
}

/// Why the service could not be started.
#[derive(Debug)]
pub(crate) enum StartError {
    /// The per-user directories could not be determined.
    Config(parsek_core::Error),
    /// The service refused to start.
    Service(parsek_core::Error),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => write!(f, "Parsek could not find its data folders: {error}."),
            Self::Service(error) => {
                write!(f, "Parsek could not prepare its data folders: {error}.")
            }
        }
    }
}

impl std::error::Error for StartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Config(error) | Self::Service(error) => Some(error),
        }
    }
}

impl Backend {
    /// Starts the service (installing its logger first) and returns it with
    /// the stream of its events. The initial snapshot events are already queued.
    ///
    /// # Errors
    ///
    /// Returns [`StartError`] when the service's directories are unusable.
    pub(crate) fn start() -> Result<(Self, Events), StartError> {
        let (sender, receiver) = unbounded();
        let sink = move |event: Event| {
            // Fails only once the UI has shut down and no longer listens.
            let _ = sender.try_send(event);
        };
        let config = ServiceConfig::from_environment().map_err(StartError::Config)?;
        parsek_core::logging::init(&config);
        log::info!("starting Parsek {}", crate::identity::VERSION);
        let service = Service::start(config, sink).map_err(StartError::Service)?;
        Ok((Self { service }, Events { receiver }))
    }

    /// Queues a command; never blocks.
    pub(crate) fn send(&self, command: Command) {
        self.service.send(command);
    }

    /// Stops the service: drops it, which cancels in-flight work and joins
    /// every worker thread. Must run before the process exits: ggml's Metal
    /// backend aborts the process if a loaded model outlives it. Idempotent.
    pub(crate) fn shut_down(cx: &mut App) {
        if cx.has_global::<Self>() {
            log::info!("stopping the service");
            cx.remove_global::<Self>();
        }
    }

    /// Sends `command` through the global backend, if it is running.
    pub(crate) fn dispatch(command: Command, cx: &App) {
        if let Some(backend) = cx.try_global::<Self>() {
            backend.send(command);
        } else {
            log::warn!("a command arrived after shutdown and was dropped");
        }
    }
}

impl Events {
    /// Waits for the next event and returns it together with every other
    /// event already queued, or `None` once the service has gone away.
    pub(crate) async fn next_batch(&self) -> Option<Vec<Event>> {
        let first = self.receiver.recv().await.ok()?;
        let mut batch = vec![first];
        batch.extend(self.drain());
        Some(batch)
    }

    /// Every event already queued, without waiting.
    pub(crate) fn drain(&self) -> Vec<Event> {
        std::iter::from_fn(|| self.receiver.try_recv().ok()).collect()
    }
}
