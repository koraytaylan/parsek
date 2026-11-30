//! Streams one chat completion to stdout and reports timings.
//!
//! ```text
//! cargo run -p parsek-llm --example chat -- <model.gguf> [--grammar file.gbnf] "<system>" "<user>"
//! ```
#![allow(clippy::print_stdout, clippy::print_stderr, reason = "a command-line example")]

use std::io::Write as _;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use parsek_llm::{Model, ModelOptions, Request};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let usage = "usage: chat <model.gguf> [--grammar file.gbnf] \"<system>\" \"<user>\"";
    let model_path = args.next().ok_or(usage)?;
    let mut grammar = None;
    let mut texts = Vec::new();
    while let Some(arg) = args.next() {
        if arg == "--grammar" {
            let path = args.next().ok_or(usage)?;
            grammar = Some(std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?);
        } else {
            texts.push(arg);
        }
    }
    let [system, user] = <[String; 2]>::try_from(texts).map_err(|_| usage)?;

    let load_started = Instant::now();
    let mut model = Model::load(&ModelOptions::new(model_path)).map_err(|e| e.to_string())?;
    let load_time = load_started.elapsed();
    let info = model.description();
    eprintln!(
        "model: {} ({}, {}, {}M params), loaded in {:.2?}",
        info.name.as_deref().unwrap_or("unnamed"),
        info.architecture,
        info.quantization,
        info.parameters / 1_000_000,
        load_time,
    );
    eprintln!(
        "backend: {}{} — {}/{} layers offloaded; context {} tokens; threads {}/{}; template {:?}",
        info.backend,
        info.device.as_deref().map(|d| format!(" ({d})")).unwrap_or_default(),
        info.offloaded_layers,
        info.total_layers,
        info.context_tokens,
        info.threads,
        info.batch_threads,
        info.chat_format,
    );

    let request = Request {
        system: &system,
        user: &user,
        grammar: grammar.as_deref(),
        max_tokens: 1024,
        temperature: 0.0,
        seed: 0,
    };
    let cancel = AtomicBool::new(false);
    let mut first_token = None;
    let started = Instant::now();
    let mut stdout = std::io::stdout().lock();
    let response = model
        .generate(&request, &cancel, &mut |piece| {
            first_token.get_or_insert_with(|| started.elapsed());
            // A closed pipe is not worth aborting the measurement for.
            let _ = stdout.write_all(piece.as_bytes()).and_then(|()| stdout.flush());
        })
        .map_err(|e| e.to_string())?;
    println!();

    let prompt_time = first_token.unwrap_or(response.elapsed);
    let generation_time = response.elapsed.saturating_sub(prompt_time);
    let decoded = response.prompt_tokens - response.cached_prompt_tokens;
    eprintln!(
        "prompt: {} tokens ({} cached, {} decoded) in {:.2?} ({:.1} tokens/s)",
        response.prompt_tokens,
        response.cached_prompt_tokens,
        decoded,
        prompt_time,
        f64::from(decoded) / prompt_time.as_secs_f64().max(1e-9),
    );
    eprintln!(
        "output: {} tokens in {:.2?} ({:.1} tokens/s), finish {:?}, total {:.2?}",
        response.completion_tokens,
        generation_time,
        f64::from(response.completion_tokens.saturating_sub(1))
            / generation_time.as_secs_f64().max(1e-9),
        response.finish,
        response.elapsed,
    );
    Ok(())
}
