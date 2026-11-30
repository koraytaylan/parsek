//! Prints the layout text of a PDF, for manual inspection of extraction
//! quality.
//!
//! ```text
//! cargo run --release -p parsek-pdf --example pdf2text -- invoice.pdf [password]
//! ```

#![allow(clippy::print_stdout, clippy::print_stderr, reason = "a command-line example")]

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(path) = args.next().map(PathBuf::from) else {
        eprintln!("usage: pdf2text <file.pdf> [password]");
        return ExitCode::FAILURE;
    };
    let options = parsek_pdf::Options {
        password: args.next().map(|p| p.to_string_lossy().into_owned()),
        ..parsek_pdf::Options::default()
    };
    let started = Instant::now();
    match parsek_pdf::extract(&path, &options, &AtomicBool::new(false)) {
        Ok(document) => {
            println!("{}", document.text());
            eprintln!(
                "{} page(s), {} characters, {:.2} ms",
                document.pages.len(),
                document.char_count(),
                started.elapsed().as_secs_f64() * 1000.0
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
