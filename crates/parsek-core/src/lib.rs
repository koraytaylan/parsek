//! Application service for Parsek: settings, model lifecycle, workbook targeting and the document job queue.
//!
//! Parsek turns PDF invoices into rows of an XLSX workbook with a local
//! language model. This crate is the integration of the leaf crates
//! (`parsek-pdf`, `parsek-xlsx`, `parsek-models`, `parsek-llm`,
//! `parsek-extract`) into one product, behind a message interface that every
//! front end shares:
//!
//! * [`api`] — the frozen contract: [`Command`]s in, [`Event`]s out, plain
//!   data views. Every event is a complete snapshot of one slice of state.
//! * [`Service`] — the running application: a control thread that owns all
//!   state and makes every decision, an inference worker that owns the model,
//!   a workbook thread that performs all workbook I/O, and one thread per
//!   download. [`Service::send`] never blocks.
//! * [`pipeline`] — the blocking steps a document goes through (read,
//!   target, extract, review, append, ledger) as plain functions, used by the
//!   service, the command-line tool and the tests alike.
//! * [`ServiceConfig`] and [`logging`] — per-platform directories and the
//!   process-wide logger.
//!
//! # Example
//!
//! ```no_run
//! use parsek_core::{Command, Event, Service, ServiceConfig};
//!
//! # fn main() -> Result<(), parsek_core::Error> {
//! let config = ServiceConfig::from_environment()?;
//! parsek_core::logging::init(&config);
//! let (sender, events) = std::sync::mpsc::channel();
//! let service = Service::start(config, move |event| {
//!     let _ = sender.send(event);
//! })?;
//! service.send(Command::OpenWorkbook("invoices.xlsx".into()));
//! service.send(Command::AddPaths(vec!["bill.pdf".into()]));
//! for event in events {
//!     if let Event::Job(job) = event {
//!         println!("{} {:?}", job.source.display(), job.stage);
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! # Persistence
//!
//! `settings.json` in the config directory and `ledger.json` (which documents
//! were appended where, for duplicate detection) in the data directory are
//! replaced atomically on every change and survive damage: a corrupt file is
//! kept as `.bad` and defaults are used. Models live in `<data>/models`.

pub mod api;
mod config;
mod error;
pub mod logging;
mod persist;
pub mod pipeline;
mod service;
#[cfg(test)]
mod test_support;

pub use api::*;
pub use config::ServiceConfig;
pub use error::Error;
pub use service::Service;
