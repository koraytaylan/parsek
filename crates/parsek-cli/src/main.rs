//! Headless command-line front end for the Parsek pipeline.
//!
//! `parsek-cli` runs the same steps as the desktop application —
//! [`parsek_core::pipeline`] and the model store — linearly, one document after
//! another, for scripts, servers and debugging. See `parsek-cli --help`.
//!
//! # Exit codes
//!
//! | Code | Meaning |
//! |---|---|
//! | 0 | Success. |
//! | 1 | Runtime failure: a file could not be read or written, a model could not be loaded, or (for `extract`) at least one document failed. |
//! | 2 | Usage error: unknown command or option, missing or extra arguments. |
//!
//! Results go to standard output; progress and diagnostics to standard error.
//! Set `PARSEK_LOG` (`error` … `trace`) to also get log lines on standard
//! error and in Parsek's log file.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "a command-line tool prints its results and diagnostics"
)]

mod args;
mod commands;
mod format;
mod help;

use std::process::ExitCode;

use args::Invocation;

/// Exit code for runtime failures.
const FAILURE: u8 = 1;
/// Exit code for usage errors.
const USAGE: u8 = 2;

fn main() -> ExitCode {
    let invocation = match args::parse(std::env::args_os().skip(1).collect()) {
        Ok(invocation) => invocation,
        Err(error) => {
            eprintln!("parsek-cli: {error}");
            eprintln!("Run 'parsek-cli --help' for usage.");
            return ExitCode::from(USAGE);
        }
    };
    if std::env::var_os("PARSEK_LOG").is_some()
        && let Ok(config) = parsek_core::ServiceConfig::from_environment()
    {
        parsek_core::logging::init(&config);
    }
    // Every model is dropped inside `run`, before `main` returns: ggml's Metal
    // backend aborts the process if a model is still alive at exit.
    match run(invocation) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("parsek-cli: {message}");
            ExitCode::from(FAILURE)
        }
    }
}

/// Runs a command; `Ok` carries the exit code, `Err` a message for exit code 1.
fn run(invocation: Invocation) -> Result<u8, String> {
    match invocation {
        Invocation::Version => {
            println!("parsek-cli {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Invocation::Help(topic) => {
            print!("{}", help::text(topic));
            Ok(0)
        }
        Invocation::ModelsList { json } => commands::models_list(json).map(|()| 0),
        Invocation::ModelsDownload { id } => commands::models_download(&id).map(|()| 0),
        Invocation::ModelsRemove { id } => commands::models_remove(&id).map(|()| 0),
        Invocation::ModelsAdd { url } => commands::models_add(&url).map(|()| 0),
        Invocation::ModelsPath => commands::models_path().map(|()| 0),
        Invocation::Text { pdf } => commands::text(&pdf).map(|()| 0),
        Invocation::Inspect { workbook, sheet, json } => {
            commands::inspect(&workbook, sheet.as_deref(), json).map(|()| 0)
        }
        Invocation::Extract(extract) => {
            commands::extract(&extract).map(|ok| if ok { 0 } else { FAILURE })
        }
        Invocation::Init { workbook } => commands::init(&workbook).map(|()| 0),
    }
}
