//! Model catalog, on-disk model store and resumable, verified downloads.
//!
//! Parsek runs an open model locally; this crate gets that model onto the
//! machine and tells the app which one to suggest.
//!
//! * [`catalog`] — a curated, verified list of GGUF instruct models in three
//!   memory tiers (about 8, 16 and 32 GB machines). Every size, SHA-256 and
//!   licence was read from the Hugging Face API and every URL is pinned to a
//!   commit, so the bytes behind a catalog entry never change.
//! * [`total_memory`], [`fit`] and [`recommended`] — probe the machine's RAM
//!   (no extra dependencies) and judge which models fit; the formula is
//!   documented in the [`memory`] module and unit-tested.
//! * [`Store`] — a directory holding installed models, the user's custom
//!   models, and the [`download`](Store::download) machinery: HTTPS only,
//!   streamed to a `.part` file, resumed with `Range`/`If-Range`, retried with
//!   backoff, cancellable, SHA-256 and GGUF-header verified, then atomically
//!   renamed. A crash at any point leaves a resumable or clean state.
//!
//! All operations block and are meant for worker threads; long ones take a
//! cancellation flag and a progress callback.
//!
//! # Example
//!
//! ```no_run
//! use std::sync::atomic::AtomicBool;
//! use parsek_models::{Store, State, fit, recommended, total_memory};
//!
//! # fn main() -> Result<(), parsek_models::Error> {
//! let store = Store::open("/path/to/models")?;
//! let models = store.models();
//! let memory = total_memory();
//! let choice = recommended(&models, memory).unwrap_or(&models[0]);
//! println!("{} fits: {:?}", choice.name, fit(choice, memory));
//!
//! if store.state(choice) != State::Installed {
//!     let cancel = AtomicBool::new(false);
//!     let path = store.download(choice, &cancel, &mut |p| {
//!         println!("{:?}: {} / {} bytes", p.phase, p.received_bytes, p.total_bytes);
//!     })?;
//!     println!("installed at {}", path.display());
//! }
//! # Ok(())
//! # }
//! ```

mod catalog;
mod config;
mod custom;
pub mod download;
mod error;
mod http;
pub mod memory;
mod store;
#[cfg(any(target_os = "macos", windows))]
mod sys;
mod url;

pub use catalog::{ModelSpec, catalog, catalog_date};
pub use download::{Phase, Progress};
pub use error::Error;
pub use memory::{Fit, fit, recommended, total_memory};
pub use store::{State, Store};

#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod testing;
